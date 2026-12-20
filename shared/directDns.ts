import type { DirectPathStatus } from './types.js';

// 仅用于 Phuket 官方服务的直连预选。编号 0 表示原有系统解析或绑定网卡的默认解析。
export const directResolvers = [
  {label:'原有解析',address:''},
  {label:'阿里 DNS',address:'223.5.5.5'},
  {label:'腾讯 DNSPod',address:'119.29.29.29'},
  {label:'Cloudflare',address:'1.1.1.1'},
  {label:'Google',address:'8.8.8.8'},
] as const;
export function resolverName(index?:number) {
  return index != null && Number.isInteger(index) ? directResolvers[index]?.label ?? '未知' : '未选择';
}
export const routeLabel=(info:DirectPathStatus) =>
  info.route==='proxy'?'代理':info.route==='physical'?'物理网卡':'直连';
const valid=(n:unknown):n is number=>typeof n==='number' && Number.isInteger(n) && n>=0 && n<=1_000_000;
export function directSummary(info:DirectPathStatus) {
  const label=routeLabel(info);
  if (info.state==='ready' && valid(info.winner)) {
    const point=info.endpoints.find(p=>p.id===info.winner);
    const dns=info.resolvers.find(r=>r.resolver===info.selectedResolver);
    const total=valid(point?.latencyMs) ? point.latencyMs+(valid(dns?.dnsMs)?dns.dnsMs:0) : null;
    return label+'已缓存 '+resolverName(info.selectedResolver)+' 的入口 '+info.winner+
      (total==null?'':'，首次响应合计 '+total+' ms')+'。';
  }
  if (info.state==='checking') return '正在预选'+label+'入口，当前请求无需等待。';
  if (info.state==='expired') return label+'缓存已失效，下一次使用时重新检测。';
  if (info.reason==='policy') return '当前出口策略不使用'+label+'缓存。';
  if (info.reason==='tunnel') return '发现隧道或虚拟地址，跳过系统直连预选。';
  if (info.reason==='dns') return '当前解析无法确认是公网入口，未缓存。';
  return '暂未验证可用的'+label+'入口，保留原连接方式。';
}

export function comparisonRows(info:DirectPathStatus) {
  return info.resolvers.map(source=>{
    const entries = info.endpoints.filter(entry=>source.entries.includes(entry.id));
    const best=entries.filter(p=>p.ok && valid(p.latencyMs)).sort((a,b)=>a.latencyMs!-b.latencyMs!)[0];
    const label=info.route==='proxy' && source.resolver===0 ? '代理原有解析' : resolverName(source.resolver);
    const selected=source.resolver===info.selectedResolver && info.state==='ready';
    const dns=valid(source.dnsMs) ? source.dnsMs+' ms' : info.route==='proxy' && source.resolver===0 ? '含在隧道内' : '未知';
    const entry=best && valid(best.id) ? '入口 '+best.id+(best.family===4?' · IPv4':best.family===6?' · IPv6':'') :
      source.result==='timeout'?'超时':source.result==='unsafe'?'非公网，跳过':entries.some(e=>e.cutoff)?'超出等待时间':source.result==='ok'?'未确认':'无记录';
    const latency=best && valid(best.latencyMs) ? best.latencyMs+' ms' : '—';
    const hops=best && valid(best.hops) && best.hops>0 && best.hops<=30 ? best.hops+' 跳' :
      best && valid(best.upperBound) && best.upperBound>0 && best.upperBound<=30 ? '≤ '+best.upperBound+' 跳' : info.measuringHops && best?'检测中':'未知';
    const total=best && valid(best.latencyMs) ? best.latencyMs+(valid(source.dnsMs)?source.dnsMs:0) : null;
    return {label,selected,dns,entry,latency,hops,total};
  });
}

export function preferenceReport(info?:DirectPathStatus) {
  if (!info) return [];
  return [directSummary(info),...comparisonRows(info).map(r=>'  '+r.label+' · 解析 '+r.dns+' · '+r.entry+
    ' · API '+r.latency+(r.total===null?'':' · 合计 '+r.total+' ms')+' · '+r.hops+(r.selected?' · 已选':''))];
}
