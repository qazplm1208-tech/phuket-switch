import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Provider, ProxyRequestLog } from '../shared/types.js';
import type { SwitchDb } from './db.js';
import { acquireRequest, settleInference } from './inferenceGuard.js';
import { eventRetryAfterMs, retryAfterMs, streamErrorStatus } from './inferenceOutcome.js';
import { StreamMetrics } from './streamMetrics.js';

function fixture() {
  const db = {} as SwitchDb;
  const provider = { id: 'test', baseUrl: 'http://127.0.0.1:1', apiKey: 'fixture' } as Provider;
  const claim = (requestId: string, extra: Record<string,string> = {}, signal = new AbortController().signal) => {
    const log = { appType: 'codex', statusCode: 200, attempts: 1 } as ProxyRequestLog;
    const metrics = new StreamMetrics(performance.now());
    const headers: Record<string,string> = { 'x-client-request-id': requestId, ...extra };
    const pending = acquireRequest(db, provider, log, '/v1/responses', {model:'test', input:'同一条消息'},
      name => headers[name], 'test-session', signal);
    return { log, metrics, pending };
  };
  return claim;
}

const duplicate = { code: 'DUPLICATE_REQUEST', status: 409 };

test('下一条请求先到时只允许一个等待者，旧请求取消后只放行一次', async () => {
  const claim = fixture();
  const first = claim('one');
  const releaseFirst = await first.pending;
  const next = claim('two');
  const concurrent = claim('three');
  await assert.rejects(concurrent.pending, duplicate);
  assert.equal(concurrent.log.attempts, 0);
  first.log.statusCode = 499;
  first.metrics.observe({type:'response.output_text.delta',delta:'部分内容'});
  releaseFirst!(first.metrics, true);
  const releaseNext = await next.pending;
  assert.ok(releaseNext);
  // 旧请求迟到的清理操作不得删除新请求的登记。
  releaseFirst!(first.metrics, true);
  const other = claim('four');
  releaseNext(next.metrics);
  await assert.rejects(other.pending, duplicate);
});

test('并发副本不会因上一条正常完成而补发，已取消的等待者不会占用后续位置', async () => {
  const claim = fixture();
  const first = claim('one');
  const release = await first.pending;
  const ac = new AbortController();
  const abandoned = claim('abandoned', {}, ac.signal);
  ac.abort();
  await assert.rejects(abandoned.pending, {name:'AbortError'});
  const second = claim('two');
  first.metrics.observe({type:'response.completed', response:{status:'completed'}});
  release!(first.metrics);
  await assert.rejects(second.pending, duplicate);
  assert.equal(second.log.attempts, 0);
  const retry = claim('three');
  (await retry.pending)!(retry.metrics);
});

test('旧请求仍在执行时等待有上限，等待超时不解除旧请求保护', async t => {
  t.mock.timers.enable({apis:['setTimeout']});
  const claim = fixture();
  const first = claim('one');
  const release = await first.pending;
  const pending = claim('two');
  t.mock.timers.tick(200);
  await assert.rejects(pending.pending, duplicate);
  const next = claim('three');
  first.log.statusCode = 499;
  release!(first.metrics, true);
  (await next.pending)!(next.metrics);
});

test('收到客户端停止后，显式幂等键继续保护原操作，改用新的键可重发', async () => {
  for (const header of ['idempotency-key', 'x-idempotency-key']) {
    const claim = fixture();
    const first = claim('one', {[header]:'operation'});
    const release = await first.pending;
    first.log.statusCode = 499;
    release!(first.metrics, true);
    await assert.rejects(claim('two', {[header]:'operation'}).pending, duplicate);
    const next = claim('two', {[header]:'new-operation'});
    (await next.pending)!(next.metrics);
  }
});

test('上游结果不确定或已出现失败证据时，客户端随后关闭也不能清掉保护', async t => {
  t.mock.timers.enable({apis:['Date']});
  const claim = fixture();
  const first = claim('one');
  const release = await first.pending;
  first.log.statusCode = 499;
  first.log.retryBlocked = 'result';
  first.metrics.observe({type:'response.failed',response:{usage:{input_tokens:10}}});
  release!(first.metrics, true);
  await assert.rejects(claim('two').pending, {...duplicate,message:/30 秒/});
  t.mock.timers.tick(30_001);
  await assert.rejects(claim('one').pending, {...duplicate,message:/90 秒/});
  t.mock.timers.tick(90_000);
  const later = claim('one');
  (await later.pending)!(later.metrics);
});

test('未成功的 SSE 不能被后续 DONE 或断开改写成成功或用户停止', async () => {
  const claim = fixture();
  const first = claim('one');
  const finish = await first.pending;
  first.metrics.push(Buffer.from('event: response.failed\ndata: {"status":"failed","error":{"status":429,"code":"server_error"},"output":[],"usage":{"total_tokens":0}}\n\ndata: [DONE]\n\n'));
  first.metrics.finish();
  first.log.statusCode = 499;
  first.log.error = '客户端已断开连接。';
  settleInference(first.log, first.metrics);
  finish!(first.metrics,true);
  assert.equal(first.metrics.terminal,'failed');
  assert.equal(first.log.statusCode,429);
  assert.match(first.log.error!,/429/);
  const next = claim('one');
  (await next.pending)!(next.metrics);
});

test('错误事件含失败前已有用量时保留计数，随后为零的终帧不能清空用量', async () => {
  const claim = fixture();
  const req = claim('keep');
  const finish = await req.pending;
  req.metrics.observe({type:'response.in_progress',response:{usage:{input_tokens:12,output_tokens:3,total_tokens:15}}});
  req.metrics.observe({type:'response.failed',response:{status:'failed',error:{status:429},output:[],usage:{input_tokens:0,output_tokens:0,total_tokens:0}}});
  settleInference(req.log,req.metrics);
  finish!(req.metrics);
  assert.deepEqual([req.metrics.inputTokens,req.metrics.outputTokens,req.metrics.totalTokens],[12,3,15]);
  assert.equal(req.log.retryBlocked,'result');
  await assert.rejects(claim('new').pending,{...duplicate,message:/429/});
});

test('未知的流内容和未收到最终事件的截断不允许以换号重放', async () => {
  for (const chunk of ['event: unknown\ndata: {broken}\n\n','data: {"type":"response.created"}\n\n']) {
    const claim=fixture();
    const req=claim('one');
    const finish=await req.pending;
    req.metrics.push(Buffer.from(chunk));
    if (chunk.includes('broken')) req.metrics.observe({type:'response.failed',response:{error:{code:'rate_limit_exceeded'}}});
    else {req.log.statusCode=502;req.log.outcome='truncated';}
    settleInference(req.log,req.metrics);
    finish!(req.metrics);
    await assert.rejects(claim('two').pending,{...duplicate,message:/执行结果未知/});
  }
});

test('正在交付的空结果失败解除保护，刚到的重试无需等待旧窗口过期',async()=>{
  const claim=fixture();
  const first=claim('one');
  const release=await first.pending;
  const retry=claim('two');
  first.metrics.observe({type:'response.failed',response:{status:'failed',error:{code:'bad_gateway'},usage:{input_tokens:0},output:[]}});
  settleInference(first.log,first.metrics);
  release!(first.metrics);
  const finish=await retry.pending;
  assert.ok(finish);
  assert.equal(first.log.statusCode,502);
  finish(retry.metrics);
});

test('限流中仅一条新请求等待，取消等待不触发发送或重置冷却', async t=>{
  const now = Date.now();
  t.mock.timers.enable({apis:['Date'], now});
  const claim = fixture();
  const first=claim('one');
  const finish=await first.pending;
  first.metrics.observe({type:'error',status:429,error:{retry_after_ms:5000}});
  settleInference(first.log,first.metrics);
  finish!(first.metrics);
  const stop=new AbortController();
  const waiting=claim('one',{},stop.signal);
  const extra=claim('two');
  await assert.rejects(extra.pending,{status:429,retryAfterMs:5000});
  assert.equal(extra.log.attempts,0);
  stop.abort();
  await assert.rejects(waiting.pending,{name:'AbortError'});
  t.mock.timers.tick(5001);
  const resumed=claim('one');
  (await resumed.pending)!(resumed.metrics);
});

test('保护时间长于限流时提示原始故障，冷却长于保护时剩余时段仍返回 429',async t=>{
  const start=Date.now();
  t.mock.timers.enable({apis:['Date'],now:start});
  const claim=fixture();
  const first=claim('one');
  const finish=await first.pending;
  first.metrics.observe({type:'response.output_text.delta',delta:'已交付'});
  first.metrics.observe({type:'error',error:{code:'rate_limit_exceeded',retry_after:180}});
  settleInference(first.log,first.metrics);
  finish!(first.metrics);
  await assert.rejects(claim('one').pending,{...duplicate,message:/429/});
  t.mock.timers.tick(31_000);
  await assert.rejects(claim('two').pending,{status:429,retryAfterMs:149_000});
  t.mock.timers.tick(90_000);
  await assert.rejects(claim('one').pending,{status:429,retryAfterMs:59_000});
  t.mock.timers.tick(60_000);
  const next=claim('one');
  (await next.pending)!(next.metrics);
});

test('重试时间解析覆盖秒数、HTTP 日期和结构化事件，不从报错原文猜时间',()=>{
  const now=Date.parse('2026-12-23T00:00:00Z');
  assert.equal(retryAfterMs('0.25',now),250);
  assert.equal(retryAfterMs(new Date(now+60_000).toUTCString(),now),60_000);
  assert.equal(retryAfterMs(new Date(now-1000).toUTCString(),now),0);
  for (const v of [-1,'1 day','-100','NaN','invalid',{},false]) assert.equal(retryAfterMs(v,now),undefined);
  assert.equal(eventRetryAfterMs({response:{error:{retry_after_ms:2100}}}),2100);
  assert.equal(eventRetryAfterMs({headers:{'Retry-After':'3'}}),3000);
  assert.equal(eventRetryAfterMs({error:{message:'try again in 2 seconds'}}),undefined);
  assert.equal(streamErrorStatus({status:'failed',error:{status:429,code:'server_error'}}),429);
  assert.equal(streamErrorStatus({status:200,response:{error:{status_code:'502'}}}),502);
  assert.equal(streamErrorStatus({type:'error',error:{type:'rate_limit_error'}}),429);
  assert.equal(streamErrorStatus({type:'error',error:{code:'rate_limit_exceeded'}}),429);
});

test('Codex 400 流式参数拒绝不误记为 502，不覆盖上游显式状态，不记录原文',()=>{
  for (const [error,status] of [
    [{code:'invalid_parameter',param:'prompt_cache_options'},400],
    [{type:'invalid_request_error',code:'unsupported_parameter',param:'prompt_cache_breakpoint'},400],
    [{code:'invalid_value',param:'input'},400],
    [{type:'invalid_request_error',status:422},422],
    [{type:'invalid_request_error',code:'rate_limit_exceeded'},429],
    [{code:'server_error',type:'invalid_request_error'},502],
    [{code:'other'},502],
  ] as const) {
    const metrics = new StreamMetrics(performance.now());
    const log = { appType:'codex', statusCode:200, attempts:1 } as ProxyRequestLog;
    metrics.observe({type:'response.failed',response:{status:'failed',error:{...error,message:'私密上游内容'}}});
    settleInference(log,metrics);
    assert.equal(log.statusCode,status);
    assert.doesNotMatch(JSON.stringify(log),/私密上游内容/);
  }
});

test('流式 429 无等待值时采用短退避，零值不追加冷却，非限流失败也不附加等待',async t=>{
  const now = Date.now();
  t.mock.timers.enable({apis:['Date'],now});
  for(const [code,wait,expected] of [[429,undefined,400],[429,0,undefined],[502,3,undefined]] as const){
    const req=fixture()('one');
    const done=await req.pending;
    req.metrics.observe({type:'error',status:code,error:{retry_after:wait}});
    settleInference(req.log,req.metrics);
    done!(req.metrics);
    assert.equal(req.log.retryAfterMs,expected);
    assert.equal(req.log.retryBlocked,undefined);
  }
});
