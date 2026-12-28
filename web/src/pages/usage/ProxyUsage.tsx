import { useMemo, useState } from 'react';
import { ArrowRight, RefreshCw } from 'lucide-react';
import type { ProxyBilling, ProxyRequestLog } from '@shared/types';
import { tierLabel, tierTrace, outcomeName } from '@shared/proxyInsights';
import type { Resource } from '../../lib/resource';
import ConversationBilling from './ConversationBilling';
import { allFilters, amount, cachePair, cachePercent, conversation, counter, inScope, localBilling, modelOf,
  modelRequest, outcome, summarize, tokenCount, totalTokens, unassigned } from './localProxyStats';
import { api } from '../../api/client';
import { Badge, Btn, Empty, IconBtn, Metric, Notice, Section, Skeleton, Table } from '../../components/ui';
import { appName, ms, num, pct, time } from '../../lib/display';
import { useResource } from '../../lib/resource';
import { useStudio } from '../../lib/studio';

const limit = 1000;
const clientOf = (row: ProxyRequestLog) => appName[row.appType] || '未记录';

function ProxyReport({ rows: history, bills, loggedIn }: {
  rows: ProxyRequestLog[]; bills: Resource<ProxyBilling>; loggedIn: boolean;
}) {
  const [filter, setFilter] = useState(allFilters);
  const select = (tag: string) => setFilter({ ...filter, tag });
  const options = useMemo(() => {
    const providers = new Map<string, string>(), tags = new Map<string, string>(), models = new Set<string>();
    for (const row of history.filter(modelRequest)) {
      if (row.providerId && !providers.has(row.providerId)) providers.set(row.providerId, row.providerName || '未命名供应商');
      models.add(modelOf(row));
      const id = conversation(row) || unassigned;
      if (!tags.has(id)) tags.set(id, id === unassigned ? '未归属（含匿名）' : time(row.createdAt, true) + ' · ' + id.slice(0, 12));
    }
    return { providers, tags, models };
  }, [history]);
  const rows = useMemo(() => history.filter(l => inScope(l, filter)), [history, filter]);
  const all = useMemo(() => summarize(rows), [rows]);
  const billing = useMemo(() => localBilling(rows, bills.data), [rows, bills.data]);
  const { latest, trend } = all;
  const last = trend.slice(-3);
  const cold = filter.tag && filter.tag !== unassigned && last.length === 3
    && last.every(p => p.input >= 50000 && p.read * 10 < p.input);
  const groups = new Map<string, ProxyRequestLog[]>(), clients = new Map<string, number>();
  for (const row of rows) {
    const state = outcome(row);
    if (state === 'cancelled' || state === 'not_sent') continue;
    const client = clientOf(row);
    clients.set(client, (clients.get(client) ?? 0) + 1);
    const id = JSON.stringify([modelOf(row), client]);
    const group = groups.get(id);
    if (group) group.push(row);
    else groups.set(id, [row]);
  }
  const recent = rows.slice(0, 50);
  return (
    <>
      <div className="metrics strip local-cache-summary" role="group" aria-label="所选范围缓存概览">
        <Metric label="所选范围加权命中率" value={all.weighted}
          detail={all.coverage ? '读取 ' + tokenCount(all.pairedRead) + ' / 输入 ' + tokenCount(all.pairedInput) : '没有有效配对'} />
        <Metric label="有效配对 / 成功请求" value={num(all.coverage) + ' / ' + num(all.successes)}
          detail={all.successes ? num(all.successes - all.coverage) + ' 次缺项或无效' : '没有成功请求'} />
        <Metric label="最新有效命中率" value={all.latestRate}
          detail={latest ? time(latest.row.createdAt, true) : '没有有效上报'} />
      </div>
      <p className="footnote">加权 = 配对读取合计 ÷ 配对输入合计。最新有效上报不一定是最近一次请求；— 表示缺失或无效，不是 0%。</p>
      <div className="cache-filters">
        <select aria-label="按会话筛选" value={filter.tag} onChange={e => select(e.target.value)}>
          <option value="">全部会话</option>
          {filter.tag && !options.tags.has(filter.tag) && <option value={filter.tag}>原会话已不在范围内</option>}
          {[...options.tags].map(([id, label]) => <option key={id} value={id}>{label}</option>)}
        </select>
        <select aria-label="按供应商筛选" value={filter.provider} onChange={e => setFilter({ ...filter, provider: e.target.value })}>
          <option value="">全部供应商</option>
          {filter.provider && !options.providers.has(filter.provider) && <option value={filter.provider}>原供应商已不在范围内</option>}
          {[...options.providers].map(([id, name]) => <option key={id} value={id}>{name}</option>)}
        </select>
        <select aria-label="按模型筛选" value={filter.model} onChange={e => setFilter({ ...filter, model: e.target.value })}>
          <option value="">全部模型</option>
          {filter.model && !options.models.has(filter.model) && <option value={filter.model}>原模型已不在范围内</option>}
          {[...options.models].map(name => <option key={name} value={name}>{name}</option>)}
        </select>
        <select aria-label="按上游连接筛选" value={filter.wire} onChange={e => setFilter({ ...filter, wire: e.target.value })}>
          <option value="">全部上游连接</option><option value="websocket">WebSocket</option><option value="http">HTTP</option>
        </select>
      </div>
      {Object.values(filter).some(Boolean) && <div className="actions">
        <Btn kind="ghost" onClick={() => setFilter(allFilters)}>清除筛选</Btn>
        <small>符合条件 {num(rows.length)} 条推理记录</small>
      </div>}
      <ConversationBilling data={billing} bills={bills} loggedIn={loggedIn} select={select} />
      {!!trend.length && <section className="stack">
        <Section title="缓存命中趋势" count={trend.length} />
        <div className="cache-trend">
          {trend.map(({ row, input, read }) => {
            const tag = conversation(row), rate = cachePercent(read, input);
            const label = [time(row.createdAt, true), row.providerName || '未知供应商', modelOf(row),
              row.upstreamTransport ?? '未记录', rate, '读取 ' + num(read) + ' / 输入 ' + num(input),
              tag ? '筛选会话 ' + tag.slice(0, 12) : '未归属，不能按会话筛选'].join(' · ');
            return <button type="button" key={row.id} disabled={!tag} aria-label={label} title={label}
              onClick={() => { if (tag) select(tag); }}>
              <span style={{ height: read ? 100 * read / input + '%' : '1px' }} />
            </button>;
          })}
        </div>
        <small>从左到右为最近 {trend.length} 个有效配对，右端最新。加权值使用所选范围的全部有效配对。点柱形可筛选有标记的会话。</small>
        {cold && <Notice>此会话最近 3 个有效配对的输入均不少于 5 万词元，命中率均低于 10%。可检查切源、上下文压缩和前缀变化。</Notice>}
      </section>}
      <div className="metrics strip proxy-kpis">
        <Metric label="有效请求数" value={num(all.requests)} detail={'已取消 ' + num(all.cancelled) + ' · 未发送 ' + num(all.unsent)} />
        <Metric label="成功率" value={pct(all.requests ? 100 * all.successes / all.requests : null)}
          detail={'成功 ' + num(all.successes) + ' · 失败或未完成 ' + num(all.failed)} />
        <Metric label="成功请求总 Token" value={tokenCount(all.total)}
          detail={'输入 ' + tokenCount(all.input) + ' · 输出 ' + tokenCount(all.output)} />
        <Metric label="有效请求平均延迟" value={ms(all.latency)} detail={'成功请求平均首字 ' + ms(all.firstToken)} />
      </div>
      <small>成功请求的 Token 仅合计已上报值。缓存读取属于输入，不能重复相加。取消和未发送不参与成功率；文件等非推理操作不计入统计，匿名记录不按共享缓存键归为同一会话。</small>
      {clients.size > 0 && <section className="stack">
        <Section title="客户端请求分布" />
        <ul className="usage-distribution">{[...clients].sort((a, b) => b[1] - a[1]).map(([client, count]) => (
          <li key={client}><span>{client}</span><progress aria-label={client + ' 请求占比'} max={all.requests} value={count} />
            <code>{num(count)} 次 · {pct(100 * count / all.requests)}</code></li>
        ))}</ul>
      </section>}
      <section className="stack">
        <Section title="按模型与客户端汇总" count={groups.size} />
        {groups.size ? (
          <Table heads={['模型', '客户端', '请求数', '成功数', '成功输入', '配对读取', '成功输出', '总 Token', '加权命中率', '平均耗时']}>
            {[...groups.entries()].sort(([, a], [, b]) => b.length - a.length).map(([id, group]) => {
              const g = summarize(group);
              return <tr key={id}>
                <td><code title={modelOf(group[0])}>{modelOf(group[0])}</code></td><td>{clientOf(group[0])}</td>
                <td>{num(group.length)}</td><td>{num(g.successes)}</td><td>{tokenCount(g.input)}</td><td>{g.coverage ? tokenCount(g.pairedRead) : '—'}</td>
                <td>{tokenCount(g.output)}</td><td>{tokenCount(g.total)}</td><td>{g.weighted}</td><td>{ms(g.latency)}</td>
              </tr>;
            })}
          </Table>
        ) : <Empty title="暂无代理模型用量" />}
      </section>
      <section className="stack">
        <Section title="最近代理请求" count={recent.length} />
        {recent.length ? (
          <Table heads={['时间', '客户端', '模型与档位', '状态', '实扣 / 计费档位', '输入 Token', '配对读取', '输出 Token', '总 Token', '耗时']}>
            {recent.map((l, i) => {
              const state = outcome(l), pair = cachePair(l), charge = billing.charges.get(l.id);
              return <tr key={l.id + ':' + i}>
                <td className="mono">{time(l.createdAt, true)}</td><td>{clientOf(l)}<small>{conversation(l).slice(0, 12) || '未归属'}</small></td>
                <td><code title={modelOf(l)}>{modelOf(l)}</code><small>{l.providerName} · {l.upstreamTransport ?? '未知'}</small>
                  {state !== 'not_sent' && (l.clientServiceTier || l.serviceTier) && <small>{tierTrace(l)}</small>}</td>
                <td><Badge tone={state === 'completed' ? 'good' : ['not_sent', 'cancelled'].includes(state) ? 'amber' : 'bad'}>{num(counter(l.statusCode))}</Badge>
                  <small>{state === 'not_sent' ? '未发送' : outcomeName[state]}</small></td>
                <td>{typeof charge === 'object' ? <>{amount(charge.actual)}<small>{tierLabel(charge.tier)}</small></> :
                  charge === 'ambiguous' ? '有歧义' : charge === 'pending' ? '待核对' : '—'}</td>
                <td>{num(counter(l.inputTokens))}</td><td>{pair ? <>{num(pair.read)}<small>{cachePercent(pair.read, pair.input)}</small></> : '—'}</td>
                <td>{num(counter(l.outputTokens))}</td><td>{num(totalTokens(l))}</td><td>{ms(counter(l.latencyMs))}</td>
              </tr>;
            })}
          </Table>
        ) : <Empty title="暂无本地代理请求" />}
      </section>
    </>
  );
}
export default function ProxyUsage() {
  const s = useStudio();
  const r = useResource('usage:proxy', signal => api.logs({ limit }, signal));
  const loggedIn = !!s.session?.authenticated;
  const bills = useResource(loggedIn ? 'billing:' + s.identity : null, api.billing);
  return (
    <>
      <Section title="代理用量" actions={<>
        <Btn kind="ghost" icon={ArrowRight} onClick={() => s.navigate('/proxy')}>前往本地代理</Btn>
        <IconBtn label="刷新代理用量" icon={RefreshCw} disabled={r.loading} onClick={()=>{r.reload(); bills.reload();}} />
      </>} />
      {r.data && <small>取自最近 {num(r.data.items.length)} 条本机日志（上限 {num(limit)} 条）。</small>}
      {r.error && <Notice retry={r.reload}>{r.error}{r.data && ' 以下为上次读取的记录。'}</Notice>}
      {r.loading && !r.data && <Skeleton />}
      {r.data && <ProxyReport key={s.identity} rows={r.data.items} bills={bills} loggedIn={loggedIn} />}
    </>
  );
}
