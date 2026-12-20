import type { DirectEndpointTiming, DirectPathStatus, NetworkMeasurement } from '../shared/types.js';
import { PHUKET_BASE_URL } from '../shared/constants.js';
import { directResolvers } from '../shared/directDns.js';
import { measure, tunnelHint } from './networkDiagnostics.js';
import { measureHops, networkIdentity, proxyDoH, queryDirect, readSource, systemAnswers, timeToLive,
  type Answer, type DirectQuery, type DnsSource, type HopProbe } from './directDns.js';
import { RoutePool } from './routePool.js';
import { bridgeHops, transportKey, type DirectPolicy, type DirectPreference } from './upstreamTransport.js';

type Source = { resolver:number; dnsMs:number; until:number };
type Candidate = {
  answer:Answer;
  sources:Source[];
  metrics:DirectEndpointTiming;
  first?:NetworkMeasurement;
  pool:RoutePool;
};
export type OriginalAddresses = { addresses:string[]; durationMs:number|null; virtual:boolean; unsafe?:boolean };
export interface DirectPathOptions {
  query?:DirectQuery;
  hops?:HopProbe;
  environment?:()=>{identity:string;tunnel:boolean};
}

// 按解析器轮流取候选，避免首个 CDN 返回大量同族地址，导致其他解析器没有比较机会。
function candidates(sources:DnsSource[],entries=new Map<string,Candidate>()) {
  for (let n=0;n<12;n++) {
    for (const source of sources) {
      const answer=source.addresses[n];
      if (!answer) continue;
      const endpoint=answer.endpoint;
      const key=endpoint.kind==='bridge' ? endpoint.handle : endpoint.address ?? 'proxy-default';
      let entry=entries.get(key);
      if (!entry) {
        if (entries.size>=6) continue;
        entry={answer,sources:[],pool:new RoutePool(),
          metrics:{id:entries.size+1,family:answer.family,latencyMs:null,ok:false,hops:null}};
        entries.set(key,entry);
      }
      if (source.metrics.entries.includes(entry.metrics.id)) continue;
      source.metrics.entries.push(entry.metrics.id);
      entry.sources.push({resolver:source.metrics.resolver,dnsMs:source.metrics.dnsMs ?? 0,
        until:source.received+Math.floor(Math.min(timeToLive,answer.ttl)*1000)});
    }
  }
  return [...entries.values()];
}

async function parallel<T>(items:T[],limit:number,work:(item:T)=>Promise<void>) {
  let next=0;
  await Promise.all(Array.from({length:Math.min(limit,items.length)},async()=>{
    while (next<items.length) await work(items[next++]);
  }));
}

interface Stored {
  scope:string;
  expires:number;
  pick:DirectPreference;
}
export class PreferredPaths {
  private cached?:Stored;
  private status?:DirectPathStatus;
  private controller?:AbortController;
  private refreshAt=0;
  private lastScope='';
  private comparedProxyDns=false;
  private environmentAt=-Infinity;
  private environment={identity:'',tunnel:true};
  private closed=false;
  constructor(private readonly target:URL,private readonly options:DirectPathOptions={},
    private readonly time:()=>number=Date.now) {}

  private network(force=false) {
    const now=this.time();
    if (force || now-this.environmentAt>=1000 || now<this.environmentAt) {
      this.environmentAt=now;
      this.environment=this.options.environment?.() ?? {identity:networkIdentity(),tunnel:tunnelHint()};
    }
    return this.environment;
  }
  private scope(policy:DirectPolicy, force=false) {
    const env=this.network(force);
    return JSON.stringify([this.target.origin,policy.kind,env.identity,env.tunnel,
      transportKey(this.target,policy)]);
  }
  private retire() {
    this.cached?.pick.pool.drain();
    this.cached=undefined;
  }
  reset(reason:DirectPathStatus['reason']='changed') {
    this.controller?.abort();
    this.controller=undefined;
    this.retire();
    this.refreshAt=reason==='failure' ? this.time()+5000 : 0;
    this.lastScope='';
    this.status={state:reason==='policy'?'skipped':'expired',reason,route:this.status?.route ?? 'system',resolvers:[],endpoints:[]};
  }
  clear() { this.reset(); this.status=undefined; }
  close() { this.closed=true; this.clear(); }
  view() {
    if (this.cached && this.time()>=this.cached.expires) this.reset();
    return this.status && structuredClone(this.status);
  }
  // 请求只读取可用结果。即使正在解析、测跳数或重新选优，也不在发送路径上等待检测。
  apply(policy:DirectPolicy, reload:()=>void,compareProxyDns=false): DirectPolicy {
    if (this.closed || this.target.origin!==PHUKET_BASE_URL) return policy;
    if (policy.kind==='configured-proxy' && this.comparedProxyDns!==compareProxyDns) this.reset();
    const scope=this.scope(policy);
    if ((this.lastScope && scope!==this.lastScope) || (this.cached && this.time()>=this.cached.expires)) this.reset();
    if (this.cached?.scope===scope) {
      if (this.time()>=this.refreshAt && this.status?.state!=='checking') reload();
      return {...policy,preference:this.cached.pick};
    }
    if (this.time()>=this.refreshAt && this.status?.state!=='checking') reload();
    return policy;
  }
  private async hopCounts(policy:DirectPolicy,entries:Candidate[], status:DirectPathStatus, signal:AbortSignal) {
    const valid=entries.filter(e=>e.metrics.ok && e.answer.endpoint.kind!=='configured-proxy');
    if (!valid.length) return;
    status.measuringHops=true;
    try {
      await parallel(valid,2,async item=>{
        const endpoint=item.answer.endpoint;
        if (signal.aborted || endpoint.kind==='configured-proxy') return;
        try {
          if (endpoint.kind==='bridge') {
            const result=await bridgeHops(this.target,policy,endpoint.handle,signal);
            if (!signal.aborted) Object.assign(item.metrics,result);
          } else {
            const value=await (this.options.hops ?? measureHops)(endpoint.address,signal);
            if (!signal.aborted && value!=null && Number.isInteger(value) && value>0 && value<=30) item.metrics.hops=value;
          }
        } catch { /* 跳数只是辅助信息，不参与请求的成败判断。 */ }
      });
    } finally { status.measuringHops=false; }
  }
  async preselect(policy:DirectPolicy, original:OriginalAddresses | undefined, parent:AbortSignal, compareProxyDns=false):Promise<NetworkMeasurement[]|undefined> {
    if (this.closed || parent.aborted || this.target.origin!==PHUKET_BASE_URL) return;
    const viaProxy=policy.kind==='configured-proxy';
    this.comparedProxyDns=viaProxy && compareProxyDns;
    this.controller?.abort();
    const controller=this.controller=new AbortController();
    const signal=AbortSignal.any([parent,controller.signal]);
    const scope=this.scope(policy,true);
    if (scope!==this.lastScope) this.retire();
    this.lastScope=scope;
    this.refreshAt=this.time()+30_000;
    const status:DirectPathStatus=this.status={state:'checking',route:viaProxy?'proxy':policy.kind==='bridge'?'physical':'system',resolvers:[],endpoints:[]};
    const skip=(reason:DirectPathStatus['reason'])=>{
      if (this.controller!==controller) return;
      this.retire();
      status.state=reason==='failure'?'failed':'skipped';status.reason=reason;
    };
    if (!this.environment.identity) {skip('changed');return;}
    if (policy.kind==='skip-proxy' && (this.environment.tunnel || original?.virtual)) {skip('tunnel');return;}
    const read=this.options.query ?? queryDirect;
    // 代理端的原始域名解析已计入 CONNECT 时间，本机不解析目标，也不推测代理内部的 DNS 耗时。
    const baseline:DnsSource=viaProxy ? {
      metrics:{resolver:0,dnsMs:null,result:'ok',entries:[]},received:this.time(),
      addresses:[{family:null,ttl:timeToLive,endpoint:{kind:'configured-proxy'}}],
    } : await readSource(0, sig=>original ? Promise.resolve(systemAnswers(original.addresses.map(address=>({address}))))
      : read(this.target,policy,0,sig),signal,this.time,original?.durationMs);
    status.resolvers.push(baseline.metrics);
    if (baseline.metrics.result==='unsafe' || original?.unsafe) {skip('dns');return;}
    if (signal.aborted) {skip('failure');return;}
    const indexes=viaProxy ? compareProxyDns ? [...proxyDoH.keys()] : [] : directResolvers.slice(1).map((_,i)=>i+1);
    const index=new Map<string,Candidate>();
    const [initial]=candidates([{...baseline,addresses:baseline.addresses.slice(0,1)}],index);
    const url=new URL('/v1/models',this.target);
    const probe=(item:Candidate,deadline:AbortSignal)=>{
      const preference:DirectPreference={origin:url.origin,pool:item.pool,endpoint:item.answer.endpoint,
        probing:true,valid:()=>!deadline.aborted,discard:()=>{}};
      return measure(url,'GET',{...policy,preference},item.pool,deadline);
    };
    let winner:Candidate|undefined;
    try {
      // 原有线路立刻建连。其他解析器并行工作，已明显慢于成功线路的解析不阻塞预热。
      const enough=new AbortController(),finishDns=new AbortController();
      const limit=AbortSignal.any([signal,enough.signal,AbortSignal.timeout(4800)]);
      const dnsLimit=AbortSignal.any([signal,finishDns.signal]);
      let timer:NodeJS.Timeout|undefined,dnsTimer:NodeJS.Timeout|undefined;
      let measuring=false;
      const stopSoon=()=>{
        if (!timer) timer=setTimeout(()=>enough.abort(),viaProxy ? 1750 : 950).unref();
      };
      const measureOne=async (item:Candidate)=>{
        if (limit.aborted) return;
        const first=item.first=await probe(item,limit);
        item.metrics.ok=first.ok;
        item.metrics.latencyMs=first.ok?first.latencyMs:null;
        if (!first.ok && limit.aborted && !signal.aborted) item.metrics.cutoff=true;
        if (!first.ok) return;
        if (measuring) stopSoon();
        else dnsTimer=setTimeout(()=>finishDns.abort(),Math.max(480,baseline.metrics.dnsMs??0)).unref();
      };
      let entries:Candidate[];
      try {
        const primary=initial ? measureOne(initial) : Promise.resolve();
        const extra=await Promise.all(indexes.map(i=>readSource(i,sig=>read(this.target,policy,i,sig),dnsLimit,this.time)));
        status.resolvers.push(...extra.map(s=>s.metrics));
        entries=candidates([baseline,...extra],index);
        status.endpoints=entries.map(e=>e.metrics);
        measuring=true;
        if (initial?.metrics.ok) stopSoon();
        await Promise.all([primary,parallel(entries.filter(c=>c!==initial),initial?3:4,measureOne)]);
      } finally { clearTimeout(timer);clearTimeout(dnsTimer); }
      if (signal.aborted) {skip('failure');return;}
      if (!entries.length) {skip('dns');return;}
      const ranked=entries.flatMap(item=>item.metrics.ok && item.metrics.latencyMs!=null
        ? item.sources.filter(s=>s.until>this.time()).map(s=>({item,source:s,score:s.dnsMs+item.metrics.latencyMs!})) : [])
        .sort((a,b)=>a.score-b.score || a.source.resolver-b.source.resolver);
      const tried=new Set<Candidate>();
      let failure:NetworkMeasurement[]|undefined;
      for (const {item,source} of ranked) {
        if (signal.aborted || tried.has(item) || tried.size>=2 || source.until<=this.time()) continue;
        tried.add(item);
        const again=await probe(item,signal);
        if (!again.ok) {
          item.metrics.ok=false;
          failure=[item.first!,again];continue;
        }
        if (signal.aborted || this.controller!==controller || scope!==this.scope(policy,true) || source.until<=this.time()) {
          skip('changed');return;
        }
        this.retire();
        winner=item;
        const pick:DirectPreference={origin:this.target.origin,pool:item.pool,endpoint:item.answer.endpoint,
          probing:false,valid:()=>this.cached?.pick===pick && this.time()<source.until,
          discard:()=>{ if(this.cached?.pick===pick) this.reset('failure'); }};
        this.cached={pick,scope,expires:source.until};
        this.refreshAt=source.until-Math.min(15_000,(source.until-this.time())/5);
        status.state='ready';status.winner=item.metrics.id;status.selectedResolver=source.resolver;
        status.reused=again.reused;status.expiresAt=new Date(source.until).toISOString();
        // 物理网卡的跳数由网卡桥测量，不把默认网卡或代理入口的结果混进来。
        if (!viaProxy) void this.hopCounts(policy,entries,status,controller.signal).catch(()=>{});
        const first={...item.first!,dnsMs:viaProxy && !source.resolver ? null : source.dnsMs,latencyMs:source.dnsMs+item.metrics.latencyMs!};
        return [first,again];
      }
      skip('failure');
      return failure ?? (initial?.first && !initial.first.ok ? [initial.first] : undefined);
    } finally {
      for (const item of index.values()) if (item!==winner) item.pool.close();
      if (status.state==='checking') skip('failure');
    }
  }
}
