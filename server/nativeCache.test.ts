import assert from 'node:assert/strict';
import { once } from 'node:events';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { test, type TestContext } from 'node:test';
import type { AddressInfo } from 'node:net';
import { createManagementApp, createRuntime } from './app.js';
import { StreamMetrics, parseCacheDiagnostic } from './streamMetrics.js';
import { CacheMonitor, clearCacheMonitor, sessionFingerprint } from './cacheMonitor.js';
import { canDiagnose, canMark } from '../shared/nativeCache.js';
import { cacheScope } from './nativeCache.js';
import type { NativeCacheProfile, ProxyRequestLog, Provider } from '../shared/types.js';

const model = 'gpt-6.3-astra';
const route = '/api/proxy/native-cache';
const fixtureInput = [
  { type: 'additional_tools', role: 'developer', tools: [{ name: 'test' }] },
  { role: 'developer', content: [{ type: 'input_text', text: '项目工作要求'.repeat(800) }] },
  { role: 'user', content: [{ type: 'input_text', text: '合成消息' }] },
];
const body = { model, input: fixtureInput, store: false, instructions: '保留临时指令', prompt_cache_key: 'testing-shared-key' };
const answer = (n: number, overrides: object = {}) => ({
  id: 'resp_sensitive_' + n, model, status: 'completed', output: [], service_tier: 'default',
  usage: { input_tokens: 2400, output_tokens: 3, input_tokens_details: { cached_tokens: 1800, cache_write_tokens: 40 } },
  ...overrides,
});
async function serve(handler?: http.RequestListener) {
  const s = http.createServer(handler).listen(0, '127.0.0.1'); await once(s, 'listening'); return s;
}
const port = (s: http.Server) => (s.address() as AddressInfo).port;
const stop = (s: http.Server) => new Promise<void>(resolve => { s.close(() => resolve()); s.closeAllConnections(); });
type Wire = Record<string, any>;
type Send = (n: number, req: Wire, res: http.ServerResponse) => void;
function respond(res: http.ServerResponse, data: Wire, status = 200) {
  res.writeHead(status, { 'content-type': 'application/json' }); res.end(JSON.stringify(data));
}
async function fixture(t: TestContext) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ps-native-cache-'));
  const old = process.env.PHUKET_SWITCH_HOME, oldUser = process.env.PHUKET_SWITCH_USER_HOME;
  process.env.PHUKET_SWITCH_HOME = path.join(dir, 'db');
  process.env.PHUKET_SWITCH_USER_HOME = path.join(dir, 'home');
  const runtime = createRuntime(), { db, proxy } = runtime;
  const received: Wire[] = [];
  let deliver: Send = (n, req, res) => respond(res, answer(n, req.prompt_cache_options?.comparison_response_id
    ? { prompt_cache_diagnostics: { type: 'cache_hit' } } : {}));
  const upstream = await serve(async (req, res) => {
    const parts: Buffer[] = [];
    for await (const chunk of req) parts.push(chunk);
    const data = JSON.parse(Buffer.concat(parts).toString());
    received.push(data); deliver(received.length, data, res);
  });
  const server = await serve(createManagementApp(undefined, runtime));
  const probe = await serve(), local = port(probe); await stop(probe);
  db.setState('proxySettings', { ...db.state('proxySettings'), port: local, autoRetryCount: 0, failoverEnabled: false });
  const p = db.createProvider({ name: '测试供应商', appType: 'codex', baseUrl: 'http://127.0.0.1:' + port(upstream) + '/v1',
    protocol: 'openai-responses', model, apiKey: 'fixture-credential', phuketGroupId: 155 });
  db.setCurrentProvider('codex', p.id);
  await proxy.start();
  t.after(async () => {
    try { await runtime.close(); await stop(server); await stop(upstream); }
    finally {
      if (old === undefined) delete process.env.PHUKET_SWITCH_HOME; else process.env.PHUKET_SWITCH_HOME = old;
      if (oldUser === undefined) delete process.env.PHUKET_SWITCH_USER_HOME; else process.env.PHUKET_SWITCH_USER_HOME = oldUser;
      fs.rmSync(dir, { recursive: true, force: true, maxRetries: 4 });
    }
  });
  const target = { model, providerId: p.id };
  async function api<T = NativeCacheProfile[]>(method = 'GET', payload?: unknown, expected = 200, suffix = '') {
    const res = await fetch('http://127.0.0.1:' + port(server) + route + suffix, { method, headers: { 'content-type': 'application/json' },
      body: payload === undefined ? undefined : JSON.stringify(payload) });
    const data = await res.json();
    assert.equal(res.status, expected, JSON.stringify(data));
    return data as T;
  }
  const check = () => api<NativeCacheProfile>('POST', target, 200, '/check');
  const configure = (diagnostics: boolean, breakpoints: boolean, expected = 200) => api<NativeCacheProfile>('PUT', { ...target, diagnostics, breakpoints }, expected);
  async function request(more: Wire = {}, sid = 'private-session', expected = 200, headers: Record<string, string> = {}) {
    const res = await fetch('http://127.0.0.1:' + local + '/v1/responses', {
      method: 'POST', headers: { 'content-type': 'application/json', ...(sid && { session_id: sid }), ...headers },
      body: JSON.stringify({ ...body, ...more }),
    });
    const raw = await res.text();
    assert.equal(res.status, expected, raw.slice(0, 160)); return raw;
  }
  return { db, proxy, p, target, received, api, check, configure, request, set: (fn: Send) => { deliver = fn; } };
}

test('自动缓存无需先检测。可选检测仅手动执行，匿名请求不比较，不覆盖已有断点或 TTL', async t => {
  const { p, db, received, api, check, configure, request } = await fixture(t);
  assert.deepEqual(await api(), []);
  await api('POST', { providerId: p.id, model: 'gpt-other' }, 409, '/check');
  assert.equal(received.length, 0);
  const profile = await check();
  assert.equal(received.length, 3);
  assert.equal(received[1].prompt_cache_options.comparison_response_id, 'resp_sensitive_1');
  assert.deepEqual(received[2].input[0].content[0].prompt_cache_breakpoint, { mode: 'explicit' });
  assert.deepEqual(received[2].prompt_cache_options, { mode: 'explicit' });
  assert.ok(!canMark({ ...profile, marker: { status: 200, input: 1600, written: 1600 } }));
  assert.ok(canMark(profile) && canDiagnose(profile)); assert.ok(profile.diagnostics && profile.breakpoints);
  assert.doesNotMatch(JSON.stringify(profile), /scope|resp_sensitive|fixture-credential|测试供应商/);
  assert.equal(db.logs().total, 0);
  await request();
  assert.equal(received.at(-1)!.prompt_cache_options, undefined);
  await configure(true, true);
  await request({}, ''); await request({}, '');
  assert.equal(received.at(-1)!.prompt_cache_options, undefined);
  assert.deepEqual(received.at(-1)!.input, fixtureInput);
  await request();
  assert.equal(received.at(-1)!.prompt_cache_options, undefined);
  const opts = { mode: 'explicit', ttl: '12h', comparison_response_id: 'client_response' };
  const client = structuredClone(fixtureInput);
  Object.assign(client[1].content![0], { prompt_cache_breakpoint: { mode: 'explicit' } });
  await request({ prompt_cache_options: opts, input: client });
  assert.deepEqual(received.at(-1)!.prompt_cache_options, opts);
  assert.deepEqual(received.at(-1)!.input, client);
  await request({}, 'another-session');
  assert.equal(received.at(-1)!.prompt_cache_options, undefined);
  db.updateProvider(p.id, { apiKey: 'new-fixture-key' });
  assert.deepEqual(await api(), []);
  await request(); assert.equal(received.at(-1)!.prompt_cache_options, undefined);
  assert.ok(db.logs().items[0].nativeCache?.signals.includes('provider'));
});

test('原生断点仅标记稳定文本，自动对照使用最后成功的响应，监测档位与计数变化且不记录敏感信息', async t => {
  const { received, db, set, request } = await fixture(t);
  assert.equal(received.length, 0);
  set((n, _, res) => {
    if (n === 2) return respond(res, { error: { message: '服务繁忙' } }, 429);
    respond(res, answer(n, n > 2 ? {
      service_tier: 'auto', prompt_cache_diagnostics: { type: 'cache_miss', reason: 'tools_changed',
        cache_missed_tokens: 1800, comparison_reusable_tokens: 2000, secret: 'private-info' },
      usage: { input_tokens: 4100, input_tokens_details: { cached_tokens: 0, cache_write_tokens: 1200 }, output_tokens: 6 },
    } : {}));
  });
  await request(); assert.deepEqual(received[0].input, fixtureInput);
  await request({}, 'private-session', 429); await request();
  const r = received[2];
  assert.deepEqual(r.prompt_cache_options, { comparison_response_id: 'resp_sensitive_1' });
  assert.deepEqual(r.input[0], fixtureInput[0]); assert.deepEqual(r.input[2], fixtureInput[2]);
  assert.equal(r.instructions, body.instructions); assert.equal(r.prompt_cache_key, body.prompt_cache_key);
  assert.equal(r.input[1].content[0].text, fixtureInput[1].content![0].text);
  assert.deepEqual(r.input[1].content[0].prompt_cache_breakpoint, { mode: 'explicit' });
  assert.ok(!Object.hasOwn(r.prompt_cache_options, 'mode'));
  const trace = db.logs().items[0].nativeCache!;
  assert.equal(trace.breakpoint, 'added'); assert.equal(trace.writeTokens, 1200);
  assert.equal(trace.result?.reason, 'tools_changed'); assert.equal(trace.result?.missedTokens, 1800);
  assert.ok(['metering','lost_read','tier'].every(s => trace.signals.includes(s as any)));
  assert.doesNotMatch(JSON.stringify(db.logs()), /private-info|resp_sensitive|private-session|fixture-credential|项目工作|合成消息|testing-shared-key/);
  const changed = structuredClone(fixtureInput);
  changed[1].content![0].text += '已更新';
  await request({ input: changed });
  assert.deepEqual(received[3].input, changed);
  await request({ input: changed, tools: [{ type: 'web_search' }] });
  assert.ok(db.logs().items[0].nativeCache?.signals.includes('tools'));
  assert.deepEqual(received[4].input, changed);
});

test('HTTP 仅请求头切换窗口也要重建缓存基线，不能沿用旧编号或断点', async t => {
  const { received, db, request } = await fixture(t);
  const send = (header: string, meta?: string) => request(
    meta ? { client_metadata: { 'x-codex-window-id': meta } } : {}, 'group', 200, { 'x-codex-window-id': header });
  await send('group:0');
  await send('group:0');
  await send('group:1');
  assert.ok(db.logs().items[0].nativeCache?.signals.includes('compacted'));
  await send('group:1', 'group:1');
  await send('group:2', 'group:1');
  await send('group:2', 'group:2');
  assert.equal(received.length, 6);
  for (const [i, req] of received.entries()) {
    const reuse = i === 1 || i === 3;
    assert.equal(req.prompt_cache_options?.comparison_response_id, reuse ? 'resp_sensitive_' + i : undefined);
    assert.equal(!!req.input[1].content[0].prompt_cache_breakpoint, reuse);
    assert.equal(req.prompt_cache_key, body.prompt_cache_key);
    if (i < 3) assert.equal(req.client_metadata, undefined);
  }
  assert.doesNotMatch(JSON.stringify(db.logs()), /group:[012]|resp_sensitive_/);
});

test('显式关闭断点无需预检。上游无结论时仍记录实际缓存读取', async t => {
  const { api, set, check, configure, request, received, db } = await fixture(t);
  set((n, req, res) => respond(res, answer(n, {
    ...(req.prompt_cache_options && { prompt_cache_diagnostics: { type: 'unavailable' } }),
    usage: { input_tokens: 1400, input_tokens_details: { cached_tokens: 1372, cache_write_tokens: 0 }, output_tokens: 2 },
  })));
  await configure(true, false);
  assert.equal(received.length, 0);
  const profile = await check();
  assert.equal(profile.comparison?.diagnostic?.type, 'unavailable'); assert.ok(!canMark(profile));
  assert.ok(!canDiagnose(profile));
  assert.equal(profile.breakpoints, false);
  await request(); await request();
  assert.equal(db.logs().items[0].cachedTokens, 1372);
  assert.equal(db.logs().items[0].nativeCache?.result?.type, 'unavailable');
  assert.deepEqual(received.at(-1)!.input, fixtureInput);
  assert.equal((await api())[0].breakpoints, false);
});

test('自动模式遇到明确拒绝后仅恢复一次原请求，按参数暂停，业务错误不重试', async t => {
  const { api, set, request, received, db } = await fixture(t);
  set((n, req, res) => {
    if (n === 2) return respond(res, { error: { code: 'invalid_parameter', param: 'prompt_cache_breakpoint' } }, 400);
    if (n === 4) return respond(res, { error: { message: 'prompt_cache_options is not supported' } }, 422);
    if (n === 6 || n === 7) return respond(res, { error: { code: 'invalid_parameter', param: 'other' } }, 400);
    respond(res, answer(n));
  });
  await request(); await request();
  assert.equal(received.length, 3); assert.deepEqual(received[2].input, fixtureInput);
  assert.equal(received[1].prompt_cache_options.comparison_response_id, 'resp_sensitive_1');
  assert.equal(received[2].prompt_cache_options, undefined);
  assert.equal(db.logs().items[0].nativeCache?.breakpoint, 'rejected');
  await request();
  assert.equal(received.length, 5); assert.equal(received[4].prompt_cache_options, undefined);
  assert.equal(received[3].prompt_cache_options.comparison_response_id, 'resp_sensitive_3');
  assert.deepEqual(received[3].input, fixtureInput);
  assert.equal(db.logs().items[0].nativeCache?.diagnostic, 'rejected');
  assert.deepEqual((await api())[0].paused, ['breakpoints','diagnostics']);
  await request({}, 'private-session', 400);
  await request({ prompt_cache_options: { comparison_response_id: 'original' } }, 'private-session', 400);
  assert.equal(received.length, 7); assert.equal(received[6].prompt_cache_options.comparison_response_id, 'original');
});

test('仅收录白名单诊断值，兼容流式终态、缓存读写与乱序响应', async t => {
  assert.equal(parseCacheDiagnostic({ type: 'secret value' }), undefined);
  const metrics = new StreamMetrics(performance.now());
  const frame = JSON.stringify({ type: 'response.completed', response: answer(5, {
    prompt_cache_diagnostics: { type: 'cache_miss', reason: 'private freeform', cache_missed_tokens: -1 } }) });
  const bytes = Buffer.from('data: ' + frame + '\n\n');
  metrics.push(bytes.subarray(0, 19)); metrics.push(bytes.subarray(19)); metrics.finish();
  assert.equal(metrics.responseId, 'resp_sensitive_5'); assert.equal(metrics.diagnostic?.reason, 'other');
  assert.equal(metrics.diagnostic?.missedTokens, undefined); assert.equal(metrics.writeTokens, 40);
  const { db, p, check, configure } = await fixture(t);
  await check(); await configure(true, true);
  const sid = sessionFingerprint('same', undefined, {});
  const mock = () => new CacheMonitor(db, { statusCode: 200, failoverCount: 0, upstreamTransport: 'http' } as ProxyRequestLog, sid, true);
  const first = mock(), second = mock(); first.prepare(p, body); second.prepare(p, body);
  second.finish(metrics);
  const late = new StreamMetrics(performance.now()); late.observe(answer(4)); first.finish(late);
  assert.equal(mock().prepare(p, body).prompt_cache_options.comparison_response_id, metrics.responseId);
  const backup = { ...p, id: 'next' } as Provider;
  const next = mock().prepare(backup, { ...body, prompt_cache_options: { mode: 'implicit', comparison_response_id: 'private-origin' } }, true);
  assert.deepEqual(next.prompt_cache_options, { mode: 'implicit' });
});

test('流式对照保持事件内容，提前结束不保存，交付后参数被拒仅暂停后续选项', async t => {
  const { received, request, db, set, api, check, configure } = await fixture(t);
  await check(); await configure(true, false); received.length = 0;
  const frame = (data: Wire) => 'data: ' + JSON.stringify(data) + '\n\n';
  const content = frame({ type: 'response.output_text.delta', delta: '模拟回复' });
  const completed = (n: number) => frame({ type: 'response.completed', response: answer(n, {
    prompt_cache_diagnostics: { type: 'cache_hit' } }) });
  const failed = frame({ type: 'error', status: 400, error: { code: 'invalid_parameter', param: 'comparison_response_id' } });
  set((n, _, res) => {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    res.write(content); res.end(n === 2 ? '' : n === 4 ? failed : completed(n));
  });
  assert.equal(await request({ stream: true }), content + completed(1));
  assert.equal(await request({ stream: true }), content);
  assert.equal(db.logs().items[0].outcome, 'truncated');
  // 不擅自重放断流请求。客户端自行重发相同消息时仍沿用上次完整的缓存对照。
  assert.equal(received.length, 2);
  assert.equal(await request({ stream: true }), content + completed(3));
  assert.equal(received[2].prompt_cache_options.comparison_response_id, 'resp_sensitive_1');
  assert.equal(db.logs().items[0].nativeCache?.result?.type, 'cache_hit');
  assert.equal(await request({ stream: true, max_output_tokens: 256 }), content + failed);
  assert.equal(received.length, 4); assert.equal((await api())[0].diagnostics, false);
  assert.equal(db.logs().items[0].nativeCache?.diagnostic, 'rejected');
  await request({ stream: true, max_output_tokens: 512 }); assert.equal(received[4].prompt_cache_options, undefined);
});

test('仅完整结果推进缓存基线，空对象、后台任务与残帧原样交付且不重发', async t => {
  const { request, set, received, db } = await fixture(t);
  const pad = '大帧'.repeat(50_000);
  const rows: [Wire, string | undefined, string | undefined][] = [
    [answer(1), undefined, 'completed'],
    [{}, 'resp_sensitive_1', 'truncated'],
    [{ id: 'pending', status: 'in_progress', output_text: pad, usage: { input_tokens: 2300 } }, 'resp_sensitive_1', undefined],
    [{ status: 'queued', id: 'later' }, 'resp_sensitive_1', undefined],
    [{ id: 'cancel', status: 'cancelled' }, 'resp_sensitive_1', 'cancelled'],
    [{ id: 'empty', output: [], usage: {} }, 'resp_sensitive_1', undefined],
    [{ id: 'plain', output_text: pad }, 'resp_sensitive_1', undefined],
    [{ id: 'counts', usage: { input_tokens: 2048 } }, 'plain', undefined],
    [{ id: 'tool', output: [{ type: 'function_call', name: 'demo', arguments: '{}' }] }, 'counts', undefined],
    [answer(10, { usage: undefined }), 'tool', 'completed'],
    [answer(11), 'resp_sensitive_10', 'completed'],
  ];
  set((n, _, res) => respond(res, rows[n - 1][0]));
  for (const [i, [reply, expected, outcome]] of rows.entries()) {
    assert.equal(await request(), JSON.stringify(reply));
    assert.equal(received.length, i + 1);
    assert.equal(received[i].prompt_cache_options?.comparison_response_id, expected);
    const log = db.logs().items[0];
    assert.equal(log.outcome, outcome);
    assert.equal(log.statusCode, i === 1 ? 502 : 200);
    if (i === 1) assert.equal(log.retryBlocked, 'uncertain');
  }
  const damaged = 'data: {"type":\n\ndata: ' + JSON.stringify({ type: 'response.completed', response: answer(12) }) + '\n\n';
  const pending = 'data: {"id":"pending","status":"in_progress","output_text":"尚在生成"}\n\ndata: [DONE]\n\n';
  for (const raw of [damaged, pending]) {
    set((_, __, res) => res.writeHead(200, { 'content-type': 'text/event-stream' }).end(raw));
    assert.equal(await request({ stream: true }), raw);
  }
  set((n, _, res) => respond(res, answer(n)));
  await request();
  assert.equal(received[13].prompt_cache_options.comparison_response_id, 'resp_sensitive_11');
  assert.equal(received.length, 14);
});

test('外置会话和压缩边界只限制自动附加，关闭日志亦生效', async t => {
  const { request, received, db, proxy, configure } = await fixture(t);
  const compact = (text: string) => ({ input: [...fixtureInput,
    { type: 'compaction', id: 'same', encrypted_content: text }] });
  const options = { comparison_response_id: 'client', ttl: '30m' };
  for (const logging of [true, false]) {
    if (!logging) await proxy.updateSettings({ ...db.state('proxySettings'), logRequests: false });
    const send = async (extra: Wire, compare = false, mark = false) => {
      const n = received.length;
      await request(extra);
      assert.equal(received.length, n + 1);
      const wire = received[n];
      assert.equal(wire.prompt_cache_key, body.prompt_cache_key);
      assert.deepEqual(wire.conversation, extra.conversation);
      assert.equal(wire.previous_response_id, extra.previous_response_id);
      assert.equal(wire.prompt_cache_options?.comparison_response_id,
        compare ? 'resp_sensitive_' + n : extra.prompt_cache_options?.comparison_response_id);
      assert.equal(!!wire.input[1].content[0].prompt_cache_breakpoint, mark);
      if (!mark) assert.deepEqual(wire.input, extra.input ?? fixtureInput);
    };
    await send({}); await send({}, true, true);
    await send({ conversation: 'conv_a' }); await send({ conversation: { id: 'conv_a' } }, true);
    await send({ conversation: 'conv_b' }); await send({ conversation: {} });
    await send({ conversation: 'conv_b', prompt_cache_options: options });
    await send({}); await send({ prompt: { id: 'pmpt_ref' } }); await send({});
    await send(compact('甲')); await send(compact('甲'), true, true);
    await send(compact('乙')); await send({ previous_response_id: 'resp_sensitive_' + received.length }, true);
    await send({}); await send({}, true, true);
    await send(compact('x'.repeat(2 * 1024 * 1024 + 1))); await send({});
    if (!logging) {
      await configure(false, true);
      await send({}); await send({}, false, true);
      await send({ conversation: 'conv_a' }); await send({}); await send({}, false, true);
    }
  }
  assert.doesNotMatch(JSON.stringify(db.logs()), /conv_[ab]|resp_sensitive_|pmpt_ref/);
});

test('仅追加新消息不算前缀变化，编辑历史、对话分支、超大请求和关闭日志各自独立处理', async t => {
  const { received, request, db, proxy, check, configure } = await fixture(t);
  await check(); await configure(true, true); received.length = 0;
  await request();
  const appended = [...fixtureInput, { role: 'user', content: [{ type: 'input_text', text: '继续' }] }];
  await request({ input: appended });
  assert.ok(!db.logs().items[0].nativeCache!.signals.includes('prefix'));
  assert.equal(db.logs().items[0].nativeCache?.breakpoint, 'added');
  await request({ input: appended, instructions: '完全不同的指令' });
  assert.ok(db.logs().items[0].nativeCache!.signals.includes('prefix'));
  assert.deepEqual(received[2].input, appended);
  await request({ previous_response_id: 'resp_older' });
  assert.equal(db.logs().items[0].nativeCache?.continuity, 'branch');
  assert.equal(received[3].prompt_cache_options, undefined);
  const oversized = { ...body, input: [fixtureInput[1], { role: 'user', content: 'x'.repeat(2 * 1024 * 1024 + 1) }] };
  await request(oversized); assert.equal(db.logs().items[0].nativeCache?.breakpoint, 'skipped');
  await proxy.updateSettings({ ...db.state('proxySettings'), logRequests: false });
  await request(); await request();
  assert.equal(db.logs().total, 5);
  assert.equal(received[5].prompt_cache_options, undefined);
  assert.equal(received[6].prompt_cache_options.comparison_response_id, 'resp_sensitive_6');
  assert.deepEqual(received[6].input[1].content[0].prompt_cache_breakpoint, { mode: 'explicit' });
});

test('用户指定的参数错误或已含用量的错误均不触发重发，检测首步失败及时停止', async t => {
  const { received, request, set, api, check, configure } = await fixture(t);
  await check(); await configure(true, true); received.length = 0;
  await request();
  set((n, _, res) => respond(res, n === 2 ? { error: { code: 'invalid_parameter', param: 'prompt_cache_options.ttl' } }
    : { error: { code: 'invalid_parameter', param: 'prompt_cache_breakpoint', usage: { input_tokens: 1000 } } }, 400));
  await request({ prompt_cache_options: { ttl: '30m' } }, 'private-session', 400);
  assert.equal(received.length, 2); assert.equal((await api())[0].diagnostics, true);
  await request({}, 'private-session', 400);
  assert.equal(received.length, 3);
  set((_, __, res) => respond(res, { error: { message: '私有错误描述不应保存' } }, 403));
  const failed = await check();
  assert.equal(received.length, 4); assert.deepEqual(failed.baseline, { status: 403, problem: 'http' });
  assert.equal(failed.marker, undefined); assert.equal(failed.comparison, undefined);
  assert.doesNotMatch(JSON.stringify(await api()), /私有错误描述|resp_sensitive/);
});

test('HTTP 200 的首帧参数拒绝只恢复一次。拆包、心跳、用户原有配置和过期恢复互不干扰', async t => {
  const { db, received, set, request, api } = await fixture(t);
  const plain = { stream: true, prompt_cache_options: { ttl: '30m', mode: 'implicit' } };
  const denied = { type: 'error', error: { code: 'invalid_parameter', param: 'input[1].content[0].prompt_cache_breakpoint' } };
  const beat = ': 心跳\r\n\r\n';
  const complete = (n: number) => beat + 'data: ' + JSON.stringify({ type: 'response.completed', response: answer(n) }) + '\r\n\r\n';
  set((n, _, res) => {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    if (n !== 2) return res.end(complete(n));
    const buf = Buffer.from(beat + 'event: error\r\ndata: ' + JSON.stringify(denied) + '\r\n\r\n');
    res.write(buf.subarray(0, 4));
    res.write(buf.subarray(4, 21));
    res.end(buf.subarray(21));
  });
  await request(plain);
  assert.equal(await request(plain), complete(3));
  assert.equal(received.length, 3);
  assert.ok(received[1].input[1].content[0].prompt_cache_breakpoint);
  assert.deepEqual(received[2].input, fixtureInput);
  assert.deepEqual(received[2].prompt_cache_options, plain.prompt_cache_options);
  const blocked = (await api())[0];
  assert.equal(blocked.breakpoints, false);
  assert.ok(blocked.resumeAt!.breakpoints! > Date.now() + 23 * 60 * 60_000);
  await request(plain);
  assert.deepEqual(received[3].input, fixtureInput);
  const stored = db.state('nativeCacheProfiles')[0];
  db.setState('nativeCacheProfiles', [{ ...stored, resumeAt: { breakpoints: Date.now() - 1000 } }]);
  assert.equal((await api())[0].breakpoints, true);
  await request(plain); await request(plain);
  assert.equal(received.length, 6);
  assert.ok(received[5].input[1].content[0].prompt_cache_breakpoint);
});

test('后台策略严格限制在原生模型和可靠会话内，已有断点、超长有效期与客户端选择不变', async t => {
  const { p, db, request, received, configure, api } = await fixture(t);
  const sid = sessionFingerprint('same', undefined, {});
  function prepareTwice(provider: Provider, input: Wire) {
    const first = new CacheMonitor(db, {statusCode:200} as ProxyRequestLog, sid, true);
    first.prepare(provider, input);
    const m = new StreamMetrics(performance.now()); m.observe(answer(11)); first.finish(m);
    const again = new CacheMonitor(db, {statusCode:200} as ProxyRequestLog, sid, true);
    return again.prepare(provider, input);
  }
  for (const name of ['gpt-5.4','gpt-4o','claude-opus','gemini-3','kimi-k2']) {
    const sample = { ...body, model:name };
    assert.equal(prepareTwice(p, sample), sample);
  }
  assert.equal(prepareTwice({ ...p, protocol: 'anthropic-messages' }, body), body);
  const ultra = { ...body, service_tier:'ultrafast' };
  assert.equal(prepareTwice(p, ultra), ultra);
  const long = { ...body, prompt_cache_options:{ttl:'12h'} };
  assert.deepEqual(prepareTwice(p, long).input, fixtureInput);
  await configure(false, false);
  await request(); await request();
  assert.equal(received.length, 2);
  assert.equal(received[1].prompt_cache_options, undefined);
  assert.deepEqual(received[1].input, fixtureInput);
  assert.equal((await api())[0].diagnostics, false);
});

test('已经开始生成、未知的流式错误和大帧不触发缓存重放，也不会改变客户端收到的字节', async t => {
  const { received, set, request } = await fixture(t);
  const error = 'data: {"type":"error","code":"invalid_parameter","param":"prompt_cache_options"}\n\n';
  const variants = [
    'data: {"type":"error","error":{"code":"server_error","message":"unsupported prompt_cache_options"}}\n\n',
    'data: {"type":"error","error":{"code":"invalid_parameter","param":"prompt_cache_options","output":[]}}\n\n',
    'data: {"type":"error","status":503,"error":{"code":"invalid_parameter","param":"prompt_cache_options"}}\n\n',
    'data: ' + JSON.stringify({type:'response.output_text.delta',delta:'文'.repeat(70000)}) + '\n\n' + error,
    'data: {"type":"response.created","response":{"id":"private"}}\n\n' + error,
  ];
  let content = '';
  await request({ stream:true });
  set((_, __, res) => { res.writeHead(200, { 'content-type': 'text/event-stream' }); res.end(content); });
  for (const [index, variant] of variants.entries()) {
    content = variant;
    assert.equal(await request({stream:true, max_output_tokens: 128 + index}), variant);
    assert.equal(received.length, index + 2);
  }
});

test('工具清单只换外层编号时不误报或打断稳定前缀，转发保留每个原始编号', async t => {
  const { db, request, received } = await fixture(t);
  const first = { type: 'additional_tools', role: 'developer', tools: [{ type: 'function', name: 'read_note' }] };
  const input = [
    { ...first, id: 'at_first' },
    { type: 'additional_tools', id: 'at_second', role: 'developer', tools: [{ type: 'function', name: 'write_note' }] },
    ...fixtureInput.slice(1),
  ];
  await request({input});
  const changed = [{ ...input[0], id: 'at_rotated' }, { ...input[1], id: 'at_next' }, ...input.slice(2)];
  await request({input:changed});
  const trace = db.logs().items[0].nativeCache!;
  assert.ok(!trace.signals.includes('tools'));
  assert.ok(!trace.signals.includes('prefix'));
  assert.equal(trace.breakpoint, 'added');
  assert.deepEqual(received[1].input.slice(0,2), changed.slice(0,2));
  assert.deepEqual(received[1].input[2].content[0].prompt_cache_breakpoint, { mode:'explicit' });
  assert.equal(received[1].prompt_cache_key, body.prompt_cache_key);
  await request({input:[first, changed[1], ...input.slice(2),
    {role:'user', content:'新增的尾部消息'}]});
  assert.ok(!db.logs().items[0].nativeCache!.signals.some(v => v === 'tools' || v === 'prefix'));
  assert.ok(!Object.hasOwn(received[2].input[0],'id'));
  assert.doesNotMatch(JSON.stringify(db.logs()),/at_rotated|at_next|read_note|write_note/);
});

test('真实工具变化仍可识别，清单内的编号、参数、顺序、增删和顶层工具都参与比较', async t => {
  const { db, request, received } = await fixture(t);
  const a = {type:'function',name:'a',description:'读取文档',parameters:{type:'object',properties:{id:{type:'string'}}}};
  const b = {type:'function',name:'b',id:'field_id'};
  const make = (tools:object[], id:string) => [{type:'additional_tools',role:'developer',id,tools},...fixtureInput.slice(1)];
  const cases = [
    [a,{...b,id:'another_id'}], [{...a,description:'检查文档'},b],
    [{...a,parameters:{type:'object',properties:{id:{type:'integer'}}}},b],
    [b,a], [a], [a,b,{type:'function',name:'c'}],
  ];
  for (const [index,tools] of cases.entries()) {
    const sid='tools-'+index;
    await request({input:make([a,b],'at_1')},sid);
    const input=make(tools,'at_2');
    await request({input},sid);
    assert.ok(db.logs().items[0].nativeCache!.signals.includes('tools'));
    assert.deepEqual(received.at(-1)!.input,input);
  }
  await request({tools:[a,b],input:make([a,b],'at_1')});
  await request({tools:[b,a],input:make([a,b],'at_2')});
  assert.ok(db.logs().items[0].nativeCache!.signals.includes('tools'));
});

test('仅 Astra 缺键时按可靠会话补齐，跨重启稳定，绝不覆盖客户端或让不同会话共用', async t => {
  const { p, db, api } = await fixture(t);
  const main = { ...p, baseUrl: 'https://ai.pukitcore.com/v1' };
  const data = { model, store: false, input: fixtureInput };
  const sid = sessionFingerprint('private-01', 'thread-01', {});
  const create = (session: string | undefined, appType = 'codex') => new CacheMonitor(db,
    { appType, statusCode:200, failoverCount:0 } as ProxyRequestLog, session, true);
  const first = create(sid).prepare(main, data);
  assert.match(first.prompt_cache_key, /^ps_[a-f0-9]{32}$/);
  assert.doesNotMatch(first.prompt_cache_key, /private|thread|fixture/);
  assert.ok(!Object.hasOwn(data, 'prompt_cache_key'));
  const rotated = { ...data, input: [{ ...fixtureInput[0], id: 'at_replaced' }, ...fixtureInput.slice(1)] };
  const current = create(sid).prepare(main, rotated);
  assert.equal(current.prompt_cache_key, first.prompt_cache_key);
  assert.equal(current.input[0].id, 'at_replaced');
  assert.equal(create(sid).prepare(main, { ...rotated, prompt_cache_key:'caller' }).prompt_cache_key, 'caller');
  clearCacheMonitor(db);
  assert.equal(create(sid).prepare(main, data).prompt_cache_key, first.prompt_cache_key);
  assert.equal(create(sid).prepare(main, { ...data, input:'不同的消息' }).prompt_cache_key, first.prompt_cache_key);
  assert.notEqual(create(sessionFingerprint('private-01','thread-02',{})).prepare(main,data).prompt_cache_key, first.prompt_cache_key);
  assert.notEqual(create(sid,'deepseek-harness').prepare(main,data).prompt_cache_key, first.prompt_cache_key);
  assert.notEqual(create(sid).prepare({ ...main, id:'different' },data).prompt_cache_key, first.prompt_cache_key);
  for (const value of ['client-key', '', null]) {
    assert.equal(create(sid).prepare(main,{ ...data, prompt_cache_key:value }).prompt_cache_key,value);
  }
  assert.equal(create(undefined).prepare(main, data).prompt_cache_key, undefined);
  assert.equal(create(sid).prepare(p, data).prompt_cache_key, undefined);
  assert.equal(create(sid).prepare({ ...main, baseUrl:'https://ai.pukitcore.com.other.invalid' }, data).prompt_cache_key, undefined);
  assert.equal(create(sid).prepare({ ...main, phuketGroupId:4 }, data).prompt_cache_key, undefined);
  assert.equal(create(sid).prepare(main, data, true).prompt_cache_key, undefined);
  assert.equal(create(sid).prepare(main, data, false, false).prompt_cache_key, undefined);
  assert.equal(create(sid).prepare(main, { ...data, generate:false }).prompt_cache_key, undefined);
  assert.equal(create(sid).prepare(main, { ...data, model:'gpt-6.2-sol' }).prompt_cache_key, undefined);
  assert.deepEqual(await api(), []);
});

test('显式会话和线程换来源不换键；缺失不同标识、冲突、匿名及 UltraFast 不推断', async t => {
  const { p, db, request, received } = await fixture(t);
  await request({ client_metadata: { thread_id: 't' } }, 's');
  await request({ client_metadata: { session_id: 's' } }, '', 200, { 'thread-id': 't' });
  await request({ client_metadata: { session_id: 's' } }, '', 200, { 'thread-id': 'other' });
  assert.equal(received[1].prompt_cache_options?.comparison_response_id, 'resp_sensitive_1');
  assert.equal(received[2].prompt_cache_options, undefined);

  // 仅构造待发副本，不向真实站点发请求。
  const provider = { ...p, baseUrl: 'https://ai.pukitcore.com/v1' };
  const key = (sid?: string, tid?: string, meta = {}, patch = {}, group = 155) => {
    const log = { appType: 'codex', statusCode: 200 } as ProxyRequestLog;
    const monitor = new CacheMonitor(db, log, sessionFingerprint(sid, tid, meta), true);
    return monitor.prepare({ ...provider, phuketGroupId: group }, { model, input: '合成请求', ...patch }).prompt_cache_key;
  };
  const pair = key('s', 't');
  assert.match(pair, /^ps_[a-f0-9]{32}$/);
  assert.equal(key('s', undefined, { thread_id: 't' }), pair);
  assert.equal(key(undefined, 't', { session_id: 's' }), pair);
  assert.equal(key('s', 't', { session_id: 's', thread_id: 't' }), pair);
  assert.equal(key('s', 's'), key('s'));
  assert.equal(key('s'), key(undefined, undefined, { thread_id: 's' }));
  assert.notEqual(key('s'), pair);
  assert.notEqual(key(undefined, 't'), pair);
  assert.notEqual(key('s', 'other'), pair);
  assert.notEqual(key('other', 't'), pair);
  assert.notEqual(key('s', 't', { thread_id: 's' }), pair);
  assert.equal(key(), undefined);
  assert.equal(key('s', 't', {}, { prompt_cache_key: 'client' }), 'client');
  assert.equal(key('s', 't', {}, { service_tier: 'ultrafast' }), undefined);
  for (const group of [49, 142, 153, 154]) assert.equal(key('s', 't', {}, {}, group), undefined);
  assert.equal(received.length, 3);
});

test('恢复请求保留已被接受的同一会话键，键本身被拒时才移除，不输出任何缓存键', async t => {
  const { p, db, api, configure } = await fixture(t);
  db.updateProvider(p.id, { baseUrl: 'https://ai.pukitcore.com/v1' });
  const current = db.provider(p.id);
  await configure(true, false);
  const data = {model, store:false, input:fixtureInput};
  const sid = sessionFingerprint('private-a',undefined,{});
  const logs: ProxyRequestLog[] = [];
  function begin() {
    const l = {appType:'codex',statusCode:200,failoverCount:0} as ProxyRequestLog;
    logs.push(l); return new CacheMonitor(db,l,sid,true);
  }
  const prev = begin(), key = prev.prepare(current,data).prompt_cache_key;
  const m = new StreamMetrics(performance.now()); m.observe(answer(1)); prev.finish(m);
  const next = begin(), withFields = next.prepare(current,data);
  assert.equal(withFields.prompt_cache_key, key);
  assert.equal(withFields.prompt_cache_options.comparison_response_id,'resp_sensitive_1');
  assert.ok(next.reject({error:{code:'invalid_parameter',param:'prompt_cache_options'}}));
  const restored = next.prepare(current,data);
  assert.deepEqual(restored, { ...data,prompt_cache_key:key });
  const rejected = begin();
  assert.equal(rejected.prepare(current,data).prompt_cache_key,key);
  assert.ok(rejected.reject({error:{code:'unknown_parameter',param:'prompt_cache_key'}}));
  assert.deepEqual(rejected.prepare(current,data),data);
  assert.equal(begin().prepare(current,data).prompt_cache_key,undefined);
  assert.deepEqual((await api())[0].paused,['diagnostics','sessionKey']);
  assert.ok(!JSON.stringify([logs,await api()]).includes(key));
});

test('仅 Astra 仍补齐缓存键，普通缓存读写不能证明支持额外的诊断参数和显式断点', async t => {
  const { p, db, received } = await fixture(t);
  const provider = { ...p, baseUrl:'https://ai.pukitcore.com/v1' };
  const sid = sessionFingerprint(undefined,undefined,{thread_id:'fixed-thread'});
  const data = { model, store:false, input:fixtureInput };
  function run(n:number, written: number) {
    const trace = {appType:'codex',statusCode:200,failoverCount:0} as ProxyRequestLog;
    const m = new CacheMonitor(db,trace,sid,true);
    const wire = m.prepare(provider,data);
    const metrics = new StreamMetrics(performance.now());
    metrics.observe(answer(n,{usage:{input_tokens:2400,output_tokens:5,
      input_tokens_details:{cached_tokens:0,cache_write_tokens:written}}}));
    m.finish(metrics);
    return wire;
  }
  const first = run(1,0), second = run(2,0), third = run(3,1700), fourth = run(4,0);
  assert.equal(received.length,0);
  assert.ok(first.prompt_cache_key);
  for (const v of [second,third,fourth]) assert.equal(v.prompt_cache_key,first.prompt_cache_key);
  for (const v of [second,third,fourth,run(5,0)]) {
    assert.equal(v.prompt_cache_options,undefined);
    assert.deepEqual(v.input,fixtureInput);
  }
});

test('PhuketAI 按线路和模型分别确认缓存扩展，保留原生缓存、客户端自带字段及第三方行为', async t => {
  const { p, db, api, received, configure } = await fixture(t);
  const main = db.updateProvider(p.id, { baseUrl: 'https://ai.pukitcore.com/v1', phuketGroupId: 49 });
  const sid = sessionFingerprint('codex-session', undefined, {});
  function pair(provider: Provider, payload: Wire = body, log = true) {
    clearCacheMonitor(db);
    const begin = () => new CacheMonitor(db,{appType:'codex',statusCode:200,failoverCount:0} as ProxyRequestLog,sid,log);
    const first = begin();
    first.prepare(provider,payload);
    const metrics = new StreamMetrics(performance.now());
    metrics.observe(answer(1)); first.finish(metrics);
    return begin().prepare(provider,payload);
  }
  const scope = cacheScope(main);
  for (const host of ['ai.pukitcore.com','ai.phuketcore.com']) {
    for (const phuketGroupId of [49,142,155]) for (const slug of ['gpt-6.3-astra','gpt-6.2-astra','gpt-6.2-sol','gpt-6.1-terra','gpt-5.6-sol']) {
      const target = { ...main, baseUrl:'https://' + host + '/v1', phuketGroupId };
      const payload = { ...body, model:slug, client_metadata:{ originator:'codex-tui' } };
      for (const log of [true,false]) assert.deepEqual(pair(target,payload,log),payload);
      const explicit = { ...payload, prompt_cache_options:{comparison_response_id:'from-client',ttl:'12h'},
        input:[{role:'developer',content:[{type:'input_text',text:'长内容'.repeat(500),prompt_cache_breakpoint:{mode:'explicit'}}]}] };
      assert.deepEqual(pair(target,explicit),explicit);
    }
  }
  const profile = {providerId:main.id,scope,model,diagnostics:true,breakpoints:true,checkedAt:new Date().toISOString()};
  const proof = {status:200, diagnostic:{type:'cache_hit' as const}};
  db.setState('nativeCacheProfiles',[{...profile,comparison:proof}]);
  const compared = pair(main);
  assert.equal(compared.prompt_cache_options?.comparison_response_id,'resp_sensitive_1');
  assert.deepEqual(compared.input,fixtureInput);
  assert.equal((await api())[0].breakpoints,false);
  db.setState('nativeCacheProfiles',[{...profile,marker:{status:200,input:1800,written:1300}}]);
  const marked = pair(main);
  assert.deepEqual(marked.input[1].content[0].prompt_cache_breakpoint,{mode:'explicit'});
  assert.equal(marked.prompt_cache_options,undefined);
  assert.equal((await api())[0].diagnostics,false);
  for (const comparison of [{status:400,problem:'rejected' as const},{status:200},{status:200,diagnostic:{type:'unavailable' as const}}]) {
    db.setState('nativeCacheProfiles',[{...profile,comparison,marker:{status:200,input:1800,written:1800}}]);
    assert.deepEqual(pair(main),body);
  }
  db.setState('nativeCacheProfiles',[{...profile,comparison:proof,marker:{status:200,input:1800,written:1300}}]);
  for (const provider of [{...main,phuketGroupId:142},{...main,apiKey:'replacement'},{...main,id:'different'}]) {
    assert.deepEqual(pair(provider),body);
  }
  const sol = {...body,model:'gpt-6.2-sol'};
  assert.deepEqual(pair(main,sol),sol);
  await configure(false,false);
  assert.deepEqual(pair(main),body);
  await configure(true,true);
  const activated = pair(main,body,false);
  assert.ok(activated.prompt_cache_options?.comparison_response_id);
  assert.ok(activated.input[1].content[0].prompt_cache_breakpoint);
  assert.deepEqual(pair(main,{ ...body, prompt_cache_options:{mode:'explicit',comparison_response_id:null} }).prompt_cache_options,
    {mode:'explicit',comparison_response_id:null});
  const other = pair({...main,baseUrl:'https://ai.pukitcore.com.example.org/v1'});
  assert.ok(other.prompt_cache_options?.comparison_response_id);
  assert.ok(other.input[1].content[0].prompt_cache_breakpoint);
  assert.equal(received.length,0);
  assert.doesNotMatch(JSON.stringify(await api()),/scope|manual|fixture-credential|resp_sensitive|codex-session/);
});

test('Codex 400 升级不把历史自动暂停当手动开启，显式配置与到期恢复仍有效', async t => {
  const {db,p,api,configure,received}=await fixture(t);
  const provider=db.updateProvider(p.id,{baseUrl:'https://ai.pukitcore.com/v1',phuketGroupId:142});
  const saved={scope:cacheScope(provider),providerId:p.id,model,diagnostics:true,breakpoints:true};
  const effective=async()=>{
    const [row]=await api();
    return [row.diagnostics,row.breakpoints];
  };
  db.setState('nativeCacheProfiles',[saved]);
  assert.deepEqual(await effective(),[false,false]);
  db.setState('nativeCacheProfiles',[{...saved,diagnostics:false,paused:['diagnostics'],resumeAt:{diagnostics:Date.now()-1}}]);
  assert.deepEqual(await effective(),[false,false]);
  db.setState('nativeCacheProfiles',[{...saved,sessionKey:true,breakpoints:false}]);
  assert.deepEqual(await effective(),[true,false]);
  await configure(false,true);
  const [configured]=db.state('nativeCacheProfiles');
  assert.equal(configured.manual,true);
  db.setState('nativeCacheProfiles',[{...configured,breakpoints:false,paused:['breakpoints'],resumeAt:{breakpoints:Date.now()+60_000}}]);
  assert.deepEqual(await effective(),[false,false]);
  db.setState('nativeCacheProfiles',[{...configured,breakpoints:false,paused:['breakpoints'],resumeAt:{breakpoints:Date.now()-1}}]);
  assert.deepEqual(await effective(),[false,true]);
  assert.equal(received.length,0);
});
