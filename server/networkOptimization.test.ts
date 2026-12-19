import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { test, type TestContext } from 'node:test';
import { once } from 'node:events';
import dns from 'node:dns';
import net, { type AddressInfo, type Socket } from 'node:net';
import http from 'node:http';
import { createManagementApp, createRuntime } from './app.js';
import type { NetworkRouteConfig, StartupNetworkCheckResult } from '../shared/types.js';
import { checkPath, inspectDns } from './networkDiagnostics.js';
import { chooseExit, validateExit } from './serviceRouting.js';
import { adaptiveFetch, discoverProxy, type ProxyDiscovery } from './upstreamTransport.js';
import { acceptWebSocket, connectWebSocket } from './wsCodec.js';

const deadline = () => AbortSignal.timeout(5000);
const direct = { mode:'direct', allowDirect:true, allowProxy:false, proxyId:null } as const;
const system = (proxy: URL | null): ProxyDiscovery => ({proxy, required:false, excluded:false, source:'system'});
const host = 'relay.fixture.invalid';

async function listen(t: TestContext, server: net.Server) {
  const sockets = new Set<Socket>();
  server.on('connection', s => { sockets.add(s); s.on('close', () => sockets.delete(s)); });
  server.listen(0,'127.0.0.1');
  await once(server,'listening');
  t.after(async () => {
    for (const s of sockets) s.destroy();
    await new Promise<void>(resolve => server.close(() => resolve()));
  });
  return (server.address() as AddressInfo).port;
}

function localResolution(t: TestContext) {
  // 只替换此测试进程内的保留测试域名，所有套接字都连接本地临时端口。
  const original = dns.lookup;
  t.mock.method(dns,'lookup',(name: string, opts: {all?:boolean}, cb: (...args: unknown[]) => void) => {
    if(net.isIP(name)) return Reflect.apply(original,dns,[name,opts,cb]);
    assert.equal(name,host);
    queueMicrotask(() => opts.all ? cb(null,[{address:'127.0.0.1',family:4}]) : cb(null,'127.0.0.1',4));
  });
}
function temporaryHome() {
  const root = mkdtempSync(path.join(tmpdir(),'phuket-net-'));
  const old = [process.env.PHUKET_SWITCH_HOME,process.env.PHUKET_SWITCH_USER_HOME];
  process.env.PHUKET_SWITCH_HOME = root; process.env.PHUKET_SWITCH_USER_HOME = path.join(root,'home');
  return () => {
    ['PHUKET_SWITCH_HOME','PHUKET_SWITCH_USER_HOME'].forEach((k,i) => {
      if (old[i] === undefined) delete process.env[k]; else process.env[k] = old[i];
    });
    rmSync(root,{recursive:true,force:true,maxRetries:3});
  };
}

async function setup(t: TestContext) {
  const clean = temporaryHome();
  localResolution(t);
  const state = { directDelay:0, proxyDelay:0, rejectProxy:false, down:'', proxyRequired:false, missing:false, replaced:false, stale:false, time:10_000 };
  const via = new Set<number>(), hits: string[] = [], requests: { path:string; headers:http.IncomingHttpHeaders; port:number; via:string }[] = [];
  const tunnels: number[] = [], frames: {via:string;body:any}[] = [];
  const hostname = (port: number) => via.has(port) ? 'proxy' : 'direct';
  const upstream = http.createServer(async(req,res) => {
    const port = req.socket.remotePort!, route = hostname(port);
    if (req.method === 'POST') {
      let raw = ''; for await (const c of req) raw += c;
      hits.push(route);
      if (raw.includes('dropped')) { req.socket.destroy(); return; }
      if (raw.includes('slow-stream')) {
        res.writeHead(200,{'content-type':'text/event-stream'});
        res.write('data: {"type":"response.output_text.delta","delta":"first"}\n\n');
        await delay(240);
        res.end('data: {"type":"response.completed","response":{"status":"completed","output":[]}}\n\n');
        return;
      }
      res.writeHead(200,{'content-type':'application/json'});
      res.end(JSON.stringify({route,status:'completed',output:[],model:JSON.parse(raw).model}));
      return;
    }
    requests.push({path:req.url!,headers:req.headers,port,via:route});
    if (req.url === '/') { res.writeHead(200, {'content-length':'0'}).end(); return; }
    await delay(route === 'direct' ? state.directDelay : state.proxyDelay);
    const code = state.down === route ? 503 : 401;
    res.writeHead(code,{'content-type':'application/json'}).end('{"error":"private-diagnostic-body"}');
  });
  upstream.on('upgrade',(req,socket,head) => {
    const ws = acceptWebSocket(req,socket as Socket,head);
    void (async () => {
      for await (const msg of ws) {
        frames.push({via:hostname((socket as Socket).remotePort!),body:JSON.parse(String(msg))});
        await ws.sendText(JSON.stringify({type:'response.completed',response:{id:'response_'+frames.length,status:'completed',output:[]}}));
      }
    })();
  });
  const port = await listen(t,upstream);
  const service = new URL(`http://${host}:${port}`);
  const proxyServer=http.createServer();
  proxyServer.on('connect',(req,socket)=>{
    assert.equal(req.url,service.host);
    assert.equal(req.headers['proxy-authorization'],'Basic '+Buffer.from('fixture:super-private').toString('base64'));
    if (state.rejectProxy) {socket.end('HTTP/1.1 407 Proxy Authentication Required\r\n\r\n');return;}
    const tunnel=net.connect(port,'127.0.0.1',()=>{
      via.add(tunnel.localPort!);tunnels.push(tunnel.localPort!);
      socket.write('HTTP/1.1 200 OK\r\n\r\n');
      socket.pipe(tunnel).pipe(socket);
    });
    socket.on('close',()=>tunnel.destroy());socket.on('error',()=>tunnel.destroy());tunnel.on('error',()=>socket.destroy());
  });
  const proxyPort=await listen(t,proxyServer);
  const proxy = new URL(`http://fixture:super-private@127.0.0.1:${proxyPort}`);
  const runtime=createRuntime({ startupNetworkCheck:{
    targetUrl:service.origin, time:()=>state.time,
    discover:async()=>({...system(state.missing?null:state.replaced?new URL('http://localhost:'+proxyPort):proxy), required:state.proxyRequired}),
    lookup:async()=>[{address:'198.18.3.7',family:4}],
  }});
  t.after(async()=>{ try { await runtime.close(); } finally { clean(); } });
  const management=http.createServer(createManagementApp(undefined,runtime));
  const managementPort=await listen(t,management);
  const api=async (method='GET',value?:object,expected=200) => {
    const res=await fetch(`http://127.0.0.1:${managementPort}/api/network/`+(method==='PUT'?'routing':'startup-check'),{
      method, headers:{'content-type':'application/json'},body:value && JSON.stringify(value),signal:deadline(),
    });
    assert.equal(res.status,expected);
    return await res.json() as StartupNetworkCheckResult;
  };
  const db=runtime.db,model='gpt-6.3-astra';
  const provider=db.createProvider({name:'local',appType:'codex',protocol:'openai-responses',
    baseUrl:service.origin+'/v1',apiKey:'fixture-provider-not-for-diagnostics',model});
  db.setCurrentProvider('codex',provider.id);
  const available = http.createServer(); available.listen(0,'127.0.0.1'); await once(available,'listening');
  const localPort=(available.address() as AddressInfo).port;
  await new Promise<void>(resolve=>available.close(()=>resolve()));
  await runtime.proxy.updateSettings({...db.state('proxySettings'),port:localPort});
  const base=(await runtime.proxy.start()).baseUrl;
  const post = (input='normal')=>fetch(base+'/v1/responses',{method:'POST',signal:deadline(),headers:{'content-type':'application/json'},
    body:JSON.stringify({model,input,stream:input==='slow-stream',service_tier:'priority',store:false})});
  const select = async (mode:NetworkRouteConfig['mode']) => {
    const {routing}=await api();
    return api('PUT',{mode,allowDirect:mode==='auto'||mode==='direct',allowProxy:mode==='auto'||mode==='proxy',proxyId:routing.proxyId});
  };
  return {service,api,select,post,base,state,requests,hits,tunnels,runtime,frames,proxy,proxyServer};
}

test('诊断分开统计网站与 API，无鉴权、无推理，复用结果和报告均可核查',async t=>{
  const f=await setup(t);
  const report=await f.api('POST',{});
  assert.equal(report.dns?.kind,'virtual');
  assert.match(report.report,/Fake-IP/);
  assert.match(report.report,/未测登录/);
  assert.match(report.direct?.label??'',/可能经过 TUN/);
  for (const route of ['direct','proxy'] as const) {
    const res=report[route]!;
    assert.equal(res.ok,true);
    assert.equal(res.api?.[0].statusCode,401);
    assert.equal(res.api?.[0].reused,false);
    assert.equal(res.api?.[1].reused,true);
    assert.equal(res.website?.statusCode,200);
    const requests=f.requests.filter(r=>r.via===route);
    assert.deepEqual(requests.map(r=>r.path).sort(),['/','/v1/models','/v1/models']);
    assert.equal(new Set(requests.filter(r=>r.path==='/v1/models').map(r=>r.port)).size,1);
    assert.equal(res.website?.reused,false);
    for(const req of requests) for(const key of ['authorization','cookie','proxy-authorization','x-api-key','x-goog-api-key','x-phuket-direct-target']) assert.equal(req.headers[key],undefined);
  }
  assert.deepEqual(f.hits,[]);
  assert.doesNotMatch(JSON.stringify(report),/super-private|fixture-provider|private-diagnostic-body|198\.18\.3\.7|fixture:|127\.0\.0\.1/);
  await f.api('POST',{url:'https://unlisted.invalid/?token=not-allowed'},400);
  await f.api('PUT',{...direct,proxyUrl:'http://unlisted.invalid'},400);
  await f.api('PUT',{...direct,mode:'auto',allowProxy:false},400);
  await f.api('PUT',{...direct,mode:'proxy',allowProxy:true,proxyId:'0'.repeat(24)},409);
});

test('自动择优作用于转发且复用同一隧道，退化跳过保持期，恢复原设置不改供应商',async t=>{
  const f=await setup(t);
  f.state.proxyDelay=125;
  const before=f.runtime.db.providers(), prev=f.runtime.db.state('directBypass');
  await f.api('POST',{});
  const result=await f.select('auto');
  assert.equal(result.routing.active,'direct');
  for(let i=0;i<2;i++) assert.equal((await (await f.post()).json() as any).route,'direct');
  f.state.proxyDelay=0; f.state.directDelay=125;
  assert.equal((await f.api('POST',{})).routing.active,'direct');
  f.state.down='direct'; f.state.directDelay=0;
  const next=await f.api('POST',{});
  assert.equal(next.routing.active,'proxy');
  const n=f.tunnels.length;
  for(let i=0;i<3;i++) assert.equal((await (await f.post()).json() as any).route,'proxy');
  assert.equal(f.tunnels.length,n+1);
  assert.deepEqual(f.hits,['direct','direct','proxy','proxy','proxy']);
  assert.deepEqual(f.runtime.db.providers(),before);
  assert.deepEqual(f.runtime.db.state('directBypass'),prev);
  assert.equal(f.runtime.db.logs().items[0].serviceTier,'priority');
  assert.doesNotMatch(JSON.stringify(f.runtime.db.logs()),/fixture-provider|super-private|private-diagnostic-body/);
  f.state.down='';
  await f.select('direct'); await f.post().then(r=>r.text());assert.equal(f.hits.at(-1),'direct');
  await f.select('inherit');
  assert.equal(f.runtime.db.state('networkRouting').mode,'inherit');
  assert.deepEqual(f.runtime.db.state('directBypass'),prev);
});

test('强制代理失败不走直连，不在本机解析目标，不接受代理变更后的未授权出口',async t=>{
  const f=await setup(t);
  await f.api('POST',{});
  const manual=await f.select('proxy');
  assert.equal(manual.dns?.kind,'skipped');
  assert.equal(manual.direct?.skipped,true);
  f.state.replaced=true;
  const outcome=await f.api('POST',{});
  assert.equal(outcome.routing.active,'blocked');
  assert.equal(outcome.proxy?.skipped,true);
  assert.equal((await f.post()).status,502);assert.equal(f.hits.length,0);
  f.state.replaced=false;f.state.rejectProxy=true;
  assert.equal((await f.api('POST',{})).proxy?.error,'代理要求认证');
  const denied=await f.post();await denied.text();assert.equal(denied.status,502);
  assert.equal(f.hits.length,0);
  f.state.missing=true;f.state.proxyRequired=true;
  await f.api('PUT',direct,409);
  assert.equal((await f.api('POST',{})).routing.active,'blocked');
});

test('切线不打断 SSE，已送达的推理在无响应断线后不因出错重放', async t=>{
  const f=await setup(t);
  await f.api('POST',{});await f.select('proxy');
  const res=await f.post('slow-stream');
  const reader=res.body!.getReader();
  assert.match(Buffer.from((await reader.read()).value!).toString(),/first/);
  await f.select('direct');
  let rest='';for(;;){const v=await reader.read();if(v.done)break;rest+=Buffer.from(v.value).toString();}
  assert.match(rest,/response.completed/);
  const lost=await f.post('dropped');await lost.text();
  assert.equal(lost.status,502);
  assert.deepEqual(f.hits,['proxy','direct']);
});

test('已有 WS 轮次按策略重连并保留 previous_response_id，不把上一轮请求发两遍', async t=>{
  const f=await setup(t);
  await f.runtime.proxy.updateSettings({...f.runtime.proxy.getStatus().settings,openaiWebSocket:true});
  await f.api('POST',{});await f.select('direct');
  const ws=await connectWebSocket(new URL(f.base+'/v1/responses'),{},deadline());
  try {
    for(let n=0;n<2;n++) {
      if(n===1) await f.select('proxy');
      await ws.sendText(JSON.stringify({type:'response.create',model:'gpt-6.3-astra',store:false,input:'test'+n,...(n===1&&{previous_response_id:'response_1'})}));
      assert.equal(JSON.parse(String(await ws.readMessage())).type,'response.completed');
    }
    assert.deepEqual(f.frames.map(v=>v.via),['direct','proxy']);
    assert.equal(f.frames[1].body.previous_response_id,'response_1');
    assert.deepEqual(f.frames.map(v=>v.body.input),['test0','test1']);
  } finally {await ws.close();}
});

test('DNS 证据按类型区分，CDN、虚拟地址、多地址不等于受污染',async()=>{
  const url=new URL('https://relay.fixture.invalid');
  for (const [input,kind] of [
    [['8.8.4.4','1.1.1.1','2606:4700::1'],'public'],
    [['198.18.0.1','198.19.1.2'],'virtual'],[['fd00::123','10.0.0.2'],'nonpublic'],
    [['1.1.1.1','192.168.1.1'],'mixed'],[[],'no-record']
  ] as const) {
    const evidence=await inspectDns(url,deadline(),async()=>input.map(address=>({address,family:net.isIP(address)})));
    assert.equal(evidence.kind,kind);assert.equal(evidence.addressCount,input.length);
    for(const text of input) assert.ok(!JSON.stringify(evidence).includes(text));
  }
  for (const [code,kind] of [['ENOTFOUND','no-record'],['ENODATA','no-record'],['ETIMEOUT','timeout'],['EAI_AGAIN','failed']]) {
    const ev=await inspectDns(url,deadline(),async()=>{throw Object.assign(Error('private-query'),{code});});
    assert.equal(ev.kind,kind);assert.doesNotMatch(JSON.stringify(ev),/private/);
  }
  const local=async()=>{assert.fail('本地地址不应发起外部查询');};
  for (const target of ['http://127.0.0.1','https://private.lan','https://printer','http://[::1]']) {
    assert.equal((await inspectDns(new URL(target),deadline(),local)).kind,'skipped');
  }
  const timer=setTimeout(()=>{},100);
  try {
    assert.equal((await inspectDns(url,AbortSignal.timeout(15),async()=>new Promise(()=>{}))).kind,'timeout');
  }finally{clearTimeout(timer);}
});

test('显式代理、例外、无代理和本地监听端口不允许悄悄互换', async t=>{
  const keys=['http_proxy','HTTP_PROXY','https_proxy','HTTPS_PROXY','NO_PROXY','no_proxy','ALL_PROXY','all_proxy','PHUKET_SYSTEM_PROXY'];
  const values=keys.map(k=>process.env[k]);
  t.after(()=>keys.forEach((k,i)=>{if(values[i]===undefined) delete process.env[k]; else process.env[k]=values[i];}));
  for(const k of keys) delete process.env[k];
  const url=new URL('https://public.fixture.invalid');
  process.env.HTTPS_PROXY='http://127.0.0.1:15722';
  const resolved=await discoverProxy(url);
  assert.equal(resolved.required,true);
  for (const candidate of ['http://127.0.0.1:15722','http://localhost:15720','http://[::1]:15722','https://public.fixture.invalid']){
    const result=validateExit(system(new URL(candidate)),url,[15722,15720]);
    assert.equal(result.id,null); assert.match(result.unavailable!,/回环/);
  }
  process.env.NO_PROXY='.fixture.invalid';
  assert.equal((await discoverProxy(url)).excluded,true);
  delete process.env.NO_PROXY;
  process.env.HTTPS_PROXY='socks5://localhost:9021';
  const unsupported=await discoverProxy(url);
  assert.equal(unsupported.required,true);assert.equal(unsupported.proxy,null);
});

test('无代理仅报告直连结果，DNS 报告不包含原始异常和私有路径', async t=>{
  const f=await setup(t);f.state.missing=true;
  await f.api('POST',{url:f.service.origin+'/login?code=private-token#sample'},400);
  const result=await f.api('POST',{url:f.service.origin+'/login'});
  assert.equal(result.proxy?.configured,false);
  assert.equal(result.proxy?.skipped,true);
  assert.equal(result.direct?.ok,true);
  assert.equal(result.routing.active,'inherit');
  assert.equal(f.tunnels.length,0);
  assert.equal(result.targetUrl,f.service.origin);
  assert.doesNotMatch(JSON.stringify(result),/private-token|sample|login/);
  assert.ok(f.requests.every(r=>['/','/v1/models'].includes(r.path)));
});

test('强制环境代理下不绕行，未授权自动选路被拒绝，非目标域名沿用原配置', async t=>{
  const f=await setup(t);
  f.state.proxyRequired=true;
  const r=await f.api('POST',{});
  assert.equal(r.routing.active,'proxy');assert.equal(r.dns?.kind,'skipped');assert.equal(r.direct?.skipped,true);
  assert.ok(f.requests.every(req=>req.via==='proxy'));
  await f.api('PUT',{mode:'auto',allowDirect:true,allowProxy:true,proxyId:r.routing.proxyId},409);
  assert.equal((await f.post()).status,200);assert.deepEqual(f.hits,['proxy']);
  assert.equal(await f.runtime.directBypass.resolvePolicy(new URL('https://different.invalid')),undefined);
  f.state.rejectProxy=true;
  const newer=await f.api('POST',{});
  assert.equal(newer.routing.active,'proxy');
  assert.equal(newer.proxy?.ok,false);
  assert.equal(newer.direct?.skipped,true);
  assert.doesNotMatch(newer.report,/super-private|Basic |fixture:/);
});

test('选择保持期阻止小幅波动，失效时立即切换，双失败时保留原出口',()=>{
  assert.equal(chooseExit(110,80,'direct',false).selected,'direct');
  assert.equal(chooseExit(1300,1200,'direct',false).selected,'direct');
  assert.equal(chooseExit(100,350,'proxy',true).selected,'proxy');
  assert.equal(chooseExit(100,350,'proxy',false).selected,'direct');
  assert.equal(chooseExit(null,170,'direct',true).selected,'proxy');
  assert.equal(chooseExit(200,null,'proxy',true).selected,'direct');
  assert.equal(chooseExit(null,null,'proxy',true).selected,'proxy');
});

test('慢响应、TLS 失败及连接被拒均有阶段说明，不尝试任何推理',async t=>{
  const silent=http.createServer((req,res)=>{if(req.url === '/') res.writeHead(200,{'content-length':'0'}).end();});
  const port=await listen(t,silent);
  const timeout=await checkPath(new URL('http://127.0.0.1:'+port),{kind:'skip-proxy'},AbortSignal.timeout(200));
  assert.equal(timeout.api?.[0].failedAt,'response');assert.match(timeout.error!,/超时/);
  assert.equal(timeout.website?.statusCode,200);
  const tlsFailure=await checkPath(new URL('https://127.0.0.1:'+port),{kind:'skip-proxy'},deadline());
  assert.equal(tlsFailure.api?.[0].failedAt,'tls');assert.equal(tlsFailure.ok,false);
  const unused=net.createServer(); unused.listen(0,'127.0.0.1');await once(unused,'listening');
  const address=unused.address() as AddressInfo; await new Promise<void>(resolve=>unused.close(()=>resolve()));
  const failed=await checkPath(new URL('http://127.0.0.1:'+address.port),{kind:'skip-proxy'},deadline());
  assert.equal(failed.api?.[0].failedAt,'connect');assert.match(failed.error!,/ECONNREFUSED/);
});

test('同一上游的两种出口分别维护连接，清除策略时不修改原直连配置',async t=>{
  const f=await setup(t);const p=f.runtime.directBypass;
  await p.updateConfig({mode:'skip-proxy',enabled:true});
  const inherited=p.resolvePolicy(f.service);
  assert.equal((await inherited)?.kind,'skip-proxy');
  await f.api('POST',{});await f.select('proxy');
  for(let i=0;i<2;i++)await (await adaptiveFetch(f.service,{method:'HEAD',signal:deadline()})).body?.cancel();
  assert.ok(f.requests.slice(-2).every(r=>r.via==='proxy'));
  assert.equal(f.requests.at(-1)!.port,f.requests.at(-2)!.port);
  await f.select('inherit');assert.equal((await p.resolvePolicy(f.service))?.kind,'skip-proxy');
  assert.equal((await p.getStatus()).config.enabled,true);
});

test('业务建连失败仅影响后续选路，不重发已投递的推理，不更改主供应商',async t=>{
  const f=await setup(t);
  await f.api('POST',{});
  f.state.directDelay=115;
  const chosen=await f.select('auto');
  assert.equal(chosen.routing.active,'proxy');
  const provider=f.runtime.db.current('codex')!;
  await new Promise<void>(resolve=>f.proxyServer.close(()=>resolve()));
  const res=await f.post();
  assert.equal(res.status,200);
  assert.equal((await res.json() as any).route,'direct');
  assert.deepEqual(f.hits,['direct']);
  const result=await f.api();
  assert.equal(result.routing.active,'direct');
  assert.match(result.routing.reason,/连接失败/);
  assert.equal(f.runtime.db.logs().items[0].retryCount,1);
  assert.equal(f.runtime.db.current('codex')!.id,provider.id);
  const dropped=await f.post('dropped');
  assert.equal(dropped.status,502);await dropped.text();
  assert.deepEqual(f.hits,['direct','direct']);
});
