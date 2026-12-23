import type { ProxyBilling, ProxyCharge, ProxyRequestLog } from './types.js';

type Log = ProxyRequestLog;
export const success = (row: Log) => row.statusCode >= 200 && row.statusCode < 300 && !row.error &&
  (row.outcome == null || row.outcome === 'completed');
export const cancelled = (row: Log) => row.outcome === 'cancelled' || row.statusCode === 499;
export const counted = (row: Log) => row.inference !== false && row.outcome !== 'duplicate' && !cancelled(row) && row.attempts !== 0;

export function tierLabel(tier?: string) {
  switch (tier) {
    case 'default': case 'standard': return '标准';
    case 'priority': case 'fast': return 'Fast';
    case 'ultrafast': return 'UltraFast';
    case 'auto': return '自动';
    case 'flex': return 'Flex';
    case 'unspecified': return '未指定';
    case 'other': return '其他';
    default: return '未知';
  }
}
export function tierTrace(row: Log) {
  const source = row.clientServiceTier ? '客户端 ' + tierLabel(row.clientServiceTier) + ' → ' : '';
  if (row.attempts === 0) return source + '未发出';
  return source + '发出 ' + tierLabel(row.serviceTier ?? (row.clientServiceTier ? 'unspecified' : undefined))
    + ' → 上游 ' + tierLabel(row.actualServiceTier);
}
export const outcomeName = {
  completed:'完成', incomplete:'未完成', failed:'失败', cancelled:'已取消', truncated:'流中断', duplicate:'拦截重复请求', rate_limited:'限流等待',
};
export const retryLabel = {
  fast:'Fast 回退', failover:'切换供应商', retry:'同供应商重试', cache:'缓存参数回退', media:'媒体兼容回退',
  continuation:'补全续接历史', ws:'WS 转 HTTP',
};
export const guardReasonName = {
  in_flight:'上一条仍在执行', completed:'上一条已完成', cancelled:'同一幂等操作已取消',
  result:'已有输出、工具调用或用量', uncertain:'上一条执行结果未知', rate_limit:'等待上游限流解除',
};
export const blockedLabel = {
  result:'已有输出或用量，或已触发工具调用，不自动重发', uncertain:'结果不确定，不自动重发', duplicate:'重复请求未发送',
};

function median(values: number[]) {
  if (!values.length) return null;
  values.sort((a,b)=>a-b);
  const index = Math.floor(values.length/2);
  return values.length % 2 ? values[index] : Math.round((values[index-1] + values[index])/2);
}
export function groupHealth(rows: Log[]) {
  const groups = new Map<string,Log[]>();
  for (const row of rows) {
    if (row.inference === false || (!row.phuketGroupId && !row.providerId)) continue;
    const key = row.phuketGroupId ? 'group-' + row.phuketGroupId : 'provider-' + row.providerId;
    const group = groups.get(key) ?? [];
    group.push(row); groups.set(key,group);
  }
  return [...groups].map(([key,logs])=>{
    const eligible = logs.filter(counted);
    const good = eligible.filter(success);
    const streams = eligible.filter(l=>l.streaming === true || l.transport === 'websocket' || l.outcome === 'truncated');
    const interrupted = streams.filter(l=>l.streamInterrupted || l.outcome === 'truncated').length;
    const ttfts = good.flatMap(l=>l.firstTokenMs != null && l.firstTokenMs >= 0 ? [l.firstTokenMs] : []);
    let read = 0, input = 0;
    for (const l of good) {
      if (l.inputTokens == null || l.inputTokens <= 0 || l.cachedTokens == null ||
          l.cachedTokens < 0 || l.cachedTokens > l.inputTokens) continue;
      read += l.cachedTokens;
      input += l.inputTokens;
    }
    return {
      key, name:logs[0].phuketGroupName || logs[0].providerName || '未命名供应商',
      grouped:!!logs[0].phuketGroupId,
      count:eligible.length, completed:good.length,
      successPct:eligible.length ? good.length * 100 / eligible.length : null,
      firstToken:median(ttfts), firstTokenCount:ttfts.length,
      streams:streams.length, interrupted,
      interruptionPct:streams.length ? interrupted * 100 / streams.length : null,
      cachePct:input > 0 ? read * 100 / input : null,
      duplicates:logs.filter(l=>l.outcome === 'duplicate').length, cancelled:logs.filter(cancelled).length,
    };
  }).sort((a,b)=>b.count-a.count);
}

function preciseSum(items: number[]) {
  return items.reduce((total,value)=>total + Math.round(value * 1e8),0) / 1e8;
}
export function sumCharges(items: ProxyCharge[]) {
  const cache = items.length && items.every(v=>v.cacheReadCost != null && v.cacheWriteCost != null);
  return {
    matched:items.length,
    actual:items.length ? preciseSum(items.map(v=>v.actualCost)) : null,
    read:cache ? preciseSum(items.map(v=>v.cacheReadCost!)) : null,
    write:cache ? preciseSum(items.map(v=>v.cacheWriteCost!)) : null,
    tiers:[...new Set(items.map(v=>tierLabel(v.billedTier)))].join(' / ') || '—',
  };
}
export function conversationCosts(rows: Log[], billing: ProxyBilling) {
  const charges = new Map(billing.items.map(item=>[item.logId,item]));
  const eligible = new Set(billing.eligible), ambiguous = new Set(billing.ambiguous);
  const groups = new Map<string, Log[]>(), matched: ProxyCharge[] = [];
  let pending = 0, uncertain = 0;
  for (const row of rows) {
    if (!eligible.has(row.id)) continue;
    const tag = row.conversationTag ?? '';
    const group = groups.get(tag) ?? [];
    group.push(row); groups.set(tag, group);
    const charge = charges.get(row.id);
    if (charge) matched.push(charge);
    else pending++;
    if (ambiguous.has(row.id)) uncertain++;
  }
  return {
    ...sumCharges(matched), pending, uncertain,
    groups:[...groups].map(([tag,group])=>({
      tag, time:group[0].createdAt, count:group.length,
      ...sumCharges(group.flatMap(row=>charges.get(row.id) ?? [])),
    })),
  };
}
