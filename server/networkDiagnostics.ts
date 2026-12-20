import dns from 'node:dns/promises';
import { preferenceReport } from '../shared/directDns.js';
import os from 'node:os';
import { isIP, BlockList } from 'node:net';
import type { NetworkDnsEvidence, NetworkMeasurement, NetworkStage, StartupNetworkProbeOutcome, StartupNetworkCheckResult } from '../shared/types.js';
import { elapsed, now, ApiError } from './common.js';
import { isPublic } from './publicAddress.js';
import { ProbeClock, RoutePool } from './routePool.js';
import { networkTags, probeOnRoute, readBodyBytes, type DirectPolicy } from './upstreamTransport.js';

const fake = new BlockList();
fake.addSubnet('198.18.0.0', 15);
const phases: Record<NetworkStage, string> = { dns:'解析', connect:'建连', tunnel:'代理隧道', tls:'TLS 握手', response:'等响应头', read:'读取' };
export type Lookup = (hostname: string) => Promise<{address: string; family: number}[]>;

export function withDeadline<T>(task: Promise<T>, signal: AbortSignal): Promise<T> {
  return new Promise((resolve, reject) => {
    const abort = () => reject(signal.reason);
    signal.addEventListener('abort', abort, { once: true });
    task.then(resolve, reject).finally(() => signal.removeEventListener('abort', abort));
    if (signal.aborted) abort();
  });
}

export function tunnelHint(): boolean {
  try {
    return Object.entries(os.networkInterfaces()).some(([name, addrs]) =>
      /^(?:utun|tun|tap|wg)\d*\b|clash|mihomo|wintun|wireguard|tailscale|sing-box/i.test(name)
      && addrs?.some(a => !a.internal));
  } catch { return false; }
}

// 只查询操作系统当前使用的解析器。保留计数和类型，不收集解析出的地址、网卡名或 DNS 服务器地址。
export async function inspectDns(url: URL, signal: AbortSignal, lookup: Lookup = name => dns.lookup(name, {all:true}), skip = false, onPublic?: (addresses:string[])=>void): Promise<NetworkDnsEvidence> {
  const host = url.hostname.replace(/^\[|\]$/g, '');
  const evidence: NetworkDnsEvidence = { kind:'skipped', addressCount:0, ipv4:0, ipv6:0, durationMs:null,
    tunnelHint:tunnelHint(), detail:'未测，当前策略禁止本机直连解析。' };
  if (skip) return evidence;
  if (isIP(host) || !host.includes('.') || /\.(?:local|localhost|internal|lan)\.?$/i.test(host)) {
    return { ...evidence, detail:'未测，目标为地址字面量或本地名称。' };
  }
  const start = performance.now();
  try {
    const records = await withDeadline(lookup(host), signal);
    const unique = [...new Set(records.map(r => r.address).filter(ip => isIP(ip)))];
    evidence.addressCount = unique.length;
    evidence.ipv4 = unique.filter(ip => isIP(ip) === 4).length;
    evidence.ipv6 = unique.length - evidence.ipv4;
    const countVirtual = unique.filter(ip => fake.check(ip, isIP(ip) === 4 ? 'ipv4' : 'ipv6')).length;
    const countPublic = unique.filter(isPublic).length;
    if (!unique.length) {
      evidence.kind = 'no-record'; evidence.detail = '系统解析器没有返回地址记录。';
    } else if (countVirtual) {
      evidence.kind = 'virtual'; evidence.detail = '命中常见 Fake-IP 地址段，可能由代理或 TUN 分配，不能据此判定污染。';
    } else if (countPublic === unique.length) {
      onPublic?.(unique);
      evidence.kind = 'public'; evidence.detail = unique.length > 1
        ? '返回多个公网地址，CDN 分流常见此现象。' : '系统解析返回公网地址。';
    } else {
      evidence.kind = countPublic ? 'mixed' : 'nonpublic';
      evidence.detail = countPublic ? '同时返回公网和非公网地址，可能存在分流或内部解析。' : '仅返回本地、保留或虚拟地址，需结合网络策略判断。';
    }
  } catch (e) {
    const tags = networkTags(e);
    if (signal.aborted || tags.some(t => t === 'ETIMEOUT' || t === 'ETIMEDOUT' || t === 'TimeoutError')) {
      evidence.kind = 'timeout'; evidence.detail = '系统解析超时。';
    } else if (tags.some(t => t === 'ENOTFOUND' || t === 'ENODATA')) {
      evidence.kind = 'no-record'; evidence.detail = '系统解析未找到记录。';
    } else {
      evidence.kind = 'failed'; evidence.detail = '系统解析暂时失败，建议复测。';
    }
  }
  evidence.durationMs = elapsed(start);
  return evidence;
}

function describeError(err: unknown, signal: AbortSignal, phase: NetworkStage): string {
  const prefix = phases[phase];
  const tags = networkTags(err);
  if (signal.aborted || tags.some(t => t === 'ETIMEDOUT' || t === 'TimeoutError') ||
      err instanceof ApiError && err.code === 'UPSTREAM_CONNECT_TIMEOUT') {
    return signal.aborted && signal.reason?.name !== 'TimeoutError' ? '检测已取消' : prefix + '超时';
  }
  if (err instanceof ApiError && err.code === 'UPSTREAM_PROXY') return /验证/.test(err.message) ? '代理要求认证' : '代理拒绝建立隧道';
  if (tags.some(t => /TLS|CERT|ERR_SSL|SELF_SIGNED|UNABLE_TO_VERIFY/.test(t))) return 'TLS 证书或握手失败';
  const code = tags.find(t => ['ECONNRESET','ENETUNREACH','ECONNREFUSED','EAI_AGAIN','ENOTFOUND','EHOSTUNREACH','EPIPE'].includes(t));
  return prefix + '失败' + (code ? '（' + code + '）' : '');
}

export async function measure(url: URL, method: 'HEAD'|'GET', policy: DirectPolicy, pool: RoutePool, signal: AbortSignal): Promise<NetworkMeasurement> {
  const clock = new ProbeClock(), item = clock.data;
  try {
    const response = await probeOnRoute(url, method, policy, signal, pool, clock);
    // 不记录正文。若反代把探测误导向网页或登录页面，避免将其视为可用 API。
    const body = response.body ? await readBodyBytes(response,32 * 1024,true) : null;
    const api = method === 'GET';
    const html = /text\/html/i.test(response.headers.get('content-type') ?? '') ||
      !!body && /^\s*<(?:!doctype\s+html|html)\b/i.test(body.subarray(0,128).toString('utf8'));
    const json = /json/i.test(response.headers.get('content-type') ?? '') ||
      !!body && /^\s*[{[]/.test(body.subarray(0,128).toString('utf8'));
    item.ok = api ? !html && (response.status === 401 || (response.ok && (!policy.preference || json))) : response.ok;
    if (!item.ok) {
      item.failedAt = 'response';
      item.error = api && html ? 'API 返回网页，未确认接口可用' :
        [301,302,303,307,308].includes(response.status) ? '重定向，未跟随' :
        response.status === 429 ? '已限流' : 'HTTP ' + response.status;
    }
  } catch (err) {
    item.failedAt = clock.phase;
    item.error = describeError(err, signal, clock.phase);
    item.latencyMs = elapsed(clock.started);
  }
  return item;
}

export async function checkPath(url: URL, policy: DirectPolicy, signal: AbortSignal,
  preselect?: () => Promise<NetworkMeasurement[] | undefined>): Promise<StartupNetworkProbeOutcome> {
  // 网页使用独立连接并行探测，避免 API 卡住时连首页可用性也无法判断。
  // 两次 API 访问独占同一个池，确保复用的是第一次的连接。
  const pool = new RoutePool(), webPool = new RoutePool();
  try {
    const home = measure(new URL('/', url), 'HEAD', policy, webPool, signal);
    const apiUrl = new URL('/v1/models', url);
    // 直连预选的两次无凭据探测也用作诊断，避免向同一入口再次发送请求。
    const api = await preselect?.() ?? [];
    if (!api.length) {
      api.push(await measure(apiUrl, 'GET', policy, pool, signal));
      if (api[0].ok && !signal.aborted) api.push(await measure(apiUrl, 'GET', policy, pool, signal));
    }
    const first = api[0];
    const failed = api.find(m => !m.ok);
    return { api, website:await home, ok: !failed, configured: true, testedAt: now(),
      statusCode: (failed ?? first).statusCode, latencyMs: (failed ?? first).latencyMs, error: failed?.error ?? null };
  } finally { pool.close(); webPool.close(); }
}

const ms = (value: number | null) => value === null ? '未测' : value + ' ms';
export function measurementText(m?: NetworkMeasurement) {
  if (!m) return '未测';
  return [
    m.statusCode ? 'HTTP ' + m.statusCode : null, m.error,
    m.reused ? '复用连接' : '新连接', (m.statusCode ? '至响应头 ' : '已等待 ') + ms(m.latencyMs),
    m.dnsMs === null ? null : '解析 ' + ms(m.dnsMs),
    !m.reused && '建连 ' + ms(m.connectMs), m.tunnelMs === null ? null : '隧道 ' + ms(m.tunnelMs),
    !m.reused && 'TLS ' + ms(m.tlsMs), '等响应 ' + ms(m.waitMs),
  ].filter(Boolean).join(' · ');
}

export function formatNetworkReport(r: StartupNetworkCheckResult): string {
  const dns = r.dns, route = r.routing;
  const labels = { inherit:'沿用原设置', direct:'直连路径', proxy:'已有代理', auto:'自动择优', blocked:'无可用的已授权出口' };
  const lines = ['Phuket Switch 网络诊断', '检测时间：' + (r.finishedAt ?? '尚未完成'),
    '服务：' + new URL(r.targetUrl).origin, '策略：' + labels[route.config.mode] + '，当前：' + labels[route.active],
    '依据：' + route.reason, 'DNS：' + (dns ? dns.detail + '（IPv4 ' + dns.ipv4 + ' / IPv6 ' + dns.ipv6 + '，' + ms(dns.durationMs) + '）' : '未测')];
  if (dns?.tunnelHint) lines.push('检测到隧道网卡迹象，未证明指定流量经由该网卡。');
  for (const [title, result] of [['直连',r.direct], ['代理',r.proxy]] as const) {
    lines.push(title + '：' + (result?.label ?? '未测'));
    if (result?.skipped || !result?.api) { lines.push('  未测：' + (result?.error ?? '无测量数据')); continue; }
    lines.push('  API 初次：' + measurementText(result.api[0]), '  API 再次：' + measurementText(result.api[1]),
      '  首页 HEAD：' + measurementText(result.website));
  }
  lines.push(...preferenceReport(route.directPath),...preferenceReport(route.proxyPath));
  const advice = r.recommendation?.summary ?? '等待检测完成。';
  lines.push('建议：' + (advice === route.reason ? '保持当前策略，出现异常时重新诊断。' : advice),
    '说明：401 表示已到达需要鉴权的 API 入口。复用时无需重新建连或 TLS。未测登录、付费推理、模型速度及网页静态资源。');
  return lines.join('\n');
}
