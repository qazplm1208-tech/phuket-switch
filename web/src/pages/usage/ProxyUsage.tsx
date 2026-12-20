import { useState } from 'react';
import { ArrowRight, RefreshCw } from 'lucide-react';
import type { ProxyBilling, ProxyRequestLog } from '@shared/types';
import { counted, success as successful, tierLabel, tierTrace, outcomeName } from '@shared/proxyInsights';
import type { Resource } from '../../lib/resource';
import ConversationBilling, { amount } from './ConversationBilling';
import { api } from '../../api/client';
import { Badge, Btn, Empty, IconBtn, Metric, Notice, Section, Skeleton, Table } from '../../components/ui';
import { appName, ms, num, pct, time } from '../../lib/display';
import { useResource } from '../../lib/resource';
import { useStudio } from '../../lib/studio';

const limit = 1000;
const modelOf = (l: ProxyRequestLog) => l.effectiveModel || l.model || '—';
const clientOf = (l: ProxyRequestLog) => appName[l.appType];
const totalOf = (l: ProxyRequestLog) => l.totalTokens ?? (l.inputTokens != null && l.outputTokens != null ? l.inputTokens + l.outputTokens : null);
type Reading = number | undefined | null;
function sum(values: Reading[]) {
  return values.reduce<number | null>((n, v) => v == null ? n : (n ?? 0) + v, null);
}
function mean(values: Reading[]) {
  const reported = values.filter((v): v is number => v != null);
  return reported.length ? reported.reduce((n, v) => n + v, 0) / reported.length : null;
}
function summarize(rows: ProxyRequestLog[]) {
  return {
    successes: rows.filter(successful).length, latency: mean(rows.map(l => l.latencyMs)),
    input: sum(rows.map(l => l.inputTokens)), cached: sum(rows.map(l => l.cachedTokens)),
    output: sum(rows.map(l => l.outputTokens)), total: sum(rows.map(totalOf)),
  };
}
function ProxyReport({ rows: history,bills,loggedIn }: { rows: ProxyRequestLog[]; bills:Resource<ProxyBilling>; loggedIn:boolean }) {
  const charges = new Map(bills.data?.items.map(v=>[v.logId,v]));
  const [tag, setTag] = useState(''), [provider, setProvider] = useState(''), [model, setModel] = useState(''), [wire, setWire] = useState('');
  const rows = history.filter(l => l.inference !== false && (!tag || tag === l.conversationTag) && (!provider || l.providerId === provider)
    && (!model || modelOf(l) === model) && (!wire || l.upstreamTransport === wire));
  const chart = rows.filter(l => l.cacheHitRatePct != null && successful(l)).slice(0,20).reverse();
  const last = chart.slice(-3);
  const cold = tag && last.length === 3 && last.every(l => (l.inputTokens ?? 0) >= 50000 && l.cacheHitRatePct! < 10);
  const providers = new Map(history.filter(l => l.providerId).map(l => [l.providerId!, l.providerName ?? '未命名供应商']));
  const tags = new Map<string, string>();
  for (const l of history) if (l.conversationTag && !tags.has(l.conversationTag)) tags.set(l.conversationTag, time(l.createdAt, true));

  const evaluated = rows.filter(counted);
  const all = summarize(evaluated), ttft = mean(evaluated.filter(successful).map(l => l.firstTokenMs));
  // Cache reads are a subset of input. Only paired counters belong in either side of the ratio.
  let cacheInput = 0, cacheReads = 0, cacheReports = 0;
  const groups = new Map<string, ProxyRequestLog[]>(), clients = new Map<string, number>();
  for (const l of evaluated) {
    const client = clientOf(l);
    clients.set(client, (clients.get(client) ?? 0) + 1);
    if (successful(l) && l.cachedTokens != null && l.inputTokens != null && l.inputTokens > 0 && l.inputTokens >= l.cachedTokens) {
      cacheInput += l.inputTokens; cacheReads += Math.min(l.cachedTokens, l.inputTokens); cacheReports++;
    }
    const id = JSON.stringify([modelOf(l), clientOf(l)]);
    const group = groups.get(id);
    if (group) group.push(l);
    else groups.set(id, [l]);
  }
  const recent = rows.slice(0, 50);
  return (
    <>
      <div className="cache-filters">
        <select aria-label="按会话筛选" value={tag} onChange={e => setTag(e.target.value)}>
          <option value="">全部会话</option>
          {[...tags].map(([key, when]) => <option key={key} value={key}>{when} · {key.slice(0,8)}</option>)}
        </select>
        <select aria-label="按供应商筛选" value={provider} onChange={e => setProvider(e.target.value)}>
          <option value="">全部供应商</option>
          {[...providers].map(([id,name]) => <option key={id} value={id}>{name}</option>)}
        </select>
        <select aria-label="按模型筛选" value={model} onChange={e => setModel(e.target.value)}>
          <option value="">全部模型</option>
          {[...new Set(history.map(modelOf))].map(name => <option key={name} value={name}>{name}</option>)}
        </select>
        <select aria-label="按上游连接筛选" value={wire} onChange={e => setWire(e.target.value)}>
          <option value="">全部上游连接</option><option value="websocket">WebSocket</option><option value="http">HTTP</option>
        </select>
      </div>
      <ConversationBilling rows={rows} bills={bills} loggedIn={loggedIn} select={setTag}/>
      {chart.length > 0 && <section className="stack">
        <Section title="缓存命中趋势" count={chart.length}/>
        <div className="cache-trend">
          {chart.map(l => <button type="button" key={l.id} disabled={!l.conversationTag}
            title={`${time(l.createdAt, true)} · ${l.providerName ?? '未知'} · ${modelOf(l)} · ${l.upstreamTransport ?? '未记录'} · ${pct(l.cacheHitRatePct)}`}
            onClick={() => setTag(l.conversationTag ?? '')}>
            <span style={{height:`${Math.max(3, l.cacheHitRatePct!)}%`}}/>
          </button>)}
        </div>
        <small>从左至右为最近 20 次有缓存数据的成功请求，最近一次 {pct(chart.at(-1)?.cacheHitRatePct)}。点击柱形筛选会话。匿名会话标记在重启后重置。</small>
        {cold && <Notice>此会话最近 3 次输入均超过 5 万词元，缓存命中均低于 10%。建议检查切源、上下文压缩和前缀变化。</Notice>}
      </section>}
      <div className="metrics strip proxy-kpis">
        <Metric label="有效请求数" value={num(evaluated.length)} detail={'取消或未发送 ' + num(rows.length-evaluated.length) + ' 次'} />
        <Metric label="成功率" value={pct(evaluated.length ? 100 * all.successes / evaluated.length : null)} detail={`成功 ${num(all.successes)} 次`} />
        <Metric label="总 Token" value={num(all.total)} detail={`输入 ${num(all.input)} · 输出 ${num(all.output)}`} />
        <Metric label="缓存命中率" value={pct(cacheInput ? 100 * cacheReads / cacheInput : null)} detail={`已上报 ${num(cacheReports)} 次`} />
        <Metric label="平均延迟" value={ms(all.latency)} detail={`平均首字延迟 (TTFT) ${ms(ttft)}`} />
      </div>
      {clients.size > 0 && <section className="stack">
        <Section title="客户端请求分布" />
        <ul className="usage-distribution">{[...clients].sort((a, b) => b[1] - a[1]).map(([client, count]) => (
          <li key={client}><span>{client}</span><progress aria-label={`${client} 请求占比`} max={evaluated.length} value={count} />
            <code>{num(count)} 次 · {pct(100 * count / evaluated.length)}</code></li>
        ))}</ul>
      </section>}
      <section className="stack">
        <Section title="按模型与客户端汇总" count={groups.size} />
        {groups.size ? (
          <Table heads={['模型', '客户端', '请求数', '成功数', '输入 Token', '缓存 Token', '输出 Token', '总 Token', '平均耗时']}>
            {[...groups.entries()].sort(([, a], [, b]) => b.length - a.length).map(([id, group]) => {
              const g = summarize(group);
              return <tr key={id}>
                <td><code title={modelOf(group[0])}>{modelOf(group[0])}</code></td><td>{clientOf(group[0])}</td>
                <td>{num(group.length)}</td><td>{num(g.successes)}</td><td>{num(g.input)}</td><td>{num(g.cached)}</td>
                <td>{num(g.output)}</td><td>{num(g.total)}</td><td>{ms(g.latency)}</td>
              </tr>;
            })}
          </Table>
        ) : <Empty title="暂无代理模型用量" />}
      </section>
      <section className="stack">
        <Section title="最近代理请求" count={recent.length} />
        {recent.length ? (
          <Table heads={['时间', '客户端', '模型与档位', '状态', '实扣 / 计费档位', '输入 Token', '缓存 Token', '输出 Token', '总 Token', '耗时']}>
            {recent.map(l => <tr key={l.id}>
              <td className="mono">{time(l.createdAt, true)}</td><td>{clientOf(l)}<small>{l.conversationTag?.slice(0,8)}</small></td><td><code title={modelOf(l)}>{modelOf(l)}</code><small>{l.providerName} · {l.upstreamTransport ?? '未知'}</small>{(l.clientServiceTier || l.serviceTier) && <small>{tierTrace(l)}</small>}</td>
              <td><Badge tone={successful(l) ? 'good' : counted(l) ? 'bad' : 'amber'}>{l.statusCode}</Badge>{l.outcome && <small>{outcomeName[l.outcome]}</small>}</td>
              <td>{amount(charges.get(l.id)?.actualCost)}{charges.has(l.id) && <small>{tierLabel(charges.get(l.id)?.billedTier)}</small>}</td>
              <td>{num(l.inputTokens)}</td><td>{num(l.cachedTokens)}<small>{pct(l.cacheHitRatePct)}</small></td><td>{num(l.outputTokens)}</td><td>{num(totalOf(l))}</td><td>{ms(l.latencyMs)}</td>
            </tr>)}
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
      <p className="footnote">仅统计最近 {num(limit)} 条本地代理日志（共 {num(r.data?.total)} 条）。Token 明细与首字延迟仅含已上报值。</p>
      {r.error && <Notice retry={r.reload}>{r.error}</Notice>}
      {r.loading && !r.data && <Skeleton />}
      {r.data && <ProxyReport key={s.identity} rows={r.data.items} bills={bills} loggedIn={loggedIn} />}
    </>
  );
}
