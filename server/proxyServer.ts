import { migrateImagePrompts } from './configFiles.js';
import http from 'node:http';
import { Socket } from 'node:net';
import { acceptWebSocket, MAX_WS_MESSAGE, rejectUpgrade, type WebSocketConnection } from './wsCodec.js';
import { handleResponsesWebSocket } from './wsProxy.js';
import { acquireRequest, clearRequestGuard, hasResult, inspectRejection, RateLimitError, recordRetry, settleInference } from './inferenceGuard.js';
import { eventRetryAfterMs, generated, retryAfterMs, waitBudgetMs } from './inferenceOutcome.js';
import { adaptiveFetch, isPreDeliveryNetworkError, readBodyBytes } from './upstreamTransport.js';
import { once } from 'node:events';
import express from 'express';
import type { Request, Response as LocalResponse } from 'express';
import type { AppType, GptFastConfig, ProxyRequestLog, ProxySettings, ProxyStatus, ProxyTakeoverResult } from '../shared/types.js';
import type { SwitchDb } from './db.js';
import { ApiError, conflict, createIdleTimeout, elapsed, isRecord, loopbackRequest, notApplied, now, redactRecognizable } from './common.js';
import { applyProvider, restoreBackup } from './configSync.js';
import { isCodexOfficial } from './codexOfficialRoute.js';
import { forwardImage, IMAGE_ROUTES } from './imageProxy.js';
import { FILES_COLLECTION_ROUTES, FILES_CONTENT_ROUTES, FILES_ITEM_ROUTES, FILES_POST_ROUTES, forwardFiles } from './filesProxy.js';
import { readJson } from './httpClient.js';
import {
  emptyMediaBridge,
  executeClientVideoCalls,
  scopedVideoRegistry,
  extractEventErrorDetail,
  hasClientVideoCalls,
  isAudioUnsupportedRouteError,
  MAX_VIDEO_TOOL_ROUNDS,
  mediaRetryHandler,
  prepareMediaBridge,
} from './mediaBridge.js';
import { StreamMetrics } from './streamMetrics.js';
import { CacheMonitor, clearCacheMonitor, sessionFingerprint } from './cacheMonitor.js';
import { sseFrames, type Wire } from './translatedSse.js';
import { responsesToAnthropicResponse, anthropicToResponsesResponse, streamResponsesToAnthropicSse, streamAnthropicToResponsesSse } from './protocolTranslator.js';

import { dshPrefix, extractSessionHeader, geminiRoute, isClaude, isDesktopPath, isDshPath, planInference, providerRetries, recordInferenceLog, rejectBackup, retryable } from './proxyRouting.js';

function mediaError(value: unknown): value is Wire {
  return isRecord(value) && (value.type === 'error' || value.type === 'response.failed' || value.status === 'failed' || isRecord(value.error));
}

function googleError(err: ApiError) {
  const statuses: Record<number, string> = { 400: 'INVALID_ARGUMENT', 401: 'UNAUTHENTICATED', 403: 'PERMISSION_DENIED', 404: 'NOT_FOUND', 413: 'RESOURCE_EXHAUSTED', 429: 'RESOURCE_EXHAUSTED', 499: 'CANCELLED', 502: 'UNAVAILABLE', 503: 'UNAVAILABLE', 504: 'DEADLINE_EXCEEDED' };
  return { error: { code: err.status, message: err.message, status: statuses[err.status] ?? 'INTERNAL' } };
}
const inferenceError = (err: ApiError, anthropic: boolean) => anthropic
  ? { type: 'error', error: { type: err.status === 400 ? 'invalid_request_error' : 'api_error', message: err.message } }
  : { error: { code: err.code, message: err.message } };
function modelList(names: string[], upstream?: Record<string, any>) {
  const byId = new Map<string, Record<string, any>>();
  const add = (id: string, fields = {}) => byId.set(id, { id, object: 'model', owned_by: 'phuket-switch', created: 0, type: 'model', display_name: id, created_at: '1970-01-01T00:00:00Z', ...fields });
  for (const m of Array.isArray(upstream?.data) ? upstream.data : []) if (typeof m?.id === 'string') add(m.id, m);
  for (const id of names) if (!byId.has(id)) add(id);
  const data = [...byId.values()];
  return { ...upstream, object: 'list', data, first_id: data[0]?.id ?? null, last_id: data.at(-1)?.id ?? null, has_more: upstream?.has_more ?? false };
}
export class ProxyServer {
  private server: http.Server | null = null;
  private startedAt: string | null = null;
  private count = 0;
  private lastError?: string;
  private queue: Promise<unknown> = Promise.resolve();
  private readonly sessions = new Set<WebSocketConnection>();
  private readonly wsFallbackUntil = new Map<string, number>();
  private pending = new Set<Promise<void>>();
  constructor(private readonly db: SwitchDb) {}
  getStatus(): ProxyStatus {
    const settings = this.db.state('proxySettings'), running = !!this.server?.listening;
    return { running, settings, takeover: this.db.state('proxyTakeover'), baseUrl: running ? `http://${settings.host}:${settings.port}` : null, requestCount: this.count, startedAt: this.startedAt, ...(this.lastError ? { lastError: this.lastError } : {}) };
  }
  configRoot(app: AppType) {
    const status = this.getStatus(); return status.takeover[app] ? `http://${status.settings.host}:${status.settings.port}` : undefined;
  }
  private exclusive<T>(fn: () => Promise<T>): Promise<T> { const job = this.queue.then(fn, fn); this.queue = job.catch(() => {}); return job; }
  start() { return this.exclusive(async () => { await this.listen(); return this.getStatus(); }); }
  stop() { return this.exclusive(async () => { await this.close(); clearCacheMonitor(this.db); clearRequestGuard(this.db); return this.getStatus(); }); }
  private async listen() {
    if (this.server?.listening) return;
    const cfg = this.db.state('proxySettings');
    const app = express(); app.disable('x-powered-by'); app.enable('case sensitive routing');
    app.use((req, res, next) => {
      res.set('Cache-Control', 'no-store');
      if (!loopbackRequest(req)) return next(new ApiError(403, 'LOOPBACK_ONLY', 'Local clients only.'));
      next();
    });
    const track = (job: Promise<void>) => {
      this.pending.add(job); void job.finally(() => this.pending.delete(job)).catch(() => {}); return job;
    };
    app.use(IMAGE_ROUTES, express.json({ limit: '64mb' }), express.raw({ type: 'multipart/form-data', limit: '64mb' }));
    app.post(IMAGE_ROUTES, (req, res) => { this.count++; return track(forwardImage(this.db, req, res)); });
    app.use(FILES_POST_ROUTES, express.raw({ type: 'multipart/form-data', limit: '512mb' }));
    const filesHandler = (req: Request, res: LocalResponse) => { this.count++; return track(forwardFiles(this.db, req, res)); };
    app.post(FILES_POST_ROUTES, filesHandler);
    app.get(FILES_COLLECTION_ROUTES, filesHandler);
    app.get(FILES_ITEM_ROUTES, filesHandler);
    app.get(FILES_CONTENT_ROUTES, filesHandler);
    app.delete(FILES_ITEM_ROUTES, filesHandler);
    app.use(express.json({ limit: '128mb' }));
    const handler = (req: Request, res: LocalResponse) => track(this.forward(req, res));
    const posts = ['/v1/messages', '/v1/messages/count_tokens', '/v1/responses', '/v1/chat/completions'];
    app.post([...posts, ...posts.map(path => `/deepseek-harness${path}`), '/claude-desktop/v1/messages', '/claude-desktop/v1/messages/count_tokens'], handler);
    app.all(geminiRoute, handler);
    app.get(['/v1/models','/claude-desktop/v1/models','/deepseek-harness/v1/models'], handler);
    app.use((_req, _res, next) => next(new ApiError(404, 'NOT_FOUND', 'Unknown inference route.')));
    const errors: express.ErrorRequestHandler = (err, req, res, next) => {
      if (res.headersSent) return next(err);
      const failure = err instanceof ApiError ? err : new ApiError(err.status === 413 ? 413 : 400, 'INVALID_REQUEST', 'Invalid inference request.');
      res.status(failure.status).json(geminiRoute.test(req.path) ? googleError(failure) : inferenceError(failure, isDesktopPath(req.path) || isClaude(isDshPath(req.path) ? req.path.slice(dshPrefix.length) : req.path)));
    };
    app.use(errors);
    const s = http.createServer(app);
    s.on('upgrade', (req, socket, head) => {
      if (!(socket instanceof Socket)) { socket.destroy(); return; }
      if (!loopbackRequest(req)) return rejectUpgrade(socket, 403);
      const [rawPath, query] = (req.url ?? '').split(/\?(.*)/s), path = rawPath.replace(/\/+$/, '');
      if (path !== '/v1/responses' && path !== '/deepseek-harness/v1/responses') return rejectUpgrade(socket, 404);
      if (this.db.state('proxySettings').openaiWebSocket !== true) return rejectUpgrade(socket, 426);
      let ws: WebSocketConnection;
      try { ws = acceptWebSocket(req, socket, head); } catch { return; } // handshake already rejected
      this.sessions.add(ws);
      track(handleResponsesWebSocket(this.db, req, path, path + (query !== undefined ? `?${query}` : ''), ws, () => this.count++, this.wsFallbackUntil)
        .finally(() => this.sessions.delete(ws)));
    });
    try { await new Promise<void>((resolve, reject) => { s.once('error', reject); s.listen(cfg.port, cfg.host, () => { s.off('error', reject); resolve(); }); }); }
    catch { this.lastError = 'Unable to bind the loopback proxy port.'; throw conflict(this.lastError); }
    s.on('error', () => { this.lastError = 'Proxy listener error.'; });
    this.server = s; this.startedAt = now(); this.count = 0; this.lastError = undefined;
  }
  private async close() {
    if (!this.server) return;
    const s = this.server;
    const closed = new Promise<void>((resolve, reject) => s.close(err => err ? reject(err) : resolve()));
    for (const ws of this.sessions) void ws.close(1001, 'Proxy stopping');
    s.closeAllConnections(); await closed; await Promise.allSettled(this.pending);
    this.server = null; this.startedAt = null;
  }
  updateSettings(settings: ProxySettings) {
    return this.exclusive(async () => {
      const old = this.getStatus(), rebind = old.settings.port !== settings.port;
      if (rebind && Object.values(old.takeover).some(Boolean)) throw conflict('Disable takeover before changing the proxy port.');
      if (rebind && old.running) await this.close();
      this.db.setState('proxySettings', settings);
      if (old.settings.logRequests !== settings.logRequests) clearCacheMonitor(this.db);
      const wsChanged = (old.settings.openaiWebSocket === true) !== (settings.openaiWebSocket === true);
      try {
        if (rebind && old.running) await this.listen();
        const codex = wsChanged && !isCodexOfficial() && this.db.current('codex');
        if (codex) applyProvider(this.db, codex, { proxyRoot: this.configRoot('codex') });
        if (rebind) migrateImagePrompts(this.db);
      } catch (e) {
        if (rebind && old.running) await this.close();
        this.db.setState('proxySettings', old.settings);
        if (rebind && old.running) await this.listen();
        throw e;
      }
      if (wsChanged) this.wsFallbackUntil.clear();
      if (wsChanged && settings.openaiWebSocket !== true) for (const ws of this.sessions) void ws.close(1001, '已关闭 WebSocket');
      return this.getStatus();
    });
  }
  takeover(appType: AppType, enable: boolean, fast?: GptFastConfig, resumeProviderId?: string): Promise<ProxyTakeoverResult> {
    return this.exclusive(async () => {
      const status = this.getStatus();
      let undo: { providerId: string; backupId: string | null } | undefined;
      let system = notApplied() as ProxyTakeoverResult['system'];
      if (status.takeover[appType] === enable) {
        // A one-click menu refresh must use the existing proxy URL and preserve its original undo snapshot.
        if (enable && fast && appType === 'codex') {
          const p = this.db.current('codex');
          if (p) { await this.listen(); system = applyProvider(this.db, p, { fast, proxyRoot: this.getStatus().baseUrl! }); }
        }
        return { proxy: this.getStatus(), system };
      }
      if (enable) {
        const p = resumeProviderId ? this.db.provider(resumeProviderId) : this.db.current(appType);
        if (!p || p.appType !== appType) throw conflict('请先选择对应客户端的供应商。');
        await this.listen();
        system = applyProvider(this.db, p, { fast, proxyRoot: this.getStatus().baseUrl!, takeover: 'enable' });
        undo = { providerId: p.id, backupId: system.backupId };
      } else {
        const original = this.db.state('proxyOriginalConfigs')[appType], current = this.db.current(appType);
        if (current) system = applyProvider(this.db, current, { takeover: 'disable' });
        else if (original?.backupId) system = restoreBackup(this.db, original.backupId);
      }
      this.db.transaction(() => {
        const originals = this.db.state('proxyOriginalConfigs');
        if (undo) originals[appType] = undo; else delete originals[appType];
        this.db.setState('proxyOriginalConfigs', originals);
        this.db.setState('proxyTakeover', { ...this.db.state('proxyTakeover'), [appType]: enable });
      });
      return { proxy: this.getStatus(), system };
    });
  }
  private async writeSseEvent(res: LocalResponse, ev: Wire, signal: AbortSignal) {
    const chunk = `${ev.type ? `event: ${ev.type}\n` : ''}data: ${JSON.stringify(ev)}\n\n`;
    if (!res.write(chunk)) await once(res, 'drain', { signal });
  }
  private copyResponseHeaders(upstream: Response, res: LocalResponse) {
    for (const k of ['retry-after', 'request-id', 'x-request-id', 'x-codex-turn-state', 'x-codex-routing-hint', 'x-reasoning-included']) {
      const v = upstream.headers.get(k);
      if (v) res.setHeader(k, v);
    }
  }
  private async forwardClientVideoHttp(ctx: {
    url: string; body: Wire; headers: Record<string, string>; signal: AbortSignal; res: LocalResponse;
    log: ProxyRequestLog; metrics: StreamMetrics; start: number; firstResponse: Response;
    dsh: boolean; touch: () => void;
    videoIds: string[];
    retryMedia: ReturnType<typeof mediaRetryHandler>['retry'];
  }): Promise<'done' | 'retry'> {
    const { url, body, headers, signal, touch, res, log, metrics, start, firstResponse, dsh, retryMedia } = ctx;
    const registry = scopedVideoRegistry(ctx.videoIds, () => this.db.state('proxySettings'));
    let roundBody: Wire = { ...body };
    let accumulatedInput: unknown[] = Array.isArray(body.input) ? body.input.slice() : typeof body.input === 'string' ? [{ role: 'user', content: body.input }] : [];
    for (let round = 0; round < MAX_VIDEO_TOOL_ROUNDS; round++) {
      // Round zero uses the normal forward loop's retry policy. Don't replay a completed tool call.
      let upstream = firstResponse;
      if (round > 0) {
        metrics.retryAt = undefined;
        log.attempts = (log.attempts ?? 0) + 1;
        upstream = await adaptiveFetch(url, { method: 'POST', headers, body: JSON.stringify(roundBody), signal, redirect: 'error' });
        touch();
        const retryMs = retryAfterMs(upstream.headers.get('retry-after'));
        if (retryMs != null) metrics.retryAt = Date.now() + retryMs;
      }
      const contentType = upstream.headers.get('content-type') || '', isSse = /text\/event-stream/i.test(contentType);
      if (!upstream.ok) {
        const rawBuf = await readBodyBytes(upstream, 256 * 1024, true, touch);
        if (round === 0 && await retryMedia(upstream.status, rawBuf.toString('utf8'))) return 'retry';
        if (dsh) throw new ApiError(upstream.status, 'UPSTREAM_ERROR', `Provider returned HTTP ${upstream.status}.`);
        log.statusCode = upstream.status;
        res.status(upstream.status);
        this.copyResponseHeaders(upstream, res);
        if (contentType) res.setHeader('Content-Type', contentType);
        res.end(rawBuf);
        return 'done';
      }
      if (isSse && upstream.body) {
        const roundEvents: Wire[] = [], roundOutputItems: Wire[] = [];
        let terminalEvent: Wire | undefined;
        for await (const ev of sseFrames(upstream.body, MAX_WS_MESSAGE, touch)) {
          touch();
          signal.throwIfAborted();
          metrics.firstByteMs ??= elapsed(start);
          metrics.hasGeneration ||= generated(ev);
          if (ev.type === 'response.output_item.done' && isRecord(ev.item)) roundOutputItems.push(ev.item);
          roundEvents.push(ev);
          if (['response.completed', 'response.incomplete', 'response.failed', 'error'].includes(ev.type)) {
            terminalEvent = ev;
            break;
          }
        }
        if (round === 0 && mediaError(terminalEvent) && await retryMedia(0, terminalEvent)) return 'retry';
        if (terminalEvent?.type === 'response.completed') {
          const resp = isRecord(terminalEvent.response) ? terminalEvent.response : undefined;
          const output = Array.isArray(resp?.output) && resp.output.length ? resp.output : roundOutputItems;
          if (hasClientVideoCalls(output)) {
            if (round + 1 >= MAX_VIDEO_TOOL_ROUNDS) throw new ApiError(502, 'UPSTREAM_ERROR', 'Native client video_read loop exceeded maximum rounds.');
            touch();
            const toolOutputs = await executeClientVideoCalls(output, registry, signal);
            touch();
            if (toolOutputs.length) {
              accumulatedInput = accumulatedInput.concat(output, toolOutputs);
              if (roundBody.store === false || typeof resp?.id !== 'string' || !resp.id) {
                const nextBody: Wire = { ...roundBody, input: accumulatedInput };
                delete nextBody.previous_response_id;
                roundBody = nextBody;
              } else {
                roundBody = { ...roundBody, previous_response_id: resp.id, input: toolOutputs };
              }
              continue;
            }
          }
        }
        log.statusCode = upstream.status;
        res.status(upstream.status);
        this.copyResponseHeaders(upstream, res);
        res.setHeader('Content-Type', contentType || 'text/event-stream; charset=utf-8');
        res.setHeader('X-Accel-Buffering', 'no');
        res.flushHeaders();
        for (const ev of roundEvents) {
          metrics.observe(ev);
          await this.writeSseEvent(res, ev, signal);
        }
        res.end();
        return 'done';
      }
      const value = await readJson(upstream, MAX_WS_MESSAGE, touch);
      if (!isRecord(value)) throw new ApiError(502, 'UPSTREAM_ERROR', 'Expected a provider JSON response.');
      if (round === 0 && mediaError(value) && await retryMedia(upstream.status, value)) return 'retry';
      const output = Array.isArray(value.output) ? value.output : [];
      if (value.status !== 'failed' && hasClientVideoCalls(output)) {
        metrics.hasGeneration = true;
        if (round + 1 >= MAX_VIDEO_TOOL_ROUNDS) throw new ApiError(502, 'UPSTREAM_ERROR', 'Native client video_read loop exceeded maximum rounds.');
        touch();
        const toolOutputs = await executeClientVideoCalls(output, registry, signal);
        touch();
        if (toolOutputs.length) {
          accumulatedInput = accumulatedInput.concat(output, toolOutputs);
          if (roundBody.store === false || typeof value.id !== 'string' || !value.id) {
            const nextBody: Wire = { ...roundBody, input: accumulatedInput };
            delete nextBody.previous_response_id;
            roundBody = nextBody;
          } else {
            roundBody = { ...roundBody, previous_response_id: value.id, input: toolOutputs };
          }
          continue;
        }
      }
      log.statusCode = upstream.status;
      res.status(upstream.status);
      this.copyResponseHeaders(upstream, res);
      metrics.firstByteMs ??= elapsed(start);
      metrics.observe(value);
      res.json(value);
      return 'done';
    }
    throw new ApiError(502, 'UPSTREAM_ERROR', 'Native client video_read loop exceeded maximum rounds.');
  }
  private async forward(req: Request, res: LocalResponse) {
    const start = performance.now(), settings = this.db.state('proxySettings');
    const { log, all, input, model, localNames, discovery, googleDiscovery, gemini, dsh, anthropic, responses, prepare, selectProviders } = planInference(this.db, req, settings);
    log.transport = 'http';
    log.streaming = !!input.stream || /:streamGenerateContent/.test(req.path);
    const session = responses ? sessionFingerprint(extractSessionHeader(k => req.get(k)),
      req.get('thread_id') || req.get('thread-id') || req.get('x-thread-id') || req.get('conversation_id'), input.client_metadata) : undefined;
    const monitor = responses && req.method === 'POST' ? new CacheMonitor(this.db, log, session, settings.logRequests) : undefined;
    this.count++;
    const disconnected = new AbortController(), idle = createIdleTimeout(settings.requestTimeoutMs);
    const signal = AbortSignal.any([disconnected.signal, idle.signal]);
    let clientStopped = false;
    const abort = () => {
      if (res.writableEnded || signal.aborted) return;
      clientStopped = true;
      disconnected.abort();
    };
    res.on('close', abort);
    const metrics = new StreamMetrics(start);
    let release: Awaited<ReturnType<typeof acquireRequest>>;
    try {
      const list = selectProviders();
      if (!list.length && discovery) { log.statusCode = 200; res.json(modelList(localNames)); return; }
      if (!list.length) throw new ApiError(503, 'NO_PROVIDER', 'No active provider is available for this protocol.');
      for (const [i, p] of list.entries()) {
        // HTTP 请求没有可供跨供应商展开的本地历史，增量请求必须由客户端补全。
        if (i > 0 && input.previous_response_id) throw new ApiError(400, 'previous_response_not_found', '当前供应商无法续接，请重新发送完整上下文。');
        const { countTokens, toClaude, translated, baseModel, url, body, headers, retryModel, updateModelLog } = prepare(p, i);
        if (countTokens) {
          log.statusCode = 200; log.effectiveModel = baseModel;
          const prompt = JSON.stringify({ system: input.system, messages: input.messages, tools: input.tools });
          res.json({ input_tokens: Math.max(1, Math.ceil(Buffer.byteLength(prompt) / 4)) }); return;
        }
        const eligibleForMedia = responses && !translated && !toClaude && req.method === 'POST' && p.protocol === 'openai-responses';
        if (i === 0 && req.method === 'POST') {
          release = await acquireRequest(this.db, p, log, req.originalUrl, req.body, k => req.get(k), session ?? extractSessionHeader(k => req.get(k)), signal, settings.requestTimeoutMs);
        }
        const cache = eligibleForMedia ? monitor : undefined;
        if (!cache) delete log.nativeCache;
        const bridge = eligibleForMedia
          ? await prepareMediaBridge({ body, provider: p, model: body.model || baseModel, settings, signal, translated })
          : emptyMediaBridge();
        const attemptHeaders: Record<string, string> = { ...headers };
        const hasFailover = i + 1 < list.length, retries = providerRetries(settings, hasFailover, log, signal, idle.touch);
        const readOnly = req.method === 'GET' || req.method === 'HEAD';
        const mediaRetry = mediaRetryHandler({ body, headers: attemptHeaders, provider: p, model: baseModel, bridge, signal });
        const retryMedia = async (status: number, error: string | Wire) => {
          if (log.retryBlocked || metrics.hasGeneration || hasResult(error)) return false;
          if (!await mediaRetry.retry(status, error)) return false;
          recordRetry(log,'media',status);
          idle.touch();
          log.retryCount = (log.retryCount ?? 0) + 1;
          return true;
        };

        for (;;) {
          signal.throwIfAborted();
          updateModelLog();
          let upstream: Response;
          log.upstreamTransport = 'http';
          const wire = cache?.prepare(p, body, i > 0, !bridge.hasClientVideo) ?? body;
          const attempt = retries.watchFirstByte(readOnly);
          log.attempts = (log.attempts ?? 0) + 1;
          try {
            upstream = await adaptiveFetch(url, { method: req.method, headers: attemptHeaders, body: readOnly ? undefined : JSON.stringify(wire), signal: attempt.signal, redirect: 'error' })
              .finally(attempt.clear);
          } catch (err) {
            // An accepted POST that later drops the connection is not safe to replay.
            if (!signal.aborted && !res.headersSent && retries.available && (readOnly || isPreDeliveryNetworkError(err))) {
              if (hasFailover) { recordRetry(log,'failover'); break; }
              await retries.wait(); continue;
            }
            if (discovery && localNames.length && !disconnected.signal.aborted) { log.statusCode = 200; res.json(modelList(localNames)); return; }
            if (!readOnly && !clientStopped && !isPreDeliveryNetworkError(err)) log.retryBlocked = 'uncertain';
            throw new ApiError(502, 'UPSTREAM_ERROR', '无法连接上游供应商。');
          }
          idle.touch();
          const headerWait = retryAfterMs(upstream.headers.get('retry-after'));
          let waitMs = headerWait;
          if (!readOnly && !upstream.ok) {
            const evidence = await inspectRejection(upstream, idle.touch);
            if (upstream.status === 429 && evidence.parsed) {
              const hint = eventRetryAfterMs(evidence.parsed);
              if (hint !== undefined) waitMs = Math.max(headerWait ?? 0, hint);
            }
            if (evidence.block) {
              log.retryBlocked = evidence.block;
              if (evidence.parsed) metrics.observe(evidence.parsed);
            }
          }
          if (!log.retryBlocked && cache && wire !== body && !res.headersSent && await cache.rejectedResponse(upstream, idle.touch)) {
            await upstream.body?.cancel();
            recordRetry(log,'cache',upstream.status);
            log.retryCount = (log.retryCount ?? 0) + 1;
            continue;
          }
          if (!log.retryBlocked && i > 0 && !res.headersSent && rejectBackup(this.db, p, model, upstream.status)) {
            await upstream.body?.cancel();
            if (hasFailover) { recordRetry(log,'failover',upstream.status); break; }
            throw new ApiError(503, 'NO_HEALTHY_PROVIDER', '主供应商暂不可用，备用供应商拒绝了请求。请检查备用分组和密钥。');
          }
          if (!log.retryBlocked && !res.headersSent && retryModel && body.model !== retryModel && [502, 503].includes(upstream.status) && retries.fast(upstream.status)) {
            await upstream.body?.cancel(); body.model = retryModel; log.fastFallback = true; continue;
          }
          // 限流等待超过本次安全等待预算时，原样交给客户端，不抢在上游期限前重发。
          const longWait = upstream.status === 429 && waitMs != null && waitMs > waitBudgetMs(settings.requestTimeoutMs);
          if (!log.retryBlocked && !res.headersSent && retryable(upstream.status) && retries.available && (!longWait || hasFailover)) {
            await upstream.body?.cancel();
            if (hasFailover) { recordRetry(log,'failover',upstream.status); break; }
            await retries.wait(waitMs == null ? null : String(waitMs / 1000), upstream.status); continue;
          }
          metrics.retryAt = waitMs == null ? undefined : Date.now() + waitMs;
          if (upstream.status === 429 && waitMs != null && !upstream.headers.has('retry-after')) {
            res.setHeader('Retry-After', String(Math.ceil(waitMs / 1000)));
          }
          if (!readOnly && upstream.ok && (upstream.status === 204 || /text\/html/i.test(upstream.headers.get('content-type') ?? ''))) {
            log.retryBlocked = 'uncertain';
            await upstream.body?.cancel();
            throw new ApiError(502,'INVALID_RESPONSE','上游返回了空响应或网页，未收到有效的模型回复。');
          }
          if (bridge.hasClientVideo) {
            const outcome = await this.forwardClientVideoHttp({
              url, body, headers: attemptHeaders, signal, touch: idle.touch, res, log, metrics, start,
              firstResponse: upstream, dsh, retryMedia, videoIds: bridge.videoIds,
            });
            if (outcome === 'done') return;
            continue;
          }
          if (discovery && (upstream.ok || localNames.length)) {
            const value = upstream.ok && req.method !== 'HEAD' ? await readJson(upstream, undefined, idle.touch) : await upstream.body?.cancel();
            log.statusCode = 200;
            if (googleDiscovery && isRecord(value) && Array.isArray(value.models)) {
              const ids = value.models.flatMap(m => isRecord(m) && typeof m.name === 'string' ? [m.name.replace(/^models\//, '')] : []);
              res.json(modelList([...ids, ...localNames]));
            } else res.json(modelList(localNames, isRecord(value) ? value : undefined));
            return;
          }
          const contentType = upstream.headers.get('content-type') || '', isSse = /text\/event-stream/i.test(contentType);
          if (mediaRetry.pending) {
            if (!upstream.ok && [400, 404, 422].includes(upstream.status)) {
              const errBuf = await readBodyBytes(upstream, 64 * 1024, true, idle.touch);
              if (await retryMedia(upstream.status, errBuf.toString('utf8'))) continue;
              if (dsh) throw new ApiError(upstream.status, 'UPSTREAM_ERROR', `Provider returned HTTP ${upstream.status}.`);
              log.statusCode = upstream.status; res.status(upstream.status);
              this.copyResponseHeaders(upstream, res);
              if (contentType) res.setHeader('Content-Type', contentType);
              res.end(errBuf); return;
            }
            if (upstream.ok && isSse && upstream.body) {
              const buffered: Wire[] = [];
              let retry = false, flushed = false;
              for await (const ev of sseFrames(upstream.body, MAX_WS_MESSAGE, idle.touch)) {
                idle.touch();
                signal.throwIfAborted();
                if (!flushed) {
                  metrics.hasGeneration ||= generated(ev);
                  if (mediaError(ev) && await retryMedia(0, ev)) {
                    retry = true; break;
                  }
                  buffered.push(ev);
                  if (ev.type === 'response.created' || ev.type === 'response.in_progress') continue;
                  log.statusCode = upstream.status; res.status(upstream.status);
                  this.copyResponseHeaders(upstream, res);
                  res.setHeader('Content-Type', contentType || 'text/event-stream; charset=utf-8');
                  res.setHeader('X-Accel-Buffering', 'no');
                  res.flushHeaders();
                  flushed = true;
                  for (const item of buffered) {
                    metrics.firstByteMs ??= elapsed(start); metrics.observe(item);
                    await this.writeSseEvent(res, item, signal);
                  }
                  buffered.length = 0;
                  if (['response.completed', 'response.incomplete', 'response.failed', 'error'].includes(ev.type)) break;
                } else {
                  metrics.firstByteMs ??= elapsed(start); metrics.observe(ev);
                  await this.writeSseEvent(res, ev, signal);
                  if (['response.completed', 'response.incomplete', 'response.failed', 'error'].includes(ev.type)) break;
                }
              }
              if (retry) continue;
              if (!flushed) {
                log.statusCode = upstream.status; res.status(upstream.status);
                this.copyResponseHeaders(upstream, res);
                res.setHeader('Content-Type', contentType || 'text/event-stream; charset=utf-8');
                res.setHeader('X-Accel-Buffering', 'no');
                res.flushHeaders();
                for (const item of buffered) {
                  metrics.firstByteMs ??= elapsed(start); metrics.observe(item);
                  await this.writeSseEvent(res, item, signal);
                }
              }
              res.end(); return;
            }
            if (upstream.ok && !isSse) {
              const rawBuf = await readBodyBytes(upstream, MAX_WS_MESSAGE, false, idle.touch);
              let parsed: unknown;
              try { parsed = JSON.parse(rawBuf.toString('utf8')); } catch { /* opaque payload */ }
              if (mediaError(parsed) && await retryMedia(upstream.status, parsed)) continue;
              log.statusCode = upstream.status; res.status(upstream.status);
              this.copyResponseHeaders(upstream, res);
              if (contentType) res.setHeader('Content-Type', contentType);
              metrics.firstByteMs ??= elapsed(start);
              if (isRecord(parsed)) metrics.observe(parsed);
              res.end(rawBuf); return;
            }
          }
          log.statusCode = upstream.status;
          res.status(upstream.status);
          this.copyResponseHeaders(upstream, res);
          if ((dsh || gemini || anthropic || translated) && !upstream.ok) {
            if (gemini) {
              let message = `Provider returned HTTP ${upstream.status}.`;
              try {
                const raw = await readBodyBytes(upstream, 16 * 1024, true, idle.touch);
                const parsed: unknown = JSON.parse(raw.toString('utf8'));
                const detail = isRecord(parsed) ? extractEventErrorDetail(parsed) : '';
                if (detail) message = all.reduce((text, item) => item.apiKey ? text.replaceAll(item.apiKey, '[REDACTED]') : text, redactRecognizable(detail)).slice(0, 2000);
              } catch { }
              throw new ApiError(upstream.status, 'UPSTREAM_ERROR', message);
            }
            await upstream.body?.cancel(); throw new ApiError(upstream.status, 'UPSTREAM_ERROR', `Provider returned HTTP ${upstream.status}.`);
          }
          if (translated) {
            if (isSse && upstream.body) {
              const stream = toClaude ? streamAnthropicToResponsesSse : streamResponsesToAnthropicSse;
              await stream(upstream.body, res, model, { start, signal, metrics, onChunk: idle.touch });
            } else {
              const value = await readJson(upstream, undefined, idle.touch);
              if (!isRecord(value)) throw new ApiError(502, 'UPSTREAM_ERROR', 'Expected a provider JSON response.');
              const result = toClaude ? anthropicToResponsesResponse(value, model) : responsesToAnthropicResponse(value, model);
              metrics.firstByteMs = elapsed(start); metrics.observe(value); res.json(result);
            }
            return;
          }
          if (contentType) res.setHeader('Content-Type', contentType);
          if (isSse) {
            log.streaming = true;
            res.setHeader('X-Accel-Buffering', 'no');
          }
          res.flushHeaders();
          const reader = upstream.body?.getReader(); const json: Uint8Array[] = []; let size = 0;
          if (reader) try {
            for (;;) {
              const { value, done } = await reader.read(); if (done) break;
              idle.touch();
              metrics.firstByteMs ??= elapsed(start);
              if (isSse) metrics.push(value); else if ((size += value.length) <= 256 * 1024) json.push(value);
              const accepted = res.write(value);
              if (!accepted) await once(res, 'drain', { signal });
              // 失败事件已交付就结束本轮，部分网关会继续发送心跳而不关闭连接。
              if (isSse && metrics.terminal === 'failed') {
                void reader.cancel().catch(() => {});
                break;
              }
            }
          } finally { reader.releaseLock(); }
          if (isSse) metrics.finish(); else if (size && size <= 256 * 1024) try { metrics.observe(JSON.parse(Buffer.concat(json).toString('utf8'))); } catch { /* opaque upstream payload */ }
          if (!readOnly && upstream.ok && !isSse && !size) {
            log.statusCode = 502; log.outcome = 'failed'; log.error = '上游未返回任何数据。'; log.retryBlocked = 'uncertain';
          }
          if (!upstream.ok) {
            let code = '', mediaReason = '';
            try {
              const info = JSON.parse(Buffer.concat(json).toString('utf8'));
              // 日志只写已知的能力错误，不记录上游可能回显的文件或正文。
              if ((bridge.hasAudio || bridge.hasServerVideo) && isAudioUnsupportedRouteError(upstream.status, extractEventErrorDetail(info))) {
                mediaReason = bridge.hasAudio ? ' · 上游模型不支持音频输入' : ' · 上游模型不支持视频中的音轨';
              }
              const raw = info?.error?.code ?? info?.code;
              if (typeof raw === 'string' && /^[a-z][a-z0-9_]{1,63}$/i.test(raw)) code = ' · ' + raw;
            } catch { /* 非结构化错误不写入日志 */ }
            log.error = `上游 HTTP ${upstream.status}${code}${mediaReason}`;
          }
          res.end(); return;
        }
      }
      throw new ApiError(502, 'UPSTREAM_ERROR', 'No provider could complete this request.');
    } catch (e) {
      if (res.headersSent && metrics.terminal && disconnected.signal.aborted) return;
      const err = disconnected.signal.aborted ? new ApiError(499, 'CLIENT_CLOSED', '客户端已断开连接。') : idle.timedOut ? new ApiError(504, 'TIMEOUT', 'Provider request timed out.') : e instanceof ApiError ? e : new ApiError(502, 'UPSTREAM_ERROR', '上游响应流异常中断。');
      log.error = err.message; log.statusCode = err.status; disconnected.abort();
      if (!res.headersSent && !res.destroyed) {
        if (err instanceof RateLimitError) res.setHeader('Retry-After', String(Math.ceil(err.retryAfterMs / 1000)));
        res.status(err.status).json(gemini ? googleError(err) : inferenceError(err, anthropic || log.translatedFrom === 'anthropic-messages'));
      } else if (!res.writableEnded) res.destroy();
    } finally {
      idle.clear();
      res.off('close', abort);
      if ((responses || metrics.doneMarker) && !log.translatedFrom && log.statusCode >= 200 && log.statusCode < 300 &&
          /text\/event-stream/i.test(String(res.getHeader('content-type'))) && !metrics.terminal) {
        log.statusCode = 502; log.outcome = 'truncated';
        log.error = metrics.doneMarker && !metrics.hasOutput ? '上游只返回了结束标记，没有返回有效内容。' : '上游响应流提前结束，未收到完成事件。';
      }
      if (log.outcome === 'truncated' || (log.attempts && log.inference &&
          (idle.timedOut || (res.headersSent && log.statusCode === 502 && !metrics.terminal && !res.writableEnded)))) {
        log.retryBlocked ??= metrics.hasGeneration || metrics.hasOutput ? 'result' : 'uncertain';
      }
      settleInference(log, metrics);
      release?.(metrics, clientStopped && !idle.timedOut);
      monitor?.finish(metrics);
      if (settings.logRequests) recordInferenceLog(this.db, log, all, metrics, start);
    }
  }
}
