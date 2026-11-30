import { useId, useState } from 'react';
import { ChevronDown, ChevronUp, Plus, Trash2 } from 'lucide-react';
import { isDescriptiveAgentId, MAX_SUBAGENT_CONTEXT_TOKENS, MIN_SUBAGENT_CONTEXT_TOKENS } from '@shared/constants';
import { harnessWorkspaceModes, type HarnessStatus } from '@shared/types';
import { agentIssue, editList, efforts, MAX_AGENTS, newAgent, roleTemplates, runtimeState, workspaceNames, type AgentDraft } from '../lib/harness';
import { Badge, Btn, Empty, Field, IconBtn, Notice, Section, Toggle } from './ui';

type Catalog = Pick<HarnessStatus, 'availableProfiles' | 'runtimes'>;
function AgentCard({ a, status, issue, expanded, busy, expand, update, remove }: {
  a: AgentDraft; status: Catalog; issue: string; expanded: boolean; busy: boolean;
  expand: () => void; update: (patch: Partial<AgentDraft>) => void; remove: () => void;
}) {
  const bodyId = useId(), listId = useId(), name = a.roleName.trim() || '未命名职能代理';
  const profile = status.availableProfiles.find(p => p.id.toLowerCase() === a.profileId.toLowerCase());
  return <li className="subagent-profile-card">
    <div className="subagent-profile-head">
      <Toggle label={`启用 ${name}`} on={a.enabled} disabled={busy} change={() => update({ enabled: !a.enabled })} />
      <div className="subagent-profile-info"><b>{name}</b><div className="tags">
        <Badge tone={isDescriptiveAgentId(a.id) ? 'blue' : 'amber'}><code>{a.id || '待填标识'}</code></Badge>
        <Badge><code>{a.harnessType}</code></Badge><Badge>{workspaceNames[a.workspaceMode]}</Badge><Badge>{a.mode === 'edit' ? '读写' : '只读'}</Badge>
        <Badge tone={profile ? 'muted' : 'amber'}>{profile?.name ?? '分组不可用'} · {a.model || profile?.model || a.profileId}</Badge>
      </div></div>
      <div className="actions subagent-profile-actions">
        <IconBtn icon={expanded ? ChevronUp : ChevronDown} label={`${expanded ? '收起' : '展开'} ${name}`} aria-expanded={expanded} aria-controls={bodyId} onClick={expand} />
        <IconBtn icon={Trash2} label={`移除 ${name}`} className="danger-hover" disabled={busy} onClick={remove} />
      </div>
    </div>
    {issue && <Notice tone="bad">{issue}</Notice>}
    {expanded && <fieldset id={bodyId} className="subagent-fields subagent-profile-body" aria-label={`${name} 配置`} disabled={busy}>
      <h3>职能身份</h3>
      <div className="form-grid">
        <Field label="代理标识"><input className="mono" value={a.id} spellCheck={false} maxLength={48} placeholder="backend-api-dev" aria-invalid={!isDescriptiveAgentId(a.id)} onChange={e => update({ id: e.target.value })} /></Field>
        <Field label="职能名称"><input value={a.roleName} maxLength={60} onChange={e => update({ roleName: e.target.value })} /></Field>
      </div>
      <Field label="职责边界与产出"><input value={a.responsibility} maxLength={300} onChange={e => update({ responsibility: e.target.value })} /></Field>
      <h3>模型分组</h3>
      <div className="form-grid">
        <Field label="绑定分组"><select value={profile?.id ?? a.profileId} onChange={e => update({ profileId: e.target.value, model: '' })}>
          {!profile && <option value={a.profileId}>{a.profileId} · 不可用</option>}
          {status.availableProfiles.map(p => <option value={p.id} key={p.id}>{p.name} · {p.id}</option>)}
        </select></Field>
        <Field label="模型覆盖" hint="留空沿用分组默认模型。"><input className="mono" list={listId} value={a.model} maxLength={256} placeholder={profile?.model} spellCheck={false} onChange={e => update({ model: e.target.value })} /></Field>
        <Field label="推理强度"><select value={a.reasoningEffort} onChange={e => update({ reasoningEffort: e.target.value as AgentDraft['reasoningEffort'] })}>{efforts.map(v => <option key={v}>{v}</option>)}</select></Field>
        <Field label="上下文上限（词元）"><input type="number" min={MIN_SUBAGENT_CONTEXT_TOKENS} max={MAX_SUBAGENT_CONTEXT_TOKENS} step={1} value={a.maxContextTokens} onChange={e => update({ maxContextTokens: e.target.value })} /></Field>
      </div>
      <datalist id={listId}>{profile?.models.map(m => <option key={m} value={m} />)}</datalist>
      <h3>独立工作区</h3>
      <div className="form-grid">
        <Field label="工作区绝对路径" hint="留空使用默认基础工作区或调用方工作区。"><input className="mono" value={a.workspace} maxLength={4096} spellCheck={false} onChange={e => update({ workspace: e.target.value })} /></Field>
        <Field label="工作区模式"><select value={a.workspaceMode} onChange={e => update({ workspaceMode: e.target.value as AgentDraft['workspaceMode'] })}>{harnessWorkspaceModes.map(v => <option key={v} value={v}>{workspaceNames[v]}</option>)}</select></Field>
      </div>
      <Field label="归属路径前缀" hint="工作区相对路径，以逗号或换行分隔。"><textarea className="mono" rows={2} value={a.ownedPaths.text} spellCheck={false} onChange={e => update({ ownedPaths: editList(e.target.value) })} /></Field>
      <h3>独立 Harness</h3>
      <div className="form-grid">
        <Field label="运行器"><select value={a.harnessType} onChange={e => update({ harnessType: e.target.value as AgentDraft['harnessType'] })}>{status.runtimes.map(r => <option key={r.id} value={r.id}>{r.id} · {runtimeState(r)}</option>)}</select></Field>
        <Field label="执行模式"><select value={a.mode} onChange={e => update({ mode: e.target.value as AgentDraft['mode'] })}><option value="edit">读写</option><option value="readonly">只读</option></select></Field>
        <Field label="步数上限（0 = 不限）"><input type="number" min={0} max={200} step={1} value={a.maxSteps} onChange={e => update({ maxSteps: e.target.value })} /></Field>
        <Field label="额外参数" hint="以空格或换行分隔。"><textarea className="mono" rows={2} value={a.extraArgs.text} spellCheck={false} onChange={e => update({ extraArgs: editList(e.target.value, true) })} /></Field>
      </div>
      <div className="tags harness-permissions">{([['allowShell', '允许运行 Shell'], ['allowOutsideWorkspace', '允许访问工作区外路径'], ['allowPeerMessaging', '允许点对点通信']] as const).map(([k, label]) =>
        <label key={k} className="check"><input type="checkbox" checked={a[k]} onChange={e => update({ [k]: e.target.checked })} />{label}</label>)}</div>
      <Field label="专属 Harness 提示词" hint="单行文本，可留空。"><textarea rows={2} value={a.customPrompt} maxLength={8192} onChange={e => update({ customPrompt: e.target.value })} /></Field>
    </fieldset>}
  </li>;
}

export default function HarnessAgentsPanel({ agents, status, change, busy }: {
  agents: AgentDraft[]; status: Catalog; change: (v: AgentDraft[]) => void; busy: boolean;
}) {
  const [expanded, setExpanded] = useState<string | null>(null), full = busy || agents.length >= MAX_AGENTS;
  function add(template?: typeof roleTemplates[number]) {
    const a = newAgent(agents, template); change([...agents, a]); setExpanded(a.uid);
  }
  return <section className="harness-panel subagent-panel subagent-profiles" aria-label="职能子代理列表">
    <Section title="职能子代理列表" actions={<Badge>已启用 {agents.filter(a => a.enabled).length} / {agents.length}</Badge>} />
    <div className="actions">{roleTemplates.map(t => <Btn key={t.id} icon={Plus} disabled={full} onClick={() => add(t)}>{t.roleName}</Btn>)}
      <Btn icon={Plus} disabled={full} onClick={() => add()}>自定义职能代理</Btn></div>
    {!agents.length ? <Empty title="尚未配置职能代理" /> : <ul className="subagent-profile-list">{agents.map(a => <AgentCard key={a.uid} a={a} status={status} issue={agentIssue(a, agents)} busy={busy}
      expanded={a.uid === expanded} expand={() => setExpanded(a.uid === expanded ? null : a.uid)} update={patch => change(agents.map(row => row.uid === a.uid ? { ...row, ...patch } : row))} remove={() => change(agents.filter(row => row.uid !== a.uid))} />)}</ul>}
  </section>;
}
