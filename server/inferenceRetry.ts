import type { ProxyRequestLog } from '../shared/types.js';
import { isRecord } from './common.js';
import type { StreamMetrics } from './streamMetrics.js';
import { generated, hasResult, isFailure, streamErrorStatus } from './inferenceOutcome.js';
export { hasResult } from './inferenceOutcome.js';

type RetryReason = NonNullable<ProxyRequestLog['retryEvents']>[number]['reason'];
export function recordRetry(log: ProxyRequestLog, reason: RetryReason, status = 0) {
  const events = log.retryEvents ??= [];
  if (events.length < 32) events.push({ reason, status });
}

function statusText(status: number) {
  return status === 429 ? '429 限流' : status === 502 ? '502 网关或上游响应异常' : String(status);
}

// 根据本次请求的最终事件记录真实结果。流式 HTTP 200 仍可能携带失败事件。
export function settleInference(log: ProxyRequestLog, metrics: StreamMetrics) {
  if (log.attempts === 0) return;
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
  if (log.statusCode === 429 && metrics.retryAt && metrics.retryAt > now) {
    log.retryAfterMs = metrics.retryAt - now;
  }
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
