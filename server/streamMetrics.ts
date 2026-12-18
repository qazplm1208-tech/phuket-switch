import type { ServiceTier } from '../shared/types.js';
import { asNumber, cacheHitRatePct, isRecord, own } from './common.js';

export function streamErrorStatus(ev: Record<string, any>): number {
  const detail = ev.error ?? ev.response?.error;
  const status = Number(ev.status ?? detail?.status ?? ev.status_code ?? detail?.status_code);
  if (Number.isInteger(status) && status >= 400 && status < 600) return status;
  switch (detail?.code ?? ev.code ?? detail?.type) {
    case 'overloaded_error': return 529;
    case 'server_error': return 502;
    case 'service_unavailable': return 503;
    case 'timeout': return 504;
    case 'rate_limit_exceeded': return 429;
    case 'previous_response_not_found': return 400;
    default: return 0;
  }
}

function tokens(value: unknown): number | null {
  const n = asNumber(value);
  return n !== null && Number.isSafeInteger(n) && n >= 0 ? n : null;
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
  actualServiceTier?: ServiceTier;
  terminal?: 'completed' | 'incomplete' | 'failed' | 'cancelled';
  failedStatus?: number;
  constructor(private readonly start: number, private readonly textLimit = 0) {}
  private time() { return Math.round(performance.now() - this.start); }
  private token(value: unknown) {
    if (typeof value !== 'string' || !value) return;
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
    this.reasoningTokens = tokens(u.output_tokens_details?.reasoning_tokens) ?? this.reasoningTokens;
    const output = tokens(u.candidatesTokenCount ?? u.output_tokens ?? u.completion_tokens);
    if (output !== null) this.outputTokens = output + (tokens(u.thoughtsTokenCount) ?? 0);
    this.totalTokens = tokens(u.totalTokenCount ?? u.total_tokens) ?? (this.inputTokens !== null && this.outputTokens !== null ? this.inputTokens + this.outputTokens : this.totalTokens);
  }
  observe(value: unknown, event = '') {
    const v = own(value), type = v.type || event, response = own(v.response ?? v.message);
    const tier = response.service_tier ?? v.service_tier;
    if ((!type || type === 'response.completed' || type === 'response.incomplete') &&
        ['default','priority','fast','auto','ultrafast','flex'].includes(tier)) this.actualServiceTier = tier;
    if (type === 'response.completed' || type === 'message_stop' || v.status === 'completed') this.terminal = 'completed';
    if (type === 'response.incomplete' || v.status === 'incomplete') this.terminal = 'incomplete';
    if (type === 'response.cancelled' || v.status === 'cancelled') this.terminal = 'cancelled';
    const usage = v.usageMetadata ?? response.usageMetadata ?? response.usage ?? v.usage;
    if (isRecord(usage)) this.observeUsage(usage);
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
    if (type === 'response.failed' || type === 'error' || response.status === 'failed' || v.status === 'failed' || isRecord(v.error)) {
      this.failed = true; this.terminal = 'failed';
      this.failedStatus = streamErrorStatus(v) || 502;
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
        if (data.trim() === '[DONE]') this.terminal ??= 'completed';
        else try { const obj: unknown = JSON.parse(data); if (isRecord(obj)) this.observe(obj, this.event); } catch { /* heartbeat / [DONE] */ }
      }
      if (this.discard) {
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
