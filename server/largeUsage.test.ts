import assert from 'node:assert/strict';
import { once } from 'node:events';
import fs from 'node:fs';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { SwitchDb } from './db.js';
import { anthropicToResponsesResponse, responsesToAnthropicResponse } from './protocolJson.js';
import { anthropicEventTranslator } from './protocolTranslator.js';
import { JsonProbe } from './protocolStream.js';
import { ProxyServer } from './proxyServer.js';
import { StreamMetrics } from './streamMetrics.js';

const usage = { input_tokens: 2048, input_tokens_details: { cached_tokens: 1536, cache_write_tokens: 256 }, output_tokens: 8 };
const response = { id: 'resp_large', status: 'completed', service_tier: 'priority', output: [], usage };
const frame = (value: unknown) => 'data: ' + JSON.stringify(value) + '\n\n';
function measure(raw: string, step: number) {
  const m = new StreamMetrics(performance.now()), data = Buffer.from(raw);
  for (let i = 0; i < data.length; i += step) m.push(data.subarray(i, i + step));
  m.finish();
  return m;
}

test('区分分项输入、含缓存的总输入、缺测、零命中和无效命中', () => {
  for (const [value, cached, ratio] of [
    [usage, 1536, 75],
    [{ input_tokens: 2048, cache_read_input_tokens: 1536, output_tokens: 8, total_tokens: 2056 }, 1536, 75],
    [{ prompt_tokens: 2048, prompt_tokens_details: { cached_tokens: 1536 } }, 1536, 75],
    [{ input_tokens: 256, cache_read_input_tokens: 1536, cache_creation_input_tokens: 256 }, 1536, 75],
    [{ prompt_tokens: 2048, prompt_cache_hit_tokens: 1536 }, 1536, 75],
    [{ ...usage, cache_read_input_tokens: 1536, cache_creation_input_tokens: 256 }, 1536, 75],
    [{ input_tokens: 2048, input_tokens_details: { cached_tokens: 9999 } }, null, null],
    [{ input_tokens: 2048 }, null, null],
    [{ input_tokens: 2048, input_tokens_details: { cached_tokens: 0 } }, 0, 0],
  ] as const) {
    const m = new StreamMetrics(performance.now());
    m.observe({ usage: value });
    m.observe({ usage: { output_tokens: 8 } });
    assert.deepEqual([m.inputTokens, m.cachedTokens, m.cacheHitRatePct, m.totalTokens], [2048, cached, ratio, 2056]);
  }
  const only = new StreamMetrics(performance.now());
  only.observe({ usage: { prompt_cache_hit_tokens: 1024 } });
  assert.deepEqual([only.inputTokens, only.cachedTokens, only.cacheHitRatePct], [null, 1024, null]);
  const m = new StreamMetrics(performance.now());
  m.observe({ usage: { cache_read_input_tokens: 1536 } });
  m.observe({ usage });
  m.observe({ type: 'response.failed', response: { usage: { input_tokens: 0, output_tokens: 0 } } });
  assert.deepEqual([m.inputTokens, m.cachedTokens, m.writeTokens, m.totalTokens], [2048, 1536, 256, 2056]);
});

test('分帧用量只用明确总量核对分项，保留读零、未知、写入和真实裸输入',()=>{
  const raw={input_tokens:2048}, out={output_tokens:8}, total={total_tokens:2056};
  const write={cache_creation_input_tokens:256}, read={cache_read_input_tokens:1536};
  for(const [parts,hit] of [
    [[raw,write,out,total],null],
    [[total,out,raw,write,{cache_read_input_tokens:0}],0],
    [[raw,read,write,out,total],1536],
    [[total,read,out,write,raw],1536],
    [[{input_tokens:256,output_tokens:8},write,read],1536],
    [[{...raw,...read,...write,output_tokens:0},total,out],1536],
  ] as const){
    for(const padding of ['', '填'.repeat(90_000)]){
      const wire=parts.map((u,i)=>frame({type:i===parts.length-1?'response.completed':'response.in_progress',
        response:{usage:u},padding:i===parts.length-1?padding:''})).join('');
      const m=measure(wire,4093);
      assert.deepEqual([m.inputTokens,m.cachedTokens,m.writeTokens,m.outputTokens,m.totalTokens],[2048,hit,256,8,2056]);
    }
  }
  const single=new StreamMetrics(0);
  single.observe({usage:{input_tokens_details:{cached_tokens:25}}});
  assert.deepEqual([single.inputTokens,single.cachedTokens,single.outputTokens,single.totalTokens],[null,25,null,null]);
});

test('早到总量等分量补齐，已核实总量发生修订或被超过后不能复活',()=>{
  const input={input_tokens:2048}, out={output_tokens:8}, total={total_tokens:2056};
  const read={cache_read_input_tokens:1536}, write={cache_creation_input_tokens:256};
  const zero={input_tokens:0,output_tokens:0};
  for(const [parts,want] of [
    [[zero,total,input,out,write,read],[2048,1536,8,2056]],
    [[{...zero,total_tokens:0},total,input,{output_tokens:4},out,read,write],[2048,1536,8,2056]],
    [[{...input,...out,...total,...read,...write},{output_tokens:10}],[2048,1536,10,2058]],
    [[{...input,...out,...total},{output_tokens:4}],[2048,null,4,2052]],
    [[{total_tokens:100},input,out],[2048,null,8,2056]],
    [[zero,total,{total_tokens:3848},input,out,write,read],[3840,1536,8,3848]],
    [[{...input,...out,...total},{input_tokens:2100},input,read,write],[3840,1536,8,3848]],
  ] as const){
    const m=new StreamMetrics(0);
    for(const usage of parts)m.observe({usage});
    assert.deepEqual([m.inputTokens,m.cachedTokens,m.outputTokens,m.totalTokens],want);
  }
});

test('Messages 转 Responses 跨帧仅保留计数，停止帧的写入或明细补充不抹掉读缓存',()=>{
  for(const [first,last] of [
    [{input_tokens:256,cache_read_input_tokens:1536},{cache_creation_input_tokens:256}],
    [{input_tokens:2048,input_tokens_details:{cached_tokens:1536}},{input_tokens_details:{cache_write_tokens:256}}],
  ]) {
    const stream=anthropicEventTranslator('别名');
    stream.convert({type:'message_start',message:{id:'msg_data',content:[],usage:first}});
    stream.convert({type:'message_delta',usage:{output_tokens:8},delta:{stop_reason:'end_turn'}});
    const events=stream.convert({type:'message_stop',usage:last});
    assert.deepEqual(events.at(-1)?.response.usage,{input_tokens:2048,input_tokens_details:{cached_tokens:1536},
      output_tokens:8,output_tokens_details:{reasoning_tokens:0},total_tokens:2056});
  }
});

test('Gemini 跨帧保留明确候选和思考读数，不累加重复快照、不反推隐藏量',()=>{
  const first={promptTokenCount:2048,cachedContentTokenCount:1536}, candidate={candidatesTokenCount:5};
  const thought={thoughtsTokenCount:3}, total={totalTokenCount:2056};
  for(const [parts,output] of [
    [[first,candidate,thought,total],8],[[first,thought,candidate,thought,total],8],
    [[first,candidate,total],5],[[first,thought,total],null],[[first,{thoughtsTokenCount:8},total],8],
  ] as const) {
    const m=new StreamMetrics(0);
    for(const usageMetadata of parts)m.observe({usageMetadata});
    assert.deepEqual([m.inputTokens,m.cachedTokens,m.outputTokens,m.totalTokens],[2048,1536,output,2056]);
  }
});

test('大帧逐字节分片、转义键、多行 data 与嵌套伪字段均不影响真实终态', () => {
  const text = '🙂\\"{用量}\n'.repeat(26000);
  const sample = {
    metadata: { type: 'response.failed', usage: { input_tokens: 7 } },
    response: { ...response, output: [{ content: [{ text }] }] }, type: 'response.completed',
  };
  const raw = ': 心跳\r\ndata: ' + JSON.stringify(sample).replace('"type":"response.completed"', '\r\ndata: "ty\\u0070e":"response.completed"') + '\r\n\r\n';
  for (const step of [1, 7, 4093, 65536, Buffer.byteLength(raw)]) {
    const m = measure(raw, step);
    assert.deepEqual([m.terminal, m.inputTokens, m.cachedTokens, m.cacheHitRatePct, m.totalTokens], ['completed', 2048, 1536, 75, 2056]);
    assert.ok(m.hasGeneration && m.hasOutput && m.firstTokenMs !== null && !m.failed);
    assert.deepEqual([m.actualServiceTier, m.responseId, m.writeTokens], ['priority', 'resp_large', 256]);
    assert.equal(m.text, '');
  }
});

test('大帧连续出现时，位于两段媒体之间的用量和未完成状态不被 DONE 覆盖', () => {
  const media = 'A'.repeat(310000);
  const first = { delta: media, type: 'response.output_text.delta' };
  const last = { before: media, usage: { prompt_tokens: 2048, prompt_cache_hit_tokens: 1536 }, type: 'response.incomplete', after: media };
  const m = measure('\ufeffdata: ' + JSON.stringify(first) + '\r\r' + frame(last) + 'data: [DONE]\n\n', 1);
  assert.deepEqual([m.terminal, m.inputTokens, m.cachedTokens, m.cacheHitRatePct], ['incomplete', 2048, 1536, 75]);
  assert.ok(m.hasGeneration && m.hasOutput && m.doneMarker && !m.unverifiedFrame);
  const parser = new JsonProbe();
  parser.push(Buffer.from('{"type":"response.completed","output_text":"' + media));
  parser.push(Uint8Array.of(255, 34, 125));
  assert.equal(parser.finish(), null);
});

test('截断、错误转义和尾随垃圾不能用事件名或 DONE 冒充完成，保留真实的 429', () => {
  const data = 'z'.repeat(360000);
  const first = frame({ type: 'response.output_text.delta', delta: '答' });
  const cut = first + 'event: response.completed\ndata: {"type":"response.completed","response":{"usage":' + JSON.stringify(usage) + ',"audio":"' + data;
  for (const suffix of ['', '"}\n\ndata: [DONE]\n\n', '"}}}\n\n', '\\q"}}\n\n']) {
    const m = measure(cut + suffix, 1021);
    assert.deepEqual([m.terminal, m.inputTokens, m.unverifiedFrame, m.hasGeneration], [undefined, null, true, true]);
  }
  const error = { response: { error: { message: data, status_code: 429 }, usage }, type: 'response.failed' };
  const m = measure(first + frame(error) + 'data: [DONE]\n\n', 257);
  assert.deepEqual([m.terminal, m.failedStatus, m.cachedTokens], ['failed', 429, 1536]);
});

test('重复块组成的超长媒体和数组只留下有界统计投影', () => {
  const parser = new JsonProbe(), media = Buffer.alloc(65536, 65);
  parser.push(Buffer.from('{"output":[{"type":"audio","data":"'));
  for (let i = 0; i < 256; i++) parser.push(media);
  const entries = Buffer.from(',{"type":"message","content":[{"text":"字"}]}'.repeat(256));
  parser.push(Buffer.from('"}'));
  for (let i = 0; i < 64; i++) parser.push(entries);
  parser.push(Buffer.from('],"usage":' + JSON.stringify(usage) + ',"status":"completed"}'));
  const value = parser.finish();
  assert.ok(value && typeof value === 'object');
  assert.equal(value.usage.input_tokens_details.cached_tokens, 1536);
  assert.ok(JSON.stringify(value).length < 1024);
});

test('Responses 转 Messages 只拆出可信读缓存，往返不增加输入', () => {
  for (const [details, cached] of [[{ cached_tokens: 1536 }, 1536], [{ cached_tokens: 0 }, 0],
    [{ cached_tokens: 3000 }, undefined], [{}, undefined]] as const) {
    const msg = responsesToAnthropicResponse({ ...response, usage: { ...usage, input_tokens_details: details } }, '别名');
    assert.equal(msg.usage.cache_read_input_tokens, cached);
    assert.equal(msg.usage.input_tokens, 2048 - (cached ?? 0));
    const back = anthropicToResponsesResponse(msg, '别名');
    assert.equal(back.usage.input_tokens, 2048);
    assert.equal(back.usage.input_tokens_details.cached_tokens, cached);
    assert.equal(back.usage.total_tokens, 2056);
  }
});

async function listen(handler?: http.RequestListener) {
  const s = http.createServer(handler).listen(0, '127.0.0.1');
  await once(s, 'listening');
  return s;
}
const port = (s: http.Server) => (s.address() as AddressInfo).port;
const close = (s: http.Server) => new Promise<void>(resolve => { s.close(() => resolve()); s.closeAllConnections(); });

test('真实回环代理原样交付大 JSON 与 SSE，准确区分完成、截断、失败且不重放', async t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-large-'));
  const old = { PHUKET_SWITCH_HOME: process.env.PHUKET_SWITCH_HOME, PHUKET_SWITCH_USER_HOME: process.env.PHUKET_SWITCH_USER_HOME };
  process.env.PHUKET_SWITCH_HOME = path.join(root, 'data');
  process.env.PHUKET_SWITCH_USER_HOME = path.join(root, 'home');
  const db = new SwitchDb(), proxy = new ProxyServer(db);
  let calls = 0, body = '', kind = '', upstreamStatus = 200;
  const upstream = await listen((req, res) => {
    req.resume();
    calls++;
    res.writeHead(upstreamStatus, { 'content-type': kind });
    const data = Buffer.from(body);
    for (let i = 0; i < data.length; i += 32767) res.write(data.subarray(i, i + 32767));
    res.end();
  });
  t.after(async () => {
    try { await proxy.stop(); db.close(); await close(upstream); }
    finally {
      for (const [key, value] of Object.entries(old)) {
        if (value === undefined) delete process.env[key]; else process.env[key] = value;
      }
      fs.rmSync(root, { recursive: true, force: true, maxRetries: 4 });
    }
  });
  const reserve = await listen(), local = port(reserve);
  await close(reserve);
  db.setState('proxySettings', { ...db.state('proxySettings'), port: local, autoRetryCount: 2 });
  const model = 'gpt-6.3-astra';
  const p = db.createProvider({ appType: 'codex', protocol: 'openai-responses', name: '回环测试',
    baseUrl: 'http://127.0.0.1:' + port(upstream) + '/v1', apiKey: 'fixture', model });
  db.setCurrentProvider('codex', p.id);
  const base = (await proxy.start()).baseUrl;
  const media = '合成媒体'.repeat(54000);
  const value = { id: 'resp_big', output: [{ content: [{ text: media }] }], status: 'completed', usage };
  const json = JSON.stringify(value);
  const error = { response: { error: { message: media, status: 429 }, usage }, type: 'response.failed' };
  const cases = [
    [false, json, 200, 'completed'],
    [true, frame({ response: value, type: 'response.completed' }), 200, 'completed'],
    [true, 'event: response.completed\r\ndata: {"response":' + json + '}\r\n\r\n', 200, 'completed'],
    [true, frame({ sequence_number: 55, type: 'response.completed', response: value }).trimEnd(), 200, 'completed'],
    [true, frame(error), 429, 'failed'],
    [false, JSON.stringify({ error: { message: media, status: 502 }, usage }), 502, 'failed', 502],
    [true, 'event: response.completed\ndata: {"response":' + json, 502, 'truncated'],
    [false, json.slice(0, -1), 502, 'truncated'],
  ] as const;
  for (const [i, [sse, raw, code, outcome, status = 200]] of cases.entries()) {
    upstreamStatus = status;
    body = raw; kind = sse ? 'text/event-stream' : 'application/json';
    const res = await fetch(base + '/v1/responses', { method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ model, input: '合成请求', stream: sse }) });
    assert.equal(res.status, status);
    assert.ok(Buffer.from(await res.arrayBuffer()).equals(Buffer.from(raw)), '客户端收到的字节发生变化');
    const log = db.logs().items[0];
    assert.deepEqual([log.statusCode, log.outcome, log.attempts, calls], [code, outcome, 1, i + 1]);
    if (outcome === 'failed') assert.equal(log.retryBlocked, 'result');
    if (outcome !== 'truncated') assert.deepEqual([log.inputTokens, log.cachedTokens, log.cacheHitRatePct], [2048, 1536, 75]);
    else assert.deepEqual([log.inputTokens, log.cacheHitRatePct, log.retryBlocked], [null, null, 'uncertain']);
    assert.doesNotMatch(JSON.stringify(log), /合成媒体|合成请求/);
  }
  db.setState('modelRoutes', [{ id: 'usage', enabled: true, sourceClient: 'claude', sourceModel: 'alias', targetProviderId: p.id, targetModel: model }]);
  body = frame({ type: 'response.created', response: { id: 'resp_large' } }) + frame({ response, type: 'response.completed' });
  kind = 'text/event-stream';
  const message = (stream: boolean) => fetch(base + '/v1/messages', { method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ model: 'alias', messages: [{ role: 'user', content: '合成请求' }], stream }) });
  const res = await message(true);
  const events = (await res.text()).split('\n').filter(l => l.startsWith('data:')).map(l => JSON.parse(l.slice(5)));
  assert.deepEqual(events.find(e => e.type === 'message_delta')?.usage, { input_tokens: 512, cache_read_input_tokens: 1536, output_tokens: 8 });
  const log = db.logs().items[0];
  assert.deepEqual([log.inputTokens, log.cachedTokens, log.cacheHitRatePct, calls], [2048, 1536, 75, cases.length + 1]);
  body = frame({ type: 'response.created', response: { id: 'resp_split', usage: { ...usage, output_tokens: 0 } } }) +
    frame({ type: 'response.completed', response: { status: 'completed', output: [], usage: { output_tokens: 8 } } });
  const split = measure(await (await message(true)).text(), 3);
  assert.deepEqual([split.inputTokens, split.cachedTokens, split.totalTokens], [2048, 1536, 2056]);

  kind = 'application/json';
  body = JSON.stringify({ ...response, usage: { input_tokens: 9, input_tokens_details: { cached_tokens: 6 }, output_tokens: 4 } });
  const reply = await (await message(false)).json() as { usage: object };
  assert.deepEqual(reply.usage, { input_tokens: 3, cache_read_input_tokens: 6, output_tokens: 4 });
  const last = db.logs().items[0];
  assert.deepEqual([last.inputTokens, last.cachedTokens, last.outputTokens, last.totalTokens, last.cacheHitRatePct, calls],
    [9, 6, 4, 13, 66.7, cases.length + 3]);

  kind='text/event-stream';
  const extra={cache_read_input_tokens:1536,cache_creation_input_tokens:256};
  for(const [first,final] of [
    [{input_tokens:2048,output_tokens:8},{input_tokens_details:{cached_tokens:1536}}],
    [{input_tokens:2048,output_tokens:8,...extra},{total_tokens:2056}],
    [{total_tokens:2056,output_tokens:8},{input_tokens:2048,...extra}],
    [{input_tokens:2048,total_tokens:2056,...extra},{output_tokens:8}],
  ]) {
    body=frame({type:'response.created',response:{usage:first}})+
      frame({type:'response.completed',response:{status:'completed',output:[],usage:final},padding:media});
    const data=await (await message(true)).text();
    const lines=data.split('\n').filter(line=>line.startsWith('data:')).map(line=>JSON.parse(line.slice(5)));
    assert.deepEqual(lines.find(row=>row.type==='message_delta').usage,
      {input_tokens:512,cache_read_input_tokens:1536,output_tokens:8});
    const row=db.logs().items[0];
    assert.deepEqual([row.inputTokens,row.cachedTokens,row.outputTokens,row.totalTokens,row.attempts],[2048,1536,8,2056,1]);
  }
  assert.equal(calls,cases.length+7);
});
