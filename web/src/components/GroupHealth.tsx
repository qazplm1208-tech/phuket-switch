import { RefreshCw } from 'lucide-react';
import { groupHealth } from '@shared/proxyInsights';
import { api } from '../api/client';
import { ms, num, pct } from '../lib/display';
import { usePoll, useResource } from '../lib/resource';
import { Badge, Empty, IconBtn, Notice, Section, Skeleton, Table } from './ui';

export default function GroupHealth() {
  const logs = useResource('monitor:health',signal=>api.logs({limit:1000},signal));
  usePoll(logs.reload,60000,!logs.loading);
  const groups = groupHealth(logs.data?.items ?? []);
  return <section className="stack">
    <Section title="本机分组健康度" count={groups.length} actions={
      <IconBtn icon={RefreshCw} label="刷新本机分组健康度" onClick={logs.reload} disabled={logs.loading}/>
    }/>
    {logs.error && <Notice retry={logs.reload}>{logs.error}</Notice>}
    {logs.loading && !logs.data ? <Skeleton/> : groups.length ?
      <Table heads={['分组 / 供应商','成功率','首字中位数','断流率','缓存读取率','取消 / 拦截']}>
        {groups.map(v=><tr key={v.key}>
          <td><b>{v.name}</b>{!v.grouped && <small>按供应商统计</small>}</td>
          <td><Badge tone={v.successPct == null ? 'muted' : v.successPct === 100 ? 'good' : 'amber'}>{pct(v.successPct)}</Badge>
            <small>{num(v.completed)} / {num(v.count)} 次</small></td>
          <td>{ms(v.firstToken)}<small>{num(v.firstTokenCount)} 次上报</small></td>
          <td>{pct(v.interruptionPct)}<small>{num(v.interrupted)} / {num(v.streams)} 次流式</small></td>
          <td>{pct(v.cachePct)}</td><td>{num(v.cancelled)} / {num(v.duplicates)}</td>
        </tr>)}
      </Table> : !logs.error && <Empty title="尚无本地代理记录"/>}
    <small>最近 1,000 条本地记录，按最终上游归组。取消和重复拦截不计入成功率。断流率只统计可识别的流式请求，首字和缓存只统计成功请求中有上报的数据。缓存按输入词元加权。</small>
  </section>;
}
