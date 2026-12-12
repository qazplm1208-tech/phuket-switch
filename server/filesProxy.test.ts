import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import net, { type AddressInfo } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { buffer as bodyBytes } from 'node:stream/consumers';
import { afterEach, beforeEach, test } from 'node:test';
import { DEFAULT_GPT_FAST_CONFIG, DEFAULT_PROXY_SETTINGS } from '../shared/constants.js';
import type { CreateProviderRequest } from '../shared/types.js';
import { SwitchDb } from './db.js';
import { ProxyServer } from './proxyServer.js';
import { adaptiveFetch } from './upstreamTransport.js';

const addr = (s: http.Server) => `http://127.0.0.1:${(s.address() as AddressInfo).port}`;
const listen = (s: http.Server) => new Promise<void>(resolve => s.listen(0, '127.0.0.1', resolve));
const close = (s: http.Server) => new Promise<void>(resolve => { s.close(() => resolve()); s.closeAllConnections(); });
const cred = (prefix = 'sk-files') => `${prefix}-${randomUUID()}`;
const asJson = (r: Response) => r.json() as Promise<Record<string, any>>;

const oldData = process.env.PHUKET_SWITCH_HOME, oldHome = process.env.PHUKET_SWITCH_USER_HOME;
let root: string, db: SwitchDb, proxy: ProxyServer, servers: http.Server[], base: string, proxyPort: number;

beforeEach(async () => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-files-'));
  servers = [];
  process.env.PHUKET_SWITCH_HOME = path.join(root, 'db');
  process.env.PHUKET_SWITCH_USER_HOME = path.join(root, 'home');
  db = new SwitchDb();
  proxy = new ProxyServer(db);
  const probe = http.createServer();
  await listen(probe);
  proxyPort = (probe.address() as AddressInfo).port;
  await close(probe);
  await proxy.updateSettings({ ...DEFAULT_PROXY_SETTINGS, port: proxyPort, requestTimeoutMs: 5000 });
  base = (await proxy.start()).baseUrl!;
});

afterEach(async () => {
  try {
    await proxy.stop();
    await Promise.all(servers.map(close));
    db.close();
  } finally {
    if (oldData === undefined) delete process.env.PHUKET_SWITCH_HOME; else process.env.PHUKET_SWITCH_HOME = oldData;
    if (oldHome === undefined) delete process.env.PHUKET_SWITCH_USER_HOME; else process.env.PHUKET_SWITCH_USER_HOME = oldHome;
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 5 });
  }
});

async function mockUpstream(handler: http.RequestListener) {
  const s = http.createServer(handler);
  await listen(s);
  servers.push(s);
  return addr(s) + '/v1';
}

function addProvider(baseUrl: string, more: Partial<CreateProviderRequest> = {}, active = true) {
  const p = db.createProvider({
    name: 'files provider',
    protocol: 'openai-responses',
    appType: 'codex',
    baseUrl,
    model: 'gpt-6.3-astra',
    ...more,
    apiKey: more.apiKey ?? cred(),
  });
  if (active) db.setCurrentProvider(p.appType, p.id);
  return p;
}

test('Files API full CRUD: multipart upload boundary + binary fidelity, list query, get, streamed binary content, delete, and 5-minute timeout floor', async t => {
  const calls: { method?: string; url?: string; headers: http.IncomingHttpHeaders; body: Buffer }[] = [];
  const binaryVideo = Buffer.from([0x00, 0x00, 0x00, 0x18, 0x66, 0x74, 0x79, 0x70, 0x6d, 0x70, 0x34, 0x32, 0xff, 0xfe, 0x00, 0x80, 0x7f, 0x01]);
  const streamChunks = [
    Buffer.from([0x00, 0x01, 0x02, 0xff, 0xfe]),
    Buffer.from('binary-media-chunk-with-null-\x00-bytes', 'latin1'),
    binaryVideo,
  ];
  const expectedDownload = Buffer.concat(streamChunks);

  const upstreamUrl = await mockUpstream(async (req, res) => {
    const body = await bodyBytes(req);
    calls.push({ method: req.method, url: req.url, headers: req.headers, body });
    if (req.method === 'POST' && req.url === '/v1/files') {
      res.writeHead(200, { 'content-type': 'application/json', 'x-request-id': 'req_upload_1', 'request-id': 'req_upload_1' });
      res.end(JSON.stringify({ id: 'file_vid_001', object: 'file', purpose: 'user_data', bytes: binaryVideo.length, filename: 'clip.mp4' }));
      return;
    }
    if (req.method === 'GET' && req.url === '/v1/files?purpose=user_data&limit=5') {
      res.writeHead(200, { 'content-type': 'application/json', 'x-request-id': 'req_list_1' });
      res.end(JSON.stringify({ object: 'list', data: [{ id: 'file_vid_001', purpose: 'user_data' }] }));
      return;
    }
    if (req.method === 'GET' && req.url === '/v1/files/file_vid_001') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ id: 'file_vid_001', object: 'file', purpose: 'user_data', status: 'processed' }));
      return;
    }
    if (req.method === 'GET' && req.url === '/v1/files/content') {
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ id: 'content', object: 'file', status: 'processed' }));
      return;
    }
    if (req.method === 'GET' && req.url === '/v1/files/file_vid_001/content') {
      res.writeHead(200, {
        'content-type': 'video/mp4',
        'content-disposition': 'attachment; filename="clip.mp4"',
        'content-length': String(expectedDownload.length),
        'retry-after': '0',
        'request-id': 'req_dl_1',
        'x-request-id': 'req_dl_x_1',
      });
      for (const chunk of streamChunks) res.write(chunk);
      res.end();
      return;
    }
    if (req.method === 'DELETE' && req.url === '/v1/files/file_vid_001') {
      res.writeHead(200, { 'content-type': 'application/json', 'x-request-id': 'req_del_1' });
      res.end(JSON.stringify({ id: 'file_vid_001', object: 'file', deleted: true }));
      return;
    }
    res.writeHead(404, { 'content-type': 'application/json' }).end(JSON.stringify({ error: { message: `unexpected ${req.method} ${req.url}` } }));
  });

  const provider = addProvider(upstreamUrl);
  const deadlines = t.mock.method(AbortSignal, 'timeout');

  // 1. POST /v1/files with multipart/form-data + binary video + purpose=user_data
  const form = new FormData();
  form.append('purpose', 'user_data');
  form.append('file', new Blob([binaryVideo], { type: 'video/mp4' }), 'clip.mp4');
  const encoded = new Response(form);
  const contentType = encoded.headers.get('content-type')!;
  const rawMultipart = Buffer.from(await encoded.arrayBuffer());

  const uploadRes = await fetch(`${base}/v1/files`, {
    method: 'POST',
    headers: {
      'content-type': contentType,
      authorization: 'Bearer local-client-token-must-not-leak',
      'x-codex-local': 'strip-me',
    },
    body: rawMultipart,
  });
  assert.equal(uploadRes.status, 200);
  assert.equal(uploadRes.headers.get('x-request-id'), 'req_upload_1');
  assert.equal(uploadRes.headers.get('request-id'), 'req_upload_1');
  assert.deepEqual(await uploadRes.json(), { id: 'file_vid_001', object: 'file', purpose: 'user_data', bytes: binaryVideo.length, filename: 'clip.mp4' });
  assert.equal(calls[0].headers['content-type'], contentType);
  assert.equal(calls[0].headers.authorization, `Bearer ${provider.apiKey}`);
  assert.equal(calls[0].headers['x-codex-local'], undefined);
  assert.deepEqual(calls[0].body, rawMultipart);
  const parsedForm = await new Response(calls[0].body, { headers: { 'content-type': calls[0].headers['content-type']! } }).formData();
  assert.equal(parsedForm.get('purpose'), 'user_data');
  const uploadedFile = parsedForm.get('file') as File;
  assert.equal(uploadedFile.name, 'clip.mp4');
  assert.deepEqual(Buffer.from(await uploadedFile.arrayBuffer()), binaryVideo);
  assert.ok(deadlines.mock.calls.some(c => c.arguments[0] === 300_000));

  // 2. GET /v1/files?purpose=user_data&limit=5
  const listRes = await fetch(`${base}/v1/files?purpose=user_data&limit=5`);
  assert.equal(listRes.status, 200);
  assert.equal(listRes.headers.get('x-request-id'), 'req_list_1');
  assert.deepEqual(await listRes.json(), { object: 'list', data: [{ id: 'file_vid_001', purpose: 'user_data' }] });

  // 3. GET /v1/files/:id (including literal id "content" to verify no route mis-classification)
  const getRes = await fetch(`${base}/v1/files/file_vid_001`);
  assert.equal(getRes.status, 200);
  assert.equal((await asJson(getRes)).status, 'processed');
  const literalContentId = await fetch(`${base}/v1/files/content`);
  assert.equal(literalContentId.status, 200);
  assert.equal((await asJson(literalContentId)).id, 'content');

  // 4. GET /v1/files/:id/content binary streaming verbatim with headers
  const dlRes = await fetch(`${base}/v1/files/file_vid_001/content`);
  assert.equal(dlRes.status, 200);
  assert.equal(dlRes.headers.get('content-type'), 'video/mp4');
  assert.equal(dlRes.headers.get('content-disposition'), 'attachment; filename="clip.mp4"');
  assert.equal(dlRes.headers.get('content-length'), String(expectedDownload.length));
  assert.equal(dlRes.headers.get('retry-after'), '0');
  assert.equal(dlRes.headers.get('request-id'), 'req_dl_1');
  assert.equal(dlRes.headers.get('x-request-id'), 'req_dl_x_1');
  assert.deepEqual(Buffer.from(await dlRes.arrayBuffer()), expectedDownload);

  // 5. DELETE /v1/files/:id
  const delRes = await fetch(`${base}/v1/files/file_vid_001`, { method: 'DELETE' });
  assert.equal(delRes.status, 200);
  assert.equal(delRes.headers.get('x-request-id'), 'req_del_1');
  assert.deepEqual(await delRes.json(), { id: 'file_vid_001', object: 'file', deleted: true });

  // Verify logs recorded without leaking credentials or binary/base64 data
  const logs = db.logs();
  assert.equal(logs.total, 6);
  const serializedLogs = JSON.stringify(logs);
  assert.ok(!serializedLogs.includes(provider.apiKey));
  assert.ok(!serializedLogs.includes('local-client-token'));
  assert.ok(!serializedLogs.includes('base64,'));
});

test('Files API validation: rejects non-multipart POST, path traversal/invalid :id, loopback target, and upstream redirects', async () => {
  const upstreamUrl = await mockUpstream((_req, res) => {
    res.writeHead(302, { location: 'https://evil.invalid/steal' }).end();
  });
  const provider = addProvider(upstreamUrl);

  // Non-multipart POST rejected with clean 400 JSON
  for (const [headers, body] of [
    [{ 'content-type': 'application/json' }, JSON.stringify({ purpose: 'user_data' })],
    [{ 'content-type': 'text/plain' }, 'hello'],
    [{}, 'raw-no-type'],
    [{ 'content-type': 'multipart/form-data' }, '--missing-boundary-header--'],
    [{ 'content-type': 'multipart/form-data; boundary=abc' }, ''],
  ] as [Record<string, string>, string][]) {
    const res = await fetch(`${base}/v1/files`, { method: 'POST', headers, body });
    assert.equal(res.status, 400);
    const json = await asJson(res);
    assert.equal(json.error.code, 'INVALID_REQUEST');
  }

  // Invalid / path-traversal :id rejected with 400 across GET, /content, DELETE, and DSH routes
  // Use raw http.request so WHATWG URL does not normalize dot-segments (%2e%2e / ..) before reaching Express.
  const rawReq = (method: string, reqPath: string) => new Promise<{ status: number; body: string }>((resolve, reject) => {
    const req = http.request({ hostname: '127.0.0.1', port: proxyPort, method, path: reqPath }, res => {
      const chunks: Buffer[] = [];
      res.on('data', c => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode ?? 0, body: Buffer.concat(chunks).toString('utf8') }));
    });
    req.on('error', reject);
    req.end();
  });
  const badIds = ['..', '.', '%2e%2e', '%2e', '..%2Fmodels', 'foo%2Fbar', 'a..b', 'file%20space', 'file;drop', 'file%00null', 'a'.repeat(129)];
  for (const badId of badIds) {
    for (const [method, reqPath] of [
      ['GET', `/v1/files/${badId}`],
      ['GET', `/v1/files/${badId}/content`],
      ['DELETE', `/v1/files/${badId}`],
      ['GET', `/deepseek-harness/v1/files/${badId}`],
    ]) {
      const res = await rawReq(method, reqPath);
      assert.equal(res.status, 400, `${method} ${reqPath} should reject invalid id ${badId}: ${res.body}`);
      assert.equal(JSON.parse(res.body).error.code, 'INVALID_REQUEST');
    }
  }

  // Upstream redirect rejected with 502 UPSTREAM_REDIRECT
  const redir = await fetch(`${base}/v1/files`);
  assert.equal(redir.status, 502);
  assert.equal((await asJson(redir)).error.code, 'UPSTREAM_REDIRECT');

  // Loopback guard -> 409 CONFLICT
  db.updateProvider(provider.id, { baseUrl: `${base}/v1` });
  const loop = await fetch(`${base}/v1/files`);
  assert.equal(loop.status, 409);
  assert.equal((await asJson(loop)).error.code, 'CONFLICT');
});

test('Files API secret redaction on JSON and plain-text upstream errors', async () => {
  const customKey = 'custom-secret-token-without-sk-prefix-9999';
  let mode: 'json' | 'text' = 'json';
  const upstreamUrl = await mockUpstream((_req, res) => {
    if (mode === 'json') {
      res.writeHead(401, { 'content-type': 'application/json', 'x-request-id': 'err_req_1' });
      res.end(JSON.stringify({
        error: {
          message: `Auth failed for ${customKey} and Bearer sk-leaked-upstream-key`,
          api_key: customKey,
          token: 'secret-token-value',
        },
      }));
      return;
    }
    res.writeHead(500, { 'content-type': 'text/plain', 'retry-after': '5' });
    res.end(`Upstream failed with ${customKey} and sk-leaked-plain-text-123456`);
  });
  addProvider(upstreamUrl, { apiKey: customKey });

  const jsonErr = await fetch(`${base}/v1/files`);
  assert.equal(jsonErr.status, 401);
  assert.equal(jsonErr.headers.get('x-request-id'), 'err_req_1');
  const jsonText = await jsonErr.text();
  assert.ok(!jsonText.includes(customKey));
  assert.ok(!jsonText.includes('sk-leaked-upstream-key'));
  assert.ok(!jsonText.includes('secret-token-value'));
  const parsed = JSON.parse(jsonText);
  assert.equal(parsed.error.api_key, '[REDACTED]');
  assert.equal(parsed.error.token, '[REDACTED]');

  mode = 'text';
  const textErr = await fetch(`${base}/v1/files`);
  assert.equal(textErr.status, 500);
  assert.equal(textErr.headers.get('retry-after'), '5');
  const body = await textErr.text();
  assert.ok(!body.includes(customKey));
  assert.ok(!body.includes('sk-leaked-plain-text-123456'));
  assert.match(body, /\[REDACTED\]/);
});

test('Files API provider selection: Astra hint routing, dedicated group exclusion, failover on 503/ECONNREFUSED, and DeepSeek Harness isolation', async () => {
  const hits: { key: string; url: string; xModel?: string }[] = [];
  const failKeys = new Set<string>();
  const upstreamUrl = await mockUpstream(async (req, res) => {
    await bodyBytes(req);
    const key = req.headers.authorization?.replace(/^Bearer /, '') ?? '';
    hits.push({ key, url: req.url!, xModel: req.headers['x-phuket-model'] as string | undefined });
    if (failKeys.has(key)) {
      res.writeHead(503, { 'content-type': 'application/json' }).end(JSON.stringify({ error: { message: 'overloaded' } }));
      return;
    }
    res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify({ served_by: key, url: req.url }));
  });

  const normal = addProvider(upstreamUrl, { name: 'Pro 500', phuketGroupId: 49, apiKey: 'key-normal' });
  const backup = addProvider(upstreamUrl, { name: 'Backup', phuketGroupId: 65, apiKey: 'key-backup', inFailoverQueue: true }, false);
  const astra = addProvider(upstreamUrl, { name: 'Only astra', phuketGroupId: 155, apiKey: 'key-astra', inFailoverQueue: true }, false);
  addProvider(upstreamUrl, { name: 'Pro500 ultrafast', phuketGroupId: 153, apiKey: 'key-ultra', inFailoverQueue: true }, false);
  db.setState('fastMode', { ...DEFAULT_GPT_FAST_CONFIG, routeAstraToOnlyAstra: true, astraOnlyProviderId: astra.id });

  // 1. Default /v1/files (no Astra hint) -> normal provider
  const def = await asJson(await fetch(`${base}/v1/files?purpose=user_data`));
  assert.equal(def.served_by, 'key-normal');
  assert.equal(def.url, '/v1/files?purpose=user_data');

  // 2. Astra hint via x-phuket-model header -> astraDedicated first, header stripped upstream
  const viaHeader = await asJson(await fetch(`${base}/v1/files?purpose=user_data`, { headers: { 'x-phuket-model': 'gpt-6.3-astra' } }));
  assert.equal(viaHeader.served_by, 'key-astra');
  assert.equal(hits.at(-1)!.xModel, undefined);

  // 3. Astra hint via query ?model= -> astraDedicated first, model query stripped upstream while preserving purpose
  const viaQuery = await asJson(await fetch(`${base}/v1/files?purpose=user_data&model=gpt-6.3-astra`));
  assert.equal(viaQuery.served_by, 'key-astra');
  assert.equal(viaQuery.url, '/v1/files?purpose=user_data');

  // 4. Non-Astra model hint -> normal provider
  const nonAstra = await asJson(await fetch(`${base}/v1/files?purpose=user_data`, { headers: { 'x-phuket-model': 'gpt-6.2-sol' } }));
  assert.equal(nonAstra.served_by, 'key-normal');

  // 5. Failover skips dedicated ultra/only-astra when normal fails with 503
  hits.length = 0;
  failKeys.add('key-normal');
  const failedOver = await asJson(await fetch(`${base}/v1/files`));
  assert.equal(failedOver.served_by, 'key-backup');
  assert.deepEqual(hits.map(h => h.key), ['key-normal', 'key-backup']);

  // 6. When normal and backup both fail, ultra and only-astra are NOT called on non-Astra requests
  hits.length = 0;
  failKeys.add('key-backup');
  const exhausted = await fetch(`${base}/v1/files`);
  assert.equal(exhausted.status, 503);
  assert.deepEqual(hits.map(h => h.key), ['key-normal', 'key-backup']);

  // 7. Pre-delivery network error (ECONNREFUSED) failover on multipart POST /v1/files
  failKeys.clear();
  const dead = http.createServer();
  await listen(dead);
  const deadUrl = addr(dead) + '/v1';
  await close(dead);
  db.updateProvider(normal.id, { baseUrl: deadUrl });
  const form = new FormData();
  form.append('purpose', 'user_data');
  form.append('file', new Blob([Buffer.from('audio-bytes')], { type: 'audio/wav' }), 'clip.wav');
  const encoded = new Response(form);
  const netFailover = await fetch(`${base}/v1/files`, {
    method: 'POST',
    headers: { 'content-type': encoded.headers.get('content-type')! },
    body: Buffer.from(await encoded.arrayBuffer()),
  });
  assert.equal(netFailover.status, 200);
  assert.equal((await asJson(netFailover)).served_by, backup.apiKey);

  // 8. /deepseek-harness/v1/files* routing & protocol isolation
  const dshClaude = addProvider(upstreamUrl, { appType: 'deepseek-harness', protocol: 'anthropic-messages', apiKey: 'key-dsh-claude' });
  const dshBlocked = await fetch(`${base}/deepseek-harness/v1/files`);
  assert.equal(dshBlocked.status, 503);
  assert.equal((await asJson(dshBlocked)).error.code, 'NO_PROVIDER');

  const dshOpenai = addProvider(upstreamUrl, { appType: 'deepseek-harness', protocol: 'openai-responses', apiKey: 'key-dsh-openai' });
  const dshBackup = addProvider(upstreamUrl, { appType: 'deepseek-harness', protocol: 'openai-responses', apiKey: 'key-dsh-backup', inFailoverQueue: true }, false);
  const dshOk = await asJson(await fetch(`${base}/deepseek-harness/v1/files?purpose=user_data`));
  assert.equal(dshOk.served_by, dshOpenai.apiKey);
  assert.equal(dshOk.url, '/v1/files?purpose=user_data');

  failKeys.add(dshOpenai.apiKey);
  const dshFailover = await asJson(await fetch(`${base}/deepseek-harness/v1/files/file_dsh_1/content`));
  assert.equal(dshFailover.served_by, dshBackup.apiKey);
  assert.equal(dshFailover.url, '/v1/files/file_dsh_1/content');
  assert.equal(db.logs().items[0].appType, 'deepseek-harness');
  assert.ok(dshClaude.id !== dshOpenai.id);
});

test('adaptiveFetch replays Uint8Array/Buffer bodies on pre-delivery network errors via alternate route', async t => {
  const payload = Buffer.from([0x2d, 0x2d, 0x62, 0x00, 0xff, 0x7f, 0x0d, 0x0a]);
  let received: Buffer | undefined;
  let receivedType: string | undefined;
  const targetServer = http.createServer(async (req, res) => {
    received = await bodyBytes(req);
    receivedType = req.headers['content-type'];
    res.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify({ ok: true }));
  });
  await listen(targetServer);
  servers.push(targetServer);
  const targetPort = (targetServer.address() as AddressInfo).port;

  let connectTarget: string | undefined;
  const relay = http.createServer();
  relay.on('connect', (req, sock) => {
    connectTarget = req.url;
    const dest = net.connect(targetPort, '127.0.0.1', () => {
      sock.write('HTTP/1.1 200 OK\r\n\r\n');
      sock.pipe(dest).pipe(sock);
    });
    sock.on('close', () => dest.destroy());
    sock.on('error', () => dest.destroy());
    dest.on('error', () => sock.destroy());
  });
  await listen(relay);
  servers.push(relay);

  const prevHttpProxy = process.env.http_proxy, prevUseEnv = process.env.NODE_USE_ENV_PROXY, prevNoProxy = process.env.no_proxy, prevNO = process.env.NO_PROXY;
  process.env.http_proxy = addr(relay);
  delete process.env.NODE_USE_ENV_PROXY;
  delete process.env.no_proxy;
  delete process.env.NO_PROXY;
  let sendCalls = 0;
  t.mock.method(globalThis, 'fetch', async () => {
    sendCalls++;
    const cause = Object.assign(new Error('connect ECONNREFUSED'), { code: 'ECONNREFUSED' });
    throw Object.assign(new TypeError('fetch failed'), { cause });
  });
  try {
    const res = await adaptiveFetch(
      'http://files.fixture.invalid/v1/files',
      {
        method: 'POST',
        headers: { 'content-type': 'multipart/form-data; boundary=test-boundary' },
        body: payload,
        signal: AbortSignal.timeout(5000),
      },
    );
    assert.equal(sendCalls, 1);
    assert.equal(connectTarget, 'files.fixture.invalid:80');
    assert.equal(res.status, 200);
    assert.deepEqual(await res.json(), { ok: true });
    assert.equal(receivedType, 'multipart/form-data; boundary=test-boundary');
    assert.deepEqual(received, payload);
  } finally {
    if (prevHttpProxy === undefined) delete process.env.http_proxy; else process.env.http_proxy = prevHttpProxy;
    if (prevUseEnv === undefined) delete process.env.NODE_USE_ENV_PROXY; else process.env.NODE_USE_ENV_PROXY = prevUseEnv;
    if (prevNoProxy === undefined) delete process.env.no_proxy; else process.env.no_proxy = prevNoProxy;
    if (prevNO === undefined) delete process.env.NO_PROXY; else process.env.NO_PROXY = prevNO;
  }
});

test('HTTP /v1/responses preserves OpenAI 2026-12-11 video_read (server & client), input_video_reference, input_audio, and video_* tool call items verbatim', async () => {
  const seenBodies: Record<string, unknown>[] = [];
  const serverVideoMetadataCall = {
    id: 'vmc_srv_1',
    type: 'video_metadata_call',
    call_id: 'call_vm_1',
    execution: 'server',
    file_id: 'file_vid_001',
  };
  const serverVideoMetadataOutput = {
    id: 'vmco_srv_1',
    type: 'video_metadata_call_output',
    call_id: 'call_vm_1',
    execution: 'server',
    output: { duration_seconds: 15.2, width: 1280, height: 720, has_audio: true, source_fps: 30 },
  };
  const serverVideoReadCall = {
    id: 'vrc_srv_1',
    type: 'video_read_call',
    call_id: 'call_vr_1',
    execution: 'server',
    status: 'completed',
    file_id: 'file_vid_001',
    start_seconds: 0,
    end_seconds: 5,
    modalities: ['frames', 'audio'],
    compression: 0.5,
    frames: { fps: 2, crop: { x: 10, y: 20, width: 640, height: 360 }, size: { width: 320, height: 180 } },
  };
  const serverVideoReadOutput = {
    id: 'vrco_srv_1',
    type: 'video_read_call_output',
    call_id: 'call_vr_1',
    execution: 'server',
    status: 'completed',
    output: {
      frames: [{ timestamp_seconds: 0.5, image_url: 'data:image/jpeg;base64,/9j/4AAQSkZJRg==' }],
      audio: { start_seconds: 0, audio_url: 'data:audio/pcm;base64,AAAA//8=' },
      prompt_cache_breakpoint: { mode: 'explicit', ttl: '30m' },
    },
  };
  const clientVideoMetadataCall = {
    id: 'vmc_cli_1',
    type: 'video_metadata_call',
    call_id: 'call_cli_vm_1',
    execution: 'client',
    video_id: 'vid_local_01',
  };
  const clientVideoReadCall = {
    id: 'vrc_cli_1',
    type: 'video_read_call',
    call_id: 'call_cli_vr_1',
    execution: 'client',
    status: 'completed',
    video_id: 'vid_local_01',
    start_seconds: 2,
    end_seconds: 6,
    modalities: ['frames', 'audio'],
    compression: 0.25,
    frames: { fps: 1, size: { width: 480, height: 270 } },
  };

  let turn = 0;
  const upstreamUrl = await mockUpstream(async (req, res) => {
    const raw = (await bodyBytes(req)).toString('utf8');
    const body = JSON.parse(raw);
    seenBodies.push(body);
    turn++;
    if (body.stream) {
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      const events = [
        { type: 'response.created', response: { id: 'resp_srv_sse', status: 'in_progress', output: [] } },
        { type: 'response.output_item.done', item: serverVideoMetadataCall, output_index: 0 },
        { type: 'response.output_item.done', item: serverVideoMetadataOutput, output_index: 1 },
        { type: 'response.output_item.done', item: serverVideoReadCall, output_index: 2 },
        { type: 'response.output_item.done', item: serverVideoReadOutput, output_index: 3 },
        {
          type: 'response.completed',
          response: {
            id: 'resp_srv_sse',
            status: 'completed',
            output: [serverVideoMetadataCall, serverVideoMetadataOutput, serverVideoReadCall, serverVideoReadOutput],
            usage: { input_tokens: 4434, input_tokens_details: { cached_tokens: 4352 }, output_tokens: 25, total_tokens: 4459 },
          },
        },
      ];
      for (const ev of events) res.write(`event: ${ev.type}\ndata: ${JSON.stringify(ev)}\n\n`);
      res.end();
      return;
    }
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({
      id: `resp_cli_${turn}`,
      status: 'completed',
      output: turn === 2 ? [clientVideoMetadataCall] : [clientVideoReadCall],
      usage: { input_tokens: 100, output_tokens: 20, total_tokens: 120 },
    }));
  });
  addProvider(upstreamUrl);

  // 1. Server-mode SSE with input_video_reference (server) + input_audio (file_id) + video_read (server)
  const serverRequest = {
    model: 'gpt-6.3-astra',
    store: false,
    stream: true,
    include: ['reasoning.encrypted_content'],
    tools: [{ type: 'video_read', execution: 'server' }],
    input: [{
      role: 'user',
      content: [
        { type: 'input_text', text: 'Summarize the clip and audio.' },
        { type: 'input_video_reference', execution: 'server', file_id: 'file_vid_001', prompt_cache_breakpoint: { mode: 'explicit', ttl: '30m' } },
        { type: 'input_audio', file_id: 'file_aud_001', format: { type: 'audio/wav' } },
      ],
    }],
  };
  const sseRes = await fetch(`${base}/v1/responses`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(serverRequest),
  });
  assert.equal(sseRes.status, 200);
  const sseText = await sseRes.text();
  assert.deepEqual(seenBodies[0].tools, serverRequest.tools);
  assert.deepEqual(seenBodies[0].input, serverRequest.input);
  assert.equal(seenBodies[0].store, false);
  assert.deepEqual(seenBodies[0].include, ['reasoning.encrypted_content']);
  assert.ok(sseText.includes(JSON.stringify(serverVideoMetadataCall)));
  assert.ok(sseText.includes(JSON.stringify(serverVideoMetadataOutput)));
  assert.ok(sseText.includes(JSON.stringify(serverVideoReadCall)));
  assert.ok(sseText.includes(JSON.stringify(serverVideoReadOutput)));

  // 2. Client-mode stateless replay with input_video_reference (client) + inline input_audio (PCM) + video_metadata_call_output + video_read_call_output
  const clientTurn1 = {
    model: 'gpt-6.3-astra',
    store: false,
    stream: false,
    tools: [{ type: 'video_read', execution: 'client' }],
    input: [{
      role: 'user',
      content: [
        { type: 'input_video_reference', execution: 'client', video_id: 'vid_local_01' },
        { type: 'input_audio', audio_url: 'data:audio/pcm;base64,AAAA//8=', format: { type: 'audio/pcm', sample_rate: 16000 } },
      ],
    }],
  };
  const r1 = await asJson(await fetch(`${base}/v1/responses`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(clientTurn1),
  }));
  assert.deepEqual(seenBodies[1].tools, clientTurn1.tools);
  assert.deepEqual(seenBodies[1].input, clientTurn1.input);
  assert.deepEqual(r1.output, [clientVideoMetadataCall]);

  const clientTurn2 = {
    model: 'gpt-6.3-astra',
    store: false,
    stream: false,
    tools: [{ type: 'video_read', execution: 'client' }],
    input: [
      ...clientTurn1.input,
      clientVideoMetadataCall,
      {
        type: 'video_metadata_call_output',
        call_id: 'call_cli_vm_1',
        execution: 'client',
        output: { duration_seconds: 12.5, width: 1920, height: 1080, has_audio: true, source_fps: 30 },
      },
      clientVideoReadCall,
      {
        type: 'video_read_call_output',
        call_id: 'call_cli_vr_1',
        execution: 'client',
        status: 'completed',
        output: {
          frames: [{ timestamp_seconds: 2, image_url: 'data:image/png;base64,iVBORw0KGgo=' }],
          audio: { start_seconds: 2, audio_url: 'data:audio/wav;base64,UklGRg==' },
        },
      },
    ],
  };
  const r2 = await asJson(await fetch(`${base}/v1/responses`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(clientTurn2),
  }));
  assert.deepEqual(seenBodies[2].input, clientTurn2.input);
  assert.deepEqual(r2.output, [clientVideoReadCall]);
});
