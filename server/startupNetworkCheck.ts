import { PreferredPaths, type DirectPathOptions, type OriginalAddresses } from './directPaths.js';
import type { DirectPolicy } from './upstreamTransport.js';
import { PHUKET_BASE_URL } from '../shared/constants.js';
import type {
  NetworkRouteConfig, StartupNetworkCheckRequest, StartupNetworkCheckResult,
  StartupNetworkProbeOutcome, StartupNetworkRecommendation,
} from '../shared/types.js';
import { bad, conflict, now } from './common.js';
import type { SwitchDb } from './db.js';
import type { DirectBypassManager } from './directBypass.js';
import { startupNetworkCheck } from './validation.js';
import { checkPath, formatNetworkReport, inspectDns, withDeadline, type Lookup } from './networkDiagnostics.js';
import { chooseExit, score, ServiceRouter, type Discover } from './serviceRouting.js';

type Probe = (url: URL, signal: AbortSignal) => Promise<StartupNetworkProbeOutcome>;
export interface StartupNetworkCheckOptions {
  targetUrl?: string;
  directPaths?: DirectPathOptions;
  timeoutMs?: number;
  probeDirect?: Probe;
  probeProxy?: Probe;
  lookup?: Lookup;
  discover?: Discover;
  time?: () => number;
}

function skipped(label: string, error: string, configured = false): StartupNetworkProbeOutcome {
  return { ok:false, skipped:true, configured, label, latencyMs:null, statusCode:null, error, testedAt:now() };
}

export function recommendNetwork(result: StartupNetworkCheckResult, currentDirect: boolean): StartupNetworkRecommendation | null {
  const { direct, proxy, dns, routing } = result;
  if (!direct || !proxy) return null;
  const restricted = routing.proxyRequired || routing.config.mode === 'proxy';
  const problem = (summary: string): StartupNetworkRecommendation => ({
    kind:'all_failed', title:'当前网络需要检查', summary, needsAttention:true, suggestedDirectBypassEnabled:null,
  });
  if (routing.active === 'blocked') return problem(routing.reason);
  if (!direct.ok && !proxy.ok) {
    const hint = restricted ? '检查已配置的代理和访问策略，未改走直连。'
      : dns && ['timeout','no-record','failed'].includes(dns.kind) ? '检查系统解析与网络连接，未更改 DNS。'
      : direct.website?.ok || proxy.website?.ok ? '首页可达，请检查 API 路径、访问策略或服务状态。'
      : '请检查网络、证书或服务状态，未更改系统设置。';
    return problem('API 入口未通过检测。' + hint);
  }
  const preferred = currentDirect ? 'direct' : 'proxy';
  const choice = chooseExit(score(direct), score(proxy), preferred, false);
  const selected = choice.selected === 'direct';
  const manual = routing.config.mode === 'direct' || routing.config.mode === 'proxy';
  const mismatch = manual && !(routing.active === 'direct' ? direct.ok : proxy.ok);
  const canSuggest = routing.config.mode === 'inherit' && !restricted && proxy.configured;
  const suggest = canSuggest && currentDirect !== selected;
  const websiteIssue = [direct,proxy].some(r => r.ok && r.website && !r.website.ok);
  const extra = websiteIssue ? '首页探测异常，网页与 API 的访问结果不同。'
    : !proxy.configured ? '未测代理，无法得出两条线路的速度差。' : '';
  const altered = routing.config.mode === 'auto' && routing.proxyId !== routing.config.proxyId;
  const summary = routing.config.mode === 'auto' ? routing.reason : mismatch ? '当前指定出口不可用，可手动切换或恢复原设置。'
    : restricted ? '仅测试指定代理，未尝试直连。'
    : suggest ? choice.reason + (selected ? '建议选择直连路径。' : '建议选择已有代理。') : choice.reason;
  return {
    kind: selected ? (suggest ? 'use_direct' : 'keep_direct') : (suggest ? 'use_proxy' : 'keep_proxy'),
    title: altered ? '代理配置已变化' : mismatch ? '指定出口未通过检测' : suggest ? (selected ? '建议使用直连路径' : '建议使用已有代理') : '网络诊断已完成',
    summary: summary + extra,
    suggestedDirectBypassEnabled: canSuggest ? selected : null,
    needsAttention: suggest || altered || mismatch,
  };
}

export class StartupNetworkChecker {
  private readonly shutdown = new AbortController();
  private result: StartupNetworkCheckResult;
  private running?: Promise<StartupNetworkCheckResult>;
  private readonly router: ServiceRouter;
  private readonly target: URL;
  private readonly paths:PreferredPaths;
  private readonly proxied:PreferredPaths;
  private refreshingProxy?:AbortController;
  private refreshing?:AbortController;
  private enabled=false;
  constructor(private readonly db: SwitchDb, private readonly directBypass: DirectBypassManager, private readonly options: StartupNetworkCheckOptions = {}) {
    // 目标取自服务配置，诊断接口不接收新域名、用户信息、查询串或自定义代理。
    this.target = new URL(new URL(options.targetUrl ?? PHUKET_BASE_URL).origin);
    this.router = new ServiceRouter(db, directBypass, this.target, () => { void this.run().catch(() => {}); },
      options.discover, options.time);
    this.paths=new PreferredPaths(this.target,options.directPaths,options.time);
    this.proxied=new PreferredPaths(this.target,options.directPaths,options.time);
    directBypass.setServicePolicy((url,signal)=>this.resolve(url,signal),()=>{
      if (!this.enabled) return;
      this.refreshing?.abort();this.paths.reset();
      this.refreshDirect();
    });
    this.result = this.idle();
  }
  private async resolve(url:URL, signal?:AbortSignal) {
    const original=await this.router.resolve(url,signal);
    if (!this.enabled || url.origin!==this.target.origin) return original;
    if (!this.router.canOptimizeDirect) {
      this.refreshing?.abort();this.paths.reset('policy');
    }
    const proxy=original?.kind==='configured-proxy' ? original : !original ? this.router.inheritedProxy : undefined;
    if (proxy) {
      const active=this.proxied.apply(proxy,()=>this.refreshProxy(),this.router.canCompareProxyDns);
      return active.preference ? active : original;
    }
    if (!this.router.canOptimizeDirect) return original;
    const base:DirectPolicy=original ?? {kind:'skip-proxy',inherited:true};
    const preferred=this.paths.apply(base,()=>this.refreshDirect());
    return preferred.preference ? preferred : original;
  }
  private async dns(signal:AbortSignal,skip=false) {
    let addresses:string[]=[];
    const evidence=await inspectDns(this.target,AbortSignal.any([signal,AbortSignal.timeout(3000)]),
      this.options.lookup,skip,values=>{addresses=values;});
    const original:OriginalAddresses={addresses,durationMs:evidence.durationMs,virtual:evidence.kind==='virtual',
      unsafe:['mixed','nonpublic','skipped'].includes(evidence.kind)};
    return {evidence,original};
  }
  private refreshProxy() {
    if (!this.enabled || this.running || this.refreshingProxy || this.shutdown.signal.aborted) return;
    const controller=this.refreshingProxy=new AbortController();
    const signal=AbortSignal.any([controller.signal,this.shutdown.signal,AbortSignal.timeout(this.options.timeoutMs??10_000)]);
    void (async()=>{
      const exit=await this.router.refresh();
      if (signal.aborted || !exit.proxy || !this.router.proxyApproved ||
          (this.router.state().active!=='proxy' && !this.router.inheritedProxy)) return;
      await this.proxied.preselect({kind:'configured-proxy',proxyUrl:exit.proxy},undefined,signal,this.router.canCompareProxyDns);
    })().catch(()=>{}).finally(()=>{if (this.refreshingProxy===controller) this.refreshingProxy=undefined;});
  }
  private refreshDirect() {
    // 过期和切换网卡后的刷新不触发代理测速，也不阻塞正要发送的请求。
    if (!this.enabled || this.running || this.refreshing || this.shutdown.signal.aborted) return;
    const controller=this.refreshing=new AbortController();
    const signal=AbortSignal.any([controller.signal,this.shutdown.signal,AbortSignal.timeout(this.options.timeoutMs??10_000)]);
    void (async()=>{
      await this.router.refresh();
      if (signal.aborted || !this.router.canOptimizeDirect) return;
      const policy=await this.router.directPolicy(signal);
      if (policy.kind==='bridge' && (await this.directBypass.getStatus()).selected?.systemRoute!==false) return;
      const original=policy.kind==='bridge'?undefined:(await this.dns(signal)).original;
      if (!signal.aborted && this.router.canOptimizeDirect) await this.paths.preselect(policy,original,signal);
    })().catch(()=>{}).finally(()=>{if (this.refreshing===controller) this.refreshing=undefined;});
  }
  private idle(): StartupNetworkCheckResult {
    return {status:'idle', targetUrl:this.target.origin, startedAt:null, finishedAt:null, direct:null, proxy:null,
      initialDirect:null, initialProxy:null, dnsFlush:null, recheckedAfterFlush:false, recommendation:null,
      dns:null, routing:this.router.state(), report:''};
  }
  getResult(): StartupNetworkCheckResult {
    const result = structuredClone(this.result);
    if (!this.shutdown.signal.aborted) {
      result.routing = this.router.state();
      result.routing.directPath=this.paths.view();
      result.routing.proxyPath=this.proxied.view();
      if (result.status === 'completed' && result.direct && result.proxy)
        result.recommendation = recommendNetwork(result, this.db.state('directBypass').enabled);
    }
    result.report = formatNetworkReport(result);
    return result;
  }
  close() { this.shutdown.abort(); this.paths.close();this.proxied.close(); }
  runOnStartup(): Promise<StartupNetworkCheckResult> {
    return this.result.status === 'completed' ? Promise.resolve(this.getResult()) : this.run();
  }
  async update(config: NetworkRouteConfig) {
    if (this.running) await this.running;
    this.shutdown.signal.throwIfAborted();
    await this.router.update(config);
    this.enabled=false;
    this.paths.clear();this.proxied.clear();
    return this.run();
  }
  run(req: StartupNetworkCheckRequest = {}): Promise<StartupNetworkCheckResult> {
    const parsed = startupNetworkCheck.safeParse(req);
    if (!parsed.success) return Promise.reject(parsed.error);
    if (parsed.data.url && new URL(parsed.data.url).origin !== this.target.origin)
      return Promise.reject(bad('仅可诊断当前服务地址。'));
    if (this.running) return this.running;
    if (this.shutdown.signal.aborted) return Promise.resolve(this.getResult());
    this.refreshing?.abort();this.refreshingProxy?.abort();
    this.result = { ...this.idle(), status:'running', startedAt:now() };
    this.running = this.check().finally(() => { this.running = undefined; });
    return this.running;
  }

  private async check() {
    const result = this.result;
    const timeout = this.options.timeoutMs ?? 10_000;
    const signal = AbortSignal.any([this.shutdown.signal, AbortSignal.timeout(timeout + 2500)]);
    const {probeDirect, probeProxy} = this.options;
    try {
      if (probeDirect && probeProxy) {
        // 测试桩必须全程离线，禁止附带访问真实网络。
        [result.direct,result.proxy,result.dns] = await Promise.all([
          probeDirect(this.target,signal), probeProxy(this.target,signal), inspectDns(this.target,signal,this.options.lookup,true),
        ]);
      } else {
        await withDeadline(this.probe(result,timeout,signal),signal);
      }
      this.shutdown.signal.throwIfAborted();
      if (!result.direct || !result.proxy) throw conflict('诊断尚未完成。');
      this.router.record(result.direct,result.proxy);
      result.routing = this.router.state();
      result.recommendation = recommendNetwork(result, this.db.state('directBypass').enabled);
    } catch {
      if (!this.shutdown.signal.aborted) result.recommendation = {kind:'all_failed',title:'未能完成网络检测',
        summary:'检测超时或网络环境不可用，请稍后重试。未修改系统设置。',suggestedDirectBypassEnabled:null,needsAttention:true};
    }
    result.status = 'completed';
    result.finishedAt = now();
    return this.getResult();
  }

  private async probe(result: StartupNetworkCheckResult, timeout: number, deadline: AbortSignal) {
    const exit = await this.router.refresh();
    deadline.throwIfAborted();
    const directAllowed = this.router.directAllowed;
    const signal = AbortSignal.any([deadline,AbortSignal.timeout(timeout)]);
    this.enabled=this.target.origin===PHUKET_BASE_URL && this.router.config.preselect!==false;
    const lookup=this.dns(signal,!directAllowed);
    if (this.enabled && !this.router.canOptimizeDirect) this.paths.reset('policy');
    const direct = async (): Promise<StartupNetworkProbeOutcome> => {
      const label = this.router.directLabel;
      if (!directAllowed) return skipped(label,'遵守强制代理策略，未尝试直连。');
      try {
        const policy = await this.router.directPolicy(signal);
        const physical = policy.kind === 'bridge' && (await this.directBypass.getStatus()).selected?.systemRoute === false;
        const probe = await checkPath(this.target,policy,signal,async()=>{
          if (!this.enabled || !this.router.canOptimizeDirect || (policy.kind==='bridge' && !physical)) return;
          const original=physical ? undefined : (await lookup).original;
          if (!this.router.canOptimizeDirect || signal.aborted) return;
          return this.paths.preselect(policy,original,signal);
        });
        return {...probe, mode:physical ? 'physical-nic' : 'skip-proxy', label:physical ? '已绑定物理网卡的直连桥' : '系统路由直连（可能经过 TUN）'};
      } catch {
        return skipped(label, signal.aborted ? '直连准备超时。' : '当前物理网卡桥不可用，未尝试其他直连方式。', true);
      }
    };
    const proxy = async (): Promise<StartupNetworkProbeOutcome> => {
      const label = exit.label ?? '已有代理';
      if (!exit.proxy || !this.router.proxyApproved) {
        this.proxied.clear();
        return skipped(label,exit.unavailable ?? '代理地址变更，需重新确认。',!!exit.proxy);
      }
      const via:DirectPolicy={kind:'configured-proxy',proxyUrl:exit.proxy};
      const use=this.enabled && (this.router.canCompareProxyDns || exit.required || !!this.router.inheritedProxy);
      if (!use) this.proxied.clear();
      const probe = await checkPath(this.target, via, signal,use ?
        ()=>this.proxied.preselect(via,undefined,signal,this.router.canCompareProxyDns) : undefined);
      return {...probe, label};
    };
    await Promise.all([
      lookup.then(({evidence})=>{result.dns=evidence;}),
      direct().then(out => {result.direct = out;}),
      proxy().then(out => {result.proxy = out;}),
    ]);
  }
}
