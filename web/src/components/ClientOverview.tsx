import type { AppType, LiveCliState, ProviderView } from '@shared/types';
import { APPS, appIcon, appName, hasCliConfig } from '../lib/display';
import { useStudio } from '../lib/studio';
export const providerModel = (p?: ProviderView) => p?.model || p?.claudeModelMap?.defaultModel || p?.availableModels?.[0];
export function liveState(app: AppType, live?: LiveCliState) {
  if (!live) return { tone: 'idle', text: '状态未知' };
  if (live.codexOfficial) return { tone: 'good', text: '官方订阅' };
  if (live.warnings.length) return { tone: 'amber', text: '配置待检查' };
  return { tone: live.detected ? 'good' : 'idle', text: hasCliConfig(app)
    ? live.detected ? '已检测本地配置' : '未检测到配置' : live.detected ? '本地路由可用' : '未启用路由' };
}
export default function ClientOverview() {
  const s = useStudio();
  const providers = s.providers.data ?? s.overview.data?.currentProviders;
  return <div className="client-grid" role="group" aria-label="客户端总览">
    {APPS.map(app => {
      const current = providers?.find(p => p.appType === app && p.isCurrent);
      const live = s.overview.data?.liveCliStates.find(l => l.appType === app);
      const state = liveState(app, live), Mark = appIcon[app];
      const model = live?.model || (live?.codexOfficial ? '官方默认' : providerModel(current) || '未指定模型');
      const takeover = !live?.codexOfficial && s.proxy?.takeover[app];
      const route = live?.codexOfficial ? '官方' : !s.proxy ? '状态未知' : !hasCliConfig(app) ? '虚拟路由' : takeover ? '代理接管' : '未接管';
      const name = live?.codexOfficial ? 'ChatGPT 官方订阅' : current?.name;
      return <button type="button" key={app} className="client-tile" aria-pressed={app === s.client}
        aria-label={appName[app]} onClick={() => s.selectClient(app)}>
        <span className="client-heading"><Mark size={17} /><b>{appName[app]}</b><i role="img" aria-label={state.text} className={`dot ${state.tone}`} title={state.text} /></span>
        <span className="client-provider" title={name}>{name || (providers ? '未启用供应商' : '正在读取…')}</span>
        <span className="client-meta"><code title={model}>{model}</code><span className={takeover ? 'takeover on' : 'takeover'}>{route}</span></span>
      </button>;
    })}
  </div>;
}
