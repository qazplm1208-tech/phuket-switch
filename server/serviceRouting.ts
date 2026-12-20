import { createHash } from 'node:crypto';
import { DEFAULT_SERVER_PORT } from '../shared/constants.js';
import type { NetworkRouteConfig, NetworkRouteState, ServiceRoute, StartupNetworkProbeOutcome } from '../shared/types.js';
import { ApiError, conflict } from './common.js';
import type { SwitchDb } from './db.js';
import type { DirectBypassManager } from './directBypass.js';
import { isLoopbackUrl, discoverProxy, inheritsProxy, type DirectPolicy, type ProxyDiscovery } from './upstreamTransport.js';

export interface ExitInfo {
  proxy: URL | null;
  id: string | null;
  required: boolean;
  excluded: boolean;
  label: string | null;
  unavailable: string | null;
  unsafe?: boolean;
}

export type Discover = (target: URL) => Promise<ProxyDiscovery>;
export function validateExit(found: ProxyDiscovery, target: URL, reservedPorts: number[]): ExitInfo {
  const {proxy, required, excluded} = found;
  const none = {proxy:null, id:null, required, excluded, label:null};
  if (excluded) return {...none, unavailable:'当前服务命中代理例外规则。'};
  if (!proxy) return {...none, unavailable: required ? '强制代理未就绪或协议不支持。' : '未检测到已配置的 HTTP(S) 代理。'};
  if (!['http:', 'https:'].includes(proxy.protocol) || proxy.pathname !== '/' || proxy.search || proxy.hash)
    return {...none, unavailable:'代理格式不受支持。'};
  const port = Number(proxy.port || (proxy.protocol === 'https:' ? 443 : 80));
  // 同端口的主机名也可能经系统别名指回本程序。服务地址本身不能用作代理。
  if (reservedPorts.includes(port) || proxy.host === target.host) {
    return {...none, unsafe:true, unavailable:'代理指向本程序监听端口或服务自身，已阻止回环。'};
  }
  const id = createHash('sha256').update(proxy.origin).digest('hex').slice(0,24);
  const label = (found.source === 'environment' ? '环境代理' : '系统代理') +
    (isLoopbackUrl(proxy) ? ' · 本机' : ' · 已隐藏地址') + ' · ' + proxy.protocol.slice(0,-1).toUpperCase();
  return {proxy, id, label, required, excluded, unavailable:null};
}

const HOLD_MS = 5 * 60_000;
const RECHECK_MS = 10 * 60_000;

// 首次连接和热连接同权。两次皆可用才参与测速，避免用延迟很低的错误响应选路。
export function score(probe: StartupNetworkProbeOutcome | null) {
  if (!probe?.ok) return null;
  const times = probe.api?.filter(p => p.ok && p.latencyMs !== null).map(p => p.latencyMs!) ?? [];
  return times.length ? Math.round(times.reduce((a,b) => a+b,0) / times.length) : probe.latencyMs;
}

export function chooseExit(direct: number | null, proxy: number | null, previous: ServiceRoute, held: boolean) {
  if (direct === null && proxy === null) return { selected:previous, reason:'两个出口均未确认可用，保留原允许出口，未切线。' };
  if (direct === null) return { selected:'proxy' as const, reason:'仅已有代理的 API 入口可达。' };
  if (proxy === null) return { selected:'direct' as const, reason:'仅直连路径的 API 入口可达。' };
  const faster: ServiceRoute = direct < proxy ? 'direct' : 'proxy';
  const diff = Math.abs(direct - proxy);
  const clear = diff >= 80 && diff >= Math.max(direct,proxy) * 0.2;
  if (!clear) return { selected:previous, reason:'API 平均延迟差距小于 80 ms 或 20%，保留当前出口。' };
  if (held && previous !== faster) return { selected:previous, reason:'当前出口仍可用，5 分钟保持期内不因速度波动切换。' };
  return { selected:faster, reason:`${faster === 'direct' ? '直连路径' : '已有代理'}访问 API 平均快 ${diff} ms。` };
}

export class ServiceRouter {
  private exit: ExitInfo = { proxy:null, id:null, required:false, excluded:false, label:null, unavailable:'尚未检测代理。' };
  private implicitDirect = false;
  private selected?: ServiceRoute;
  private healthy = {direct:false, proxy:false};
  private selectedAt?: number;
  private lastCheck?: number;
  private reason = '待完成首次测量。';
  constructor(private readonly db: SwitchDb, private readonly bypass: DirectBypassManager, readonly target: URL,
    private readonly recheck: () => void, private readonly discover: Discover = discoverProxy,
    private readonly time: () => number = Date.now) {}

  get config() { return this.db.state('networkRouting'); }
  async refresh() {
    const found = await this.discover(this.target);
    const reserved = [DEFAULT_SERVER_PORT, Number(process.env.PHUKET_SWITCH_PORT), this.db.state('proxySettings').port];
    this.exit = validateExit(found, this.target, reserved);
    this.implicitDirect = !found.required && (found.excluded || (!found.proxy && found.source === 'none'));
    return this.exit;
  }
  get directLabel() {
    const cfg = this.db.state('directBypass');
    return cfg.enabled && cfg.mode === 'physical-nic' ? '物理网卡桥（按已有设置）' : '系统路由直连（可能经过 TUN）';
  }
  get proxyApproved() {
    const cfg = this.config;
    return !!this.exit.proxy && (cfg.mode === 'inherit' || cfg.mode === 'direct' || this.exit.id === cfg.proxyId);
  }
  get directAllowed() { return !this.exit.required && this.config.mode !== 'proxy'; }
  get canCompareProxyDns() {
    const config=this.config;
    return !this.exit.required && this.proxyApproved &&
      ((config.allowProxy && config.proxyId===this.exit.id) || !!this.inheritedProxy);
  }
  get inheritedProxy():DirectPolicy|undefined {
    const proxy=this.exit.proxy;
    if (this.config.mode==='inherit' && !this.db.state('directBypass').enabled && proxy &&
        this.proxyApproved && inheritsProxy(this.target,proxy)) return {kind:'configured-proxy',proxyUrl:proxy,inherited:true};
  }
  get canOptimizeDirect() {
    if (!this.directAllowed) return false;
    // 未明确接管的出口只能在未发现应用代理或已命中例外时使用预选结果。
    return this.config.mode !== 'inherit' || this.db.state('directBypass').enabled || this.implicitDirect;
  }

  async update(input: NetworkRouteConfig) {
    const previous=this.config;
    if (input.preselect!==undefined && input.preselect!==(previous.preselect!==false) &&
        input.mode===previous.mode && input.allowDirect===previous.allowDirect &&
        input.allowProxy===previous.allowProxy && input.proxyId===previous.proxyId) {
      this.db.setState('networkRouting',{...previous,preselect:input.preselect});
      return;
    }
    const wantsProxy = input.mode === 'proxy' || input.mode === 'auto';
    if (input.mode !== 'inherit') {
      const found = await this.refresh();
      if (found.required && input.mode !== 'proxy') throw conflict('当前服务有强制代理策略，已禁止直连和自动择优。');
      if (wantsProxy && (!found.id || found.id !== input.proxyId)) throw conflict('已配置的代理不存在或已变化，请重新诊断并确认。');
    }
    this.db.setState('networkRouting', {mode:input.mode, allowDirect: input.mode === 'auto' || input.mode === 'direct',
      allowProxy:wantsProxy, proxyId:wantsProxy ? input.proxyId : null,preselect:input.preselect ?? previous.preselect ?? true});
    this.selected = undefined; this.selectedAt = undefined; this.lastCheck = undefined;
    this.healthy = {direct:false,proxy:false};
    this.reason = '待完成首次测量。';
  }

  private get preferred(): ServiceRoute {
    return this.db.state('directBypass').enabled || !this.proxyApproved ? 'direct' : 'proxy';
  }
  record(direct: StartupNetworkProbeOutcome, proxy: StartupNetworkProbeOutcome) {
    this.lastCheck = this.time();
    if (this.config.mode !== 'auto') return;
    this.healthy = { direct:direct.ok, proxy:proxy.ok };
    const baseline = this.selected ?? this.preferred;
    const held = this.selectedAt !== undefined && this.lastCheck - this.selectedAt < HOLD_MS;
    const choice = chooseExit(score(direct), score(proxy), baseline, held);
    if (choice.selected !== this.selected) this.selectedAt = this.lastCheck;
    this.selected = choice.selected;
    this.reason = choice.reason;
  }

  state(): NetworkRouteState {
    const config = this.config;
    const { required, excluded, label, id, unavailable } = this.exit;
    let active: NetworkRouteState['active'] = config.mode === 'auto' ? this.selected ?? this.preferred : config.mode;
    let reason = this.reason;
    if (config.mode === 'inherit') reason = this.db.state('directBypass').enabled
      ? '沿用原设置：' + this.directLabel + '。'
      : '沿用原设置：跟随系统或客户端路由，实际出口未强制指定。';
    if (config.mode === 'proxy') reason = '仅使用已确认代理，失败时不直连。';
    if (config.mode === 'direct') reason = '仅使用' + this.directLabel + '，失败时不自动改走代理。';
    if (required) {
      active = this.proxyApproved && config.mode !== 'direct' ? 'proxy' : 'blocked';
      reason = active === 'proxy' ? '当前服务受强制代理策略约束，未尝试直连。' : '强制代理不可用或授权不匹配，未尝试直连。';
    } else if (config.mode === 'auto' && !this.proxyApproved) {
      active = config.allowDirect ? 'direct' : 'blocked';
      reason = id ? '代理地址已变化，仅使用已允许的直连路径，请重新确认代理。' : '已允许的代理不可用，仅使用已允许的直连路径。';
    } else if (config.mode === 'proxy' && !this.proxyApproved) {
      active = 'blocked';
      reason = unavailable || '代理地址已变化，请重新诊断并确认。';
    } else if (config.mode === 'inherit' && unavailable && this.exit.unsafe && !this.db.state('directBypass').enabled) {
      active = 'blocked'; reason = unavailable;
    }
    return { config, active, reason, selectedAt: this.selectedAt == null ? null : new Date(this.selectedAt).toISOString(),
      proxyId:id, proxyLabel:label, proxyRequired:required, proxyExcluded:excluded, directLabel:this.directLabel };
  }

  private observe(policy: DirectPolicy, path: ServiceRoute, config: NetworkRouteConfig): DirectPolicy {
    if (config.mode !== 'auto') return policy;
    return {...policy, onUnavailable: () => {
      // 只有上次已通过检测且仍获准使用的出口可以接手，故障时不在两条坏线路间来回尝试。
      if (this.selected !== path || !this.healthy[path] || this.config.mode !== 'auto' ||
          !this.directAllowed || !this.proxyApproved || this.exit.id !== config.proxyId) return;
      this.healthy[path] = false;
      const alternative = path === 'direct' ? 'proxy' : 'direct';
      if (!this.healthy[alternative]) return;
      this.selected = alternative;
      this.selectedAt = this.time();
      this.reason = '原出口连接失败，后续请求使用最近检测通过的另一条授权线路。';
    }};
  }

  async directPolicy(signal?: AbortSignal): Promise<DirectPolicy> {
    return await this.bypass.originalPolicy(this.target,signal) ?? { kind:'skip-proxy' };
  }
  async resolve(url: URL, signal?: AbortSignal): Promise<DirectPolicy | undefined> {
    if (url.origin !== this.target.origin) return this.bypass.originalPolicy(url, signal);
    signal?.throwIfAborted();
    const found = await this.refresh();
    signal?.throwIfAborted();
    const state = this.state();
    if (state.config.mode === 'auto' && (this.lastCheck === undefined || this.time()-this.lastCheck >= RECHECK_MS)) {
      // 仅在有新业务时复查，不阻塞本次请求或重发已发送的请求。
      this.recheck();
    }
    if (state.active === 'blocked') throw new ApiError(503, 'NETWORK_POLICY', state.reason);
    if (state.active === 'proxy') {
      if (!found.proxy) throw new ApiError(503, 'NETWORK_POLICY', '所选代理不可用。');
      return this.observe({kind:'configured-proxy', proxyUrl:found.proxy}, 'proxy', state.config);
    }
    if (state.active === 'direct') return this.observe(await this.directPolicy(signal),'direct',state.config);
    return this.bypass.originalPolicy(url, signal);
  }
}
