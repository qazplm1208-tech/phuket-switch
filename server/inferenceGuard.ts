import { createHmac, randomBytes } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';
import type { Provider, ProxyRequestLog } from '../shared/types.js';
import { ApiError, isRecord } from './common.js';
import type { SwitchDb } from './db.js';
import type { StreamMetrics } from './streamMetrics.js';
import { generated, hasResult, isFailure, streamErrorStatus, waitBudgetMs } from './inferenceOutcome.js';
import { guardReasonName } from '../shared/proxyInsights.js';
export { hasResult } from './inferenceOutcome.js';

type RetryReason = NonNullable<ProxyRequestLog['retryEvents']>[number]['reason'];
export function recordRetry(log: ProxyRequestLog, reason: RetryReason, status = 0) {
  const events = log.retryEvents ??= [];
  if (events.length < 32) events.push({ reason, status });
}

// 只保留随机盐摘要、状态码、原因和截止时间。请求和响应正文、认证头、原始请求编号不进入保护表。
const salt = randomBytes(32);
// 同一请求只留一个等待位置。取消和失败后重新检查，成功完成时不放行并发副本。
const settlementGraceMs = 150;
const requestIdWindowMs = 120_000;
const contentWindowMs = 30_000;
interface InFlight {
  waiting?: (recheck: boolean) => void;
}
interface Cooldown {
  reason: 'rate_limit';
  until: number;
  waiting?: boolean;
}
interface Protected {
  until: number;
  status: number;
  reason: Exclude<ProxyRequestLog['guardReason'], 'in_flight' | 'rate_limit' | undefined>;
  cooldown?: Cooldown;
}
type Entry = Protected | Cooldown | InFlight;
function expires(entry: Protected | Cooldown) {
  return entry.reason === 'rate_limit' ? entry.until : Math.max(entry.until, entry.cooldown?.until ?? 0);
}
export class RateLimitError extends ApiError {
  constructor(readonly retryAfterMs: number) {
    super(429, 'rate_limit_exceeded', '上游 429 限流，约 ' + Math.ceil(retryAfterMs / 1000) + ' 秒后可重试。本次未发送。');
  }
}

function statusText(status: number) {
  return status === 429 ? '429 限流' : status === 502 ? '502 网关或上游响应异常' : String(status);
}

// 先读取最终事件，再解除保护并写日志。流式 HTTP 200 仍可能携带失败事件。
export function settleInference(log: ProxyRequestLog, metrics: StreamMetrics) {
  if (log.attempts === 0 || log.outcome === 'duplicate') return;
  // 已读到失败终帧时，随后关闭客户端不能把已知故障改成 499。
  if (metrics.failedStatus && log.statusCode === 499) {
    log.statusCode = metrics.failedStatus;
    delete log.error;
  }
  if (metrics.failed && log.statusCode < 400) log.statusCode = metrics.failedStatus ?? 502;
  if (metrics.failed && !log.error) log.error = '上游请求失败（' + statusText(log.statusCode) + '）。';
  if (log.outcome === 'truncated') log.retryBlocked ??= 'uncertain';
  if (log.statusCode >= 400 && log.statusCode !== 499) {
    if (metrics.hasGeneration || metrics.hasOutput) log.retryBlocked = 'result';
    else if (metrics.unverifiedFrame || (metrics.failed && !metrics.terminal)) log.retryBlocked ??= 'uncertain';
  }
  const now = Date.now();
  // 无显式等待值时使用一次短退避。上游明确指定为 0 时立即放行。
  if (log.statusCode === 429 && !log.retryBlocked && metrics.retryAt == null && log.attempts) metrics.retryAt = now + 400;
  if (log.statusCode === 429 && metrics.retryAt && metrics.retryAt > now) {
    log.retryAfterMs = metrics.retryAt - now;
  }
}
const registries = new WeakMap<SwitchDb, Map<string, Entry>>();
export function clearRequestGuard(db: SwitchDb) { registries.delete(db); }

function waitForSettlement(entry: InFlight, signal: AbortSignal) {
  return new Promise<boolean>(resolve => {
    const abort = () => finish(false);
    const timer = setTimeout(abort, settlementGraceMs);
    function finish(recheck: boolean) {
      clearTimeout(timer);
      signal.removeEventListener('abort', abort);
      delete entry.waiting;
      resolve(recheck);
    }
    entry.waiting = finish;
    signal.addEventListener('abort', abort, { once: true });
  });
}

export async function acquireRequest(db: SwitchDb, p: Provider, log: ProxyRequestLog, route: string,
  body: Record<string, any>, header: (name: string) => string | undefined, session: string | undefined, signal: AbortSignal, timeoutMs = 300_000) {
  const idempotency = header('idempotency-key')?.trim() || header('x-idempotency-key')?.trim();
  const requestId = idempotency || header('x-client-request-id')?.trim();
  const scope = session || (typeof body.previous_response_id === 'string' ? body.previous_response_id.trim() : '');
  if ((!requestId && !scope) || body.generate === false || body.prompt_cache_options?.prewarm) return;
  const h = createHmac('sha256', salt);
  h.update(JSON.stringify([log.appType,p.id,p.baseUrl,p.apiKey,route,scope]));
  // 连接方式、预热开关和传输元数据可随重连改变。对模型、输入、工具及参数做稳定序列化。
  const {stream: _stream, generate: _generate, client_metadata: _meta, ...payload} = body;
  for (const field of Object.keys(payload).sort()) {
    const data = JSON.stringify(payload[field],(_,v)=>isRecord(v)
      ? Object.fromEntries(Object.keys(v).sort().map(k=>[k,v[k]])) : v);
    h.update(JSON.stringify(field)).update('\0').update(data ?? '').update('\0');
  }
  const digest = h.digest('hex');
  // 重连可能更换跟踪编号。会话内按内容保护，显式幂等键另行保留。
  const bodyKey = scope ? digest : undefined;
  const idKey = requestId ? createHmac('sha256', salt).update(digest).update(requestId).digest('hex') : undefined;
  const keys = [bodyKey,idKey].filter((key):key is string=>!!key);
  let registry = registries.get(db);
  if (!registry) { registry = new Map(); registries.set(db, registry); }
  function duplicate(message: string, previous?: Protected): never {
    log.guardReason = previous?.reason ?? 'in_flight';
    if (previous) {
      log.previousStatus = previous.status;
      log.guardRemainingMs = Math.max(0, previous.until - Date.now());
    }
    log.outcome = 'duplicate';
    log.retryBlocked = 'duplicate';
    log.attempts = 0;
    throw new ApiError(409, 'DUPLICATE_REQUEST', message);
  }
  signal.throwIfAborted();
  // 新请求可能比上一连接的关闭通知先到。等待后重新检查，以免同时放行多个重试。
  let waited = false, waitedForRate = false;
  for (;;) {
    const now = Date.now();
    let pending: InFlight | undefined, previous: Protected | undefined, cooldown: Cooldown | undefined;
    for (const key of keys) {
      const entry = registry.get(key);
      if (!entry) continue;
      if (!('until' in entry)) { pending = entry; continue; }
      if (expires(entry) <= now) { registry.delete(key); continue; }
      const gate = entry.reason === 'rate_limit' ? entry : entry.cooldown;
      if (gate && gate.until > now && (!cooldown || gate.until > cooldown.until)) cooldown = gate;
      if (entry.reason !== 'rate_limit' && entry.until > now && (!previous || entry.until > previous.until)) previous = entry;
    }
    if (previous) {
      const remaining = previous.until - now;
      const cause = previous.status >= 400 ? '上一次请求返回 ' + statusText(previous.status) + '，' : '';
      duplicate(cause + guardReasonName[previous.reason] + '，已阻止重复提交。保护还剩约 ' +
        Math.ceil(remaining / 1000) + ' 秒，请先核对上一次请求。', previous);
    }
    if (pending) {
      if (waited || waitedForRate || pending.waiting) duplicate('相同请求仍在执行，已阻止重复提交。');
      waited = true;
      const recheck = await waitForSettlement(pending, signal);
      signal.throwIfAborted();
      if (!recheck) duplicate('相同请求仍在执行或刚刚结束，已阻止重复提交。');
      continue;
    }
    if (!cooldown) break;
    const remaining = cooldown.until - now;
    // 短限流只保留一个等待者。等待期间取消不能自动创建请求，也不能延长原限流时间。
    if (!cooldown.waiting && !waitedForRate && remaining <= waitBudgetMs(timeoutMs)) {
      waitedForRate = true;
      cooldown.waiting = true;
      try {
        await delay(remaining + 1, undefined, { signal });
        signal.throwIfAborted();
      } finally { cooldown.waiting = false; }
      continue;
    }
    log.outcome = 'rate_limited';
    log.attempts = 0;
    log.previousStatus = 429;
    log.guardReason = 'rate_limit';
    log.retryAfterMs = remaining;
    throw new RateLimitError(remaining);
  }
  if (registry.size + keys.length > 4096) {
    const now = Date.now();
    for (const [id,entry] of registry) if ('until' in entry && expires(entry) <= now) registry.delete(id);
    for (const [id,entry] of registry) {
      if (registry.size + keys.length <= 4096) break;
      if ('until' in entry && !(entry.reason === 'rate_limit' ? entry.waiting : entry.cooldown?.waiting)) registry.delete(id);
    }
    if (registry.size + keys.length > 4096) throw new ApiError(429,'BUSY','并发请求过多，请稍后再试。');
  }
  const active: InFlight = {};
  for (const key of keys) registry.set(key,active);
  return (metrics: StreamMetrics, clientStopped = false) => {
    // 客户端中止与上游失败分开处理。显式幂等键仍约束已经提交的同一次操作。
    const stopped = !metrics.failed && !log.retryBlocked && (metrics.terminal === 'cancelled' ||
      (clientStopped && log.statusCode === 499 && !metrics.terminal));
    const status = metrics.failed && (log.statusCode < 400 || log.statusCode === 499) ? metrics.failedStatus ?? 502 : log.statusCode;
    const failed = status >= 400 || metrics.failed || log.outcome === 'truncated' || log.outcome === 'failed';
    const evidence = metrics.hasGeneration || metrics.hasOutput;
    const end = Date.now();
    const cooldown: Cooldown | undefined = status === 429 && metrics.retryAt && metrics.retryAt > end
      ? { reason:'rate_limit', until:metrics.retryAt } : undefined;
    for (const key of keys) {
      if (registry.get(key) !== active) continue;
      let reason: Protected['reason'] | undefined;
      const until = end + (key === idKey ? requestIdWindowMs : contentWindowMs);
      if (stopped) {
        if (key === idKey && idempotency && log.attempts) reason = 'cancelled';
      } else if (log.retryBlocked || (failed && (evidence || metrics.unverifiedFrame || log.outcome === 'truncated'))) {
        reason = evidence || log.retryBlocked === 'result' ? 'result' : 'uncertain';
      } else if (key === idKey && !failed && status >= 200 && status < 300) {
        reason = 'completed';
      }
      if (reason) registry.set(key, { status, reason, until, cooldown });
      else if (cooldown) registry.set(key, cooldown);
      else registry.delete(key);
    }
    // 若错误已明确并且没有产出，刚好到达的重试也要重新检查限流和保护状态。
    active.waiting?.(stopped || (failed && status !== 499));
  };
}

export interface Rejection {
  parsed?: Record<string, any>;
  block?: 'result' | 'uncertain';
}

// 只检查被拒的推理请求。使用有界副本，原始响应仍逐字节交付；不完整、超限或异常的拒绝体安全停重试。
export async function inspectRejection(response: Response, touch: () => void): Promise<Rejection> {
  if (!response.body) return {};
  const max = 256 * 1024;
  if (Number(response.headers.get('content-length')) > max) return {block:'uncertain'};
  const reader = response.clone().body!.getReader();
  let done=false, bytes=0, expired=false;
  const timer=setTimeout(()=>{expired=true;void reader.cancel().catch(()=>{});},1200);
  const chunks:Uint8Array[]=[];
  try {
    for (;;) {
      const step=await reader.read();
      if (expired) return {block:'uncertain'};
      if (step.done) {done=true;break;}
      touch();
      if ((bytes+=step.value.byteLength)>max) return {block:'uncertain'};
      chunks.push(step.value);
    }
    const raw=Buffer.concat(chunks).toString('utf8').trim();
    if (!raw) return {};
    const type=response.headers.get('content-type')??'';
    if (/text\/event-stream/i.test(type) || /^(data|event):/m.test(raw)) {
      const frames = raw.replace(/\r\n?/g,'\n').split(/\n\n/).flatMap(part=>{
        const lines = part.split('\n');
        const text = lines.filter(line=>line.startsWith('data:')).map(line=>line.slice(5).trimStart()).join('\n').trim();
        if (!text || text === '[DONE]') return [];
        const value: unknown = JSON.parse(text);
        if (!isRecord(value)) throw new Error('上游拒绝帧不是对象。');
        if (!value.type) value.type = lines.find(line=>line.startsWith('event:'))?.slice(6).trim();
        return [value];
      });
      if (!frames.length) return {block:'uncertain'};
      const last = frames.at(-1)!;
      const declared = isFailure(last) && (streamErrorStatus(last) > 0 || last.type === 'response.failed');
      const evidence = frames.find(v=>declared ? generated(v) : hasResult(v));
      if (evidence) return {block:'result',parsed:evidence};
      if (!isFailure(last) || frames.slice(0,-1).some(v=>!declared ||
          !['response.created','response.in_progress','response.queued'].includes(v.type))) return {block:'uncertain'};
      return {parsed:last};
    }
    if (!/^[{[]/.test(raw) && !/json/i.test(type)) return {};
    const parsed:unknown=JSON.parse(raw);
    if (!isRecord(parsed)) return {block:'uncertain'};
    // 同一个非成功 HTTP 响应内出现成功或执行中状态，不能推断为安全拒绝。
    if (['completed', 'incomplete', 'in_progress'].includes(parsed.status) ||
        ['completed', 'incomplete', 'in_progress'].includes(parsed.response?.status) ||
        ['response.completed','response.incomplete','response.created','response.in_progress'].includes(parsed.type)) {
      return { parsed, block: generated(parsed) ? 'result' : 'uncertain' };
    }
    const evidence = isFailure(parsed) && [429, 502, 503, 504].includes(response.status)
      ? generated(parsed) : hasResult(parsed);
    return {parsed,block:evidence ? 'result' : undefined};
  } catch { return {block:'uncertain'}; }
  finally {
    clearTimeout(timer);
    if (!done) void reader.cancel().catch(()=>{});
    reader.releaseLock();
  }
}
