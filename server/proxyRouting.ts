import { createHash, createHmac, randomBytes, randomUUID } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';
import { isAstraModel, isOnlyAstraGroup, isUltraFastGroup, providerModelNames } from '../shared/constants.js';
import type { Provider, ProxyRequestLog, ProxySettings, ServiceTier } from '../shared/types.js';
import { ApiError, bad, conflict, elapsed, isPhuketApiHost, isRecord, now, redactRecognizable, stripV1, stripV1Beta, withPhuketResponsesIdentity } from './common.js';
import { desktopModelNames } from './configSync.js';
import type { SwitchDb } from './db.js';
import { astraDedicatedModels, fallbackCodexModels, hybridBase, missingAstraOnlyMessage, missingUltraFastMessage, parseVirtualSpeedModel, resolveAstraOnlyProvider, resolveRequestSpeedMode, resolveUltraFastProvider, rewriteResponses, speedMenuModels } from './fastMode.js';
import { isLoopbackUrl } from './upstreamTransport.js';
import { anthropicToResponsesRequest, responsesToAnthropicRequest } from './protocolTranslator.js';
import { deriveConversationCacheKey } from './protocolJson.js';
import type { StreamMetrics } from './streamMetrics.js';
import { recordRetry } from './inferenceRetry.js';
import { retryAfterMs } from './inferenceOutcome.js';
import { responseHistoryKey, sessionFingerprint } from './cacheMonitor.js';

// 仅为本次代理进程生成不可逆的短标签。不把会话原文、提示词哈希或密钥写入日志。
const logSalt = randomBytes(32);

const billingOwners = new WeakMap<ProxyRequestLog, number>();
function conversationTag(identity: unknown) {
  if (typeof identity !== 'string' || !identity.trim()) return undefined;
  return createHmac('sha256', logSalt).update(identity.trim()).digest('hex').slice(0, 12);
}

/** Safe client session, sticky-routing, and cache-affinity headers forwarded to OpenAI/Codex upstreams. */
export const SAFE_OPENAI_CLIENT_HEADERS = [
  'session_id',
  'session-id',
  'thread_id',
  'thread-id',
  'x-session-id',
  'x-thread-id',
  'conversation_id',
  'x-codex-turn-state',
  'x-codex-routing-hint',
  'x-codex-window-id',
  'x-codex-installation-id',
  'x-codex-root-turn-id',
  'x-codex-beta-features',
  'x-openai-subagent',
  'x-client-request-id',
  'user-agent',
  'originator',
] as const;

/** Safe client session and protocol headers forwarded to Anthropic/Claude upstreams. */
export const SAFE_ANTHROPIC_CLIENT_HEADERS = [
  'anthropic-version',
  'anthropic-beta',
  'anthropic-dangerous-direct-browser-access',
  'user-agent',
  'x-claude-code-session-id',
  'x-app',
  'x-session-id',
  'session-id',
  'session_id',
  'x-client-request-id',
] as const;

export function pickSafeHeaders(get: (name: string) => string | undefined, names: readonly string[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (const name of names) {
    const value = get(name);
    if (typeof value === 'string' && value.trim()) out[name] = value;
  }
  return out;
}

export function extractSessionHeader(get: (name: string) => string | undefined, kind: 'any' | 'session' = 'any'): string | undefined {
  const names = kind === 'session' ? ['session-id', 'session_id', 'x-session-id', 'x-claude-code-session-id']
    : ['session-id', 'session_id', 'thread-id', 'thread_id', 'x-session-id', 'x-thread-id', 'conversation_id', 'x-claude-code-session-id'];
  for (const name of names) {
    const value = get(name)?.trim();
    if (value) return value;
  }
  return undefined;
}

export const isClaude = (route: string) => route === '/v1/messages' || route === '/v1/messages/count_tokens';
type GeminiApp = 'gemini' | 'antigravity';
export const geminiRoute = /^\/(?:(gemini|antigravity|deepseek-harness)\/)?v1beta\/.+$/;
function geminiCandidates(all: Provider[], app: GeminiApp, bare: boolean, failover: boolean) {
  const native = all.filter(p => p.protocol === 'gemini-native');
  const first = native.find(p => p.appType === app && p.isCurrent) ?? (bare ? native.find(p => p.appType === 'antigravity' && p.isCurrent) : undefined);
  const queue = failover ? native.filter(p => p.inFailoverQueue && p.id !== first?.id) : [];
  return [...(first ? [first] : []), ...queue.filter(p => p.appType === app), ...queue.filter(p => p.appType !== app)];
}
type AnthropicApp = 'claude' | 'claude-desktop';
const desktopPrefix = '/claude-desktop';
export const dshPrefix = '/deepseek-harness';
export const isDshPath = (route: string) => route.startsWith(`${dshPrefix}/`);
function currentClaude(all: Provider[]) {
  return all.find(p => p.appType === 'claude' && p.isCurrent) ?? all.find(p => p.appType === 'claude-desktop' && p.isCurrent);
}
export const isDesktopPath = (route: string) => route.startsWith(`${desktopPrefix}/`);
export const retryable = (status: number) => [408, 429, 500, 502, 503, 504, 529].includes(status);
export function sameProviderRetries(settings: ProxySettings): number {
  return Math.max(0, Math.min(5, Math.trunc(settings.autoRetryCount ?? 2)));
}
export function retryDelayMs(attempt: number, retryAfter?: string | null, timeoutMs = 300_000): number {
  const specified = retryAfterMs(retryAfter);
  if (specified !== undefined) return Math.min(15_000, specified);
  return timeoutMs < 2000 ? 15 * attempt : Math.min(2000, 400 * 2 ** (attempt - 1));
}
export function firstByteRetryMs(timeoutMs: number): number | null {
  const override = Number(process.env.PHUKET_SWITCH_FIRST_BYTE_RETRY_MS);
  if (Number.isInteger(override) && override > 0 && override < timeoutMs) return override;
  return timeoutMs >= 30_000 ? Math.min(120_000, Math.max(15_000, Math.floor(timeoutMs * 0.45))) : null;
}

/** Fail over first. Only the final candidate can spend the same-provider retry budget. */
export function providerRetries(settings: ProxySettings, hasFailover: boolean, log: ProxyRequestLog, signal: AbortSignal, touch: () => void) {
  const maxSameRetries = sameProviderRetries(settings), firstByteMs = firstByteRetryMs(settings.requestTimeoutMs);
  let sameRetries = 0;
  function spend(reason: 'fast' | 'retry', status: number) {
    sameRetries++;
    log.retryCount = (log.retryCount ?? 0) + 1;
    recordRetry(log,reason,status);
  }
  return {
    get available() { return hasFailover || sameRetries < maxSameRetries; },
    get canRetryHere() { return sameRetries < maxSameRetries; },
    fast(status: number) {
      if (sameRetries >= maxSameRetries) return false;
      spend('fast',status);
      return true;
    },
    watchFirstByte(readOnly: boolean) {
      // The last attempt still gets the full idle timeout. Never abort the parent request to retry.
      const timeout = new AbortController();
      // 只有幂等读取可以因等待首字节而重试。推理提交后静默不代表上游未收到。
      const timer = readOnly && firstByteMs !== null && this.available
        ? setTimeout(() => timeout.abort(), firstByteMs).unref() : undefined;
      return {
        signal: timer ? AbortSignal.any([signal, timeout.signal]) : signal,
        get timedOut() { return timeout.signal.aborted; },
        clear: () => clearTimeout(timer),
      };
    },
    async wait(retryAfter?: string | null, status = 0) {
      signal.throwIfAborted();
      spend('retry',status);
      touch();
      await delay(retryDelayMs(sameRetries, retryAfter, settings.requestTimeoutMs), undefined, { signal });
      touch();
    },
  };
}

// 在内存中按实际端点和凭据区分供应商。同一凭据的重复卡片不应收到同一请求。
export function providerScope(p: Provider) {
  return createHash('sha256').update(JSON.stringify([p.protocol, p.baseUrl.replace(/\/+$/, ''), p.apiKey])).digest('hex');
}

const cooldowns = new WeakMap<SwitchDb, Map<string, number>>();
const cooldownKey = (p: Provider, model: string) => providerScope(p) + ':' + model;
export function rejectBackup(db: SwitchDb, p: Provider, model: string, status: number) {
  if (![401, 403, 404].includes(status)) return false;
  const until = cooldowns.get(db) ?? new Map<string, number>();
  if (until.size >= 512) until.delete(until.keys().next().value!);
  until.set(cooldownKey(p, model), Date.now() + 60_000);
  cooldowns.set(db, until);
  return true;
}

function claudeModel(model: string, p: Provider) {
  const map = p.claudeModelMap;
  const alias = /opus|sonnet|haiku/i.exec(model)?.[0].toLowerCase() as 'opus' | 'sonnet' | 'haiku' | undefined;
  return (alias && map?.[alias]) || (model && model !== 'default' ? model : map?.defaultModel) || p.model || model;
}
function candidates(route: string, model: string, failover: boolean, all: Provider[], anthropic: boolean, target?: Provider, preferCodex = false) {
  if (target) return [target, ...(failover && target.protocol === 'anthropic-messages'
    ? all.filter(p => p.id !== target.id && p.protocol === target.protocol && p.inFailoverQueue) : [])];
  if (anthropic) {
    const pool = all.filter(p => p.protocol === 'anthropic-messages' && (p.appType === 'claude' || p.appType === 'claude-desktop'));
    const first = currentClaude(pool);
    return [...(first ? [first] : []), ...(failover ? pool.filter(p => p.inFailoverQueue && p.id !== first?.id) : [])];
  }
  const providers = all.filter(p => ['codex','gpt-native'].includes(p.appType) && p.protocol === 'openai-responses');
  const native = !preferCodex && route === '/v1/responses' && model ? providers.filter(p => p.appType === 'gpt-native' && (p.model === model || p.availableModels?.includes(model))) : [];
  const first = native.find(p => p.isCurrent) ?? native[0] ?? providers.find(p => p.isCurrent && p.appType === 'codex') ?? providers.find(p => p.isCurrent);
  return [...(first ? [first] : []), ...(failover ? providers.filter(p => p.inFailoverQueue && p.id !== first?.id) : [])];
}

interface InferenceRequest {
  path: string; originalUrl: string; method: string; body?: unknown; get(name: string): string | undefined;
}
/** Snapshot routing once per request/WS turn; prepare each candidate with that same snapshot. */
export function planInference(db: SwitchDb, req: InferenceRequest, settings: ProxySettings, ws?: {cacheSession?: string}) {
  const isDesktop = isDesktopPath(req.path);
  const native = geminiRoute.exec(req.path), gemini = !!native, dsh = isDshPath(req.path);
  const geminiApp: GeminiApp = native?.[1] === 'antigravity' ? 'antigravity' : 'gemini';
  const prefix = dsh ? dshPrefix : native?.[1] ? `/${native[1]}` : isDesktop ? desktopPrefix : '';
  const route = req.path.slice(prefix.length).replace(/\/$/, '');
  let upstreamOriginalUrl = req.originalUrl.slice(prefix.length);
  if (native) {
    const url = new URL(upstreamOriginalUrl, 'http://localhost');
    if (!url.pathname.startsWith('/v1beta/')) throw bad('Invalid Gemini API path.');
    url.searchParams.delete('key'); upstreamOriginalUrl = url.pathname + url.search;
    if (req.method !== 'GET' && req.method !== 'POST') throw new ApiError(405, 'METHOD_NOT_ALLOWED', 'Expected GET or POST.');
  }
  const anthropicApp: AnthropicApp = isDesktop ? 'claude-desktop' : 'claude';
  const discovery = route === '/v1/models';
  const claudeDiscovery = discovery && !dsh && (isDesktop || !!req.get('anthropic-version'));
  const anthropic = isDesktop || isClaude(route) || claudeDiscovery, responses = route === '/v1/responses', gptRequest = responses || route === '/v1/chat/completions';
  const headerIdentity = extractSessionHeader(k => req.get(k));
  const readOnly = req.method === 'GET' || req.method === 'HEAD';
  const raw = readOnly ? {} : req.body;
  if (!isRecord(raw) || raw.model !== undefined && (typeof raw.model !== 'string' || raw.model.length > 256 || /[\r\n]/.test(raw.model))) throw bad('Expected a JSON object and a valid model name.');
  const virtual = !dsh && gptRequest ? parseVirtualSpeedModel(raw.model ?? '') : { baseModel: String(raw.model ?? '') };
  const model = gemini ? decodeURIComponent(/^\/v1beta\/models\/([^/:]+)/.exec(route)?.[1] ?? '') : virtual.baseModel;
  let input = virtual.forcedMode ? { ...raw, model } : raw;
  if (virtual.forcedMode && (!model || parseVirtualSpeedModel(model).forcedMode)) throw bad('Invalid virtual speed model.');
  const all = db.providers(), rules = db.state('modelRoutes');
  const currentDsh = dsh ? all.find(p => p.appType === 'deepseek-harness' && p.isCurrent) : undefined;
  const googleDiscovery = discovery && currentDsh?.protocol === 'gemini-native';
  if (googleDiscovery) {
    const url = new URL(upstreamOriginalUrl, 'http://localhost'); url.searchParams.delete('key');
    upstreamOriginalUrl = `/v1beta/models${url.search}`;
  }
  const client = dsh ? 'deepseek-harness' : gemini ? geminiApp : anthropic ? anthropicApp : 'codex';
  const sourceProtocol = discovery && currentDsh ? currentDsh.protocol : gemini ? 'gemini-native' : anthropic ? 'anthropic-messages' : 'openai-responses';
  const enabled = rules.filter(r => r.enabled && r.sourceClient === (isDesktop ? 'claude' : client) && all.some(p => p.id === r.targetProviderId &&
    (gemini || googleDiscovery ? dsh && p.protocol === 'gemini-native' : p.protocol !== 'gemini-native' && (route !== '/v1/chat/completions' || p.protocol === 'openai-responses'))));
  const canRoute = !discovery && (anthropic || responses || (dsh && (gptRequest || (gemini && model))));
  const rule = canRoute ? enabled.find(r => r.sourceModel === model) ?? enabled.find(r => r.sourceModel === '*') : undefined;
  const target = rule && all.find(p => p.id === rule.targetProviderId);
  const globalFast = db.state('fastMode'), currentCodex = all.find(p => p.isCurrent && p.appType === 'codex');
  const codexFast = currentCodex?.codexFastConfig ?? globalFast;
  const dedicated = resolveUltraFastProvider(all, currentCodex, codexFast);
  const astraDedicated = resolveAstraOnlyProvider(all, currentCodex, codexFast);
  let list: Provider[] = [];
  let forcedMode = virtual.forcedMode;
  const localNames: string[] = [];
  if (discovery) {
    const active = all.filter(p => p.isCurrent);
    if (claudeDiscovery || dsh) {
      const provider = dsh ? currentDsh : currentClaude(active);
      if (provider) localNames.push(...(dsh ? providerModelNames(provider) : desktopModelNames(provider)));
      localNames.push(...enabled.filter(r => r.sourceModel !== '*').map(r => r.sourceModel));
    } else {
      const astraModels = astraDedicatedModels(astraDedicated);
      localNames.push(...[...active.flatMap(p => providerModelNames(p)), ...astraModels, ...rules.filter(r => r.enabled && r.sourceModel !== '*').map(r => r.sourceModel)].filter(m => !parseVirtualSpeedModel(m).forcedMode));
      if (currentCodex && db.state('proxyTakeover').codex && codexFast.catalogSpeedVariants !== false) {
        const normal = providerModelNames(currentCodex), routed = new Set(enabled.map(r => r.sourceModel));
        const menu = speedMenuModels([...(normal.length ? normal : fallbackCodexModels), ...astraModels], true, dedicated);
        localNames.push(...menu.filter(row => row.mode && !routed.has(row.baseModel)).map(row => row.slug));
      }
    }
  }
  const log: ProxyRequestLog = { id: randomUUID(), createdAt: now(), protocol: sourceProtocol, appType: client, model, effectiveModel: model, providerId: null, statusCode: 503, latencyMs: 0, failoverCount: 0, fastFallback: false };
  log.inference = !readOnly && route !== '/v1/messages/count_tokens';
  const owner = settings.logRequests && log.inference ? db.state('phuketSession')?.account.id : undefined;
  if (owner != null) billingOwners.set(log, owner);
  // Responses 的日志与缓存监测共用客户端身份。WS 可能已补入握手头，匿名时也不能回退到该头或共享缓存键。
  const cacheSession = !responses ? undefined : ws ? ws.cacheSession : sessionFingerprint(
    extractSessionHeader(k => req.get(k), 'session'),
    req.get('thread_id') || req.get('thread-id') || req.get('x-thread-id') || req.get('conversation_id'), input.client_metadata);
  log.conversationTag = conversationTag(responses ? responseHistoryKey(client, cacheSession) :
    headerIdentity || input.client_metadata?.session_id || input.client_metadata?.thread_id || input.prompt_cache_key);
  if (gptRequest) {
    const tier = virtual.forcedMode ?? raw.service_tier;
    log.clientServiceTier = tier == null ? 'unspecified'
      : ['default','standard','fast','priority','auto','flex','ultrafast'].includes(tier) ? tier : 'other';
  }
  function selectProviders() {
    if (dsh) {
      const first = target ?? (currentDsh?.protocol === sourceProtocol ? currentDsh : undefined);
      if (first) {
        const queue = settings.failoverEnabled ? all.filter(p => p.inFailoverQueue && p.id !== first.id && p.protocol === first.protocol) : [];
        list = [first, ...queue.filter(p => p.appType === 'deepseek-harness'), ...queue.filter(p => p.appType !== 'deepseek-harness')];
      }
    } else if (gemini) list = geminiCandidates(all, geminiApp, !native?.[1], settings.failoverEnabled);
    else if (gptRequest && !rule) {
      forcedMode = virtual.forcedMode ?? resolveRequestSpeedMode(input.service_tier, codexFast);
      if (forcedMode === 'ultrafast') {
        if (!dedicated) throw new ApiError(503, 'ULTRAFAST_PROVIDER_MISSING', missingUltraFastMessage);
        list = [dedicated]; // Never fail over to a normal group with an UltraFast tier.
      } else {
        // Exclude dedicated keys even from normal failover, unless explicitly selected as current Codex.
        const requestedModel = model || currentCodex?.model || '';
        const normal = all.filter(p => p === currentCodex || (p.id !== codexFast.ultraFastProviderId && !isUltraFastGroup(p) && p.id !== codexFast.astraOnlyProviderId && !isOnlyAstraGroup(p)));
        list = candidates(route, model, settings.failoverEnabled, normal, anthropic, undefined, virtual.forcedMode === 'fast');
        if (codexFast.routeAstraToOnlyAstra && isAstraModel(requestedModel)) {
          if (!astraDedicated) throw new ApiError(503, 'ASTRA_ONLY_PROVIDER_MISSING', missingAstraOnlyMessage);
          if (!model) input = { ...input, model: requestedModel };
          list = [astraDedicated, ...(settings.failoverEnabled ? list.filter(p => p.id !== astraDedicated.id) : [])];
        }
      }
    } else list = candidates(route, model, settings.failoverEnabled, all, anthropic, target);
    const seen = new Set<string>();
    const desired = rule?.targetModel ?? (model || list[0]?.model || '');
    return list.filter((p, index) => {
      const scope = providerScope(p);
      if (seen.has(scope)) return false;
      if (index > 0 && !discovery) {
        if ((cooldowns.get(db)?.get(cooldownKey(p, model)) ?? 0) > Date.now()) return false;
        // 未声明目录的自定义供应商保持兼容，已声明目录的备用必须能处理目标型号。
        const requested = p.protocol === 'anthropic-messages' ? claudeModel(desired, p) : desired;
        if (requested && p.availableModels?.length && p.model !== requested && !p.availableModels.includes(requested)) return false;
      }
      seen.add(scope);
      return true;
    });
  }
  function prepare(p: Provider, i: number, translatedInput?: unknown[]) {
    // A virtual selection requests this exact base model, not a legacy -fast substitution.
    const preset = p.codexFastConfig ?? globalFast;
    const cfg = virtual.forcedMode ? { ...preset, strategy: 'tier_only' as const } : preset;
    const toClaude = p.protocol === 'anthropic-messages';
    const translated = !!target && p.protocol !== sourceProtocol;
    const modelOnPath = gemini ? rule?.targetModel ?? model : undefined;
    const baseModel = modelOnPath ?? (target ? rule!.targetModel : model || p.model || '');
    Object.assign(log, { providerId: p.id, providerName: p.name, appType: dsh || anthropic || target || native?.[1] ? client : p.appType, protocol: p.protocol, translatedFrom: translated ? sourceProtocol : undefined, failoverCount: i });
    log.phuketGroupId = isPhuketApiHost(p.baseUrl) ? p.phuketGroupId : undefined;
    log.phuketGroupName = log.phuketGroupId ? p.phuketGroupName : undefined;
    const countTokens = translated && route === '/v1/messages/count_tokens';
    const routedModel = target && !i ? baseModel : claudeModel(baseModel, p);
    const outgoing: Record<string, any> = countTokens ? input : translated ? (toClaude ? responsesToAnthropicRequest(translatedInput ? { ...input, input: translatedInput } : input, routedModel, headerIdentity) : anthropicToResponsesRequest(input, baseModel, p, cfg, headerIdentity))
      : dsh ? (rule && !gemini ? { ...input, model: baseModel } : { ...input })
      : gptRequest ? rewriteResponses(target ? { ...input, model: baseModel } : input, cfg, p, !!virtual.forcedMode || forcedMode === 'ultrafast', forcedMode)
      : anthropic ? { ...input, model: target ? routedModel : claudeModel(model, p) } : { ...input };
    const query = responses ? upstreamOriginalUrl.indexOf('?') : -1;
    const path = translated ? (toClaude ? '/v1/messages' : '/v1/responses') + (query === -1 ? '' : upstreamOriginalUrl.slice(query)) : gemini && rule
      ? upstreamOriginalUrl.replace(/^\/v1beta\/models\/[^/:?]+/, () => `/v1beta/models/${encodeURIComponent(rule.targetModel)}`) : upstreamOriginalUrl;
    const url = `${p.protocol === 'gemini-native' ? stripV1Beta(p.baseUrl) : stripV1(p.baseUrl)}${path}`;
    const stableIdentity = (typeof outgoing.prompt_cache_key === 'string' && outgoing.prompt_cache_key.trim())
      || headerIdentity
      || (typeof outgoing.client_metadata?.session_id === 'string' ? outgoing.client_metadata.session_id.trim() : '')
      || (i === 0 && responses && !translated && isOnlyAstraGroup(p) && isAstraModel(baseModel) && isPhuketApiHost(url) &&
        typeof outgoing.client_metadata?.thread_id === 'string' && /^[A-Za-z0-9._:-]{1,128}$/.test(outgoing.client_metadata.thread_id)
        ? outgoing.client_metadata.thread_id : '')
      || (req.method === 'POST' && !toClaude && (responses || translated)
        ? deriveConversationCacheKey(typeof outgoing.instructions === 'string' ? outgoing.instructions : '', outgoing.input)
        : undefined);
    const body = req.method === 'POST' && !toClaude && (responses || translated) ? withPhuketResponsesIdentity(outgoing, url, stableIdentity) : outgoing;
    const endpoint = new URL(url);
    if (isLoopbackUrl(endpoint) && Number(endpoint.port || (endpoint.protocol === 'https:' ? 443 : 80)) === settings.port) throw conflict('A provider must not point back to the proxy.');
    const headers: Record<string, string> = toClaude ? {
      ...(translated
        ? {
            'user-agent': 'claude-cli/2.1.0 (external, cli)',
            ...(stableIdentity ? { 'x-claude-code-session-id': stableIdentity } : {}),
          }
        : pickSafeHeaders(k => req.get(k), SAFE_ANTHROPIC_CLIENT_HEADERS)),
      'x-api-key': p.apiKey,
      'anthropic-version': (!translated && req.get('anthropic-version')) || '2023-06-01',
    } : {
      ...(p.protocol !== 'gemini-native' ? pickSafeHeaders(k => req.get(k), SAFE_OPENAI_CLIENT_HEADERS) : {}),
      Authorization: `Bearer ${p.apiKey}`,
      ...(p.protocol === 'gemini-native' ? { 'x-goog-api-key': p.apiKey } : {}),
    };
    if (i > 0) {
      delete headers['x-codex-turn-state'];
      delete headers['x-codex-routing-hint'];
    }
    if (!toClaude && p.protocol !== 'gemini-native' && (responses || translated) && stableIdentity && !headers['session_id'] && !headers['session-id']) {
      headers['session_id'] = stableIdentity;
    }
    if (!readOnly) headers['content-type'] = req.get('content-type') || 'application/json';
    if (req.get('accept')) headers.accept = req.get('accept')!;
    if (translated) headers.accept = input.stream ? 'text/event-stream' : 'application/json';
    const retryModel = !dsh && !toClaude && (gptRequest || translated) ? hybridBase(baseModel, cfg, resolveRequestSpeedMode(body.service_tier, cfg)) : undefined;
    function updateModelLog() {
      log.effectiveModel = modelOnPath ?? (body.model || baseModel); log.serviceTier = ['default','auto','priority','fast','ultrafast','flex'].includes(body.service_tier) ? body.service_tier as ServiceTier : undefined;
    }
    return { countTokens, toClaude, translated, modelOnPath, baseModel, url, body, headers, retryModel, updateModelLog };
  }
  return { log, all, input, model, localNames, discovery, googleDiscovery, gemini, dsh, anthropic, responses, cacheSession, prepare, selectProviders };
}

export function recordInferenceLog(db: SwitchDb, log: ProxyRequestLog, all: Provider[], metrics: StreamMetrics, start: number) {
  const safe = (v: string) => all.reduce((text, p) => p.apiKey ? text.replaceAll(p.apiKey, '[REDACTED]') : text, redactRecognizable(v));
  log.model = safe(log.model); log.effectiveModel = safe(log.effectiveModel); if (log.providerName) log.providerName = safe(log.providerName);
  if (log.phuketGroupName) log.phuketGroupName = safe(log.phuketGroupName);
  if (log.error) log.error = safe(log.error);
  log.outcome = log.statusCode === 499 ? 'cancelled' : log.outcome ?? (log.statusCode >= 400 ? 'failed' : metrics.terminal);
  if (log.streaming && log.outcome !== 'cancelled' &&
      (log.outcome === 'truncated' || (log.statusCode >= 400 && !metrics.terminal && metrics.hasOutput))) log.streamInterrupted = true;
  db.addLog({ ...log, firstTokenMs:metrics.firstTokenMs, actualServiceTier: metrics.actualServiceTier, latencyMs: elapsed(start), ttftMs: metrics.firstTokenMs ?? metrics.firstByteMs,
    inputTokens: metrics.inputTokens, cachedTokens: metrics.cachedTokens, outputTokens: metrics.outputTokens, totalTokens: metrics.totalTokens, cacheHitRatePct: metrics.cacheHitRatePct }, log.phuketGroupId ? billingOwners.get(log) : undefined);
}
