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
  context?: string;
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
  const id = (v: unknown) => typeof v === 'string' ? v.trim() : '';
  const sid = id(header), tid = id(thread), ms = id(meta.session_id), mt = id(meta.thread_id);
  // 来源可变，角色不变。冲突时保留各自位置，不把两个线程折叠到共享的会话上。
  const ids = (sid && ms && sid !== ms) || (tid && mt && tid !== mt)
    ? [sid, ms, tid, mt] : [...new Set([sid || ms, tid || mt].filter(Boolean))];
  return ids.length ? createHash('sha256').update(JSON.stringify(ids)).digest('hex') : undefined;
}

// 仅用于本地历史和脱敏日志。上游缓存键仍使用原始会话指纹。
export function responseHistoryKey(client: string, session: string | undefined) {
  return session && client + ':' + session;
}

function astraSessionKey(provider: Provider, model: string, client: string, session: string) {
  // 不包含 API 密钥和正文，按供应商、分组、模型、客户端和会话分开。
  const scope = ['ps-astra-v1', provider.id, provider.phuketGroupId, model, client, session];
  return 'ps_' + createHash('sha256').update(JSON.stringify(scope)).digest('hex').slice(0, 32);
}

// 空串表示本地上下文；外置会话只留加盐摘要。无法确定范围时，当前轮和下一轮均不自动跨界比较。
function inputHints(body: Body, identified: boolean) {
  const { input, conversation } = body;
  let context: string | undefined;
  if (conversation == null) context = '';
  else if (body.previous_response_id == null) {
    const id = isRecord(conversation) && Object.keys(conversation).length === 1 ? conversation.id : conversation;
    if (typeof id === 'string' && /^[A-Za-z0-9._:-]{1,512}$/.test(id)) context = fingerprint(id);
  }
  if (body.prompt != null || (Array.isArray(input) ? input.length > 50_000 : input != null && typeof input !== 'string')) context = undefined;
  let marked = false;
  const compacted: Body[] = [];
  // 与客户端断点共用一次顶层遍历，不为判定压缩边界再次序列化整份输入。
  if (Array.isArray(input)) for (const item of input) {
    if (!isRecord(item)) { context = undefined; continue; }
    if (item.type === 'item_reference') context = undefined;
    if (context !== undefined && (item.type === 'compaction' || item.type === 'context_compaction')) {
      if ((typeof item.encrypted_content === 'string' && item.encrypted_content) || (typeof item.id === 'string' && item.id)) compacted.push(item);
      else context = undefined;
    }
    marked ||= item.prompt_cache_breakpoint != null ||
      (Array.isArray(item.content) && item.content.some((part: unknown) => isRecord(part) && part.prompt_cache_breakpoint != null));
  }
  const comparable = identified && context === '' && body.previous_response_id == null && withinBudget(body);
  if (compacted.length && !comparable) context = undefined;
  return { context, comparable, marked, compaction: comparable && compacted.length ? fingerprint(compacted) : undefined };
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
  private readonly historyKey?: string;
  private frame?: Frame;
  private previous?: Frame;
  private trackId = false;
  private blocked = new Set<string>();

  static windowHash(header: string | undefined, metadata: unknown) {
    const valid = (v: unknown) => typeof v === 'string' && v.length > 0 && v.length <= 192 ? v : undefined;
    const h = valid(header), m = valid(own(metadata)['x-codex-window-id']);
    // 两处不一致也要识别边界，不能让旧的正文遮住新请求头，反之亦然。
    return h && m && h !== m ? fingerprint([h, m]) : h || m ? fingerprint(h || m) : undefined;
  }

  constructor(private readonly db: SwitchDb, private readonly log: ProxyRequestLog, private readonly session: string | undefined,
    private readonly logging: boolean, private readonly window?: string) {
    // HTTP 与 WS 都在选择供应商前构造，此时是固定入口。后续 prepare 可能改写日志中的 appType。
    this.historyKey = responseHistoryKey(log.appType, session);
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
    const last = this.historyKey ? this.history.get(this.historyKey) : undefined;
    const prior = last && Date.now() - last.time < lifetime && last.ordinal < this.ordinal ? last : undefined;
    // 压缩后的窗口从新基线开始。只保留本次进程内的摘要，不改会话键。
    const windowHash = this.window ?? CacheMonitor.windowHash(undefined, body.client_metadata);
    const changedWindow = !!prior && prior.windowHash !== windowHash;
    const route = prior && !changedWindow && prior.scope === scope && prior.model === model;
    // 已接受的会话键仍按原线路判断，不随自动诊断的范围变化。
    const key = candidate && (!this.blocked.size || route && prior.filledKey && prior.cacheKey === fingerprint(candidate))
      ? candidate : undefined;
    if (key) body = { ...body, prompt_cache_key: key };
    const hints = inputHints(body, !!this.session);
    const previous = this.previous = prior && hints.context !== undefined && prior.context === hints.context ? prior : undefined;
    const sameRoute = previous && route;
    // 简写续接只携带增量，未重发压缩项不表示换窗；主动提交新压缩项时不能继承旧摘要。
    const compaction = sameRoute && previous.responseId && previous.responseId === body.previous_response_id
      ? previous.compaction : hints.compaction;
    const changedCompaction = compaction !== previous?.compaction;
    const reusable = sameRoute && !changedCompaction;
    const trace: NativeCacheTrace = { diagnostic: 'off', breakpoint: 'off', signals: [],
      continuity: !this.session ? 'anonymous' : previous ? 'same' : last && Date.now() - last.time >= lifetime ? 'expired' : 'first' };
    this.log.nativeCache = trace;
    if (changedWindow || changedCompaction) add(trace, 'compacted');
    if (key) trace.sessionKey = 'added';
    else if (Object.hasOwn(body, 'prompt_cache_key')) trace.sessionKey = 'client';
    if (this.blocked.has('sessionKey')) trace.sessionKey = 'rejected';
    if (previous?.responseHash && typeof body.previous_response_id === 'string') {
      if (fingerprint(body.previous_response_id) === previous.responseHash) trace.continuity = 'linked';
      else { trace.continuity = 'branch'; add(trace, 'branch'); }
    }
    if (previous && previous.scope !== scope) add(trace, 'provider');
    if (previous && previous.model !== model) add(trace, 'model');
    const { comparable, context } = hints;
    const clientMark = hints.marked || opts.mode === 'explicit';
    const comparison = comparable ? inputForComparison(body.input) : undefined;
    const parts = Array.isArray(comparison) ? comparison : [];
    const frame: Frame = {
      providerId: provider.id, scope, model, time: Date.now(), ordinal: this.ordinal,
      cacheKey: fingerprint(body.prompt_cache_key), filledKey: !!key, windowHash, context, compaction,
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
      else if (reusable && previous.cacheKey === frame.cacheKey && previous.responseId &&
          (body.prompt_cache_options === undefined || isRecord(body.prompt_cache_options))
          && (body.previous_response_id == null || body.previous_response_id === previous.responseId)) {
        outgoing = { ...outgoing, prompt_cache_options: { ...opts, comparison_response_id: previous.responseId } };
        trace.diagnostic = 'sent';
      } else trace.diagnostic = 'baseline';
    }
    if (clientMark) trace.breakpoint = 'client';
    else if (breakpoint && !this.blocked.size) {
      const point = reusable && (previous.input ?? 0) >= 1024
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
    if (!metrics.cacheComplete || this.log.statusCode < 200 || this.log.statusCode >= 300 ||
        (this.log.outcome && this.log.outcome !== 'completed')) return;
    frame.input = metrics.inputTokens ?? undefined;
    frame.cached = metrics.cachedTokens ?? undefined;
    frame.transport = this.log.upstreamTransport;
    frame.tier = actual;
    frame.reportedModel = metrics.reportedModel;
    frame.time = Date.now();
    if (frame.context !== undefined && metrics.responseId) {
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
    if (!this.historyKey) return;
    const current = this.history.get(this.historyKey);
    // 仅开启断点时，跨到无可标记输入的已完成轮次也要隔开旧断点，不能让下一轮跨过去复用。
    if (!current && !this.logging && !this.trackId && !frame.points.length && !frame.filledKey) return;
    if (current && current.ordinal > this.ordinal) return;
    this.history.delete(this.historyKey);
    this.history.set(this.historyKey, frame);
    if (this.history.size > 512) this.history.delete(this.history.keys().next().value!);
  }
}
