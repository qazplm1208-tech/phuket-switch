import { useState } from 'react';
import { FolderInput, Layers2, Plus, Route, ShieldCheck, UsersRound } from 'lucide-react';
import type { AppType, LiveCliState } from '@shared/types';
import { appName, isMacPlatform, num, protocolName } from '../lib/display';
import { api } from '../api/client';
import { useResource } from '../lib/resource';
import { useStudio } from '../lib/studio';
import ClientOverview, { liveState, providerModel } from '../components/ClientOverview';
import CodexContextBar from '../components/CodexContextBar';
import ProviderCard from '../components/ProviderCard';
import ProviderFormModal from '../components/ProviderFormModal';
import { Badge, Btn, Empty, Notice, Section, Skeleton } from '../components/ui';

function writeHint(app: AppType, live?: LiveCliState) {
  if (app === 'claude' && live) {
    if (!live.detected) return '默认写入 Claude Code CLI，检测到 Claude Desktop 后自动同步两者。';
    const cli = live.configPaths.some(p => /(?:^|[\\/])\.claude[\\/]settings\.json$/i.test(p));
    const desktop = live.configPaths.some(p => /(?:^|[\\/])_meta\.json$/i.test(p));
    if (cli && desktop) return '已检测 Claude Code CLI + Claude Desktop（同步将同时更新两者）。请重启 Claude Desktop 生效。';
    if (desktop) return '已检测 Claude Desktop（同步后请重启桌面端）。';
    if (cli) return '已检测 Claude Code CLI。';
  }
  if (app === 'deepseek-harness') return '写入 ~/.dsh/profiles/desktop/cordis.patch.yml 与 ~/.dsh/.credentials.yaml，保留现有登录与其他模型，重启 DeepSeek Harness 生效。';
  if (app === 'gemini') return '同步 ~/.gemini/.env 和 ~/.gemini/settings.json。';
  if (app === 'antigravity') {
    const env = isMacPlatform()
      ? '，请在启动 agy 的终端设置 GEMINI_API_KEY 和 GOOGLE_GEMINI_BASE_URL'
      : '，同时更新 Windows 用户环境变量 GEMINI_API_KEY 和 GOOGLE_GEMINI_BASE_URL（请重新打开终端运行 agy）';
    return `同步 Antigravity CLI（agy）的 ~/.gemini/antigravity-cli/settings.json${env}。可直接使用 0.6 gemini / 0.35 Gemini 等分组；Antigravity 桌面端官方暂不支持自定义 GOOGLE_GEMINI_BASE_URL，仅 agy CLI 支持中转端点。`;
  }
  return '';
}

export default function SwitchHub() {
  const s = useStudio(), [add, setAdd] = useState(false), a = s.client;
  const live = s.overview.data?.liveCliStates.find(v => v.appType === a);
  const status = liveState(a, live), hint = writeHint(a, live);
  const items = (s.providers.data ?? []).filter(p => p.appType === a)
    .sort((x, y) => Number(y.isCurrent) - Number(x.isCurrent) || x.priority - y.priority);
  const current = s.providers.data ? items.find(p => p.isCurrent) : s.overview.data?.currentProviders.find(p => p.appType === a);
  const count = s.providers.data ? items.length : s.overview.data?.providerCounts[a];
  const imports = useResource(count === 0 && s.providers.data ? 'empty-client-imports' : null, api.detectCc);
  const canImport = imports.data?.providers.some(p => p.appType === a);
  return <div className="hub">
    <section className="hub-section" aria-label="客户端切换">
      <Section title="客户端总览" actions={<>
        {window.phuketDesktop?.isElectron && <Btn icon={UsersRound} onClick={() => s.navigate('/usage', 'codex')}>接续 Codex 对话</Btn>}
        <Btn icon={Route} onClick={() => s.navigate('/proxy', 'routes')}>跨协议路由</Btn>
      </>} />
      <ClientOverview />
    </section>
    <section className="active-summary" aria-label="当前供应商">
      <div><small>{appName[a]} · 当前供应商</small><strong>{live?.codexOfficial ? 'ChatGPT 官方订阅' : current?.name || (count != null ? '尚未启用' : '正在读取…')}</strong></div>
      <div><small>默认模型</small><code>{live?.codexOfficial ? live.model || '官方默认' : providerModel(current) || '—'}</code></div>
      <div title={[...(live?.configPaths ?? []), ...(live?.warnings ?? [])].join('\n')}><small>本地状态</small>
        <span className="inline"><i className={`dot ${status.tone}`} />{status.text}</span></div>
      {a === 'codex' ? <Btn icon={UsersRound} onClick={() => s.navigate('/usage', 'codex')}>账号与对话</Btn> : current && <Badge>{protocolName(current.protocol)}</Badge>}
    </section>
    {live?.warnings.map((w, i) => <Notice key={i}>{w}</Notice>)}
    {s.overview.error && <Notice retry={s.overview.reload}>{s.overview.error}</Notice>}
    {a === 'codex' && !live?.codexOfficial && <CodexContextBar compact />}
    <section className="hub-section">
      <Section title={`${appName[a]} 供应商`} count={count} actions={<>
        <Btn icon={FolderInput} onClick={() => s.navigate('/groups')}>从分组添加</Btn>
        <Btn kind="primary" icon={Plus} onClick={() => setAdd(true)}>添加配置</Btn></>} />
      {s.providers.error && <Notice retry={s.providers.reload}>{s.providers.error}</Notice>}
      {s.providers.loading && !s.providers.data ? <Skeleton /> : items.length ? <div className="provider-grid">
        {items.map(p => <ProviderCard key={p.id} p={p} syncHint={hint} official={live?.codexOfficial} />)}
      </div> : !s.providers.error && <Empty icon={Layers2} title={live?.codexOfficial ? '可以在这里添加备用供应商' : `还没有 ${appName[a]} 供应商`}
        action={canImport && <Btn kind="ghost" icon={FolderInput} onClick={() => s.navigate('/extensions', 'import')}>从 CC-Switch 导入</Btn>} />}
      <div className="hub-footnote"><ShieldCheck size={14} /><span>{s.prefs.data?.backupBeforeSwitch ? '切换前自动备份' : s.prefs.data ? '自动备份已关闭' : '正在读取备份设置'}{hint && ` · ${hint}`}</span>
        <small>{num(count)} 项配置</small></div>
    </section>
    {add && <ProviderFormModal initialApp={a} close={() => setAdd(false)} saved={p => s.selectClient(p.appType)} />}
  </div>;
}
