import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseDnsAnswers, destinationHops, queryDirect, systemAnswers, readSource } from './directDns.js';
import { PreferredPaths } from './directPaths.js';
import { PHUKET_BASE_URL } from '../shared/constants.js';
import { comparisonRows, preferenceReport } from '../shared/directDns.js';
import type { DirectPathStatus } from '../shared/types.js';

test('系统和加密解析只接受绑定域名的公开地址，CNAME 有效期取最短，私有地址及混合结果不入选',()=>{
  const hostname='relay.fixture.invalid';
  const data={Status:0,Question:[{name:hostname+'.',type:1}],Answer:[
    {name:hostname,type:5,TTL:11,data:'cdn.fixture.invalid.'},
    {name:'cdn.fixture.invalid.',type:1,TTL:200,data:'9.0.0.2'},
    {name:'other.invalid.',type:1,TTL:90,data:'9.0.0.3'},
  ]};
  assert.deepEqual(parseDnsAnswers(data,hostname,4),[{address:'9.0.0.2',ttl:11}]);
  for (const override of [{Status:1},{TC:true},{Question:[]},{Question:[{name:'else.invalid',type:1}]}]) {
    assert.deepEqual(parseDnsAnswers({...data,...override},hostname,4),[]);
  }
  assert.deepEqual(parseDnsAnswers(data,hostname,6),[]);
  assert.equal(systemAnswers([{address:'9.0.0.1',ttl:0}]).entries.length,0);
  for (const address of ['127.0.0.1','192.168.1.2','198.18.3.1','::1','::ffff:192.168.1.2','2001:db8::20','虚拟地址']) {
    const results=systemAnswers([{address},{address:'9.0.0.1'}]);
    assert.equal(results.unsafe,true);assert.deepEqual(results.entries,[]);
  }
});

test('只以目的地的有效响应确认跳数，忽略星号、目标标题、路由器行和无响应的路径',()=>{
  const win='tracert 目的地 9.0.0.1\r\n 1   1 ms   <1 ms  2 ms  192.168.1.1\r\n 2  *    *    *  请求超时。\r\n';
  assert.equal(destinationHops(win,'9.0.0.1'),null);
  assert.equal(destinationHops(win+'   3   42 ms  43 ms  41 ms  9.0.0.1\r\n','9.0.0.1'),3);
  assert.equal(destinationHops(' 4   9.0.0.11  6.231 ms\n','9.0.0.1'),null);
  assert.equal(destinationHops(' 5  2606:4700:4700:0:0:0:0:1111  21.371 ms\n','2606:4700:4700::1111'),5);
  assert.equal(destinationHops(' 2  *    *  *  9.0.0.2','9.0.0.2'),null);
});

test('自定义服务、Fake-IP、未知物理线路不查询公共 DNS。取消检测不会等待解析超时',async()=>{
  const url=new URL(PHUKET_BASE_URL),other=new URL('https://private.test');
  let requests=0;
  const controller=new AbortController();
  const direct={kind:'skip-proxy' as const};
  const store=new PreferredPaths(url,{environment:()=>({identity:'network',tunnel:false}),query:async()=>{
    requests++;return {unsafe:false,entries:[]};
  }});
  await assert.rejects(queryDirect(other,direct,1,controller.signal),/不允许/);
  await store.preselect(direct,{addresses:[],durationMs:10,virtual:true},controller.signal);
  assert.equal(store.view()?.reason,'tunnel');assert.equal(requests,0);
  await store.preselect(direct,{addresses:['127.0.0.1'],durationMs:1,virtual:false},controller.signal);
  assert.equal(store.view()?.reason,'dns');assert.equal(requests,0);
  const unresolved=readSource(1,()=>new Promise(()=>{}),controller.signal,Date.now);
  controller.abort();
  assert.equal((await unresolved).metrics.result,'timeout');
  store.close();
});

test('DNS 对比仅列匿名入口与耗时，不打印解析器响应或内部信息',()=>{
  const status:DirectPathStatus={route:'system',state:'ready',winner:1,selectedResolver:2,
    resolvers:[
      {resolver:1,dnsMs:41,result:'ok',entries:[1,2]},
      {resolver:2,dnsMs:15,result:'ok',entries:[1]},
      {resolver:4,dnsMs:1200,result:'timeout',entries:[]},
    ],endpoints:[
      {family:4,id:1,hops:8,latencyMs:84,ok:true},
      {family:6,id:2,hops:null,latencyMs:280,ok:true}
    ]};
  const rows=comparisonRows(status);
  assert.equal(rows[0].entry,rows[1].entry);assert.equal(rows[1].selected,true);assert.equal(rows[0].hops,'8 跳');
  assert.equal(rows[2].entry,'超时');assert.equal(rows[2].hops,'未知');
  assert.equal(rows[1].total,99);
  status.endpoints[0].hops=null;status.endpoints[0].upperBound=17;
  assert.equal(comparisonRows(status)[1].hops,'≤ 17 跳');
  const report=preferenceReport({...status,token:'不该出现',address:'192.168.50.1'} as DirectPathStatus).join('\n');
  assert.doesNotMatch(report,/不该出现|192\.168\.50\.1/);assert.match(report,/99 ms/);
});
