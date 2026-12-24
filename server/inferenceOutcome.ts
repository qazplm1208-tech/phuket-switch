import { asNumber, isRecord } from './common.js';

type Wire = Record<string, any>;

export function streamErrorStatus(ev: Wire): number {
  const detail = ev.error ?? ev.response?.error ?? ev.message?.error;
  // status 可能是 "failed" 或外层 HTTP 200，不应遮住内层数字状态。
  for (const value of [ev.status, ev.status_code, detail?.status, detail?.status_code, ev.response?.status_code, ev.response?.status, detail?.code, ev.code]) {
    const status = asNumber(value);
    if (status != null && Number.isInteger(status) && status >= 400 && status < 600) return status;
  }
  for (const code of [detail?.code, ev.code, detail?.type, ev.response?.code]) {
    switch (code) {
      case 'rate_limit_error': case 'rate_limit_exceeded': case 'too_many_requests': return 429;
      case 'overloaded_error': return 529;
      case 'server_error': case 'bad_gateway': return 502;
      case 'service_unavailable': return 503;
      case 'timeout': case 'gateway_timeout': return 504;
      case 'previous_response_not_found': return 400;
    }
  }
  return 0;
}

// 部分 Responses 网关只在流内给出结构化参数错误，没有数字状态码。
// 此推断仅用于诊断，不作为允许重放请求的证据。
export function reportedErrorStatus(event: Wire): number {
  const status = streamErrorStatus(event);
  if (status) return status;
  const detail = event.error ?? event.response?.error ?? event.message?.error ?? event;
  return [detail.code, detail.type].some(value => typeof value === 'string' &&
    /^(?:invalid_parameter|invalid_request_error|unsupported_parameter|unknown_parameter|unrecognized_parameter|invalid_argument|invalid_value)$/.test(value)) ? 400 : 0;
}

export function isFailure(value: Wire, type = value.type): boolean {
  return type === 'error' || type === 'response.failed' || value.response?.status === 'failed' ||
    value.status === 'failed' || isRecord(value.error) || isRecord(value.response?.error);
}

// 只接受协议中的等待时间，不从自由文本猜测重试窗口。
export function retryAfterMs(value: unknown, now = Date.now()): number | undefined {
  const raw = typeof value === 'number' ? String(value) : typeof value === 'string' ? value.trim() : '';
  if (!raw || raw.length > 64) return;
  const delay = /^\d+(?:\.\d+)?$/.test(raw) ? Number(raw) * 1000
    : /^[a-z]{3}, \d{2} [a-z]{3} \d{4} \d\d:\d\d:\d\d GMT$/i.test(raw) ? Date.parse(raw) - now : NaN;
  if (Number.isFinite(delay)) return Math.min(86_400_000, Math.max(0, Math.ceil(delay)));
}

export function eventRetryAfterMs(ev: Wire): number | undefined {
  const err = ev.error ?? ev.response?.error;
  for (const src of [err, ev, ev.response]) {
    if (!isRecord(src)) continue;
    const ms = asNumber(src.retry_after_ms);
    if (ms != null && ms >= 0) return Math.min(86_400_000, Math.ceil(ms));
    const wait = retryAfterMs(src.retry_after ?? src.headers?.['retry-after'] ?? src.headers?.['Retry-After']);
    if (wait !== undefined) return wait;
  }
}

// 空结果、零用量是部分上游拒绝时的占位值。无法确认是零的字段仍按有风险处理。
export function nonzeroUsage(value: unknown, depth = 0): boolean {
  if (value == null) return false;
  if (depth > 6) return true;
  if (isRecord(value) || Array.isArray(value)) return Object.values(value).some(v => nonzeroUsage(v, depth + 1));
  return asNumber(value) !== 0;
}

function populated(value: unknown): boolean {
  if (value == null || value === '') return false;
  if (Array.isArray(value)) return value.length > 0;
  if (isRecord(value)) return Object.keys(value).length > 0;
  return true;
}

// 只识别明确的空占位。未知类型、调用、非空思考摘要或加密内容都不能丢掉。
function emptyItem(item: unknown): boolean {
  if (!isRecord(item) || !['message','reasoning'].includes(item.type)) return false;
  if (item.type === 'message' && item.role !== 'assistant') return false;
  if (item.status != null && !['in_progress','failed','queued','incomplete'].includes(item.status)) return false;
  return Object.entries(item).every(([name, value]) =>
    ['type','role','id','status','phase'].includes(name) ||
    (['content','summary','text','encrypted_content','refusal','annotations'].includes(name) && !populated(value)));
}

export function hasOutputItemEvent(value: Wire, type = value.type): boolean {
  return (type === 'response.output_item.done' || type === 'response.output_item.added') && !emptyItem(value.item);
}

export function hasOutputItems(value: unknown): boolean {
  return Array.isArray(value) ? value.some(item => !emptyItem(item)) : populated(value);
}

// 工具可能已产生外部影响，即便没有文字也不能自动重放。
export function generated(value: unknown, type?: string, depth = 0): boolean {
  if (!isRecord(value)) return false;
  if (depth > 6) return true;
  const kind = type || value.type;
  if (typeof kind === 'string') {
    if (/^(?:function_call|custom_tool_call|tool_use|server_tool_use|[a-z_]+_call)$/.test(kind)) return true;
    if (/^(?:response\.(?:function_call|custom_tool_call|image_generation|[a-z_]+_call[.])|content_block_start)/.test(kind)) return true;
    if (hasOutputItemEvent(value, kind)) return true;
    if (kind === 'response.output_text.done' && populated(value.text)) return true;
    if (/^response\.(?:audio|output_audio|audio_transcript|output_audio_transcript)\./.test(kind) &&
        [value.audio, value.transcript, value.data].some(populated)) return true;
    if (/^response\.(?:reasoning_|content_part|refusal)/.test(kind) &&
        [value.text,value.refusal,value.part?.text,value.part?.refusal,value.encrypted_content].some(populated)) return true;
  }
  if (nonzeroUsage(value.usage) || nonzeroUsage(value.usageMetadata)) return true;
  if (hasOutputItems(value.output)) return true;
  if (['output_text','choices','candidates','tool_calls','function_call','delta','content','partial_output']
    .some(k => populated(value[k]))) return true;
  return ['response','error','data','message'].some(k => isRecord(value[k]) && generated(value[k], undefined, depth + 1));
}

// 只有可判定的失败才允许忽略占位字段。未知响应仍按保守规则处理。
export function hasResult(value: unknown, depth = 0): boolean {
  if (!isRecord(value)) return false;
  if (depth > 6) return true;
  if (generated(value)) return true;
  if (isFailure(value) && (streamErrorStatus(value) || value.type === 'response.failed' || value.status === 'failed')) return false;
  if (['usage','usageMetadata','output','output_text','choices','candidates','tool_calls','function_call','delta','content']
    .some(k => value[k] != null)) return true;
  if (typeof value.type === 'string' && /^(response\.(output_|function_call|reasoning_|image_generation)|content_block_|message_delta)/.test(value.type)) return true;
  return ['response','error','data','message'].some(k => isRecord(value[k]) && hasResult(value[k],depth+1));
}

// 同一重试窗口只等待较短的限流，长时间限流把剩余时间告知客户端。
export const waitBudgetMs = (timeoutMs: number) => Math.min(15_000, Math.floor(timeoutMs / 2));
