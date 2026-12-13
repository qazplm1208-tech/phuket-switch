import { once } from 'node:events';
import type { ServerResponse } from 'node:http';
import { elapsed, isRecord, upstreamError } from './common.js';
import type { StreamMetrics } from './streamMetrics.js';

export type Wire = Record<string, any>;
export type StreamBody = NonNullable<Response['body']>;
export interface StreamOptions { metrics: StreamMetrics; start: number; signal?: AbortSignal; onChunk?: () => void }

// Decode by line, not by network chunk. Bound a single unfinished event, not the stream.
export async function* sseFrames(body: StreamBody, maxEventBytes = 16 * 1024 * 1024, onChunk?: () => void): AsyncGenerator<Wire> {
  const reader = body.getReader(), decoder = new TextDecoder();
  let pieces: string[] = [], data: string[] = [], event = '', size = 0, cr = false, eof = false;
  function* line(value: string) {
    if (!value) {
      if (data.length) {
        const raw = data.join('\n');
        if (raw.trim() !== '[DONE]') {
          const parsed: unknown = JSON.parse(raw);
          if (!isRecord(parsed)) throw upstreamError();
          yield { ...parsed, type: parsed.type || event };
        }
      }
      data = []; event = ''; size = 0;
    } else if (value.startsWith('data:')) data.push(value.slice(5).replace(/^ /, ''));
    else if (value.startsWith('event:')) event = value.slice(6).trim();
  }
  try {
    for (;;) {
      const { value, done } = await reader.read(); eof = done;
      if (!done) onChunk?.();
      let text = decoder.decode(value, { stream: !done });
      if (text) {
        if (cr && text[0] === '\n') text = text.slice(1);
        cr = text.endsWith('\r');
        const lines = text.split(/\r\n|\r|\n/);
        for (const [i, part] of lines.entries()) {
          size += part.length + 1;
          if (size > maxEventBytes) throw upstreamError();
          if (part) pieces.push(part);
          if (i < lines.length - 1) { yield* line(pieces.join('')); pieces = []; }
        }
      }
      if (done) { if (pieces.length) yield* line(pieces.join('')); yield* line(''); return; }
    }
  } finally {
    if (!eof) await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

const terminal = new Set(['message_stop', 'response.completed', 'response.incomplete', 'response.failed', 'error']);
export async function translateSse(body: StreamBody, res: ServerResponse, convert: (v: Wire) => Wire[], failure: () => Wire[], { metrics, start, signal, onChunk }: StreamOptions) {
  const write = async (v: Wire) => {
    if (res.destroyed || signal?.aborted) throw upstreamError();
    if (!res.write(`event: ${v.type}\ndata: ${JSON.stringify(v)}\n\n`)) await once(res, 'drain', { signal });
  };
  res.setHeader('Content-Type', 'text/event-stream; charset=utf-8');
  res.setHeader('X-Accel-Buffering', 'no');
  res.flushHeaders();
  try {
    for await (const v of sseFrames(body, undefined, onChunk)) {
      metrics.firstByteMs ??= elapsed(start);
      metrics.observe(v);
      for (const out of convert(v)) {
        await write(out);
        if (terminal.has(out.type)) { res.end(); return; }
      }
    }
    throw upstreamError(); // EOF is not a successful message_stop / response.completed.
  } catch (e) {
    metrics.failed = true;
    if (res.destroyed || signal?.aborted) throw e;
    for (const out of failure()) await write(out);
    res.end();
  }
}
