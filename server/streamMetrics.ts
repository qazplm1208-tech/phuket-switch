import type { CacheDiagnostic, CacheMissReason, NativeCacheOption, ServiceTier } from '../shared/types.js';
import { cacheOutcomes, missReasons } from '../shared/nativeCache.js';
import { eventRetryAfterMs, generated, hasOutputItems, hasOutputItemEvent, hasResult, isFailure, nonzeroUsage, reportedErrorStatus, streamErrorStatus } from './inferenceOutcome.js';
import { asNumber, cacheHitRatePct, isRecord, own } from './common.js';

export { streamErrorStatus } from './inferenceOutcome.js';

function tokens(value: unknown): number | null {
  const n = asNumber(value);
  return n !== null && Number.isSafeInteger(n) && n >= 0 ? n : null;
}

// 只识别明确点名缓存字段的参数错误，普通业务错误、超时和断流都不算。
export function rejectedCacheField(value: unknown): NativeCacheOption | undefined {
  if (!isRecord(value)) return;
  const err = isRecord(value.error) ? value.error : value;
  const detail = [err.type, err.code, err.message].filter(x => typeof x === 'string').join(' ');
  if (!/invalid|unknown|unsupported|not support|not allowed|unrecognized|not permitted|不支持|无效/i.test(detail)) return;
  const field = typeof err.param === 'string' && err.param.trim() ? err.param.trim() : detail;
  if (/prompt_cache_breakpoint\b/i.test(field)) return 'breakpoints';
  if (/\bprompt_cache_key\b/i.test(field)) return 'sessionKey';
  // 模式、有效期等客户自带的子字段出错时，不应归因于自动对照。
  if (/comparison_response_id\b/i.test(field) || /\bprompt_cache_options\b(?!\.[a-z_]|\[)/i.test(field)) return 'diagnostics';
}

// 某些兼容接口先回 HTTP 200，再把参数拒绝放到首个流式事件里。
// 没有明确 HTTP 错误码时，只相信明确的参数错误类型，绝不把普通中断当成拒绝。
export function streamCacheRejection(event: Record<string, any>) {
  const error = own(event.error ?? event.response?.error ?? event);
  const status = streamErrorStatus(event);
  if (status) return [400, 422].includes(status) ? rejectedCacheField(error) : undefined;
  if (![error.code, error.type].some(v => typeof v === 'string' &&
      /^(?:invalid_parameter|invalid_request_error|unsupported_parameter|unknown_parameter|unrecognized_parameter|invalid_argument|invalid_value)$/i.test(v))) return;
  return rejectedCacheField(error);
}

export function hasInferenceResult(value: unknown) {
  return hasResult(value) || (isRecord(value) && (value.response != null || value.error?.response != null));
}

// 只接收已知枚举和数字，不把上游自由文本、响应标识或请求体写入代理日志。
export function parseCacheDiagnostic(value: unknown): CacheDiagnostic | undefined {
  if (!isRecord(value) || typeof value.type !== 'string' || !Object.hasOwn(cacheOutcomes, value.type)) return;
  const result: CacheDiagnostic = { type: value.type as CacheDiagnostic['type'] };
  if (result.type === 'cache_miss') {
    result.reason = typeof value.reason === 'string' && Object.hasOwn(missReasons, value.reason)
      ? value.reason as CacheMissReason : 'other';
    result.missedTokens = tokens(value.cache_missed_tokens) ?? undefined;
    result.reusableTokens = tokens(value.comparison_reusable_tokens) ?? undefined;
  }
  return result;
}

// Bounded SSE event decoder. Oversized events are skipped for telemetry, never
// withheld from the proxy client. Handles split UTF-8, delimiters and multiline data.
export class StreamMetrics {
  private readonly decoder = new TextDecoder();
  private line = ''; private data: string[] = []; private size = 0; private discard = false; private pendingCR = false;
  firstByteMs: number | null = null; firstTokenMs: number | null = null;
  outputTokens: number | null = null; inputTokens: number | null = null; cachedTokens: number | null = null; totalTokens: number | null = null;
  private rawInput: number | null = null;
  private textStartMs?: number;
  private textEndMs?: number;
  private reasoningTokens = 0;
  // 仅多批可见文本有独立生成区间。首批含多个词元时该值是估计。
  get decodeTokensPerSec(): number | null {
    if (this.textStartMs === undefined || !this.textEndMs || this.textEndMs <= this.textStartMs || !this.outputTokens) return null;
    const tokens = this.outputTokens - this.reasoningTokens - 1;
    return tokens > 0 ? 1000 * tokens / (this.textEndMs - this.textStartMs) : null;
  }
  private cacheReadInput = 0; private cacheCreationInput = 0;
  get cacheHitRatePct() { return this.cachedTokens !== null && this.inputTokens !== null ? cacheHitRatePct(this.cachedTokens, this.inputTokens) : null; }
  text = ''; failed = false;
  hasOutput = false;
  doneMarker = false;
  actualServiceTier?: ServiceTier;
  responseId?: string;
  diagnostic?: CacheDiagnostic;
  writeTokens?: number;
  reportedModel?: string;
  rejectedOption?: NativeCacheOption;
  terminal?: 'completed' | 'incomplete' | 'failed' | 'cancelled';
  failedStatus?: number;
  // 对整轮取并集。末帧的空数组或零用量不能抹去前面已交付的输出、计费或工具调用。
  hasGeneration = false;
  unverifiedFrame = false;
  retryAt?: number;
  constructor(private readonly start: number, private readonly textLimit = 0) {}
  private time() { return Math.round(performance.now() - this.start); }
  private token(value: unknown) {
    if (typeof value !== 'string' || !value) return;
    this.hasOutput = true;
    this.firstTokenMs ??= this.time();
    if (this.text.length < this.textLimit) this.text += value.slice(0, this.textLimit - this.text.length);
  }
  private observeUsage(u: Record<string, any>) {
    this.rawInput = tokens(u.promptTokenCount ?? u.input_tokens ?? u.prompt_tokens) ?? this.rawInput;
    // Anthropic reports uncached input separately from cache reads and cache writes.
    // Its final SSE message_delta can contain only output_tokens, so keep each component.
    const read = tokens(u.cache_read_input_tokens);
    this.cacheReadInput = read ?? this.cacheReadInput;
    this.cacheCreationInput = tokens(u.cache_creation_input_tokens) ?? this.cacheCreationInput;
    if (this.rawInput !== null) this.inputTokens = this.rawInput + this.cacheReadInput + this.cacheCreationInput;
    this.cachedTokens = read ?? tokens(u.cachedContentTokenCount ?? u.input_tokens_details?.cached_tokens ?? u.prompt_tokens_details?.cached_tokens) ?? this.cachedTokens;
    this.writeTokens = tokens(u.input_tokens_details?.cache_write_tokens) ?? this.writeTokens;
    this.reasoningTokens = tokens(u.output_tokens_details?.reasoning_tokens) ?? this.reasoningTokens;
    const output = tokens(u.candidatesTokenCount ?? u.output_tokens ?? u.completion_tokens);
    if (output !== null) this.outputTokens = output + (tokens(u.thoughtsTokenCount) ?? 0);
    this.totalTokens = tokens(u.totalTokenCount ?? u.total_tokens) ?? (this.inputTokens !== null && this.outputTokens !== null ? this.inputTokens + this.outputTokens : this.totalTokens);
  }
  observe(value: unknown, event = '') {
    const v = own(value), type = v.type || event, response = own(v.response ?? v.message);
    this.hasGeneration ||= generated(v, type);
    const items = response.output ?? v.output;
    if (hasOutputItems(items) || hasOutputItemEvent(v, type) ||
      v.choices?.[0]?.delta?.tool_calls?.length || v.choices?.[0]?.message?.tool_calls?.length) this.hasOutput = true;
    if (!type || type === 'response.completed' || v.status === 'completed') {
      const data = isRecord(v.response) ? response : v;
      this.diagnostic = parseCacheDiagnostic(data.prompt_cache_diagnostics) ?? this.diagnostic;
      if (typeof data.model === 'string' && data.model.length <= 256) this.reportedModel = data.model;
      if (typeof data.id === 'string' && /^[A-Za-z0-9._:-]{1,512}$/.test(data.id)) this.responseId = data.id;
    }
    const tier = response.service_tier ?? v.service_tier;
    if ((!type || type === 'response.completed' || type === 'response.incomplete') &&
        ['default','priority','fast','auto','ultrafast','flex'].includes(tier)) this.actualServiceTier = tier;
    if (!this.terminal) {
      if (type === 'response.completed' || type === 'message_stop' || v.status === 'completed') this.terminal = 'completed';
      if (type === 'response.incomplete' || v.status === 'incomplete') this.terminal = 'incomplete';
      if (type === 'response.cancelled' || v.status === 'cancelled') this.terminal = 'cancelled';
    }
    const usage = v.usageMetadata ?? response.usageMetadata ?? response.usage ?? v.usage;
    const failure = isFailure(v, type);
    // 上游失败时可能用全零的占位统计收尾，保留此前实际报告的计数。
    if (isRecord(usage) && (!failure || nonzeroUsage(usage) ||
        !(this.inputTokens || this.outputTokens || this.totalTokens || this.cachedTokens || this.writeTokens))) {
      this.observeUsage(usage);
    }
    if (Array.isArray(v.candidates)) for (const candidate of v.candidates) {
      if (Array.isArray(candidate?.content?.parts)) for (const part of candidate.content.parts) this.token(part?.text);
    }
    if (type === 'response.output_text.delta' && typeof v.delta === 'string' && v.delta) {
      this.textEndMs = this.time();
      this.textStartMs ??= this.textEndMs;
      this.token(v.delta);
    }
    else if (type === 'response.function_call_arguments.delta' || type === 'response.reasoning_summary_text.delta') this.token(v.delta);
    else if (type === 'content_block_delta') this.token(v.delta?.text ?? v.delta?.partial_json ?? v.delta?.thinking);
    else if (Array.isArray(v.choices)) this.token(v.choices[0]?.delta?.content ?? v.choices[0]?.message?.content);
    if (failure && !this.failed) {
      if (this.terminal) this.unverifiedFrame = true;
      this.failed = true; this.terminal = 'failed';
      this.failedStatus = reportedErrorStatus(v) || 502;
      this.rejectedOption = streamCacheRejection(v);
      const delay = eventRetryAfterMs(v);
      if (delay !== undefined) this.retryAt = Math.max(this.retryAt ?? 0, Date.now() + delay);
    }
    if (this.firstTokenMs === null) {
      const output = response.output ?? v.output;
      if (Array.isArray(output)) for (const item of output) if (Array.isArray(item?.content)) for (const p of item.content) this.token(p?.text);
      if (Array.isArray(v.content)) for (const block of v.content) this.token(block?.text);
      if (typeof v.output_text === 'string' && this.firstTokenMs === null) this.token(v.output_text);
    }
  }
  private event = '';
  private prefix = '';
  private endLine() {
    if (!this.line) {
      if (this.data.length && !this.discard) {
        const data = this.data.join('\n');
        if (data.trim() === '[DONE]') {
          // 空流和只有 response.created 的流无法证明生成成功。兼容有真实文本或工具调用的旧式流。
          this.doneMarker = true;
          if (this.hasOutput) this.terminal ??= 'completed';
        }
        else if (data.trim()) {
          try {
            const obj: unknown = JSON.parse(data);
            if (isRecord(obj)) this.observe(obj, this.event);
            else this.unverifiedFrame = true;
          } catch { this.unverifiedFrame = true; }
        }
      }
      if (this.discard) {
        this.unverifiedFrame = true;
        // 超大完成帧可以省略用量解析，但仍保留事件终态。
        const kind = this.event || /^data:\s*\{\s*"type"\s*:\s*"([^"]+)"/.exec(this.prefix)?.[1];
        if (kind) this.observe({}, kind);
      }
      this.prefix = '';
      this.data = []; this.discard = false; this.size = 0; this.event = '';
    } else if (!this.discard) {
      if (this.line.startsWith('data:')) this.data.push(this.line.slice(5).replace(/^ /, ''));
      if (this.line.startsWith('event:')) this.event = this.line.slice(6).trim();
    }
    this.line = '';
  }
  private feed(s: string) {
    if (!s.length) return;
    if (this.pendingCR && s.startsWith('\n')) s = s.slice(1);
    this.pendingCR = s.endsWith('\r');
    if (!s.length) return;
    const pieces = s.split(/\r\n|\n|\r/);
    for (let i = 0; i < pieces.length; i++) {
      this.size += pieces[i].length;
      if (this.size > 256 * 1024 && !this.discard) {
        this.prefix = this.line.slice(0, 256) + pieces[i].slice(0, 256);
        this.discard = true;
      }
      if (!this.discard) this.line += pieces[i]; else if (pieces[i]) this.line = '*';
      if (i < pieces.length - 1) this.endLine();
    }
  }
  push(chunk: Uint8Array) { this.firstByteMs ??= this.time(); this.feed(this.decoder.decode(chunk, { stream: true })); }
  finish() { this.feed(this.decoder.decode()); this.endLine(); this.endLine(); }
}
