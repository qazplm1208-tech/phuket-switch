import http from 'node:http';
import https from 'node:https';
import tls from 'node:tls';
import { createConnection, isIP, type Socket } from 'node:net';
import { once } from 'node:events';
import { Readable } from 'node:stream';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { publicConnectTarget } from './publicAddress.js';
import { ApiError, isRecord } from './common.js';

import { ProbeClock, RoutePool, openRoute, routeKey, type RouteRequest } from './routePool.js';

const runFile = promisify(execFile);
const settingsKey = 'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings';
const unbracket = (host: string) => host.replace(/^\[|\]$/g, '');
const portOf = (url: URL) => url.port || (url.protocol === 'https:' ? '443' : '80');
function proxyAddress(raw?: string): URL | undefined {
  const value = raw?.trim();
  if (!value || /[\s\\]/.test(value)) return;
  try {
    const url = new URL(value.includes('://') ? value : `http://${value}`);
    if (/^https?:$/.test(url.protocol) && url.hostname && url.pathname === '/' && !url.search && !url.hash) return url;
  } catch { /* Ignore invalid or unsupported proxy settings. */ }
}
export function parseWindowsProxyServer(value: string, protocol: string): URL | undefined {
  const entries = value.split(';').map(s => s.trim());
  const prefix = protocol.replace(/:$/, '').toLowerCase() + '=';
  const specific = entries.find(s => s.toLowerCase().startsWith(prefix));
  return proxyAddress(specific ? specific.slice(prefix.length) : entries.find(s => s && !s.includes('=')));
}
export function parseInternetSettings(output: string) {
  if (!/^\s*ProxyEnable\s+REG_DWORD\s+(?:0x0*1|1)\s*$/im.test(output)) return null;
  const setting = (name: string) => new RegExp(`^\\s*${name}\\s+REG_SZ[ \\t]+([^\\r\\n]+)`, 'im').exec(output)?.[1]?.trim() ?? '';
  return { server: setting('ProxyServer'), bypass: setting('ProxyOverride') };
}
let registryCache: { expires: number; value: Promise<ReturnType<typeof parseInternetSettings>> } | undefined;
function readWindowsSettings() {
  return runFile('reg.exe', ['query', settingsKey], { windowsHide: true, timeout: 1500, maxBuffer: 256 * 1024 })
    .then(({ stdout }) => parseInternetSettings(stdout), () => null);
}
function windowsSettings() {
  if (process.platform !== 'win32') return null;
  if (!registryCache || registryCache.expires <= Date.now()) {
    registryCache = { expires: Date.now() + 10_000, value: readWindowsSettings() };
  }
  return registryCache.value;
}
export function parseDarwinScutilProxy(output: string): string | undefined {
  const settings = new Map<string, string>();
  let nested = 0;
  for (const raw of output.split(/\r?\n/)) {
    const line = raw.trim();
    if (line === '<dictionary> {') continue;
    if (line.endsWith('{')) { nested++; continue; }
    if (line === '}') { nested = Math.max(0, nested - 1); continue; }
    // Scoped interfaces and exception lists are not global proxy settings.
    const entry = !nested && /^(HTTPS?(?:Enable|Proxy|Port))\s*:\s*(.*)$/.exec(line);
    if (entry) settings.set(entry[1], entry[2]);
  }
  for (const prefix of ['HTTPS', 'HTTP']) {
    if (settings.get(`${prefix}Enable`) !== '1') continue;
    const host = settings.get(`${prefix}Proxy`), port = settings.get(`${prefix}Port`) ?? '';
    if (!host || /[\s\\/@?#]/.test(host) || !/^\d+$/.test(port) || +port < 1 || +port > 65535) continue;
    const url = URL.parse(`http://${isIP(host) === 6 ? `[${host}]` : host}:${+port}`);
    if (url?.hostname) return `http://${url.hostname}:${+port}`;
  }
}
let scutilCache: { expires: number; value: Promise<URL | undefined> } | undefined;
function readDarwinSettings() {
  return runFile('/usr/sbin/scutil', ['--proxy'], { timeout: 1500, maxBuffer: 256 * 1024 })
    .then(({ stdout }) => proxyAddress(parseDarwinScutilProxy(stdout)), () => undefined);
}
function darwinSettings() {
  if (!scutilCache || scutilCache.expires <= Date.now()) {
    scutilCache = { expires: Date.now() + 10_000, value: readDarwinSettings() };
  }
  return scutilCache.value;
}
export function isLoopbackUrl(url: URL) {
  const host = unbracket(url.hostname.toLowerCase()).replace(/\.$/, '');
  return host === 'localhost' || host.endsWith('.localhost') || (isIP(host) === 4 && host.startsWith('127.')) || host === '::1' || /^::ffff:7f[\da-f]{2}:/.test(host);
}
export const connectAuthority = (url: URL) => `${url.hostname}:${portOf(url)}`;
// 只在指定服务同源且出口类型一致时使用。物理网卡桥返回的是短期选择标记。
export type DirectEndpoint = { kind:'skip-proxy'; address:string } | { kind:'bridge'; handle:string }
  | { kind:'configured-proxy'; address?:string };
export interface DirectPreference {
  origin:string;
  endpoint:DirectEndpoint;
  pool:RoutePool;
  probing:boolean;
  valid:()=>boolean;
  discard:()=>void;
}
export type DirectPolicy = (
  | { kind: 'skip-proxy' }
  | { kind: 'bridge'; proxyUrl: URL; authorityGrant?: string }
  | { kind: 'configured-proxy'; proxyUrl: URL; authorityGrant?: never }
) & { onUnavailable?: () => void; preference?:DirectPreference; inherited?:boolean };
export type PolicyResolver = (url: URL, signal?: AbortSignal) => Promise<DirectPolicy | undefined>;
const resolvers = new Set<PolicyResolver>();
const fallbackPool = new RoutePool();
const routePools = new Map<PolicyResolver, RoutePool>();
function currentPool() {
  const current = [...resolvers].at(-1);
  return current && routePools.get(current) || fallbackPool;
}
export function setDirectBypassResolver(resolver: PolicyResolver) {
  resolvers.add(resolver);
  routePools.set(resolver, new RoutePool());
  return () => {
    resolvers.delete(resolver);
    routePools.get(resolver)?.close();
    routePools.delete(resolver);
  };
}
function bypassesProxy(url: URL, list: string) {
  const host = unbracket(url.hostname.toLowerCase()).replace(/\.$/, '');
  if (isLoopbackUrl(url)) return true;
  return list.toLowerCase().split(/[,;\s]+/).some(entry => {
    if (!entry) return false;
    if (entry === '*' || (entry === '<local>' && !host.includes('.') && !isIP(host))) return true;
    const [, pattern, port] = /^(\[[^\]]+\]|[^:]+)(?::(\d+))?$/.exec(entry) ?? [];
    if (!pattern || (port && port !== portOf(url))) return false;
    const suffix = unbracket(pattern).replace(/^\*?\./, '');
    return host === suffix || host.endsWith(`.${suffix}`);
  });
}
function envProxy(url: URL) {
  const env = process.env;
  return proxyAddress((url.protocol === 'https:' && (env.https_proxy || env.HTTPS_PROXY)) || env.http_proxy || env.HTTP_PROXY);
}
function nativeEnvProxy(url: URL) {
  return process.env.NODE_USE_ENV_PROXY === '1' || /(?:^|\s)--use-env-proxy(?:\s|$)/.test([process.env.NODE_OPTIONS, ...process.execArgv].join(' ')) ? envProxy(url) : undefined;
}
// undefined: no alternate route. null: force direct rather than reusing Node's env proxy.
async function alternateRoute(url: URL): Promise<URL | null | undefined> {
  const env = envProxy(url);
  const usedEnv = !!nativeEnvProxy(url);
  if (env && env.href !== proxyAddress(process.env.PHUKET_SYSTEM_PROXY)?.href) return usedEnv ? null : env;
  // Electron's proxy is a startup snapshot. A user may since have changed ports or stopped the proxy.
  const settings = await windowsSettings();
  if (settings && bypassesProxy(url, settings.bypass)) return usedEnv ? null : undefined;
  const live = process.platform === 'darwin' ? await darwinSettings() : settings && parseWindowsProxyServer(settings.server, url.protocol);
  if (live && (!usedEnv || live.href !== env?.href)) return live;
  return usedEnv ? null : env;
}
export function networkTags(error: unknown): string[] {
  const tags: string[] = [], pending = [error], seen = new Set<unknown>();
  while (pending.length && seen.size < 24) {
    const e = pending.shift();
    if (!isRecord(e) || seen.has(e)) continue;
    seen.add(e);
    for (const tag of [e.name, e.code]) if (typeof tag === 'string') tags.push(tag);
    if (e.cause) pending.push(e.cause);
    if (Array.isArray(e.errors)) pending.push(...e.errors.slice(0, 12));
  }
  return tags;
}
const preDeliveryCodes = new Set(['EAI_AGAIN', 'ENOTFOUND', 'ECONNREFUSED', 'ENETUNREACH', 'EHOSTUNREACH', 'UND_ERR_CONNECT_TIMEOUT']);
export function isPreDeliveryNetworkError(error: unknown): boolean {
  // Every leaf of an AggregateError must confirm the request could not have been delivered.
  let budget = 24;
  function confirmed(e: unknown): boolean {
    if (--budget < 0 || !isRecord(e)) return false;
    const known = preDeliveryCodes.has(e.code);
    if (e.code !== undefined && !known) return false;
    if (e.cause != null && !confirmed(e.cause)) return false;
    const children = Array.isArray(e.errors) && e.errors.length > 0;
    return (!children || e.errors.every(confirmed)) && (known || e.cause != null || children);
  }
  return confirmed(error);
}
function localBridge(proxy:URL,grant?:string) {
  return !!grant && proxy.protocol==='http:' && proxy.hostname==='127.0.0.1' && proxy.username==='bridge';
}

// 只有本机的已授权直连桥能处理预选。额外的控制头只发给该桥，绝不发给配置代理或服务站点。
async function bridgeControl(target:URL, policy:DirectPolicy, request:{resolver:number}|{handle:string}, signal:AbortSignal) {
  if (policy.kind!=='bridge' || !localBridge(policy.proxyUrl,policy.authorityGrant)) throw new Error('物理直连桥不可用。');
  const proxy=policy.proxyUrl;
  const body=await new Promise<Buffer>((resolve,reject)=>{
    const req=http.request({hostname:proxy.hostname,port:proxy.port,path:'/',method:'OPTIONS',signal,agent:false,
      headers:{host:connectAuthority(target),'x-phuket-direct-target':policy.authorityGrant!,
        ...('resolver' in request ? {'x-phuket-dns-option':String(request.resolver)} : {'x-phuket-direct-choice':request.handle}),
        'proxy-authorization':'Basic '+Buffer.from('bridge:'+decodeURIComponent(proxy.password)).toString('base64')}},
      res=>{
        const pieces:Buffer[]=[];
        let size=0;
        res.on('error',reject);
        res.on('data',(chunk:Buffer)=>{
          if ((size+=chunk.length)>8192) { res.destroy(new Error('直连桥结果过大。')); return; }
          pieces.push(chunk);
        });
        res.once('end',()=>res.statusCode===200 ? resolve(Buffer.concat(pieces)) : reject(new Error('直连桥未提供候选入口。')));
      });
    req.on('error',reject);req.end();
  });
  const data:unknown=JSON.parse(body.toString('utf8'));
  if (!isRecord(data)) throw new Error('直连桥结果无效。');
  return data;
}
export async function bridgeHops(target:URL,policy:DirectPolicy,handle:string,signal:AbortSignal):Promise<{hops:number|null;upperBound?:number}> {
  const result=await bridgeControl(target,policy,{handle},AbortSignal.any([signal,AbortSignal.timeout(13_000)]));
  const valid=(n:unknown):n is number=>typeof n==='number' && Number.isInteger(n) && n>0 && n<=30;
  if (valid(result.hops)) return {hops:result.hops};
  return valid(result.upperBound)?{hops:null,upperBound:result.upperBound}:{hops:null};
}
export async function bridgeCandidates(target:URL, policy:DirectPolicy, resolver:number, signal:AbortSignal) {
  const data=await bridgeControl(target,policy,{resolver},signal);
  if (!Array.isArray(data.entries)) throw new Error('直连桥结果无效。');
  return {unsafe:data.unsafe===true, entries:data.entries.slice(0,12).flatMap(row=>{
    if (!isRecord(row) || typeof row.handle!=='string' || !/^[0-9a-f]{64}$/.test(row.handle) ||
        ![4,6].includes(row.family) || !Number.isFinite(row.ttl) || row.ttl<=0) return [];
    return [{endpoint:{kind:'bridge' as const,handle:row.handle}, family:row.family as 4|6, ttl:row.ttl as number}];
  })};
}

function tunnel(target: URL, proxy: URL, signal: AbortSignal, authorityGrant?: string, publicOnlyBridge = false, clock?: ProbeClock, handle?:string) {
  return new Promise<Socket>((resolve, reject) => {
    const authority = connectAuthority(target);
    const headers: Record<string, string> = { host: authority };
    if (publicOnlyBridge) headers['x-phuket-public-only'] = '1';
    if (handle && localBridge(proxy,authorityGrant)) headers['x-phuket-direct-choice'] = handle;
    if (authorityGrant) headers['x-phuket-direct-target'] = authorityGrant;
    if (proxy.username || proxy.password) headers['proxy-authorization'] = 'Basic ' + Buffer.from(`${decodeURIComponent(proxy.username)}:${decodeURIComponent(proxy.password)}`).toString('base64');
    const connect = (proxy.protocol === 'https:' ? https : http).request({ hostname: unbracket(proxy.hostname), port: portOf(proxy), method: 'CONNECT', path: authority, headers, signal, agent: false });
    if (clock) connect.once('socket', (socket: Socket) => {
      observeConnect(socket, unbracket(proxy.hostname), clock);
      socket.once('connect', () => clock.next('tunnel'));
    });
    connect.once('error', reject);
    connect.once('connect', (res, socket, head) => {
      if (res.statusCode !== 200) {
        socket.destroy(); reject(new ApiError(502, 'UPSTREAM_PROXY', res.statusCode === 407 ? '代理要求身份验证，请检查代理账号和密码。' : `代理未能建立连接（HTTP ${res.statusCode}），请检查代理设置。`)); return;
      }
      if (head.length) socket.unshift(head);
      resolve(socket);
    });
    connect.end();
  });
}
const noProxy = (url: URL) => bypassesProxy(url, [process.env.no_proxy, process.env.NO_PROXY].join(','));
export interface ProxyDiscovery {
  proxy: URL | null;
  required: boolean;
  excluded: boolean;
  source: 'environment' | 'system' | 'none';
}

// 显式环境变量属于进程级策略，不能因测速或连接失败切回直连。
export async function discoverProxy(url: URL): Promise<ProxyDiscovery> {
  const empty = { proxy: null, required: false, excluded: false, source: 'none' } as const;
  if (noProxy(url)) return { ...empty, excluded: true };
  const snapshot = proxyAddress(process.env.PHUKET_SYSTEM_PROXY);
  const raw = (url.protocol === 'https:' && (process.env.https_proxy || process.env.HTTPS_PROXY))
    || process.env.http_proxy || process.env.HTTP_PROXY || process.env.all_proxy || process.env.ALL_PROXY;
  const env = proxyAddress(raw);
  if (raw && (!env || env.href !== snapshot?.href)) {
    return { proxy: env ?? null, required: true, excluded: false, source: 'environment' };
  }
  if (process.platform === 'win32') {
    const settings = await windowsSettings();
    if (settings && bypassesProxy(url, settings.bypass)) return { ...empty, excluded: true };
    if (settings) return { ...empty, proxy: parseWindowsProxyServer(settings.server, url.protocol) ?? null, source: 'system' };
  }
  const system = process.platform === 'darwin' ? await darwinSettings() : undefined;
  const proxy = system ?? snapshot;
  return { ...empty, proxy: proxy ?? null, source: proxy ? 'system' : 'none' };
}

export function transportKey(url: URL, policy?: DirectPolicy) {
  if (!policy) return 'inherit';
  if (policy.kind === 'skip-proxy') return 'direct';
  return routeKey(url, policy.proxyUrl, policy.authorityGrant);
}

export function requestPolicy(url: URL, signal: AbortSignal, resolver = [...resolvers].at(-1)) {
  signal.throwIfAborted();
  return !isLoopbackUrl(url) ? resolver?.(url, signal) : undefined;
}
function preference(url:URL, policy?:DirectPolicy) {
  const pick=policy?.preference;
  if (!pick || pick.origin!==url.origin || policy?.kind!==pick.endpoint.kind || !pick.valid()) return;
  if (policy.kind==='bridge' && !localBridge(policy.proxyUrl,policy.authorityGrant)) return;
  if (policy.inherited && (policy.kind==='configured-proxy'
    ? !inheritsProxy(url,policy.proxyUrl) : !noProxy(url) && nativeEnvProxy(url))) return;
  return pick;
}
export function inheritsProxy(url:URL,proxy:URL) {
  return !noProxy(url) && nativeEnvProxy(url)?.href===proxy.href;
}
function validateHttpUrl(url: URL) {
  if (!/^https?:$/.test(url.protocol) || url.username || url.password) throw new ApiError(502, 'UPSTREAM_URL', '上游服务地址无效。');
}
const tlsToOrigin = (socket: Socket, host: string) => tls.connect({ socket, host, servername: isIP(host) ? undefined : host, rejectUnauthorized: true });

/** Dial only; no HTTP request or provider credentials have been delivered at this point. */
export async function dialUpstreamSocket(input: URL, signal: AbortSignal, policyForRequest?: PolicyResolver): Promise<{ socket: Socket; secure: boolean }> {
  const url = new URL(input);
  if (url.protocol === 'ws:') url.protocol = 'http:';
  if (url.protocol === 'wss:') url.protocol = 'https:';
  validateHttpUrl(url);
  const secure = url.protocol === 'https:';
  let policy = await requestPolicy(url, signal, policyForRequest);
  const preferred=preference(url,policy);
  if (policy?.inherited && !preferred) policy=undefined;
  async function dial(proxy?: URL | null, grant?: string) {
    return { socket: await openSelectedSocket(url, url, signal, proxy, grant, false, undefined, preferred), secure };
  }
  // Explicit physical/skip-proxy policies are fail-closed, just as for adaptiveFetch.
  if (policy) {
    try { return await (policy.kind === 'skip-proxy' ? dial() : dial(policy.proxyUrl, policy.authorityGrant)); }
    catch (err) { noteUnavailable(policy, signal, err); throw err; }
  }
  if (noProxy(url)) return dial();
  try { return await dial(nativeEnvProxy(url)); }
  catch (e) {
    signal.throwIfAborted();
    const alternate = await alternateRoute(url);
    if (alternate === undefined) throw e;
    return dial(alternate);
  }
}

// 只上报能确定尚未送达的连接故障。这里不重放请求，后续请求仍遵守原有重试预算。
function noteUnavailable(policy: DirectPolicy, signal: AbortSignal, err: unknown) {
  if (!signal.aborted && (isPreDeliveryNetworkError(err) || err instanceof ApiError && err.code === 'UPSTREAM_CONNECT_TIMEOUT')) {
    policy.onUnavailable?.();
  }
}

type DialRoute = { target: URL; publicOnlyBridge: boolean };
function observeConnect(socket: Socket, host: string, clock: ProbeClock) {
  if (isIP(host)) return;
  clock.phase = 'dns';
  socket.once('lookup', err => { if (!err) clock.next('connect'); });
}

async function openSelectedSocket(url:URL,target:URL,signal:AbortSignal,proxy?:URL|null,grant?:string,
  publicOnly=false,clock?:ProbeClock,selected?:DirectPreference) {
  if (!selected || !selected.valid()) return openOriginSocket(url,target,signal,proxy,grant,publicOnly,clock);
  const started=performance.now();
  const originalTunnel=selected.endpoint.kind==='configured-proxy' && !selected.endpoint.address;
  try {
    return await openOriginSocket(url,target,signal,proxy,grant,publicOnly,clock,selected.endpoint,
      selected.probing || originalTunnel ? 12_000 : 4000);
  } catch (e) {
    // 只有尚未写出任何业务数据的建连失败才回到原域名，仍遵守同一出口和原来的总建连时限。
    if (selected.probing || signal.aborted) throw e;
    selected.discard();
    if (originalTunnel) throw e;
    const remaining=Math.floor(12_000-(performance.now()-started));
    if (remaining<=0) throw e;
    return openOriginSocket(url,target,signal,proxy,grant,publicOnly,clock,undefined,remaining);
  }
}

async function openOriginSocket(url: URL, target: URL, signal: AbortSignal, proxy?: URL | null, grant?: string, publicOnly = false, clock?: ProbeClock, endpoint?:DirectEndpoint, timeout=12_000) {
  // 拨号与 TLS 单独限时，握手后解除计时，流式读取仍按代理的空闲超时处理。
  const deadline = AbortSignal.any([signal, AbortSignal.timeout(timeout)]);
  deadline.throwIfAborted();
  let socket: Socket | undefined;
  try {
    if (proxy) {
      let via=target;
      if (endpoint?.kind==='configured-proxy' && endpoint.address) {
        via=new URL(target);
        via.hostname=isIP(endpoint.address)===6?'['+endpoint.address+']':endpoint.address;
      }
      socket=await tunnel(via,proxy,deadline,grant,publicOnly,clock,endpoint?.kind==='bridge'?endpoint.handle:undefined);
    } else {
      const host = endpoint?.kind==='skip-proxy' ? endpoint.address : unbracket(target.hostname);
      socket = createConnection({ host, port: Number(portOf(target)) });
      if (clock) observeConnect(socket, host, clock);
      await once(socket, 'connect', { signal: deadline });
    }
    deadline.throwIfAborted();
    if (url.protocol === 'https:') {
      clock?.next('tls');
      socket = tlsToOrigin(socket, unbracket(url.hostname));
      await once(socket, 'secureConnect', { signal: deadline });
    }
    deadline.throwIfAborted();
    clock?.next('response');
    return socket;
  } catch (err) {
    socket?.destroy();
    if (!signal.aborted && deadline.aborted) throw new ApiError(504, 'UPSTREAM_CONNECT_TIMEOUT', '建立上游连接超时。');
    throw err;
  }
}

async function nodeRequest(url: URL, init: RequestInit, signal: AbortSignal, proxy?: URL | null, authorityGrant?: string, dial?: DialRoute, pool = currentPool(), clock?: ProbeClock, selected?:DirectPreference): Promise<Response> {
  signal.throwIfAborted();
  const secure = url.protocol === 'https:', headers = new Headers(init.headers);
  headers.delete('proxy-authorization'); headers.set('accept-encoding', 'identity');
  let body = init.body;
  if (body instanceof FormData) {
    // Use fetch's multipart encoder (including its boundary) on the Node/bridge path too.
    const encoded = new Response(body);
    headers.set('content-type', encoded.headers.get('content-type')!);
    body = new Uint8Array(await encoded.arrayBuffer());
  }
  if (body != null && typeof body !== 'string' && !(body instanceof Uint8Array)) throw new TypeError('Expected a string or byte request body');
  const target = dial?.target ?? url;
  if (target !== url) headers.set('host', url.host);
  signal.throwIfAborted();
  if (selected && (dial || !selected.valid())) selected=undefined;
  if (selected) pool=selected.pool;
  const key = routeKey(url, proxy, authorityGrant, dial?.target, !!dial?.publicOnlyBridge);
  const options: RouteRequest = {
    method: init.method, headers: Object.fromEntries(headers), signal,
    agent: pool.get(key, secure),
    [openRoute]: () => openSelectedSocket(url, target, signal, proxy, authorityGrant, dial?.publicOnlyBridge, clock,selected),
  };
  return new Promise<Response>((resolve, reject) => {
    const req = (secure ? https : http).request(url, options, res => {
      const fields = new Headers();
      for (let i = 0; i < res.rawHeaders.length; i += 2) fields.append(res.rawHeaders[i], res.rawHeaders[i + 1]);
      const status = res.statusCode!, empty = init.method === 'HEAD' || [204, 205, 304].includes(status);
      clock?.response(status);
      if (empty) {
        // HEAD 等无正文响应必须先释放套接字，紧接着的请求才能真正复用。
        res.once('error',reject);
        res.once('end', () => resolve(new Response(null, {status, headers:fields})));
        res.resume();
      } else resolve(new Response(Readable.toWeb(res), { status, headers: fields }));
    });
    req.once('socket', socket => {
      socket.setTimeout(0);
      if (clock && req.reusedSocket) {
        clock.data.reused = true;
        clock.phase = 'response';
      }
    });
    req.once('error', err=>{
      if (!signal.aborted && selected && !selected.probing) selected.discard();
      reject(err);
    });
    req.end(body ?? undefined);
  });
}

// 仅允许通过已经确认的代理访问内置 DoH，不使用系统解析或代理失败后的直连回退。
export async function readDnsViaProxy(url:URL, policy:DirectPolicy, signal:AbortSignal) {
  if (policy.kind!=='configured-proxy' || url.protocol!=='https:' || noProxy(url) ||
      !['https://dns.google','https://cloudflare-dns.com'].includes(url.origin))
    throw new Error('未授权的加密解析出口。');
  const pool=new RoutePool();
  try {
    const response=await nodeRequest(url,{method:'GET',headers:{accept:'application/dns-json'}},signal,
      policy.proxyUrl,undefined,undefined,pool);
    if (!response.ok || !/json/i.test(response.headers.get('content-type')??'')) {
      void response.body?.cancel().catch(()=>{});
      throw new Error('代理未能取得 DNS 结果。');
    }
    return JSON.parse((await readBodyBytes(response,32768,false)).toString('utf8')) as unknown;
  } finally { pool.close(); }
}

// 探测和业务共用拨号逻辑，但不携带业务头、请求体、重试或自动重定向。
export function probeOnRoute(url: URL, method: 'HEAD' | 'GET', policy: DirectPolicy, signal: AbortSignal, pool: RoutePool, clock: ProbeClock) {
  validateHttpUrl(url);
  const proxy = policy.kind === 'skip-proxy' ? null : policy.proxyUrl;
  const grant = policy.kind === 'bridge' ? policy.authorityGrant : undefined;
  return nodeRequest(url, { method, redirect: 'manual' }, signal, proxy, grant, undefined, pool, clock,preference(url,policy));
}

// Shared bounded reader: a login retry must not buffer an arbitrary proxy/HTML response.
export async function readBodyBytes(response: Response, limit: number, truncate = false, onChunk?: () => void) {
  const reader = response.body?.getReader();
  if (!reader) return Buffer.alloc(0);
  let length = 0; const chunks: Uint8Array[] = [];
  try {
    for (;;) {
      const { done, value } = await reader.read(); if (done) break;
      onChunk?.();
      if (length + value.length > limit) {
        await reader.cancel();
        if (!truncate) throw new ApiError(502, 'UPSTREAM_ERROR', '上游响应过大。');
        chunks.push(value.subarray(0, limit - length)); length = limit; break;
      }
      chunks.push(value); length += value.length;
    }
    return Buffer.concat(chunks, length);
  } finally { reader.releaseLock(); }
}
const jsonMime = (response: Response) => /^(?:application|text)\/(?:[\w.+-]+\+)?json$/i.test((response.headers.get('content-type') ?? '').split(';')[0].trim());
function proxyCannotConnect(response: Response, proxy: URL) {
  if (![403, 503].includes(response.status) || jsonMime(response) || response.headers.has('cf-mitigated') || response.headers.has('www-authenticate') || response.headers.has('proxy-authenticate')) return false;
  // RFC 9209: require the configured proxy itself to report a pre-delivery failure.
  // A site's 403, a proxy policy refusal, or a browser challenge is not a connection failure.
  const lastHop = response.headers.get('proxy-status')?.split(',').at(-1);
  if (!lastHop) return false;
  const [id, ...params] = lastHop.split(';').map(s => s.trim().toLowerCase());
  return [proxy.host, proxy.hostname].includes(id.replace(/^"|"$/g, '')) && params.some(s => /^error=(?:connection_refused|connection_timeout|dns_error|destination_unavailable)$/.test(s));
}
async function directLoginAfterProxyError(url: URL, init: RequestInit, signal: AbortSignal, original: Response) {
  // Keep the original status and edge metadata, not its HTML or stale body length.
  const headers = new Headers(original.headers);
  for (const field of ['content-length', 'content-encoding', 'set-cookie']) headers.delete(field);
  const fallback = new Response(null, { status: original.status, headers });
  await original.body?.cancel();
  try {
    const direct = await nodeRequest(url, init, signal, null);
    if (direct.status === 204) return direct;
    if (!jsonMime(direct) && !direct.ok) { await direct.body?.cancel(); return fallback; }
    const bytes = await readBodyBytes(direct, 1024 * 1024);
    if (!bytes.length && direct.ok && direct.headers.has('set-cookie')) return new Response(null, { status: direct.status, headers: direct.headers });
    JSON.parse(bytes.toString('utf8'));
    return new Response(bytes, { status: direct.status, headers: direct.headers });
  } catch { signal.throwIfAborted(); return fallback; }
}

export async function adaptiveFetch(input: string | URL, init: RequestInit & { signal: AbortSignal; publicOnly?: boolean }, send: typeof fetch = fetch, policyForRequest?: PolicyResolver): Promise<Response> {
  let url = new URL(input), retried = false;
  const { signal } = init;
  validateHttpUrl(url);
  for (let redirects = 0; ; redirects++) {
    let response: Response;
    const local = isLoopbackUrl(url);
    let policy = await requestPolicy(url, signal, policyForRequest);
    const preferred = init.publicOnly ? undefined : preference(url,policy);
    if (policy?.inherited && (!preferred || send!==fetch)) policy=undefined;
    signal.throwIfAborted();
    if (!policy && send !== fetch && !init.publicOnly) return send(url, init);
    // Pin public asset connections, including CONNECT tunnels, to the checked address. The
    // physical bridge validates its own DNS result so lookups never escape the selected NIC.
    const dial = init.publicOnly ? { target: policy?.kind === 'bridge' ? url : await publicConnectTarget(url), publicOnlyBridge: policy?.kind === 'bridge' } : undefined;
    const viaNode = (proxy?: URL | null, grant?: string) => nodeRequest(url, init, signal, proxy, grant, dial,undefined,undefined,policy ? preferred : undefined);
    const bypass = noProxy(url);
    const loginProxy = !policy && !bypass && !retried && !redirects && init.method?.toUpperCase() === 'POST' && url.pathname === '/api/v1/auth/login' && typeof init.body === 'string' ? nativeEnvProxy(url) : undefined;
    if (policy) {
      try { response = policy.kind === 'skip-proxy' ? await viaNode() : await viaNode(policy.proxyUrl,policy.authorityGrant); }
      catch (err) { noteUnavailable(policy, signal, err); throw err; }
    } else if (local && !dial && !nativeEnvProxy(url)) response = await send(url, { ...init, redirect: 'manual' });
    else if (bypass) response = await viaNode();
    else try { response = dial ? await viaNode(nativeEnvProxy(url)) : await send(url, { ...init, redirect: 'manual' }); }
    catch (e) {
      signal.throwIfAborted();
      const mayReplay = /^(?:GET|HEAD)$/i.test(init.method ?? 'GET') || url.pathname === '/api/v1/auth/login' || isPreDeliveryNetworkError(e);
      if (retried || !mayReplay || (init.body != null && typeof init.body !== 'string' && !(init.body instanceof Uint8Array))) throw e;
      const alternate = await alternateRoute(url);
      if (alternate === undefined) throw e;
      retried = true; response = await viaNode(alternate);
    }
    if (loginProxy && !retried && proxyCannotConnect(response, loginProxy)) {
      return directLoginAfterProxyError(url, init, signal, response);
    }
    const location = response.headers.get('location');
    if (!location || ![301, 302, 303, 307, 308].includes(response.status) || init.redirect === 'manual') return response;
    await response.body?.cancel();
    const next = URL.parse(location, url.href);
    // Never forward credentials (including JSON passwords and x-api-key) to another origin.
    if (init.redirect === 'error' || redirects >= 5 || !next || next.origin !== url.origin || next.username || next.password) throw new ApiError(502, 'UPSTREAM_REDIRECT', '上游服务返回异常跳转，请检查地址或在浏览器中登录。');
    if ((response.status === 303 && init.method !== 'HEAD') || ([301, 302].includes(response.status) && init.method === 'POST')) {
      const headers = new Headers(init.headers); headers.delete('content-type'); headers.delete('content-length');
      init = { ...init, method: 'GET', body: undefined, headers };
    }
    url = next;
  }
}
