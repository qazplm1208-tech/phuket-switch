import { createHash, randomUUID } from 'node:crypto';
import { DEFAULT_SERVER_PORT, MODEL_SLUG, isUltraFastGroup, providerModelNames } from '../shared/constants.js';
import { canDiagnose, canMark, nativeModel } from '../shared/nativeCache.js';
import type { CacheProbeResult, NativeCacheOption, NativeCacheProfile, NativeCacheSettings, NativeCacheTarget, Provider } from '../shared/types.js';
import { conflict, isPhuketApiHost, now, stripV1, withPhuketResponsesIdentity } from './common.js';
import type { SavedCacheProfile as Saved, SwitchDb } from './db.js';
import { readJson } from './httpClient.js';
import { StreamMetrics, rejectedCacheField } from './streamMetrics.js';
import { adaptiveFetch, isLoopbackUrl } from './upstreamTransport.js';
import { sseFrames } from './translatedSse.js';

const probes = new WeakSet<SwitchDb>();
const pauseMs = 24 * 60 * 60_000;

export function acceptsNativeCache(p: Provider, model: string) {
  return p.protocol === 'openai-responses' && !isUltraFastGroup(p) && model.length <= 256 &&
    MODEL_SLUG.test(model) && nativeModel(model);
}

// 同名供应商或更换地址、凭据、分组后，不沿用另一条线路的检测结论。
export function cacheScope(p: Provider) {
  return createHash('sha256').update(JSON.stringify([p.id, p.protocol, p.phuketGroupId, stripV1(p.baseUrl), p.apiKey])).digest('hex');
}
const same = (a: NativeCacheTarget, b: NativeCacheTarget) => a.providerId === b.providerId && a.model === b.model;
// 仅明确拒绝的参数暂停一天。到期后随下次正常请求恢复，不定时发起模型探测。
function resume(profile: Saved): Saved {
  if (!profile.paused?.length) return profile;
  const ready = profile.paused.filter(k => (profile.resumeAt?.[k] ?? Infinity) <= Date.now());
  if (!ready.length) return profile;
  const next = { ...profile, resumeAt: { ...profile.resumeAt }, paused: profile.paused.filter(k => !ready.includes(k)) };
  for (const k of ready) { next[k] = true; delete next.resumeAt[k]; }
  return next;
}
function publicProfile(saved: Saved, provider: Provider): NativeCacheProfile {
  const active = resume(saved);
  const { scope: _private, manual: _manual, ...profile } = active;
  return { ...profile, ...cacheExtensions(provider, active) };
}
function save(db: SwitchDb, next: Saved, provider: Provider) {
  const list = db.state('nativeCacheProfiles').filter(v => !same(v, next));
  db.setState('nativeCacheProfiles', [...list, next]);
  return publicProfile(next, provider);
}
export function cacheProfiles(db: SwitchDb) {
  const providers = new Map(db.providers().map(p => [cacheScope(p), p]));
  return db.state('nativeCacheProfiles').flatMap(profile => {
    const provider = providers.get(profile.scope);
    return provider?.id === profile.providerId ? [publicProfile(profile, provider)] : [];
  });
}
export function cacheProfile(db: SwitchDb, scope: string, model: string) {
  const saved = db.state('nativeCacheProfiles').find(p => p.scope === scope && p.model === model);
  return saved && resume(saved);
}

// 旧版手动设置必写 sessionKey，且不含检测时间和暂停记录。旧的自动默认值不是手动授权。
function manualOverride(policy?: Saved) {
  return policy?.manual ?? (!!policy && policy.sessionKey !== undefined && !policy.checkedAt && !policy.paused);
}
// 普通缓存读写不代表上游支持对照或显式断点。两项分别沿用同一分组、凭据及模型的检测结论。
export function cacheExtensions(provider: Provider, policy?: Saved) {
  const needsProof = isPhuketApiHost(provider.baseUrl) && !manualOverride(policy);
  return {
    diagnostics: policy?.diagnostics !== false && (!needsProof || canDiagnose(policy)),
    breakpoints: policy?.breakpoints !== false && (!needsProof || canMark(policy)),
  };
}
function selected(db: SwitchDb, target: NativeCacheTarget) {
  const provider = db.provider(target.providerId);
  if (!acceptsNativeCache(provider, target.model) || !providerModelNames(provider).includes(target.model)) {
    throw conflict('请选择普通 OpenAI Responses 供应商及其可用的 GPT-5.6 或更新模型。');
  }
  return provider;
}
export function setCacheProfile(db: SwitchDb, settings: NativeCacheSettings) {
  const provider = selected(db, settings);
  const scope = cacheScope(provider), current = cacheProfile(db, scope, settings.model);
  // 明确设置可以关闭默认策略或提前恢复。设置本身不得产生收费请求。
  const sessionKey = settings.sessionKey ?? (settings.diagnostics || settings.breakpoints);
  return save(db, { ...current, ...settings, sessionKey, scope, manual: true, paused: undefined, resumeAt: undefined }, provider);
}
export function pauseCacheOption(db: SwitchDb, providerId: string, scope: string, model: string, option: NativeCacheOption) {
  const provider = db.providers().find(p => p.id === providerId);
  if (!provider || cacheScope(provider) !== scope || !acceptsNativeCache(provider, model)) return;
  const profile: Saved = cacheProfile(db, scope, model) ?? { providerId, scope, model, diagnostics: true, breakpoints: true, manual: false };
  if (profile[option] === false) return;
  save(db, { ...profile, manual: manualOverride(profile), [option]: false, paused: [...(profile.paused ?? []), option],
    resumeAt: { ...profile.resumeAt, [option]: Date.now() + pauseMs } }, provider);
}

async function sample(url: URL, p: Provider, body: Record<string, any>, session: string, send: typeof fetch, lastTurn?: string) {
  const result: CacheProbeResult = { status: 0 };
  const signal = AbortSignal.timeout(60_000);
  const metrics = new StreamMetrics(performance.now());
  let turn: string | undefined;
  try {
    const response = await adaptiveFetch(url, {
      method: 'POST', signal, redirect: 'error',
      headers: { Authorization: 'Bearer ' + p.apiKey, 'content-type': 'application/json', session_id: session, thread_id: session,
        ...(lastTurn && { 'x-codex-turn-state': lastTurn }) },
      body: JSON.stringify(withPhuketResponsesIdentity({ ...body, prompt_cache_key: session }, url.href, session)),
    }, send);
    result.status = response.status;
    const token = response.headers.get('x-codex-turn-state');
    if (token && token.length <= 8192) turn = token;
    if (!response.ok) {
      const error = await readJson(response, 32 * 1024).catch(() => undefined);
      result.problem = [400, 422].includes(response.status) && rejectedCacheField(error) ? 'rejected' : 'http';
    } else if (response.body && /text\/event-stream/i.test(response.headers.get('content-type') ?? '')) {
      for await (const event of sseFrames(response.body, 2 * 1024 * 1024, () => {})) {
        metrics.observe(event);
        if (metrics.terminal) break;
      }
    } else metrics.observe(await readJson(response, 2 * 1024 * 1024));
    if (!result.problem && metrics.rejectedOption) result.problem = 'rejected';
    if (!result.problem && (metrics.failed || metrics.terminal !== 'completed')) result.problem = 'incomplete';
    if (!result.problem) {
      result.input = metrics.inputTokens ?? undefined;
      result.cached = metrics.cachedTokens ?? undefined;
      result.written = metrics.writeTokens;
      result.output = metrics.outputTokens ?? undefined;
      result.tier = metrics.actualServiceTier;
      result.diagnostic = metrics.diagnostic;
    }
  } catch { result.problem = signal.aborted ? 'timeout' : 'network'; }
  return { result, id: result.problem ? undefined : metrics.responseId, turn };
}

// 检测与用户对话分离。仅用户主动发起，不重试、不走备用分组、不使用聊天内容。
export async function checkCacheProfile(db: SwitchDb, target: NativeCacheTarget, send: typeof fetch = fetch) {
  const provider = selected(db, target);
  if (probes.has(db)) throw conflict('已有缓存检测正在进行，请等待完成。');
  const scope = cacheScope(provider);
  const url = new URL(stripV1(provider.baseUrl) + '/v1/responses');
  const port = Number(url.port || (url.protocol === 'https:' ? 443 : 80));
  if ((isLoopbackUrl(url) || url.hostname === '0.0.0.0' || url.hostname === '[::]') &&
      (port === db.state('proxySettings').port || port === Number(process.env.PHUKET_SWITCH_PORT || DEFAULT_SERVER_PORT))) {
    throw conflict('检测地址不能指向本地代理或管理服务。');
  }
  probes.add(db);
  try {
    const first = randomUUID();
    const ask = (id: string, marker = false, compare?: string, lastTurn?: string) => {
      if (cacheScope(db.provider(provider.id)) !== scope) throw conflict('检测期间供应商已变更，请重新检测。');
      const prefix = { type: 'input_text', text: '缓存兼容性测试 ' + id + '\n' + ' red green blue yellow white black orange purple'.repeat(170),
        ...(marker && { prompt_cache_breakpoint: { mode: 'explicit' } }) };
      // 只有独立的第三个合成样本关闭隐式写入，并保留一段明显的未标记后缀。
      // 若上游忽略断点而按整段写入，就不能据此开启真实请求的附加断点。
      const suffix = marker ? ' alpha beta gamma delta'.repeat(40) + '\n只回答 OK。' : '只回答 OK。';
      return sample(url, provider, {
        model: target.model, store: false, stream: false, max_output_tokens: 128,
        input: [{ role: 'developer', content: [prefix] }, { role: 'user', content: [{ type: 'input_text', text: suffix }] }],
        ...(compare && { prompt_cache_options: { comparison_response_id: compare } }),
        ...(marker && { prompt_cache_options: { mode: 'explicit' } }),
      }, id, send, lastTurn);
    };
    const base = await ask(first);
    let comparison: CacheProbeResult | undefined, marker: CacheProbeResult | undefined;
    if (!base.result.problem) {
      comparison = base.id ? (await ask(first, false, base.id, base.turn)).result : { status: 0, problem: 'no_id' };
      if (!comparison.problem || comparison.problem === 'rejected' || comparison.problem === 'no_id' || [400,422].includes(comparison.status)) {
        marker = (await ask(randomUUID(), true)).result;
      }
    }
    if (cacheScope(db.provider(provider.id)) !== scope) throw conflict('供应商已变更，未应用旧的检测结果。');
    const old = cacheProfile(db, scope, target.model);
    const profile: Saved = { ...target, scope, checkedAt: now(), baseline: base.result, comparison, marker, manual: manualOverride(old),
      diagnostics: old?.diagnostics ?? true, breakpoints: old?.breakpoints ?? true, sessionKey: old?.sessionKey ?? true };
    if (old?.paused?.includes('sessionKey')) {
      profile.paused = ['sessionKey'];
      profile.resumeAt = { sessionKey: old.resumeAt?.sessionKey ?? Date.now() + pauseMs };
    }
    for (const option of ['diagnostics','breakpoints'] as const) {
      const sample = option === 'diagnostics' ? comparison : marker;
      if (old?.paused?.includes(option)) {
        if (option === 'diagnostics' ? canDiagnose(profile) : canMark(profile)) profile[option] = true;
        else {
          (profile.paused ??= []).push(option);
          (profile.resumeAt ??= {})[option] = old.resumeAt?.[option] ?? Date.now() + pauseMs;
        }
      }
      if (profile[option] && sample?.problem === 'rejected') {
        profile[option] = false;
        (profile.paused ??= []).push(option);
        (profile.resumeAt ??= {})[option] = Date.now() + pauseMs;
      }
    }
    return save(db, profile, provider);
  } finally { probes.delete(db); }
}
