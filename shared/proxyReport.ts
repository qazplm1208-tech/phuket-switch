import type { ProxyRequestLog, ProxyStatus, StartupNetworkCheckResult, StartupNetworkProbeOutcome } from './types.js';
import { preferenceReport } from './directDns.js';
import { blockedLabel, cancelled, guardReasonName, outcomeName, retryLabel, success, tierTrace } from './proxyInsights.js';

const clients = {codex:'Codex',claude:'Claude Code','claude-desktop':'Claude 桌面端',
  'gpt-native':'OpenAI',gemini:'Gemini',antigravity:'Antigravity','deepseek-harness':'DeepSeek Harness'};
const fallbacks = {ws_no_account:'WS 无可用账号',ws_unavailable:'WS 握手未成功',ws_interrupted:'WS 中断后临时回退',
  protocol:'协议转换',disabled:'WS 已关闭'};
const stages = {dns:'DNS',connect:'建连',tunnel:'隧道',tls:'TLS',response:'等待响应',read:'读取'};
const dnsKinds = {public:'公网记录',virtual:'虚拟地址',nonpublic:'非公网地址',mixed:'混合地址',
  'no-record':'无记录',timeout:'超时',failed:'解析失败',skipped:'未检测'};
const routes = {direct:'应用直连',proxy:'已有代理',inherit:'跟随原设置',blocked:'无允许线路',auto:'自动择优'};
const transport = {websocket:'WS',http:'HTTP'};
const statusNames:Record<string,string> = {
  400:'参数被拒',401:'认证失败',402:'余额或额度',403:'无权访问',408:'请求超时',409:'冲突',
  429:'限流',499:'客户端断开',500:'服务内部错误',502:'网关或响应异常',503:'暂不可用',504:'网关超时',529:'服务繁忙',
};
function text(dict:Record<string,string>, key:unknown, fallback='未知') {
  return typeof key === 'string' && Object.hasOwn(dict,key) ? dict[key] : fallback;
}
const numeric = (v:unknown) => typeof v === 'number' && Number.isFinite(v) && v >= 0 && v < 1e9 ? String(Math.round(v)) : '—';
const stamp = (v?: string | null) => v && Number.isFinite(Date.parse(v)) ? new Date(v).toISOString().replace('T',' ').slice(0,19) : '未记录';

function probe(name: string, result: StartupNetworkProbeOutcome | null) {
  if (!result || result.skipped || !result.configured) return ['- ' + name + '未测或未配置'];
  const lines = ['- ' + name + (result.ok ? '可达' : '未通过') + '，状态 ' + numeric(result.statusCode) + '，耗时 ' + numeric(result.latencyMs) + ' ms'];
  const rows = [...(result.api ?? []).slice(0,2).map((m,i)=>({m,label:'API ' + (i+1)})),
    ...(result.website ? [{m:result.website,label:'网页'}] : [])];
  for (const {m,label} of rows) {
    lines.push('  - ' + label + (m.reused ? ' 复用连接' : ' 新连接') + '，状态 ' + numeric(m.statusCode) +
      '，建连 ' + numeric(m.connectMs) + '，TLS ' + numeric(m.tlsMs) + '，等待 ' + numeric(m.waitMs) + ' ms' +
      (m.ok ? '' : '，失败阶段 ' + text(stages,m.failedAt)));
  }
  return lines;
}

// 报告采用字段白名单。只在本份报告中为供应商、分组、会话和模型分配序号，拒绝拼接任何上游原文。
export function diagnosticReport(logs: ProxyRequestLog[], network?: StartupNetworkCheckResult | null,
  proxy?: ProxyStatus | null, version?: string, now = new Date()) {
  const ids = new Map<string, Map<unknown,number>>();
  function alias(prefix:string, value:unknown) {
    if (!value) return '—';
    const table = ids.get(prefix) ?? new Map<unknown,number>();
    ids.set(prefix,table);
    if (!table.has(value)) table.set(value,table.size + 1);
    return prefix + table.get(value);
  }
  const rows = logs.slice(0,100);
  const duplicates = rows.filter(r=>r.outcome === 'duplicate').length;
  const waiting = rows.filter(r=>r.outcome === 'rate_limited').length;
  const failed = rows.filter(r=>!success(r) && !cancelled(r) && r.outcome !== 'duplicate' && r.outcome !== 'rate_limited');
  const lines = ['# Phuket Switch 故障报告','',
    '生成于 ' + stamp(now.toISOString()) + ' UTC，版本 ' + (version && /^\d+\.\d+\.\d+(?:-preview\.\d+)?$/.test(version) ? version : '未知'),
    '','仅含本机最近的请求概要，所有时间为 UTC。代号只在本报告内有效。未包含账号、地址、密钥、对话正文及原始错误文本。','',
    '## 本地代理','',
    proxy ? (proxy.running ? '运行中' : '未启动') + '，WS ' + (proxy.settings.openaiWebSocket ? '已开启' : '已关闭') +
      '，同供应商重试上限 ' + numeric(proxy.settings.autoRetryCount ?? 2) : '未取得代理状态',
    '','共 ' + rows.length + ' 条，成功 ' + rows.filter(success).length + '，异常或未完成 ' + failed.length +
      '，取消 ' + rows.filter(cancelled).length + '，拦截重复 ' + duplicates + '，限流等待 ' + waiting,'','## 最近网络检测',''];
  if (network) {
    const route = network.routing;
    lines.push('选路模式 ' + text(routes,route?.config?.mode) + '，当前出口 ' + text(routes,route?.active) +
      (route?.proxyRequired ? '，强制代理' : '') + '。应用直连可能仍经过系统隧道。');
    lines.push('', '完成时间 ' + stamp(network.finishedAt) + '，DNS ' + text(dnsKinds,network.dns?.kind,'未测') +
      (network.dns?.tunnelHint ? '，存在隧道迹象' : ''),'',...probe('应用直连',network.direct),...probe('已有代理',network.proxy));
    lines.push(...[...preferenceReport(route?.directPath),...preferenceReport(route?.proxyPath)].map(line=>'- '+line));
  } else lines.push('尚未取得网络检测结果。');
  lines.push('','入口可达不代表模型推理成功。导出期间没有执行新测试。','','## 请求记录','',
    '| 时间 | 客户端与通道 | 会话 / 模型 | 连接 | 档位 | 结果 | 发送次数 | 重试与回退 | 总耗时 / 首字（ms） |',
    '| --- | --- | --- | --- | --- | --- | ---: | --- | ---: |');
  for (const row of rows) {
    const status = numeric(row.statusCode);
    const reason = row.outcome === 'duplicate' ? '已拦截' : text(statusNames,status,'');
    const events = (row.retryEvents ?? []).slice(0,32).map(e=>(e.status ? numeric(e.status) + ' ' : '')+text(retryLabel,e.reason));
    if (!events.length && row.retryCount) events.push('重试 ' + numeric(row.retryCount) + ' 次');
    if (row.fallbackReason) events.push(text(fallbacks,row.fallbackReason));
    if (row.retryBlocked) events.push(text(blockedLabel,row.retryBlocked));
    if (row.previousStatus != null) events.push('上一条 ' + numeric(row.previousStatus));
    if (row.guardReason) events.push(text(guardReasonName,row.guardReason));
    if (row.guardRemainingMs != null) events.push('剩余保护 ' + numeric(row.guardRemainingMs) + ' ms');
    if (row.retryAfterMs != null) events.push('限流等待 ' + numeric(row.retryAfterMs) + ' ms');
    if ((row.statusCode === 400 || row.statusCode === 422) && row.nativeCache) {
      const { diagnostic, breakpoint } = row.nativeCache;
      const fields = [
        text({sent:'自动对照',client:'客户端对照',rejected:'对照被拒'}, diagnostic, ''),
        text({added:'自动断点',client:'客户端断点',rejected:'断点被拒'}, breakpoint, ''),
      ].filter(Boolean);
      events.push(fields.join('、') || '未附加缓存扩展');
    }
    lines.push('| ' + [
      stamp(row.createdAt),text(clients,row.appType) + ' ' + alias('P',row.providerId) + ' ' + alias('G',row.phuketGroupId),
      alias('C',row.conversationTag) + ' / ' + alias('M',row.effectiveModel || row.model),
      text(transport,row.transport) + ' → ' + (row.attempts === 0 ? '本地拦截' : text(transport,row.upstreamTransport)),
      row.clientServiceTier || row.serviceTier || row.actualServiceTier ? tierTrace(row) : '未记录',
      status + ' ' + text(outcomeName,row.outcome,success(row)?'成功':'') + ' ' + reason,
      numeric(row.attempts), events.join(' → ') || '—',numeric(row.latencyMs)+' / '+numeric(row.firstTokenMs),
    ].join(' | ') + ' |');
  }
  lines.push('','## 排查建议','');
  if (rows.some(l=>l.fallbackReason?.startsWith('ws_')) || failed.some(l=>l.upstreamTransport === 'websocket'))
    lines.push('- 临时切换到 HTTP 后，请用同一分组及模型后续的 WS → WS 完成记录确认恢复。');
  if (rows.some(l=>l.retryBlocked)) lines.push('- 先核对上次请求和实扣明细，避免重复提交。');
  if (failed.some(l=>l.statusCode === 402 || l.statusCode === 403)) lines.push('- 核查账户余额、分组权限及密钥状态。');
  if (failed.some(l=>l.statusCode === 400 || l.statusCode === 422))
    lines.push('- 核对分组、模型和请求参数。如果只有续聊失败，请注明是否刚压缩上下文、切换模型或添加附件。缓存字段记录仅说明发送情况。');
  if (rows.some(l=>l.statusCode === 429 || l.previousStatus === 429)) lines.push('- 等待限流窗口结束，检查并发请求。');
  if (rows.some(l=>[502,503,504].includes(l.statusCode) || [502,503,504].includes(l.previousStatus ?? 0))) lines.push('- 对照通道健康度与网络检测，确认失败集中在哪个分组或连接方式。');
  if (!lines.at(-1)) lines.push('- 当前记录未指向特定故障。请保留故障时的时间和操作步骤。');
  return lines.join('\n') + '\n';
}
