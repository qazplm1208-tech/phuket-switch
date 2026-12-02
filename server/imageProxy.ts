import { randomUUID } from 'node:crypto';
import type { Request, Response as LocalResponse } from 'express';
import type { ProxyRequestLog } from '../shared/types.js';
import { ApiError, bad, conflict, elapsed, isRecord, now, redactRecognizable, secretField, stripV1 } from './common.js';
import { CODEX_IMAGE_ACTOR_HEADER } from './configSync.js';
import type { SwitchDb } from './db.js';
import { readJson } from './httpClient.js';
import { adaptiveFetch, isLoopbackUrl, readBodyBytes } from './upstreamTransport.js';

const EDITS = '/v1/images/edits';
export const IMAGE_ROUTES = ['/v1/images/generations', EDITS];
const MiB = 1024 * 1024, MAX_IMAGE = 32 * MiB, MAX_RESULT = 64 * MiB, MAX_ERROR = 16 * 1024;
const imageError = (message: string) => new ApiError(502, 'IMAGE_UPSTREAM_ERROR', message);

function inlineImage(item: unknown) {
  if (!isRecord(item)) return null;
  const raw = typeof item.image_url === 'string' ? item.image_url : item.b64_json;
  if (typeof raw !== 'string') return null;
  const prefix = /^data:(image\/[\w.+-]+);base64,/i.exec(raw);
  if (!prefix && raw !== item.b64_json) return null;
  const payload = raw.slice(prefix?.[0].length ?? 0).replace(/\s/g, '');
  if (!payload || !/^[A-Za-z0-9+/]+={0,2}$/.test(payload) || payload.replace(/=+$/, '').length % 4 === 1) return null;
  const type = prefix?.[1].toLowerCase() ?? 'image/png', bytes = Buffer.from(payload, 'base64');
  return { blob: new Blob([bytes], { type }), ext: type === 'image/jpeg' ? 'jpg' : type.slice(6).split('+')[0] };
}
function editForm(body: Record<string, unknown>) {
  if (!Array.isArray(body.images) || !body.images.length) return null;
  const form = new FormData(), field = body.images.length === 1 ? 'image' : 'image[]';
  for (const [index, item] of body.images.entries()) {
    const part = inlineImage(item);
    if (!part) return null; // Never silently drop a reference image on retry.
    form.append(field, part.blob, `image-${index}.${part.ext}`);
  }
  for (const key of ['model', 'prompt', 'size', 'quality', 'background', 'output_format', 'n', 'input_fidelity']) {
    const value = body[key];
    if (typeof value === 'string' || typeof value === 'number') form.append(key, String(value));
  }
  return form;
}
async function normalizeImages(upstream: Response, provider: URL, signal: AbortSignal) {
  const json = await readJson(upstream, MAX_RESULT);
  if (!isRecord(json) || !Array.isArray(json.data)) throw imageError('生图服务未返回有效的图片数据。');
  json.created = Number.isFinite(json.created) ? Math.trunc(json.created) : Math.floor(Date.now() / 1000);
  let remaining = MAX_RESULT;
  for (const item of json.data) {
    if (!isRecord(item)) throw imageError('生图服务返回了无效的图片条目。');
    if (!item.b64_json && typeof item.url === 'string') {
      const url = URL.parse(item.url);
      if (!url || !/^https?:$/.test(url.protocol) || url.username || url.password) throw imageError('生图服务返回了无效的图片地址。');
      // No bearer on asset downloads. Redirects stay on origin; other origins must dial public IPs.
      const asset = await adaptiveFetch(url, { method: 'GET', signal, redirect: 'follow', publicOnly: url.origin !== provider.origin });
      if (!asset.ok) { await asset.body?.cancel(); throw imageError(`图片下载失败（HTTP ${asset.status}）。`); }
      const bytes = await readBodyBytes(asset, Math.min(MAX_IMAGE, Math.floor(remaining / 4) * 3));
      item.b64_json = bytes.toString('base64');
    }
    if (typeof item.b64_json !== 'string' || !item.b64_json) throw imageError('生图服务未返回可用的图片内容。');
    remaining -= item.b64_json.length;
    if (remaining < 0) throw imageError('图片响应过大。');
    delete item.url;
  }
  return json;
}
async function sendUpstreamError(upstream: Response, res: LocalResponse, redact: (s: string) => string) {
  const text = (await readBodyBytes(upstream, MAX_ERROR, true)).toString('utf8');
  res.status(upstream.status);
  try {
    const json: unknown = JSON.parse(text, (k, v) => secretField(k) ? '[REDACTED]' : typeof v === 'string' ? redact(v) : v);
    if (Buffer.byteLength(JSON.stringify(json)) <= MAX_ERROR) { res.json(json); return; }
  } catch { /* Some providers return text, or an error larger than the limit. */ }
  res.type('text/plain').send(Buffer.from(redact(text)).subarray(0, MAX_ERROR));
}

export async function forwardImage(db: SwitchDb, req: Request, res: LocalResponse) {
  const start = performance.now(), settings = db.state('proxySettings'), image = db.state('imagePrompt');
  const route = req.path.replace(/\/$/, ''), raw = Buffer.isBuffer(req.body);
  const requestedModel = !raw && typeof req.body?.model === 'string' ? req.body.model.trim() : '';
  const native = Boolean(req.get('x-codex-image-turn-id') || req.get(CODEX_IMAGE_ACTOR_HEADER));
  const effectiveModel = raw ? '' : native || !requestedModel || requestedModel === 'imagegen_premium'
    ? image.defaultModel || requestedModel || 'gpt-image-2' : requestedModel;
  const timeout = AbortSignal.timeout(Math.max(settings.requestTimeoutMs, 300_000)), disconnect = new AbortController();
  const signal = AbortSignal.any([timeout, disconnect.signal]);
  const onClose = () => { if (!res.writableEnded) disconnect.abort(); };
  res.once('close', onClose);
  const redact = (s: string) => redactRecognizable(image.apiKey ? s.replaceAll(image.apiKey, '[REDACTED]') : s);
  let statusCode = 502;
  try {
    if (!image.apiKey) throw new ApiError(503, 'IMAGE_PROVIDER_MISSING', '尚未配置生图分组专用 API 密钥，请在 Phuket Switch「扩展与设置 → 生图适配」完成配置。');
    const url = new URL(stripV1(image.baseUrl) + route);
    if ((isLoopbackUrl(url) || ['0.0.0.0', '[::]'].includes(url.hostname)) && Number(url.port || (url.protocol === 'https:' ? 443 : 80)) === settings.port) throw conflict('生图服务地址不能指向本地代理自身。');
    // Both chat and images construct fresh upstream headers. The local actor and turn ID terminate here.
    const headers = { Authorization: `Bearer ${image.apiKey}`, accept: 'application/json' };
    const post = (body: RequestInit['body'], type?: string) => adaptiveFetch(url, { method: 'POST', signal, redirect: 'manual',
      headers: type ? { ...headers, 'content-type': type } : headers, body });
    let upstream: Response;
    if (raw) upstream = await post(req.body, req.get('content-type'));
    else {
      if (!isRecord(req.body)) throw bad('请使用 JSON 对象或 multipart/form-data 提交生图请求。');
      const outgoing = { ...req.body, model: effectiveModel };
      upstream = await post(JSON.stringify(outgoing), 'application/json');
      if (route === EDITS && [400, 415, 422].includes(upstream.status)) {
        const form = editForm(outgoing);
        if (form) { await upstream.body?.cancel(); upstream = await post(form); }
      }
    }
    statusCode = upstream.status;
    if (!upstream.ok) await sendUpstreamError(upstream, res, redact);
    else res.status(statusCode).json(await normalizeImages(upstream, url, signal));
  } catch (e) {
    const error = disconnect.signal.aborted ? new ApiError(499, 'CLIENT_CLOSED', 'Client disconnected.')
      : timeout.aborted ? new ApiError(504, 'TIMEOUT', '生图请求超时。') : e instanceof ApiError ? e : imageError('无法完成生图服务请求。');
    statusCode = error.status;
    if (!res.headersSent && !res.destroyed) res.status(statusCode).json({ error: { code: error.code, message: error.message } });
  } finally {
    res.off('close', onClose); disconnect.abort();
    if (settings.logRequests) {
      const metaModel = (s: string) => s.length <= 256 && !s.includes('base64,') ? redact(s) : '[omitted]';
      const log: ProxyRequestLog = { id: randomUUID(), createdAt: now(), protocol: 'openai-responses', appType: 'codex', providerId: null,
        providerName: redact(`${image.groupName || '生图-image'} · 生图`), model: metaModel(requestedModel || effectiveModel), effectiveModel: metaModel(effectiveModel),
        statusCode, latencyMs: elapsed(start), failoverCount: 0, fastFallback: false };
      db.addLog(log);
    }
  }
}
