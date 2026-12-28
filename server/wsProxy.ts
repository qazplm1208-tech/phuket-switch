import { createHash, randomUUID } from 'node:crypto';
import type { IncomingMessage } from 'node:http';
import type { Provider } from '../shared/types.js';
import { ApiError, bad, createIdleTimeout, elapsed, isRecord, own, redactRecognizable, upstreamError } from './common.js';
import { codexSupportsWebSockets } from './configSync.js';
import type { SwitchDb } from './db.js';
import { readJson } from './httpClient.js';
import {
  emptyMediaBridge,
  executeClientVideoCalls,
  scopedVideoRegistry,
  extractEventErrorDetail,
  hasClientVideoCalls,
  MAX_VIDEO_TOOL_ROUNDS,
  mediaRetryHandler,
  prepareMediaBridge,
} from './mediaBridge.js';
import { responseShell } from './protocolJson.js';
import { anthropicEventTranslator, anthropicToResponsesResponse } from './protocolTranslator.js';
import { extractSessionHeader, planInference, providerRetries, providerScope, recordInferenceLog, rejectBackup, retryable, SAFE_OPENAI_CLIENT_HEADERS } from './proxyRouting.js';
import { StreamMetrics, hasInferenceResult, streamErrorStatus } from './streamMetrics.js';
import { CacheMonitor, sessionFingerprint } from './cacheMonitor.js';
import { sseFrames, type Wire } from './translatedSse.js';
import { adaptiveFetch, isPreDeliveryNetworkError, requestPolicy, dialUpstreamSocket, transportKey } from './upstreamTransport.js';
import { hasResult, inspectRejection, recordRetry, settleInference, type Rejection } from './inferenceRetry.js';
import { eventRetryAfterMs, generated, retryAfterMs, waitBudgetMs } from './inferenceOutcome.js';
import { connectWebSocket, MAX_WS_MESSAGE, type WebSocketConnection } from './wsCodec.js';

type Attempt = ReturnType<ReturnType<typeof planInference>['prepare']>;
const terminal = new Set(['response.completed', 'response.incomplete', 'response.failed', 'response.cancelled', 'error']);
const beta = 'responses_websockets=2026-02-06';
const wsRecoveryMs = 5 * 60_000;
const cancelAckMs = 100;
class WsInterrupted extends ApiError {
  constructor(reason: string, code?: number) {
    super(502, 'WS_UPSTREAM_INTERRUPTED', reason + (code ? '（关闭码 ' + code + '）' : '') +
      '。本次请求未重放，同线路同模型后续新请求将在 5 分钟内暂用 HTTP。');
  }
}
class CacheOptionRejected extends Error {}
class UpstreamStatus extends ApiError {
  cacheParam?: string;
  hasOutput = false;
  evidence?: Rejection;
  constructor(status: number, code = 'UPSTREAM_ERROR', message = `Provider returned status ${status}.`, readonly retryAfter?: string | null) {
    super(status, code, message);
  }
}
async function readUpstreamStatus(response: Response, redact: (text: string) => string, touch: () => void): Promise<UpstreamStatus> {
  let code = 'UPSTREAM_ERROR';
  let param: string | undefined, hasOutput = false;
  let message = `Provider returned status ${response.status}.`;
  const evidence = await inspectRejection(response,touch);
  void response.body?.cancel().catch(()=>{});
  const parsed = evidence.parsed;
  if (parsed) {
    const err = isRecord(parsed.error) ? parsed.error : isRecord(parsed.response?.error) ? parsed.response.error : parsed;
    hasOutput = hasInferenceResult(parsed);
    if (typeof err.param === 'string') param = err.param;
    const rawCode = typeof err.code === 'string' && err.code.trim() ? err.code.trim()
      : typeof err.type === 'string' && err.type.trim() ? err.type.trim() : '';
    const rawMsg = typeof err.message === 'string' && err.message.trim() ? err.message.trim() : '';
    if (rawCode) code = redact(rawCode).slice(0, 128);
    if (rawMsg) message = redact(rawMsg).slice(0, 2000);
  }
  const headerWait = retryAfterMs(response.headers.get('retry-after'));
  const frameWait = parsed ? eventRetryAfterMs(parsed) : undefined;
  const wait = headerWait == null && frameWait == null ? null : String(Math.max(headerWait ?? 0, frameWait ?? 0) / 1000);
  const result = new UpstreamStatus(response.status, code, message, wait);
  result.evidence = evidence;
  result.cacheParam = param;
  result.hasOutput = hasOutput;
  return result;
}
function missingContinuation(status: number, code: string, message: string) {
  return (status === 400 || status === 404 || status === 0) && (
    /^(?:previous_response_not_found|previous_response_id_not_found)$/.test(code) ||
    /previous[_ ]response(?:[_ ]id)?.*(?:not[_ ]found|not available for this user|requires an openai api[- ]?key|not supported.*http|http requests)/i.test(message)
  );
}
function resendHistory() {
  return new ApiError(400, 'previous_response_not_found', '无法续接上轮响应，请使用完整上下文重新发送。');
}
function errorStatus(ev: Wire) {
  return ev.type === 'error' || ev.type === 'response.failed' ? streamErrorStatus(ev) : 0;
}
function safeClientHeaders(req: IncomingMessage) {
  const headers: Record<string, string> = {};
  for (const name of SAFE_OPENAI_CLIENT_HEADERS) {
    const value = req.headers[name]; if (typeof value === 'string' && value.trim()) headers[name] = value;
  }
  return headers;
}

// Codex 压缩后会在同一下游连接发起新一轮。只允许已知会话更新窗口序号，
// 不把任意正文、嵌套元数据或其它会话的标识提升为请求头。
function nextCodexWindow(headers: Record<string, string>, meta: Wire) {
  const previous = headers['x-codex-window-id'], current = meta['x-codex-window-id'];
  if (!previous || typeof current !== 'string' || current.length > 139 || current === previous) return;
  const match = /^([a-zA-Z0-9_-]{1,128}):(0|[1-9]\d{0,9})$/.exec(previous);
  if (!match || !current.startsWith(match[1] + ':')) return;
  const number = current.slice(match[1].length + 1);
  if (!/^(0|[1-9]\d{0,9})$/.test(number) || Number(number) <= Number(match[2])) return;
  const session = headers['session-id'] || headers.session_id;
  const thread = headers['thread-id'] || headers.thread_id;
  const sameSession = session === match[1] && meta.session_id === session;
  const sameThread = thread === match[1] && meta.thread_id === thread;
  if (!sameSession && !sameThread) return;
  if (session && meta.session_id != null && meta.session_id !== session) return;
  if (thread && meta.thread_id != null && meta.thread_id !== thread) return;
  return current;
}
interface Delivery { event: Wire; text?: string; syntheticId?: boolean }
async function* socketEvents(ws: WebSocketConnection, body: Wire): AsyncGenerator<Delivery> {
  const { stream: _stream, ...create } = body;
  // 写出后即使零事件断线也可能已经计费，不得自动重发。
  const noAccount = () => new UpstreamStatus(503, 'WS_NO_ACCOUNT', '上游 WebSocket 暂无可用账号。');
  if (ws.noAvailableAccount) throw noAccount();
  const payload = JSON.stringify({ ...create, type: 'response.create' });
  try { await ws.sendText(payload); }
  catch (e) {
    if (ws.noAvailableAccount) throw noAccount();
    if (e instanceof RangeError) throw new ApiError(413, 'REQUEST_TOO_LARGE', '请求超出 WebSocket 单帧大小限制。');
    throw new WsInterrupted('发送请求时上游 WebSocket 断开', ws.peerCloseCode);
  }
  let received = false;
  for (;;) {
    const text = await ws.readMessage();
    if (text === null && !received && ws.noAvailableAccount) throw noAccount();
    if (text === null) throw new WsInterrupted(received ? '上游 WebSocket 在响应完成前断开' : '上游 WebSocket 未返回响应事件就断开', ws.peerCloseCode);
    if (typeof text !== 'string') throw new WsInterrupted('上游 WebSocket 返回了不支持的二进制帧');
    received = true;
    let event: Wire = {};
    try { const parsed: unknown = JSON.parse(text); if (isRecord(parsed)) event = parsed; } catch { /* opaque upstream text still counts as delivery */ }
    yield { event, text }; // do not re-encode upstream WS frames
    if (terminal.has(event.type)) return;
  }
}
function* snapshotEvents(value: Wire, model: string): Generator<Wire> {
  // A provider may ignore stream:true. Codex needs item.done events as well as the final envelope.
  if (terminal.has(value.type)) { yield value; return; }
  if (value.status === 'failed' || isRecord(value.error)) { yield { type: 'response.failed', response: value }; return; }
  if (!Array.isArray(value.output) && typeof value.output_text !== 'string') throw upstreamError();
  const shell = responseShell(model);
  if (typeof value.id === 'string') shell.id = value.id;
  let output = Array.isArray(value.output) ? value.output : [];
  if (!output.length && value.output_text) output = [{ id: `msg_${shell.id}`, type: 'message', role: 'assistant', status: 'completed', content: [{ type: 'output_text', text: value.output_text, annotations: [] }] }];
  let sequence_number = 0;
  yield { type: 'response.created', sequence_number: sequence_number++, response: shell };
  for (const [output_index, item] of output.entries()) {
    yield { type: 'response.output_item.added', sequence_number: sequence_number++, item, output_index };
    yield { type: 'response.output_item.done', sequence_number: sequence_number++, item, output_index };
  }
  const status = value.status === 'incomplete' || value.status === 'failed' ? value.status : 'completed';
  yield { type: `response.${status}`, sequence_number, response: { ...shell, ...value, output, status } };
}
async function* httpEvents(a: Attempt, safeHeaders: Record<string, string>, model: string, signal: AbortSignal, redact: (text: string) => string, touch: () => void, onTurnState: (value: string) => void, metrics: StreamMetrics): AsyncGenerator<Delivery> {
  const { generate: _generate, ...body } = a.body;
  const response = await adaptiveFetch(a.url, { method: 'POST', signal, redirect: 'error', body: JSON.stringify({ ...body, stream: true }),
    headers: { ...a.headers, ...(a.toClaude ? {} : safeHeaders), 'content-type': 'application/json', accept: 'text/event-stream' } });
  touch();
  const nextTurnState = response.headers.get('x-codex-turn-state')?.trim();
  if (nextTurnState) onTurnState(nextTurnState);
  if (!response.ok) throw await readUpstreamStatus(response, redact, touch);
  const wait = retryAfterMs(response.headers.get('retry-after'));
  if (wait != null) metrics.retryAt = Date.now() + wait;
  if (/text\/event-stream/i.test(response.headers.get('content-type') ?? '')) {
    if (!response.body) throw upstreamError();
    const translator = a.toClaude ? anthropicEventTranslator(model) : undefined;
    for await (const v of sseFrames(response.body, a.toClaude ? 16 * 1024 * 1024 : MAX_WS_MESSAGE, touch)) {
      if (translator) {
        // 在转换前保留生成证据，避免转换丢失用量或把 429 改成 502。
        metrics.hasGeneration ||= generated(v);
        if (retryable(errorStatus(v))) {
          const waitMs = eventRetryAfterMs(v) ?? wait;
          const failure = new UpstreamStatus(errorStatus(v), undefined, undefined, waitMs == null ? null : String(waitMs / 1000));
          if (metrics.hasGeneration || hasResult(v)) failure.evidence = { block:'result', parsed:v };
          throw failure;
        }
      }
      for (const event of translator ? translator.convert(v) : [v]) {
        yield { event }; if (terminal.has(event.type)) return;
      }
    }
    throw upstreamError(); // An EOF without a terminal event is not a successful turn.
  }
  const json = await readJson(response, a.toClaude ? 16 * 1024 * 1024 : MAX_WS_MESSAGE, touch);
  if (!isRecord(json)) throw upstreamError();
  const syntheticId = typeof (json.response?.id ?? json.id) !== 'string';
  if (!a.toClaude && !terminal.has(json.type) && !isRecord(json.error) && json.status !== 'failed') metrics.noteSnapshot(json);
  for (const event of snapshotEvents(a.toClaude ? anthropicToResponsesResponse(json, model) : json, model)) yield { event, syntheticId };
}

const historyLimit = 32 * 1024 * 1024;
interface LastResponse { id: string; provider: string; items: unknown[]; bytes: number }
interface TurnAffinity {
  identity: string;
  session_id?: string;
  thread_id?: string;
  cacheSession?: string;
  windowHash?: string;
}

// 只有明确引用本连接已见的响应，才能沿用被简写的字段。不能按共享缓存键拼接历史。
function linkedId(value: unknown, previous?: string) {
  const text = typeof value === 'string' ? value.trim() : '';
  // 超长标识只保留不可提升为请求头的摘要，不能把不同线程都当成缺失。
  const current = Buffer.byteLength(text) > 8192 || text.startsWith('\0')
    ? '\0' + createHash('sha256').update(JSON.stringify(text)).digest('hex') : text;
  if (current && previous && current !== previous) throw resendHistory();
  return current || previous;
}
interface Prewarm {
  items: unknown[];
  bytes: number;
  instructions: unknown;
  tools: unknown;
  prompt_cache_key: unknown;
  prompt_cache_retention: unknown;
  prompt_cache_options: unknown;
  reasoning: unknown;
  text: unknown;
  parallel_tool_calls: unknown;
  tool_choice: unknown;
  include: unknown;
  service_tier: unknown;
}
function inputItems(input: unknown): unknown[] {
  return Array.isArray(input) ? input : typeof input === 'string' ? [{ role: 'user', content: input }] : [];
}

// 仅重放可见消息和函数调用。文件引用、私有推理和对象 ID 属于原供应商。
function portableHistory(items: unknown[]) {
  return items.flatMap(item => {
    if (!isRecord(item)) throw resendHistory();
    if (item.type === 'reasoning') return [];
    if (!(item.role || ['function_call','function_call_output'].includes(item.type))) throw resendHistory();
    if (Array.isArray(item.content) && item.content.some((v: Wire) => v?.file_id || v?.video_id)) throw resendHistory();
    const { id: _id, encrypted_content: _encrypted, ...visible } = item;
    return [visible];
  });
}

async function* checkedEvents(events: AsyncIterable<Delivery>, check: (event: Wire) => number, bufferStart: boolean) {
  const buffered: Delivery[] = [];
  for await (const delivery of events) {
    check(delivery.event);
    if (bufferStart && ['response.created', 'response.in_progress'].includes(delivery.event.type)) {
      buffered.push(delivery);
      continue;
    }
    bufferStart = false;
    yield* buffered;
    buffered.length = 0;
    yield delivery;
  }
  yield* buffered;
}

class ResponsesSession {
  private readonly lifetime = new AbortController();
  private readonly fallback = new Map<string, 'ws_no_account' | 'ws_unavailable'>();
  private readonly prewarms = new Map<string, Prewarm>();
  private readonly headers: Record<string, string>;
  private readonly sessionVideoIds = new Set<string>();
  private sessionIdentity?: string;
  private affinity?: TurnAffinity;
  private turnState?: string;
  private turnScope?: string;
  private upstream?: { provider: Provider; url: string; connectionKey: string; ws: WebSocketConnection };
  private previousProvider?: string;
  // Only the last continuation is cached, in memory. Stateless HTTP providers (especially
  // Messages) cannot resolve Codex's incremental previous_response_id + new-input turn.
  private last?: LastResponse;
  // 旧响应只保留有限的路由信息；完整历史仍只留最近一轮。
  private readonly owners = new Map<string, { provider: string | null; affinity?: TurnAffinity }>();
  private remember(id: unknown, provider: string | null) {
    if (typeof id !== 'string' || !id || id.length > 512) return;
    this.owners.delete(id);
    this.owners.set(id, { provider, affinity: this.affinity });
    if (this.owners.size > 128) this.owners.delete(this.owners.keys().next().value!);
  }
  private cancelTurn?: (frame: string) => void;
  constructor(private readonly db: SwitchDb, req: IncomingMessage, private readonly path: string, private readonly originalUrl: string,
    private readonly client: WebSocketConnection, private readonly onTurn: () => void,
    private readonly fallbackUntil: Map<string, number>) {
    this.headers = safeClientHeaders(req);
    this.sessionIdentity = extractSessionHeader(k => this.headers[k]);
    this.turnState = this.headers['x-codex-turn-state'];
    delete this.headers['x-codex-turn-state'];
  }
  private async retire() {
    const old = this.upstream; this.upstream = undefined; await old?.ws.close();
  }
  private clearSticky(...copies: Record<string, string>[]) {
    this.turnState = undefined;
    // HTTP 回退会合并多份头，必须连同计划中的副本一起撤掉旧路由。
    for (const headers of [this.headers, ...copies]) {
      delete headers['x-codex-turn-state'];
      delete headers['x-codex-routing-hint'];
    }
  }
  private async connection(p: Provider, a: Attempt, signal: AbortSignal, budgetMs: number, headers = this.headers) {
    // 仅在新一轮开始时检查出口。已经发送的帧不因测速或策略变更而中断、重放。
    const url = new URL(a.url);
    const policy = await requestPolicy(url, signal);
    const network = transportKey(url, policy);
    // 连接重建后仍识别同一故障。只关联供应商、凭据摘要、出口和实际模型，不保留请求内容。
    const key = JSON.stringify([p.id, providerScope(p), network, a.body.model]);
    if ((this.fallbackUntil.get(key) ?? 0) > Date.now()) {
      if (this.upstream) await this.retire();
      return 'ws_interrupted' as const;
    }
    this.fallbackUntil.delete(key);
    const connectionKey = JSON.stringify([network, headers['session-id'] || headers.session_id,
      headers['x-codex-window-id'], this.affinity?.cacheSession, this.affinity?.windowHash]);
    if (this.upstream?.ws.isOpen && this.upstream.connectionKey === connectionKey) {
      return { ws: this.upstream.ws, key };
    }
    if (this.upstream) await this.retire();
    // The deadline covers the upgrade, not the lifetime of the successfully warmed socket.
    const dialing = new AbortController(), abort = () => dialing.abort();
    signal.throwIfAborted(); signal.addEventListener('abort', abort, { once: true });
    const timer = setTimeout(abort, budgetMs).unref();
    try {
      const ws = await connectWebSocket(url, { ...headers, ...(this.turnState ? { 'x-codex-turn-state': this.turnState } : {}), 'openai-beta': beta, Authorization: a.headers.Authorization }, dialing.signal,
        (endpoint, deadline) => dialUpstreamSocket(endpoint, deadline, async () => policy));
      const upstreamTurnState = ws.responseHeaders['x-codex-turn-state'];
      if (typeof upstreamTurnState === 'string' && upstreamTurnState.trim()) this.turnState = upstreamTurnState.trim();
      this.upstream = { provider: p, url: a.url, connectionKey, ws }; return { ws, key };
    } catch {
      signal.throwIfAborted();
      // No application frame was sent. Includes non-101 handshakes and unreachable WS endpoints.
      this.fallback.set(providerScope(p), 'ws_unavailable'); return undefined;
    } finally { clearTimeout(timer); signal.removeEventListener('abort', abort); }
  }
  private async error(e: unknown) {
    const err = e instanceof ApiError ? e : upstreamError();
    const wait = err instanceof UpstreamStatus ? retryAfterMs(err.retryAfter) : undefined;
    if (this.client.isOpen) await this.client.sendText(JSON.stringify({ type: 'error', status: err.status,
      ...(err.status === 429 && wait ? { retry_after_ms: wait } : {}), error: { code: err.code, message: err.message } }));
  }
  private async turn(raw: Wire, requestBytes: number) {
    if (this.lifetime.signal.aborted || !this.client.isOpen) return;
    const start = performance.now(), settings = this.db.state('proxySettings');
    const prewarm = raw.generate === false && !raw.previous_response_id && requestBytes <= historyLimit;
    if (!prewarm) this.onTurn();
    const { type: _type, ...body } = raw;
    const id = raw.previous_response_id, prewarmed = this.prewarms.get(id);
    const linked = this.owners.get(id)?.affinity, meta = own(body.client_metadata);
    const session_id = linkedId(meta.session_id, linked?.session_id);
    const thread_id = linkedId(meta.thread_id, linked?.thread_id);
    if (prewarmed) {
      body.input = prewarmed.items.concat(inputItems(raw.input));
      for (const field of ['instructions', 'tools', 'prompt_cache_key', 'prompt_cache_retention', 'prompt_cache_options', 'reasoning', 'text', 'parallel_tool_calls', 'tool_choice', 'include', 'service_tier'] as const) {
        if (body[field] === undefined && prewarmed[field] !== undefined) body[field] = prewarmed[field];
      }
    }
    if (!id && !prewarm) this.sessionVideoIds.clear();
    const windowId = !id ? nextCodexWindow(this.headers, meta) : undefined;
    if (windowId) this.headers['x-codex-window-id'] = windowId;
    const sessionHeader = extractSessionHeader(k => this.headers[k], 'session');
    const sameLink = linked && session_id === linked.session_id && thread_id === linked.thread_id;
    const cacheSession = sameLink ? linked.cacheSession : sessionFingerprint(sessionHeader,
      this.headers.thread_id || this.headers['thread-id'] || this.headers['x-thread-id'] || this.headers.conversation_id,
      { session_id, thread_id });
    const headerWindow = this.headers['x-codex-window-id'];
    const windowHash = linked && !headerWindow && !meta['x-codex-window-id'] ? linked.windowHash
      : CacheMonitor.windowHash(headerWindow, meta);
    // 下游已指定的握手头始终优先。正文中的缓存键仅作缺少身份时的握手回退，不改写它。
    const bodyIdentity = [session_id, thread_id, body.prompt_cache_key]
      .find(v => typeof v === 'string' && v.trim() && /^[\x20-\x7e]{1,8192}$/.test(v));
    const identity = sessionHeader || (sameLink && !prewarmed && linked.identity)
      || bodyIdentity?.trim() || linked?.identity || (this.sessionIdentity ??= randomUUID());
    const old = this.affinity;
    if (windowId || (old && (old.identity !== identity || old.cacheSession !== cacheSession || old.windowHash !== windowHash))) {
      this.clearSticky();
      this.sessionVideoIds.clear();
    }
    this.affinity = { identity, session_id, thread_id, cacheSession, windowHash };
    // 独立新轮次不能沿用上轮返回的粘性令牌。
    if (!id && !prewarm && this.turnScope) this.turnState = undefined;
    const baseTurnHeaders: Record<string, string> = {
      ...this.headers,
      ...(!this.headers['session_id'] && !this.headers['session-id'] ? { session_id: identity } : {}),
    };
    const plan = planInference(this.db, { method: 'POST', path: this.path, originalUrl: this.originalUrl,
      body: { ...body, stream: true }, get: k => baseTurnHeaders[k.toLowerCase()] }, settings, {cacheSession});
    const { log } = plan; log.transport = 'websocket'; log.streaming = true;
    const monitor = new CacheMonitor(this.db, log, cacheSession, settings.logRequests, windowHash);
    const metrics = new StreamMetrics(start), idle = prewarm ? undefined : createIdleTimeout(settings.requestTimeoutMs);
    const active = new AbortController();
    let cancellationRequested = false;
    let cancelTimer: NodeJS.Timeout | undefined;
    let awaitingResponse: WebSocketConnection | undefined;
    const upgradeMs = Math.max(1, Math.min(8000, Math.floor(settings.requestTimeoutMs / 2)));
    const signals = [active.signal, this.lifetime.signal];
    if (idle) signals.push(idle.signal);
    const signal = AbortSignal.any(signals);
    let delivered = false, writing = false;
    const abort = () => { this.upstream?.ws.terminate(); if (writing) this.client.terminate(); };
    signal.addEventListener('abort', abort, { once: true });
    this.cancelTurn = frame => {
      if (cancellationRequested || signal.aborted || metrics.terminal) return;
      cancellationRequested = true;
      // 仅通知当前正在推理的连接。建连和 HTTP 回退时直接取消本轮。
      if (!awaitingResponse?.isOpen) { active.abort(); return; }
      // 上游可能忽略取消。短暂等它发回终态，超时就断开旧上游，避免后续请求排到空闲超时。
      cancelTimer = setTimeout(() => active.abort(), cancelAckMs).unref();
      void awaitingResponse.sendText(frame).catch(() => active.abort());
    };
    try {
      const list = plan.selectProviders();
      if (!list.length) throw new ApiError(503, 'NO_PROVIDER', 'No active provider is available for this protocol.');
      for (const [i, p] of list.entries()) {
        const scope = providerScope(p);
        if (!prewarmed && this.owners.get(id)?.provider === null) throw resendHistory();
        const owner = this.owners.get(id)?.provider ?? this.previousProvider;
        const stale = !!id && !prewarmed && (owner !== undefined ? owner !== scope : i > 0);
        const prior = id && !prewarmed && this.last?.id === id ? this.last : undefined;
        if (stale && !prior) throw resendHistory();
        if (this.turnScope && this.turnScope !== scope) {
          this.clearSticky(baseTurnHeaders);
          this.sessionVideoIds.clear();
        }
        this.turnScope = scope;
        const history = stale && prior ? portableHistory(prior.items) : prior?.items;
        const translatedInput = history && p.protocol === 'anthropic-messages' ? history.concat(inputItems(body.input)) : undefined;
        const a = plan.prepare(p, i, translatedInput), old = this.upstream;
        const cache = !a.translated && !a.toClaude && p.protocol === 'openai-responses' ? monitor : undefined;
        if (!cache) delete log.nativeCache;
        const eligible = codexSupportsWebSockets(p, undefined, settings);
        if (old && (!eligible || this.fallback.has(scope) || old.provider.id !== p.id || old.url !== a.url || old.provider.apiKey !== p.apiKey)) await this.retire();
        // Never send a different provider's ID, or a synthetic prewarm ID, upstream.
        if (stale || prewarmed) delete a.body.previous_response_id;
        else if (a.toClaude && id && !prior && !prewarm) throw resendHistory();
        if (!idle) {
          if (eligible && !this.fallback.has(scope)) await this.connection(p, a, signal, upgradeMs, baseTurnHeaders);
          const response = responseShell(a.body.model || plan.model); this.remember(response.id, null);
          const { prewarm: _prewarm, ...options } = own(raw.prompt_cache_options);
          this.prewarms.set(response.id, {
            prompt_cache_options: Object.keys(options).length ? options : undefined,
            items: inputItems(raw.input), bytes: requestBytes, instructions: raw.instructions, tools: raw.tools,
            prompt_cache_key: raw.prompt_cache_key, prompt_cache_retention: raw.prompt_cache_retention,
            reasoning: raw.reasoning, text: raw.text, parallel_tool_calls: raw.parallel_tool_calls,
            tool_choice: raw.tool_choice, include: raw.include, service_tier: raw.service_tier,
          });
          if (this.prewarms.size > 8) this.prewarms.delete(this.prewarms.keys().next().value!);
          await this.client.sendText(JSON.stringify({ type: 'response.created', sequence_number: 0, response }));
          await this.client.sendText(JSON.stringify({ type: 'response.completed', sequence_number: 1, response: { ...response, status: 'completed', usage: { input_tokens: 0, output_tokens: 0, total_tokens: 0 } } }));
          return;
        }
        const bridge = !a.toClaude && p.protocol === 'openai-responses'
          ? await prepareMediaBridge({
              body: a.body,
              provider: p,
              model: a.body.model || plan.model,
              settings,
              signal,
              translated: a.toClaude,
              sessionHasClientVideo: !stale && this.sessionVideoIds.size > 0,
            })
          : emptyMediaBridge();
        if (bridge.usedVideoFallback) this.sessionVideoIds.clear();
        let currentTurnInput = inputItems(a.toClaude ? body.input : a.body.input);
        const inputBytes = requestBytes + (prewarmed?.bytes ?? 0);
        let enrichedRequestBytes = bridge.modified ? Math.max(inputBytes, Buffer.byteLength(JSON.stringify(currentTurnInput))) : inputBytes;
        const fullInput = () => history ? history.concat(currentTurnInput) : currentTurnInput;
        if (stale && !a.toClaude) a.body.input = fullInput();
        const turnHeaders = { ...baseTurnHeaders };
        const mediaRetry = mediaRetryHandler({ body: a.body, headers: turnHeaders, provider: p, model: plan.model, bridge, signal });
        const hasFailover = i + 1 < list.length, retries = providerRetries(settings, hasFailover, log, signal, idle.touch);
        const canHybrid = (status: number) => retries.canRetryHere && !!a.retryModel && a.body.model !== a.retryModel && [502, 503].includes(status);
        let forceExpanded = stale;

        for (;;) {
          signal.throwIfAborted(); a.updateModelLog();
          const redact = (text: string) => plan.all.reduce((s, item) => item.apiKey ? s.replaceAll(item.apiKey, '[REDACTED]') : s, redactRecognizable(text));
          let activeWs: WebSocketConnection | undefined;
          let activeWsKey: string | undefined;
          let firstRound = true;
          let receivedEvent = false;
          metrics.retryAt = undefined;
          const received = idle.touch;
          const intercept = (status: number) => firstRound && !delivered && (canHybrid(status) || (retryable(status) && retries.available));
          const deliveries = async (outgoing: Wire, expandedForHttp?: unknown[]) => {
            const connection = eligible && !this.fallback.has(scope) ? await this.connection(p, a, signal, upgradeMs, turnHeaders) : undefined;
            signal.throwIfAborted();
            const temporary = connection === 'ws_interrupted';
            activeWs = temporary ? undefined : connection?.ws;
            activeWsKey = temporary ? undefined : connection?.key;
            log.upstreamTransport = activeWs ? 'websocket' : 'http';
            log.fallbackReason = activeWs ? undefined : temporary ? 'ws_interrupted' : this.fallback.get(scope) ?? 'protocol';
            if (!activeWs && expandedForHttp && !a.toClaude) {
              outgoing = { ...outgoing, input: expandedForHttp };
              delete outgoing.previous_response_id;
            }
            if (cache && firstRound) outgoing = cache.prepare(p, outgoing, stale || i > 0, !bridge.hasClientVideo);
            log.attempts = (log.attempts ?? 0) + 1;
            if (activeWs) {
              idle.touch();
              awaitingResponse = activeWs;
              return socketEvents(activeWs, outgoing);
            }
            if (this.turnState) turnHeaders['x-codex-turn-state'] = this.turnState;
            else delete turnHeaders['x-codex-turn-state'];
            return httpEvents({ ...a, body: outgoing }, turnHeaders, plan.model, signal, redact, received, ts => {
              this.turnState = ts;
              turnHeaders['x-codex-turn-state'] = ts;
            }, metrics);
          };
          const checkEvent = (event: Wire) => {
            signal.throwIfAborted(); received();
            if (!Object.keys(event).length) metrics.unverifiedFrame = true;
            if (terminal.has(event.type)) {
              awaitingResponse = undefined;
              clearTimeout(cancelTimer);
            }
            const status = errorStatus(event);
            // 缓冲的前置帧也可能已经含有工具执行或用量，不能只看最后一帧。
            metrics.hasGeneration ||= generated(event);
            if ((event.type === 'error' || event.type === 'response.failed') && (metrics.hasGeneration || metrics.unverifiedFrame || hasResult(event))) {
              log.retryBlocked = metrics.unverifiedFrame && !metrics.hasGeneration ? 'uncertain' : 'result';
              return status;
            }
            if (!receivedEvent && !delivered && firstRound && event.type === 'error') {
              if (cache?.rejectFirstEvent(event)) throw new CacheOptionRejected();
            }
            receivedEvent = true;
            if (delivered || !firstRound || (event.type !== 'error' && event.type !== 'response.failed')) return status;
            const message = extractEventErrorDetail(event);
            const code = event.error?.code ?? event.response?.error?.code ?? event.code ?? event.error?.type ?? event.response?.error?.type;
            if (mediaRetry.shouldRetry(status, message, code)) {
              throw new UpstreamStatus(status, typeof code === 'string' ? redact(code) : undefined, redact(message));
            }
            if (intercept(status)) {
              const wait = eventRetryAfterMs(event);
              const ms = Math.max(wait ?? 0, (metrics.retryAt ?? 0) - Date.now());
              if (status === 429 && ms > waitBudgetMs(settings.requestTimeoutMs) && !hasFailover) return status;
              throw new UpstreamStatus(status, undefined, undefined, (ms > 0 || wait === 0) ? String(ms / 1000) : null);
            }
            if ((id && missingContinuation(status, code, message)) || (i > 0 && [401, 403, 404].includes(status))) {
              throw new UpstreamStatus(status, typeof code === 'string' ? redact(code) : undefined, redact(message));
            }
            return status;
          };
          try {
            if (bridge.hasClientVideo) {
              const registry = scopedVideoRegistry([...this.sessionVideoIds, ...bridge.videoIds], () => this.db.state('proxySettings'));
              let roundBody: Wire = { ...a.body };
              let accumulatedInput = fullInput();
              let cacheBytes = (prior?.bytes ?? 0) + enrichedRequestBytes;
              let finalEvents: Delivery[] = [];
              let finalOutputItems: Wire[] = [];
              let finalCompletedResponse: Wire | undefined;
              let finalStatus = 200;

              for (let round = 0; round < MAX_VIDEO_TOOL_ROUNDS; round++) {
                signal.throwIfAborted();
                firstRound = round === 0;
                const events = await deliveries(roundBody, roundBody.store === false && (prior || !firstRound) ? accumulatedInput : undefined);

                const roundEvents: Delivery[] = [];
                const roundOutputItems: Wire[] = [];
                let terminalEvent: Wire | undefined;

                for await (const delivery of events) {
                  const { event } = delivery;
                  checkEvent(event);
                  metrics.firstByteMs ??= elapsed(start);
                  if (event.type === 'response.output_item.done' && isRecord(event.item)) roundOutputItems.push(event.item);
                  roundEvents.push(delivery);
                  if (terminal.has(event.type)) terminalEvent = event;
                }

                const terminalStatus = terminalEvent ? errorStatus(terminalEvent) : 0;
                if (!terminalEvent || terminalEvent.type !== 'response.completed') {
                  finalEvents = roundEvents;
                  finalOutputItems = roundOutputItems;
                  finalCompletedResponse = isRecord(terminalEvent?.response) ? terminalEvent.response : undefined;
                  finalStatus = terminalStatus || (terminalEvent?.type === 'error' || terminalEvent?.type === 'response.failed' ? 502 : 200);
                  break;
                }

                const completedResp = isRecord(terminalEvent.response) ? terminalEvent.response : undefined;
                const output = Array.isArray(completedResp?.output) && completedResp.output.length ? completedResp.output : roundOutputItems;
                this.remember(completedResp?.id, scope);

                if (!hasClientVideoCalls(output)) {
                  finalEvents = roundEvents;
                  finalOutputItems = output;
                  finalCompletedResponse = completedResp;
                  finalStatus = 200;
                  break;
                }

                if (round + 1 >= MAX_VIDEO_TOOL_ROUNDS) {
                  throw new ApiError(502, 'UPSTREAM_ERROR', 'Native client video_read loop exceeded maximum rounds.');
                }

                idle.touch();
                if (cancellationRequested) throw new ApiError(499, 'CANCELLED', '客户端已取消请求。');
                const toolOutputs = await executeClientVideoCalls(output, registry, signal);
                idle.touch();
                if (!toolOutputs.length) {
                  finalEvents = roundEvents;
                  finalOutputItems = output;
                  finalCompletedResponse = completedResp;
                  finalStatus = 200;
                  break;
                }

                accumulatedInput = accumulatedInput.concat(output, toolOutputs);
                cacheBytes += Buffer.byteLength(JSON.stringify(output)) + Buffer.byteLength(JSON.stringify(toolOutputs));

                if (roundBody.store === false || typeof completedResp?.id !== 'string' || !completedResp.id) {
                  const nextBody: Wire = { ...roundBody, input: accumulatedInput };
                  delete nextBody.previous_response_id;
                  roundBody = nextBody;
                } else {
                  roundBody = { ...roundBody, previous_response_id: completedResp.id, input: toolOutputs };
                }
              }

              if (!bridge.usedVideoFallback && finalEvents.at(-1)?.event.type === 'response.completed') {
                for (const videoId of bridge.videoIds) this.sessionVideoIds.add(videoId);
              }
              for (const { event, text, syntheticId } of finalEvents) {
                signal.throwIfAborted();
                const status = errorStatus(event);
                metrics.observe(event);
                if (syntheticId) metrics.responseId = undefined;
                log.statusCode = status || (metrics.failed ? metrics.failedStatus ?? 502 : finalStatus);
                this.remember(event.response?.id, scope);
                delivered = writing = true; this.previousProvider = scope;
                const payload = text ?? JSON.stringify(event);
                await this.client.sendText(payload); writing = false;
              }
              if (finalEvents.at(-1)?.event.type === 'response.completed' && typeof finalCompletedResponse?.id === 'string' && (!id || prior || prewarmed)) {
                const finalBytes = cacheBytes + Buffer.byteLength(JSON.stringify(finalOutputItems));
                this.last = finalBytes <= historyLimit
                  ? { id: finalCompletedResponse.id, provider: scope, items: accumulatedInput.concat(finalOutputItems), bytes: finalBytes }
                  : undefined;
              }
              return;
            }

            const events = await deliveries(a.body, prior && !a.toClaude && raw.store === false ? fullInput() : undefined);
            const outputItems: Wire[] = [];
            const cacheBytes = (prior?.bytes ?? 0) + enrichedRequestBytes;
            let outputItemsBytes = 0, textBytes = 0, pendingTool = false;
            const textParts: string[] = [];
            for await (const { event, text, syntheticId } of checkedEvents(events, checkEvent, mediaRetry.pending)) {
              const status = errorStatus(event);
              metrics.firstByteMs ??= elapsed(start); metrics.observe(event);
              if (syntheticId) metrics.responseId = undefined;
              log.statusCode = status || (metrics.failed ? metrics.failedStatus ?? 502 : 200);
              this.remember(event.response?.id, scope);
              delivered = writing = true; this.previousProvider = scope;
              const payload = text ?? JSON.stringify(event);
              await this.client.sendText(payload); writing = false;
              if (event.type === 'response.output_text.delta' && typeof event.delta === 'string') {
                textBytes += Buffer.byteLength(event.delta);
                if (cacheBytes + textBytes <= historyLimit) textParts.push(event.delta);
              }
              if (event.type === 'response.function_call_arguments.delta') pendingTool = true;
              if (event.type === 'response.output_item.done' && isRecord(event.item)) {
                outputItemsBytes += Buffer.byteLength(payload);
                if (cacheBytes + outputItemsBytes <= historyLimit) outputItems.push(event.item);
              }
              if (event.type === 'response.completed' || event.type === 'response.incomplete') {
                const r = event.response, hasOutput = Array.isArray(r?.output) && r.output.length > 0;
                // The final envelope normally repeats the output_item.done frames. Retain only one copy.
                if (!hasOutput && !outputItems.some(item => item.role === 'assistant') && textParts.length) {
                  outputItems.push({ role: 'assistant', content: [{ type: 'output_text', text: textParts.join('') }] });
                  outputItemsBytes += textBytes;
                }
                const lostText = !hasOutput && cacheBytes + textBytes > historyLimit;
                const lostTool = !hasOutput && pendingTool && !outputItems.some(item => item.type === 'function_call');
                const finalBytes = cacheBytes + (hasOutput ? Buffer.byteLength(payload) : outputItemsBytes);
                this.last = !lostText && !lostTool && typeof r?.id === 'string' && (!id || prior || prewarmed) && finalBytes <= historyLimit
                  ? { id: r.id, provider: scope, items: fullInput().concat(hasOutput ? r.output : outputItems), bytes: finalBytes } : undefined;
              }
            }
            return;
          } catch (e) {
            signal.throwIfAborted();
            awaitingResponse = undefined;
            if (cancellationRequested && (e instanceof WsInterrupted || e instanceof CacheOptionRejected ||
                (e instanceof UpstreamStatus && !e.evidence?.block))) {
              await this.retire();
              throw new ApiError(499, 'CANCELLED', '客户端已取消请求。');
            }
            if (activeWsKey && e instanceof WsInterrupted) {
              log.streamInterrupted = true;
              log.retryBlocked = metrics.hasGeneration || metrics.hasOutput ? 'result' : 'uncertain';
              // 不能判断上游是否已经接单，绝不在这里重放。本次失败只影响后续新请求。
              if (this.fallbackUntil.size >= 256) this.fallbackUntil.delete(this.fallbackUntil.keys().next().value!);
              this.fallbackUntil.set(activeWsKey, Date.now() + wsRecoveryMs);
            }
            if (activeWs) await this.retire(); // no outstanding frames may bleed into the next attempt/turn
            if (e instanceof UpstreamStatus && e.evidence?.block) {
              log.retryBlocked = e.evidence.block;
              if (e.evidence.parsed) metrics.observe(e.evidence.parsed);
              throw e;
            }
            if (!activeWs && !(e instanceof UpstreamStatus) && !(e instanceof CacheOptionRejected)
                && log.attempts && !metrics.terminal && !isPreDeliveryNetworkError(e)) {
              log.retryBlocked ??= metrics.hasGeneration ? 'result' : 'uncertain';
              throw e;
            }
            if (delivered || !firstRound) throw e;
            if (e instanceof UpstreamStatus && e.status === 429 && !hasFailover &&
                (retryAfterMs(e.retryAfter) ?? 0) > waitBudgetMs(settings.requestTimeoutMs)) throw e;
            if (e instanceof CacheOptionRejected || (e instanceof UpstreamStatus && !receivedEvent && !e.hasOutput && [400, 422].includes(e.status)
                && cache?.reject({ code: e.code, message: e.message, param: e.cacheParam }))) {
              recordRetry(log,'cache',e instanceof UpstreamStatus ? e.status : 0);
              log.retryCount = (log.retryCount ?? 0) + 1;
              continue;
            }
            if (e instanceof UpstreamStatus) {
              if (activeWs && e.code === 'WS_NO_ACCOUNT' && !this.fallback.has(scope)) {
                // 明确未接单。仅回退同一供应商，未知断线仍不重放。
                this.fallback.set(scope, 'ws_no_account');
                recordRetry(log,'ws',e.status);
                this.clearSticky(baseTurnHeaders, a.headers, turnHeaders);
                log.retryCount = (log.retryCount ?? 0) + 1;
                continue;
              }
              if (await mediaRetry.retry(e.status, e.message, e.code)) {
                recordRetry(log,'media',e.status);
                idle.touch();
                if (bridge.usedVideoFallback) this.sessionVideoIds.clear();
                if (turnHeaders['session-id'] && turnHeaders['session-id'] !== baseTurnHeaders['session-id']) {
                  this.clearSticky(baseTurnHeaders, a.headers, turnHeaders);
                  this.sessionIdentity = turnHeaders['session-id'];
                  // 续接应回到实际成功的握手，不能从旧快照恢复轮换前的身份。
                  this.affinity = { ...this.affinity, identity: this.sessionIdentity };
                  for (const name of ['session_id','session-id','thread_id','thread-id','x-session-id','x-thread-id','conversation_id','x-codex-routing-hint']) {
                    delete this.headers[name];
                    delete a.headers[name];
                  }
                }
                currentTurnInput = inputItems(a.body.input).slice(forceExpanded ? history?.length ?? 0 : 0);
                enrichedRequestBytes = Math.max(inputBytes, Buffer.byteLength(JSON.stringify(currentTurnInput)));
                log.retryCount = (log.retryCount ?? 0) + 1;
                continue;
              }
              if (id && missingContinuation(e.status, e.code, e.message)) {
                if (!prior || forceExpanded) throw resendHistory();
                forceExpanded = true;
                recordRetry(log,'continuation',e.status);
                a.body.input = fullInput();
                delete a.body.previous_response_id;
                this.clearSticky(baseTurnHeaders, a.headers, turnHeaders);
                log.retryCount = (log.retryCount ?? 0) + 1;
                continue;
              }
              if (i > 0 && rejectBackup(this.db, p, plan.model, e.status)) {
                if (hasFailover) { recordRetry(log,'failover',e.status); break; }
                throw new ApiError(503, 'NO_HEALTHY_PROVIDER', '主供应商暂不可用，备用供应商拒绝了请求。请检查备用分组和密钥。');
              }
            }
            if (e instanceof UpstreamStatus && canHybrid(e.status) && retries.fast(e.status)) { a.body.model = a.retryModel; log.fastFallback = true; continue; }
            if (retries.available && ((e instanceof UpstreamStatus && retryable(e.status)) || (!activeWs && isPreDeliveryNetworkError(e)))) {
              if (hasFailover) { recordRetry(log,'failover',e instanceof UpstreamStatus ? e.status : 0); break; }
              await retries.wait(e instanceof UpstreamStatus ? e.retryAfter : undefined,e instanceof UpstreamStatus ? e.status : 0);
              continue;
            }
            throw e;
          }
        }
      }
    } catch (e) {
      const err = this.lifetime.signal.aborted ? new ApiError(499, 'CLIENT_CLOSED', '客户端已断开连接。') : idle?.timedOut ? new ApiError(504, 'TIMEOUT', 'Provider request timed out.')
        : active.signal.aborted ? new ApiError(499, 'CANCELLED', '客户端已取消请求。') : e instanceof ApiError ? e : upstreamError();
      log.statusCode = err.status;
      if (err instanceof UpstreamStatus && err.status === 429) {
        const wait = retryAfterMs(err.retryAfter);
        if (wait != null) metrics.retryAt = Date.now() + wait;
      }
      // 上游错误原文可能回显用户输入。仅向本轮调用方返回处理过的详情，不落入本地历史。
      log.error = err instanceof UpstreamStatus ? '上游拒绝了请求（HTTP ' + err.status + '）。' : err.message;
      await this.error(err);
    } finally {
      idle?.clear();
      clearTimeout(cancelTimer);
      signal.removeEventListener('abort', abort);
      this.cancelTurn = undefined;
      if (log.attempts && idle?.timedOut && !metrics.failedStatus) {
        log.retryBlocked ??= metrics.hasGeneration || metrics.hasOutput ? 'result' : 'uncertain';
        if (metrics.firstByteMs != null) log.streamInterrupted = true;
      }
      // 1000 是对端明确正常关闭的信号，不能把网络掉线一律当成停止。
      const clientStopped = cancellationRequested || (this.lifetime.signal.aborted && this.client.peerCloseCode === 1000);
      if (!clientStopped && this.lifetime.signal.aborted && log.attempts && !metrics.terminal) {
        log.retryBlocked ??= metrics.hasGeneration ? 'result' : 'uncertain';
      }
      settleInference(log, metrics);
      if (!prewarm) monitor.finish(metrics);
      if (!prewarm && settings.logRequests) recordInferenceLog(this.db, log, plan.all, metrics, start);
    }
  }
  async run() {
    let tail = Promise.resolve(), queued = 0, bytes = 0;
    void this.client.closed.then(() => this.lifetime.abort());
    try {
      // Keep reading control messages while a turn is streaming. Only creates enter the bounded FIFO.
      for await (const text of this.client) {
        if (typeof text !== 'string') { void this.client.close(1003, 'Expected text'); break; }
        let raw: unknown;
        try { raw = JSON.parse(text); } catch { /* invalid request below */ }
        if (!isRecord(raw)) { await this.error(bad('Expected a JSON event.')); continue; }
        if (raw.type === 'response.cancel' || raw.type === 'response.interrupt') {
          this.cancelTurn?.(text);
          continue;
        }
        if (raw.type !== 'response.create') { await this.error(bad('Expected response.create.')); continue; }
        const size = Buffer.byteLength(text);
        if (++queued > 8 || (bytes += size) > MAX_WS_MESSAGE) { void this.client.close(1009, 'Too many queued turns'); break; }
        const create = raw;
        tail = tail.then(() => this.turn(create, size)).catch(e => this.error(e)).catch(() => this.client.terminate())
          .finally(() => { queued--; bytes -= size; });
      }
    } finally {
      this.lifetime.abort(); await tail; await this.retire(); await this.client.close();
    }
  }
}
export function handleResponsesWebSocket(db: SwitchDb, req: IncomingMessage, path: string, originalUrl: string, client: WebSocketConnection, onTurn: () => void, fallbackUntil: Map<string, number>) {
  return new ResponsesSession(db, req, path, originalUrl, client, onTurn, fallbackUntil).run();
}
