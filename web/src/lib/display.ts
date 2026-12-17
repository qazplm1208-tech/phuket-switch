import { Activity, Asterisk, BarChart3, Bot, Boxes, Cable, Gauge, KeyRound, Layers2, Orbit, Settings2, Sparkles, SquareTerminal, Waypoints } from 'lucide-react';
import type {
  AppType,
  ChannelMonitorStatus,
  GptFastConfig,
  PhuketGroup,
  ProtocolType,
  SpeedMode,
  SystemApplyResult,
} from '@shared/types';

export const isMacElectron = () =>
  typeof window !== 'undefined' && !!window.phuketDesktop?.isElectron && window.phuketDesktop?.platform === 'darwin';
export const isMacPlatform = () =>
  isMacElectron() || (typeof navigator !== 'undefined' && /Mac/i.test(navigator.platform || navigator.userAgent));

export const nicLabels = (mac: boolean) => mac
  ? { field: '物理网卡（Wi-Fi / 有线网卡）', auto: '自动选择（优先 IPv4、按路由优先级）', rank: '路由优先级' }
  : { field: '物理网卡', auto: '自动选择（优先 IPv4、按跃点数）', rank: '跃点数' };

export const NAV = [
  { path: '/', name: '供应商', section: 'Providers', icon: Layers2 },
  { path: '/assistant', name: 'AI 配置助手', section: 'AI Assistant', icon: Bot },
  { path: '/groups', name: '分组与密钥', section: 'Credentials', icon: KeyRound },
  { path: '/usage', name: '用量', section: 'Usage', icon: BarChart3 },
  { path: '/monitor', name: '通道监控', section: 'Channels', icon: Activity },
  { path: '/proxy', name: '本地代理', section: 'Local proxy', icon: Cable },
  { path: '/lab', name: '测速实验', section: 'Speed lab', icon: Gauge },
  { path: '/extensions', name: '扩展与设置', section: 'Preferences', icon: Settings2 },
] as const;
export type PagePath = (typeof NAV)[number]['path'];
export const APPS: AppType[] = ['claude', 'codex', 'gpt-native', 'gemini', 'antigravity', 'deepseek-harness'];
export const appIcon = { claude: Asterisk, 'claude-desktop': Asterisk, codex: SquareTerminal, 'gpt-native': Boxes,
  gemini: Sparkles, antigravity: Orbit, 'deepseek-harness': Waypoints };
export const appName: Record<AppType, string> = {
  claude: 'Claude Code',
  codex: 'Codex',
  'gpt-native': 'GPT Native',
  'claude-desktop': 'Claude Desktop',
  gemini: 'Gemini CLI',
  antigravity: 'Antigravity CLI',
  'deepseek-harness': 'DeepSeek Harness',
};
export const isClaude = (app: AppType) => app === 'claude' || app === 'claude-desktop';
export const hasCliConfig = (app: AppType) => app !== 'gpt-native';
export const protocolName = (p?: ProtocolType | null) =>
  p === 'anthropic-messages' ? 'Anthropic' : p === 'openai-responses' ? 'GPT Responses' : p === 'gemini-native' ? 'Gemini' : '未适配';
export const protocolPath = (p?: ProtocolType | null) =>
  p === 'anthropic-messages' ? '/v1/messages' : p === 'openai-responses' ? '/v1/responses' : p === 'gemini-native' ? '/v1beta/models' : '—';
export const supportedGroup = (g: PhuketGroup) => !!g.protocol && !!g.supportedAppTypes.length;
export const groupApp = (g: PhuketGroup): AppType =>
  /deepseek/i.test(`${g.platform} ${g.name}`) ? 'deepseek-harness'
    : g.adapterCategory === 'gemini' || g.adapterCategory === 'antigravity' ? g.adapterCategory : g.adapterCategory === 'claude' ? 'claude' : g.adapterCategory === 'gpt' ? 'codex' : 'gpt-native';
export function saleRate(g: PhuketGroup) {
  const o = g.pricing_offer;
  if (!o?.enabled) return null;
  const now = Date.parse(o.server_time) || Date.now();
  return (!o.starts_at || Date.parse(o.starts_at) <= now) && (!o.ends_at || now < Date.parse(o.ends_at))
    ? o.sale_rate
    : null;
}
export const withSpeedMode = (c: GptFastConfig, mode: SpeedMode): GptFastConfig => ({
  ...c,
  speedMode: mode,
  enabled: mode !== 'standard',
  serviceTier: mode === 'ultrafast' ? 'ultrafast' : mode === 'fast' ? 'priority' : 'default',
  strategy: c.strategy === 'tier_only' ? 'tier_only' : 'hybrid',
});
export const withFastEnabled = (c: GptFastConfig, enabled: boolean): GptFastConfig =>
  withSpeedMode(c, enabled ? 'fast' : 'standard');
const nf = new Intl.NumberFormat('zh-CN', { maximumFractionDigits: 2 });
export const num = (n?: number | null) => (typeof n === 'number' && Number.isFinite(n) ? nf.format(n) : '—');
export const ms = (n?: number | null) => (n == null ? '—' : `${num(n)} ms`);
export const pct = (n?: number | null) => (n == null ? '—' : `${num(n)}%`);
export const credits = (n?: number | null) => (n == null ? '—' : `${num(n)} credits`);
export function time(v?: string | null, date = false) {
  const d = v ? new Date(v) : null;
  return !d || !Number.isFinite(+d)
    ? '—'
    : date
      ? d.toLocaleString('zh-CN', { hour12: false })
      : d.toLocaleTimeString('zh-CN', { hour12: false });
}
export const statusName: Record<ChannelMonitorStatus, string> = {
  operational: '正常',
  degraded: '波动',
  failed: '异常',
  error: '异常',
  unknown: '未知',
};
export const statusTone = (s?: ChannelMonitorStatus) =>
  s === 'operational'
    ? 'good'
    : s === 'degraded'
      ? 'amber'
      : s === 'failed' || s === 'error'
        ? 'bad'
        : 'muted';
export function systemNote(r?: SystemApplyResult | null) {
  if (!r) return '';
  const n = r.changedPaths.length;
  return [n ? `已写入 ${n} 个文件` : '没有文件变更', r.backupId && '已创建备份', ...(r.warnings ?? [])]
    .filter(Boolean)
    .join(' · ');
}
export function recentDays(days: number) {
  const to = new Date(),
    from = new Date(to);
  from.setDate(from.getDate() - (days - 1));
  const day = (d: Date) =>
    `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
  return { from: day(from), to: day(to) };
}
export const lastWeek = () => recentDays(7);
