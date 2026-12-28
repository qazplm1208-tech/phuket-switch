import { createHash, randomUUID } from 'node:crypto';
import type { GptFastConfig, Provider } from '../shared/types.js';
import { bad, isRecord, upstreamError } from './common.js';
import { rewriteResponses } from './fastMode.js';
import type { Wire } from './translatedSse.js';

const EPHEMERAL_CACHE = { type: 'ephemeral' } as const;

function firstUserText(items: unknown): string {
  for (const m of records(items)) {
    if (m.role !== 'user') continue;
    const t = text(m.content).trim();
    if (t) return t.slice(0, 1024);
  }
  return typeof items === 'string' ? items.trim().slice(0, 1024) : '';
}

/** Deterministic conversation key derived from static system + first user prefix when no session header exists. */
export function deriveConversationCacheKey(systemText: string, messagesOrInput: unknown): string | undefined {
  const sys = systemText.trim().slice(0, 2048);
  const first = firstUserText(messagesOrInput);
  if (!sys && !first) return undefined;
  return `ps_${createHash('sha256').update(sys).update('\0').update(first).digest('hex').slice(0, 32)}`;
}

function extractClaudeSessionId(body: Wire, headerSessionId?: string): string | undefined {
  const fromHeader = typeof headerSessionId === 'string' ? headerSessionId.trim() : '';
  if (fromHeader) return fromHeader;
  const userId = isRecord(body.metadata) && typeof body.metadata.user_id === 'string' ? body.metadata.user_id.trim() : '';
  if (userId) {
    const match = /(?:^|_)session_([A-Za-z0-9-]{8,128})$/i.exec(userId);
    if (match) return match[1];
    return userId.length <= 128 ? userId : `ps_${createHash('sha256').update(userId).digest('hex').slice(0, 32)}`;
  }
  return deriveConversationCacheKey(text(body.system), body.messages);
}

export const records = (v: unknown): Wire[] => Array.isArray(v) ? v.filter(isRecord) : [];
const text = (v: unknown): string => typeof v === 'string' ? v : records(v).map(b => b.text).filter(s => typeof s === 'string').join('\n');
const blocks = (v: unknown) => typeof v === 'string' ? [{ type: 'text', text: v }] : records(v);
const objectSchema = () => ({ type: 'object', properties: {} });
const toolOutput = (v: unknown): string => typeof v === 'string' ? v : Array.isArray(v) && v.every(b => b?.type === 'text') ? text(v) : JSON.stringify(v ?? '');
export const wireId = (prefix: string, id?: string) => id?.startsWith(prefix + '_') ? id : `${prefix}_${id || randomUUID()}`;
function toolInput(v: unknown, fromClient = false): Wire {
  try {
    const input: unknown = typeof v === 'string' ? JSON.parse(v || '{}') : v ?? {};
    if (isRecord(input)) return input;
  } catch { /* never include tool arguments in error messages or logs */ }
  throw fromClient ? bad('Expected a JSON object for function arguments.') : upstreamError();
}
function sampling(body: Wire) {
  return { ...(body.temperature != null && { temperature: body.temperature }), ...(body.top_p != null && { top_p: body.top_p }), stream: Boolean(body.stream) };
}
function imageUrl(source?: Wire) {
  if (source?.type === 'base64') return `data:${source.media_type};base64,${source.data}`;
  if (source?.type === 'url') return source.url;
}
function messageBlocks(content: unknown): Wire[] {
  const result: Wire[] = [];
  for (const b of blocks(content)) {
    if (['text', 'input_text', 'output_text'].includes(b.type) && b.text) result.push({ type: 'text', text: b.text });
    if (b.type === 'input_image' && typeof b.image_url === 'string') {
      const match = /^data:([^;,]+);base64,/i.exec(b.image_url);
      const source = match ? { type: 'base64', media_type: match[1], data: b.image_url.slice(match[0].length) } : { type: 'url', url: b.image_url };
      result.push({ type: 'image', source });
    }
  }
  return result;
}

export function anthropicToResponsesRequest(body: Wire, targetModel: string, provider: Provider, fastConfig: GptFastConfig, headerSessionId?: string): Wire {
  const input: Wire[] = [];
  for (const m of records(body.messages)) {
    const assistant = m.role === 'assistant';
    if (!assistant && m.role !== 'user') continue;
    let content: Wire[] = [];
    const flush = () => { if (content.length) input.push({ type: 'message', role: m.role, content }); content = []; };
    for (const b of blocks(m.content)) {
      if (b.type === 'text') content.push({ type: assistant ? 'output_text' : 'input_text', text: b.text });
      else if (!assistant && b.type === 'image') {
        const url = imageUrl(b.source); if (url) content.push({ type: 'input_image', image_url: url });
      } else if (!assistant && b.type === 'tool_result') {
        flush(); input.push({ type: 'function_call_output', call_id: b.tool_use_id, output: toolOutput(b.content) });
      } else if (assistant && b.type === 'tool_use') {
        flush(); input.push({ type: 'function_call', call_id: b.id, name: b.name, arguments: JSON.stringify(b.input ?? {}) });
      }
    }
    flush();
  }
  const choice = typeof body.tool_choice === 'string' ? { type: body.tool_choice } : body.tool_choice;
  const tools = records(body.tools).filter(t => typeof t.name === 'string' && t.input_schema).map(t => ({
    type: 'function', name: t.name, description: t.description, parameters: t.input_schema,
  }));
  const out: Wire = { model: targetModel, input, ...sampling(body), store: false };
  const cacheKey = extractClaudeSessionId(body, headerSessionId);
  if (cacheKey) out.prompt_cache_key = cacheKey;
  if (body.system != null) out.instructions = text(body.system);
  if (body.max_tokens != null) out.max_output_tokens = body.max_tokens;
  if (tools.length) out.tools = tools;
  if (choice?.type === 'tool') out.tool_choice = { type: 'function', name: choice.name };
  else if (choice?.type === 'any') out.tool_choice = 'required';
  else if (choice?.type === 'auto' || choice?.type === 'none') out.tool_choice = choice.type;
  if (typeof choice?.disable_parallel_tool_use === 'boolean') out.parallel_tool_calls = !choice.disable_parallel_tool_use;
  return rewriteResponses(out, fastConfig, provider);
}

export function responsesToAnthropicRequest(body: Wire, targetModel: string, headerSessionId?: string): Wire {
  const system = [text(body.instructions)].filter(Boolean), messages: { role: string; content: Wire[] }[] = [];
  const add = (role: string, content: Wire[]) => {
    if (!content.length) return;
    if (messages.at(-1)?.role !== role) messages.push({ role, content: [] });
    messages.at(-1)!.content.push(...content);
  };
  if (typeof body.input === 'string') add('user', messageBlocks(body.input));
  for (const m of records(body.input)) {
    if (m.role === 'developer' || m.role === 'system') { const s = text(m.content); if (s) system.push(s); }
    else if (m.type === 'function_call') add('assistant', [{ type: 'tool_use', id: m.call_id, name: m.name, input: toolInput(m.arguments, true) }]);
    else if (m.type === 'function_call_output') {
      const rich = Array.isArray(m.output) && messageBlocks(m.output);
      add('user', [{ type: 'tool_result', tool_use_id: m.call_id, content: rich && rich.length ? rich : toolOutput(m.output) }]);
    } else if (m.role === 'assistant' || m.role === 'user') add(m.role, messageBlocks(m.content));
    // OpenAI reasoning items cannot be replayed as signed Anthropic thinking blocks.
  }
  // Messages requires tool results first in the merged user turn.
  for (const m of messages) if (m.role === 'user') m.content.sort((a, b) => Number(b.type === 'tool_result') - Number(a.type === 'tool_result'));
  // Place a rolling ephemeral cache breakpoint on the final content block so subsequent turns hit the cached prefix.
  const lastTurn = messages.at(-1);
  if (lastTurn && lastTurn.content.length) {
    lastTurn.content[lastTurn.content.length - 1] = { ...lastTurn.content[lastTurn.content.length - 1], cache_control: { ...EPHEMERAL_CACHE } };
  }
  const out: Wire = { model: targetModel, messages, max_tokens: body.max_output_tokens ?? 8192, ...sampling(body) };
  if (system.length) out.system = [{ type: 'text', text: system.join('\n\n'), cache_control: { ...EPHEMERAL_CACHE } }];
  const sessionKey = (typeof body.prompt_cache_key === 'string' && body.prompt_cache_key.trim()) || (typeof headerSessionId === 'string' && headerSessionId.trim()) || '';
  if (sessionKey) out.metadata = { user_id: sessionKey };
  const tools: Wire[] = records(body.tools).filter(t => t.type === 'function' && t.name).map(t => ({ name: t.name, description: t.description, input_schema: t.parameters ?? objectSchema() }));
  if (tools.length) {
    tools[tools.length - 1] = { ...tools[tools.length - 1], cache_control: { ...EPHEMERAL_CACHE } };
    out.tools = tools;
    const c = body.tool_choice;
    if (c === 'auto' || c === 'none') out.tool_choice = { type: c };
    else if (c === 'required') out.tool_choice = { type: 'any' };
    else if (c?.type === 'function' && tools.some(t => t.name === c.name)) out.tool_choice = { type: 'tool', name: c.name };
    if (body.parallel_tool_calls === false && out.tool_choice?.type !== 'none') out.tool_choice = { type: 'auto', ...out.tool_choice, disable_parallel_tool_use: true };
  }
  return out;
}

export function tokens(value: unknown): number | null {
  if (typeof value === 'string' && /^\+?\d+$/.test(value.trim())) value = Number(value);
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0 ? value : null;
}

function includedRead(u: Wire) {
  return tokens(u.cachedContentTokenCount) ?? tokens(u.input_tokens_details?.cached_tokens) ??
    tokens(u.prompt_tokens_details?.cached_tokens) ?? tokens(u.prompt_cache_hit_tokens);
}

// Messages 的裸输入不含读写；双格式网关的 Responses / Chat 明细已包含在输入里。
// 计数可能分散在首帧和末帧，不能因为只更新了输出而丢失前面读到的用量。
export class InputUsage {
  private raw: number | null = null;
  private read: number | null = null;
  private included: number | null = null;
  private creation: number | null = null;
  private baseOutput: number | null = null;
  private thoughts: number | null = null;
  private reportedTotal: number | null = null;
  private totalPending = false;
  private detailed = false;
  private confirmed = false;
  input: number | null = null;
  cached: number | null = null;
  output: number | null = null;
  total: number | null = null;
  written?: number;
  get rawInput() { return this.raw; }
  get includedTokens() { return this.detailed || this.confirmed || this.cached === 0 ? this.cached : null; }

  observe(u?: Wire) {
    if (!isRecord(u)) return;
    const raw = tokens(u.promptTokenCount) ?? tokens(u.input_tokens) ?? tokens(u.prompt_tokens) ?? this.raw;
    const base = tokens(u.candidatesTokenCount) ?? tokens(u.output_tokens) ?? tokens(u.completion_tokens) ?? this.baseOutput;
    const thoughts = tokens(u.thoughtsTokenCount) ?? this.thoughts;
    const total = tokens(u.totalTokenCount) ?? tokens(u.total_tokens);
    const wasClosed = this.input !== null && this.output !== null && this.reportedTotal === this.input + this.output;
    const changedInput = this.raw !== null && raw !== this.raw;
    const revised = changedInput || (this.baseOutput !== null && this.baseOutput !== base) ||
      (this.thoughts !== null && this.thoughts !== thoughts);
    this.raw = raw;
    this.baseOutput = base;
    this.thoughts = thoughts;
    this.reportedTotal = total ?? this.reportedTotal;
    // Gemini 两个分量可能跨帧，各自使用最新快照。只有思考量时，必须和已报总量完全对上。
    this.output = base !== null ? tokens(base + (thoughts ?? 0)) :
      raw !== null && thoughts !== null && this.reportedTotal === raw + thoughts ? thoughts : null;
    this.included = includedRead(u) ?? this.included;
    this.read = tokens(u.cache_read_input_tokens) ?? this.read;
    this.creation = tokens(u.cache_creation_input_tokens) ?? this.creation;
    // 只用上游明确给出的总量核对，不能让本地推算的总量证明自己。没有读取但有写入时也适用。
    const exact = raw !== null && this.output !== null && this.reportedTotal === raw + this.output;
    if (total !== null || exact) {
      this.totalPending = false;
    } else if (this.reportedTotal !== null) {
      // 占位零会逐个补齐。尚未闭合的总量只作待核对证据，不用来覆盖当前计数。
      // 下界已经超过它，或已闭合的快照被修订时，旧证据彻底失效。
      const exceeded = (raw ?? 0) + (base ?? 0) + (thoughts ?? 0) > this.reportedTotal;
      if (exceeded || (wasClosed && revised)) {
        this.reportedTotal = null;
        this.totalPending = false;
      } else if (revised) this.totalPending = true;
    }
    if (changedInput || total !== null) this.confirmed = false;
    this.confirmed ||= exact && ((this.read ?? 0) > 0 || (this.creation ?? 0) > 0);
    this.detailed ||= this.included !== null || isRecord(u.input_tokens_details) || isRecord(u.prompt_tokens_details) ||
      tokens(u.promptTokenCount) !== null || tokens(u.prompt_tokens) !== null;
    if (raw !== null) this.input = this.detailed || this.confirmed ? raw : tokens(raw + (this.read ?? 0) + (this.creation ?? 0));
    const read = this.included ?? this.read;
    this.cached = read !== null && this.input !== null && read > this.input ? null : read;
    this.written = tokens(u.input_tokens_details?.cache_write_tokens) ?? tokens(u.cache_creation_input_tokens) ?? this.written;
    const current = this.totalPending ? null : this.reportedTotal;
    this.total = current ?? (this.input !== null && this.output !== null ? tokens(this.input + this.output) : null);
  }
}

function usageCounts(usage?: Wire | InputUsage) {
  if (usage instanceof InputUsage) return usage;
  const counts = new InputUsage();
  counts.observe(usage);
  return counts;
}

export function messageUsage(usage?: Wire | InputUsage, requireInput = false) {
  const counts = usageCounts(usage), input = counts.rawInput, output = counts.output;
  // 只更新输出的 message_delta 不应拿占位零覆盖 message_start 中的输入。
  if (!requireInput && input === null && output !== null) return { output_tokens: output };
  const read = counts.includedTokens, output_tokens = output ?? 0;
  // 只在总输入和读缓存同时有效时拆分；否则保留总输入，不猜命中量。
  if (input !== null && read !== null && read <= input) {
    return { input_tokens: input - read, cache_read_input_tokens: read, output_tokens };
  }
  return { input_tokens: input ?? 0, output_tokens };
}
export const stopReason = (hasTool: boolean, status: string) => hasTool ? 'tool_use' : status === 'incomplete' ? 'max_tokens' : 'end_turn';
export function responsesToAnthropicResponse(r: Wire, model: string): Wire {
  if (r.status === 'failed' || (!Array.isArray(r.output) && typeof r.output_text !== 'string')) throw upstreamError();
  const content: Wire[] = [];
  for (const item of records(r.output)) {
    if (item.type === 'message') for (const b of records(item.content)) {
      if (b.type === 'output_text' || b.type === 'refusal') content.push({ type: 'text', text: b.text ?? b.refusal });
    }
    if (item.type === 'output_text') content.push({ type: 'text', text: item.text });
    if (item.type === 'function_call') content.push({ type: 'tool_use', id: item.call_id ?? item.id, name: item.name, input: toolInput(item.arguments) });
    if (item.type === 'reasoning') for (const b of records(item.summary)) content.push({ type: 'thinking', thinking: b.text, signature: '' });
  }
  if (!content.length && r.output_text) content.push({ type: 'text', text: r.output_text });
  return { id: wireId('msg', r.id), type: 'message', role: 'assistant', model, content, stop_reason: stopReason(content.some(b => b.type === 'tool_use'), r.status), stop_sequence: null, usage: messageUsage(r.usage, true) };
}
export function responseUsage(usage: Wire | InputUsage) {
  const counts = usageCounts(usage);
  const input = counts.input ?? 0, output = counts.output ?? 0;
  const details = counts.cached !== null && counts.cached <= input ? { cached_tokens: counts.cached } : {};
  return { input_tokens: input, input_tokens_details: details, output_tokens: output, output_tokens_details: { reasoning_tokens: 0 }, total_tokens: counts.total ?? input + output };
}
export const outputText = (t: string) => ({ type: 'output_text', text: t, annotations: [] });
export const summaryText = (t: string) => ({ type: 'summary_text', text: t });
export function responseShell(model: string, id?: string): Wire {
  return { id: wireId('resp', id), object: 'response', created_at: Math.floor(Date.now() / 1000), status: 'in_progress', model, error: null, incomplete_details: null, output: [], output_text: '', usage: null };
}
export function responseItem(block: Wire, id: string): Wire | undefined {
  if (block.type === 'text') return { id: wireId('msg', id), type: 'message', role: 'assistant', status: 'completed', content: [outputText(block.text)] };
  if (block.type === 'thinking') return { id: wireId('rs', id), type: 'reasoning', summary: [summaryText(block.thinking)] };
  if (block.type === 'tool_use') return { id: wireId('fc', id), type: 'function_call', status: 'completed', call_id: block.id, name: block.name, arguments: JSON.stringify(block.input ?? {}) };
}
export function finishResponse(shell: Wire, output: Wire[], usage: Wire | InputUsage, reason: string): Wire {
  const incomplete = reason === 'max_tokens' || reason === 'model_context_window_exceeded';
  return { ...shell, status: incomplete ? 'incomplete' : 'completed', incomplete_details: incomplete ? { reason: 'max_output_tokens' } : null, output, output_text: output.flatMap(i => records(i.content).map(b => b.text)).join(''), usage: responseUsage(usage) };
}
export function anthropicToResponsesResponse(msg: Wire, model: string): Wire {
  if (!Array.isArray(msg.content)) throw upstreamError();
  const shell = responseShell(model, msg.id), output = records(msg.content).flatMap((b, i) => responseItem(b, `${shell.id}_${i}`) ?? []);
  return finishResponse(shell, output, msg.usage ?? {}, msg.stop_reason);
}
