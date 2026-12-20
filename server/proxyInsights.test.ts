import { test } from 'node:test';
import assert from 'node:assert/strict';
import type { ProxyRequestLog, StartupNetworkCheckResult } from '../shared/types.js';
import { conversationCosts, groupHealth, tierTrace } from '../shared/proxyInsights.js';
import { diagnosticReport } from '../shared/proxyReport.js';
import { reconcileBilling } from './proxyBilling.js';
import { hasResult, inspectRejection } from './inferenceGuard.js';

const at = '2026-12-19T02:01:03.000Z';
const record = (id:string, extra:Partial<ProxyRequestLog>={})=>({
  id,createdAt:at,model:'gpt-6.3-astra',effectiveModel:'gpt-6.3-astra',protocol:'openai-responses' as const,
  appType:'codex' as const,providerId:'provider-aaa',conversationTag:'tag-aaa',statusCode:200,latencyMs:2000,
  failoverCount:0,streaming:true,inputTokens:1000,cachedTokens:900,outputTokens:11,...extra,
  phuketGroupId:extra.phuketGroupId ?? 37,
});
const bill = {id:1201,model:'gpt-6.3-astra',group_id:37,created_at:'2026-12-19T02:01:05.500Z',
  service_tier:'priority',input_tokens:75,cache_creation_tokens:25,cache_read_tokens:900,output_tokens:11,
  input_cost:0.0005,cache_creation_cost:0.0001,cache_read_cost:0.0012,output_cost:0.0002,rate_multiplier:0.5,actual_cost:0.001};

test('会话对账只认双方唯一、时间重叠、分组模型和完整用量匹配的账单，跨页重复不重复扣账',()=>{
  const a = record('a'), b = record('b',{outputTokens:22,conversationTag:'tag-bbb'});
  const wrong = [{model:'other'},{created_at:'2026-12-19T02:01:07Z'},{group_id:1},{output_tokens:10},
    {cache_read_tokens:899,input_tokens:76},{input_tokens:77},{created_at:'无效时间'}];
  const result = reconcileBilling([a,b,record('c',{attempts:0})],[bill,bill,...wrong.map((patch,i)=>({...bill,id:i,...patch})),
    {...bill,id:1202,output_tokens:22,actual_cost:0.0007,service_tier:'未知值'}]);
  assert.deepEqual(result.items,[{logId:'a',billedTier:'priority',actualCost:0.001,cacheReadCost:0.0006,cacheWriteCost:0.00005},
    {logId:'b',actualCost:0.0007}]);
  const overall = conversationCosts([a,b],result);
  assert.equal(overall.actual,0.0017); assert.equal(overall.read,null);
  assert.equal(overall.groups.length,2); assert.equal(overall.groups[0].tiers,'Fast');
  assert.equal(conversationCosts([a],result).read,0.0006);
  assert.equal(conversationCosts([b],result).actual,0.0007);
  for (const conflict of [reconcileBilling([a],[bill,{...bill,id:1203}]),reconcileBilling([a,record('x')],[bill])]) {
    assert.deepEqual(conflict.items,[]);assert.ok(conflict.ambiguous.includes('a'));
    assert.equal(conversationCosts([a],conflict).actual,null);
  }
  assert.equal(reconcileBilling([a],[{...bill,actual_cost:0,rate_multiplier:0}]).items[0].actualCost,0);
  assert.equal(reconcileBilling([a],[{...bill,actual_cost:null}]).items.length,0);
  const delayed = {...bill,created_at:'2026-12-19T02:01:09Z'};
  assert.equal(reconcileBilling([a],[delayed]).items.length,0);
  assert.equal(reconcileBilling([a],[{...delayed,duration_ms:800}]).items.length,0);
  assert.equal(reconcileBilling([a],[{...delayed,duration_ms:5000}]).items.length,1);
  assert.equal(reconcileBilling([a],[{...delayed,duration_ms:45000}]).items.length,0);
});

test('分组健康度按最终分组统计。排除重复和取消、无首字与未上报缓存，断流和失败分开',()=>{
  const [a,b] = groupHealth([
    record('1',{firstTokenMs:300}),record('2',{providerId:'other',firstTokenMs:100,inputTokens:200,cachedTokens:0}),
    record('3',{ttftMs:77,cachedTokens:null,streaming:false}),
    record('4',{statusCode:502,outcome:'truncated'}),record('5',{statusCode:409,outcome:'duplicate',attempts:0}),
    record('6',{statusCode:499,outcome:'cancelled'}),record('7',{phuketGroupId:29,streaming:false,cachedTokens:null}),
  ]);
  assert.equal(a.count,4); assert.equal(a.successPct,75); assert.equal(a.firstToken,200);
  assert.equal(a.interrupted,1); assert.equal(a.streams,3); assert.equal(a.cachePct,75);
  assert.equal(a.duplicates,1); assert.equal(a.cancelled,1);
  assert.equal(b.cachePct,null); assert.equal(b.interruptionPct,null); assert.equal(b.firstToken,null);
  assert.equal(tierTrace(record('3',{serviceTier:'priority',clientServiceTier:'default',actualServiceTier:'default'})),
    '客户端 标准 → 发出 Fast → 上游 标准');
});

test('导出报告只采用允许的字段，任何原文、网址、账号、代理认证和会话标记都不写出',()=>{
  const secret = 'https://alice:pass@private.example:8000/v1?key=sk-private-fake 绝密正文';
  const log = record(secret,{error:secret,model:secret,effectiveModel:secret,providerName:secret,phuketGroupName:secret,
    conversationTag:secret,providerId:secret,transport:'websocket',upstreamTransport:'http',statusCode:502,attempts:2,
    fallbackReason:'ws_interrupted',retryEvents:[{status:503,reason:'fast'}],retryBlocked:'result'});
  const network = {targetUrl:secret,report:secret,finishedAt:at,routing:{active:'proxy',config:{mode:'auto'},proxyId:secret,reason:secret},
    dns:{kind:'virtual',detail:secret},proxy:{configured:true,proxyUrl:secret,label:secret,error:secret,ok:false,
      api:[{tlsMs:48,ok:false,error:secret,failedAt:'response'}]}} as unknown as StartupNetworkCheckResult;
  const report = diagnosticReport([log,{...log,createdAt:secret,serviceTier:secret} as unknown as ProxyRequestLog],network,null,secret);
  assert.doesNotMatch(report,/private|alice|pass|https|sk-|绝密|tag-aaa|8000|provider-aaa/);
  assert.match(report,/WS → HTTP/); assert.match(report,/503 Fast 回退/); assert.match(report,/TLS 48/);
  assert.match(report,/已有输出或用量/); assert.match(report,/等待响应/); assert.match(report,/虚拟地址/);
});

test('普通拒绝与有用量的拒绝、未知的 SSE 错误、损坏的 JSON 分开处理',async()=>{
  for (const v of [{usage:{}},{response:{output:[]}},{error:{data:{usageMetadata:{}}}},{choices:[]},{candidates:[]},{delta:'x'}])
    assert.equal(hasResult(v),true);
  for (const [body,block] of [
    ['{"error":{"message":"忙"}}',undefined],
    ['{"usage":{"output_tokens":1}}','result'],
    ['data: {"type":"response.created"}\n\ndata: {"type":"error"}\n\n','uncertain'],
    ['data: {"type":"error","usage":{}}\n\n','result'],
    ['{"error":','uncertain'],
  ] as const) {
    const r = new Response(body,{status:502});
    assert.equal((await inspectRejection(r,()=>{})).block,block); assert.equal(await r.text(),body);
  }
});
