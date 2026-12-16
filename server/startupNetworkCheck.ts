import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { PHUKET_BASE_URL } from '../shared/constants.js';
import type { StartupDnsFlushResult, StartupNetworkCheckRequest, StartupNetworkCheckResult, StartupNetworkProbeOutcome, StartupNetworkRecommendation } from '../shared/types.js';
import { ApiError, elapsed, now } from './common.js';
import type { SwitchDb } from './db.js';
import type { DirectBypassManager } from './directBypass.js';
import { adaptiveFetch, detectConfiguredProxy, networkTags, probeDirectSkipProxy, probeViaExplicitProxy, redactProxyUrl } from './upstreamTransport.js';
import { startupNetworkCheck } from './validation.js';

type Probe = (url: URL, signal: AbortSignal) => Promise<StartupNetworkProbeOutcome>;
export interface StartupNetworkCheckOptions {
  targetUrl?: string;
  timeoutMs?: number;
  probeDirect?: Probe;
  probeProxy?: Probe;
  flushDns?: (platform: NodeJS.Platform, signal: AbortSignal) => Promise<StartupDnsFlushResult>;
  platform?: NodeJS.Platform;
}

const commands: Partial<Record<NodeJS.Platform, string[][]>> = {
  win32: [['ipconfig.exe', '/flushdns']], darwin: [['dscacheutil', '-flushcache']],
  linux: [['resolvectl', 'flush-caches'], ['systemd-resolve', '--flush-caches']],
};
type RunCommand = (file: string, args: string[], options: { windowsHide: boolean; timeout: number; signal: AbortSignal }) => Promise<unknown>;
function failedFlush(command: string | null, attempted = true): StartupDnsFlushResult {
  return { attempted, succeeded: false, command, flushedAt: attempted ? now() : null,
    error: attempted ? '无法清空 DNS 缓存，请检查系统命令和权限。' : '当前系统不支持自动清空 DNS 缓存。' };
}
export async function flushDnsCache(platform: NodeJS.Platform, signal: AbortSignal, execute: RunCommand = promisify(execFile)): Promise<StartupDnsFlushResult> {
  const options = { windowsHide: true, timeout: 8000, signal };
  let command: string | null = null;
  for (const [file, ...args] of commands[platform] ?? []) {
    signal.throwIfAborted();
    command = [file, ...args].join(' ');
    try { await execute(file, args, options); } catch { continue; }
    if (platform === 'darwin') await execute('killall', ['-HUP', 'mDNSResponder'], options).catch(() => {});
    return { attempted: true, succeeded: true, command, flushedAt: now(), error: null };
  }
  return failedFlush(command, !!command);
}

function idle(targetUrl: string): StartupNetworkCheckResult {
  return { status: 'idle', targetUrl, startedAt: null, finishedAt: null, direct: null, proxy: null,
    initialDirect: null, initialProxy: null, dnsFlush: null, recheckedAfterFlush: false, recommendation: null };
}
function probeError(error: unknown, signal: AbortSignal): string {
  if (signal.aborted) return signal.reason?.name === 'TimeoutError' ? '连接超时' : '检测已取消';
  if (error instanceof ApiError && ['DIRECT_BYPASS_UNAVAILABLE', 'UPSTREAM_PROXY'].includes(error.code)) return error.message;
  const code = networkTags(error).find(tag => /^E[A-Z_]{2,32}$/.test(tag));
  return code ? `连接失败（${code}）` : '连接失败';
}

function recommend(result: StartupNetworkCheckResult, currentEnabled: boolean): StartupNetworkRecommendation | null {
  const { direct, proxy, dnsFlush } = result;
  if (!direct || !proxy) return null;
  const proxyFaster = direct.latencyMs !== null && proxy.latencyMs !== null &&
    proxy.latencyMs + 80 < direct.latencyMs && proxy.latencyMs < direct.latencyMs * 0.7;
  const flushStatus = dnsFlush?.succeeded ? '已自动清空 DNS 缓存' : dnsFlush?.error ?? '未清空 DNS 缓存';
  if (result.recheckedAfterFlush && (direct.ok || proxy.ok)) {
    const recovered = [direct.ok && `直连（${direct.latencyMs} ms）`, proxy.ok && `代理（${proxy.latencyMs} ms）`].filter(Boolean).join('、');
    return { kind: 'recovered_after_dns_flush', title: dnsFlush?.succeeded ? '已自动清空 DNS 缓存并恢复连接' : '复测时连接已恢复',
      summary: `首次检测直连失败（${result.initialDirect?.error}），代理不可用（${result.initialProxy?.error}）。${flushStatus}，复测时${recovered}已恢复。`,
      suggestedDirectBypassEnabled: direct.ok && (!proxy.ok || !proxyFaster), needsAttention: true };
  }
  if (!direct.ok && !proxy.ok) return {
    kind: 'all_failed', title: dnsFlush?.succeeded ? '直连与代理均不可达（已自动清空 DNS 缓存）' : '直连与代理均不可达',
    summary: `直连不可达（${direct.error}），代理不可用（${proxy.error}）。${flushStatus}。请检查本地网络连接和路由器、确认系统代理端口已开启，或在「网络直连」指定物理网卡与公共 DNS（223.5.5.5 / 119.29.29.29）。`,
    suggestedDirectBypassEnabled: null, needsAttention: true,
  };
  if (!proxy.ok && !proxy.configured) return {
    kind: 'keep_direct', title: '直连网络正常', summary: `直连可达（${direct.latencyMs} ms），未检测到系统代理，当前网络状态良好。`,
    suggestedDirectBypassEnabled: null, needsAttention: false,
  };
  const useProxy = !direct.ok || (proxy.ok && proxyFaster);
  const preference = useProxy
    ? { kind: currentEnabled ? 'use_proxy' : 'keep_proxy', suggestedDirectBypassEnabled: false, needsAttention: currentEnabled } as const
    : { kind: currentEnabled ? 'keep_direct' : 'use_direct', suggestedDirectBypassEnabled: true, needsAttention: !currentEnabled } as const;
  if (!proxy.ok) return {
    ...preference, title: currentEnabled ? '直连正常（系统代理当前不可达）' : '建议开启「网络直连（绕过代理）」',
    summary: `直连可达（${direct.latencyMs} ms），但系统代理（${proxy.proxyUrl}）不可达（${proxy.error}）。建议开启网络直连以避免请求失败。`,
  };
  if (!direct.ok) return {
    ...preference, title: currentEnabled ? '建议关闭直连、改走系统代理' : '系统代理网络正常',
    summary: `直连不可达（${direct.error}），经过代理（${proxy.proxyUrl}）可达（${proxy.latencyMs} ms）。${currentEnabled ? '当前已开启网络直连，建议关闭并改走系统代理。' : '当前走系统代理，连接正常。'}`,
  };
  const comparison = `直连 ${direct.latencyMs} ms，代理 ${proxy.latencyMs} ms（${proxy.proxyUrl}）。`;
  if (proxyFaster) return { ...preference, title: currentEnabled ? '系统代理更快，建议关闭直连' : '系统代理连接良好',
    summary: `${comparison}经过代理延迟更低，建议使用系统代理。` };
  const faster = direct.latencyMs !== null && proxy.latencyMs !== null && direct.latencyMs < proxy.latencyMs;
  return { ...preference, title: currentEnabled ? '网络直连状态良好' : faster ? '直连更快更稳，建议开启直连' : '建议开启网络直连',
    summary: `${comparison}${faster ? '直连延迟更低且减少代理抖动' : '代理没有明显的延迟优势，直连可减少代理抖动'}，建议使用网络直连。` };
}

export class StartupNetworkChecker {
  private readonly shutdown = new AbortController();
  private result: StartupNetworkCheckResult;
  private running?: Promise<StartupNetworkCheckResult>;

  constructor(private readonly db: SwitchDb, private readonly directBypass: DirectBypassManager, private readonly options: StartupNetworkCheckOptions = {}) {
    this.result = idle(options.targetUrl ?? PHUKET_BASE_URL);
  }
  getResult(): StartupNetworkCheckResult { return structuredClone(this.result); }
  close() { this.shutdown.abort(); }
  runOnStartup(): Promise<StartupNetworkCheckResult> {
    return this.result.status === 'completed' ? Promise.resolve(this.getResult()) : this.run();
  }
  run(req: StartupNetworkCheckRequest = {}): Promise<StartupNetworkCheckResult> {
    if (this.running) return this.running;
    if (this.shutdown.signal.aborted) return Promise.resolve(this.getResult());
    const parsed = startupNetworkCheck.safeParse(req);
    if (!parsed.success) return Promise.reject(parsed.error);
    this.result = { ...idle(parsed.data.url ?? this.options.targetUrl ?? PHUKET_BASE_URL), status: 'running', startedAt: now() };
    this.running = this.check().finally(() => { this.running = undefined; });
    return this.running;
  }

  private async probe(path: 'direct' | 'proxy'): Promise<StartupNetworkProbeOutcome> {
    const signal = AbortSignal.any([this.shutdown.signal, AbortSignal.timeout(this.options.timeoutMs ?? 8000)]);
    const outcome: StartupNetworkProbeOutcome = { ok: false, configured: true, statusCode: null, latencyMs: null, error: null, testedAt: now() };
    let start = performance.now();
    try {
      const url = new URL(this.result.targetUrl);
      const injected = path === 'direct' ? this.options.probeDirect : this.options.probeProxy;
      if (injected) return await injected(url, signal);
      let response: Response;
      if (path === 'proxy') {
        const proxy = await detectConfiguredProxy(url);
        if (!proxy) return { ...outcome, configured: false, proxyUrl: null, error: '未检测到系统代理或环境变量代理' };
        outcome.proxyUrl = redactProxyUrl(proxy);
        start = performance.now();
        response = await probeViaExplicitProxy(url, proxy, signal);
      } else {
        const config = this.db.state('directBypass');
        outcome.mode = config.enabled ? config.mode : 'skip-proxy';
        if (outcome.mode === 'physical-nic') {
          const policy = await this.directBypass.resolvePolicy(url, signal);
          if (policy?.kind !== 'bridge') throw new ApiError(502, 'DIRECT_BYPASS_UNAVAILABLE', '物理网卡直连桥不可用，请检查网卡和 DNS 设置。');
          outcome.route = (await this.directBypass.getStatus()).selected;
          response = await adaptiveFetch(url, { method: 'GET', redirect: 'manual', signal }, fetch, async () => policy);
        } else response = await probeDirectSkipProxy(url, signal);
      }
      outcome.statusCode = response.status;
      outcome.ok = response.status < 500;
      if (!outcome.ok) outcome.error = `HTTP ${response.status}`;
      await response.body?.cancel().catch(() => {});
    } catch (error) { outcome.error = probeError(error, signal); }
    outcome.latencyMs = elapsed(start);
    return outcome;
  }
  private probeBoth() { return Promise.all([this.probe('direct'), this.probe('proxy')]); }
  private async check(): Promise<StartupNetworkCheckResult> {
    const result = this.result, signal = this.shutdown.signal;
    try {
      [result.direct, result.proxy] = await this.probeBoth();
      signal.throwIfAborted();
      if (!result.direct.ok && (!result.proxy.configured || !result.proxy.ok)) {
        result.initialDirect = result.direct;
        result.initialProxy = result.proxy;
        try { result.dnsFlush = await (this.options.flushDns ?? flushDnsCache)(this.options.platform ?? process.platform, signal); }
        catch { result.dnsFlush = failedFlush(null); }
        signal.throwIfAborted();
        [result.direct, result.proxy] = await this.probeBoth();
        signal.throwIfAborted();
        result.recheckedAfterFlush = true;
      }
      result.recommendation = recommend(result, this.db.state('directBypass').enabled);
    } catch {
      if (!signal.aborted) result.recommendation = { kind: 'all_failed', title: '未能完成网络检测',
        summary: '请检查网络直连与系统代理设置，然后重新检测。', suggestedDirectBypassEnabled: null, needsAttention: true };
    }
    result.status = 'completed'; result.finishedAt = now();
    return this.getResult();
  }
}
