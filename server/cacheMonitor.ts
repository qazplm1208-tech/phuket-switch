import { createHash, randomBytes } from 'node:crypto';
import { isAstraModel, isOnlyAstraGroup } from '../shared/constants.js';
import type { CacheSignal, NativeCacheTrace, Provider, ProxyRequestLog, ServiceTier } from '../shared/types.js';
import { isPhuketApiHost, isRecord, own } from './common.js';
import type { SwitchDb } from './db.js';
import { acceptsNativeCache, cacheExtensions, cacheProfile, cacheScope, pauseCacheOption } from './nativeCache.js';
import { hasInferenceResult, rejectedCacheField, streamCacheRejection, type StreamMetrics } from './streamMetrics.js';

type Body = Record<string, any>;
type Point = { item: number; part: number; hash: string };
interface Frame {
  ordinal: number;
  providerId: string;
  time: number;
  scope: string;
  model: string;
  reportedModel?: string;
  responseId?: string;
  responseHash?: string;
  tier?: ServiceTier;
  transport?: ProxyRequestLog['upstreamTransport'];
  input?: number;
  cached?: number;
  cacheKey: string;
  windowHash?: string;
  filledKey?: boolean;
  tools: string;
  options?: string;
  request?: string;
  inputHash?: string;
  inputCount?: number;
  compaction?: string;
  points: Point[];
}
const sessions = new WeakMap<SwitchDb, Map<string, Frame>>();
const salt = randomBytes(32);
const hash = () => createHash('sha256').update(salt);
const fingerprint = (v: unknown) => hash().update(JSON.stringify(v) ?? '').digest('hex');
const lifetime = 30 * 60_000;
let next = 0;
export function clearCacheMonitor(db: SwitchDb) { sessions.delete(db); }

// 会话标识只用于进程内关联，不能用可能跨用户共享的 prompt_cache_key 猜测上轮响应。
export function sessionFingerprint(header: string | undefined, thread: string | undefined, metadata: unknown) {
  const meta = own(metadata);
  const ids = [header, thread, meta.session_id, meta.thread_id].flatMap(v =>
    typeof v === 'string' && v.trim() ? [v.trim()] : []);
  // 只用客户端明确提供的会话标识。跨重启保持一致，不能从消息文字猜测对话归属。
  return ids.length ? createHash('sha256').update(JSON.stringify([...new Set(ids)])).digest('hex') : undefined;
}

function astraSessionKey(provider: Provider, model: string, client: string, session: string) {
  // 不包含 API 密钥和正文，按供应商、分组、模型、客户端和会话分开。
  const scope = ['ps-astra-v1', provider.id, provider.phuketGroupId, model, client, session];
  return 'ps_' + createHash('sha256').update(JSON.stringify(scope)).digest('hex').slice(0, 32);
}

function hasBreakpoint(input: unknown) {
  return Array.isArray(input) && input.some(v => isRecord(v) && (v.prompt_cache_breakpoint != null ||
    (Array.isArray(v.content) && v.content.some((part: unknown) => isRecord(part) && part.prompt_cache_breakpoint != null))));
}

// Codex 压缩后会为同一份工具清单重新分配外层编号。只在本地比较时忽略它，
// 保留工具定义、顺序、嵌套 id 和消息位置。转发与重试始终使用原始输入。
function inputForComparison(input: unknown) {
  if (!Array.isArray(input)) return input;
  let copy: unknown[] | undefined;
  for (const [index, item] of input.entries()) {
    if (!isRecord(item) || item.type !== 'additional_tools' || !Array.isArray(item.tools) || !Object.hasOwn(item, 'id')) continue;
    const { id: _trackingId, ...definition } = item;
    copy ??= input.slice();
    copy[index] = definition;
  }
  return copy ?? input;
}

// 仅标注已有文本块。连续摘要覆盖该块之前的内容，前面的数据一变，后面的块也不再复用。
function prefixPoints(input: unknown) {
  const points: Point[] = [];
  if (!Array.isArray(input)) return points;
  const prefix = hash();
  for (const [i, item] of input.entries()) {
    if (!isRecord(item) || i >= 32) break;
    if (item.type === 'additional_tools') { prefix.update(JSON.stringify(item)); continue; }
    if (!['developer', 'user'].includes(item.role) || (item.type && item.type !== 'message') || !Array.isArray(item.content)) break;
    const { content, ...rest } = item;
    prefix.update(JSON.stringify(rest));
    for (const [j, part] of content.entries()) {
      if (!isRecord(part) || part.type !== 'input_text' || typeof part.text !== 'string') return points;
      prefix.update(JSON.stringify(part));
      // 单块独立判长，避免长文后重复的“继续”等短句变成新的计费断点。词元门槛由上游判断。
      if (part.text.length >= 1024) points.push({ item: i, part: j, hash: prefix.copy().digest('hex') });
      if (points.length >= 32) return points;
    }
  }
  return points;
}
function mark(body: Body, p: Point) {
  const input = body.input.slice(), item = input[p.item], content = item.content.slice();
  content[p.part] = { ...content[p.part], prompt_cache_breakpoint: { mode: 'explicit' } };
  input[p.item] = { ...item, content };
  return { ...body, input };
}
function stripComparison(body: Body) {
  if (!isRecord(body.prompt_cache_options) || !Object.hasOwn(body.prompt_cache_options, 'comparison_response_id')) return body;
  const { prompt_cache_options, ...rest } = body;
  const { comparison_response_id: _id, ...other } = prompt_cache_options;
  if (Object.keys(other).length) rest.prompt_cache_options = other;
  return rest;
}
function add(trace: NativeCacheTrace, signal: CacheSignal) {
  if (!trace.signals.includes(signal)) trace.signals.push(signal);
}

// 只检查第一个数据事件，忽略心跳。undefined 表示片段尚未完整，null 表示必须直接透传。
function firstEvent(fragment: string, ended: boolean): Body | undefined | null {
  const frames = fragment.split(/\r\n\r\n|\n\n|\r\r/);
  if (!ended) frames.pop();
  for (const frame of frames) {
    const lines = frame.split(/\r\n|\r|\n/);
    const name = lines.find(line => line.startsWith('event:'))?.slice(6).trim();
    const data = lines.filter(line => line.startsWith('data:')).map(line => line.slice(5).trimStart()).join('\n');
    if (!data && !name) continue;
    if ((name && name !== 'error') || !data || data.trim() === '[DONE]') return null;
    const item: unknown = JSON.parse(data);
    if (!isRecord(item) || (item.type && item.type !== 'error' && !item.error)) return null;
    return item.type === 'error' || isRecord(item.error) || name === 'error' ? item : null;
  }
  return ended ? null : undefined;
}

// 大型音视频或超长正文只记录上游给出的数字，避免为了诊断再复制整份负载。
function withinBudget(input: unknown) {
  let budget = 2 * 1024 * 1024, items = 50_000;
  function count(value: unknown, depth: number): boolean {
    if (--items < 0 || depth > 40) return false;
    if (typeof value === 'string') return (budget -= value.length) >= 0;
    if (Array.isArray(value)) return value.every(v => count(v, depth + 1));
    if (isRecord(value)) {
      for (const k in value) if (Object.hasOwn(value, k) && !count(value[k], depth + 1)) return false;
    }
    return true;
  }
  return count(input, 0);
}

export class CacheMonitor {
  private readonly ordinal = ++next;
  private readonly history: Map<string, Frame>;
  private frame?: Frame;
  private previous?: Frame;
  private trackId = false;
  private blocked = new Set<string>();

  constructor(private readonly db: SwitchDb, private readonly log: ProxyRequestLog, private readonly session: string | undefined, private readonly logging: boolean) {
    this.history = sessions.get(db) ?? new Map();
    sessions.set(db, this.history);
  }

  // 每次实际尝试都从客户端原始请求生成发送副本，不污染 WS 的历史或备用供应商。
  prepare(provider: Provider, original: Body, switched = false, allowInjection = true): Body {
    delete this.log.nativeCache;
    this.frame = this.previous = undefined;
    this.trackId = false;
    let body = switched ? stripComparison(original) : original;
    const model = typeof body.model === 'string' ? body.model : '';
    const opts = own(body.prompt_cache_options);
    if (!model || body.generate === false || opts.prewarm === true) return body;
    const scope = cacheScope(provider);
    // 不需要人工开关或额外探测。恢复请求不再附加断点和对照参数。
    const enabled = allowInjection && !switched &&
      body.service_tier !== 'ultrafast' && acceptsNativeCache(provider, model);
    const policy = enabled && this.session ? cacheProfile(this.db, scope, model) : undefined;
    const extensions = enabled && cacheExtensions(provider, policy);
    const diagnostic = extensions && extensions.diagnostics && !this.blocked.has('diagnostics');
    const breakpoint = extensions && extensions.breakpoints && !this.blocked.has('breakpoints');
    const astraGroup = isAstraModel(model) && isOnlyAstraGroup(provider) && isPhuketApiHost(provider.baseUrl);
    const candidate = enabled && astraGroup && this.session && policy?.sessionKey !== false &&
      !this.blocked.has('sessionKey') && !Object.hasOwn(body, 'prompt_cache_key')
      ? astraSessionKey(provider, model, this.log.appType, this.session) : undefined;
    if (!this.logging && !diagnostic && !breakpoint && !candidate && !this.blocked.size) return body;
    const last = this.session ? this.history.get(this.session) : undefined;
    const previous = this.previous = last && Date.now() - last.time < lifetime && last.ordinal < this.ordinal ? last : undefined;
    // 压缩后的窗口从新基线开始。只保留本次进程内的摘要，不改会话键。
    const windowId = body.client_metadata?.['x-codex-window-id'];
    const windowHash = typeof windowId === 'string' && windowId.length > 0 && windowId.length <= 192 ? fingerprint(windowId) : undefined;
    const changedWindow = previous?.windowHash !== undefined && windowHash !== undefined && previous.windowHash !== windowHash;
    const sameRoute = previous && !changedWindow && previous.scope === scope && previous.model === model;
    // 若上轮已接受同一自动键，只撤掉被拒的附加选项，避免恢复时丢失已复用的会话前缀。
    const key = candidate && (!this.blocked.size || sameRoute && previous.filledKey && previous.cacheKey === fingerprint(candidate))
      ? candidate : undefined;
    const trace: NativeCacheTrace = { diagnostic: 'off', breakpoint: 'off', signals: [],
      continuity: !this.session ? 'anonymous' : previous ? 'same' : last && Date.now() - last.time >= lifetime ? 'expired' : 'first' };
    this.log.nativeCache = trace;
    if (changedWindow) add(trace, 'compacted');
    if (key) {
      body = { ...body, prompt_cache_key: key };
      trace.sessionKey = 'added';
    } else if (Object.hasOwn(body, 'prompt_cache_key')) trace.sessionKey = 'client';
    if (this.blocked.has('sessionKey')) trace.sessionKey = 'rejected';
    if (previous?.responseHash && typeof body.previous_response_id === 'string') {
      if (fingerprint(body.previous_response_id) === previous.responseHash) trace.continuity = 'linked';
      else { trace.continuity = 'branch'; add(trace, 'branch'); }
    }
    if (previous && previous.scope !== scope) add(trace, 'provider');
    if (previous && previous.model !== model) add(trace, 'model');
    const comparable = !body.previous_response_id && !body.conversation && !body.prompt &&
      !!this.session && withinBudget(body);
    const clientMark = hasBreakpoint(body.input) || opts.mode === 'explicit';
    const comparison = comparable ? inputForComparison(body.input) : undefined;
    const parts = Array.isArray(comparison) ? comparison : [];
    const frame: Frame = {
      providerId: provider.id, scope, model, time: Date.now(), ordinal: this.ordinal,
      cacheKey: fingerprint(body.prompt_cache_key), filledKey: !!key, windowHash,
      tools: comparable ? fingerprint([body.tools, ...parts.filter((v: unknown) => isRecord(v) && v.type === 'additional_tools')]) : '',
      points: breakpoint && comparable && !clientMark ? prefixPoints(comparison) : [],
    };
    if (frame.points.length) frame.options = fingerprint([body.instructions, body.tool_choice, body.parallel_tool_calls,
      body.text, body.reasoning, body.service_tier]);
    this.frame = frame;
    if (this.logging && comparable && this.session) {
      // 排除会随每轮变化的传输元数据。只保存加盐摘要，不保存正文或可复用的身份信息。
      frame.inputCount = Array.isArray(body.input) ? parts.length : undefined;
      frame.inputHash = fingerprint([body.instructions, comparison]);
      // 计数异常仍只在原始输入完全相同的请求之间判断。
      frame.request = fingerprint([model, body.instructions, body.input, body.tools, body.tool_choice,
        body.reasoning, body.text, body.parallel_tool_calls, body.service_tier, body.prompt_cache_key]);
      const compacted = parts.filter((v: unknown) => isRecord(v) && ['compaction','context_compaction'].includes(v.type));
      if (compacted.length) {
        frame.compaction = fingerprint(compacted);
        if (frame.compaction !== previous?.compaction) add(trace, 'compacted');
      }
      // 新增的尾部消息不是历史变动。只对照上一轮已发送的输入范围。
      if (sameRoute && previous.inputHash && frame.inputHash !== previous.inputHash) {
        const n = previous.inputCount;
        if (n === undefined || parts.length <= n ||
            fingerprint([body.instructions, parts.slice(0, n)]) !== previous.inputHash) add(trace, 'prefix');
      }
      if (sameRoute && previous.tools && previous.tools !== frame.tools) add(trace, 'tools');
    }
    if (sameRoute && previous.cacheKey !== frame.cacheKey) add(trace, 'cache_key');
    let outgoing = body;
    this.trackId = !!this.session && diagnostic;
    if (Object.hasOwn(opts,'comparison_response_id')) trace.diagnostic = 'client';
    else if (diagnostic && !this.blocked.size) {
      if (!this.session) trace.diagnostic = 'anonymous';
      else if (sameRoute && previous.cacheKey === frame.cacheKey && previous.responseId &&
          (body.prompt_cache_options === undefined || isRecord(body.prompt_cache_options))
          && (!body.previous_response_id || body.previous_response_id === previous.responseId)) {
        outgoing = { ...outgoing, prompt_cache_options: { ...opts, comparison_response_id: previous.responseId } };
        trace.diagnostic = 'sent';
      } else trace.diagnostic = 'baseline';
    }
    if (clientMark) trace.breakpoint = 'client';
    else if (breakpoint && !this.blocked.size) {
      const point = sameRoute && (previous.input ?? 0) >= 1024
        ? frame.points.findLast(p => previous.points.some(old => old.hash === p.hash)) : undefined;
      if (!this.session || !frame.points.length || (opts.mode && opts.mode !== 'implicit') ||
          (opts.ttl && opts.ttl !== '30m') || (body.prompt_cache_options !== undefined && !isRecord(body.prompt_cache_options))) {
        trace.breakpoint = 'skipped';
      } else if (!point || !sameRoute || previous.tools !== frame.tools || previous.cacheKey !== frame.cacheKey ||
          previous.options !== frame.options) {
        trace.breakpoint = 'waiting';
      } else {
        outgoing = mark(outgoing, point);
        trace.breakpoint = 'added';
      }
    }
    if (this.blocked.has('diagnostics')) trace.diagnostic = 'rejected';
    if (this.blocked.has('breakpoints')) trace.breakpoint = 'rejected';
    return outgoing;
  }

  // 仅对我们添加且明确被拒的选项降级；保留客户端指定的字段。
  reject(error: unknown) {
    if (hasInferenceResult(error)) return false;
    return this.pause(rejectedCacheField(error));
  }

  rejectFirstEvent(event: Body) {
    if (hasInferenceResult(event) || (event.type && event.type !== 'error' && !isRecord(event.error))) return false;
    return this.pause(streamCacheRejection(event));
  }

  private pause(option: StreamMetrics['rejectedOption']) {
    const trace = this.log.nativeCache;
    if (!option || !trace || !this.frame || this.blocked.has(option)) return false;
    if (option === 'diagnostics' && trace.diagnostic !== 'sent') return false;
    if (option === 'breakpoints' && trace.breakpoint !== 'added') return false;
    if (option === 'sessionKey' && trace.sessionKey !== 'added') return false;
    this.blocked.add(option);
    pauseCacheOption(this.db, this.frame.providerId, this.frame.scope, this.frame.model, option);
    if (option === 'diagnostics') trace.diagnostic = 'rejected';
    else if (option === 'breakpoints') trace.breakpoint = 'rejected';
    else trace.sessionKey = 'rejected';
    // 一次请求最多做一次参数降级。
    return this.blocked.size === 1;
  }

  async rejectedResponse(response: Response, touch: () => void) {
    const trace = this.log.nativeCache;
    if (!trace || (trace.diagnostic !== 'sent' && trace.breakpoint !== 'added' && trace.sessionKey !== 'added')) return false;
    const type = response.headers.get('content-type') ?? '';
    const stream = /text\/event-stream/i.test(type), refused = [400, 422].includes(response.status);
    if (!refused && (response.status !== 200 || !stream && !/application\/json/i.test(type))) return false;
    if (!stream && Number(response.headers.get('content-length')) > 65_536) return false;
    // 仅窥看原始响应的有界副本。非参数错误的每一字节（包括换行、心跳）都保持原样。
    const reader = response.clone().body?.getReader();
    if (!reader) return false;
    let bytes = 0, fragment = '', ended = false;
    const decoder = new TextDecoder();
    try {
      for (;;) {
        const { value, done } = await reader.read();
        ended = done;
        if (!done) {
          touch();
          if ((bytes += value.byteLength) > 65_536) return false;
        }
        fragment += decoder.decode(value, { stream: !done });
        if (stream) {
          const event = firstEvent(fragment, done);
          if (event !== undefined) return !!event && (refused ? this.reject(event) : this.rejectFirstEvent(event));
        }
        if (done) break;
      }
      const error: unknown = JSON.parse(fragment);
      return refused ? this.reject(error) : isRecord(error) && (isRecord(error.error) || error.type === 'error') && this.rejectFirstEvent(error);
    } catch { return false; }
    finally {
      // tee 的另一路即将转发给调用方，不能在此等待两路全部关闭。
      if (!ended) void reader.cancel().catch(() => {});
      reader.releaseLock();
    }
  }

  finish(metrics: StreamMetrics) {
    const trace = this.log.nativeCache, frame = this.frame, previous = this.previous;
    if (!trace || !frame) return;
    // 已进入流式交付时，保留原始失败事件，仅对之后的请求暂停相关选项。
    if (metrics.rejectedOption) this.pause(metrics.rejectedOption);
    trace.result = metrics.diagnostic;
    trace.writeTokens = metrics.writeTokens;
    if (this.log.failoverCount > 0) add(trace, 'failover');
    if (this.log.fallbackReason?.startsWith('ws_')) add(trace, 'ws_fallback');
    const actual = metrics.actualServiceTier, requested = this.log.serviceTier;
    if (requested && actual && requested !== actual && !(requested === 'priority' && actual === 'fast')) add(trace, 'tier_mismatch');
    if (metrics.failed || this.log.statusCode < 200 || this.log.statusCode >= 300 || (metrics.terminal && metrics.terminal !== 'completed') ||
        (this.log.outcome && this.log.outcome !== 'completed')) return;
    frame.input = metrics.inputTokens ?? undefined;
    frame.cached = metrics.cachedTokens ?? undefined;
    frame.transport = this.log.upstreamTransport;
    frame.tier = actual;
    frame.reportedModel = metrics.reportedModel;
    frame.time = Date.now();
    if (metrics.terminal === 'completed' && metrics.responseId) {
      if (this.trackId) frame.responseId = metrics.responseId;
      if (this.logging) frame.responseHash = fingerprint(metrics.responseId);
    }
    if (previous) {
      trace.previousTier = previous.tier;
      trace.previousTransport = previous.transport;
      trace.previousInput = previous.input;
      trace.previousCached = previous.cached;
      if (previous.tier && actual && previous.tier !== actual) add(trace, 'tier');
      if (previous.transport && frame.transport && previous.transport !== frame.transport) add(trace, 'transport');
      if (previous.reportedModel && frame.reportedModel && previous.reportedModel !== frame.reportedModel) add(trace, 'model');
      if (frame.request && frame.request === previous.request && frame.input && previous.input && frame.input !== previous.input) add(trace, 'metering');
      if (previous.cached && frame.cached === 0) add(trace, 'lost_read');
    }
    if (!this.session || (!this.logging && !this.trackId && !frame.points.length && !frame.filledKey)) return;
    if ((this.history.get(this.session)?.ordinal ?? 0) > this.ordinal) return;
    this.history.delete(this.session);
    this.history.set(this.session, frame);
    if (this.history.size > 512) this.history.delete(this.history.keys().next().value!);
  }
}
