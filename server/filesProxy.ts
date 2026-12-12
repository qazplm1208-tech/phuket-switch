import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import type { Request, Response as LocalResponse } from 'express';
import { isAstraModel, isOnlyAstraGroup, isUltraFastGroup } from '../shared/constants.js';
import type { Provider, ProxyRequestLog, ProxySettings } from '../shared/types.js';
import { ApiError, bad, conflict, elapsed, now, redactRecognizable, secretField, stripV1 } from './common.js';
import type { SwitchDb } from './db.js';
import { resolveAstraOnlyProvider } from './fastMode.js';
import { dshPrefix, isDshPath, retryable } from './proxyRouting.js';
import { adaptiveFetch, isLoopbackUrl, isPreDeliveryNetworkError, readBodyBytes } from './upstreamTransport.js';

export const FILES_POST_ROUTES = ['/v1/files', `${dshPrefix}/v1/files`];
export const FILES_COLLECTION_ROUTES = FILES_POST_ROUTES;
export const FILES_ITEM_ROUTES = ['/v1/files/:id', `${dshPrefix}/v1/files/:id`];
export const FILES_CONTENT_ROUTES = ['/v1/files/:id/content', `${dshPrefix}/v1/files/:id/content`];

const FILE_ID = /^[A-Za-z0-9._-]{1,128}$/;
const MAX_ERROR = 16 * 1024;
const FORWARD_HEADERS = ['content-type', 'content-disposition', 'retry-after', 'request-id', 'x-request-id'] as const;
const ERROR_HEADERS = ['retry-after', 'request-id', 'x-request-id'] as const;

function validateFileId(raw: unknown): string {
  const id = typeof raw === 'string' ? raw : '';
  if (!FILE_ID.test(id) || id === '.' || id === '..' || id.includes('..')) {
    throw bad('Invalid file ID.');
  }
  return id;
}

function selectFilesProviders(all: Provider[], db: SwitchDb, settings: ProxySettings, dsh: boolean, modelHint: string): Provider[] {
  if (dsh) {
    const currentDsh = all.find(p => p.appType === 'deepseek-harness' && p.isCurrent);
    const first = currentDsh && currentDsh.protocol === 'openai-responses' ? currentDsh : undefined;
    if (!first) return [];
    const queue = settings.failoverEnabled ? all.filter(p => p.inFailoverQueue && p.id !== first.id && p.protocol === first.protocol) : [];
    return [first, ...queue.filter(p => p.appType === 'deepseek-harness'), ...queue.filter(p => p.appType !== 'deepseek-harness')];
  }
  const globalFast = db.state('fastMode');
  const currentCodex = all.find(p => p.isCurrent && p.appType === 'codex');
  const currentGptNative = all.find(p => p.isCurrent && p.appType === 'gpt-native');
  const activePrimary = currentCodex ?? currentGptNative;
  const codexFast = currentCodex?.codexFastConfig ?? globalFast;
  const astraDedicated = resolveAstraOnlyProvider(all, currentCodex, codexFast);
  const normal = all.filter(p =>
    (p.appType === 'codex' || p.appType === 'gpt-native') && p.protocol === 'openai-responses' &&
    (p === activePrimary || (p.id !== codexFast.ultraFastProviderId && !isUltraFastGroup(p) && p.id !== codexFast.astraOnlyProviderId && !isOnlyAstraGroup(p))),
  );
  const native = modelHint ? normal.filter(p => p.appType === 'gpt-native' && (p.model === modelHint || p.availableModels?.includes(modelHint))) : [];
  const first = native.find(p => p.isCurrent) ?? native[0] ?? normal.find(p => p.isCurrent && p.appType === 'codex') ?? normal.find(p => p.isCurrent);
  let list = [...(first ? [first] : []), ...(settings.failoverEnabled ? normal.filter(p => p.inFailoverQueue && p.id !== first?.id) : [])];
  if (codexFast.routeAstraToOnlyAstra && astraDedicated && isAstraModel(modelHint)) {
    list = [astraDedicated, ...(settings.failoverEnabled ? list.filter(p => p.id !== astraDedicated.id) : [])];
  }
  return list;
}

async function sendUpstreamError(upstream: Response, res: LocalResponse, redact: (s: string) => string) {
  for (const k of ERROR_HEADERS) {
    const v = upstream.headers.get(k);
    if (v) res.setHeader(k, v);
  }
  const text = (await readBodyBytes(upstream, MAX_ERROR, true)).toString('utf8');
  res.status(upstream.status);
  try {
    const json: unknown = JSON.parse(text, (k, v) => secretField(k) ? '[REDACTED]' : typeof v === 'string' ? redact(v) : v);
    if (Buffer.byteLength(JSON.stringify(json)) <= MAX_ERROR) { res.json(json); return; }
  } catch { /* Some providers return text, or an error larger than the limit. */ }
  res.type('text/plain').send(Buffer.from(redact(text)).subarray(0, MAX_ERROR));
}

export async function forwardFiles(db: SwitchDb, req: Request, res: LocalResponse) {
  const start = performance.now(), settings = db.state('proxySettings'), all = db.providers();
  const dsh = isDshPath(req.path);
  const route = (dsh ? req.path.slice(dshPrefix.length) : req.path).replace(/\/+$/, '');
  const hasId = Object.hasOwn(req.params, 'id');
  const isContent = hasId && route.split('/').length === 5 && route.endsWith('/content');
  const isPost = req.method === 'POST';
  const queryModel = typeof req.query.model === 'string' ? req.query.model.trim() : '';
  const modelHint = (req.get('x-phuket-model') || queryModel).trim();
  const action = isPost ? 'upload' : isContent ? 'content' : hasId ? (req.method === 'DELETE' ? 'delete' : 'get') : 'list';
  const safe = (v: string) => all.reduce((text, p) => p.apiKey ? text.replaceAll(p.apiKey, '[REDACTED]') : text, redactRecognizable(v));
  const metaModel = (s: string) => s.length <= 256 && !s.includes('base64,') && !/[\r\n]/.test(s) ? safe(s) : '[omitted]';
  const modelLabel = metaModel(modelHint || `files:${action}`);
  const log: ProxyRequestLog = {
    id: randomUUID(),
    createdAt: now(),
    transport: 'http',
    protocol: 'openai-responses',
    appType: dsh ? 'deepseek-harness' : 'codex',
    providerId: null,
    model: modelLabel,
    effectiveModel: modelLabel,
    statusCode: 503,
    latencyMs: 0,
    failoverCount: 0,
    fastFallback: false,
  };
  const timeout = AbortSignal.timeout(Math.max(settings.requestTimeoutMs, 300_000));
  const disconnect = new AbortController();
  const signal = AbortSignal.any([timeout, disconnect.signal]);
  const onClose = () => { if (!res.writableEnded) disconnect.abort(); };
  res.once('close', onClose);
  try {
    const id = hasId ? validateFileId(req.params.id) : undefined;
    const contentType = req.get('content-type') ?? '';
    let bodyBuffer: Buffer | undefined;
    if (isPost) {
      if (!/^multipart\/form-data\b/i.test(contentType) || !/;\s*boundary\s*=/i.test(contentType) || !Buffer.isBuffer(req.body) || req.body.length === 0) {
        throw bad('Expected a non-empty multipart/form-data body with boundary for file upload.');
      }
      bodyBuffer = req.body;
    }
    const upstreamPath = id ? (isContent ? `/v1/files/${id}/content` : `/v1/files/${id}`) : '/v1/files';
    const queryIndex = req.originalUrl.indexOf('?');
    let search = queryIndex === -1 ? '' : req.originalUrl.slice(queryIndex);
    if (search && queryModel) {
      const parsed = new URL(`http://localhost${upstreamPath}${search}`);
      parsed.searchParams.delete('model');
      search = parsed.search;
    }
    const list = selectFilesProviders(all, db, settings, dsh, modelHint);
    if (!list.length) throw new ApiError(503, 'NO_PROVIDER', 'No active provider is available for this protocol.');
    for (const [i, p] of list.entries()) {
      const endpoint = new URL(`${stripV1(p.baseUrl)}${upstreamPath}${search}`);
      if ((isLoopbackUrl(endpoint) || ['0.0.0.0', '[::]'].includes(endpoint.hostname))
        && Number(endpoint.port || (endpoint.protocol === 'https:' ? 443 : 80)) === settings.port) {
        throw conflict('A provider must not point back to the proxy.');
      }
      Object.assign(log, { providerId: p.id, providerName: p.name, appType: dsh ? 'deepseek-harness' : p.appType, protocol: p.protocol, failoverCount: i });
      const headers: Record<string, string> = { Authorization: `Bearer ${p.apiKey}`, 'accept-encoding': 'identity' };
      if (isPost) headers['content-type'] = contentType;
      const accept = req.get('accept');
      if (accept) headers.accept = accept;
      let upstream: Response;
      try {
        upstream = await adaptiveFetch(endpoint, {
          method: req.method,
          headers,
          body: bodyBuffer ? new Uint8Array(bodyBuffer.buffer, bodyBuffer.byteOffset, bodyBuffer.byteLength) : undefined,
          signal,
          redirect: 'error',
        });
      } catch (err) {
        if (err instanceof ApiError) throw err;
        if (!signal.aborted && i + 1 < list.length && (req.method === 'GET' || req.method === 'HEAD' || isPreDeliveryNetworkError(err))) {
          continue;
        }
        throw new ApiError(502, 'UPSTREAM_ERROR', 'Unable to reach the provider.');
      }
      if (retryable(upstream.status) && i + 1 < list.length) {
        await upstream.body?.cancel();
        continue;
      }
      log.statusCode = upstream.status;
      if (!upstream.ok) {
        await sendUpstreamError(upstream, res, safe);
        return;
      }
      res.status(upstream.status);
      for (const k of FORWARD_HEADERS) {
        const v = upstream.headers.get(k);
        if (v) res.setHeader(k, v);
      }
      const encoding = upstream.headers.get('content-encoding')?.trim();
      const length = upstream.headers.get('content-length');
      if (length && (!encoding || /^identity$/i.test(encoding))) res.setHeader('content-length', length);
      res.flushHeaders();
      const reader = upstream.body?.getReader();
      if (reader) {
        try {
          for (;;) {
            const { value, done } = await reader.read();
            if (done) break;
            if (!res.write(value)) await once(res, 'drain', { signal });
          }
        } finally {
          reader.releaseLock();
        }
      }
      res.end();
      return;
    }
    throw new ApiError(502, 'UPSTREAM_ERROR', 'No provider could complete this request.');
  } catch (e) {
    const err = disconnect.signal.aborted ? new ApiError(499, 'CLIENT_CLOSED', 'Client disconnected.')
      : timeout.aborted ? new ApiError(504, 'TIMEOUT', 'Provider request timed out.')
      : e instanceof ApiError ? e : new ApiError(502, 'UPSTREAM_ERROR', 'Provider request failed.');
    log.error = err.message;
    log.statusCode = err.status;
    disconnect.abort();
    if (!res.headersSent && !res.destroyed) {
      res.status(err.status).json({ error: { code: err.code, message: err.message } });
    } else if (!res.writableEnded) {
      res.destroy();
    }
  } finally {
    res.off('close', onClose);
    disconnect.abort();
    if (settings.logRequests) {
      log.model = safe(log.model);
      log.effectiveModel = safe(log.effectiveModel);
      if (log.providerName) log.providerName = safe(log.providerName);
      if (log.error) log.error = safe(log.error);
      db.addLog({ ...log, latencyMs: elapsed(start) });
    }
  }
}
