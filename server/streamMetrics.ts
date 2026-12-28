import type { CacheDiagnostic, CacheMissReason, NativeCacheOption, ServiceTier } from '../shared/types.js';
import { cacheOutcomes, missReasons } from '../shared/nativeCache.js';
import { eventRetryAfterMs, generated, hasOutputItems, hasOutputItemEvent, hasResult, isFailure, nonzeroUsage, reportedErrorStatus, streamErrorStatus } from './inferenceOutcome.js';
import { cacheHitRatePct, isRecord, own } from './common.js';
import { InputUsage, tokens } from './protocolJson.js';
import { SseProbe } from './protocolStream.js';

export { streamErrorStatus } from './inferenceOutcome.js';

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

// 采集仅消费旁路解码结果，不影响原始字节的交付。
export class StreamMetrics {
  firstByteMs: number | null = null; firstTokenMs: number | null = null;
  private readonly counts = new InputUsage();
  get inputTokens() { return this.counts.input; }
  get outputTokens() { return this.counts.output; }
  get totalTokens() { return this.counts.total; }
  get cachedTokens() { return this.counts.cached; }
  get writeTokens() { return this.counts.written; }
  private textStartMs?: number;
  private textEndMs?: number;
  private reasoningTokens = 0;
  // 仅多批可见文本有独立生成区间。首批含多个词元时该值是估计。
  get decodeTokensPerSec(): number | null {
    if (this.textStartMs === undefined || !this.textEndMs || this.textEndMs <= this.textStartMs || !this.outputTokens) return null;
    const tokens = this.outputTokens - this.reasoningTokens - 1;
    return tokens > 0 ? 1000 * tokens / (this.textEndMs - this.textStartMs) : null;
  }

  get cacheHitRatePct() {
    return this.cachedTokens !== null && this.inputTokens !== null && this.inputTokens > 0 && this.cachedTokens <= this.inputTokens
      ? cacheHitRatePct(this.cachedTokens, this.inputTokens) : null;
  }
  text = ''; failed = false;
  hasOutput = false;
  doneMarker = false;
  actualServiceTier?: ServiceTier;
  responseId?: string;
  diagnostic?: CacheDiagnostic;
  reportedModel?: string;
  rejectedOption?: NativeCacheOption;
  terminal?: 'completed' | 'incomplete' | 'failed' | 'cancelled';
  failedStatus?: number;
  // 对整轮取并集。末帧的空数组或零用量不能抹去前面已交付的输出、计费或工具调用。
  hasGeneration = false;
  unverifiedFrame = false;
  private snapshot?: 'unknown' | 'implicit' | 'tool';
  retryAt?: number;
  constructor(private readonly start: number, private readonly textLimit = 0) {}
  // 只供缓存基线判断。WS 回退会为 JSON 快照合成结束事件，不能用那个事件证明上游已完成。
  noteSnapshot(v: Record<string, any>) {
    if (v.type === 'response.completed' || v.status === 'completed') this.snapshot = undefined;
    else if (v.type != null || v.status != null || v.response != null) this.snapshot = 'unknown';
    else this.snapshot = Array.isArray(v.output) && v.output.some((item: unknown) =>
      isRecord(item) && typeof item.type === 'string' && item.type.endsWith('_call')) ? 'tool' : 'implicit';
  }
  get cacheComplete() {
    if (this.failed || this.unverifiedFrame || (this.terminal && this.terminal !== 'completed')) return false;
    if (!this.snapshot) return this.terminal === 'completed';
    // 兼容省略状态的完整非流快照。只用实际可见输出、工具调用或识别到的非零用量，不拿重试保护的宽泛证据推断成功。
    return this.snapshot === 'tool' || (this.snapshot === 'implicit' && (this.firstTokenMs !== null ||
      !!(this.inputTokens || this.outputTokens || this.totalTokens || this.cachedTokens || this.writeTokens)));
  }
  private time() { return Math.round(performance.now() - this.start); }
  private token(value: unknown) {
    if (typeof value !== 'string' || !value) return;
    this.hasOutput = true;
    this.firstTokenMs ??= this.time();
    if (this.text.length < this.textLimit) this.text += value.slice(0, this.textLimit - this.text.length);
  }
  private observeUsage(u: Record<string, any>) {
    this.counts.observe(u);
    this.reasoningTokens = tokens(u.output_tokens_details?.reasoning_tokens) ?? this.reasoningTokens;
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
    if (type === 'response.completed' && ((v.status != null && v.status !== 'completed') ||
        (response.status != null && response.status !== 'completed'))) this.snapshot = 'unknown';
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
      if (this.firstTokenMs === null) this.token(response.output_text ?? v.output_text);
    }
  }
  private readonly events = new SseProbe((frame, event) => {
    if (frame === '[DONE]') {
      this.doneMarker = true;
      // 空流、只有创建事件或夹有残帧时，不能凭结束标记推断成功。
      if (this.hasOutput && !this.unverifiedFrame) this.terminal ??= 'completed';
    } else if (frame === null) this.unverifiedFrame = true;
    else if (frame) {
      // 仅有进行中快照再收到 [DONE]，说明传输结束，不证明后台任务已完成。后续真实内容仍按旧流兼容。
      if (!this.terminal) {
        const type = frame.type || event, status = frame.status ?? frame.response?.status;
        this.snapshot = type === 'response.created' || type === 'response.in_progress' || type === 'response.queued' ||
          (status != null && status !== 'completed') ? 'unknown' : undefined;
      }
      this.observe(frame, event);
    }
  });
  push(chunk: Uint8Array) { this.firstByteMs ??= this.time(); this.events.push(chunk); }
  finish() { this.events.finish(); }
}
