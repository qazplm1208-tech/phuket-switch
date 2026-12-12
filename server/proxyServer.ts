import http from 'node:http';
import { Socket } from 'node:net';
import { acceptWebSocket, rejectUpgrade, type WebSocketConnection } from './wsCodec.js';
import { handleResponsesWebSocket } from './wsProxy.js';
import { adaptiveFetch, isPreDeliveryNetworkError } from './upstreamTransport.js';
import { once } from 'node:events';
import express from 'express';
import type { Request, Response as LocalResponse } from 'express';
import type { AppType, GptFastConfig, ProxySettings, ProxyStatus, ProxyTakeoverResult } from '../shared/types.js';
import type { SwitchDb } from './db.js';
import { ApiError, conflict, elapsed, isRecord, loopbackRequest, notApplied, now } from './common.js';
import { applyProvider, restoreBackup } from './configSync.js';
import { forwardImage, IMAGE_ROUTES } from './imageProxy.js';
import { FILES_COLLECTION_ROUTES, FILES_CONTENT_ROUTES, FILES_ITEM_ROUTES, FILES_POST_ROUTES, forwardFiles } from './filesProxy.js';
import { readJson } from './httpClient.js';
import { StreamMetrics } from './streamMetrics.js';
import { responsesToAnthropicResponse, anthropicToResponsesResponse, streamResponsesToAnthropicSse, streamAnthropicToResponsesSse } from './protocolTranslator.js';

import { dshPrefix, geminiRoute, isClaude, isDesktopPath, isDshPath, planInference, recordInferenceLog, retryable } from './proxyRouting.js';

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
  stop() { return this.exclusive(async () => { await this.close(); return this.getStatus(); }); }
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
      if (this.db.state('proxySettings').openaiWebSocket === false) return rejectUpgrade(socket, 426);
      let ws: WebSocketConnection;
      try { ws = acceptWebSocket(req, socket, head); } catch { return; } // handshake already rejected
      this.sessions.add(ws);
      track(handleResponsesWebSocket(this.db, req, path, path + (query !== undefined ? `?${query}` : ''), ws, () => this.count++)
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
      const wsChanged = (old.settings.openaiWebSocket !== false) !== (settings.openaiWebSocket !== false);
      try {
        if (rebind && old.running) await this.listen();
        const codex = wsChanged && this.db.current('codex');
        if (codex) applyProvider(this.db, codex, { proxyRoot: this.configRoot('codex') });
      } catch (e) {
        if (rebind && old.running) await this.close();
        this.db.setState('proxySettings', old.settings);
        if (rebind && old.running) await this.listen();
        throw e;
      }
      if (wsChanged && settings.openaiWebSocket === false) for (const ws of this.sessions) void ws.close(1001, 'WebSocket disabled');
      return this.getStatus();
    });
  }
  takeover(appType: AppType, enable: boolean, fast?: GptFastConfig): Promise<ProxyTakeoverResult> {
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
        const p = this.db.current(appType); if (!p) throw conflict('Select a current provider before enabling takeover.');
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
  private async forward(req: Request, res: LocalResponse) {
    const start = performance.now(), settings = this.db.state('proxySettings');
    const { log, all, input, model, localNames, discovery, googleDiscovery, gemini, dsh, anthropic, prepare, selectProviders } = planInference(this.db, req, settings);
    log.transport = 'http';
    this.count++;
    const disconnected = new AbortController(), timeout = AbortSignal.timeout(settings.requestTimeoutMs);
    const signal = AbortSignal.any([disconnected.signal, timeout]);
    const abort = () => { if (!res.writableEnded) disconnected.abort(); };
    res.on('close', abort);
    const metrics = new StreamMetrics(start);
    try {
      const list = selectProviders();
      if (!list.length && discovery) { log.statusCode = 200; res.json(modelList(localNames)); return; }
      if (!list.length) throw new ApiError(503, 'NO_PROVIDER', 'No active provider is available for this protocol.');
      for (const [i, p] of list.entries()) {
        const { countTokens, toClaude, translated, baseModel, url, body, headers, retryModel, updateModelLog } = prepare(p, i);
        if (countTokens) {
          log.statusCode = 200; log.effectiveModel = baseModel;
          const prompt = JSON.stringify({ system: input.system, messages: input.messages, tools: input.tools });
          res.json({ input_tokens: Math.max(1, Math.ceil(Buffer.byteLength(prompt) / 4)) }); return;
        }
        for (;;) {
          updateModelLog();
          let upstream: Response;
          try { upstream = await adaptiveFetch(url, { method: req.method, headers, body: req.method === 'GET' ? undefined : JSON.stringify(body), signal, redirect: 'error' }); }
          catch (err) {
            if (!signal.aborted && i + 1 < list.length && (req.method === 'GET' || req.method === 'HEAD' || isPreDeliveryNetworkError(err))) break;
            if (discovery && localNames.length && !disconnected.signal.aborted) { log.statusCode = 200; res.json(modelList(localNames)); return; }
            throw new ApiError(502, 'UPSTREAM_ERROR', 'Unable to reach the provider.');
          }
          if (retryModel && body.model !== retryModel && [502,503].includes(upstream.status)) {
            await upstream.body?.cancel(); body.model = retryModel; log.fastFallback = true; continue;
          }
          if (retryable(upstream.status) && i + 1 < list.length) { await upstream.body?.cancel(); break; }
          if (discovery && (upstream.ok || localNames.length)) {
            const value = upstream.ok ? await readJson(upstream) : await upstream.body?.cancel();
            log.statusCode = 200;
            if (googleDiscovery && isRecord(value) && Array.isArray(value.models)) {
              const ids = value.models.flatMap(m => isRecord(m) && typeof m.name === 'string' ? [m.name.replace(/^models\//, '')] : []);
              res.json(modelList([...ids, ...localNames]));
            } else res.json(modelList(localNames, isRecord(value) ? value : undefined));
            return;
          }
          log.statusCode = upstream.status;
          res.status(upstream.status);
          for (const k of ['retry-after','request-id','x-request-id']) { const v = upstream.headers.get(k); if (v) res.setHeader(k, v); }
          const contentType = upstream.headers.get('content-type') || '', isSse = /text\/event-stream/i.test(contentType);
          if ((dsh || gemini || anthropic || translated) && !upstream.ok) {
            await upstream.body?.cancel(); throw new ApiError(upstream.status, 'UPSTREAM_ERROR', `Provider returned HTTP ${upstream.status}.`);
          }
          if (translated) {
            if (isSse && upstream.body) {
              const stream = toClaude ? streamAnthropicToResponsesSse : streamResponsesToAnthropicSse;
              await stream(upstream.body, res, model, { start, signal, metrics });
              if (metrics.failed) { log.error = 'Provider stream failed.'; log.statusCode = 502; }
            } else {
              const value = await readJson(upstream);
              if (!isRecord(value)) throw new ApiError(502, 'UPSTREAM_ERROR', 'Expected a provider JSON response.');
              const result = toClaude ? anthropicToResponsesResponse(value, model) : responsesToAnthropicResponse(value, model);
              metrics.firstByteMs = elapsed(start); metrics.observe(value); res.json(result);
            }
            return;
          }
          if (contentType) res.setHeader('Content-Type', contentType);
          if (isSse) res.setHeader('X-Accel-Buffering', 'no');
          res.flushHeaders();
          const reader = upstream.body?.getReader(); const json: Uint8Array[] = []; let size = 0;
          if (reader) try {
            for (;;) {
              const { value, done } = await reader.read(); if (done) break;
              metrics.firstByteMs ??= elapsed(start);
              if (isSse) metrics.push(value); else if ((size += value.length) <= 256 * 1024) json.push(value);
              if (!res.write(value)) await once(res, 'drain', { signal });
            }
          } finally { reader.releaseLock(); }
          if (isSse) metrics.finish(); else if (size && size <= 256 * 1024) try { metrics.observe(JSON.parse(Buffer.concat(json).toString('utf8'))); } catch { /* opaque upstream payload */ }
          res.end(); return;
        }
      }
      throw new ApiError(502, 'UPSTREAM_ERROR', 'No provider could complete this request.');
    } catch (e) {
      const err = disconnected.signal.aborted ? new ApiError(499, 'CLIENT_CLOSED', 'Client disconnected.') : timeout.aborted ? new ApiError(504, 'TIMEOUT', 'Provider request timed out.') : e instanceof ApiError ? e : new ApiError(502, 'UPSTREAM_ERROR', 'Provider stream failed.');
      log.error = err.message; log.statusCode = err.status; disconnected.abort();
      if (!res.headersSent && !res.destroyed) {
        res.status(err.status).json(gemini ? googleError(err) : inferenceError(err, anthropic || log.translatedFrom === 'anthropic-messages'));
      } else if (!res.writableEnded) res.destroy();
    } finally {
      res.off('close', abort);
      if (settings.logRequests) recordInferenceLog(this.db, log, all, metrics, start);
    }
  }
}
