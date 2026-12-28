import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { once } from 'node:events';
import fs from 'node:fs';
import http, { type IncomingMessage } from 'node:http';
import type { AddressInfo, Socket } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, test } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { DEFAULT_PROXY_SETTINGS } from '../shared/constants.js';
import type { CreateProviderRequest } from '../shared/types.js';
import { isRecord } from './common.js';
import { SwitchDb } from './db.js';
import { cacheScope } from './nativeCache.js';
import { clearMediaBridgeCaches, findMediaBinary } from './mediaBridge.js';
import { ProxyServer } from './proxyServer.js';
import type { Wire } from './translatedSse.js';
import { acceptWebSocket, connectWebSocket, MAX_WS_MESSAGE, WsHandshakeError, type WebSocketConnection } from './wsCodec.js';

const model = 'gpt-6.2-sol', usage = { input_tokens: 10, input_tokens_details: { cached_tokens: 4 }, output_tokens: 3, total_tokens: 13 };
const cred = () => `fixture-${randomUUID()}`;
const auth = (value: string) => ['Bearer', value].join(' ');
const input = [{ role: 'user', content: 'private user message' }];
const create = (more: Wire = {}) => ({ type: 'response.create', model, input, ...more });
const encode = JSON.stringify;
const end = (id = 'resp_test') => ({ type: 'response.completed', response: { id, status: 'completed', output: [], usage } });
const events = (id: string) => [{ type: 'response.created', response: { id } }, { type: 'response.output_text.delta', delta: 'test' }, end(id)];
const sse = (ev: Wire) => `event: ${ev.type}\r\ndata: ${encode(ev)}\r\n\r\n`;
const addr = (s: http.Server) => `http://127.0.0.1:${(s.address() as AddressInfo).port}`;
const start = (s: http.Server) => new Promise<void>(resolve => s.listen(0, '127.0.0.1', resolve));
const stop = (s: http.Server) => new Promise<void>(resolve => { s.close(() => resolve()); s.closeAllConnections(); });
const oldData = process.env.PHUKET_SWITCH_HOME, oldHome = process.env.PHUKET_SWITCH_USER_HOME;
let root: string, db: SwitchDb, proxy: ProxyServer, servers: http.Server[], failures: unknown[], base: string;
beforeEach(async () => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-ws-')); servers = []; failures = [];
  process.env.PHUKET_SWITCH_HOME = path.join(root, 'db'); process.env.PHUKET_SWITCH_USER_HOME = path.join(root, 'home');
  db = new SwitchDb(); proxy = new ProxyServer(db);
  const probe = http.createServer(); await start(probe); const port = (probe.address() as AddressInfo).port; await stop(probe);
  await proxy.updateSettings({ ...DEFAULT_PROXY_SETTINGS, openaiWebSocket: true, mediaAllowedRoots: [root], port, requestTimeoutMs: 3000 }); base = (await proxy.start()).baseUrl!;
});
afterEach(async () => {
  try { await proxy.stop(); await Promise.all(servers.map(stop)); db.close(); assert.deepEqual(failures, []); }
  finally {
    if (oldData === undefined) delete process.env.PHUKET_SWITCH_HOME; else process.env.PHUKET_SWITCH_HOME = oldData;
    if (oldHome === undefined) delete process.env.PHUKET_SWITCH_USER_HOME; else process.env.PHUKET_SWITCH_USER_HOME = oldHome;
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 5 });
  }
});
type FrameHandler = (ws: WebSocketConnection, frame: Wire, n: number) => Promise<void>;
interface Call { url?: string; headers: http.IncomingHttpHeaders; body: Wire }
async function upstream(options: { frame?: FrameHandler; reject?: number; post?: (call: Call, res: http.ServerResponse) => void } = {}) {
  const posts: Call[] = [], frames: Wire[] = [], upgrades: IncomingMessage[] = [], peers: WebSocketConnection[] = [];
  const s = http.createServer(async (req, res) => {
    try {
      const chunks: Buffer[] = []; for await (const b of req) chunks.push(b);
      const call = { url: req.url, headers: req.headers, body: JSON.parse(Buffer.concat(chunks).toString()) }; posts.push(call);
      if (options.post) options.post(call, res);
      else res.writeHead(200, { 'content-type': 'text/event-stream' }).end(events(`resp_http_${posts.length}`).map(sse).join('') + 'data: [DONE]\n\n');
    } catch (e) { failures.push(e); res.destroy(); }
  });
  s.on('upgrade', (req, socket, head) => {
    upgrades.push(req);
    if (options.reject) { socket.end(`HTTP/1.1 ${options.reject} No upgrade\r\nContent-Length: 0\r\n\r\n`); return; }
    const ws = acceptWebSocket(req, socket as Socket, head); peers.push(ws);
    void (async () => {
      for await (const msg of ws) {
        assert.equal(typeof msg, 'string'); const frame = JSON.parse(String(msg)); frames.push(frame);
        if (options.frame) await options.frame(ws, frame, frames.length);
        else for (const ev of events(`resp_ws_${frames.length}`)) await ws.sendText(encode(ev));
      }
    })().catch(e => { failures.push(e); ws.terminate(); });
  });
  await start(s); servers.push(s);
  return { baseUrl: addr(s) + '/v1', posts, frames, upgrades, peers };
}
function add(baseUrl: string, more: Partial<CreateProviderRequest> = {}, active = true) {
  const p = db.createProvider({ name: 'fixture provider', protocol: 'openai-responses', appType: 'codex', baseUrl, model, ...more, ['apiKey']: more.apiKey ?? cred() });
  if (active) db.setCurrentProvider(p.appType, p.id); return p;
}
const connect = (route = '/v1/responses', headers: Record<string, string> = {}) => connectWebSocket(new URL(base.replace('http:', 'ws:') + route), headers, AbortSignal.timeout(8000));

for (const fallback of [false,true]) test('Codex 压缩后的新窗口不沿用旧握手编号，续接不重放 · '+(fallback?'WS 转 HTTP':'WS'),async()=>{
  const u = await upstream({reject:fallback?426:undefined});
  add(u.baseUrl);
  const id = randomUUID();
  const ws = await connect('/v1/responses',{'session-id':id,'thread-id':id,'x-codex-window-id':id+':0',
    'x-codex-routing-hint':'private-window-0',originator:'codex-tui'});
  const send = (n:number,extra:Wire={})=>turn(ws,{
    store:false, prompt_cache_key:id, input:'窗口轮次 '+n,
    client_metadata:{originator:'codex-tui',session_id:id,thread_id:id,'x-codex-window-id':id+':'+n,
      'x-codex-turn-metadata':JSON.stringify({window_id:id+':'+n,window_number:n,request_kind:'turn'})},
    ...extra,
  });
  const first = await send(0);
  const follow = await send(0,{previous_response_id:first.at(-1)!.response.id,input:'继续执行'});
  assert.equal(follow.at(-1)!.type,'response.completed');
  const after = await send(1);
  await send(1,{previous_response_id:after.at(-1)!.response.id,input:'继续压缩之后的任务'});
  assert.deepEqual(u.upgrades.map(r=>r.headers['x-codex-window-id']),fallback?[id+':0']:[id+':0',id+':1']);
  const upstreamBodies = fallback ? u.posts.map(p=>p.body) : u.frames;
  assert.equal(upstreamBodies.length,4);
  if(fallback) assert.deepEqual(u.posts.map(r=>r.headers['x-codex-window-id']),[0,0,1,1].map(n=>id+':'+n));
  assert.ok(upstreamBodies.every(b=>b.prompt_cache_key===id&&b.client_metadata.originator==='codex-tui'));
  assert.equal(upstreamBodies[2].prompt_cache_options,undefined);
  assert.equal(upstreamBodies[2].previous_response_id,undefined);
  assert.equal((fallback ? u.posts[2] : u.upgrades[1]).headers['x-codex-routing-hint'],undefined);
  assert.ok(db.logs().items[1].nativeCache?.signals.includes('compacted'));
  if(!fallback) assert.equal(upstreamBodies[3].previous_response_id,after.at(-1)!.response.id);
  assert.equal(db.logs().items.length,4);
  assert.ok(db.logs().items.every(l=>l.attempts===1&&l.statusCode===200));
  assert.equal(new Set(db.logs().items.map(l=>l.conversationTag)).size,1);
  assert.doesNotMatch(encode(db.logs()),new RegExp(id+'|private-window-0'));
});

for (const fallback of [false, true]) test('无会话头时按完整请求切换握手，简写续接不串线 · ' + (fallback ? 'WS 转 HTTP' : 'WS'), async () => {
  const u = await upstream({ reject: fallback ? 426 : undefined });
  add(u.baseUrl);
  const ws = await connect('/v1/responses', { 'x-codex-turn-state': 'state-a', 'x-codex-routing-hint': 'hint-a' });
  const send = (id: string) => turn(ws, { input: '独立请求', prompt_cache_key: id, client_metadata: { session_id: id, thread_id: id } });
  const first = await send('thread_a');
  await turn(ws, { previous_response_id: first.at(-1)!.response.id, input: '简写续接' });
  await send('thread_a');
  const next = await send('thread_b');
  await turn(ws, { previous_response_id: next.at(-1)!.response.id, input: '新会话续接' });
  const requests = fallback ? u.posts : u.upgrades;
  assert.deepEqual(requests.map(r => r.headers.session_id), fallback
    ? ['thread_a', 'thread_a', 'thread_a', 'thread_b', 'thread_b'] : ['thread_a', 'thread_b']);
  assert.equal(requests[0].headers['x-codex-routing-hint'], 'hint-a');
  assert.equal(requests[0].headers['x-codex-turn-state'], 'state-a');
  for (const r of requests.filter(r => r.headers.session_id === 'thread_b')) {
    assert.equal(r.headers['x-codex-turn-state'], undefined);
    assert.equal(r.headers['x-codex-routing-hint'], undefined);
  }
  const sent = fallback ? u.posts.map(r => r.body) : u.frames;
  assert.equal(sent.length, 5);
  assert.equal(sent[3].prompt_cache_options?.comparison_response_id, undefined);
  assert.equal(sent[3].prompt_cache_key, 'thread_b');
  assert.equal(sent[4].previous_response_id, next.at(-1)!.response.id);
  await ws.close();
});

test('会话归属复用真实线程身份，跨协议、换窗和简写续接不串账，匿名握手不当作会话',async()=>{
  const u=await upstream(); add(u.baseUrl);
  const session_id='fixture-shared-session', prompt_cache_key='fixture-shared-cache';
  for (const thread_id of ['private-a','private-b']) {
    const res=await fetch(base+'/v1/responses',{method:'POST',
      headers:{'content-type':'application/json','session-id':session_id,'thread-id':thread_id},
      body:encode({model,input,stream:true,prompt_cache_key})});
    assert.equal(res.status,200); await res.text();
  }
  const ws=await connect();
  const identity=(thread_id:string)=>({prompt_cache_key,client_metadata:{session_id,thread_id}});
  for(const body of [
    identity('private-a'),{previous_response_id:'resp_ws_1'},
    identity('private-b'),{previous_response_id:'resp_ws_3'},
    {previous_response_id:'resp_ws_1'},
    {client_metadata:{session_id,thread_id:'private-a','x-codex-window-id':'window-after'}},
    {previous_response_id:'unowned'}, {prompt_cache_key}, {previous_response_id:'resp_ws_8'}, {},
  ]) assert.equal((await turn(ws,body)).at(-1)?.type,'response.completed');
  await ws.close();
  const rows=db.logs().items.reverse(),tags=rows.map(r=>r.conversationTag);
  const [a,b]=tags;
  assert.match(a??'',/^[a-f0-9]{12}$/); assert.match(b??'',/^[a-f0-9]{12}$/);
  assert.notEqual(a,b);
  assert.deepEqual(tags,[a,b,a,a,b,b,a,a,undefined,undefined,undefined,undefined]);
  assert.equal(u.posts.length,2); assert.equal(u.frames.length,10);
  assert.equal(u.frames[4].previous_response_id,'resp_ws_1');
  assert.equal(u.frames[7].prompt_cache_key,prompt_cache_key);
  assert.ok(rows.every(r=>r.attempts===1));
  assert.doesNotMatch(encode(rows),/fixture-shared|private-[ab]|resp_ws_|window-after|unowned/);
});

test('同一会话头和客户端键不能让不同线程共用 WS；预热及缺省字段按明确响应号续接', async () => {
  const u = await upstream(); add(u.baseUrl);
  const ws = await connect('/v1/responses', { session_id: 'group', 'x-codex-routing-hint': 'first-hint' });
  const params = (thread_id: string) => ({ prompt_cache_key: 'shared-key', client_metadata: { session_id: 'group', thread_id } });
  const warm = await turn(ws, { ...params('a'), generate: false, input: '预热' });
  const first = await turn(ws, { previous_response_id: warm.at(-1)!.response.id, input: '第一条' });
  await turn(ws, { previous_response_id: first.at(-1)!.response.id, client_metadata: { session_id: 'group' } });
  assert.equal(u.upgrades.length, 1);
  assert.equal(u.frames[0].prompt_cache_key, 'shared-key');
  assert.equal(u.frames[0].previous_response_id, undefined);
  assert.equal(u.frames[1].previous_response_id, first.at(-1)!.response.id);
  await turn(ws, params('b'));
  assert.equal(u.upgrades.length, 2);
  assert.equal(u.upgrades[1].headers['x-codex-routing-hint'], undefined);
  assert.equal(u.frames[2].prompt_cache_key, 'shared-key');
  assert.equal(u.frames[2].prompt_cache_options?.comparison_response_id, undefined);
  assert.equal(u.posts.length, 0);
  const [b,again,a]=db.logs().items.map(row=>row.conversationTag);
  assert.ok(a && b && a===again && a!==b);
  await ws.close();
});

test('窗口元数据只参与隔离，匿名预热不盖过真实身份，线程冲突不拼接旧历史', async () => {
  const u = await upstream(); enableComparison(u.baseUrl);
  const ws = await connect('/v1/responses', { 'x-codex-routing-hint': 'warm-only' });
  const warm = await turn(ws, { generate: false, input: [] });
  const meta = (n: number) => ({ session_id: 'group', thread_id: 'thread', 'x-codex-window-id': 'group:' + n });
  const first = await turn(ws, { previous_response_id: warm.at(-1)!.response.id, client_metadata: meta(0) });
  const id = first.at(-1)!.response.id;
  const second = await turn(ws, { previous_response_id: id, client_metadata: { thread_id: 'thread' } });
  assert.equal(u.upgrades.length, 2);
  assert.equal(u.upgrades[1].headers.session_id, 'group');
  assert.equal(u.frames[0].previous_response_id, undefined);
  assert.equal(u.frames[1].previous_response_id, id);
  assert.equal(u.frames[1].prompt_cache_options?.comparison_response_id, id);
  const conflict = await turn(ws, { previous_response_id: second.at(-1)!.response.id, client_metadata: { thread_id: 'other' } });
  assert.equal(conflict[0].error?.code, 'previous_response_not_found');
  await turn(ws, { client_metadata: meta(1) });
  assert.equal(u.upgrades.length, 3);
  assert.equal(u.frames.length, 3);
  assert.equal(u.frames[2].prompt_cache_options?.comparison_response_id, undefined);
  for (const req of u.upgrades.slice(1)) {
    assert.equal(req.headers['x-codex-window-id'], undefined);
    assert.equal(req.headers['x-codex-routing-hint'], undefined);
  }
  await ws.close();
});

test('仅有缓存键时真实续接保留握手，完整新轮次重新判断，超长线程不能折叠', async () => {
  const u = await upstream(); add(u.baseUrl);
  const ws = await connect();
  const first = await turn(ws, { prompt_cache_key: 'key-a' });
  await turn(ws, { previous_response_id: first.at(-1)!.response.id, prompt_cache_key: 'key-b' });
  await turn(ws, { prompt_cache_key: 'key-b' });
  for (const suffix of ['a', 'b']) {
    await turn(ws, { client_metadata: { session_id: 'group', thread_id: 'x'.repeat(8192) + suffix } });
  }
  assert.deepEqual(u.upgrades.map(r => r.headers.session_id), ['key-a', 'key-b', 'group', 'group']);
  assert.equal(u.frames.length, 5);
  assert.equal(u.frames[1].prompt_cache_key, 'key-b');
  assert.equal(u.frames[1].previous_response_id, first.at(-1)!.response.id);
  assert.ok(u.frames.every(f => !f.prompt_cache_options?.comparison_response_id));
  const [b,a,...anonymous]=db.logs().items.map(row=>row.conversationTag);
  assert.ok(a && b && a!==b);
  assert.deepEqual(anonymous,[undefined,undefined,undefined]);
  await ws.close();
});

test('Codex 只接收同一会话的合法窗口编号，不复制嵌套元数据到请求头',async()=>{
  const u = await upstream({reject:426}); add(u.baseUrl);
  const id=randomUUID(),initial=id+':0';
  const ws=await connect('/v1/responses',{'session-id':id,'x-codex-window-id':initial});
  for (const [i,bad] of [randomUUID()+':1',id+':1\r\nx-private: test',id+':oops',id+':0:1',id+':99999999999999999999',null].entries()){
    const value=await turn(ws,{input:'轮次 '+i,client_metadata:{session_id:id,'x-codex-window-id':bad,'x-codex-turn-metadata':'敏感内容'}});
    assert.equal(value.at(-1)?.type,'response.completed');
  }
  assert.equal(u.posts.length,6);
  for(const {headers} of u.posts){
    assert.equal(headers['x-codex-window-id'],initial);
    for(const k of ['x-codex-turn-metadata','x-private'])assert.equal(headers[k],undefined);
  }
});
async function next(ws: WebSocketConnection) {
  const text = await ws.readMessage(); assert.equal(typeof text, 'string', 'expected a Responses text frame'); return JSON.parse(text as string) as Wire;
}
async function result(ws: WebSocketConnection) {
  const out: Wire[] = [];
  do { out.push(await next(ws)); } while (!['error','response.completed','response.incomplete','response.failed'].includes(out.at(-1)!.type));
  return out;
}
async function turn(ws: WebSocketConnection, more?: Wire): Promise<Wire[]> { await ws.sendText(encode(create(more))); return result(ws); }

function enableComparison(baseUrl: string) {
  const p = add(baseUrl);
  db.setState('nativeCacheProfiles', [{ scope: cacheScope(p), providerId: p.id, model, diagnostics: true,
    breakpoints: false, checkedAt: new Date().toISOString(), baseline: { status: 200 },
    comparison: { status: 200, diagnostic: { type: 'cache_hit' } } }]);
}

for (const fallback of [false, true]) test('原生诊断沿用真实响应，不比较预热或匿名会话 · ' + (fallback ? 'HTTP 回退' : 'WebSocket'), async () => {
  const u = await upstream({ reject: fallback ? 426 : undefined });
  enableComparison(u.baseUrl);
  const ws = await connect('/v1/responses', { 'session-id': 'private-cache-session' });
  const warm = await turn(ws, { generate: false, input: [], prompt_cache_options: { prewarm: true, ttl: '30m' } });
  assert.equal(u.frames.length + u.posts.length, 0);
  const first = await turn(ws, { previous_response_id: warm.at(-1)!.response.id, store: false });
  const id = first.at(-1)!.response.id;
  assert.equal(id, fallback ? 'resp_http_1' : 'resp_ws_1');
  const second = await turn(ws, { previous_response_id: id, store: false });
  assert.deepEqual(second, events(fallback ? 'resp_http_2' : 'resp_ws_2'));
  const trace = db.logs().items[0].nativeCache!;
  assert.equal(trace.diagnostic, 'sent');
  assert.equal(trace.continuity, fallback ? 'same' : 'linked');
  assert.equal(trace.signals.includes('ws_fallback'), fallback);
  const anon = await connect();
  await turn(anon, { prompt_cache_key: 'shared' }); await turn(anon, { prompt_cache_key: 'shared' });
  const requests = fallback ? u.posts.map(r => r.body) : u.frames;
  assert.equal(requests.length, 4);
  assert.deepEqual(requests[0].prompt_cache_options, { ttl: '30m' });
  assert.deepEqual(requests[1].prompt_cache_options, { comparison_response_id: id });
  assert.equal(requests[1].previous_response_id, fallback ? undefined : id);
  assert.equal(requests[3].prompt_cache_options, undefined);
  assert.doesNotMatch(encode(db.logs()), /private-cache-session|resp_ws_|resp_http_/);
});

for (const fallback of [false, true]) test('工具清单换号后保留上游原文，压缩和定义变更仍分开记录 · ' + (fallback ? 'HTTP 回退' : 'WebSocket'), async () => {
  const u = await upstream({ reject: fallback ? 426 : undefined });
  add(u.baseUrl);
  const ws = await connect('/v1/responses', { session_id: 'tool-list-test' });
  const tools = (id: string, description = '查询项目') => ({
    type: 'additional_tools', role: 'developer', id, tools: [{ type: 'function', name: 'lookup', description }],
  });
  const send = (items: Wire[]) => turn(ws, { input: items, prompt_cache_key: 'client-key', store: false });
  await send([tools('at_before'), ...input]);
  const compressed = [tools('at_after'), { type: 'compaction', id: 'cmp_new', encrypted_content: '模拟摘要' }];
  await send(compressed);
  const signals = db.logs().items[0].nativeCache!.signals;
  assert.ok(!signals.includes('tools'));
  assert.ok(signals.includes('compacted') && signals.includes('prefix'));
  await send([tools('at_after', '查询另一个项目'), compressed[1]]);
  assert.ok(db.logs().items[0].nativeCache!.signals.includes('tools'));
  const requests = fallback ? u.posts.map(r => r.body) : u.frames;
  assert.equal(requests.length, 3);
  assert.deepEqual(requests[1].input, compressed);
  assert.ok(requests.every(r => r.prompt_cache_key === 'client-key'));
});

test('WS 遇明确参数错误仅降级一次，已开始发送时禁止重放', async () => {
  const failure = { type: 'error', status: 400, error: { code: 'invalid_parameter', param: 'prompt_cache_options.comparison_response_id' } };
  const u = await upstream({ frame: async (ws, _, n) => {
    if (n === 5) await ws.sendText(encode({ type: 'response.output_text.delta', delta: '部分回复' }));
    await ws.sendText(encode(n === 2 || n === 5 ? failure : end('resp_' + n)));
  } });
  enableComparison(u.baseUrl);
  const ws = await connect('/v1/responses', { session_id: 'test-ws' });
  await turn(ws);
  assert.deepEqual(await turn(ws), [end('resp_3')]);
  assert.equal(u.frames[1].prompt_cache_options.comparison_response_id, 'resp_1');
  assert.equal(u.frames[2].prompt_cache_options, undefined);
  assert.equal(db.state('nativeCacheProfiles')[0].diagnostics, false);
  db.setState('nativeCacheProfiles', [{ ...db.state('nativeCacheProfiles')[0], diagnostics: true, paused: [] }]);
  await turn(ws);
  const delivered = await turn(ws);
  assert.equal(delivered.length, 2); assert.deepEqual(delivered[1], failure);
  assert.equal(u.frames.length, 5); assert.equal(u.posts.length, 0);
  assert.equal(db.state('nativeCacheProfiles')[0].diagnostics, false);
});

test('WS 回退不能把进行中快照合成的结束事件当成缓存基线', async () => {
  let n = 0;
  const u = await upstream({ reject: 426, post: (_, res) => {
    const item = { id: 'snapshot_' + ++n, output: [], usage, status: n === 2 ? 'in_progress' : 'completed' };
    res.writeHead(200, { 'content-type': 'application/json' }).end(encode(item));
  } });
  enableComparison(u.baseUrl);
  const ws = await connect('/v1/responses', { session_id: 'snapshot' });
  for (let i = 0; i < 3; i++) await turn(ws);
  assert.deepEqual(u.posts.map(p => p.body.prompt_cache_options?.comparison_response_id), [undefined, 'snapshot_1', 'snapshot_1']);
});

test('WS 回退不将本地生成的响应标识当成可比较的上游响应', async () => {
  const u = await upstream({ reject: 426, post: (_, res) => {
    res.writeHead(200, { 'content-type': 'application/json' }).end(encode({ status: 'completed', output: [], usage }));
  } });
  enableComparison(u.baseUrl);
  const ws = await connect('/v1/responses', { session_id: 'test-ws' });
  assert.ok((await turn(ws)).at(-1)?.response?.id);
  await turn(ws);
  assert.equal(u.posts.length, 2);
  assert.equal(u.posts[1].body.prompt_cache_options, undefined);
});

for (const fallback of [false, true]) test(`WS idle timeout renews on streamed ${fallback ? 'HTTP fallback' : 'WebSocket'} events`, async () => {
  const expected = [
    { type: 'response.created', response: { id: 'resp_idle' } },
    ...['a', 'b', 'c'].map(delta => ({ type: 'response.output_text.delta', delta })),
    end('resp_idle'),
  ];
  const u = await upstream({
    reject: fallback ? 426 : undefined,
    frame: async ws => {
      for (const event of expected) { await delay(120); if (ws.isOpen) await ws.sendText(encode(event)); }
    },
    post: async (_call, res) => {
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      for (const event of expected) { await delay(120); res.write(sse(event)); }
      res.end();
    },
  });
  add(u.baseUrl);
  await proxy.updateSettings({ ...proxy.getStatus().settings, requestTimeoutMs: 300 });
  assert.deepEqual(await turn(await connect()), expected);
  assert.equal(u.posts.length, fallback ? 1 : 0);
});

test('WS returns 504 TIMEOUT for a silent provider', async () => {
  const u = await upstream({ frame: async () => {} });
  add(u.baseUrl);
  await proxy.updateSettings({ ...proxy.getStatus().settings, requestTimeoutMs: 250 });
  assert.deepEqual(await turn(await connect()), [{ type: 'error', status: 504, error: { code: 'TIMEOUT', message: 'Provider request timed out.' } }]);
});

test('empty prewarm opens 101 only; two real turns reuse it, strip synthetic ID, preserve real previous_response_id, safe headers and metrics', async () => {
  const u = await upstream(), generated = cred(), p = add(u.baseUrl, { ['apiKey']: generated, name: `Fixture ${generated}` });
  const local = cred(), safe = { 'session-id': 'session', 'thread-id': 'thread', 'x-client-request-id': 'client', 'user-agent': 'codex-fixture', originator: 'fixture' };
  await proxy.updateSettings({ ...proxy.getStatus().settings, requestTimeoutMs: 250 });
  const ws = await connect('/v1/responses/?example=a%2Fb', { ...safe, authorization: auth(local), 'x-openai-actor-authorization': local, 'x-codex-turn-metadata': local, 'openai-beta': 'unrelated_secret', cookie: local });
  const warm = await turn(ws, { input: [], generate: false }); assert.deepEqual(warm.map(e => e.type), ['response.created','response.completed']);
  const r = warm[1].response; assert.equal(r.status, 'completed'); assert.deepEqual(r.output, []); assert.deepEqual(r.usage, { input_tokens: 0, output_tokens: 0, total_tokens: 0 });
  assert.equal(u.upgrades.length, 1); assert.equal(u.upgrades[0].url, '/v1/responses?example=a%2Fb'); assert.equal(u.frames.length + u.posts.length, 0);
  assert.equal(db.logs().total, 0); assert.equal(proxy.getStatus().requestCount, 0);
  await delay(300); // a turn deadline must not expire the warmed connection
  const first = await turn(ws, { previous_response_id: r.id }); assert.deepEqual(first, events('resp_ws_1'));
  assert.ok(!Object.hasOwn(u.frames[0], 'previous_response_id')); assert.ok(!Object.hasOwn(u.frames[0], 'stream'));
  const previous = first.at(-1)?.response?.id; assert.equal(previous, 'resp_ws_1');
  const second = await turn(ws, { previous_response_id: previous }); assert.deepEqual(second, events('resp_ws_2'));
  assert.equal(u.frames[1].previous_response_id, 'resp_ws_1'); assert.deepEqual(u.frames[1].input, input); assert.equal(u.frames[1].type, 'response.create');
  assert.equal(u.upgrades.length, 1); assert.equal(u.posts.length, 0); assert.equal(proxy.getStatus().requestCount, 2);
  const h = u.upgrades[0].headers;
  for (const [k, v] of Object.entries(safe)) assert.equal(h[k], v);
  assert.equal(h.authorization, auth(p.apiKey)); assert.equal(h['openai-beta'], 'responses_websockets=2026-02-06');
  for (const k of ['x-openai-actor-authorization','x-codex-turn-metadata','cookie','sec-websocket-extensions']) assert.equal(h[k], undefined);
  const reopened = new SwitchDb(); try {
    const logs = reopened.logs(); assert.equal(logs.total, 2);
    for (const l of logs.items) {
      assert.equal(l.transport, 'websocket'); assert.equal(l.providerId, p.id); assert.equal(l.statusCode, 200); assert.ok(l.ttftMs != null && l.ttftMs >= 0);
      assert.deepEqual([l.inputTokens, l.cachedTokens, l.outputTokens, l.totalTokens, l.cacheHitRatePct], [10,4,3,13,40]);
    }
    for (const v of [local, generated, input[0].content, 'unrelated_secret']) assert.ok(!encode(logs).includes(v));
  } finally { reopened.close(); }
});

test('non-empty startup_prewarm warms only the socket and preserves input, instructions and tools for the real turn', async () => {
  const u = await upstream({ frame: async (ws, frame) => {
    if (frame.generate !== false) await ws.sendText(encode(end())); // Upstream never answers prewarm frames.
  } });
  add(u.baseUrl);
  const ws = await connect(), tools = [{ type: 'function', name: 'lookup' }];
  const warm = await turn(ws, { generate: false, instructions: 'context', tools, client_metadata: { turn_type: 'startup_prewarm' } });
  assert.deepEqual(warm.map(e => e.type), ['response.created', 'response.completed']);
  const r = warm[1].response;
  assert.deepEqual(r.output, []); assert.deepEqual(r.usage, { input_tokens: 0, output_tokens: 0, total_tokens: 0 });
  assert.equal(u.upgrades.length, 1); assert.equal(u.frames.length + u.posts.length, 0);
  assert.equal(db.logs().total, 0); assert.equal(proxy.getStatus().requestCount, 0);
  assert.deepEqual(await turn(ws, { previous_response_id: r.id, input: 'next' }), [end()]);
  assert.equal(u.upgrades.length, 1); assert.equal(u.frames.length, 1);
  const [frame] = u.frames;
  assert.deepEqual(frame.input, [...input, { role: 'user', content: 'next' }]);
  assert.equal(frame.instructions, 'context'); assert.deepEqual(frame.tools, tools); assert.ok(!Object.hasOwn(frame, 'previous_response_id'));
  assert.equal(db.logs().total, 1); assert.equal(proxy.getStatus().requestCount, 1);
});

test('prewarm history is FIFO bounded and explicit overrides win on translated Messages turns', async () => {
  const u = await upstream({ post: (_call, res) => res.end(encode({ id: 'msg_test', content: [{ type: 'text', text: 'ok' }] })) });
  const p = add(u.baseUrl, { appType: 'claude', protocol: 'anthropic-messages' });
  db.setState('modelRoutes', [{ id: 'warm', enabled: true, sourceClient: 'codex', sourceModel: model, targetProviderId: p.id, targetModel: 'claude-sonnet' }]);
  const ws = await connect(), ids: string[] = [];
  for (let i = 0; i < 9; i++) {
    const warm = await turn(ws, { generate: false, input: `warm${i}`, instructions: 'context', tools: [{ type: 'function', name: 'lookup' }] });
    ids.push(warm[1].response.id);
  }
  assert.equal(u.posts.length, 0); assert.equal(proxy.getStatus().requestCount, 0);
  for (const [i, id] of ids.slice(0, 3).entries()) {
    const out = await turn(ws, { previous_response_id: id, input: 'next', ...(i === 2 ? { instructions: 'new', tools: [] } : {}) });
    if (i === 0) {
      assert.equal(out.at(-1)?.error.code, 'previous_response_not_found');
      assert.equal(u.posts.length, 0);
      continue;
    }
    assert.equal(out.at(-1)?.type, 'response.completed');
    const { messages, system, tools, previous_response_id } = u.posts[i - 1].body;
    assert.deepEqual(messages[0].content.map((part: Wire) => part.text), [`warm${i}`, 'next']);
    assert.deepEqual(system, i === 2 ? [{ type: 'text', text: 'new', cache_control: { type: 'ephemeral' } }] : i === 1 ? [{ type: 'text', text: 'context', cache_control: { type: 'ephemeral' } }] : undefined);
    assert.equal(tools?.[0]?.name, i === 1 ? 'lookup' : undefined); assert.equal(previous_response_id, undefined);
  }
});

test('Fast, UltraFast and Only astra share HTTP routing/rewrite; a provider switch retires its socket and removes stale IDs', async () => {
  const u = await upstream(), normal = add(u.baseUrl), ultra = add(u.baseUrl, { phuketGroupName: 'Pro500 ultrafast' }, false), astra = add(u.baseUrl, { phuketGroupName: 'Only astra' }, false);
  db.setState('fastMode', { ...db.state('fastMode'), routeAstraToOnlyAstra: true });
  const ws = await connect();
  await turn(ws, { model: `${model}--fast`, service_tier: 'default' }); await turn(ws, { model: `${model}--ultrafast`, previous_response_id: 'resp_ws_1' });
  await turn(ws, { model: 'gpt-6.2-astra', service_tier: 'default', previous_response_id: 'resp_ws_2' });
  const lost = await turn(ws, { model: 'gpt-6.2-astra', previous_response_id: 'resp_ws_1' });
  assert.equal(lost[0].error.code, 'previous_response_not_found');
  await turn(ws, { service_tier: 'priority', previous_response_id: 'resp_ws_3' });
  db.setState('fastMode', { ...db.state('fastMode'), routeAstraToOnlyAstra: true, respectClientServiceTier: true });
  await turn(ws, { service_tier: 'default' });
  assert.deepEqual(u.upgrades.map(r => r.headers.authorization), [normal,ultra,astra,normal].map(p => auth(p.apiKey)));
  assert.deepEqual(u.frames.map(f => [f.model, f.service_tier]), [[model,'priority'],[model,'ultrafast'],['gpt-6.2-astra','priority'],[model,'priority'],[model,'default']]);
  assert.ok(u.frames.every(f => !Object.hasOwn(f, 'previous_response_id'))); assert.deepEqual(u.peers.map(w => w.isOpen), [false,false,false,true]);
  const routed = add(u.baseUrl, { appType: 'gpt-native', model: 'routed-model' }, false);
  db.setState('modelRoutes', [{ id: 'alias', enabled: true, sourceClient: 'codex', sourceModel: 'alias', targetProviderId: routed.id, targetModel: 'exact-target' }]);
  await turn(ws, { model: 'alias', previous_response_id: 'resp_ws_5' });
  assert.equal(u.upgrades.at(-1)!.headers.authorization, auth(routed.apiKey)); assert.equal(u.frames.at(-1)!.model, 'exact-target'); assert.equal(u.frames.at(-1)!.previous_response_id, undefined);
});

for (const mode of ['404','426'] as const) test(`${mode}: falls back to HTTP SSE before delivery and remembers the provider for this session`, async () => {
  const u = await upstream({ reject: Number(mode) });
  const p = add(u.baseUrl); const ws = await connect('/v1/responses/?a=1', { 'session-id': 'test-session', 'x-codex-local': 'not-for-upstream' });
  for (const i of [1,2]) assert.deepEqual(await turn(ws), events(`resp_http_${i}`));
  assert.equal(u.upgrades.length, 1); assert.equal(u.frames.length, 0); assert.equal(u.posts.length, 2);
  for (const call of u.posts) {
    assert.equal(call.url, '/v1/responses?a=1'); assert.equal(call.headers.authorization, auth(p.apiKey));
    assert.equal(call.headers.accept, 'text/event-stream'); assert.equal(call.headers['x-codex-local'], undefined); assert.equal(call.headers['session-id'], 'test-session');
    assert.equal(call.body.stream, true); assert.deepEqual(call.body.input, input); assert.equal(call.body.type, undefined); assert.equal(call.body.generate, undefined);
  }
  assert.deepEqual(db.logs().items.map(l => [l.transport, l.upstreamTransport, l.statusCode]), [['websocket','http',200],['websocket','http',200]]);
});

test('上游收到推理请求后静默断开，不盲目重发或改走 HTTP', async () => {
  const u = await upstream({ frame: async (ws, _frame, n) => {
    if (n === 2) return ws.close(1011);
    await ws.sendText(encode(end(`resp_${n}`)));
  } });
  add(u.baseUrl); const ws = await connect();
  assert.deepEqual(await turn(ws), [end('resp_1')]);
  const failure = await turn(ws, { previous_response_id: 'resp_1' });
  assert.equal(failure.at(-1)?.status, 502);
  assert.equal(u.upgrades.length, 1); assert.equal(u.posts.length, 0);
  assert.equal(u.frames.length, 2);
  assert.equal(db.logs().items[0].retryCount, undefined);
});

test('WS 断开后仅在新请求暂用 HTTP，断开重连不丢失选择，原请求不重放，5 分钟后恢复', async t => {
  const realNow = Date.now;
  let offset = 0;
  t.mock.method(Date, 'now', () => realNow() + offset);
  const u = await upstream({ frame: async (ws, _, n) => {
    if (n === 1) return ws.close(1011, 'private close reason');
    await ws.sendText(encode(end('restored')));
  } });
  const p = add(u.baseUrl);
  const ws = await connect();
  const failed = await turn(ws);
  assert.equal(failed[0].status,502);
  assert.equal(failed[0].error.code,'WS_UPSTREAM_INTERRUPTED');
  assert.match(failed[0].error.message,/1011/);
  assert.doesNotMatch(encode([failed,db.logs()]),/private close reason/);
  assert.equal(u.posts.length,0);
  assert.equal(u.frames.length,1);
  await ws.close();

  for (const i of [1,2,3,4,5]) {
    const next = await connect();
    const req = { input: 'new-' + i, service_tier:'priority', prompt_cache_key:'fixed-key' };
    assert.deepEqual(await turn(next,req),events('resp_http_'+i));
    await next.close();
    const post = u.posts.at(-1)!;
    assert.equal(post.body.model,model);
    assert.equal(post.body.service_tier,'priority');
    assert.equal(post.body.prompt_cache_key,'fixed-key');
    assert.equal(post.body.input,req.input);
    assert.equal(post.headers.authorization,auth(p.apiKey));
    const log = db.logs().items[0];
    assert.equal(log.retryCount,undefined);
    assert.equal(log.fallbackReason,'ws_interrupted');
    assert.equal(log.upstreamTransport,'http');
    assert.ok(log.nativeCache?.signals.includes('ws_fallback'));
  }
  assert.equal(u.upgrades.length,1); assert.equal(u.posts.length,5);
  assert.equal(db.state('proxySettings').openaiWebSocket,true);
  offset=301_000;
  assert.deepEqual(await turn(await connect()),[end('restored')]);
  assert.equal(u.upgrades.length,2);
});

test('WS 断线回退隔离不同模型和凭据，且不影响其他供应商', async () => {
  const u = await upstream({frame: async (ws,_,n) => {
    if (n===1) return ws.terminate();
    await ws.sendText(encode(end()));
  }});
  const p = add(u.baseUrl);
  const ws = await connect();
  assert.equal((await turn(ws))[0].status,502);
  assert.deepEqual(await turn(ws,{model:'gpt-6.3-astra'}),[end()]);
  assert.deepEqual(await turn(ws),events('resp_http_1'));
  db.updateProvider(p.id,{apiKey:cred()});
  assert.deepEqual(await turn(ws),[end()]);
  const v = await upstream();
  add(v.baseUrl);
  assert.deepEqual(await turn(ws),events('resp_ws_1'));
  assert.equal(v.posts.length,0);
  assert.equal(u.posts.length,1);
});

test('用户取消后对端关闭归为 499，不触发后续 HTTP 回退', async () => {
  const u = await upstream({frame:async (w,f,n)=>{
    if (f.type === 'response.cancel') return w.close(1000);
    if (n === 1) return w.sendText(encode({type:'response.created', response:{id:'partial'}}));
    await w.sendText(encode(end()));
  }});
  add(u.baseUrl);
  const ws=await connect();
  await ws.sendText(encode(create()));
  assert.equal((await next(ws)).type,'response.created');
  await ws.sendText(encode({type:'response.cancel'}));
  assert.equal((await next(ws)).status,499);
  assert.equal(db.logs().items[0].outcome,'cancelled');
  assert.deepEqual(await turn(ws),[end()]);
  assert.equal(u.posts.length,0);
});

test('已返回部分内容的 WS 断线不重放，下一次 HTTP 续接只展开上次完整历史', async () => {
  const u=await upstream({frame:async (ws,_,n)=>{
    if(n===1) return ws.sendText(encode(end('previous')));
    await ws.sendText(encode({type:'response.output_text.delta',delta:'半段内容'}));
    ws.terminate();
  }});
  add(u.baseUrl);
  const ws=await connect();
  await turn(ws,{ store:false });
  const failed=await turn(ws,{ store:false, previous_response_id:'previous', input:'无法完成的任务' });
  assert.deepEqual(failed.map(v=>v.type),['response.output_text.delta','error']);
  assert.equal(u.posts.length,0);
  assert.deepEqual(await turn(ws,{store:false,previous_response_id:'previous',input:'另一项任务'}),events('resp_http_1'));
  assert.equal(u.posts[0].body.previous_response_id,undefined);
  assert.deepEqual(u.posts[0].body.input,[...input,{role:'user',content:'另一项任务'}]);
  assert.equal(u.frames.length,2);
});

test('上游 1013 无可用账号且未回事件时允许同供应商退至 HTTP', async () => {
  const u = await upstream({frame: async ws => ws.close(1013, 'no available account')});
  add(u.baseUrl);
  const client = await connect('/v1/responses', { 'x-codex-routing-hint': 'old-account', 'x-codex-turn-state': 'old-state' });
  assert.deepEqual(await turn(client), events('resp_http_1'));
  assert.equal(u.frames.length, 1);
  assert.equal(u.posts.length, 1);
  assert.equal(u.posts[0].headers['x-codex-turn-state'], undefined);
  assert.equal(u.posts[0].headers['x-codex-routing-hint'], undefined);
  const log = db.logs().items[0];
  assert.deepEqual([log.upstreamTransport, log.retryCount], ['http', 1]);
});

test('a reconnected WS missing the previous response gets full input once without exposing response.failed', async () => {
  const item = { role: 'assistant', content: 'answer' };
  const u = await upstream({ frame: async (ws, _frame, n) => {
    if (n === 1) {
      await ws.sendText(encode({ type: 'response.output_item.done', item }));
      await ws.sendText(encode(end('prior')));
      return ws.close(1000);
    }
    if (n === 2) return ws.sendText(encode({ type: 'response.failed', response: { error: { status: 400, code: 'previous_response_not_found' } } }));
    await ws.sendText(encode(end()));
  } });
  add(u.baseUrl); const ws = await connect();
  await turn(ws, { store: false });
  await delay(60);
  assert.deepEqual(await turn(ws, { previous_response_id: 'prior', input: 'again' }), [end()]);
  assert.equal(u.frames.length, 3); assert.equal(u.posts.length, 0);
  assert.equal(u.frames[1].previous_response_id, 'prior'); assert.equal(u.frames[2].previous_response_id, undefined);
  assert.deepEqual(u.frames[2].input, [...input, item, { role: 'user', content: 'again' }]);
  assert.equal(db.logs().items[0].retryCount, 1);
});

const unsupportedPrevious = { code: 'invalid_request_error', message: 'previous_response_id requires an OpenAI API-key account for HTTP requests' };
test('HTTP fallback expands cached input after rejection and requests a full resend when history is unavailable', async () => {
  const item = { role: 'assistant', content: 'answer' };
  const u = await upstream({ reject: 426, post: ({ body }, res) => {
    if (body.previous_response_id) return res.writeHead(400).end(encode({ error: unsupportedPrevious }));
    res.writeHead(200, { 'content-type': 'text/event-stream' }).end(sse({ type: 'response.completed', response: { id: 'prior', output: [item] } }));
  } });
  add(u.baseUrl); const ws = await connect();
  await turn(ws, { store: false });
  const out = await turn(ws, { previous_response_id: 'prior', input: 'follow up' });
  assert.deepEqual(out.map(ev => ev.type), ['response.completed']); assert.equal(u.posts.length, 3);
  assert.equal(u.posts[1].body.previous_response_id, 'prior'); assert.equal(u.posts[2].body.previous_response_id, undefined);
  assert.deepEqual(u.posts[2].body.input, [...input, item, { role: 'user', content: 'follow up' }]);
  assert.equal(db.logs().items[0].retryCount, 1); assert.equal(db.logs().items[0].statusCode, 200);
  const missing = await turn(ws, { previous_response_id: 'not_cached' });
  assert.deepEqual(missing, [{ type: 'error', status: 400, error: { code: 'previous_response_not_found', message: '无法续接上轮响应，请使用完整上下文重新发送。' } }]);
  assert.equal(u.upgrades.length, 1); assert.equal(u.posts.length, 4);
});

test('WS 的会话失效报错仅用已知完整历史补发一次，未知历史请求客户端重发', async () => {
  const u = await upstream({ frame: async (ws, frame, n) => {
    const event = frame.previous_response_id
      ? { type: 'error', status: 400, error: { message: 'previous_response_id is not available for this user' } }
      : end('r' + n);
    await ws.sendText(encode(event));
  } });
  add(u.baseUrl); const ws = await connect();
  await turn(ws, { store: false });
  assert.deepEqual(await turn(ws, { previous_response_id: 'r1', input: 'next' }), [end('r3')]);
  assert.deepEqual(u.frames[2].input, [...input, { role:'user', content: 'next' }]);
  assert.equal(u.frames[2].previous_response_id, undefined);
  assert.equal((await turn(ws, { previous_response_id: 'unknown' }))[0].error.code, 'previous_response_not_found');
  assert.equal(u.frames.length, 4);
});

test('WS 换组和故障转移必须带上完整历史，不能转发旧账号路由头或私有响应项', async () => {
  const first = await upstream({frame: async (ws, _, n) => {
    if (n === 1) return ws.sendText(encode({type:'response.completed',response:{...end('a').response,output:[
      {type:'reasoning', encrypted_content:'private'}, {role:'assistant',content:'answer',id:'old'}
    ]}}));
    await ws.sendText(encode({type:'error',status:503,error:{message:'busy'}}));
  }});
  const second = await upstream();
  add(first.baseUrl);
  add(second.baseUrl,{inFailoverQueue:true},false);
  const ws = await connect('/v1/responses',{'x-codex-turn-state':'old-state','x-codex-routing-hint':'old-hint'});
  await turn(ws, {store:false});
  await turn(ws,{store:false,previous_response_id:'a',input:'next'});
  assert.deepEqual(second.frames[0].input,[...input,{role:'assistant',content:'answer'},{role:'user',content:'next'}]);
  assert.equal(second.frames[0].previous_response_id,undefined);
  assert.equal(second.upgrades[0].headers['x-codex-turn-state'],undefined);
  assert.equal(second.upgrades[0].headers['x-codex-routing-hint'],undefined);
  assert.equal(db.logs().items[0].failoverCount,1);
});

test('WS 降级后区分客户端协议、上游协议、请求档位和实际档位', async () => {
  const u = await upstream({ reject:426, post:(_, res) => res.writeHead(200, {'content-type':'text/event-stream'})
    .end(sse({type:'response.completed', response:{...end().response, service_tier:'default'}})) });
  add(u.baseUrl);
  await turn(await connect(), {service_tier:'priority'});
  const log = db.logs().items[0];
  assert.deepEqual([log.transport, log.upstreamTransport, log.serviceTier, log.actualServiceTier, log.outcome],
    ['websocket','http','priority','default','completed']);
});

test('DeepSeek Harness domestic provider skips WS, strips client prefix, and bridges a non-SSE JSON response', async () => {
  const u = await upstream({ post: (_call, res) => res.writeHead(200, { 'content-type': 'application/json' }).end(encode({ id: 'resp_json', status: 'completed', output_text: 'hello', usage })) });
  const p = add(u.baseUrl, { appType: 'deepseek-harness', model: 'deepseek-v4.1-flash' }); const ws = await connect('/deepseek-harness/v1/responses/?n=1');
  await turn(ws, { input: [], generate: false }); assert.equal(u.upgrades.length + u.posts.length, 0);
  const out = await turn(ws, { model: p.model }); assert.deepEqual(out.map(v => v.type), ['response.created','response.output_item.added','response.output_item.done','response.completed']);
  assert.equal(out[2].item.content[0].text, 'hello'); assert.equal(out[3].response.id, 'resp_json'); assert.equal(u.upgrades.length, 0); assert.equal(u.posts[0].url, '/v1/responses?n=1');
  const l = db.logs().items[0]; assert.equal(l.appType, 'deepseek-harness'); assert.equal(l.totalTokens, 13);
  await turn(ws, { model: p.model, store: false });
  await turn(ws, { model: p.model, store: false, previous_response_id: 'resp_json', input: 'follow up' });
  assert.deepEqual(u.posts[2].body.input.map((item: Wire) => item.role), ['user','assistant','user']); assert.equal(u.posts[2].body.previous_response_id, undefined);
});

test('Codex model route to Claude translates Anthropic HTTP SSE into incremental Responses events on the same client WS', async () => {
  const parts = [{ type: 'message_start', message: { id: 'msg_test', usage: { input_tokens: 8, cache_read_input_tokens: 2 } } },
    { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } }, { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: '你好' } },
    { type: 'content_block_stop', index: 0 }, { type: 'message_delta', usage: { output_tokens: 4 }, delta: { stop_reason: 'end_turn' } }, { type: 'message_stop' }];
  const u = await upstream({ post: (_call, res) => { res.writeHead(200, { 'content-type': 'text/event-stream' }); for (const e of parts) res.write(sse(e)); res.end(); } });
  add(u.baseUrl); const p = add(u.baseUrl, { appType: 'claude', protocol: 'anthropic-messages' });
  db.setState('modelRoutes', [{ enabled: true, id: 'test', sourceClient: 'codex', sourceModel: 'alias', targetProviderId: p.id, targetModel: 'claude-sonnet' }]);
  const ws = await connect('/v1/responses/?example=1'); const out = await turn(ws, { model: 'alias', instructions: 'system', tools: [{ type: 'function', name: 'read' }] });
  assert.equal(u.upgrades.length, 0); const [call] = u.posts; assert.equal(call.url, '/v1/messages?example=1'); assert.equal(call.headers['x-api-key'], p.apiKey); assert.equal(call.headers.authorization, undefined);
  assert.equal(call.body.model, 'claude-sonnet'); assert.equal(call.body.stream, true); assert.equal(call.body.messages[0].content[0].text, input[0].content); assert.deepEqual(call.body.system, [{ type: 'text', text: 'system', cache_control: { type: 'ephemeral' } }]);
  assert.equal(out[0].type, 'response.created'); assert.equal(out[0].response.model, 'alias'); assert.equal(out.find(e => e.type === 'response.output_text.delta')?.delta, '你好');
  assert.equal(out.at(-1)!.response.output_text, '你好'); assert.deepEqual(out.map(e => e.sequence_number), out.map((_, i) => i));
  const previous = out.at(-1)!.response.id;
  await turn(ws, { model: 'alias', previous_response_id: previous, input: 'follow up' });
  assert.deepEqual(u.posts[1].body.messages.map((m: Wire) => [m.role, m.content[0].text]), [['user',input[0].content], ['assistant','你好'], ['user','follow up']]);
  const [l] = db.logs().items; assert.equal(l.translatedFrom, 'openai-responses'); assert.equal(l.protocol, 'anthropic-messages'); assert.equal(l.totalTokens, 14); assert.equal(l.cacheHitRatePct, 20);
  const missing = await turn(ws, { model: 'alias', previous_response_id: 'resp_missing' }); assert.equal(missing[0].error.code, 'previous_response_not_found'); assert.equal(u.posts.length, 2);
});

test('pre-delivery hybrid model retry, then 529 failover, without leaking failed attempts to the client', async () => {
  const a = await upstream({ frame: async (ws, _f, n) => ws.sendText(encode({ type: 'error', status: n === 1 ? 503 : 529, error: { message: 'fixture overloaded' } })) });
  const b = await upstream(); add(a.baseUrl); const second = add(b.baseUrl, { inFailoverQueue: true }, false);
  db.setState('fastMode', { ...db.state('fastMode'), strategy: 'hybrid', fastModelMap: { [model]: `${model}-fast` } });
  const ws = await connect(); assert.deepEqual(await turn(ws), events('resp_ws_1'));
  assert.deepEqual(a.frames.map(f => f.model), [`${model}-fast`,model]); assert.equal(a.posts.length + b.posts.length, 0);
  assert.equal(b.frames.length, 1); const l = db.logs().items[0]; assert.equal(l.failoverCount, 1); assert.equal(l.providerId, second.id); assert.equal(l.fastFallback, true);
});

test('pre-delivery HTTP rejection can fail over; mid-stream close never replays a partially delivered turn', async () => {
  const a = await upstream({ reject: 426, post: (_call, res) => res.writeHead(502).end() }); const b = await upstream(); add(a.baseUrl); add(b.baseUrl, { inFailoverQueue: true }, false);
  const ws = await connect(); assert.deepEqual(await turn(ws), events('resp_ws_1')); assert.equal(a.posts.length, 1);
  const partial = await upstream({ frame: async w => { await w.sendText(encode({ type: 'response.output_text.delta', delta: 'once' })); w.terminate(); } }); add(partial.baseUrl);
  const out = await turn(ws); assert.deepEqual(out.map(e => e.type), ['response.output_text.delta','error']); assert.equal(partial.posts.length, 0); assert.equal(b.frames.length, 1);
});

test('WS intercepts retryable error and response.failed frames on the only provider before delivery', async () => {
  const u = await upstream({ frame: async (ws, f, n) => {
    const status = Number(f.input);
    const failure = status === 500 || status === 429
      ? { type: 'response.failed', response: { error: { status, message: 'failed' } } }
      : { type: 'error', status, error: { message: 'busy' } };
    await ws.sendText(encode(n % 2 ? failure : end()));
  } });
  add(u.baseUrl);
  await proxy.updateSettings({ ...proxy.getStatus().settings, requestTimeoutMs: 1500 });
  const ws = await connect();
  for (const status of [503, 429, 500, 504]) {
    assert.deepEqual(await turn(ws, { input: String(status) }), [end()]);
    assert.equal(u.frames.at(-1)?.input, String(status));
    const [log] = db.logs().items;
    assert.equal(log.statusCode, 200); assert.equal(log.retryCount, 1); assert.equal(log.failoverCount, 0);
  }
  assert.equal(u.frames.length, 8); assert.equal(u.posts.length, 0); assert.equal(db.logs().total, 4);
  await proxy.updateSettings({ ...proxy.getStatus().settings, autoRetryCount: 0 });
  assert.deepEqual(await turn(ws, { input: '503' }), [{ type: 'error', status: 503, error: { message: 'busy' } }]);
  assert.equal(u.frames.length, 9); assert.equal(db.logs().items[0].retryCount, undefined);
});

test('WS HTTP fallback spends exactly the configured budget and relays only the final failure', async () => {
  const u = await upstream({ reject: 404, post: (_call, res) => {
    if (u.posts.length === 1) { res.writeHead(503, { 'retry-after': '0' }).end(); return; }
    res.writeHead(429, { 'retry-after': '0' }).end(encode({ error: { code: 'busy', message: `try ${u.posts.length}` } }));
  } });
  add(u.baseUrl);
  assert.deepEqual(await turn(await connect()), [{ type: 'error', status: 429, error: { code: 'busy', message: 'try 3' } }]);
  assert.equal(u.posts.length, 3); assert.equal(u.upgrades.length, 1); assert.equal(db.logs().items[0].retryCount, 2);
});

for (const fallback of [false, true]) test(`等待首字时不重复提交 ${fallback ? 'HTTP fallback' : 'WS'} without leaking a 504`, async t => {
  const old = process.env.PHUKET_SWITCH_FIRST_BYTE_RETRY_MS;
  process.env.PHUKET_SWITCH_FIRST_BYTE_RETRY_MS = '150';
  t.after(() => {
    if (old === undefined) delete process.env.PHUKET_SWITCH_FIRST_BYTE_RETRY_MS;
    else process.env.PHUKET_SWITCH_FIRST_BYTE_RETRY_MS = old;
  });
  const u = await upstream({
    reject: fallback ? 426 : undefined,
    frame: async ws => { await delay(260); await ws.sendText(encode(end())); },
    post: (_call, res) => { setTimeout(() => res.writeHead(200, { 'content-type': 'text/event-stream' }).end(sse(end())), 260); },
  });
  add(u.baseUrl);
  await proxy.updateSettings({ ...proxy.getStatus().settings, requestTimeoutMs: 1500 });
  assert.deepEqual(await turn(await connect()), [end()]);
  assert.equal(u.upgrades.length, 1); assert.equal(u.posts.length + u.frames.length, 1);
  assert.equal(db.logs().items[0].retryCount, undefined); assert.equal(db.logs().items[0].statusCode, 200);
});

test('WS never retries a 503 after the client has received the first event', async () => {
  const first = { type: 'response.created', response: { id: 'partial' } };
  const failure = { type: 'response.failed', response: { error: { status: 503, message: 'interrupted' } } };
  const u = await upstream({ frame: async ws => { await ws.sendText(encode(first)); await ws.sendText(encode(failure)); } });
  add(u.baseUrl);
  assert.deepEqual(await turn(await connect()), [first, failure]);
  assert.equal(u.frames.length, 1); assert.equal(u.posts.length, 0); assert.equal(db.logs().items[0].retryCount, undefined);
});

test('queued creates stay serial while interrupt/cancel reaches the in-flight upstream immediately', async () => {
  const u = await upstream({ frame: async (w, f, n) => {
    await w.sendText(encode(f.type === 'response.create' ? { type: 'response.created', response: { id: `resp_${n}` } } : end(`resp_${n - 1}`)));
  } }); add(u.baseUrl); const ws = await connect();
  await ws.sendText(encode(create())); await ws.sendText(encode(create())); assert.equal((await next(ws)).type, 'response.created');
  await ws.sendText(encode({ type: 'response.interrupt' })); assert.equal((await next(ws)).type, 'response.completed'); assert.equal((await next(ws)).type, 'response.created');
  await ws.sendText(encode({ type: 'response.cancel' })); assert.equal((await next(ws)).type, 'response.completed');
  assert.deepEqual(u.frames.map(f => f.type), ['response.create','response.interrupt','response.create','response.cancel']);
});

test('恢复默认连接时关闭原 WS，两个入口拒绝升级，HTTP 保留流式事件和 Fast 档位', async () => {
  const u = await upstream();
  add(u.baseUrl);
  const ws = await connect();
  const before = proxy.getStatus();
  const { openaiWebSocket, ...legacy } = before.settings;
  assert.equal(openaiWebSocket, true);
  await proxy.updateSettings(legacy);
  await ws.closed;
  assert.equal(proxy.getStatus().startedAt, before.startedAt);
  assert.equal(proxy.getStatus().settings.openaiWebSocket, false);
  for (const route of ['/v1/responses', '/deepseek-harness/v1/responses']) {
    await assert.rejects(connect(route), (e: unknown) => e instanceof WsHandshakeError && e.status === 426);
  }
  const reply = await fetch(base + '/v1/responses', { method: 'POST', headers: { 'content-type': 'application/json' },
    body: encode({ model, input, stream: true, service_tier: 'priority' }) });
  assert.equal(reply.status, 200);
  assert.equal(await reply.text(), events('resp_http_1').map(sse).join('') + 'data: [DONE]\n\n');
  assert.equal(u.upgrades.length, 0);
  assert.equal(u.posts.length, 1);
  assert.equal(u.posts[0].body.service_tier, 'priority');
  assert.equal(db.logs().items[0].upstreamTransport, 'http');
});

test('upgrade guards, local loop prevention, shutdown during a turn, and disabled WS leaves HTTP POST operational', async () => {
  const status = (code: number) => (e: unknown) => e instanceof WsHandshakeError && e.status === code;
  await assert.rejects(connect('/v1/messages'), status(404)); await assert.rejects(connect('/v1/responses', { origin: 'https://untrusted.invalid' }), status(403));
  add(base); const ws = await connect(); const loop = await turn(ws); assert.equal(loop[0].status, 409);
  const u = await upstream({ frame: async w => w.sendText(encode({ type: 'response.created' })) }); add(u.baseUrl);
  await ws.sendText(encode(create())); assert.equal((await next(ws)).type, 'response.created'); await proxy.stop(); await ws.closed; await u.peers[0].closed;
  assert.equal(db.logs().items[0].statusCode, 499); assert.equal(u.posts.length, 0);
  await proxy.updateSettings({ ...proxy.getStatus().settings, openaiWebSocket: false }); await proxy.start();
  await assert.rejects(connect(), status(426));
  const post = await fetch(base + '/v1/responses', { method: 'POST', headers: { 'content-type': 'application/json' }, body: encode({ model, input, stream: true }) });
  assert.equal(post.status, 200); assert.match(await post.text(), /response.completed/); assert.equal(db.logs().items[0].transport, 'http');
});

function localMedia(kind: 'video' | 'audio') {
  const ffmpeg = findMediaBinary('ffmpeg');
  assert.ok(ffmpeg, 'ffmpeg is required to generate the local media fixture');
  const filePath = path.join(root, kind === 'video' ? 'local clip.mp4' : 'local tone.wav');
  const source = kind === 'video'
    ? ['testsrc=size=96x64:rate=10:duration=1', '-c:v', 'libx264', '-pix_fmt', 'yuv420p']
    : ['sine=frequency=440:sample_rate=16000:duration=1'];
  execFileSync(ffmpeg, ['-v', 'error', '-f', 'lavfi', '-i', ...source, filePath], { windowsHide: true });
  return { filePath, input: [{ role: 'user', content: `Describe "${filePath}"` }] };
}

function assertMediaRetry(kind: 'video' | 'audio', filePath: string, native: Wire, compatible: Wire) {
  const before: Wire[] = native.input[0].content;
  const after: Wire[] = compatible.input[0].content;
  assert.deepEqual(after[0], before[0]);
  if (kind === 'video') {
    assert.deepEqual(native.tools, [{ type: 'video_read', execution: 'client' }]);
    assert.ok(before.some(part => part.type === 'input_video_reference' && part.execution === 'client'));
    assert.ok(!compatible.tools?.some((tool: Wire) => tool.type === 'video_read'));
    assert.ok(!after.some(part => part.type === 'input_video_reference'));
    assert.ok(after.filter(part => part.type === 'input_image' && part.image_url.startsWith('data:image/jpeg;base64,')).length > 1);
    assert.ok(after.some(part => part.type === 'input_text' && /Video Frame 1\/\d+ @ 00:00\.0/.test(part.text)));
  } else {
    assert.ok(before.some(part => part.type === 'input_audio' && part.audio_url.startsWith('data:audio/wav;base64,')));
    assert.deepEqual(after.map(part => part.type), ['input_text', 'input_text']);
    assert.ok(after[1].text.includes(filePath));
    assert.match(after[1].text, /pcm_s16le.*16000 Hz/);
  }
}

test('WS 已明确拒绝并切换路由后，简写续接复用实际成功的握手，不带回旧会话头', async context => {
  context.after(clearMediaBridgeCaches);
  const media = localMedia('audio');
  const u = await upstream({ frame: async (socket, _frame, n) => {
    const reply = n === 1 ? { type: 'error', status: 400, error: { message: 'Audio input is not supported by this model.' } }
      : end('rotate-' + n);
    await socket.sendText(encode(reply));
  } });
  add(u.baseUrl);
  const ws = await connect('/v1/responses', { session_id: 'original', 'x-codex-routing-hint': 'original-hint' });
  assert.deepEqual(await turn(ws, { input: media.input }), [end('rotate-2')]);
  assert.deepEqual(await turn(ws, { previous_response_id: 'rotate-2' }), [end('rotate-3')]);
  assert.equal(u.upgrades.length, 2);
  assert.ok(u.upgrades[1].headers['session-id']);
  assert.equal(u.upgrades[1].headers.session_id, undefined);
  assert.equal(u.upgrades[1].headers['x-codex-routing-hint'], undefined);
  assert.equal(u.frames[2].previous_response_id, 'rotate-2');
  await ws.close();
});

for (const kind of ['video', 'audio'] as const) {
  const error = kind === 'video'
    ? { code: 'invalid_request_error', message: 'Unsupported tool type: video_read' }
    : { code: 'codex_unsupported_capability', message: 'Capability unavailable' };

  test(`WS retries rejected local ${kind} in compatibility mode and keeps the same client session usable`, async context => {
    context.after(clearMediaBridgeCaches);
    const media = localMedia(kind);
    const provider = await upstream({ frame: async (socket, _frame, attempt) => {
      if (attempt === 1) {
        await socket.sendText(encode({ type: 'response.created', response: { id: 'resp_rejected' } }));
        await socket.sendText(encode({ type: 'error', status: 400, error }));
        return;
      }
      for (const event of events(`resp_media_${attempt}`)) await socket.sendText(encode(event));
    } });
    add(provider.baseUrl);
    const client = await connect();
    assert.deepEqual(await turn(client, { input: media.input }), events('resp_media_2'));
    assert.equal(provider.frames.length, 2);
    assertMediaRetry(kind, media.filePath, provider.frames[0], provider.frames[1]);
    const log = db.logs().items[0];
    assert.equal(log.statusCode, 200);
    assert.equal(log.retryCount, 1);
    assert.equal(log.transport, 'websocket');

    assert.deepEqual(await turn(client, { previous_response_id: 'resp_media_2' }), events('resp_media_3'));
    assert.equal(provider.frames[2].previous_response_id, 'resp_media_2');
    assert.deepEqual(provider.frames[2].input, input);
    assert.ok(!provider.frames[2].tools?.some((tool: Wire) => tool.type === 'video_read'));
    assert.deepEqual(await turn(client, { previous_response_id: 'resp_media_3', input: media.input }), events('resp_media_4'));
    assert.equal(provider.frames.length, 4);
    assertMediaRetry(kind, media.filePath, provider.frames[0], provider.frames[3]);
    assert.equal(provider.posts.length, 0);
    await client.close();
  });

  test(`HTTP /v1/responses retries local ${kind} after a capability 400 and returns only the successful response`, async context => {
    context.after(clearMediaBridgeCaches);
    const media = localMedia(kind);
    const expected = end('resp_http_media').response;
    const provider = await upstream({ post: (_call, response) => {
      const first = provider.posts.length === 1;
      response.writeHead(first ? 400 : 200, { 'content-type': 'application/json' }).end(encode(first ? { error } : expected));
    } });
    add(provider.baseUrl);
    const response = await fetch(base + '/v1/responses', {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: encode({ model, input: media.input, stream: false }),
    });
    assert.equal(response.status, 200);
    assert.deepEqual(await response.json(), expected);
    assert.deepEqual(provider.posts.map(call => call.url), ['/v1/responses', '/v1/responses']);
    assertMediaRetry(kind, media.filePath, provider.posts[0].body, provider.posts[1].body);
    const log = db.logs().items[0];
    assert.equal(log.statusCode, 200);
    assert.equal(log.retryCount, 1);
    assert.equal(log.transport, 'http');
  });
}

test('WS /v1/responses (native WS + HTTP SSE fallback) passes video_read, input_video_reference, input_audio and video_* call events verbatim and drops oversized history cleanly', async () => {
  assert.equal(MAX_WS_MESSAGE, 128 * 1024 * 1024);
  const vmCall = { id: 'vmc_1', type: 'video_metadata_call', call_id: 'call_vm_1', execution: 'client', video_id: 'vid_ws_1' };
  const vrCall = {
    id: 'vrc_1', type: 'video_read_call', call_id: 'call_vr_1', execution: 'client', status: 'completed',
    video_id: 'vid_ws_1', start_seconds: 0, end_seconds: 4, modalities: ['frames', 'audio'], compression: 0.5,
    frames: { fps: 2, crop: { x: 0, y: 0, width: 640, height: 360 }, size: { width: 320, height: 180 } },
  };
  const srvOutput = {
    id: 'vrco_srv_1', type: 'video_read_call_output', call_id: 'call_srv_vr', execution: 'server', status: 'completed',
    output: {
      frames: [{ timestamp_seconds: 1, image_url: 'data:image/jpeg;base64,/9j/4AAQ' }],
      audio: { start_seconds: 0, audio_url: 'data:audio/pcm;base64,AAAA//8=' },
    },
  };
  const mediaTools = [{ type: 'video_read', execution: 'client' }];
  const mediaInput = [{
    role: 'user',
    content: [
      { type: 'input_video_reference', execution: 'client', video_id: 'vid_ws_1' },
      { type: 'input_audio', audio_url: 'data:audio/wav;base64,UklGRg==', format: { type: 'audio/wav' } },
    ],
  }];
  const vmOutput = [{
    type: 'video_metadata_call_output',
    call_id: 'call_vm_1',
    execution: 'client',
    output: { duration_seconds: 10, width: 1280, height: 720, has_audio: true, source_fps: 30 },
  }];
  const vrOutput = [{
    type: 'video_read_call_output',
    call_id: 'call_vr_1',
    execution: 'client',
    status: 'completed',
    output: {
      frames: [{ timestamp_seconds: 0, image_url: 'data:image/png;base64,iVBORw0KGgo=' }],
      audio: { start_seconds: 0, audio_url: 'data:audio/wav;base64,UklGRg==' },
    },
  }];

  // 1. Native WS upstream round-trip (client video_read + input_audio)
  const nativeUpstream = await upstream({
    frame: async (w, _f, n) => {
      const item = n === 1 ? vmCall : n === 2 ? vrCall : srvOutput;
      for (const ev of [
        { type: 'response.created', response: { id: `resp_vid_ws_${n}` } },
        { type: 'response.output_item.added', item, output_index: 0 },
        { type: 'response.output_item.done', item, output_index: 0 },
        { type: 'response.completed', response: { id: `resp_vid_ws_${n}`, status: 'completed', output: [item], usage } },
      ]) await w.sendText(encode(ev));
    },
  });
  add(nativeUpstream.baseUrl, { model: 'gpt-6.3-astra' });
  const ws = await connect();
  const t1 = await turn(ws, { model: 'gpt-6.3-astra', tools: mediaTools, input: mediaInput });
  assert.deepEqual(nativeUpstream.frames[0].tools, mediaTools);
  assert.deepEqual(nativeUpstream.frames[0].input, mediaInput);
  assert.deepEqual(t1.find(e => e.type === 'response.output_item.done')?.item, vmCall);

  const t2 = await turn(ws, { model: 'gpt-6.3-astra', tools: mediaTools, previous_response_id: 'resp_vid_ws_1', input: vmOutput });
  assert.equal(nativeUpstream.frames[1].previous_response_id, 'resp_vid_ws_1');
  assert.deepEqual(nativeUpstream.frames[1].input, vmOutput);
  assert.deepEqual(t2.find(e => e.type === 'response.output_item.done')?.item, vrCall);

  const t3 = await turn(ws, { model: 'gpt-6.3-astra', tools: mediaTools, previous_response_id: 'resp_vid_ws_2', input: vrOutput });
  assert.deepEqual(nativeUpstream.frames[2].input, vrOutput);
  assert.deepEqual(t3.find(e => e.type === 'response.output_item.done')?.item, srvOutput);
  await ws.close();

  // 2. HTTP SSE fallback (WS rejected with 426) + oversized (>32 MiB) media turn safely drops this.last
  const httpFallback = await upstream({
    reject: 426,
    post: (_call, res) => {
      const n = httpFallback.posts.length;
      const evs = [
        { type: 'response.created', response: { id: `resp_fb_${n}` } },
        { type: 'response.output_item.done', item: n === 1 ? vmCall : vrCall, output_index: 0 },
        { type: 'response.completed', response: { id: `resp_fb_${n}`, status: 'completed', output: [n === 1 ? vmCall : vrCall], usage } },
      ];
      res.writeHead(200, { 'content-type': 'text/event-stream' }).end(evs.map(sse).join('') + 'data: [DONE]\n\n');
    },
  });
  add(httpFallback.baseUrl, { model: 'gpt-6.3-astra' });
  const wsFb = await connect();

  // Small store:false turn caches this.last, followed by >32 MiB inline audio turn that exceeds historyLimit (32 MiB)
  const fb1 = await turn(wsFb, {
    model: 'gpt-6.3-astra',
    store: false,
    tools: [{ type: 'video_read', execution: 'server' }],
    input: [{ role: 'user', content: [{ type: 'input_video_reference', execution: 'server', file_id: 'file_srv_9' }] }],
  });
  assert.deepEqual(fb1.find(e => e.type === 'response.output_item.done')?.item, vmCall);
  assert.deepEqual(httpFallback.posts[0].body.tools, [{ type: 'video_read', execution: 'server' }]);

  const bigAudio = 'data:audio/wav;base64,' + 'A'.repeat(32 * 1024 * 1024 + 4096);
  const bigTurnInput = [{ role: 'user', content: [{ type: 'input_audio', audio_url: bigAudio, format: { type: 'audio/wav' } }] }];
  const fb2 = await turn(wsFb, { model: 'gpt-6.3-astra', store: false, input: bigTurnInput });
  assert.deepEqual(fb2.find(e => e.type === 'response.output_item.done')?.item, vrCall);
  assert.equal(httpFallback.posts[1].body.input[0].content[0].audio_url.length, bigAudio.length);

  // Subsequent turn after oversized turn must NOT have corrupted/stale history injected
  const followUp = [{ role: 'user', content: 'after big audio' }];
  const fb3 = await turn(wsFb, { model: 'gpt-6.3-astra', store: false, previous_response_id: 'resp_fb_2', input: followUp });
  assert.equal(fb3.at(-1)!.type, 'response.completed');
  assert.deepEqual(httpFallback.posts[2].body.input, followUp);
  assert.equal(httpFallback.posts[2].body.previous_response_id, 'resp_fb_2');
  await wsFb.close();
});

test('WS HTTP fallback preserves sanitized upstream 400 error details (video_read / audio unsupported) without leaking keys', async () => {
  const secretKey = cred();
  let call = 0;
  const u = await upstream({
    reject: 426,
    post: (_req, res) => {
      call++;
      res.writeHead(400, { 'content-type': 'application/json' });
      if (call === 1) {
        res.end(encode({ error: { type: 'invalid_request_error', message: `Unsupported tool type: video_read for ${secretKey}` } }));
      } else {
        res.end(encode({ error: { code: 'invalid_value', type: 'invalid_request_error', message: 'Audio input is not supported by this model.' } }));
      }
    },
  });
  add(u.baseUrl, { model: 'gpt-6.3-astra', ['apiKey']: secretKey });
  const ws = await connect();
  const e1 = await turn(ws, { model: 'gpt-6.3-astra', tools: [{ type: 'video_read', execution: 'client' }] });
  assert.equal(e1[0].type, 'error');
  assert.equal(e1[0].status, 400);
  assert.equal(e1[0].error.code, 'invalid_request_error');
  assert.match(e1[0].error.message, /Unsupported tool type: video_read/);
  assert.ok(!JSON.stringify(e1[0]).includes(secretKey), 'provider API key must be redacted from WS error frame');

  const e2 = await turn(ws, { model: 'gpt-6.3-astra', input: [{ role: 'user', content: [{ type: 'input_audio', audio_url: 'data:audio/mpeg;base64,SUQz' }] }] });
  assert.equal(e2[0].type, 'error');
  assert.equal(e2[0].status, 400);
  assert.equal(e2[0].error.code, 'invalid_value');
  assert.match(e2[0].error.message, /Audio input is not supported by this model\./);
  assert.doesNotMatch(encode(db.logs()),/Unsupported tool type|Audio input is not supported|SUQz/);
  assert.ok(!encode(db.logs()).includes(secretKey));
  await ws.close();
});

const postResponse = async (body: Wire, headers: Record<string,string> = {}) => {
  const res = await fetch(base + '/v1/responses', {
    method:'POST', headers:{'content-type':'application/json',...headers},
    body:encode({model,input,...body}), signal:AbortSignal.timeout(8000),
  });
  return {status:res.status,raw:await res.text()};
};

for (const route of ['HTTP','WS','WS 转 HTTP']) {
  test(route + ' 的 502 携带用量和部分输出时不自动重试、回退 Fast 或切换供应商，但允许客户端重发', async () => {
    const failure = { type:'response.failed',status:502, response:{status:'failed',error:{code:'server_error'},usage,
      output:[{type:'message',content:[{type:'output_text',text:'部分结果'}]}]} };
    const u = await upstream({
      reject:route === 'WS 转 HTTP' ? 426 : undefined,
      frame:async ws=>ws.sendText(encode(failure)),
      post:(_,res)=>res.writeHead(502,{'content-type':'application/json'}).end(encode(failure)),
    });
    const backup = await upstream();
    add(u.baseUrl); add(backup.baseUrl,{inFailoverQueue:true},false);
    db.setState('fastMode',{...db.state('fastMode'),strategy:'hybrid',fastModelMap:{[model]:model+'-fast'}});
    const headers = {session_id:'same', 'x-client-request-id':'key-test'};
    if (route === 'HTTP') {
      const result = await postResponse({service_tier:'priority'},headers);
      assert.equal(result.status,502);
      assert.equal(result.raw,encode(failure));
    } else {
      const result = await turn(await connect('/v1/responses',headers), {service_tier:'priority'});
      assert.match(result.at(-1)!.type,/error|response.failed/);
    }
    const log = db.logs().items[0];
    assert.equal(log.inputTokens,10); assert.equal(log.outputTokens,3);
    assert.equal(log.retryBlocked,'result'); assert.equal(log.attempts,1);
    assert.equal(log.retryCount ?? 0,0);
    assert.equal((await postResponse({service_tier:'priority'},headers)).status,502);
    assert.equal(db.logs().items[0].outcome,'failed');
    const changedId = await postResponse({service_tier:'priority',input:[{content:'private user message',role:'user'}]},
      {...headers,'x-client-request-id':'different-on-reconnect'});
    assert.equal(changedId.status,502);
    assert.equal(u.posts.length + u.frames.length,3);
    assert.equal(backup.posts.length + backup.frames.length,0);
  });

  test(route + ' 的 Fast 后缀回退与自动重试共用同一个限额',async()=>{
    const failure = {type:'error',status:503,error:{message:'模拟服务忙'}};
    const u = await upstream({
      reject:route === 'WS 转 HTTP' ? 404 : undefined,
      frame:async ws=>ws.sendText(encode(failure)),
      post:(_,res)=>res.writeHead(503,{'retry-after':'0','content-type':'application/json'}).end(encode(failure)),
    });
    add(u.baseUrl);
    db.setState('fastMode',{...db.state('fastMode'),strategy:'hybrid',fastModelMap:{[model]:model+'-fast'}});
    for (const n of [0,1,2]) {
      await proxy.updateSettings({...proxy.getStatus().settings,autoRetryCount:n});
      const start = u.posts.length + u.frames.length;
      if (route === 'HTTP') assert.equal((await postResponse({service_tier:'priority'})).status,503);
      else await turn(await connect(), {service_tier:'priority'});
      const log = db.logs().items[0];
      assert.equal(u.posts.length+u.frames.length-start,n+1);
      assert.equal(log.retryCount ?? 0,n);
      assert.equal(log.fastFallback,n>0);
      assert.equal(log.attempts,n+1);
      assert.deepEqual(log.retryEvents?.map(e=>e.reason) ?? [],['fast','retry'].slice(0,n));
    }
  });
}

test('同一幂等键、会话和内容允许跨 HTTP 和 WS 并发提交，成功后也可以立刻重发',async()=>{
  let ready!:()=>void, release!:()=>void;
  const first = new Promise<void>(resolve=>{ ready=resolve; });
  const go = new Promise<void>(resolve=>{ release=resolve; });
  const u = await upstream({post:(_,res)=>{
    ready();
    void go.then(()=>res.writeHead(200,{'content-type':'application/json'}).end(encode(end().response)));
  }});
  add(u.baseUrl);
  const headers = {session_id:'session-private','idempotency-key':'request-private'};
  const pending = postResponse({stream:false},headers);
  await first;
  try {
    const peer = await turn(await connect('/v1/responses',headers));
    assert.equal(peer.at(-1)?.type,'response.completed');
    assert.equal(u.frames.length,1);
  } finally { release(); }
  assert.equal((await pending).status,200);
  assert.equal((await postResponse({},headers)).status,200);
  assert.equal((await postResponse({input:'不同消息'},headers)).status,200);
  assert.equal((await postResponse({},{...headers,session_id:'other'})).status,200);
  for (let i=0;i<2;i++) assert.equal((await postResponse({},{session_id:'session-private'})).status,200);
  assert.equal(u.posts.length,6);
  assert.doesNotMatch(encode(db.logs()),/request-private|session-private|private user message|不同消息/);
});

test('拒绝体未结束或过大时禁止重发，不阻塞正常客户端',async()=>{
  const u = await upstream({reject:404,post:(_,res)=>{
    res.writeHead(503,{'content-type':'application/json','retry-after':'0'});
    if (u.posts.length===1) { res.flushHeaders(); return; }
    res.end(encode({error:{message:'x'.repeat(270000)}}));
  }});
  add(u.baseUrl);
  for (let n=1;n<=2;n++) {
    const ev = (await turn(await connect(),{input:'模拟消息'+n}))[0];
    assert.equal(ev.status,503);
    assert.equal(u.posts.length,n);
    assert.equal(db.logs().items[0].retryBlocked,'uncertain');
  }
});

test('仅有结束标记不能冒充成功。有效文本与工具输出仍兼容旧流式接口，并区分客户端、发出和上游档位',async()=>{
  const done = 'data: [DONE]\n\n';
  const entries = [done,sse({type:'response.created',response:{id:'r'}})+done,
    sse({type:'response.output_text.delta',delta:'文本'})+done,
    sse({type:'response.output_item.done',item:{type:'function_call'}})+done,
    sse({type:'response.completed',response:{...end().response,service_tier:'default'}})+done];
  const u = await upstream({post:(_,res)=>{
    if (u.posts.length>entries.length) res.writeHead(200,{'content-type':'text/html'}).end('<html>异常</html>');
    else res.writeHead(200,{'content-type':'text/event-stream'}).end(entries[u.posts.length-1]);
  }});
  add(u.baseUrl);
  for (const [i,entry] of entries.entries()) {
    const result = await postResponse({stream:true,service_tier:'default'});
    assert.equal(result.raw,entry);
    const log = db.logs().items[0];
    assert.equal(log.outcome,i<2?'truncated':'completed');
    assert.equal(log.statusCode,i<2?502:200);
    assert.equal(!!log.streamInterrupted,i<2);
    assert.equal(log.clientServiceTier,'default');
    assert.equal(log.serviceTier,'priority');
    assert.equal(u.posts[i].body.service_tier,'priority');
    if (i===entries.length-1) assert.equal(log.actualServiceTier,'default');
  }
  assert.equal((await postResponse({})).status,502);
  assert.equal(u.posts.length,entries.length+1);
});

for (const via of ['HTTP','WS','WS 转 HTTP']) test(via+' 首字前超时不会自行重放，客户端再次提交后仍能收到真实超时',async()=>{
  const u = await upstream({reject:via === 'WS 转 HTTP'?426:undefined,frame:async()=>{},post:()=>{}});
  add(u.baseUrl);
  await proxy.updateSettings({...proxy.getStatus().settings,requestTimeoutMs:280});
  const headers = {session_id:'timeout-test','x-client-request-id':'before-timeout'};
  const status = via === 'HTTP' ? (await postResponse({},headers)).status :
    (await turn(await connect('/v1/responses',headers)))[0].status;
  assert.equal(status,504); assert.equal(db.logs().items[0].retryBlocked,'uncertain');
  const repeat = await postResponse({},{...headers,'x-client-request-id':'after-timeout'});
  assert.equal(repeat.status,504); assert.equal(u.posts.length+u.frames.length,2);
});

for (const phase of ['首包前', '已收到部分内容'] as const) {
  test('HTTP 停止后立即重发相同内容 · ' + phase, async () => {
    let accept!: () => void;
    const accepted = new Promise<void>(resolve => { accept = resolve; });
    const u = await upstream({ post: (_, res) => {
      if (u.posts.length === 1) {
        if (phase === '已收到部分内容') res.writeHead(200, {'content-type':'text/event-stream'}).write(sse(events('partial')[1]));
        accept();
        return;
      }
      res.writeHead(200, {'content-type':'text/event-stream'}).end(sse(end('second')));
    } });
    add(u.baseUrl);
    const first = new AbortController();
    const headers = { session_id:'stop-session', 'x-client-request-id':'first' };
    const pending = fetch(base + '/v1/responses', {
      method:'POST', headers:{'content-type':'application/json', ...headers},
      body:encode({model,input,stream:true}), signal:first.signal,
    });
    await accepted;
    if (phase === '已收到部分内容') {
      const chunk = await (await pending).body!.getReader().read();
      assert.match(new TextDecoder().decode(chunk.value), /response.output_text.delta/);
    }
    first.abort();
    await pending.catch(() => {});
    const second = await postResponse({stream:true}, {...headers,'x-client-request-id':'second'});
    assert.equal(second.status, 200, second.raw);
    assert.match(second.raw, /response.completed/);
    assert.equal(u.posts.length, 2);
    assert.equal(db.logs().items.filter(l=>l.statusCode === 499).length, 1);
  });
}

for (const mode of ['WS 关闭', 'WS 确认取消', 'WS 转 HTTP'] as const) {
  test('WS 停止后立即重发相同内容 · ' + mode, async () => {
    let creates=0;
    const u=await upstream({
      reject: mode==='WS 转 HTTP' ? 426 : undefined,
      frame: async (w,f) => {
        if (f.type==='response.cancel') {
          if (mode==='WS 关闭') return w.close(1000);
          return w.sendText(encode({type:'response.cancelled',response:{id:'partial',status:'cancelled',usage}}));
        }
        await w.sendText(encode(++creates===1?events('partial')[1]:end('second')));
      },
      post: (_,res) => {
        res.writeHead(200,{'content-type':'text/event-stream'});
        if (++creates===1) res.write(sse(events('partial')[1]));
        else res.end(sse(end('second')));
      },
    });
    add(u.baseUrl);
    const ws=await connect('/v1/responses', {session_id:'stop-session','x-client-request-id':'ws-connection'});
    await ws.sendText(encode(create()));
    assert.equal((await next(ws)).type,'response.output_text.delta');
    await ws.sendText(encode({type:'response.cancel'}));
    await ws.sendText(encode(create()));
    const cancelled=await next(ws);
    if (mode==='WS 确认取消') assert.equal(cancelled.type,'response.cancelled');
    else assert.equal(cancelled.status,499);
    const second=await next(ws);
    assert.equal(second.type,'response.completed',encode(second));
    assert.equal(second.response.id,'second');
    assert.equal(creates,2);
  });
}

test('WS 上游未确认停止时结束旧连接，排队的新请求仍可继续且不重放旧请求', async () => {
  let creates = 0;
  const u = await upstream({frame: async (ws,frame) => {
    if (frame.type !== 'response.create') return;
    if (++creates === 1) return ws.sendText(encode(events('pending')[1]));
    await ws.sendText(encode(end('new')));
  }});
  add(u.baseUrl);
  await proxy.updateSettings({...proxy.getStatus().settings, requestTimeoutMs: 900});
  const ws = await connect('/v1/responses', {session_id:'quick-stop','x-client-request-id':'connection-id'});
  await ws.sendText(encode(create()));
  assert.equal((await next(ws)).type, 'response.output_text.delta');
  await ws.sendText(encode({type:'response.interrupt'}));
  await ws.sendText(encode(create()));
  const oldTurn = await next(ws);
  const newTurn = await next(ws);
  assert.equal(oldTurn.status, 499);
  assert.equal(newTurn.response?.id,'new');
  assert.equal(u.upgrades.length, 2);
  assert.equal(u.posts.length, 0);
  assert.deepEqual(u.frames.map(f=>f.type), ['response.create','response.interrupt','response.create']);
});

test('WS 正常停止和异常断线后均可立即改走 HTTP 重发', async () => {
  const u = await upstream({frame: async ws => ws.sendText(encode(events('partial')[1]))});
  add(u.baseUrl);
  for (const orderly of [true,false]) {
    const headers={session_id:orderly?'clean-stop':'lost-connection'};
    const ws=await connect('/v1/responses',headers);
    await ws.sendText(encode(create()));
    assert.equal((await next(ws)).type,'response.output_text.delta');
    if (orderly) await ws.close(1000);
    else { ws.terminate(); await ws.closed; }
    const second=await postResponse({stream:true},headers);
    assert.equal(second.status,200);
  }
  assert.equal(u.frames.length,2);
  assert.equal(u.posts.length,2);
});

test('HTTP 多个相同请求可以在原请求停止前完成，不排队等待',async()=>{
  let accept!:()=>void;
  const seen = new Promise<void>(resolve=>{accept=resolve;});
  const u = await upstream({post:(_,res)=>{
    if (u.posts.length===1) { accept(); return; }
    res.writeHead(200,{'content-type':'application/json'}).end(encode(end().response));
  }});
  add(u.baseUrl);
  const headers = {session_id:'stop-race'};
  const stop = new AbortController();
  const first = fetch(base+'/v1/responses',{method:'POST',headers:{...headers,'content-type':'application/json'},
    body:encode({model,input}),signal:stop.signal}).catch(()=>undefined);
  await seen;
  try {
    const replies = await Promise.all([postResponse({}, headers),postResponse({}, headers)]);
    assert.deepEqual(replies.map(r=>r.status),[200,200]);
    assert.equal(u.posts.length,3);
  } finally { stop.abort(); await first; }
});

test('旧版未转发记录只读兼容，不影响账单归属和新的请求', async()=>{
  const u = await upstream();
  add(u.baseUrl);
  await postResponse({});
  for (const outcome of ['duplicate','rate_limited']) {
    const historical = {...db.logs().items[0], id:randomUUID(), statusCode:outcome==='duplicate'?409:429,
      previousStatus:502, guardReason:'result', guardRemainingMs:30000, error:'旧版提示',
      retryAfterMs:12000, retryBlocked:'duplicate', outcome};
    db.addLog(historical as unknown as Parameters<SwitchDb['addLog']>[0], 8);
    const row=db.logs().items[0];
    assert.equal(row.outcome,'not_sent');
    assert.equal(row.attempts,0);
    assert.doesNotMatch(encode(row),/guard|previousStatus|旧版提示|retryBlocked|retryAfterMs|_billingOwner/);
    assert.deepEqual(db.billingLogs(8)[0],row);
    assert.equal(db.billingLogs(9).length,1);
  }
  assert.equal((await postResponse({})).status,200);
  assert.equal(u.posts.length,2);
});

test('上游 409 按原样返回，不标记成本地重复拦截',async()=>{
  const body={error:{code:'provider_conflict',message:'上游繁忙'}};
  const u=await upstream({post:(_,res)=>res.writeHead(409,{'content-type':'application/json'}).end(encode(body))});
  add(u.baseUrl);
  for (let n=0;n<2;n++) {
    const res=await postResponse({},{session_id:'upstream-conflict'});
    assert.equal(res.status,409);
    assert.equal(res.raw,encode(body));
    assert.equal(db.logs().items[0].outcome,'failed');
    assert.equal(db.logs().items[0].attempts,1);
  }
  assert.equal(u.posts.length,2);
});

const failedEnvelope = (status: 429 | 502, extra: Wire = {}): Wire => ({
  type:'response.failed',
  response:{
    status:'failed', id:'test-failure', output:[],
    usage:{input_tokens:0,output_tokens:0,total_tokens:0},
    error:{code:status === 429 ? 'rate_limit_exceeded' : 'server_error', message:'不应保存到日志的原始错误', retry_after:0},
    ...extra,
  },
});

for (const transport of ['HTTP','WS','WS 转 HTTP']) {
  for (const status of [429,502] as const) test(transport+' 流式空结果失败 '+status+' 后 Codex 五次重试可恢复',async()=>{
    let calls=0;
    const batch=()=>{
      calls++;
      return [{type:'response.created',response:{id:'attempt-'+calls,status:'in_progress',output:[],usage:null}},
        calls<6 ? failedEnvelope(status) : end('recover')];
    };
    const u=await upstream({
      reject:transport==='WS 转 HTTP'?426:undefined,
      post:(_,res)=>res.writeHead(200,{'content-type':'text/event-stream'}).end(batch().map(sse).join('')+'data: [DONE]\n\n'),
      frame:async ws=>{for (const ev of batch()) await ws.sendText(encode(ev));},
    });
    add(u.baseUrl);
    await proxy.updateSettings({...proxy.getStatus().settings, autoRetryCount:0});
    const headers={session_id:'history','x-client-request-id':'codex-retry'};
    const ws=transport==='HTTP'?null:await connect('/v1/responses',headers);
    const observed:number[]=[];
    for(let i=0;i<6;i++){
      if(ws) await turn(ws);
      else await postResponse({stream:true},headers);
      observed.push(db.logs().items[0].statusCode);
    }
    assert.deepEqual(observed,[status,status,status,status,status,200]);
    assert.equal(calls,6);
    assert.equal(db.logs().items[0].outcome,'completed');
    assert.doesNotMatch(encode(db.logs()),/不应保存|codex-retry/);
  });
}

test('流式 429 含部分结果时不由代理重放，连续五次客户端重试均收到真实上游事件',async()=>{
  const u=await upstream({post:(_,res)=>res.writeHead(200,{'content-type':'text/event-stream'})
    .end(sse(events('incomplete')[1])+sse(failedEnvelope(429)))});
  add(u.baseUrl);
  const headers={session_id:'long-task','x-client-request-id':'codex-retry'};
  await postResponse({stream:true},headers);
  const first=db.logs().items[0];
  assert.equal(first.statusCode,429);
  assert.equal(first.retryBlocked,'result');
  for (let n=0;n<5;n++) {
    const response=await postResponse({stream:true},headers);
    assert.equal(response.status,200);
    assert.match(response.raw,/rate_limit_exceeded/);
    assert.equal(db.logs().items[0].statusCode,429);
    assert.equal(db.logs().items[0].attempts,1);
  }
  assert.equal(u.posts.length,6);
  assert.doesNotMatch(encode(db.logs()),/不应保存|codex-retry/);
});

test('HTTP 502 明确拒绝且没有输出，可用同一编号重新提交',async()=>{
  const u=await upstream({post:(_,res)=>{
    if (u.posts.length===1) res.writeHead(502,{'content-type':'application/json'}).end(encode(failedEnvelope(502)));
    else res.writeHead(200,{'content-type':'application/json'}).end(encode(end().response));
  }});
  add(u.baseUrl);
  await proxy.updateSettings({...proxy.getStatus().settings,autoRetryCount:0});
  const headers={session_id:'test','idempotency-key':'same-id'};
  assert.equal((await postResponse({},headers)).status,502);
  assert.equal((await postResponse({},headers)).status,200);
  assert.equal(u.posts.length,2);
});

for (const transport of ['HTTP', 'WS', 'WS 转 HTTP']) {
  test(transport + ' 记录上游要求的限流时间，不跨请求拦截同编号或不同编号的重试', async t => {
    const start = Date.now();
    let offset = 0;
    t.mock.method(Date,'now',()=>start+offset);
    const error = failedEnvelope(429, {error:{status:'429',code:'rate_limit_exceeded',retry_after:60}});
    const u = await upstream({
      reject:transport === 'WS 转 HTTP' ? 426 : undefined,
      post:(_,res)=>res.writeHead(200,{'content-type':'text/event-stream'}).end(sse(error)),
      frame:ws=>ws.sendText(encode(error)),
    });
    add(u.baseUrl);
    const headers = {session_id:'cooling','x-client-request-id':'one'};
    if (transport === 'HTTP') await postResponse({stream:true},headers);
    else assert.equal((await turn(await connect('/v1/responses',headers)))[0].type, 'response.failed');
    const first = db.logs().items[0];
    assert.equal(first.statusCode,429);
    assert.equal(first.retryBlocked,undefined);
    assert.equal(first.retryAfterMs,60_000);
    assert.equal(first.attempts,1);
    offset = 2_000;
    const retry = await fetch(base+'/v1/responses',{method:'POST',
      headers:{'content-type':'application/json',...headers,'x-client-request-id':'two'},
      body:encode({model,input,stream:true})});
    assert.equal(retry.status,200);
    assert.match(await retry.text(),/rate_limit_exceeded/);
    assert.deepEqual([db.logs().items[0].outcome,db.logs().items[0].attempts],['failed',1]);
    offset = 6_500;
    const client=await connect('/v1/responses',headers);
    assert.equal((await turn(client))[0].type,'response.failed');
    assert.equal(u.frames.length+u.posts.length,3);
  });

  test(transport+' 短期限流后可以直接在同一连接中重试',async()=>{
    const fail = failedEnvelope(429,{error:{code:'rate_limit_exceeded',retry_after_ms:170}});
    let count=0;
    const reply=()=>++count===1?fail:end('ok');
    const u=await upstream({
      reject:transport==='WS 转 HTTP'?426:undefined,
      post:(_,res)=>res.writeHead(200,{'content-type':'text/event-stream'}).end(sse(reply())),
      frame:ws=>ws.sendText(encode(reply())),
    });
    add(u.baseUrl);
    await proxy.updateSettings({...proxy.getStatus().settings,autoRetryCount:0});
    const headers={session_id:'pause','x-client-request-id':'retry-once'};
    const ws=transport==='HTTP'?undefined:await connect('/v1/responses',headers);
    const send=()=>ws?turn(ws):postResponse({stream:true},headers);
    await send();
    assert.equal(count,1);
    const received=await send();
    assert.match(encode(received),/response.completed/);
    assert.equal(count,2);
    assert.equal(db.logs().items[0].statusCode,200);
  });

  test(transport + ' 末帧用量全零也不掩盖此前工具调用和非零用量', async ()=>{
    const initial: Wire[]=[
      {type:'response.output_item.added',item:{type:'function_call',name:'write_file',arguments:''}},
      {type:'response.in_progress',response:{usage:{input_tokens:12,output_tokens:0}}},
      {type:'response.function_call_arguments.delta',delta:'{"path":"example"}'},
      {type:'response.output_item.done',item:{type:'web_search_call',status:'completed'}},
    ];
    let i=0;
    const u=await upstream({
      reject:transport==='WS 转 HTTP'?426:undefined,
      post:(_,res)=>res.writeHead(200,{'content-type':'text/event-stream'}).end(sse(initial[i])+sse(failedEnvelope(502))),
      frame:async ws=>{await ws.sendText(encode(initial[i]));await ws.sendText(encode(failedEnvelope(502)));},
    });
    add(u.baseUrl);
    for (;i<initial.length;i++){
      const headers={session_id:'protect-'+i,'x-client-request-id':'original'};
      if(transport==='HTTP')await postResponse({stream:true},headers);
      else await turn(await connect('/v1/responses',headers));
      assert.equal(db.logs().items[0].retryBlocked,'result');
      const second=await postResponse({stream:true},{...headers,'x-client-request-id':'reconnect'});
      assert.equal(second.status,200);
      assert.match(second.raw,/response.failed/);
      assert.equal(db.logs().items[0].retryBlocked,'result');
      assert.equal(u.posts.length+u.frames.length,(i+1)*2);
    }
    assert.doesNotMatch(encode(db.logs()),/write_file|example|不应保存|protect-/);
  });
}

test('HTTP 429 传回原始 Retry-After，不以本地倒计时代替客户端请求', async t=>{
  const start = Date.parse('2026-12-23T00:00:00Z');
  let offset=0;
  t.mock.method(Date,'now',()=>start+offset);
  const u=await upstream({post:(_,res)=>{
    if (u.posts.length===1) {
      res.writeHead(429,{'Retry-After':new Date(start+65_000).toUTCString(),'content-type':'application/json'}).end(encode(failedEnvelope(429)));
    } else res.writeHead(200,{'content-type':'application/json'}).end(encode(end().response));
  }});
  add(u.baseUrl);
  const headers={session_id:'wait','x-client-request-id':'id'};
  const r=await fetch(base+'/v1/responses',{method:'POST',headers:{...headers,'content-type':'application/json'},
    body:encode({model,input})});
  assert.equal(r.status,429);
  assert.equal(r.headers.get('retry-after'),new Date(start+65_000).toUTCString());
  assert.match(await r.text(),/rate_limit_exceeded/);
  assert.equal(db.logs().items[0].retryAfterMs,65_000);
  assert.equal(u.posts.length,1);
  offset=100;
  assert.equal((await postResponse({},headers)).status,200);
  assert.equal(u.posts.length,2);
});

test('HTTP 流返回明确失败后保持连接不结束，客户端仍可立即用原编号恢复',async()=>{
  const u=await upstream({post:(_,res)=>{
    res.writeHead(200,{'content-type':'text/event-stream'});
    if(u.posts.length===1){
      res.write('event: response.created\r\ndata: {"response":{"output":[]}}\r\n\r\n');
      res.write('event: response.failed\r\ndata: {"response":{"status":"failed","error":{"status_code":429},"output":[]}}\r\n\r\n');
    }else res.end(sse(end('next')));
  }});
  add(u.baseUrl);
  const headers={session_id:'kept','x-client-request-id':'keep'};
  const first=await postResponse({stream:true},headers);
  assert.match(first.raw,/response\.failed/);
  assert.equal(db.logs().items[0].statusCode,429);
  const answer=await postResponse({stream:true},headers);
  assert.match(answer.raw,/response\.completed/);
  assert.equal(u.posts.length,2);
});

test('HTTP 错误中不能把空的消息占位当作已交付内容，真实文本阻止代理自行重放',async()=>{
  let text='';
  const u=await upstream({post:(_,res)=>{
    const item={type:'message',role:'assistant',status:'in_progress',content:text?[{type:'output_text',text}]:[]};
    res.writeHead(200,{'content-type':'text/event-stream'}).end(sse({type:'response.output_item.added',item})+
      sse(failedEnvelope(429,{output:[item]})));
  }});
  add(u.baseUrl);
  const headers={session_id:'empty-assistant','x-client-request-id':'same'};
  await postResponse({stream:true},headers);
  assert.equal(db.logs().items[0].retryBlocked,undefined);
  text='真实片段';
  assert.equal((await postResponse({stream:true},headers)).status,200);
  assert.equal(db.logs().items[0].retryBlocked,'result');
  assert.equal(u.posts.length,2);
});

test('HTTP 200 失败事件的限流时长记入日志，不再延迟下一次提交', async()=>{
  const err = failedEnvelope(429,{error:{code:'rate_limit_exceeded',retry_after_ms:400}});
  const u = await upstream({post:(_,res)=>res.writeHead(200,{'content-type':'text/event-stream'}).end(
    sse(u.posts.length===1?err:end('restored')))});
  add(u.baseUrl);
  const headers={session_id:'hold','x-client-request-id':'same'};
  await postResponse({stream:true},headers);
  assert.ok((db.logs().items[0].retryAfterMs ?? 0)>0);
  assert.equal(u.posts.length,1);
  assert.match((await postResponse({stream:true},headers)).raw,/restored/);
  assert.equal(u.posts.length,2);
});

test('关闭日志后同一编号的失败和成功都不影响后续提交',async()=>{
  const u=await upstream({post:(_,res)=>{
    res.writeHead(200,{'content-type':'text/event-stream'});
    res.write(': keepalive\n\n');
    if (u.posts.length===1) res.end(sse(failedEnvelope(502)));
    else res.end(sse(end('complete')));
  }});
  add(u.baseUrl);
  await proxy.updateSettings({...proxy.getStatus().settings,logRequests:false});
  const headers={session_id:'session','x-client-request-id':'same'};
  assert.match((await postResponse({stream:true},headers)).raw,/response.failed/);
  assert.match((await postResponse({stream:true},headers)).raw,/response.completed/);
  const replay=await postResponse({stream:true},headers);
  assert.equal(replay.status,200);
  assert.match(replay.raw,/response.completed/);
  assert.equal(u.posts.length,3);
  assert.equal(db.logs().total,0);
});

test('WS 转 HTTP 在已提交但未收到有效终帧时不自动重试，但客户端可重新提交',async()=>{
  const u=await upstream({reject:426,post:(_,res)=>res.writeHead(200,{'content-type':'text/event-stream'}).end(
    sse({type:'response.created',response:{id:'test-reply'}}))});
  add(u.baseUrl);
  const headers={session_id:'same-conversation','x-client-request-id':'initial'};
  const output=await turn(await connect('/v1/responses',headers));
  assert.equal(output.at(-1)?.status,502);
  assert.equal(db.logs().items[0].retryBlocked,'uncertain');
  const retry=await postResponse({stream:true},{...headers,'x-client-request-id':'other'});
  assert.equal(retry.status,200);
  assert.match(retry.raw,/response.created/);
  assert.equal(u.posts.length,2);
});

test('HTTP 非成功状态的 SSE 仅有创建、进度和明确拒绝时允许恢复，有工具调用则禁止重放',async()=>{
  let tool=false;
  const u=await upstream({post:(_,res)=>{
    if (u.posts.length===2) return res.writeHead(200,{'content-type':'text/event-stream'}).end(sse(end('recovered')));
    const payload=sse({type:'response.created',response:{output:[],usage:null}})+
      (tool?sse({type:'response.output_item.added',item:{type:'function_call',arguments:''}}):'')+
      sse(failedEnvelope(502));
    res.writeHead(502,{'content-type':'text/event-stream','retry-after':'0'}).end(payload);
  }});
  add(u.baseUrl);
  const headers={session_id:'session','x-client-request-id':'retry-test'};
  const first=await postResponse({stream:true}, headers);
  assert.equal(first.status,200);
  assert.match(first.raw,/recovered/);
  assert.equal(u.posts.length,2);
  tool=true;
  const second=await postResponse({stream:true,input:'新任务'}, headers);
  assert.equal(second.status,502);
  assert.equal(db.logs().items[0].retryBlocked,'result');
  assert.equal(u.posts.length,3);
  assert.equal((await postResponse({stream:true,input:'新任务'},headers)).status,502);
  assert.equal(u.posts.length,4);
});

test('HTTP 在 200 流中给出非零的思考用量后失败，后续空错误帧不影响用量判断',async()=>{
  const u=await upstream({post:(_,res)=>{
    res.writeHead(200,{'content-type':'text/event-stream'});
    res.write(sse({type:'response.in_progress',response:{usage:{output_tokens_details:{reasoning_tokens:8}}}}));
    res.end(sse(failedEnvelope(429)));
  }});
  add(u.baseUrl);
  const headers={session_id:'one','x-client-request-id':'one'};
  await postResponse({stream:true},headers);
  const second=await postResponse({stream:true},headers);
  assert.equal(second.status,200);
  assert.match(second.raw,/rate_limit_exceeded/);
  assert.equal(db.logs().items[0].retryBlocked,'result');
  assert.equal(u.posts.length,2);
});

test('HTTP 状态和响应体相互矛盾时，即便是空完成也不重复推理',async()=>{
  const u=await upstream({post:(_,res)=>res.writeHead(502,{'content-type':'application/json'}).end(encode({
    type:'response.completed',response:{id:'already-finished',status:'completed',output:[]},
  }))});
  add(u.baseUrl);
  const headers={session_id:'protected','x-client-request-id':'one'};
  assert.equal((await postResponse({},headers)).status,502);
  assert.equal(u.posts.length,1);
  assert.equal((await postResponse({},headers)).status,502);
  assert.equal(u.posts.length,2);
});
