import type { IncomingMessage } from 'node:http';
import type { Provider } from '../shared/types.js';
import { ApiError, bad, createIdleTimeout, elapsed, isRecord, redactRecognizable, upstreamError } from './common.js';
import { codexSupportsWebSockets } from './configSync.js';
import type { SwitchDb } from './db.js';
import { readJson } from './httpClient.js';
import {
  executeClientVideoCalls,
  extractEventErrorDetail,
  hasClientVideoCalls,
  isAudioUnsupportedRouteError,
  MAX_AUDIO_ROUTE_RETRIES,
  MAX_VIDEO_TOOL_ROUNDS,
  prepareMediaBridge,
  requestHasInputAudio,
  rotateAudioRouteIdentity,
} from './mediaBridge.js';
import { responseShell } from './protocolJson.js';
import { anthropicEventTranslator, anthropicToResponsesResponse } from './protocolTranslator.js';
import { planInference, recordInferenceLog, retryable } from './proxyRouting.js';
import { StreamMetrics } from './streamMetrics.js';
import { sseFrames, type Wire } from './translatedSse.js';
import { adaptiveFetch, isPreDeliveryNetworkError, readBodyBytes } from './upstreamTransport.js';
import { connectWebSocket, MAX_WS_MESSAGE, type WebSocketConnection } from './wsCodec.js';

type Attempt = ReturnType<ReturnType<typeof planInference>['prepare']>;
const terminal = new Set(['response.completed', 'response.incomplete', 'response.failed', 'error']);
const beta = 'responses_websockets=2026-02-06';
const MAX_UPSTREAM_ERROR = 16 * 1024;
class UpstreamStatus extends ApiError {
  constructor(status: number, code = 'UPSTREAM_ERROR', message = `Provider returned status ${status}.`) {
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
  return new UpstreamStatus(response.status, code, message);
}
class SocketClosedBeforeEvent extends Error {}
class AudioRouteRetry extends Error {}
function errorStatus(ev: Wire) {
  if (ev.type !== 'error' && ev.type !== 'response.failed') return 0;
  const status = Number(ev.status ?? ev.error?.status ?? ev.response?.error?.status);
  return Number.isInteger(status) && status >= 400 && status < 600 ? status : ev.error?.type === 'overloaded_error' ? 529 : 0;
}
function safeClientHeaders(req: IncomingMessage) {
  const headers: Record<string, string> = {};
  for (const name of ['session-id', 'thread-id', 'x-client-request-id', 'user-agent', 'originator']) {
    const value = req.headers[name]; if (typeof value === 'string') headers[name] = value;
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
async function* httpEvents(a: Attempt, safeHeaders: Record<string, string>, model: string, signal: AbortSignal, redact: (text: string) => string, touch: () => void, expandedInput?: unknown[]): AsyncGenerator<Delivery> {
  const { generate: _generate, ...body } = a.body;
  if (expandedInput && !a.toClaude) { body.input = expandedInput; delete body.previous_response_id; }
  const response = await adaptiveFetch(a.url, { method: 'POST', signal, redirect: 'error', body: JSON.stringify({ ...body, stream: true }),
    headers: { ...(a.toClaude ? {} : safeHeaders), ...a.headers, 'content-type': 'application/json', accept: 'text/event-stream' } });
  touch();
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
function inputItems(input: unknown): unknown[] {
  return Array.isArray(input) ? input : typeof input === 'string' ? [{ role: 'user', content: input }] : [];
}

class ResponsesSession {
  private readonly lifetime = new AbortController();
  private readonly fallback = new Set<string>();
  private readonly headers: Record<string, string>;
  private readonly sessionVideoIds = new Set<string>();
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
      const ws = await connectWebSocket(url, { ...headers, 'openai-beta': beta, Authorization: a.headers.Authorization }, dialing.signal);
      this.upstream = { provider: p, url: a.url, ws }; return ws;
    } catch {
      signal.throwIfAborted();
      // No application frame was sent. Includes non-101 handshakes and unreachable WS endpoints.
      this.fallback.add(p.id); return undefined;
    } finally { clearTimeout(timer); signal.removeEventListener('abort', abort); }
  }
  private async error(e: unknown) {
    const err = e instanceof ApiError ? e : upstreamError();
    if (this.client.isOpen) await this.client.sendText(JSON.stringify({ type: 'error', status: err.status, error: { code: err.code, message: err.message } }));
  }
  private async turn(raw: Wire, requestBytes: number) {
    if (this.lifetime.signal.aborted || !this.client.isOpen) return;
    const start = performance.now(), settings = this.db.state('proxySettings');
    const prewarm = raw.generate === false && (!Array.isArray(raw.input) || raw.input.length === 0);
    if (!prewarm) this.onTurn();
    const { type: _type, ...body } = raw;
    const plan = planInference(this.db, { method: 'POST', path: this.path, originalUrl: this.originalUrl,
      body: { ...body, stream: true }, get: k => this.headers[k] }, settings);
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
        const id = raw.previous_response_id, owner = this.owners.has(id) ? this.owners.get(id) : this.previousProvider;
        const stale = owner !== undefined && owner !== p.id;
        const prior = this.last?.provider === p.id && this.last.id === id ? this.last : undefined;
        const rawFullInput = () => prior ? prior.items.concat(inputItems(raw.input)) : inputItems(raw.input);
        const a = plan.prepare(p, i, prior && p.protocol === 'anthropic-messages' ? rawFullInput() : undefined), old = this.upstream;
        const eligible = codexSupportsWebSockets(p, undefined, settings) && !this.fallback.has(p.id);
        if (old && (!eligible || old.provider.id !== p.id || old.url !== a.url || old.provider.apiKey !== p.apiKey)) await this.retire();
        // Never send a different provider's ID, or a synthetic prewarm ID, upstream.
        if (stale) delete a.body.previous_response_id;
        else if (a.toClaude && id && !prior && !prewarm) throw new ApiError(400, 'previous_response_not_found', 'Send the full input for this Messages turn.');
        if (!idle) {
          if (eligible) await this.connection(p, a, signal, upgradeMs);
          const response = responseShell(a.body.model || plan.model); this.remember(response.id, null);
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
          : { modified: false, hasAudio: false, hasClientVideo: false, hasServerVideo: false, videoIds: [] };
        for (const vid of bridge.videoIds) this.sessionVideoIds.add(vid);
        const currentTurnInput = a.toClaude ? inputItems(raw.input) : inputItems(a.body.input);
        const enrichedRequestBytes = bridge.modified ? Buffer.byteLength(JSON.stringify(currentTurnInput)) : requestBytes;
        const fullInput = () => prior ? prior.items.concat(currentTurnInput) : currentTurnInput;
        const hasAudio = !a.toClaude && p.protocol === 'openai-responses' && (bridge.hasAudio || requestHasInputAudio(a.body));
        const turnHeaders = { ...this.headers };
        let audioRetries = 0;

        for (;;) {
          signal.throwIfAborted(); a.updateModelLog();
          const redact = (text: string) => plan.all.reduce((s, item) => item.apiKey ? s.replaceAll(item.apiKey, '[REDACTED]') : s, redactRecognizable(text));
          const cacheTurn = a.toClaude || raw.store === false;
          const canHybrid = (status: number) => !!a.retryModel && a.body.model !== a.retryModel && [502,503].includes(status);
          let activeWs: WebSocketConnection | undefined;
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
                const ws = eligible && !this.fallback.has(p.id) ? await this.connection(p, a, signal, upgradeMs, turnHeaders) : undefined;
                if (ws) idle.touch();
                activeWs = ws;
                const roundAttempt: Attempt = { ...a, body: roundBody };
                const expandedForHttp = !ws && roundBody.store === false
                  ? (round === 0 ? (prior ? accumulatedInput : undefined) : accumulatedInput)
                  : undefined;
                const events = ws
                  ? socketEvents(ws, roundBody)
                  : httpEvents(roundAttempt, turnHeaders, plan.model, signal, redact, idle.touch, expandedForHttp);

                const roundEvents: Delivery[] = [];
                const roundOutputItems: Wire[] = [];
                let terminalEvent: Wire | undefined;

                for await (const delivery of events) {
                  signal.throwIfAborted();
                  idle.touch();
                  const { event } = delivery;
                  const status = errorStatus(event);
                  if (round === 0 && !delivered) {
                    if (canHybrid(status) || (retryable(status) && i + 1 < list.length)) throw new UpstreamStatus(status);
                    if (hasAudio && audioRetries < MAX_AUDIO_ROUTE_RETRIES && isAudioUnsupportedRouteError(status, extractEventErrorDetail(event))) {
                      throw new AudioRouteRetry();
                    }
                  }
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

            const ws = eligible && !this.fallback.has(p.id) ? await this.connection(p, a, signal, upgradeMs, turnHeaders) : undefined;
            if (ws) idle.touch();
            activeWs = ws;
            const events = ws ? socketEvents(ws, a.body) : httpEvents(a, turnHeaders, plan.model, signal, redact, idle.touch, prior && !a.toClaude && raw.store === false ? fullInput() : undefined);
            const outputItems: Wire[] = [];
            let cacheBytes = (prior?.bytes ?? 0) + enrichedRequestBytes;
            for await (const { event, text } of events) {
              signal.throwIfAborted();
              idle.touch();
              const status = errorStatus(event);
              if (!delivered && (canHybrid(status) || (retryable(status) && i + 1 < list.length))) throw new UpstreamStatus(status);
              if (!delivered && hasAudio && audioRetries < MAX_AUDIO_ROUTE_RETRIES && isAudioUnsupportedRouteError(status, extractEventErrorDetail(event))) {
                throw new AudioRouteRetry();
              }
              metrics.firstByteMs ??= elapsed(start); metrics.observe(event);
              if (metrics.failed) log.error = 'Provider stream failed.';
              log.statusCode = status || (metrics.failed ? 502 : 200);
              this.remember(event.response?.id, p.id);
              delivered = writing = true; this.previousProvider = p.id;
              const payload = text ?? JSON.stringify(event);
              await this.client.sendText(payload); writing = false;
              if (cacheTurn && event.type === 'response.output_item.done' && isRecord(event.item) && (cacheBytes += Buffer.byteLength(payload)) <= historyLimit) outputItems.push(event.item);
              if (event.type === 'response.completed' || event.type === 'response.incomplete') {
                const r = event.response;
                cacheBytes += Buffer.byteLength(payload);
                this.last = cacheTurn && typeof r?.id === 'string' && (!id || prior || stale) && cacheBytes <= historyLimit
                  ? { id: r.id, provider: p.id, items: fullInput().concat(Array.isArray(r.output) && r.output.length ? r.output : outputItems), bytes: cacheBytes } : undefined;
              }
            }
            return;
          } catch (e) {
            signal.throwIfAborted();
            if (activeWs) await this.retire(); // no outstanding frames may bleed into the next attempt/turn
            if (delivered) throw e;
            if (e instanceof SocketClosedBeforeEvent) { this.fallback.add(p.id); continue; }
            if (hasAudio && audioRetries < MAX_AUDIO_ROUTE_RETRIES && (e instanceof AudioRouteRetry || (e instanceof UpstreamStatus && isAudioUnsupportedRouteError(e.status, e.message)))) {
              audioRetries++;
              rotateAudioRouteIdentity(a.body, turnHeaders);
              continue;
            }
            if (e instanceof UpstreamStatus && canHybrid(e.status)) { a.body.model = a.retryModel; log.fastFallback = true; continue; }
            if (i + 1 < list.length && (e instanceof UpstreamStatus && retryable(e.status) || isPreDeliveryNetworkError(e))) break;
            throw e;
          }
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
