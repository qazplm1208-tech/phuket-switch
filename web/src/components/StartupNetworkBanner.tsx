import { useState } from 'react';
import { Activity, ChevronDown, Copy, Globe, RefreshCw, Route, Wifi } from 'lucide-react';
import { comparisonRows, directResolvers, directSummary, routeLabel } from '@shared/directDns';
import type { DirectPathStatus, NetworkMeasurement, ServiceRouteMode, StartupNetworkProbeOutcome } from '@shared/types';
import { ms, time } from '../lib/display';
import { copyText, useAction, useFeedback } from '../lib/feedback';
import { useStudio } from '../lib/studio';
import { Badge, Btn, Toggle } from './ui';

const modes = { inherit:'沿用原设置', direct:'仅直连路径', proxy:'仅已有代理', auto:'自动择优' } as const;
const paths = {inherit:'原设置', direct:'直连路径', proxy:'已有代理', blocked:'已阻止切线'};

function brief(sample?: NetworkMeasurement) {
  if (!sample) return '未测';
  if (!sample.ok) return sample.error ?? '不可达';
  return ms(sample.latencyMs);
}

function PathCard({ item, proxy }: {item?: StartupNetworkProbeOutcome | null; proxy?: boolean}) {
  const Icon = proxy ? Globe : Wifi;
  const skipped = !item || item.skipped;
  const state = !item ? '待检测' : item.skipped ? '未测' : item.ok ? (item.statusCode === 401 ? '可达 · 需鉴权' : '可达') : '异常';
  const repeated = item?.api?.[1];
  return (
    <div className="net-path">
      <div className="net-row">
        <Icon size={15} />
        <b>{proxy ? '已有代理' : '直连路径'}</b>
        <Badge dot tone={skipped ? 'muted' : item.ok ? 'good' : 'bad'}>{state}</Badge>
      </div>
      <small>{skipped ? item?.error || '等待检测' : item.label}</small>
      <div className="net-times">
        <div><small>API 初次</small><strong>{brief(item?.api?.[0])}</strong></div>
        <div><small>{repeated?.reused ? 'API 复用' : 'API 再次'}</small><strong>{brief(repeated)}</strong></div>
        <div><small>首页</small><strong>{brief(item?.website)}</strong></div>
      </div>
    </div>
  );
}

function DnsSelection({info}:{info:DirectPathStatus}) {
  if (!info.resolvers.length) return <small>{directSummary(info)}</small>;
  return <details className="net-report dns-selection">
    <summary><span>{directSummary(info)}</span><span>DNS 对比 <ChevronDown size={14} aria-hidden="true"/></span></summary>
    <div className="dns-scroll"><table aria-label={routeLabel(info)+' DNS 对比'}>
      <thead><tr><th>解析器</th><th>解析耗时</th><th>最快可用入口</th><th>API 响应</th><th>合计</th><th>到入口跳数</th></tr></thead>
      <tbody>{comparisonRows(info).map((row,i)=><tr key={row.label} className={row.selected?'dns-selected':''}>
        <td title={directResolvers[info.resolvers[i].resolver]?.address}>{row.label} {row.selected && <Badge tone="good">已选</Badge>}</td>
        <td>{row.dns}</td><td>{row.entry}</td><td>{row.latency}</td><td>{ms(row.total)}</td><td>{row.hops}</td>
      </tr>)}</tbody>
    </table></div>
    <small>按解析与首次响应的合计耗时选择。相同入口共用测量结果。
      {info.route==='system'?'跳数只作参考，目标未回复时显示未知。':info.route==='physical'?
        '按所选网卡源地址检测。≤ 表示只能确认上限，目标未回复时显示未知。':'代理内部的跳数无法从本机确认。'}
      {info.expiresAt && ' 缓存至 '+time(info.expiresAt)+'，切换网络或连接失败后重新选择。'}
    </small>
  </details>;
}

export default function StartupNetworkBanner() {
  const s = useStudio();
  const { notify, confirm } = useFeedback();
  const { pending, run } = useAction();
  const [draft, setDraft] = useState<ServiceRouteMode | null>(null);
  const result = s.startupNetwork;
  const routing = result?.routing;
  const busy = !!pending || s.startupNetworkRunning || result?.status === 'running';
  const cfg = routing?.config;
  const choice = draft ?? cfg?.mode ?? 'inherit';
  const needsProxy = choice === 'proxy' || choice === 'auto';
  const blocked = (needsProxy && !routing?.proxyId) || (routing?.proxyRequired && (choice === 'auto' || choice === 'direct'));
  const changed = choice !== cfg?.mode || (needsProxy && cfg?.proxyId !== routing?.proxyId);
  const ready = result?.status === 'completed';
  const selectRoute = (mode: ServiceRouteMode) => void run('route', async () => {
    const proxy = mode === 'auto' || mode === 'proxy';
    const direct = mode === 'auto' || mode === 'direct';
    if (mode !== 'inherit') {
      const lines = [direct && routing?.directLabel, proxy && routing?.proxyLabel].filter(Boolean);
      const detail = [`仅影响 Phuket Switch 发往 ${result?.targetUrl} 的新请求。`,
        '允许出口：' + lines.join('、') + '。',
        mode === 'auto' ? '两条线路均被允许。仅当速度明显改善或当前出口不可用时切换。' :
          '出口不可用时不会擅自改走另一条线路。',
        '其他软件、系统代理和 DNS 设置不变。'].join('\n');
      if (!await confirm('确认使用「' + modes[mode] + '」', detail, '允许并应用')) return;
    }
    await s.setNetworkRoute({mode, allowDirect:direct, allowProxy:proxy, proxyId:proxy ? routing?.proxyId ?? null : null});
    setDraft(null);
    notify(mode === 'inherit' ? '已恢复原有线路设置' : '已应用服务网络策略');
  });

  return (
    <section className="grouped-list net-optimizer" aria-label="网络优化">
      <div className="net-row net-head">
        <Activity size={17}/>
        <div className="grow">
          <b>网络优化</b>
          <small>{result?.targetUrl ?? '当前服务'}{result?.finishedAt && ' · ' + time(result.finishedAt, true)}</small>
        </div>
        <Btn icon={Copy} disabled={!ready || busy} onClick={() => void copyText(result?.report ?? '',notify)}>复制脱敏报告</Btn>
        <Btn icon={RefreshCw} busy={pending === 'diagnose'} disabled={busy}
          onClick={() => void run('diagnose', async () => { await s.recheckStartupNetwork(); })}>一键诊断</Btn>
      </div>
      <div className="net-paths">
        <PathCard item={result?.direct}/>
        <PathCard proxy item={result?.proxy}/>
      </div>
      <div className="net-detail">
        <div className="net-row">
          <Route size={15}/><b>服务出口</b>
          <Badge tone={routing?.active === 'blocked' ? 'bad' : 'muted'}>
            {routing ? paths[routing.active] : '读取中'}
          </Badge>
          <label className="net-policy">
            <select aria-label="服务出口策略" value={choice} disabled={busy || !routing}
              onChange={e => setDraft(e.target.value as ServiceRouteMode)}>
              <option value="inherit">沿用原设置</option>
              <option value="direct" disabled={routing?.proxyRequired}>仅直连路径</option>
              <option value="proxy" disabled={!routing?.proxyId}>仅已有代理</option>
              <option value="auto" disabled={!routing?.proxyId || routing?.proxyRequired}>自动择优</option>
            </select>
          </label>
          <Btn kind="primary" disabled={busy || !changed || blocked || !routing} busy={pending === 'route'}
            onClick={() => selectRoute(choice)}>应用</Btn>
          {cfg && cfg.mode !== 'inherit' && <Btn kind="ghost" disabled={busy} onClick={() => selectRoute('inherit')}>恢复原设置</Btn>}
        </div>
        <small>{routing?.reason}{choice === 'auto' && ' 自动模式仅比较 API，至少相差 80 ms 且达到 20% 才切换，保持 5 分钟，故障除外。'}</small>
        <small>DNS · {result?.dns?.detail ?? '待检查'}{result?.dns?.tunnelHint && ' 发现隧道网卡迹象，无法据此确定实际路径。'}</small>
        {cfg && <div className="net-row net-preflight">
          <div className="grow">
            <b>DNS 预选与连接预热</b>
            <small>{cfg.preselect===false ? '已关闭额外 DNS 查询和预热，沿用原有解析。' :
              '仅查询 Phuket 官方域名。分别缓存已允许出口的优选结果，不修改系统 DNS。'}</small>
          </div>
          <Toggle label="DNS 预选与连接预热" on={cfg.preselect!==false} disabled={busy}
            change={()=>void run('preselect',async()=>{
              await s.setNetworkRoute({...cfg,preselect:cfg.preselect===false});
              notify(cfg.preselect===false?'已开启 DNS 预选与连接预热':'已关闭 DNS 预选并清除优选缓存');
            })}/>
        </div>}
        {routing?.directPath && <DnsSelection info={routing.directPath}/>}
        {routing?.proxyPath && <DnsSelection info={routing.proxyPath}/>}
        {busy && <small role="status">正在更新诊断结果…</small>}
        {ready && result.recommendation && result.recommendation.summary !== routing?.reason && <p className="net-advice">{routing?.reason && result.recommendation.summary.startsWith(routing.reason)
          ? result.recommendation.summary.slice(routing.reason.length) : result.recommendation.summary}</p>}
        {ready && <details className="net-report">
          <summary>分段耗时和脱敏报告</summary>
          <pre>{result.report}</pre>
        </details>}
      </div>
    </section>
  );
}
