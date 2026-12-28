import { useLayoutEffect, useRef, useState } from 'react';
import { ArrowLeftRight, Check, ChevronDown, Clock3, FileDiff, Gauge, KeyRound, Pencil, Trash2 } from 'lucide-react';
import type { ProviderView } from '@shared/types';
import { isUltraFastGroup } from '@shared/constants';
import { api } from '../api/client';
import { appName, hasCliConfig, isClaude, ms, num, protocolName, systemNote, time } from '../lib/display';
import { useAction, useFeedback } from '../lib/feedback';
import { useStudio } from '../lib/studio';
import { providerModel } from './ClientOverview';
import DiffPreviewModal from './DiffPreviewModal';
import ProviderFormModal from './ProviderFormModal';
import { Badge, Btn, IconBtn, Modal, Toggle } from './ui';

export default function ProviderCard({ p, syncHint, official }: { p: ProviderView; syncHint: string; official?: boolean }) {
  const s = useStudio(), { notify, confirm } = useFeedback(), { pending, run } = useAction();
  const [dialog, setDialog] = useState<'edit' | 'diff' | 'activate' | null>(null);
  const [codexReturn, setCodexReturn] = useState<{ detail: string; warning: boolean }>();
  const receipt = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    receipt.current?.scrollIntoView({ block: 'nearest' });
  }, [codexReturn, official, p.isCurrent]);
  const writable = hasCliConfig(p.appType), [write, setWrite] = useState(writable);
  const activate = (apply: boolean) => void run('switch', async () => {
    setCodexReturn(undefined);
    const r = await api.activateProvider(p.id, { applyToSystem: apply });
    s.refreshProviders(); setDialog(null);
    if (official && apply) s.proxyResource.reload();
    // 回切成功只在当前卡片提示，避免浮层跟到对话列表并挡住后续操作。
    if (p.appType === 'codex' && official && apply && r.system.applied) {
      setCodexReturn({ detail: systemNote(r.system), warning: !!r.system.warnings?.length });
      return;
    }
    notify(r.system.applied ? '已同步写入客户端' : '已启用供应商', apply ? [systemNote(r.system), syncHint, official && '请完全退出并重启 Codex'].filter(Boolean).join(' · ') : p.name);
  });
  const split = !p.isCurrent && writable;
  const options = () => { setWrite(writable); setDialog('activate'); };
  const mappings = p.claudeModelMap;
  const models = (['opus', 'sonnet', 'haiku', 'defaultModel'] as const).filter(k => mappings?.[k] &&
    (k !== 'defaultModel' || mappings.defaultModel !== mappings.sonnet));
  const remove = () => void run('delete', async () => {
    if (!await confirm('删除供应商？', `将移除本地配置「${p.name}」及指向它的路由。远端密钥不会被删除。`, '删除')) return;
    await api.deleteProvider(p.id);
    if (p.id === s.fast.ultraFastProviderId || p.id === s.fast.astraOnlyProviderId) s.fastResource.reload();
    s.refreshProviders(); notify('已删除供应商');
  });
  const test = () => void run('test', async () => {
    const t = await api.testProvider(p.id); s.refreshProviders();
    notify(t.ok ? '测速完成' : '测速失败', t.error || `${p.name} · ${ms(t.latencyMs)}`, !t.ok);
  });
  return <article className={`provider card${p.isCurrent && !official ? ' current' : ''}`} aria-label={p.name}>
    <div className="provider-body">
      <div className="provider-heading"><h3>{p.name}</h3>{p.isCurrent && (official ? <Badge>已保留</Badge> : <Badge tone="blue"><Check size={11} />当前</Badge>)}
        <span className="provider-latency" title={time(p.lastTestedAt, true)}><Badge tone={p.lastTestOk === false ? 'bad' : p.lastTestOk ? 'good' : 'muted'}>
          <Clock3 size={11} />{p.lastTestOk === false ? '测速异常' : p.lastLatencyMs == null ? '未测速' : ms(p.lastLatencyMs)}</Badge></span></div>
      <code className="provider-url">{p.baseUrl}</code>
      <div className="tags"><Badge>{protocolName(p.protocol)}</Badge>{providerModel(p) && <Badge>{providerModel(p)}</Badge>}
        {p.phuketGroupName && <Badge>{p.phuketGroupName}{p.rateMultiplier != null && ` · ${num(p.rateMultiplier)}×`}</Badge>}
        {isUltraFastGroup(p) && <Badge tone="amber">UltraFast</Badge>}
        {p.id === s.fast.ultraFastProviderId && <Badge tone="blue">UltraFast 通道</Badge>}
      </div>
      {isClaude(p.appType) && models.length > 0 && <div className="model-summary">{models.map(k => <span key={k}>
        {k === 'defaultModel' ? '默认' : k}: <code>{mappings![k]}</code></span>)}</div>}
      <div className="provider-settings"><span><KeyRound size={12} /><code>{p.maskedKey || '••••••••'}</code></span>
        <span>故障转移<Toggle label={`${p.name} 故障转移`} on={p.inFailoverQueue} disabled={!!pending}
          change={() => void run('queue', async () => {
            await api.updateProvider(p.id, { inFailoverQueue: !p.inFailoverQueue }); s.refreshProviders();
          })} /></span></div>
    </div>
    <div className="provider-actions">
      {(!p.isCurrent || writable) && <div className={split ? 'provider-switch split' : 'provider-switch'}>
        <Btn kind={p.isCurrent ? 'secondary' : 'primary'} icon={ArrowLeftRight} busy={pending === 'switch'} disabled={!!pending}
          title={writable ? '切换并写入本地客户端配置' : '启用此供应商'}
          onClick={() => writable && !s.prefs.data?.backupBeforeSwitch ? options() : activate(writable)}>
          {official ? '切到供应商' : p.isCurrent ? '同步写入' : '切换启用'}</Btn>
        {split && <Btn kind="primary" icon={ChevronDown} className="switch-options" aria-label="切换选项" title="切换选项" aria-haspopup="dialog" disabled={!!pending} onClick={options} />}
      </div>}
      <div className="provider-tools"><Btn kind="ghost" icon={Gauge} busy={pending === 'test'} disabled={!!pending} onClick={test}>测速</Btn>
        <IconBtn icon={FileDiff} label="配置 Diff 预览" onClick={() => setDialog('diff')} />
        <IconBtn icon={Pencil} label="编辑" onClick={() => setDialog('edit')} />
        <IconBtn icon={Trash2} label={p.isCurrent ? '请先切换供应商再删除' : '删除'} className="danger-hover" disabled={!!pending || p.isCurrent} onClick={remove} /></div>
    </div>
    {codexReturn && p.isCurrent && !official && <div ref={receipt} className={codexReturn.warning ? 'notice amber' : 'notice good'} role="status">
      <span><strong>已同步写入客户端</strong> · {codexReturn.detail}<br />
        已切回 API 供应商。请等任务结束后完全退出并重启 Codex。</span>
      <Btn onClick={() => s.navigate('/usage', 'codex')}>接续旧对话</Btn>
    </div>}
    {dialog === 'edit' && <ProviderFormModal provider={p} initialApp={p.appType} close={() => setDialog(null)} />}
    {dialog === 'diff' && <DiffPreviewModal provider={p} close={() => setDialog(null)} />}
    {dialog === 'activate' && <Modal title={p.isCurrent ? '同步写入客户端' : '切换供应商'} busy={!!pending} close={() => setDialog(null)}>
      <div className="form-stack"><p>{appName[p.appType]} 将使用「{p.name}」。</p>
        {!p.isCurrent && <label className="check"><input type="checkbox" checked={write} onChange={e => setWrite(e.target.checked)} />同时写入本地配置</label>}
        {write && <p className="muted">{s.prefs.data?.backupBeforeSwitch ? '写入前会备份现有配置。' : '自动备份未开启，写入可能覆盖现有配置。'}{syncHint}</p>}
        <div className="modal-foot"><Btn disabled={!!pending} onClick={() => setDialog(null)}>取消</Btn>
          <Btn kind="primary" busy={!!pending} onClick={() => activate(write)}>{p.isCurrent ? '同步写入' : '切换启用'}</Btn></div>
      </div></Modal>}
  </article>;
}
