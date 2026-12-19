import { isUtf8 } from 'node:buffer';
import { createHash, randomBytes } from 'node:crypto';
import http, { type IncomingMessage } from 'node:http';
import type { Socket } from 'node:net';
import { dialUpstreamSocket } from './upstreamTransport.js';

const GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11';
export const MAX_WS_MESSAGE = 128 * 1024 * 1024;
const acceptKey = (key: string) => createHash('sha1').update(key + GUID).digest('base64');
const hasToken = (value: string | undefined, expected: string) => value?.toLowerCase().split(',').some(s => s.trim() === expected);
const validCode = (n: number) => Number.isInteger(n) && ((n >= 1000 && n <= 1014 && ![1004, 1005, 1006].includes(n)) || (n >= 3000 && n <= 4999));
type Message = string | Buffer;
type Frame = { fin: boolean; op: number; len: number; ready: boolean; mask?: Buffer };

function encode(op: number, payload: Buffer, masked: boolean) {
  const n = payload.length, ext = n < 126 ? 0 : n <= 65535 ? 2 : 8;
  const offset = 2 + ext + (masked ? 4 : 0), frame = Buffer.allocUnsafe(offset + n);
  frame[0] = 0x80 | op; frame[1] = (masked ? 0x80 : 0) | (ext === 2 ? 126 : ext === 8 ? 127 : n);
  if (ext === 2) frame.writeUInt16BE(n, 2);
  if (ext === 8) frame.writeBigUInt64BE(BigInt(n), 2);
  if (masked) {
    const mask = randomBytes(4); mask.copy(frame, 2 + ext);
    for (let i = 0; i < n; i++) frame[offset + i] = payload[i] ^ mask[i % 4];
  } else payload.copy(frame, offset);
  return frame;
}
function closePayload(code: number, reason: string) {
  if (!validCode(code) || Buffer.byteLength(reason) > 123) throw new RangeError('Invalid WebSocket close code or reason');
  const b = Buffer.alloc(2 + Buffer.byteLength(reason)); b.writeUInt16BE(code); b.write(reason, 2); return b;
}

/** One message reader, any number of writers. Control frames are serviced even between turns. */
export class WebSocketConnection implements AsyncIterable<Message> {
  readonly closed: Promise<void>;
  // 不保存上游自由文本，只识别明确的接单前拒绝。
  noAvailableAccount = false;
  peerCloseCode?: number;
  private closing = false;
  private ended = false;
  private stopReading = false;
  private frame?: Frame;
  private fragments: Buffer[] = [];
  private kind = 0;
  private length = 0;
  private queue: Message[] = [];
  private queuedBytes = 0;
  private wake?: (message: Message | null) => void;
  constructor(
    private readonly socket: Socket,
    private readonly client: boolean,
    head: Buffer,
    private readonly limit = MAX_WS_MESSAGE,
    readonly responseHeaders: http.IncomingHttpHeaders = {},
  ) {
    socket.setNoDelay(true); socket.pause();
    if (head.length) socket.unshift(head);
    this.closed = new Promise(resolve => socket.once('close', () => {
      this.ended = true; this.wake?.(null); this.wake = undefined; this.fragments = []; resolve();
    }));
    socket.on('error', () => socket.destroy());
    socket.once('end', () => socket.end());
    socket.on('readable', () => this.pump());
    this.pump();
  }
  get isOpen() { return !this.closing && !this.socket.destroyed && !this.socket.readableEnded; }
  private write(op: number, payload: Buffer) {
    return new Promise<void>((resolve, reject) => {
      if (!this.socket.writable) throw new Error('WebSocket closed');
      this.socket.write(encode(op, payload, this.client), err => err ? reject(err) : resolve());
    });
  }
  async sendText(text: string) {
    if (!this.isOpen) throw new Error('WebSocket closed');
    if (Buffer.byteLength(text) > this.limit) throw new RangeError('WebSocket message too large');
    await this.write(1, Buffer.from(text)); // write callback also waits for a backpressured socket
  }
  async ping(payload = Buffer.alloc(0)) {
    if (!this.isOpen || payload.length > 125) throw new Error('Invalid WebSocket ping');
    await this.write(9, payload);
  }
  terminate() { this.socket.destroy(); }
  private beginClose(payload: Buffer) {
    if (this.closing || this.socket.destroyed) return;
    this.closing = true;
    void this.write(8, payload).catch(() => this.terminate());
    const timer = setTimeout(() => this.terminate(), 750).unref();
    void this.closed.then(() => clearTimeout(timer));
  }
  close(code = 1000, reason = '') { this.beginClose(closePayload(code, reason)); return this.closed; }
  private fail(code: number) { this.stopReading = true; this.beginClose(closePayload(code, '')); }
  private deliver(message: Message) {
    if (this.wake) { const wake = this.wake; this.wake = undefined; wake(message); }
    else { this.queuedBytes += Buffer.byteLength(message); this.queue.push(message); }
  }
  private consume({ op, fin, mask }: Frame, data: Buffer) {
    if (mask) for (let i = 0; i < data.length; i++) data[i] ^= mask[i % 4];
    if (op === 8) {
      if (data.length === 1 || (data.length >= 2 && !validCode(data.readUInt16BE()))) return this.fail(1002);
      if (data.length > 2 && !isUtf8(data.subarray(2))) return this.fail(1007);
      if (data.length >= 2) this.peerCloseCode = data.readUInt16BE();
      this.noAvailableAccount = data.length > 2 && data.readUInt16BE() === 1013 &&
        data.subarray(2).toString('utf8').trim().toLowerCase() === 'no available account';
      this.stopReading = true; this.beginClose(data); this.socket.end(); return;
    }
    if (op === 9) { if (!this.closing) void this.write(10, data).catch(() => this.terminate()); return; }
    if (op === 10 || this.closing) return;
    if (op) this.kind = op;
    this.length += data.length;
    if (data.length) this.fragments.push(data);
    if (!fin) {
      // Bound metadata too (a fragmented message can contain tiny or empty pieces).
      if (this.fragments.length > 65536) this.fail(1009);
      return;
    }
    const message = this.fragments.length > 1 ? Buffer.concat(this.fragments, this.length) : this.fragments[0] ?? Buffer.alloc(0);
    const text = this.kind === 1; this.kind = this.length = 0; this.fragments = [];
    if (text && !isUtf8(message)) return this.fail(1007);
    this.deliver(text ? message.toString('utf8') : message);
  }
  private pump() {
    // read(n) leaves partial headers/payloads in Node's stream buffer. No quadratic concat on short TCP reads.
    while (!this.stopReading && this.queue.length < 128 && this.queuedBytes < this.limit && !this.socket.destroyed) {
      if (!this.frame) {
        const h: Buffer | null = this.socket.read(2); if (!h) return;
        const fin = !!(h[0] & 0x80), op = h[0] & 15, len = h[1] & 127;
        if (h.length !== 2 || h[0] & 0x70 || !!(h[1] & 0x80) === this.client || ![0,1,2,8,9,10].includes(op)
          || (op >= 8 ? !fin || len > 125 : !this.closing && (op === 0) !== !!this.kind)) return this.fail(1002);
        this.frame = { fin, op, len, ready: false };
      }
      const f = this.frame;
      if (!f.ready) {
        const ext = f.len === 126 ? 2 : f.len === 127 ? 8 : 0, n = ext + (this.client ? 0 : 4);
        const h: Buffer | null = n ? this.socket.read(n) : Buffer.alloc(0); if (!h) return;
        if (h.length !== n || (ext === 8 && h[0] & 128)) return this.fail(1002);
        if (ext) {
          f.len = ext === 2 ? h.readUInt16BE() : Number(h.readBigUInt64BE());
          if (f.len < (ext === 2 ? 126 : 65536)) return this.fail(1002);
        }
        if (f.op < 8 && f.len + this.length > this.limit) return this.fail(1009);
        if (!this.client) f.mask = h.subarray(ext);
        f.ready = true;
      }
      const payload: Buffer | null = f.len ? this.socket.read(f.len) : Buffer.alloc(0); if (!payload) return;
      if (payload.length !== f.len) return this.fail(1002);
      this.frame = undefined; this.consume(f, payload);
    }
  }
  async readMessage(): Promise<Message | null> {
    if (this.queue.length) {
      const message = this.queue.shift()!; this.queuedBytes -= Buffer.byteLength(message); this.pump(); return message;
    }
    if (this.ended) return null;
    if (this.wake) throw new Error('WebSocket already has a message reader');
    return new Promise(resolve => { this.wake = resolve; });
  }
  async *[Symbol.asyncIterator]() {
    for (;;) { const message = await this.readMessage(); if (message === null) return; yield message; }
  }
}

export class WsHandshakeError extends Error {
  constructor(readonly status: number, readonly headers: http.IncomingHttpHeaders, readonly body: string) {
    super(`WebSocket upgrade failed (HTTP ${status})`); // headers/body may contain secrets; never put them in the message
  }
}
export function rejectUpgrade(socket: Socket, status: number, versionHint = false) {
  socket.on('error', () => socket.destroy());
  socket.end(`HTTP/1.1 ${status} ${http.STATUS_CODES[status]}\r\n${versionHint ? 'Sec-WebSocket-Version: 13\r\n' : ''}Connection: close\r\nContent-Length: 0\r\n\r\n`);
  socket.destroySoon();
}
export function acceptWebSocket(req: IncomingMessage, socket: Socket, head: Buffer, opts?: { maxMessageBytes?: number }) {
  const h = req.headers, key = h['sec-websocket-key'];
  if (req.method !== 'GET' || req.httpVersion !== '1.1' || h.upgrade?.toLowerCase() !== 'websocket' || !hasToken(h.connection, 'upgrade')
    || typeof key !== 'string' || !/^[A-Za-z\d+/]{22}==$/.test(key) || Buffer.from(key, 'base64').toString('base64') !== key) {
    rejectUpgrade(socket, 400); throw new WsHandshakeError(400, {}, '');
  }
  if (h['sec-websocket-version'] !== '13') { rejectUpgrade(socket, 426, true); throw new WsHandshakeError(426, {}, ''); }
  // No extensions are negotiated: both sides use ordinary, uncompressed RFC 6455 frames.
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${acceptKey(key)}\r\n\r\n`);
  return new WebSocketConnection(socket, false, head, opts?.maxMessageBytes);
}

export async function connectWebSocket(url: URL, headers: Record<string, string>, signal: AbortSignal, dial = dialUpstreamSocket): Promise<WebSocketConnection> {
  if (!/^(?:https?|wss?):$/.test(url.protocol) || url.username || url.password || url.hash) throw new TypeError('Invalid WebSocket URL');
  const { socket } = await dial(url, signal), key = randomBytes(16).toString('base64');
  try {
    signal.throwIfAborted();
    // Use Node's bounded HTTP parser on the already-dialed (possibly TLS/tunneled) socket.
    return await new Promise<WebSocketConnection>((resolve, reject) => {
      const fields = Object.fromEntries(Object.entries(headers).filter(([k]) => !/^(?:host|connection|upgrade|content-length|transfer-encoding|proxy-authorization|sec-websocket-.*)$/i.test(k)));
      const req = http.request({ method: 'GET', path: url.pathname + url.search, createConnection: () => socket, signal,
        headers: { ...fields, Host: url.host, Connection: 'Upgrade', Upgrade: 'websocket', 'Sec-WebSocket-Version': '13', 'Sec-WebSocket-Key': key } });
      req.once('error', reject);
      req.once('response', async res => {
        const parts: Buffer[] = []; let left = 4096;
        // A rejecting relay may leave the response body open. The status, not the body,
        // determines fallback; don't spend the whole turn waiting for diagnostics.
        const timer = setTimeout(() => res.destroy(), 250).unref();
        try { for await (const piece of res) { const b = Buffer.from(piece).subarray(0, left); parts.push(b); left -= b.length; if (!left) break; } }
        catch { /* Preserve the HTTP status even for a truncated rejection body. */ }
        finally { clearTimeout(timer); }
        reject(new WsHandshakeError(res.statusCode!, res.headers, Buffer.concat(parts).toString()));
      });
      req.once('upgrade', (res, upgraded, head) => {
        const h = res.headers;
        if (res.statusCode !== 101 || h.upgrade?.toLowerCase() !== 'websocket' || !hasToken(h.connection, 'upgrade')
          || h['sec-websocket-accept'] !== acceptKey(key) || h['sec-websocket-extensions'] !== undefined || h['sec-websocket-protocol'] !== undefined) {
          upgraded.destroy(); reject(new WsHandshakeError(res.statusCode!, h, '')); return;
        }
        const ws = new WebSocketConnection(upgraded, true, head, MAX_WS_MESSAGE, h);
        const abort = () => ws.terminate();
        signal.addEventListener('abort', abort, { once: true });
        void ws.closed.then(() => signal.removeEventListener('abort', abort));
        if (signal.aborted) abort();
        resolve(ws);
      });
      req.end();
    });
  } catch (e) { socket.destroy(); throw e; }
}
