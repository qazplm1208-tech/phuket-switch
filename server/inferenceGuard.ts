import { createHmac, randomBytes } from 'node:crypto';
import type { Provider, ProxyRequestLog } from '../shared/types.js';
import { ApiError, isRecord } from './common.js';
import type { SwitchDb } from './db.js';
import type { StreamMetrics } from './streamMetrics.js';

type RetryReason = NonNullable<ProxyRequestLog['retryEvents']>[number]['reason'];
export function recordRetry(log: ProxyRequestLog, reason: RetryReason, status = 0) {
  const events = log.retryEvents ??= [];
  if (events.length < 32) events.push({ reason, status });
}

// 内存中只保留带随机盐的摘要和过期时间。请求正文、认证头、原始请求编号一律不存储。
const salt = randomBytes(32);
// 同一条请求只留一个短暂等待的位置。只有旧请求取消才唤醒它，正常完成不能放行并发副本。
const cancellationGraceMs = 150;
const requestIdWindowMs = 120_000;
const contentWindowMs = 30_000;
interface InFlight {
  waiting?: (cancelled: boolean) => void;
}
type Entry = number | InFlight;
const registries = new WeakMap<SwitchDb, Map<string, Entry>>();
export function clearRequestGuard(db: SwitchDb) { registries.delete(db); }

function waitForCancellation(entry: InFlight, signal: AbortSignal) {
  return new Promise<boolean>(resolve => {
    const abort = () => finish(false);
    const timer = setTimeout(abort, cancellationGraceMs);
    function finish(cancelled: boolean) {
      clearTimeout(timer);
      signal.removeEventListener('abort', abort);
      delete entry.waiting;
      resolve(cancelled);
    }
    entry.waiting = finish;
    signal.addEventListener('abort', abort, { once: true });
  });
}

export async function acquireRequest(db: SwitchDb, p: Provider, log: ProxyRequestLog, route: string,
  body: Record<string, any>, header: (name: string) => string | undefined, session: string | undefined, signal: AbortSignal) {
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
  const idKey = requestId ? createHmac('sha256',salt).update(digest).update(requestId).digest('hex') : undefined;
  const keys = [bodyKey,idKey].filter((key):key is string=>!!key);
  let registry = registries.get(db);
  if (!registry) { registry = new Map(); registries.set(db, registry); }
  function duplicate(message: string): never {
    log.outcome = 'duplicate';
    log.retryBlocked = 'duplicate';
    log.attempts = 0;
    throw new ApiError(409, 'DUPLICATE_REQUEST', message);
  }
  signal.throwIfAborted();
  // 连接池可能让新 POST 先于上一条连接的 close 到达。仅在冲突时等取消通知，醒来后重新检查所有键。
  let waited = false;
  for (;;) {
    const now = Date.now();
    const conflicts = keys.map(key => registry.get(key));
    const remaining = Math.max(0, ...conflicts.map(entry => typeof entry === 'number' ? entry - now : 0));
    if (remaining) duplicate('相同请求已提交，请先核对上一条请求结果。重复保护还剩约 ' + Math.ceil(remaining / 1000) + ' 秒。');
    const pending = conflicts.find((entry): entry is InFlight => typeof entry === 'object');
    if (!pending) break;
    if (waited || pending.waiting || (idempotency && idKey && registry.get(idKey) === pending)) {
      duplicate('相同请求仍在执行，已阻止重复提交。');
    }
    waited = true;
    const stopped = await waitForCancellation(pending, signal);
    signal.throwIfAborted();
    if (!stopped) duplicate('相同请求仍在执行或刚刚结束，已阻止重复提交。');
  }
  if (registry.size + keys.length > 4096) {
    const now = Date.now();
    for (const [id,expires] of registry) if (typeof expires === 'number' && expires <= now) registry.delete(id);
    for (const [id,expires] of registry) {
      if (registry.size + keys.length <= 4096) break;
      if (typeof expires === 'number') registry.delete(id);
    }
    if (registry.size + keys.length > 4096) throw new ApiError(429,'BUSY','并发请求过多，请稍后再试。');
  }
  const active: InFlight = {};
  for (const key of keys) registry.set(key,active);
  return (metrics: StreamMetrics, clientStopped = false) => {
    // 客户端中止与上游失败分开处理。显式幂等键仍约束已经提交的同一次操作。
    const stopped = !metrics.failed && !log.retryBlocked && (metrics.terminal === 'cancelled' ||
      (clientStopped && log.statusCode === 499 && !metrics.terminal));
    const failed = log.statusCode >= 400 || metrics.failed || log.outcome === 'truncated';
    const evidence = metrics.inputTokens != null || metrics.outputTokens != null || metrics.hasOutput;
    const uncertain = !!log.retryBlocked || (failed && evidence);
    const success = log.statusCode >= 200 && log.statusCode < 300 && !metrics.failed;
    const end = Date.now();
    for (const key of keys) {
      if (registry.get(key) !== active) continue;
      const protect = stopped
        ? key === idKey && !!idempotency && (log.attempts ?? 0) > 0
        : uncertain || (key === idKey && success);
      if (protect) registry.set(key, end + (key === idKey ? requestIdWindowMs : contentWindowMs));
      else registry.delete(key);
    }
    active.waiting?.(stopped);
  };
}

// 无论是否成功计费，只要出现生成证据就不再自动提交。允许仅包含 error 的失败信封。
export function hasResult(value: unknown, depth = 0): boolean {
  if (!isRecord(value)) return false;
  if (depth > 6) return true;
  if (['usage','usageMetadata','output','output_text','choices','candidates','tool_calls','function_call','delta','content']
    .some(k => value[k] != null)) return true;
  if (typeof value.type === 'string' && /^(response\.(output_|function_call|reasoning_|image_generation)|content_block_|message_delta)/.test(value.type)) return true;
  return ['response','error','data','message'].some(k => isRecord(value[k]) && hasResult(value[k],depth+1));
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
      const frames = raw.split(/\r?\n\r?\n/).flatMap(part=>{
        const text=part.split(/\r?\n/).filter(line=>line.startsWith('data:')).map(line=>line.slice(5).trimStart()).join('\n');
        return text && text!=='[DONE]' ? [JSON.parse(text)] : [];
      });
      if (!frames.length) return {block:'uncertain'};
      const evidence=frames.find(v=>hasResult(v));
      if (evidence) return {block:'result',parsed:evidence};
      if (frames.some(v=>!isRecord(v) || !['error','response.failed'].includes(v.type))) return {block:'uncertain'};
      return {parsed:frames[0]};
    }
    if (!/^[{[]/.test(raw) && !/json/i.test(type)) return {};
    const parsed:unknown=JSON.parse(raw);
    if (!isRecord(parsed)) return {block:'uncertain'};
    return {parsed,block:hasResult(parsed)?'result':undefined};
  } catch { return {block:'uncertain'}; }
  finally {
    clearTimeout(timer);
    if (!done) void reader.cancel().catch(()=>{});
    reader.releaseLock();
  }
}
