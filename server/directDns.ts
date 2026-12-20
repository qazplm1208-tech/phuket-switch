import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import dns from 'node:dns/promises';
import { isIP } from 'node:net';
import os from 'node:os';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { PHUKET_BASE_URL } from '../shared/constants.js';
import { directResolvers } from '../shared/directDns.js';
import type { DirectDnsComparison } from '../shared/types.js';
import { isPublic } from './publicAddress.js';
import { isRecord } from './common.js';
import { bridgeCandidates, readDnsViaProxy, type DirectEndpoint, type DirectPolicy } from './upstreamTransport.js';
import { withDeadline } from './networkDiagnostics.js';

export interface Answer { endpoint: DirectEndpoint; family: 4|6|null; ttl: number }
export interface DnsSource { metrics: DirectDnsComparison; addresses: Answer[]; received:number }
export type DirectQuery = (url:URL,policy:DirectPolicy,index:number,signal:AbortSignal)=>Promise<{unsafe:boolean;entries:Answer[]}>;
export type HopProbe = (address:string,signal:AbortSignal)=>Promise<number|null>;
export const timeToLive = 120;

export function networkIdentity() {
  try {
    // 只在当前进程比较网络环境，避免切换 Wi-Fi 或 VPN 后继续走上个网络的地址。
    const addresses = Object.entries(os.networkInterfaces()).flatMap(([name, rows])=>
      rows?.filter(a=>!a.internal).map(a=>[name,a.address,a.netmask,a.mac].join('/')) ?? []);
    return createHash('sha256').update(JSON.stringify([addresses.sort(),dns.getServers()])).digest('hex');
  } catch { return ''; }
}

export function systemAnswers(values: {address:string;ttl?:number}[]) {
  const unsafe=values.some(v=>!isIP(v.address) || !isPublic(v.address));
  const entries:Answer[]=unsafe ? [] : values.slice(0,12).flatMap(({address,ttl})=>{
    const family=isIP(address);
    if (!family || (ttl != null && (!Number.isFinite(ttl) || ttl<=0))) return [];
    return [{family:family as 4|6,ttl:Math.min(ttl ?? timeToLive,timeToLive),endpoint:{kind:'skip-proxy' as const,address}}];
  });
  return {unsafe,entries};
}

export const proxyDoH = new Map([[3,'https://cloudflare-dns.com/dns-query'],[4,'https://dns.google/resolve']]);

// 只接受从本次问题的名称出发、沿 CNAME 可达的同类型记录。无关记录不参与优选。
export function parseDnsAnswers(data:unknown,hostname:string,family:4|6) {
  const clean=(v:unknown)=>typeof v==='string'?v.toLowerCase().replace(/\.$/,''):'';
  const type=family===4?1:28;
  if (!isRecord(data) || data.Status!==0 || data.TC===true || !Array.isArray(data.Question) ||
      data.Question.length!==1 || data.Question[0]?.type!==type || clean(data.Question[0]?.name)!==hostname ||
      !Array.isArray(data.Answer)) return [];
  const rows=data.Answer.filter(isRecord);
  let target=hostname, ttl=timeToLive;
  for (let n=0;n<10;n++) {
    const alias=rows.find(r=>r.type===5 && clean(r.name)===target);
    if (!alias) break;
    if (!Number.isFinite(alias.TTL) || alias.TTL<=0 || !clean(alias.data)) return [];
    target=clean(alias.data);ttl=Math.min(ttl,alias.TTL);
  }
  return rows.filter(r=>r.type===type && clean(r.name)===target && typeof r.data==='string' &&
    isIP(r.data)===family && Number.isFinite(r.TTL)).map(r=>({address:r.data as string,ttl:Math.min(ttl,r.TTL)}));
}

async function proxyAnswers(url:URL,policy:DirectPolicy,index:number,signal:AbortSignal) {
  const endpoint=proxyDoH.get(index);
  if (!endpoint) throw new Error('当前解析器不支持代理加密解析。');
  const responses=await Promise.allSettled(([4,6] as const).map(async family=>{
    const target=new URL(endpoint);
    target.searchParams.set('name',url.hostname);
    target.searchParams.set('type',family===4?'A':'AAAA');
    return parseDnsAnswers(await readDnsViaProxy(target,policy,signal),url.hostname,family);
  }));
  const result=systemAnswers(responses.flatMap(r=>r.status==='fulfilled'?r.value:[]));
  return {unsafe:result.unsafe,entries:result.entries.map(r=>({
    ...r,endpoint:{kind:'configured-proxy' as const,address:r.endpoint.kind==='skip-proxy'?r.endpoint.address:undefined},
  }))};
}

export const queryDirect:DirectQuery = async (url,policy,index,signal)=>{
  if (url.origin!==PHUKET_BASE_URL || !directResolvers[index])
    throw new Error('不允许在这个出口或服务上预选 DNS。');
  signal.throwIfAborted();
  if (policy.kind==='configured-proxy') return proxyAnswers(url,policy,index,signal);
  if (policy.kind==='bridge') return bridgeCandidates(url,policy,index,signal);
  if (!index) return systemAnswers(await dns.lookup(url.hostname,{all:true}));
  // 每个解析器独立，绝不改动 Node 全局 DNS 或系统 DNS。仅查询固定的官方域名。
  const resolver=new dns.Resolver({timeout:1050,tries:1});
  resolver.setServers([directResolvers[index].address]);
  const cancel=()=>resolver.cancel();
  signal.addEventListener('abort',cancel,{once:true});
  try {
    const answers=await Promise.allSettled([resolver.resolve4(url.hostname,{ttl:true}),resolver.resolve6(url.hostname,{ttl:true})]);
    signal.throwIfAborted();
    return systemAnswers(answers.flatMap(r=>r.status==='fulfilled'?r.value:[]));
  } finally { signal.removeEventListener('abort',cancel); }
};

export async function readSource(index:number, read:(signal:AbortSignal)=>ReturnType<DirectQuery>,
  signal:AbortSignal, time:()=>number, systemMs?:number|null):Promise<DnsSource> {
  const start=performance.now(), deadline=AbortSignal.any([signal,AbortSignal.timeout(2000)]);
  const metrics:DirectDnsComparison={resolver:index,dnsMs:null,result:'unavailable',entries:[]};
  let addresses:Answer[]=[];
  try {
    deadline.throwIfAborted();
    const answer=await withDeadline(read(deadline),deadline);
    metrics.result=answer.unsafe?'unsafe':answer.entries.length?'ok':'unavailable';
    if (metrics.result==='ok') addresses=answer.entries;
  } catch { metrics.result=deadline.aborted?'timeout':'unavailable'; }
  metrics.dnsMs=systemMs ?? Math.round(performance.now()-start);
  return {metrics,addresses,received:time()};
}

function canonical(ip:string) {
  if (isIP(ip)===4) return ip;
  if (isIP(ip)===6) return new URL('http://['+ip+']/').hostname;
}

// 只认确实到达目标的最后一跳，不记录中间路由地址，不把超时或星号当作更短路径。
export function destinationHops(output:string,destination:string) {
  const expected=canonical(destination);
  if (!expected) return null;
  for (const line of output.split(/\r?\n/)) {
    const match=/^\s*(\d{1,2})\s+(.+)$/.exec(line);
    if (!match || !/\d+(?:[.,]\d+)?\s*(?:ms\b|毫秒)/i.test(match[2])) continue;
    const hops=Number(match[1]);
    if (hops>=1 && hops<=30 && match[2].split(/\s+/).some(word=>canonical(word)===expected)) return hops;
  }
  return null;
}
const run=promisify(execFile);
export const measureHops:HopProbe=async(address,signal)=>{
  const family=isIP(address);
  if (!family || !isPublic(address) || signal.aborted) return null;
  const win=process.platform==='win32';
  if (!win && process.platform!=='darwin') return null;
  const exe=win?join(process.env.SystemRoot || 'C:\\Windows','System32','tracert.exe'):
    family===6?'/usr/sbin/traceroute6':'/usr/sbin/traceroute';
  const args=win?['-d','-'+family,'-h','30','-w','230',address]:['-n','-q','1','-m','30','-w','1',address];
  try {
    const result=await run(exe,args,{signal,windowsHide:true,timeout:12_000,maxBuffer:32768,encoding:'utf8'});
    return destinationHops(result.stdout,address);
  } catch { return null; }
};
