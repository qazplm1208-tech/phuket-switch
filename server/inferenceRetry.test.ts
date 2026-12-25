import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { ProxyRequestLog } from '../shared/types.js';
import { settleInference } from './inferenceRetry.js';
import { eventRetryAfterMs, retryAfterMs, streamErrorStatus } from './inferenceOutcome.js';
import { StreamMetrics } from './streamMetrics.js';

test('SSE 失败后收到 DONE 和断开通知，仍记录上游 429',()=>{
  const metrics = new StreamMetrics(performance.now());
  metrics.push(Buffer.from('event: response.failed\ndata: {"status":"failed","error":{"status":429,"code":"server_error"},"output":[],"usage":{"total_tokens":0}}\n\ndata: [DONE]\n\n'));
  metrics.finish();
  const log = { statusCode:499, attempts:1, error:'客户端已断开连接。' } as ProxyRequestLog;
  settleInference(log,metrics);
  assert.equal(metrics.terminal,'failed');
  assert.equal(log.statusCode,429);
  assert.match(log.error!,/429/);
});

test('错误前真实用量不被全零终帧覆盖，不能由代理自动重放',()=>{
  const metrics = new StreamMetrics(performance.now());
  metrics.observe({type:'response.in_progress',response:{usage:{input_tokens:12,output_tokens:3,total_tokens:15}}});
  metrics.observe({type:'response.failed',response:{status:'failed',error:{status:429},output:[],usage:{input_tokens:0,output_tokens:0,total_tokens:0}}});
  const log = {statusCode:200,attempts:1} as ProxyRequestLog;
  settleInference(log,metrics);
  assert.deepEqual([metrics.inputTokens,metrics.outputTokens,metrics.totalTokens],[12,3,15]);
  assert.equal(log.retryBlocked,'result');
});

test('未知流内容和缺失终帧的状态不明，代理不自动重放',()=>{
  for (const chunk of ['event: unknown\ndata: {broken}\n\n','data: {"type":"response.created"}\n\n']) {
    const metrics = new StreamMetrics(performance.now());
    const log = {statusCode:200,attempts:1} as ProxyRequestLog;
    metrics.push(Buffer.from(chunk));
    if (chunk.includes('broken')) metrics.observe({type:'response.failed',response:{error:{code:'rate_limit_exceeded'}}});
    else {log.statusCode=502;log.outcome='truncated';}
    settleInference(log,metrics);
    assert.equal(log.retryBlocked,'uncertain');
  }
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

test('仅记录上游实际给出的 429 等待时间，不对后续请求附加本地冷却',t=>{
  t.mock.timers.enable({apis:['Date'],now:Date.now()});
  for(const [code,wait,expected] of [[429,undefined,undefined],[429,0,undefined],[429,5,5000],[502,3,undefined]] as const){
    const metrics = new StreamMetrics(performance.now());
    const log = { appType:'codex', statusCode:200, attempts:1 } as ProxyRequestLog;
    metrics.observe({type:'error',status:code,error:{retry_after:wait}});
    settleInference(log,metrics);
    assert.equal(log.statusCode,code);
    assert.equal(log.retryAfterMs,expected);
    assert.equal(log.retryBlocked,undefined);
  }
});
