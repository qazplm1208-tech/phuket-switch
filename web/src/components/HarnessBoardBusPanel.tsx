import { useEffect, useRef, useState, type ReactNode } from 'react';
import { RefreshCw, Trash2 } from 'lucide-react';
import type { HarnessBoardSnapshot, HarnessBusSnapshot, HarnessWorklogResponse } from '@shared/types';
import { api } from '../api/client';
import { time } from '../lib/display';
import { useAction, useFeedback } from '../lib/feedback';
import { safePreview } from '../lib/harness';
import { usePoll, useResource } from '../lib/resource';
import { Badge, Btn, Choices, Field, Notice, Section, Skeleton, Table } from './ui';

const tabs = [['board', '防冲突留言板'], ['bus', '点对点通信总线'], ['worklogs', '单代理轮次实现记录']] as const;
const kindNames = { contract_query: '契约询问', contract_answer: '契约回复', handoff: '交付交接', blocker: '阻塞告警' };
const peerState = { idle: '空闲', running: '运行中', completed: '已完成', failed: '失败' };
function Stream({ title, empty, children }: { title: string; empty: string; children: ReactNode[] }) {
  return <section className="harness-stream"><h3>{title} <Badge>{children.length}</Badge></h3>
    {children.length ? <ul className="harness-records">{children}</ul> : <p className="harness-muted">{empty}</p>}
  </section>;
}
function Board({ board: b }: { board: HarnessBoardSnapshot }) {
  const queueKeys = [...new Set([...Object.keys(b.pendingTurns), ...Object.keys(b.queues).filter(k => b.queues[k].length)])];
  return <>
    <Stream title="潜在冲突清单" empty="当前团队未发布潜在冲突资源。">{b.potentialConflicts.map((r, i) => <li key={i}><div className="tags"><b><code>{safePreview(r.resource)}</code></b><span>{safePreview(r.description)}</span>
      {r.matchKeywords.map((k, j) => <Badge key={j}><code>{safePreview(k)}</code></Badge>)}</div></li>)}</Stream>
    <Stream title="当前占用留言" empty="没有资源被占用。">{b.activeNotices.map(n => <li key={n.resource}><div className="spread"><div className="tags"><b><code>{safePreview(n.resource)}</code></b><Badge tone={n.executed ? 'good' : 'amber'}>{n.executed ? '已执行' : '尚未执行'}</Badge></div><small>{time(n.postedAt, true)}</small></div>
      <div>{safePreview(n.holderRole)} · <code>{safePreview(n.holderAgent)}</code></div><code>{safePreview(n.commandSummary)}</code></li>)}</Stream>
    <Stream title="排队队列与到号通知" empty="没有排队或待认领的资源。">{queueKeys.map(resource => {
      const turn = b.pendingTurns[resource], queue = b.queues[resource] ?? [];
      return <li key={resource}><b><code>{safePreview(resource)}</code></b>
        {turn && <div className="tags"><Badge tone="amber">[到号待认领]</Badge><code>{safePreview(turn.agentId)}</code>{safePreview(turn.roleName)}<small>{time(turn.notifiedAt, true)}</small></div>}
        {!!queue.length && <ol aria-label={`${safePreview(resource)} FIFO 队列`}>{queue.map((w, i) => <li key={i}><code>{safePreview(w.agentId)}</code> · {safePreview(w.roleName)} <small>{time(w.enqueuedAt, true)}</small><div className="harness-muted"><code>{safePreview(w.commandSummary)}</code></div></li>)}</ol>}
      </li>;
    })}</Stream>
    <Stream title="最近事件流" empty="还没有留言板事件。">{b.recentEvents.slice().reverse().map((e, i) => <li key={`${e.id}:${i}`}><div className="tags"><Badge>{safePreview(e.type)}</Badge><code>{safePreview(e.resource)}</code><b>{safePreview(e.agentId)}</b><small>{time(e.createdAt, true)}</small></div>
      {e.detail && <span>{safePreview(e.detail)}</span>}</li>)}</Stream>
  </>;
}
function Bus({ peers, messages }: Pick<HarnessBusSnapshot, 'peers' | 'messages'>) {
  return <><section className="harness-stream"><h3>活跃同事名单 <Badge>{peers.length}</Badge></h3>
    {peers.length ? <Table heads={['同事 / 职能', '运行器 / 工作区', '模式', '状态']}>{peers.map(p => <tr key={p.agentId}><td><b>{safePreview(p.roleName)}</b><code className="subagent-path">{safePreview(p.agentId)}</code></td>
      <td><code>{p.harnessType}</code><code className="subagent-path">{safePreview(p.workspace) || '调用方工作区'}</code></td><td>{p.mode === 'edit' ? '读写' : '只读'}</td>
      <td><Badge dot tone={p.status === 'failed' ? 'bad' : p.status === 'running' ? 'blue' : 'muted'}>{peerState[p.status]}</Badge></td></tr>)}</Table> : <p className="harness-muted">当前团队暂无同事在线。</p>}
  </section>
    <Stream title="消息记录" empty="暂无点对点消息。">{messages.slice().reverse().map((m, i) => <li key={`${m.id}:${i}`}><div className="spread"><div className="tags"><Badge tone={m.kind === 'blocker' ? 'amber' : 'blue'}>{kindNames[m.kind]}</Badge><code>{safePreview(m.fromAgent)} → {safePreview(m.toAgent)}</code></div><small>{time(m.createdAt, true)}</small></div>
      <b>{safePreview(m.subject)}</b><p className="harness-prose">{safePreview(m.body)}</p></li>)}</Stream>
  </>;
}
function Rounds({ log }: { log: HarnessWorklogResponse }) {
  return <div className="harness-rounds" aria-label={`${log.agentId} 的实现记录`}>
    <small>{log.agentId} · 最近 {log.entries.length} / 共 {log.totalRounds} 轮</small>
    <ol className="harness-records">{log.entries.map(e => <li key={e.roundNumber}><div className="spread"><div className="tags"><b>第 {e.roundNumber} 轮</b><Badge>{safePreview(e.status)}</Badge></div><small>{time(e.createdAt, true)}</small></div>
      <h4>{safePreview(e.taskSummary)}</h4><p className="harness-prose">{safePreview(e.howImplemented)}</p>
      <dl className="harness-round-detail"><dt>变更文件</dt><dd>{e.filesChanged.length ? e.filesChanged.map((f, i) => <code key={i}>{safePreview(f)}</code>) : '无'}</dd>
        <dt>运行命令</dt><dd>{e.commandsRun.length ? e.commandsRun.map((c, i) => <div key={i} className="tags"><code>{safePreview(c.command)}</code><Badge tone={c.exitCode === 0 ? 'good' : c.exitCode === null ? 'muted' : 'amber'}>退出码 {c.exitCode ?? '未知'}</Badge></div>) : '无'}</dd></dl>
    </li>)}</ol>
  </div>;
}
export default function HarnessBoardBusPanel() {
  const [teamId, setTeam] = useState('default'), [tab, setTab] = useState<typeof tabs[number][0]>('board'), [agent, setAgent] = useState('');
  const { confirm, notify } = useFeedback(), { pending, run } = useAction();
  const mounted = useRef(true); useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  const bus = useResource(teamId, s => api.harnessBus({ teamId }, s)), data = bus.data;
  // The overview contains only agent summaries. No log request until a user picks one specific agent.
  const agentId = tab === 'worklogs' && data?.worklogAgents.some(a => a.agentId === agent) ? agent : '';
  const logs = useResource(agentId ? `${teamId}:${agentId}` : null, s => api.harnessWorklogs({ teamId, agentId, limit: 15 }, s));
  usePoll(() => { if (!bus.loading) bus.reload(); }, 10000, !pending);
  const refresh = () => { bus.reload(); if (agentId) logs.reload(); };
  const teams = [...new Set(['default', teamId, ...(data?.teams ?? [])])];
  function clear() { void run('clear', async () => {
    if (!await confirm('清空当前团队数据？', `将清空 ${teamId} 的消息、空闲名单、冲突留言板及所有轮次记录。其他团队不受影响。此操作不可撤销。`, '确认清空') || !mounted.current) return;
    try { await api.clearHarnessBus({ teamId }); if (!mounted.current) return; setAgent(''); bus.reload(); notify('当前团队数据已清空', teamId); }
    catch { if (mounted.current) notify('未能清空团队数据', '请检查 Python、团队文件或运行中的任务，再重试。', true); }
  }); }
  return <section className="harness-panel subagent-panel harness-monitor" aria-label="实时协作监控">
    <Section title="实时协作监控" actions={<><Btn kind="ghost" icon={RefreshCw} disabled={!!pending || bus.loading} onClick={refresh}>刷新</Btn>
      <Btn kind="ghost" icon={Trash2} className="danger-hover" disabled={!!pending || !data} onClick={clear}>清空当前团队数据</Btn></>} />
    <div className="harness-monitor-bar"><Field label="团队"><select value={teamId} disabled={!!pending} onChange={e => { setAgent(''); setTeam(e.target.value); }}>{teams.map(id => <option key={id}>{id}</option>)}</select></Field>
      {data && <small>最近刷新 {time(data.updatedAt)}</small>}</div>
    <Choices tabs label="协作监控视图" items={tabs} value={tab} change={v => { if (v !== tab) setAgent(''); setTab(v); }} />
    {bus.error && <Notice retry={bus.reload}>无法刷新当前团队数据。{data && '当前显示上次读取的结果。'}</Notice>}
    {!data && !bus.error && <Skeleton />}
    {data && <div role="tabpanel" aria-label={tabs.find(([k]) => k === tab)?.[1]} className="harness-tab-content">
      {tab === 'board' ? <Board board={data.board} /> : tab === 'bus' ? <Bus peers={data.peers} messages={data.messages} /> : <>
        <Notice>按需单代理查阅：一次仅加载所选单个子代理的每轮实现记录，避免上下文膨胀。</Notice>
        {data.worklogAgents.length ? <Field label="查阅代理"><select value={agentId} onChange={e => setAgent(e.target.value)}>
          <option value="">选择一位职能代理</option>{data.worklogAgents.map(a => <option key={a.agentId} value={a.agentId}>{a.agentId} · {safePreview(a.roleName)} · {a.roundsCount} 轮</option>)}</select></Field> : <p className="harness-muted">当前团队暂无轮次记录。</p>}
        {logs.error && <Notice retry={logs.reload}>无法读取所选代理的实现记录。</Notice>}
        {agentId && logs.loading && !logs.data && <Skeleton />}
        {agentId && logs.data?.agentId === agentId && logs.data.teamId === teamId && <Rounds log={logs.data} />}
      </>}
    </div>}
  </section>;
}
