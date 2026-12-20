import { useState } from 'react';
import { RefreshCw } from 'lucide-react';
import type { ProxyBilling, ProxyRequestLog } from '@shared/types';
import { conversationCosts } from '@shared/proxyInsights';
import { Badge, Btn, IconBtn, Metric, Notice, Section, Skeleton, Table } from '../../components/ui';
import { num, time } from '../../lib/display';
import type { Resource } from '../../lib/resource';

const costFormat = new Intl.NumberFormat('zh-CN',{minimumFractionDigits:2, maximumFractionDigits:8});
export const amount = (v?: number | null) => v == null ? '—' : costFormat.format(v);
interface Props {
  rows: ProxyRequestLog[];
  bills: Resource<ProxyBilling>;
  select: (tag:string)=>void;
  loggedIn: boolean;
}
export default function ConversationBilling({rows,bills,select,loggedIn}: Props) {
  const [count,setCount] = useState(6);
  const data = bills.data && conversationCosts(rows,bills.data);
  if (!loggedIn) return <small>登录 PhuketAI 后，打开此页即可按会话核对网站实际扣费。本地记录无需登录。</small>;
  return <section className="stack">
    <Section title="会话实扣" count={data?.groups.length} actions={<>
      {bills.data && <span className="muted">{time(bills.data.checkedAt,true)} 核对</span>}
      <IconBtn label="重新核对账单" icon={RefreshCw} disabled={bills.loading} onClick={bills.reload}/>
    </>}/>
    {bills.error && <Notice retry={bills.reload}>{bills.error}</Notice>}
    {bills.loading && !bills.data && <Skeleton/>}
    {data && <>
      <div className="metrics strip billing-summary">
        <Metric label="已核实消费 · credits" value={amount(data.actual)} detail={'已匹配 ' + num(data.matched) + ' 笔'}/>
        <Metric label="缓存读取费" value={amount(data.read)} detail="已含在实扣内"/>
        <Metric label="缓存写入费" value={amount(data.write)} detail="已含在实扣内"/>
        <Metric label="待核对" value={num(data.pending)} detail={data.uncertain ? '其中 ' + num(data.uncertain) + ' 笔有歧义' : '未计入实扣'}/>
      </div>
      {bills.data?.partial && <Notice>网站账单仅取得部分记录，已核实消费只包含可确认的部分。</Notice>}
      {!!data.groups.length && <Table heads={['会话 · 最近请求','已匹配 / 可核对','实扣','缓存读费','缓存写费','计费档位']}>
        {data.groups.slice(0,count).map(g=><tr key={g.tag || 'ungrouped'}>
          <td>{g.tag ? <Btn kind="ghost" title="筛选此会话" onClick={()=>select(g.tag)}>{g.tag.slice(0,8)}</Btn> : '无会话标记（合计）'}
            <small>{time(g.time,true)}</small></td>
          <td><Badge tone={g.matched === g.count ? 'good' : 'amber'}>{g.matched} / {g.count}</Badge></td>
          <td className="mono">{amount(g.actual)}</td><td className="mono">{amount(g.read)}</td>
          <td className="mono">{amount(g.write)}</td><td>{g.tiers}</td>
        </tr>)}
      </Table>}
      {data.groups.length > count && <Btn onClick={()=>setCount(n=>n+20)}>再显示 20 个会话</Btn>}
      <small>按当前筛选汇总。只核对有完整用量的 PhuketAI 请求，按分组、模型、时间和词元数唯一匹配网站账单。待核对不计入实扣。计费档位以网站为准，缺少明细显示“—”或“未知”。</small>
    </>}
  </section>;
}
