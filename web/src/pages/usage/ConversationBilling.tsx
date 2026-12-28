import { useState } from 'react';
import { RefreshCw } from 'lucide-react';
import type { ProxyBilling } from '@shared/types';
import { tierLabel } from '@shared/proxyInsights';
import { Badge, Btn, IconBtn, Metric, Notice, Section, Skeleton, Table } from '../../components/ui';
import { num, time } from '../../lib/display';
import type { Resource } from '../../lib/resource';
import { amount, type localBilling } from './localProxyStats';

interface Props {
  data: ReturnType<typeof localBilling>;
  bills: Resource<ProxyBilling>;
  select: (tag: string) => void;
  loggedIn: boolean;
}

export default function ConversationBilling({ data, bills, select, loggedIn }: Props) {
  const [count, setCount] = useState(6);
  if (!loggedIn) return <small>本地统计无需登录。登录 PhuketAI 后可核对网站实扣，不能按缓存命中率推算省下的金额。</small>;
  return <section className="stack">
    <Section title="会话实扣" count={data.groups.length} actions={<>
      {bills.data?.partial && <Badge tone="amber">部分账单</Badge>}
      {bills.data && <span className="muted">{time(bills.data.checkedAt, true)} 核对</span>}
      <IconBtn label="重新核对账单" icon={RefreshCw} disabled={bills.loading} onClick={bills.reload} />
    </>} />
    {bills.error && <Notice retry={bills.reload}>{bills.error}{bills.data && ' 以下保留上次核对结果。'}</Notice>}
    {bills.loading && !bills.data && <Skeleton />}
    {bills.data && <>
      <div className="metrics strip billing-summary">
        <Metric label="已核实扣费（点）" value={amount(data.actual)} detail={'唯一匹配 ' + num(data.matched) + ' 笔'} />
        <Metric label="缓存读取费" value={amount(data.read)} detail={data.read == null ? '分项不全或未上报' : '已含在实扣内'} />
        <Metric label="缓存写入费" value={amount(data.write)} detail={data.write == null ? '分项不全或未上报' : '已含在实扣内'} />
        <Metric label="待核对" value={num(data.pending)} detail={data.ambiguous ? '其中 ' + num(data.ambiguous) + ' 笔有歧义' : '未计入实扣'} />
      </div>
      {bills.data.partial && <Notice>网站仅返回部分账单。已核实金额不是全部消费，未查到的费用不按零计。</Notice>}
      {!!data.other && <small>已核实金额中有 {data.other} 笔来自失败、未完成或取消的请求，共 {amount(data.otherCost)} 点。这些请求不参与缓存命中率。</small>}
      <small>按当前筛选，仅计网站唯一匹配的实扣。缓存读写费已包含在内，不另加；任一笔缺分项则不合计分项。— 不代表免费，命中率不能换算为省下的金额。</small>
      {data.groups.length ? <Table heads={['会话 · 最近请求', '匹配 / 可核对', '实扣（点）', '缓存读费', '缓存写费', '网站计费档位']}>
        {data.groups.slice(0, count).map(g => <tr key={g.tag}>
          <td>{g.tag ? <Btn kind="ghost" title="筛选此会话" onClick={() => select(g.tag)}>{g.tag.slice(0, 12)}</Btn> : '未归属合计（非单一会话）'}
            <small>{time(g.time, true)}</small></td>
          <td><Badge tone={g.pending ? 'amber' : 'good'}>{g.matched} / {g.matched + g.pending}</Badge></td>
          <td className="mono">{amount(g.actual)}</td><td>{amount(g.read)}</td><td>{amount(g.write)}</td>
          <td>{[...new Set([...g.tiers].map(tierLabel))].join(' / ') || '—'}</td>
        </tr>)}
      </Table> : <small>此范围没有可核对的 PhuketAI 账单。</small>}
      {data.groups.length > count && <Btn onClick={() => setCount(n => n + 20)}>再显示 20 组</Btn>}
    </>}
  </section>;
}
