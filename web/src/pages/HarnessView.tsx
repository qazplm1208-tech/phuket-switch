import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { CheckCheck, FileDiff, Plus, PlugZap, RefreshCw, Save, Trash2 } from 'lucide-react';
import type { ApplyHarnessRequest, HarnessDiffPreview, HarnessStatus, HarnessTestResult, SubagentHarnessId } from '@shared/types';
import { api, ApiFailure } from '../api/client';
import HarnessModelsPanel from '../components/HarnessModelsPanel';
import HarnessBoardBusPanel from '../components/HarnessBoardBusPanel';
import HarnessClientsPanel, { HarnessDiffDialog } from '../components/HarnessClientsPanel';
import { Badge, Btn, Disclosure, Field, IconBtn, Metric, Notice, Section, Skeleton, Table, Toggle } from '../components/ui';
import { ms, systemNote, time } from '../lib/display';
import { useAction, useFeedback } from '../lib/feedback';
import { conflictDraft, conflictIssue, conflictTemplates, draftFrom, draftIssue, editList, MAX_RESOURCES, runtimeState, safePreview, saveRequest, type ConflictDraft, type HarnessDraft } from '../lib/harness';
import { useResource } from '../lib/resource';
import { harnessName } from '../lib/subagent';
import { useStudio } from '../lib/studio';

function Result({ r }: { r: HarnessTestResult }) {
  const handshake = !!r.serverVersion && r.toolsCount === 10;
  return <section className="subagent-result harness-test-result" role="status" aria-label="Harness 验证结果">
    <div className="spread"><div className="tags"><b>验证结果</b><Badge dot tone={handshake ? 'good' : 'bad'}>{handshake ? 'MCP 握手成功' : 'MCP 握手失败'}</Badge></div><small>{time(r.testedAt)}</small></div>
    <dl><dt>服务版本</dt><dd><code>{r.serverVersion || '未连接'}</code></dd><dt>工具数量</dt><dd>{r.toolsCount} 个</dd><dt>握手耗时</dt><dd>{ms(r.handshakeLatencyMs)}</dd><dt>解释器</dt><dd>{r.pythonVersion || '未检测到'}</dd></dl>
    {!!r.tools.length && <div className="tags">{r.tools.map(t => <Badge key={t}><code>{t}</code></Badge>)}</div>}
    {!r.ok && <Notice tone="bad">{handshake ? '请检查允许的运行器是否可用、默认工作区是否存在。' : '握手未完成，请检查 Python 3.10+ 与本地运行环境。'}</Notice>}
    {r.agents.length ? <Table heads={['职能代理', '运行器', '工作区', '模型分组', '就绪状态']}>{r.agents.map(a => <tr key={a.agentId}>
      <td><b>{a.roleName}</b><code className="subagent-path">{a.agentId}</code></td><td><code>{a.harnessType}</code><small className="subagent-path">{a.runtimeAvailable ? '可用' : '未检测到'}</small></td>
      <td><code>{a.workspace || '调用方工作区'}</code><small className="subagent-path">{a.workspaceExists ? '可用' : '目录不存在'}</small></td><td>{a.profileFound ? '已找到' : '分组不存在'}</td>
      <td><Badge dot tone={a.ok ? 'good' : 'bad'}>{a.ok ? '就绪' : '需检查'}</Badge></td></tr>)}</Table> : r.ok && <p className="harness-ready">动态派单模式就绪：主代理可按任务自由命名子代理并选择模型与运行器，无需预设静态列表。</p>}
  </section>;
}
function RuntimeDefaults({ d, runtimes, edit, busy }: {
  d: HarnessDraft; runtimes: HarnessStatus['runtimes']; edit: (patch: Partial<HarnessDraft>) => void; busy: boolean;
}) {
  function toggle(id: HarnessDraft['defaultRuntime']) {
    const allowedRuntimes = d.allowedRuntimes.includes(id) ? d.allowedRuntimes.filter(v => v !== id) : [...d.allowedRuntimes, id];
    if (allowedRuntimes.length) edit({ allowedRuntimes, defaultRuntime: allowedRuntimes.includes(d.defaultRuntime) ? d.defaultRuntime : allowedRuntimes[0] });
  }
  const title = '可分配给子代理的 Harness 运行器（含 Claude Code）';
  return <section className="harness-panel subagent-panel" aria-label={title}>
    <Section title={title} />
    <ul className="harness-runtimes" aria-label="Harness 运行器">{runtimes.map(r => {
      const on = d.allowedRuntimes.includes(r.id);
      return <li key={r.id}><div className="spread"><b>{r.name}</b><Toggle label={`允许 ${r.name}`} on={on} disabled={busy || (on && d.allowedRuntimes.length === 1)} change={() => toggle(r.id)} /></div>
        <code>{r.id}</code><span title={r.executable ?? undefined}><Badge dot tone={r.available ? 'good' : 'muted'}>{runtimeState(r)}</Badge></span></li>;
    })}</ul>
    <div className="harness-defaults">
      <Field label="默认子代理运行器"><select disabled={busy} value={d.defaultRuntime} onChange={e => edit({ defaultRuntime: e.target.value as HarnessDraft['defaultRuntime'] })}>
        {runtimes.filter(r => d.allowedRuntimes.includes(r.id)).map(r => <option key={r.id} value={r.id}>{r.name} ({r.id})</option>)}
      </select></Field>
      <Field label="默认工作区模式"><select disabled={busy} value={d.defaultWorkspaceMode} onChange={e => edit({ defaultWorkspaceMode: e.target.value as HarnessDraft['defaultWorkspaceMode'] })}>
        <option value="dedicated">独立目录 (dedicated)</option><option value="worktree">Git Worktree 隔离 (worktree)</option><option value="shared">共享目录 (shared)</option>
      </select></Field>
      <Field label="默认执行模式"><select disabled={busy} value={d.defaultMode} onChange={e => edit({ defaultMode: e.target.value as HarnessDraft['defaultMode'] })}>
        <option value="edit">edit · 可读写</option><option value="readonly">readonly · 只读</option>
      </select></Field>
    </div>
  </section>;
}
const switches = [
  ['dispatchOnlyCoordinator', '主代理仅派单模式', '主代理仅按职能拆解目标与验收标准并派单，不提前分析实现细节。仅当用户明确要求时，主代理才亲自分析与实现。'],
  ['autoRecordWorklog', '每轮自动记录实现细节（交接底座）', <>子代理每轮结束时写清具体做法。主代理日常不查日志，只在写交接文档或总结时用 <code>harness_read_worklogs</code> 查阅，每次仅限一位子代理，严禁群发唤醒全队。</>],
  ['enableConflictBoard', '防命令/资源冲突留言板', '派单前列出可能冲突的命令与资源。子代理执行前先查板，遇到冲突就取消本次执行、排队并转做其他任务；到号时通知，只有执行完之后才允许撤下占用留言。'],
  ['strictAntiChatter', '严厉防废话与禁无效提问', '点对点消息仅用于阻塞契约、必要答复、交付交接和阻塞告警。'],
  ['allowAutoWakePeer', '自动唤醒空闲同事回答阻塞契约', '仅唤醒该契约的负责代理。'],
  ['writeRules', '同步写入客户端分工规则', '部署时写入独立的 Harness 规则标记，不修改子代理规则。'],
] as const;
function Policies({ d, edit, status, busy }: { d: HarnessDraft; edit: (patch: Partial<HarnessDraft>) => void; status: HarnessStatus; busy: boolean }) {
  const rows = d.defaultConflictResources, full = rows.length >= MAX_RESOURCES;
  const change = (uid: string, patch: Partial<ConflictDraft>) => edit({ defaultConflictResources: rows.map(r => r.uid === uid ? { ...r, ...patch } : r) });
  return <section className="harness-panel subagent-panel" aria-label="核心协调策略"><Section title="核心协调策略" />
    <fieldset className="subagent-fields" aria-label="协调策略设置" disabled={busy}>
      <div className="harness-policy-list">{switches.map(([key, title, description]) => <div className="harness-policy" key={key}>
        <div><b>{title}</b><p>{description}</p></div><Toggle label={title} on={d[key]} disabled={busy} change={() => edit({ [key]: !d[key] })} /></div>)}</div>
      <div className="form-grid">
        <Field label="每轮发言上限"><input type="number" min={1} max={12} step={1} value={d.maxPeerMessagesPerTurn} onChange={e => edit({ maxPeerMessagesPerTurn: e.target.value })} /></Field>
        <Field label="每对代理上限"><input type="number" min={1} max={10} step={1} value={d.maxMessagesPerPair} onChange={e => edit({ maxMessagesPerPair: e.target.value })} /></Field>
      </div>
      <Field label="默认基础工作区" hint="绝对路径；留空使用调用方工作区。"><input className="mono" value={d.defaultWorkspace} maxLength={4096} spellCheck={false} onChange={e => edit({ defaultWorkspace: e.target.value })} /></Field>
      <Field label="团队补充指令" hint="单行文本，可留空。"><textarea rows={2} value={d.teamInstructions} maxLength={8192} onChange={e => edit({ teamInstructions: e.target.value })} /></Field>
      <h3>默认潜在冲突资源清单</h3>
      <div className="actions">{conflictTemplates.map(t => <Btn key={t.resource} icon={Plus} disabled={full || rows.some(r => r.resource === t.resource)} onClick={() => edit({ defaultConflictResources: [...rows, conflictDraft(t)] })}>{t.label} ({t.resource})</Btn>)}
        <Btn icon={Plus} disabled={full} onClick={() => edit({ defaultConflictResources: [...rows, conflictDraft()] })}>自定义冲突项</Btn></div>
      {rows.map((r, i) => { const issue = conflictIssue(r, rows); return <div key={r.uid} className="harness-conflict-row" role="group" aria-label={`冲突项 ${i + 1}`}>
        <Field label="资源标识"><input className="mono" maxLength={64} spellCheck={false} value={r.resource} onChange={e => change(r.uid, { resource: e.target.value })} /></Field>
        <Field label="冲突原因"><input maxLength={200} value={r.description} onChange={e => change(r.uid, { description: e.target.value })} /></Field>
        <Field label="匹配命令关键词"><input className="mono" value={r.matchKeywords.text} placeholder="以逗号分隔" onChange={e => change(r.uid, { matchKeywords: editList(e.target.value) })} /></Field>
        <IconBtn icon={Trash2} className="danger-hover" label={`删除冲突项 ${i + 1}`} onClick={() => edit({ defaultConflictResources: rows.filter(row => row.uid !== r.uid) })} />
        {issue && <small className="amber">{issue}</small>}</div>; })}
    </fieldset>
    <Disclosure title="查看严格协调与子代理纪律" meta="已保存的提示词"><pre className="skill-preview" tabIndex={0}>{safePreview(status.strictPromptPreview)}</pre></Disclosure>
  </section>;
}
function actionError(e: unknown) {
  if (e instanceof ApiFailure) {
    if (e.status === 409) return '客户端文件或规则存在冲突，请检查格式、路径和权限后重试。';
    if (e.status === 400) return '配置未通过校验，请检查运行器、模型说明与资源清单。';
    if (e.code === 'TIMEOUT') return '请求超时，请刷新 Harness 状态后重试。';
    if (!e.status) return '无法连接本地管理服务。';
  }
  return '操作未完成，请刷新状态并检查本地配置。';
}
export default function HarnessView() {
  const { identity } = useStudio(), r = useResource(`harness:${identity}`, api.harness);
  if (!r.data) return r.error ? <Notice retry={r.reload}>无法读取 Harness 状态，请检查本地管理服务。</Notice> : <Skeleton rows={3} />;
  return <Editor status={r.data} replace={r.replace} reload={r.reload} loading={r.loading} stale={!!r.error} />;
}
function Editor({ status, replace, reload, loading, stale }: { status: HarnessStatus; replace: (s: HarnessStatus) => void; reload: () => void; loading: boolean; stale: boolean }) {
  const { overview, backups } = useStudio(), { notify, confirm } = useFeedback(), { pending, run } = useAction();
  const [edited, setEdited] = useState<HarnessDraft | null>(null), saved = useMemo(() => draftFrom(status.config), [status.config]), d = edited ?? saved;
  const [selection, setSelection] = useState<SubagentHarnessId[] | null>(null), targets = selection ?? status.clients.filter(c => status.config.targets[c.id]).map(c => c.id);
  const [result, setResult] = useState<HarnessTestResult | null>(null), [failure, setFailure] = useState('');
  const [preview, setPreview] = useState<{ request: ApplyHarnessRequest; diff: HarnessDiffPreview } | null>(null);
  const alive = useRef(true); useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  const invalid = draftIssue(d), targetIssue = targets.length ? '' : '请选择要部署的客户端。';
  const pythonReady = status.python.available && status.python.meetsMinimum, pythonIssue = pythonReady ? '' : '部署前需要安装 Python 3.10 或更高版本。';
  const installed = status.clients.filter(c => c.installed), removable = status.clients.filter(c => c.installed || c.rulesInstalled), busy = !!pending;
  function edit(patch: Partial<HarnessDraft>) { setEdited({ ...d, ...patch }); setFailure(''); setResult(null); }
  function action(name: string, fn: () => Promise<void>) { void run(name, async () => {
    setFailure(''); try { await fn(); } catch (e) { if (alive.current) { const msg = actionError(e); setFailure(msg); notify('操作未完成', msg, true); } }
  }); }
  function save() { action('save', async () => {
    const next = await api.saveHarness(saveRequest(d)); if (!alive.current) return;
    replace(next); setEdited(null); setResult(null); notify('Harness 配置已保存', '未写入客户端。');
  }); }
  const request = (): ApplyHarnessRequest => ({ ...saveRequest(d), targets });
  function apply(snapshot: ApplyHarnessRequest) { action('apply', async () => {
    const out = await api.applyHarness(snapshot); overview.reload(); backups.reload(); if (!alive.current) return;
    replace(out.status); setEdited(null); setResult(null); setPreview(null); notify('已部署 Harness 预览版', safePreview(systemNote(out.system)));
  }); }
  function remove(ids: SubagentHarnessId[]) { action('remove', async () => {
    const names = status.clients.filter(c => ids.includes(c.id)).map(c => harnessName(c.id, c.name)).join('、');
    if (!await confirm('移除 Harness 配置？', `将移除 ${names} 的 phuket-harness 配置及独立分工规则；现有子代理部署不受影响。`, '确认移除') || !alive.current) return;
    const out = await api.removeHarness({ targets: ids, removeRules: true }); overview.reload(); backups.reload(); if (!alive.current) return;
    replace(out.status); setSelection(targets.filter(id => !ids.includes(id))); setResult(null); notify('已移除 Harness 配置', safePreview(systemNote(out.system)));
  }); }
  function refresh() { setResult(null); setFailure(''); reload(); }
  const metrics: [string, ReactNode][] = [
    ['Python 状态', <Badge tone={pythonReady ? 'good' : 'amber'} dot>{pythonReady ? `${status.python.version} · 就绪` : '需要 Python 3.10+'}</Badge>],
    ['可用运行器数', `${status.runtimes.filter(r => r.available).length} / ${status.runtimes.length}`], ['允许运行器数', `${status.config.allowedRuntimes.length} / ${status.runtimes.length}`],
    ['可选模型分组', `${status.availableProfiles.length} 个分组 · 自由选模`], ['已部署客户端数', `${installed.length} / ${status.clients.length}`], ['最近更新', status.config.updatedAt ? time(status.config.updatedAt, true) : '尚未保存'],
  ];
  return <div className="subagent-view harness-view">
    <Notice><b>独立 Multi-Agent Harness 接口（预览版 · <code>{status.version}</code>）</b><p>与现有「子代理」独立部署：独立 MCP <code>phuket-harness</code>、规则标记与 <code>harness.json</code>。主代理按任务命名子代理，自由选择模型、运行器和独立工作区。</p></Notice>
    {stale && <Notice retry={refresh}>状态刷新失败，当前显示上次读取的配置。</Notice>}
    <div className="harness-sections">
      <section className="harness-panel subagent-panel" aria-label="运行环境与状态概览">
        <Section title="运行环境与状态概览" actions={<IconBtn icon={RefreshCw} label="刷新 Harness 状态" disabled={busy || loading} onClick={refresh} />} />
        <div className="subagent-metrics harness-metrics">{metrics.map(([label, value]) => <Metric key={label} label={label} value={value} />)}</div>
        <div className="subagent-test-actions"><Btn icon={PlugZap} busy={pending === 'test'} disabled={busy} onClick={() => action('test', async () => { const r = await api.testHarness({}); if (alive.current) setResult(r); })}>验证 Harness</Btn><small>检查已保存的配置，不调用模型。</small></div>
        {result && <Result r={result} />}
      </section>
      <RuntimeDefaults d={d} runtimes={status.runtimes} edit={edit} busy={busy} />
      <HarnessModelsPanel profiles={status.availableProfiles} modelNotes={d.modelNotes} change={modelNotes => edit({ modelNotes })} busy={busy} />
      <Policies d={d} edit={edit} status={status} busy={busy} />
      <HarnessBoardBusPanel />
      <HarnessClientsPanel clients={status.clients} allowedRuntimeCount={status.config.allowedRuntimes.length} targets={targets} select={ids => { setSelection(ids); setFailure(''); }} remove={remove} busy={busy} />
    </div>
    <footer className="subagent-footer"><div className="subagent-footer-state" role="status">{failure || invalid || [edited && '有尚未保存的配置更改', targetIssue || pythonIssue || `已选择 ${targets.length} 个客户端`].filter(Boolean).join(' · ')}</div>
      <div className="actions">{!!removable.length && <Btn kind="ghost" icon={Trash2} className="danger-hover" disabled={busy} onClick={() => remove(removable.map(c => c.id))}>移除全部已部署</Btn>}
        <Btn icon={Save} busy={pending === 'save'} disabled={busy || !!invalid} onClick={save}>仅保存配置</Btn>
        <Btn icon={FileDiff} busy={pending === 'preview'} disabled={busy || !!(invalid || targetIssue)} onClick={() => action('preview', async () => { const snapshot = request(), diff = await api.previewHarness(snapshot); if (alive.current) setPreview({ request: snapshot, diff }); })}>预览变更 Diff</Btn>
        <Btn kind="primary" icon={CheckCheck} busy={pending === 'apply'} disabled={busy || !!(invalid || targetIssue || pythonIssue)} onClick={() => apply(request())}>部署预览版到所选客户端（{targets.length}）</Btn>
      </div>
    </footer>
    {preview && <HarnessDiffDialog diff={preview.diff} issue={preview.diff.warnings.some(w => w.includes('Python 3.10')) ? '请先检查 Python 环境。' : pythonIssue} error={failure} busy={pending === 'apply'} close={() => setPreview(null)} apply={() => apply(preview.request)} />}
  </div>;
}
