import { isRecord } from './common.js';
import { hasOutputItems } from './inferenceOutcome.js';

// 小帧直接解析。超过限额后只保留固定路径的投影；投影仅供统计，不交给重试或客户端。
const maxFrame = 256 * 1024;
type Wire = Record<string, any>;
type Frame = Wire | '[DONE]' | null | undefined;

const envelope = 'type status status_code code id model service_tier error usage usageMetadata prompt_cache_diagnostics retry_after retry_after_ms headers output output_text choices candidates delta content tool_calls function_call text audio transcript data refusal encrypted_content partial_output';
const usage = 'promptTokenCount candidatesTokenCount thoughtsTokenCount cachedContentTokenCount totalTokenCount input_tokens output_tokens prompt_tokens completion_tokens total_tokens input_tokens_details prompt_tokens_details output_tokens_details cache_read_input_tokens cache_creation_input_tokens prompt_cache_hit_tokens';
const details = 'cached_tokens cache_write_tokens reasoning_tokens';
const item = 'type role status content text summary encrypted_content refusal';
const paths = new Map(Object.entries({
  $: envelope + ' response message item part', response: envelope, message: envelope,
  error: 'type code status status_code retry_after retry_after_ms headers', headers: 'retry-after Retry-After',
  prompt_cache_diagnostics: 'type reason cache_missed_tokens comparison_reusable_tokens',
  usage, usageMetadata: usage, input_tokens_details: details, prompt_tokens_details: details, output_tokens_details: details,
  output: item, item, choices: 'delta message', delta: 'text partial_json thinking content tool_calls',
  candidates: 'content', content: 'text refusal parts', part: 'text refusal', parts: 'text refusal',
}).map(([scope, keys]) => [scope, new Set(keys.split(' '))]));
const presence = new Set('type text output_text content delta thinking partial_json refusal audio transcript data encrypted_content partial_output'.split(' '));

type Need = 'value' | 'firstKey' | 'key' | 'colon' | 'firstItem' | 'separator' | 'done';
interface Level { array: boolean; scope: string; key: string; value: Wire | unknown[] | null }

// 校验整个 JSON 的括号、分隔符、转义与标量；正文内出现的 type、usage 不是字段。
// 只在根对象完整结束后提交结果。数组最多保留一个代表项，词法缓冲与栈深均有上限。
class Projection {
  private readonly decoder = new TextDecoder('utf-8', { fatal: true });
  private readonly stack: Level[] = [];
  private root: unknown;
  private need: Need = 'value';
  private lex: 'idle' | 'string' | 'escape' | 'unicode' | 'atom' = 'idle';
  private unicode = 0;
  private token = '';
  private oversized = false;
  private invalid = false;

  private open(array: boolean) {
    if (this.stack.length >= 128) { this.invalid = true; return; }
    const parent = this.stack.at(-1);
    const scope = !parent ? '$' : parent.array ? (array ? '' : parent.scope)
      : parent.scope === 'choices' && parent.key === 'message' ? 'delta' : parent.key;
    this.stack.push({ array, scope, key: '', value: !scope ? null : array ? [] : {} });
    this.need = array ? 'firstItem' : 'firstKey';
  }

  private accept(value: unknown) {
    const parent = this.stack.at(-1);
    if (!parent) { this.root = value; this.need = 'done'; return; }
    this.need = 'separator';
    const data = parent.value;
    if (Array.isArray(data)) {
      const item = isRecord(value) ? value : {};
      if (!data.length || (parent.scope === 'output' && (!hasOutputItems(data) || item.content?.[0]?.text)) ||
          (parent.scope === 'candidates' && item.content?.parts?.[0]?.text) ||
          ((parent.scope === 'content' || parent.scope === 'parts') && item.text)) data[0] = value;
    } else if (data && parent.key) {
      data[parent.key] = value;
      parent.key = '';
    }
  }

  private endString() {
    const key = this.need === 'key' || this.need === 'firstKey';
    const parent = this.stack.at(-1);
    const text: string = this.oversized ? (!key && parent && presence.has(parent.key) ? '…' : '') : JSON.parse(this.token + '"');
    if (key && parent) {
      parent.key = paths.get(parent.scope)?.has(text) ? text : '';
      this.need = 'colon';
    } else this.accept(text);
    this.lex = 'idle';
    this.token = '';
  }

  private parse(text: string) {
    for (let i = 0; i < text.length && !this.invalid; i++) {
      const c = text[i];
      if (this.lex === 'atom') {
        if (!',]} \t\r\n'.includes(c)) {
          if (this.token.length >= 128) { this.invalid = true; return; }
          this.token += c;
          continue;
        }
        this.lex = 'idle';
        this.accept(JSON.parse(this.token));
        this.token = '';
      } else if (this.lex !== 'idle') {
        if (this.lex === 'string') {
          if (c === '"') { this.endString(); continue; }
          if (c === '\\') this.lex = 'escape';
          else if (c < ' ') { this.invalid = true; return; }
        } else if (this.lex === 'escape') {
          if (c === 'u') { this.lex = 'unicode'; this.unicode = 4; }
          else if ('"\\/bfnrt'.includes(c)) this.lex = 'string';
          else { this.invalid = true; return; }
        } else {
          if (!/[0-9a-f]/i.test(c)) { this.invalid = true; return; }
          if (--this.unicode === 0) this.lex = 'string';
        }
        if (this.token.length < 1024) this.token += c; else this.oversized = true;
        continue;
      }
      if (' \t\r\n'.includes(c)) continue;
      const value = this.need === 'value' || this.need === 'firstItem';
      if ((this.need === 'firstKey' || this.need === 'firstItem' || this.need === 'separator') && (c === '}' || c === ']')) {
        const level = this.stack.pop()!;
        if (level.array !== (c === ']')) { this.invalid = true; return; }
        this.accept(level.value);
      } else if (this.need === 'separator' && c === ',') {
        this.need = this.stack.at(-1)!.array ? 'value' : 'key';
      } else if (this.need === 'colon' && c === ':') this.need = 'value';
      else if ((this.need === 'firstKey' || this.need === 'key' || value) && c === '"') {
        this.lex = 'string'; this.token = c; this.oversized = false;
      } else if (value && (c === '{' || c === '[')) this.open(c === '[');
      else if (value && '-0123456789tfn'.includes(c)) { this.lex = 'atom'; this.token = c; }
      else this.invalid = true;
    }
  }

  push(bytes: Uint8Array) {
    try {
      for (let i = 0; i < bytes.length && !this.invalid; i += 16384) {
        this.parse(this.decoder.decode(bytes.subarray(i, i + 16384), { stream: true }));
      }
    } catch { this.invalid = true; }
  }

  finish(): Wire | null {
    try { this.parse(this.decoder.decode()); } catch { this.invalid = true; }
    return !this.invalid && this.need === 'done' && isRecord(this.root) ? this.root : null;
  }
}

export class JsonProbe {
  private small = Buffer.alloc(0);
  private size = 0;
  private large?: Projection;
  get projected() { return this.large !== undefined; }

  push(bytes: Uint8Array) {
    if (this.large) { this.large.push(bytes); return; }
    const size = this.size + bytes.length;
    if (size > maxFrame) {
      this.large = new Projection();
      this.large.push(this.small.subarray(0, this.size));
      this.small = Buffer.alloc(0);
      this.size = 0;
      this.large.push(bytes);
      return;
    }
    if (size > this.small.length) {
      const grown = Buffer.alloc(Math.min(maxFrame, Math.max(size, this.small.length * 2, 512)));
      this.small.copy(grown, 0, 0, this.size);
      this.small = grown;
    }
    this.small.set(bytes, this.size);
    this.size = size;
  }

  finish(): Frame {
    if (this.large) {
      const parser = this.large;
      this.large = undefined;
      return parser.finish();
    }
    const data = this.small.toString('utf8', 0, this.size).trim();
    this.size = 0;
    if (!data) return;
    if (data === '[DONE]') return data;
    try {
      const result: unknown = JSON.parse(data);
      if (isRecord(result)) return result;
    } catch { /* 残帧不能被 event 名字补成成功。 */ }
    return null;
  }
}

const newline = Uint8Array.of(10);

// 按字节识别 SSE 行首，不缓存整行。data 多行之间补换行，CRLF 可跨网络分块。
export class SseProbe {
  private prefix = '';
  private field: 'prefix' | 'data' | 'event' | 'ignore' = 'prefix';
  private name = '';
  private readonly data = new JsonProbe();
  private hasData = false;
  private atStart = true;
  private pendingCR = false;

  constructor(private readonly emit: (frame: Frame, name: string) => void) {}

  private add(bytes: Uint8Array, start: number, end: number) {
    while (start < end && this.field === 'prefix') {
      this.prefix += String.fromCharCode(bytes[start++]);
      if (this.atStart && this.prefix === '\xef\xbb\xbf') {
        this.prefix = ''; this.atStart = false;
      } else if (this.prefix === 'data:') {
        if (this.hasData) this.data.push(newline);
        this.field = 'data'; this.hasData = true;
      } else if (this.prefix === 'event:') {
        this.field = 'event'; this.name = '';
      } else if (this.prefix.length >= 6) this.field = 'ignore';
    }
    if (this.field === 'data' && end > start) this.data.push(bytes.subarray(start, end));
    if (this.field === 'event') {
      if (this.name.length + end - start > 256) { this.field = 'ignore'; this.name = ''; }
      else while (start < end) this.name += String.fromCharCode(bytes[start++]);
    }
  }

  private endLine() {
    this.atStart = false;
    if (this.prefix) { this.prefix = ''; this.field = 'prefix'; return; }
    if (this.hasData) this.emit(this.data.finish(), this.name.trim());
    this.name = ''; this.hasData = false;
  }

  push(bytes: Uint8Array) {
    let start = 0;
    for (let i = 0; i < bytes.length; i++) {
      const c = bytes[i];
      if (this.pendingCR) {
        this.pendingCR = false;
        if (c === 10) { start = i + 1; continue; }
      }
      if (c === 10 || c === 13) {
        this.add(bytes, start, i);
        this.endLine();
        this.pendingCR = c === 13;
        start = i + 1;
      }
    }
    this.add(bytes, start, bytes.length);
  }

  finish() { this.endLine(); this.endLine(); }
}
