import assert from 'node:assert/strict';
import { createHash, createPrivateKey, randomBytes } from 'node:crypto';
import { once } from 'node:events';
import http from 'node:http';
import https from 'node:https';
import tls from 'node:tls';
import net, { type AddressInfo, type Socket } from 'node:net';
import { test, type TestContext } from 'node:test';
import { acceptWebSocket, connectWebSocket, WsHandshakeError } from './wsCodec.js';
import { adaptiveFetch, dialUpstreamSocket } from './upstreamTransport.js';

async function listen(t: TestContext, s: net.Server = http.createServer()) {
  const sockets = new Set<Socket>(); s.on('connection', sock => { sockets.add(sock); sock.on('close', () => sockets.delete(sock)); });
  await new Promise<void>(resolve => s.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise<void>(resolve => { s.close(() => resolve()); for (const sock of sockets) sock.destroy(); }));
  return new URL(`ws://127.0.0.1:${(s.address() as AddressInfo).port}/v1/responses`);
}
const deadline = () => AbortSignal.timeout(5000);
const sampleKey = 'dGhlIHNhbXBsZSBub25jZQ==';
const request = (version = '13', key = sampleKey) => `GET /v1/responses HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: ${key}\r\nSec-WebSocket-Version: ${version}\r\nSec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n\r\n`;
const reply = (key: string) => `HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: ${createHash('sha1').update(key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64')}\r\n\r\n`;
const tcp = async (url: URL) => { const sock = net.connect(Number(url.port), url.hostname); await once(sock, 'connect'); sock.setTimeout(5000, () => sock.destroy()); return sock; };
const xor = (b: Buffer, key: Buffer) => Buffer.from(b.map((v, i) => v ^ key[i & 3]));
// Small independent wire fixtures (not a round-trip through the code under test).
function smallFrame(op: number, data: Buffer, fin = true, masked = true) {
  assert.ok(data.length < 126); const mask = masked ? randomBytes(4) : Buffer.alloc(0);
  return Buffer.concat([Buffer.from([op | (fin ? 128 : 0), data.length | (masked ? 128 : 0)]), mask, masked ? xor(data, mask) : data]);
}
class WireReader {
  private buf: Buffer = Buffer.alloc(0);
  private readonly it: AsyncIterator<Buffer>;
  constructor(sock: Socket) { this.it = sock[Symbol.asyncIterator](); }
  private async more() { const r = await this.it.next(); assert.ok(!r.done, 'unexpected EOF'); this.buf = Buffer.concat([this.buf, r.value]); }
  async take(n: number) {
    while (this.buf.length < n) await this.more();
    const b = this.buf.subarray(0, n); this.buf = this.buf.subarray(n); return b;
  }
  async headers() { while (!this.buf.includes('\r\n\r\n')) await this.more(); return (await this.take(this.buf.indexOf('\r\n\r\n') + 4)).toString(); }
  async frame() {
    const [op, len] = await this.take(2), marker = len & 127, masked = !!(len & 128);
    const n = marker === 126 ? (await this.take(2)).readUInt16BE() : marker === 127 ? Number((await this.take(8)).readBigUInt64BE()) : marker;
    const mask = masked ? await this.take(4) : undefined, b = await this.take(n);
    return { op, marker, mask, data: mask ? xor(b, mask) : b };
  }
}

test('accept validates handshake, consumes masked fragmented text/binary including upgrade head, services ping and echoes close', async t => {
  const s = http.createServer(), url = await listen(t, s), seen: (Buffer | string)[] = [];
  s.on('upgrade', (req, socket, head) => {
    const ws = acceptWebSocket(req, socket as Socket, head);
    void (async () => { for await (const msg of ws) { seen.push(msg); await ws.sendText('received'); } })();
  });
  const sock = await tcp(url), wire = new WireReader(sock), utf8 = Buffer.from('a图z');
  sock.write(Buffer.concat([Buffer.from(request()), smallFrame(1, utf8.subarray(0, 2), false), smallFrame(9, Buffer.from('ping'))]));
  const h = await wire.headers(); assert.match(h, /^HTTP\/1.1 101 /); assert.match(h, /Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK\+xOo=/); assert.doesNotMatch(h, /extensions/i);
  const pong = await wire.frame(); assert.equal(pong.op, 0x8a); assert.equal(pong.mask, undefined); assert.equal(pong.data.toString(), 'ping');
  const binary = Buffer.from([255,0,1]);
  const batch = Buffer.concat([smallFrame(0, utf8.subarray(2)), smallFrame(2, binary), smallFrame(1, Buffer.alloc(0))]);
  for (const byte of batch) sock.write(Buffer.of(byte));
  for (let i = 0; i < 3; i++) assert.equal((await wire.frame()).data.toString(), 'received');
  assert.deepEqual(seen, ['a图z', binary, '']);
  const bye = Buffer.from([3,232,98,121,101]); sock.write(smallFrame(8, bye));
  const close = await wire.frame(); assert.equal(close.op, 0x88); assert.deepEqual(close.data, bye); sock.end();
});

test('client masks every length class and control frame, decodes unmasked fragmented replies and close', async t => {
  const s = http.createServer(), url = await listen(t, s);
  const wireSocket = new Promise<Socket>(resolve => s.once('upgrade', (req, sock) => {
    sock.write(reply(req.headers['sec-websocket-key']!)); resolve(sock as Socket);
  }));
  const ws = await connectWebSocket(url, {}, deadline()), sock = await wireSocket, wire = new WireReader(sock);
  for (const [size, marker] of [[125,125],[126,126],[65535,126],[65536,127]]) {
    const value = 'x'.repeat(size); await ws.sendText(value); const f = await wire.frame();
    assert.ok(f.mask); assert.equal(f.op, 0x81); assert.equal(f.marker, marker); assert.equal(f.data.toString(), value);
    // Exercise the receiver's matching extended length and partial-payload paths, too.
    const len = marker === 127 ? Buffer.alloc(8) : marker === 126 ? Buffer.alloc(2) : Buffer.alloc(0);
    if (len.length === 2) len.writeUInt16BE(size); if (len.length === 8) len.writeBigUInt64BE(BigInt(size));
    sock.write(Buffer.concat([Buffer.from([0x81, marker]), len, f.data.subarray(0, 100)])); sock.write(f.data.subarray(100));
    assert.equal(await ws.readMessage(), value);
  }
  await ws.ping(Buffer.from('hello')); assert.equal((await wire.frame()).op, 0x89);
  sock.write(Buffer.concat([smallFrame(1, Buffer.from('a'), false, false), smallFrame(9, Buffer.from('b'), true, false), smallFrame(0, Buffer.from('c'), true, false)]));
  const pong = await wire.frame(); assert.ok(pong.mask); assert.equal(pong.op, 0x8a); assert.equal(pong.data.toString(), 'b'); assert.equal(await ws.readMessage(), 'ac');
  const closing = ws.close(1001, 'bye'); const f = await wire.frame(); assert.ok(f.mask); assert.equal(f.op, 0x88); assert.equal(f.data.readUInt16BE(), 1001);
  sock.end(smallFrame(8, f.data, true, false)); await closing; assert.equal(await ws.readMessage(), null);
});

test('server rejects invalid handshakes and rejects bad framing before allocating the advertised message', async t => {
  const s = http.createServer(), url = await listen(t, s);
  s.on('upgrade', (req, sock, head) => { try { acceptWebSocket(req, sock as Socket, head, { maxMessageBytes: 8 }); } catch { /* rejection written */ } });
  const unsupported = await tcp(url); unsupported.write(request('12'));
  const hint = await new WireReader(unsupported).headers(); assert.match(hint, /^HTTP\/1.1 426 /); assert.match(hint, /Sec-WebSocket-Version: 13/i); unsupported.end();
  for (const h of [request('13','not-base64'), request().replace('Upgrade: websocket', 'Upgrade: h2c')]) {
    const sock = await tcp(url); sock.write(h); assert.match(await new WireReader(sock).headers(), /^HTTP\/1.1 400 /); sock.end();
  }
  for (const [frame, code] of [
    [smallFrame(1, Buffer.alloc(1), true, false), 1002], [smallFrame(0, Buffer.alloc(0)), 1002], [smallFrame(1, Buffer.of(255)), 1007],
    [smallFrame(8, Buffer.of(1)), 1002], [smallFrame(9, Buffer.alloc(1), false), 1002], [Buffer.from([0x81,0xff,0,0,0,1,0,0,0,0,1,2,3,4]), 1009],
    [Buffer.concat([smallFrame(1, Buffer.alloc(5), false), smallFrame(0, Buffer.alloc(5))]), 1009],
  ] as const) {
    const sock = await tcp(url), wire = new WireReader(sock); sock.write(Buffer.concat([Buffer.from(request()), frame])); await wire.headers();
    const close = await wire.frame(); assert.equal(close.op, 0x88); assert.equal(close.data.readUInt16BE(), code); sock.end();
  }
});

test('client rejects an invalid accept and exposes bounded non-101 status, headers and body', async t => {
  const s = http.createServer(), url = await listen(t, s);
  const switched = new AbortController();
  s.once('upgrade', (req, socket) => socket.write(reply(req.headers['sec-websocket-key']!)));
  const ws = await connectWebSocket(url, {}, switched.signal); switched.abort(); await ws.closed; assert.equal(ws.isOpen, false);
  s.once('upgrade', (_req, socket) => socket.end(reply('wrong')));
  await assert.rejects(connectWebSocket(url, {}, deadline()), { status: 101 });
  s.once('upgrade', (_req, socket) => socket.end('HTTP/1.1 426 Upgrade Required\r\nX-Reason: test\r\nContent-Length: 3\r\n\r\noff'));
  await assert.rejects(connectWebSocket(url, {}, deadline()), e => e instanceof WsHandshakeError && e.status === 426 && e.headers['x-reason'] === 'test' && e.body === 'off');
  s.once('upgrade', (req, socket) => socket.end(reply(req.headers['sec-websocket-key']!).replace('\r\n\r\n', '\r\nSec-WebSocket-Extensions: permessage-deflate\r\n\r\n')));
  await assert.rejects(connectWebSocket(url, {}, deadline()), WsHandshakeError);
});

function localTlsIdentity() {
  // Public, deterministic test identity (P-256 scalar 1), scoped to .invalid and this test process.
  const cert = `-----BEGIN CERTIFICATE-----
MIIBUzCB+6ADAgECAgEBMAoGCCqGSM49BAMCMCAxHjAcBgNVBAMMFXJlbGF5LmZp
eHR1cmUuaW52YWxpZDAgFw0yMDAxMDEwMDAwMDBaGA8yMTIwMDEwMTAwMDAwMFow
IDEeMBwGA1UEAwwVcmVsYXkuZml4dHVyZS5pbnZhbGlkMFkwEwYHKoZIzj0CAQYI
KoZIzj0DAQcDQgAEaxfR8uEsQkf4vOblY6RA8ncDfYEt6zOg9KE5RdiYwpZP40Li
/hp/m47n60p8D54WK84zV2sxXs7LtkBoN79R9aMkMCIwIAYDVR0RBBkwF4IVcmVs
YXkuZml4dHVyZS5pbnZhbGlkMAoGCCqGSM49BAMCA0cAMEQCIA5ox9QBhlkZLrRS
693CRcJJOaAlizNHygbsqwU6/lPxAiBXivxR7mb82iD4LdFe7OcpBE/XJw6wu1hY
UrtlGqtOdw==
-----END CERTIFICATE-----`;
  const key = createPrivateKey({ format: 'der', type: 'sec1', key: Buffer.from('30310201010420' + '00'.repeat(31) + '01a00a06082a8648ce3d030107', 'hex') }).export({ format: 'pem', type: 'sec1' });
  return {cert,key};
}

test('HTTPS 转发复用 CONNECT 与 TLS，按目标、代理凭据隔离，读取和取消不污染后续连接', async t => {
  const {cert,key}=localTlsIdentity();
  let handshakes=0, tunnels=0;
  const seen: string[]=[];
  const remote=https.createServer({cert,key},(req,res)=>{
    assert.equal(req.headers['proxy-authorization'],undefined);
    assert.equal(req.headers['x-phuket-direct-target'],undefined);
    seen.push(req.headers.host!);
    res.writeHead(200,{'content-type':'text/plain'});
    if (req.url==='/hold') { res.write('start'); return; }
    res.end('ok');
  });
  remote.on('secureConnection',()=>handshakes++);
  const dest=await listen(t,remote);
  const relay=http.createServer(), via=await listen(t,relay);
  const proxy=new URL('http://127.0.0.1:'+via.port);
  relay.on('connect',(req,socket)=>{
    tunnels++;
    const target=net.connect(Number(dest.port),'127.0.0.1',()=>{
      socket.write('HTTP/1.1 200 OK\r\n\r\n');
      socket.pipe(target).pipe(socket);
    });
    socket.on('close',()=>target.destroy());socket.on('error',()=>target.destroy());target.on('error',()=>socket.destroy());
  });
  const ca=tls.getCACertificates('default'); tls.setDefaultCACertificates([cert]); t.after(()=>tls.setDefaultCACertificates(ca));
  const call=(suffix:string, signal=deadline()) => adaptiveFetch('https://relay.fixture.invalid'+suffix,
    {method:'GET',signal},fetch,async()=>({kind:'configured-proxy',proxyUrl:proxy}));
  for(const suffix of ['/a','/b','/c']) assert.equal(await (await call(suffix)).text(),'ok');
  assert.equal(handshakes,1); assert.equal(tunnels,1);
  assert.equal(await (await call(':444/other')).text(),'ok');
  assert.equal(handshakes,2);
  proxy.password='different';
  assert.equal(await (await call('/d')).text(),'ok');
  assert.equal(handshakes,3);
  const abort=new AbortController(), held=await call('/hold',abort.signal);
  const result=held.text(); abort.abort();
  await assert.rejects(result);
  assert.equal(await (await call('/after')).text(),'ok');
  assert.equal(handshakes,4);
  assert.deepEqual(seen,['relay.fixture.invalid','relay.fixture.invalid','relay.fixture.invalid','relay.fixture.invalid:444',
    'relay.fixture.invalid','relay.fixture.invalid','relay.fixture.invalid']);
});

test('wss performs a verified TLS handshake through CONNECT, preserves origin SNI and never leaks the bridge grant', async t => {
  const {cert,key}=localTlsIdentity();
  const serverNames: string[] = [];
  const remote = https.createServer({ cert, key, SNICallback: (name, cb) => { serverNames.push(name); cb(null, tls.createSecureContext({ cert, key })); } }), dest = await listen(t, remote), connects: string[] = [];
  const relay = http.createServer(), proxyUrl = await listen(t, relay); proxyUrl.protocol = 'http:';
  relay.on('connect', (req, sock) => {
    assert.equal(req.headers['x-phuket-direct-target'], 'fixture-grant'); connects.push(req.url!);
    const destSocket = net.connect(Number(dest.port), '127.0.0.1', () => { sock.write('HTTP/1.1 200 OK\r\n\r\n'); sock.pipe(destSocket).pipe(sock); });
    sock.on('close', () => destSocket.destroy()); sock.on('error', () => destSocket.destroy()); destSocket.on('error', () => sock.destroy());
  });
  const established = new Promise<ReturnType<typeof acceptWebSocket>>(resolve => remote.on('upgrade', (req, sock, head) => {
    assert.equal(req.headers['x-phuket-direct-target'], undefined); assert.equal(req.headers.host, 'relay.fixture.invalid');
    resolve(acceptWebSocket(req, sock as Socket, head));
  }));
  const ca = tls.getCACertificates('default'); tls.setDefaultCACertificates([cert]); t.after(() => tls.setDefaultCACertificates(ca));
  const dial = (u: URL, signal: AbortSignal) => dialUpstreamSocket(u, signal, async url => {
    assert.equal(url.protocol, 'https:'); return { kind: 'bridge', proxyUrl, authorityGrant: 'fixture-grant' };
  });
  const hostname = 'relay.fixture.invalid';
  await assert.rejects(connectWebSocket(new URL('wss://other.invalid'), {}, deadline(), dial), { code: 'ERR_TLS_CERT_ALTNAME_INVALID' });
  const ws = await connectWebSocket(new URL(`wss://${hostname}/v1/responses`), {}, deadline(), dial), peer = await established;
  await ws.sendText('verified'); assert.equal(await peer.readMessage(), 'verified'); await ws.close(); await peer.closed;
  assert.deepEqual(connects, ['other.invalid:443', `${hostname}:443`]); assert.deepEqual(serverNames, ['other.invalid', hostname]);
});

test('socket dialer maps WS to HTTP policy, honors bridge grant and rejects URL credentials before dialing', async t => {
  const s = http.createServer(), bridge = await listen(t, s); bridge.protocol = 'http:';
  const connect = once(s, 'connect'); s.on('connect', (_req, sock) => sock.write('HTTP/1.1 200 OK\r\n\r\n'));
  const target = new URL('ws://test.invalid/v1/responses');
  const dialed = await dialUpstreamSocket(target, deadline(), async u => {
    assert.equal(u.href, 'http://test.invalid/v1/responses'); return { kind: 'bridge', proxyUrl: bridge, authorityGrant: 'fixture-grant' };
  });
  const [req, serverSocket] = await connect; assert.equal(req.url, 'test.invalid:80'); assert.equal(req.headers['x-phuket-direct-target'], 'fixture-grant');
  assert.equal(dialed.secure, false); dialed.socket.destroy(); serverSocket.destroy();
  target.username = 'forbidden'; await assert.rejects(dialUpstreamSocket(target, deadline()), { code: 'UPSTREAM_URL' });
  await assert.rejects(connectWebSocket(target, {}, deadline()), /Invalid WebSocket URL/);
  await assert.rejects(dialUpstreamSocket(new URL('ftp://host.invalid'), deadline()), { code: 'UPSTREAM_URL' });
});
