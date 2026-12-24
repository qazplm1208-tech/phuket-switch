import type { AssistantRescueFinding, ProxyRequestLog, ProxyStatus } from '../shared/types.js';

const time = (r: ProxyRequestLog) => Date.parse(r.createdAt) || 0;
const cancelled = (r: ProxyRequestLog) => r.statusCode === 499 || r.outcome === 'cancelled';
const failed = (r: ProxyRequestLog) => r.outcome !== 'duplicate' && !cancelled(r) && (r.statusCode >= 400 || !!r.error || r.outcome === 'failed' || r.outcome === 'truncated');
const completed = (r: ProxyRequestLog) => r.statusCode >= 200 && r.statusCode < 300 && !r.error &&
  (r.outcome === 'completed' || (!r.outcome && r.outputTokens != null));
const model = (r: ProxyRequestLog) => r.effectiveModel || r.model;
const sameRoute = (a: ProxyRequestLog, b: ProxyRequestLog) => !!a.providerId && a.providerId === b.providerId &&
  (a.phuketGroupId == null || b.phuketGroupId == null || a.phuketGroupId === b.phuketGroupId) &&
  a.appType === b.appType && a.protocol === b.protocol && !!model(a) && model(a) === model(b);
const wsFailure = (r: ProxyRequestLog) => r.statusCode === 502 && r.transport === 'websocket' && r.upstreamTransport === 'websocket';
const routeLabel = (r: ProxyRequestLog) => r.appType + ' / ' + (model(r) || '未记录模型');

// 日志按写入顺序保存。耗时较长的旧请求可能最后写入，判断恢复情况必须比较请求开始时间。
export function proxyHealth(logs: ProxyRequestLog[], status: ProxyStatus, now = Date.now()): AssistantRescueFinding | undefined {
  if (!logs.length) return;
  const useful = logs.filter(r => r.outcome !== 'duplicate' && r.outcome !== 'rate_limited');
  if (!useful.length) return;
  const errors = useful.filter(failed).sort((a,b) => time(b) - time(a));
  const cancelledCount = logs.filter(cancelled).length;
  const note = cancelledCount ? `另有 ${cancelledCount} 次客户端取消或断开，未计为上游故障。` : '';
  const successes = logs.filter(r => r.inference !== false && completed(r));
  const pending = errors.filter(r => now - time(r) <= 30 * 60_000 &&
    !successes.some(s => sameRoute(s,r) && time(s) > time(r)));
  // 临时走 HTTP 只能证明 HTTP 可用。只有后续真正的 WS 成功才能确认该通道已经恢复。
  if (status.settings.openaiWebSocket && !pending.length) {
    const evidence = [...errors.filter(wsFailure), ...successes.filter(s => s.transport === 'websocket' &&
      s.upstreamTransport === 'http' && s.fallbackReason?.startsWith('ws_'))]
      .filter(r => now - time(r) <= 30 * 60_000).sort((a,b) => time(b)-time(a));
    const fallback = evidence.find(r => !successes.some(s => sameRoute(s,r) &&
      s.upstreamTransport === 'websocket' && time(s) > time(r)));
    if (fallback) return {
      id:'recent-proxy-fallback', severity:'warn', title:'HTTP 已回复，WS 恢复情况待确认',
      detail:routeLabel(fallback) + ' 已通过 HTTP 完成请求。尚未看到该通道后续的 WS → WS 成功记录。可继续使用 HTTP 或等下一次正常请求验证。' + note,
      ...(status.running && status.takeover.codex && fallback.appType === 'codex' && {recommendedAction:'switch_to_http' as const}),
    };
  }
  if (!errors.length) return {
    id:'recent-proxy-ok', severity:'ok', title:`近 ${useful.length} 条记录未发现转发错误`,
    detail: note || '未发现异常报错。',
  };
  // 同一客户端、供应商和实际模型才可互相佐证。不能用其他模型成功或仅入口连通推断恢复。
  const recent = errors.filter(r => now - time(r) <= 30 * 60_000);
  if (!pending.length) return {
    id: 'recent-proxy-history', severity: 'ok', title: `有 ${errors.length} 条历史错误`,
    detail: (recent.length ? '近期失败的同一供应商和模型之后已有成功请求。' : '这些失败已超过 30 分钟，不能代表当前状态。') + note,
  };
  const counts = new Map<number,number>();
  for (const r of pending) counts.set(r.statusCode,(counts.get(r.statusCode) ?? 0) + 1);
  const breakdown = [...counts].map(([code,n]) => `${code} × ${n}`).join('、');
  const latest = pending[0];
  const title = `近 30 分钟内仍待核实的失败 ${pending.length} 次（${breakdown}）`;
  const result: AssistantRescueFinding = {
    id:'recent-proxy-errors', severity:pending.length >= 3 ? 'error' : 'warn', title, detail:'',
  };
  if (latest.appType === 'codex' && (latest.statusCode === 400 || latest.statusCode === 422)) {
    const cache = latest.nativeCache;
    const added = cache?.diagnostic === 'sent' || cache?.breakpoint === 'added';
    const advice = added ? '该请求带有代理添加的缓存扩展，请对照同一模型的首轮和续聊记录。'
      : '请核对分组、模型和附件类型，并确认是否只在续聊或压缩后发生。';
    result.detail = routeLabel(latest) + ' 请求被拒（' + latest.statusCode + '）。' + advice +
      '可在「本地代理 → 请求日志」导出脱敏报告反馈给管理员。' + note;
    return result;
  }
  if (latest.statusCode === 429) {
    const remaining = (latest.retryAfterMs ?? 0) - Math.max(0, now - time(latest) - latest.latencyMs);
    const pause = remaining > 0 ? '限流预计还需等待约 ' + Math.ceil(remaining / 1000) + ' 秒。' : '请降低并发，等待上游限流解除。';
    result.detail = routeLabel(latest) + ' 上游返回 429。' + pause +
      (latest.retryBlocked ? '上一条已有输出或执行状态不明，重试前请核对用量。' : '') + note;
    return result;
  }
  if (wsFailure(latest)) {
    const http = successes.some(r => sameRoute(r,latest) && r.upstreamTransport === 'http' && now - time(r) <= 30 * 60_000);
    const onlyWs = !pending.some(r => sameRoute(r,latest) && r.upstreamTransport === 'http');
    const disabled = status.settings.openaiWebSocket !== true;
    const reason = http ? '同一供应商和模型有 HTTP 成功记录。' : '尚未看到同一供应商和模型的 HTTP 成功记录。';
    const suggestion = disabled
      ? '当前已关闭 WS，请完全退出并重开客户端，用短消息确认新日志为 HTTP → HTTP 且状态为 200。'
      : onlyWs ? '建议改用 HTTP 流式连接。入口测网不能验证 WebSocket 推理。'
      : 'HTTP 也有失败，请检查该分组和模型的通道状态。';
    result.detail = `${routeLabel(latest)} 最近一次失败是 WS → WS 502。${reason}${suggestion}${note}`;
    if (disabled && pending.every(wsFailure)) result.severity = 'warn';
    if (!disabled && onlyWs && status.running && status.takeover.codex && latest.appType === 'codex') result.recommendedAction = 'switch_to_http';
    return result;
  }
  const info = latest.statusCode === 402 || /balance|insufficient|余额/i.test(latest.error ?? '')
    ? '请检查分组余额和配额。'
    : [408,502,503,504].includes(latest.statusCode)
      ? '入口测网不能验证模型回复。请到「测速实验 → 连接检测」对照在线和本地结果，检测可能计费。'
      : '请在「本地代理 → 请求日志」查看失败详情。';
  const link = latest.upstreamTransport === 'http' ? '上游使用 HTTP。' : '';
  result.detail = `${routeLabel(latest)} 最近一次失败返回 ${latest.statusCode}。${link}${info}${note}`;
  return result;
}
