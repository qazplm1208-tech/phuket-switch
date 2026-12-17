import { randomUUID } from 'node:crypto';
import type { IncomingMessage } from 'node:http';
import type { Provider } from '../shared/types.js';
import { ApiError, bad, createIdleTimeout, elapsed, isRecord, own, redactRecognizable, upstreamError } from './common.js';
import { codexSupportsWebSockets } from './configSync.js';
import type { SwitchDb } from './db.js';
import { readJson } from './httpClient.js';
import {
  emptyMediaBridge,
  executeClientVideoCalls,
  extractEventErrorDetail,
  hasClientVideoCalls,
  MAX_VIDEO_TOOL_ROUNDS,
  mediaRetryHandler,
  prepareMediaBridge,
} from './mediaBridge.js';
import { responseShell } from './protocolJson.js';
import { anthropicEventTranslator, anthropicToResponsesResponse } from './protocolTranslator.js';
import { extractSessionHeader, planInference, providerRetries, recordInferenceLog, retryable, SAFE_OPENAI_CLIENT_HEADERS } from './proxyRouting.js';
import { StreamMetrics } from './streamMetrics.js';
import { sseFrames, type Wire } from './translatedSse.js';
import { adaptiveFetch, isPreDeliveryNetworkError, readBodyBytes } from './upstreamTransport.js';
import { connectWebSocket, MAX_WS_MESSAGE, type WebSocketConnection } from './wsCodec.js';

type Attempt = ReturnType<ReturnType<typeof planInference>['prepare']>;
const terminal = new Set(['response.completed', 'response.incomplete', 'response.failed', 'error']);
const beta = 'responses_websockets=2026-02-06';
const MAX_UPSTREAM_ERROR = 16 * 1024;
class UpstreamStatus extends ApiError {
  constructor(status: number, code = 'UPSTREAM_ERROR', message = `Provider returned status ${status}.`, readonly retryAfter?: string | null) {
    super(status, code, message);
  }
}
async function readUpstreamStatus(response: Response, redact: (text: string) => string, touch: () => void): Promise<UpstreamStatus> {
  let code = 'UPSTREAM_ERROR';
  let message = `Provider returned status ${response.status}.`;
  try {
    const raw = (await readBodyBytes(response, MAX_UPSTREAM_ERROR, true, touch)).toString('utf8').trim();
    if (raw) {
      const parsed: unknown = JSON.parse(raw);
      const err = isRecord(parsed) ? (isRecord(parsed.error) ? parsed.error : parsed) : null;
      if (err) {
        const rawCode = typeof err.code === 'string' && err.code.trim() ? err.code.trim()
          : typeof err.type === 'string' && err.type.trim() ? err.type.trim() : '';
        const rawMsg = typeof err.message === 'string' && err.message.trim() ? err.message.trim() : '';
        if (rawCode) code = redact(rawCode).slice(0, 128);
        if (rawMsg) message = redact(rawMsg).slice(0, 2000);
      }
    }
  } catch { /* non-JSON or unreadable error body keeps generic status message */ }
  return new UpstreamStatus(response.status, code, message, response.headers.get('retry-after'));
}
class SocketClosedBeforeEvent extends Error {}
function isHttpPreviousResponseIdError(status: number, message: string) {
  return status === 400 && /previous_response_id/i.test(message) && /http|api[- ]?key/i.test(message);
}
function isPreviousResponseNotFoundError(status: number, code: string, message: string) {
  return status === 400 && (/previous_response_not_found/i.test(code) || /previous[_ ]response.*not[_ ]found/i.test(message));
}
function errorStatus(ev: Wire) {
  if (ev.type !== 'error' && ev.type !== 'response.failed') return 0;
  const detail = ev.error ?? ev.response?.error;
  const status = Number(ev.status ?? detail?.status ?? ev.status_code ?? detail?.status_code);
  return Number.isInteger(status) && status >= 400 && status < 600 ? status : detail?.type === 'overloaded_error' ? 529 : 0;
}
function safeClientHeaders(req: IncomingMessage) {
  const headers: Record<string, string> = {};
  for (const name of SAFE_OPENAI_CLIENT_HEADERS) {
    const value = req.headers[name]; if (typeof value === 'string' && value.trim()) headers[name] = value;
  }
  return headers;
}
interface Delivery { event: Wire; text?: string }
async function* socketEvents(ws: WebSocketConnection, body: Wire): AsyncGenerator<Delivery> {
  const { stream: _stream, ...create } = body;
  try { await ws.sendText(JSON.stringify({ ...create, type: 'response.create' })); }
  catch (e) { if (!ws.isOpen) throw new SocketClosedBeforeEvent(); throw e; }
  let received = false;
  for (;;) {
    const text = await ws.readMessage();
    if (text === null && !received) throw new SocketClosedBeforeEvent();
    if (typeof text !== 'string') throw upstreamError();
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
async function* httpEvents(a: Attempt, safeHeaders: Record<string, string>, model: string, signal: AbortSignal, redact: (text: string) => string, touch: () => void, intercept: (status: number) => boolean, expandedInput?: unknown[], onTurnState?: (value: string) => void): AsyncGenerator<Delivery> {
  const { generate: _generate, ...body } = a.body;
  if (expandedInput && !a.toClaude) { body.input = expandedInput; delete body.previous_response_id; }
  const response = await adaptiveFetch(a.url, { method: 'POST', signal, redirect: 'error', body: JSON.stringify({ ...body, stream: true }),
    headers: { ...(a.toClaude ? {} : safeHeaders), ...a.headers, 'content-type': 'application/json', accept: 'text/event-stream' } });
  touch();
  const nextTurnState = response.headers.get('x-codex-turn-state')?.trim();
  if (nextTurnState) onTurnState?.(nextTurnState);
  if (intercept(response.status)) {
    // A failed gateway may leave its body open. Only wait for details on the final rejection.
    await response.body?.cancel();
    throw new UpstreamStatus(response.status, undefined, undefined, response.headers.get('retry-after'));
  }
  if (!response.ok) throw await readUpstreamStatus(response, redact, touch);
  if (/text\/event-stream/i.test(response.headers.get('content-type') ?? '')) {
    if (!response.body) throw upstreamError();
    const translator = a.toClaude ? anthropicEventTranslator(model) : undefined;
    for await (const v of sseFrames(response.body, a.toClaude ? 16 * 1024 * 1024 : MAX_WS_MESSAGE, touch)) {
      if (translator && retryable(errorStatus(v))) throw new UpstreamStatus(errorStatus(v));
      for (const event of translator ? translator.convert(v) : [v]) {
        yield { event }; if (terminal.has(event.type)) return;
      }
    }
    throw upstreamError(); // An EOF without a terminal event is not a successful turn.
  }
  const json = await readJson(response, a.toClaude ? 16 * 1024 * 1024 : MAX_WS_MESSAGE, touch);
  if (!isRecord(json)) throw upstreamError();
  for (const event of snapshotEvents(a.toClaude ? anthropicToResponsesResponse(json, model) : json, model)) yield { event };
}

const historyLimit = 32 * 1024 * 1024;
interface LastResponse { id: string; provider: string; items: unknown[]; bytes: number }
interface Prewarm {
  items: unknown[];
  bytes: number;
  instructions: unknown;
  tools: unknown;
  prompt_cache_key: unknown;
  prompt_cache_retention: unknown;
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
  private readonly fallback = new Set<string>();
  private readonly permanentFallback = new Set<string>();
  private readonly prewarms = new Map<string, Prewarm>();
  private readonly headers: Record<string, string>;
  private readonly sessionVideoIds = new Set<string>();
  private sessionIdentity?: string;
  private turnState?: string;
  private upstream?: { provider: Provider; url: string; ws: WebSocketConnection };
  private previousProvider?: string;
  // Only the last continuation is cached, in memory. Stateless HTTP providers (especially
  // Messages) cannot resolve Codex's incremental previous_response_id + new-input turn.
  private last?: LastResponse;
  // Older IDs need only their owner, so a provider switch never leaks another group's ID.
  private readonly owners = new Map<string, string | null>();
  private remember(id: unknown, provider: string | null) {
    if (typeof id !== 'string' || !id || id.length > 512) return;
    this.owners.set(id, provider);
    if (this.owners.size > 128) this.owners.delete(this.owners.keys().next().value!);
  }
  private active?: AbortController;
  constructor(private readonly db: SwitchDb, req: IncomingMessage, private readonly path: string, private readonly originalUrl: string,
    private readonly client: WebSocketConnection, private readonly onTurn: () => void) {
    this.headers = safeClientHeaders(req);
    this.sessionIdentity = extractSessionHeader(k => this.headers[k]);
    this.turnState = this.headers['x-codex-turn-state'];
  }
  private async retire() {
    const old = this.upstream; this.upstream = undefined; await old?.ws.close();
  }
  private async connection(p: Provider, a: Attempt, signal: AbortSignal, budgetMs: number, headers = this.headers) {
    if (this.upstream?.ws.isOpen) return this.upstream.ws;
    // The deadline covers the upgrade, not the lifetime of the successfully warmed socket.
    const dialing = new AbortController(), abort = () => dialing.abort();
    signal.throwIfAborted(); signal.addEventListener('abort', abort, { once: true });
    const timer = setTimeout(abort, budgetMs).unref();
    try {
      const url = new URL(a.url);
      // The codec accepts HTTP(S) endpoint URLs too; the dialer validates scheme and userinfo.
      const ws = await connectWebSocket(url, { ...headers, ...(this.turnState ? { 'x-codex-turn-state': this.turnState } : {}), 'openai-beta': beta, Authorization: a.headers.Authorization }, dialing.signal);
      const upstreamTurnState = ws.responseHeaders['x-codex-turn-state'];
      if (typeof upstreamTurnState === 'string' && upstreamTurnState.trim()) this.turnState = upstreamTurnState.trim();
      this.upstream = { provider: p, url: a.url, ws }; return ws;
    } catch {
      signal.throwIfAborted();
      // No application frame was sent. Includes non-101 handshakes and unreachable WS endpoints.
      this.permanentFallback.add(p.id); this.fallback.add(p.id); return undefined;
    } finally { clearTimeout(timer); signal.removeEventListener('abort', abort); }
  }
  private async error(e: unknown) {
    const err = e instanceof ApiError ? e : upstreamError();
    if (this.client.isOpen) await this.client.sendText(JSON.stringify({ type: 'error', status: err.status, error: { code: err.code, message: err.message } }));
  }
  private async turn(raw: Wire, requestBytes: number) {
    if (this.lifetime.signal.aborted || !this.client.isOpen) return;
    const start = performance.now(), settings = this.db.state('proxySettings');
    const prewarm = raw.generate === false && !raw.previous_response_id && requestBytes <= historyLimit;
    if (!prewarm) this.onTurn();
    const { type: _type, ...body } = raw;
    const id = raw.previous_response_id, prewarmed = this.prewarms.get(id);
    if (prewarmed) {
      body.input = prewarmed.items.concat(inputItems(raw.input));
      for (const field of ['instructions', 'tools', 'prompt_cache_key', 'prompt_cache_retention', 'reasoning', 'text', 'parallel_tool_calls', 'tool_choice', 'include', 'service_tier'] as const) {
        if (body[field] === undefined && prewarmed[field] !== undefined) body[field] = prewarmed[field];
      }
    }
    const meta = own(body.client_metadata);
    const bodyIdentity = (typeof body.prompt_cache_key === 'string' && body.prompt_cache_key.trim())
      || (typeof meta.session_id === 'string' && meta.session_id.trim())
      || (typeof meta.thread_id === 'string' && meta.thread_id.trim())
      || undefined;
    if (bodyIdentity) this.sessionIdentity = bodyIdentity;
    else if (!this.sessionIdentity) this.sessionIdentity = randomUUID();
    // Reset turn-scoped sticky token when a new root turn starts without a client-supplied token.
    if (!id && !prewarm && !this.headers['x-codex-turn-state']) this.turnState = undefined;
    const baseTurnHeaders: Record<string, string> = {
      ...this.headers,
      ...(!this.headers['session_id'] && !this.headers['session-id'] && this.sessionIdentity ? { session_id: this.sessionIdentity } : {}),
      ...(this.turnState ? { 'x-codex-turn-state': this.turnState } : {}),
    };
    const plan = planInference(this.db, { method: 'POST', path: this.path, originalUrl: this.originalUrl,
      body: { ...body, stream: true }, get: k => baseTurnHeaders[k.toLowerCase()] }, settings);
    const { log } = plan; log.transport = 'websocket';
    const metrics = new StreamMetrics(start), idle = prewarm ? undefined : createIdleTimeout(settings.requestTimeoutMs);
    this.active = new AbortController();
    const upgradeMs = Math.max(1, Math.min(8000, Math.floor(settings.requestTimeoutMs / 2)));
    const signals = [this.active.signal, this.lifetime.signal];
    if (idle) signals.push(idle.signal);
    const signal = AbortSignal.any(signals);
    let delivered = false, writing = false;
    const abort = () => { this.upstream?.ws.terminate(); if (writing) this.client.terminate(); };
    signal.addEventListener('abort', abort, { once: true });
    try {
      const list = plan.selectProviders();
      if (!list.length) throw new ApiError(503, 'NO_PROVIDER', 'No active provider is available for this protocol.');
      for (const [i, p] of list.entries()) {
        const owner = prewarmed ? null : this.owners.has(id) ? this.owners.get(id) : this.previousProvider;
        const stale = owner !== undefined && owner !== p.id;
        const prior = this.last?.provider === p.id && this.last.id === id ? this.last : undefined;
        const translatedInput = prior && p.protocol === 'anthropic-messages' ? prior.items.concat(inputItems(body.input)) : undefined;
        const a = plan.prepare(p, i, translatedInput), old = this.upstream;
        const eligible = codexSupportsWebSockets(p, undefined, settings);
        if (old && (!eligible || this.fallback.has(p.id) || old.provider.id !== p.id || old.url !== a.url || old.provider.apiKey !== p.apiKey)) await this.retire();
        // Never send a different provider's ID, or a synthetic prewarm ID, upstream.
        if (stale) delete a.body.previous_response_id;
        else if (a.toClaude && id && !prior && !prewarm) throw new ApiError(400, 'previous_response_not_found', 'Send the full input for this Messages turn.');
        if (!idle) {
          if (eligible && !this.fallback.has(p.id)) await this.connection(p, a, signal, upgradeMs, baseTurnHeaders);
          const response = responseShell(a.body.model || plan.model); this.remember(response.id, null);
          this.prewarms.set(response.id, {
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
        const fullInput = () => prior ? prior.items.concat(currentTurnInput) : currentTurnInput;
        const turnHeaders = { ...baseTurnHeaders };
        const mediaRetry = mediaRetryHandler({ body: a.body, headers: turnHeaders, provider: p, model: plan.model, bridge, signal });
        const hasFailover = i + 1 < list.length, retries = providerRetries(settings, hasFailover, log, signal, idle.touch);
        const canHybrid = (status: number) => !!a.retryModel && a.body.model !== a.retryModel && [502, 503].includes(status);
        const cacheTurn = a.toClaude || raw.store === false;
        let wsReconnected = false, forceExpanded = false;

        for (;;) {
          signal.throwIfAborted(); a.updateModelLog();
          const redact = (text: string) => plan.all.reduce((s, item) => item.apiKey ? s.replaceAll(item.apiKey, '[REDACTED]') : s, redactRecognizable(text));
          const reusedUpstream = Boolean(this.upstream?.ws.isOpen);
          let activeWs: WebSocketConnection | undefined;
          let firstRound = true;
          const attempt = retries.watchFirstByte(() => activeWs?.terminate());
          const received = () => { attempt.clear(); idle.touch(); };
          const intercept = (status: number) => firstRound && !delivered && (canHybrid(status) || (retryable(status) && retries.available));
          const deliveries = async (outgoing: Wire, expandedForHttp?: unknown[]) => {
            activeWs = eligible && !this.fallback.has(p.id) ? await this.connection(p, a, attempt.signal, upgradeMs, turnHeaders) : undefined;
            if (activeWs) {
              idle.touch();
              return socketEvents(activeWs, outgoing);
            }
            return httpEvents({ ...a, body: outgoing }, turnHeaders, plan.model, attempt.signal, redact, received, intercept, expandedForHttp, ts => {
              this.turnState = ts;
              turnHeaders['x-codex-turn-state'] = ts;
            });
          };
          const checkEvent = (event: Wire) => {
            attempt.signal.throwIfAborted(); received();
            const status = errorStatus(event);
            if (delivered || !firstRound || (event.type !== 'error' && event.type !== 'response.failed')) return status;
            const message = extractEventErrorDetail(event);
            const code = event.error?.code ?? event.response?.error?.code ?? event.code ?? event.error?.type ?? event.response?.error?.type;
            if (mediaRetry.shouldRetry(status, message, code)) {
              throw new UpstreamStatus(status, typeof code === 'string' ? redact(code) : undefined, redact(message));
            }
            if (intercept(status)) throw new UpstreamStatus(status);
            if (activeWs ? wsReconnected && prior && !forceExpanded && isPreviousResponseNotFoundError(status, code, message)
              : isHttpPreviousResponseIdError(status, message)) {
              throw new UpstreamStatus(status, typeof code === 'string' ? redact(code) : undefined, redact(message));
            }
            return status;
          };
          try {
            if (bridge.hasClientVideo) {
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
                this.remember(completedResp?.id, p.id);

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
                const toolOutputs = await executeClientVideoCalls(output, undefined, signal);
                idle.touch();
                if (!toolOutputs.length) {
                  finalEvents = roundEvents;
                  finalOutputItems = output;
                  finalCompletedResponse = completedResp;
                  finalStatus = 200;
                  break;
                }

                accumulatedInput = accumulatedInput.concat(output, toolOutputs);
                if (cacheTurn) cacheBytes += Buffer.byteLength(JSON.stringify(output)) + Buffer.byteLength(JSON.stringify(toolOutputs));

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
              for (const { event, text } of finalEvents) {
                signal.throwIfAborted();
                const status = errorStatus(event);
                metrics.observe(event);
                if (metrics.failed) log.error = 'Provider stream failed.';
                log.statusCode = status || (metrics.failed ? 502 : finalStatus);
                this.remember(event.response?.id, p.id);
                delivered = writing = true; this.previousProvider = p.id;
                const payload = text ?? JSON.stringify(event);
                await this.client.sendText(payload); writing = false;
              }
              if (cacheTurn && typeof finalCompletedResponse?.id === 'string' && (!id || prior || stale)) {
                const finalBytes = cacheBytes + Buffer.byteLength(JSON.stringify(finalOutputItems));
                this.last = finalBytes <= historyLimit
                  ? { id: finalCompletedResponse.id, provider: p.id, items: accumulatedInput.concat(finalOutputItems), bytes: finalBytes }
                  : undefined;
              }
              return;
            }

            const events = await deliveries(a.body, prior && !a.toClaude && raw.store === false ? fullInput() : undefined);
            const outputItems: Wire[] = [];
            const cacheBytes = (prior?.bytes ?? 0) + enrichedRequestBytes;
            let outputItemsBytes = 0;
            for await (const { event, text } of checkedEvents(events, checkEvent, mediaRetry.pending)) {
              const status = errorStatus(event);
              metrics.firstByteMs ??= elapsed(start); metrics.observe(event);
              if (metrics.failed) log.error = 'Provider stream failed.';
              log.statusCode = status || (metrics.failed ? 502 : 200);
              this.remember(event.response?.id, p.id);
              delivered = writing = true; this.previousProvider = p.id;
              const payload = text ?? JSON.stringify(event);
              await this.client.sendText(payload); writing = false;
              if (cacheTurn && event.type === 'response.output_item.done' && isRecord(event.item)) {
                outputItemsBytes += Buffer.byteLength(payload);
                if (cacheBytes + outputItemsBytes <= historyLimit) outputItems.push(event.item);
              }
              if (event.type === 'response.completed' || event.type === 'response.incomplete') {
                const r = event.response, hasOutput = Array.isArray(r?.output) && r.output.length > 0;
                // The final envelope normally repeats the output_item.done frames. Retain only one copy.
                const finalBytes = cacheBytes + (hasOutput ? Buffer.byteLength(payload) : outputItemsBytes);
                this.last = cacheTurn && typeof r?.id === 'string' && (!id || prior || stale) && finalBytes <= historyLimit
                  ? { id: r.id, provider: p.id, items: fullInput().concat(hasOutput ? r.output : outputItems), bytes: finalBytes } : undefined;
              }
            }
            return;
          } catch (e) {
            attempt.clear();
            signal.throwIfAborted();
            if (activeWs) await this.retire(); // no outstanding frames may bleed into the next attempt/turn
            if (delivered || !firstRound) throw e;
            if (!attempt.timedOut && e instanceof SocketClosedBeforeEvent) {
              // Idle pooled connections can appear open until the first write of the next turn.
              if (reusedUpstream && !wsReconnected) {
                wsReconnected = true; log.retryCount = (log.retryCount ?? 0) + 1;
              } else this.fallback.add(p.id);
              continue;
            }
            if (e instanceof UpstreamStatus) {
              if (await mediaRetry.retry(e.status, e.message, e.code)) {
                idle.touch();
                if (bridge.usedVideoFallback) this.sessionVideoIds.clear();
                if (activeWs && prior) wsReconnected = true;
                currentTurnInput = inputItems(a.body.input).slice(forceExpanded ? prior?.items.length ?? 0 : 0);
                enrichedRequestBytes = Math.max(inputBytes, Buffer.byteLength(JSON.stringify(currentTurnInput)));
                log.retryCount = (log.retryCount ?? 0) + 1;
                continue;
              }
              const httpRejected = !activeWs && isHttpPreviousResponseIdError(e.status, e.message);
              const lostOnReconnect = activeWs && wsReconnected && isPreviousResponseNotFoundError(e.status, e.code, e.message);
              if ((httpRejected || lostOnReconnect) && prior && !forceExpanded) {
                forceExpanded = true; a.body.input = fullInput(); delete a.body.previous_response_id;
                log.retryCount = (log.retryCount ?? 0) + 1;
                continue;
              }
              if (httpRejected && !prior) {
                if (eligible && !this.permanentFallback.has(p.id) && !wsReconnected) {
                  this.fallback.delete(p.id); wsReconnected = true; log.retryCount = (log.retryCount ?? 0) + 1;
                  continue;
                }
                throw new ApiError(400, 'previous_response_not_found', 'Upstream HTTP fallback does not support previous_response_id; resend full input.');
              }
            }
            if (e instanceof UpstreamStatus && canHybrid(e.status)) { a.body.model = a.retryModel; log.fastFallback = true; continue; }
            if (retries.available && (attempt.timedOut || (e instanceof UpstreamStatus && retryable(e.status)) || isPreDeliveryNetworkError(e))) {
              if (hasFailover) break;
              if (activeWs) wsReconnected = true;
              await retries.wait(e instanceof UpstreamStatus ? e.retryAfter : undefined);
              continue;
            }
            throw e;
          } finally { attempt.clear(); }
        }
      }
    } catch (e) {
      const err = this.lifetime.signal.aborted ? new ApiError(499, 'CLIENT_CLOSED', 'Client disconnected.') : idle?.timedOut ? new ApiError(504, 'TIMEOUT', 'Provider request timed out.')
        : this.active.signal.aborted ? new ApiError(499, 'CANCELLED', 'Response cancelled.') : e instanceof ApiError ? e : upstreamError();
      log.statusCode = err.status; log.error = err.message; await this.error(err);
    } finally {
      idle?.clear();
      signal.removeEventListener('abort', abort); this.active = undefined;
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
          if (this.upstream?.ws.isOpen && this.active) await this.upstream.ws.sendText(text);
          else this.active?.abort();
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
export function handleResponsesWebSocket(db: SwitchDb, req: IncomingMessage, path: string, originalUrl: string, client: WebSocketConnection, onTurn: () => void) {
  return new ResponsesSession(db, req, path, originalUrl, client, onTurn).run();
}
