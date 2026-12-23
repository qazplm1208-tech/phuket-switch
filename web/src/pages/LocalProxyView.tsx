import { useState } from 'react';
import { ArrowRight, Cable, Copy, Play, RefreshCw, Square, Trash2 } from 'lucide-react';
import type { ProxySettings, ProxyStatus } from '@shared/types';
import { api } from '../api/client';
import { blockedLabel, guardReasonName, outcomeName, retryLabel, tierTrace } from '@shared/proxyInsights';
import { appIcon, appName, ms, num, systemNote, time } from '../lib/display';
import { copyText, useAction, useFeedback } from '../lib/feedback';
import { usePoll, useResource } from '../lib/resource';
import { useStudio } from '../lib/studio';
import DiagnosticExport from '../components/DiagnosticExport';
import { DirectBypassBadge } from '../components/DirectBypassPanel';
import FastModeBar from '../components/FastModeBar';
import RouteManager from '../components/RouteManager';
import StartupNetworkBanner from '../components/StartupNetworkBanner';
import { Badge, Btn, Choices, Empty, IconBtn, Metric, Notice, Section, Skeleton, Table, Toggle } from '../components/ui';

function SettingsForm({ proxy }: { proxy: ProxyStatus }) {
  const s = useStudio(),
    { notify } = useFeedback(),
    { pending, run } = useAction();
  const [roots, setRoots] = useState((proxy.settings.mediaAllowedRoots ?? []).join('\n'));
  const [v, set] = useState<ProxySettings>(proxy.settings),
    locked = Object.values(proxy.takeover).some(Boolean);
  return (
    <form
      className="proxy-form"
      onSubmit={(e) => {
        e.preventDefault();
        void run('save', async () => {
          const p = await api.proxySettings(v);
          s.proxyResource.replace(p);
          notify('代理设置已保存');
        });
      }}
    >
      <label className="inline" title={locked ? '请先关闭客户端接管，再修改端口' : undefined}>
        端口
        <input
          type="number"
          min={1}
          max={65535}
          required
          disabled={locked}
          value={v.port || ''}
          onChange={(e) => set({ ...v, port: Number(e.target.value) })}
        />
      </label>
      <label className="inline" title="等待首字节或流式断流的最大静默时间，流式输出期间自动续期">
        空闲超时 (ms)
        <input
          type="number"
          min={1}
          max={1800000}
          required
          value={v.requestTimeoutMs || ''}
          onChange={(e) => set({ ...v, requestTimeoutMs: Number(e.target.value) })}
        />
      </label>
      <label className="inline" title="同一供应商的临时故障重试和 Fast 后缀回退共用此上限，设为 0 可关闭这两项。已有输出、用量或提交结果不明时不自动重发。">
        报错自动重试
        <input
          type="number"
          min={0}
          max={5}
          required
          value={v.autoRetryCount ?? 2}
          onChange={(e) => set({ ...v, autoRetryCount: Number(e.target.value) })}
        />
      </label>
      <label className="check">
        <input
          type="checkbox"
          checked={v.failoverEnabled}
          onChange={(e) => set({ ...v, failoverEnabled: e.target.checked })}
        />
        故障转移
      </label>
      <label className="check">
        <input
          type="checkbox"
          checked={v.logRequests}
          onChange={(e) => set({ ...v, logRequests: e.target.checked })}
        />
        记录请求
      </label>
      <label className="check" title="默认使用 HTTP 流式连接。确认上游支持 WebSocket 后再开启，速度档位不受影响。">
        <input
          type="checkbox"
          name="openaiWebSocket"
          checked={v.openaiWebSocket === true}
          onChange={(e) => set({ ...v, openaiWebSocket: e.target.checked })}
        />
        OpenAI WebSocket（可选）
      </label>
      <details className="proxy-media">
        <summary>本地音视频 · {v.mediaBridgeEnabled === false ? '已关闭' : v.mediaAllowedRoots?.length ? `仅限 ${v.mediaAllowedRoots.length} 个目录` : '所有本地目录'}</summary>
        <label className="check">
          <input type="checkbox" checked={v.mediaBridgeEnabled !== false} onChange={e => set({...v,mediaBridgeEnabled:e.target.checked})} />
          自动读取本轮用户附加的音视频或提到的完整本地路径
        </label>
        {v.mediaBridgeEnabled !== false && <>
          <p className="footnote">仅 Astra 按 OpenAI 原生协议发送音频和完整视频（含音轨）。视频会上传至该分组的文件接口。如上游不支持，直接显示错误。</p>
          <label>仅允许以下目录（可选）
            <textarea aria-label="媒体目录限制" rows={2} placeholder="留空允许所有本地目录。需要限制时，每行填写一个文件夹的绝对路径。" value={roots}
              onChange={e => { setRoots(e.target.value); set({...v,mediaAllowedRoots:[...new Set(e.target.value.split(/\r?\n/).map(r => r.trim()).filter(Boolean))]}); }} />
          </label>
          {!!v.mediaAllowedRoots?.length && <Btn type="button" onClick={() => {setRoots(''); set({...v,mediaAllowedRoots:[]});}}>清除目录限制</Btn>}
        </>}
      </details>
      <Btn type="submit" busy={!!pending} disabled={JSON.stringify(v) === JSON.stringify(proxy.settings)}>
        保存
      </Btn>
    </form>
  );
}
function Logs() {
  const r = useResource('logs', (sig) => api.logs({ limit: 100 }, sig)),
    [auto, setAuto] = useState(true),
    { confirm, notify } = useFeedback(),
    { pending, run } = useAction();
  usePoll(
    () => {
      if (!r.loading) r.reload();
    },
    3000,
    auto,
  );
  const items = r.data?.items ?? [];
  return (
    <section className="stack">
      <Section
        title="实时请求记录"
        count={r.data?.total}
        actions={
          <>
            <label className="check">
              <input type="checkbox" checked={auto} onChange={(e) => setAuto(e.target.checked)} />
              自动刷新
            </label>
            <DiagnosticExport />
            <IconBtn label="刷新记录" icon={RefreshCw} onClick={r.reload} />
            <IconBtn
              label="清空记录"
              icon={Trash2}
              disabled={!items.length || !!pending}
              onClick={() =>
                void run('clear', async () => {
                  if (!(await confirm('清空请求记录？', '只会清除本地记录，不影响代理运行。', '清空')))
                    return;
                  await api.clearLogs();
                  r.replace({ items: [], total: 0 });
                  notify('请求记录已清空');
                })
              }
            />
          </>
        }
      />
      {r.error && <Notice retry={r.reload}>{r.error}</Notice>}
      {r.loading && !r.data ? (
        <Skeleton />
      ) : items.length ? (
        <Table heads={['时间', '客户端', '请求模型 → 实际模型', '状态', '总耗时']}>
          {items.map((l) => (
            <tr key={l.id} className="proxy-log-entry">
              <td className="mono">{time(l.createdAt)}</td>
              <td>
                {appName[l.appType]}
                <small>{l.providerName}</small>
              </td>
              <td>
                <div className="model-route">
                  <code>{l.model || '—'}</code>
                  <ArrowRight size={12} />
                  <code>{l.effectiveModel || '—'}</code>
                  {(l.serviceTier || l.clientServiceTier || l.actualServiceTier) && <Badge>{tierTrace(l)}</Badge>}
                  {l.transport && <Badge>{l.transport === 'websocket' ? 'WS' : 'HTTP'} → {l.attempts === 0 ? '本地拦截' : l.upstreamTransport === 'websocket' ? 'WS' : l.upstreamTransport === 'http' ? 'HTTP' : '未知'}</Badge>}
                  {l.outcome && <Badge tone={l.outcome === 'completed' ? 'good' : 'amber'}>{outcomeName[l.outcome]}</Badge>}
                  {l.cacheHitRatePct != null && <Badge>缓存 {l.cacheHitRatePct}%</Badge>}
                  {l.translatedFrom && <span title={l.translatedFrom === 'anthropic-messages' ? 'Anthropic → Responses' : 'Responses → Anthropic'}><Badge>跨协议</Badge></span>}
                  {l.fallbackReason === 'ws_no_account' && <Badge tone="amber">WS 暂无可用账号</Badge>}
                  {l.fallbackReason === 'ws_unavailable' && <Badge>WS 握手未成功</Badge>}
                  {l.fallbackReason === 'ws_interrupted' && <Badge tone="amber">WS 中断后暂用 HTTP</Badge>}
                  {l.fastFallback && <Badge>已回退</Badge>}
                  {l.failoverCount > 0 && <Badge>故障转移 ×{l.failoverCount}</Badge>}
                  {!!l.retryCount && <Badge tone="amber">重试 ×{l.retryCount}</Badge>}
                </div>
                {l.retryEvents?.length ? <small>{l.retryEvents.map(e => (e.status ? e.status + ' ' : '') + retryLabel[e.reason]).join(' → ')}</small> : null}
                {l.guardReason && <small>
                  {l.previousStatus && l.previousStatus >= 400 ? '上一条 ' + l.previousStatus + ' · ' : ''}{guardReasonName[l.guardReason]}
                  {l.guardRemainingMs != null && ' · 当时还需等待 ' + Math.ceil(l.guardRemainingMs / 1000) + ' 秒'}
                </small>}
                {l.retryAfterMs != null && <small>限流时长 {l.retryAfterMs < 1000 ? ms(l.retryAfterMs) : Math.ceil(l.retryAfterMs / 1000) + ' 秒'}</small>}
                {l.retryBlocked && !l.guardReason && <small>{blockedLabel[l.retryBlocked]}</small>}
                {l.error && !l.guardReason && <small className="bad">{l.error}</small>}
              </td>
              <td>
                <Badge tone={l.statusCode >= 400 ? 'bad' : 'good'}>{l.statusCode}</Badge>
              </td>
              <td className="mono">
                {ms(l.latencyMs)}
                {l.ttftMs != null && <small>{l.firstTokenMs != null ? '首字' : '首个响应'} {ms(l.ttftMs)}</small>}
                {l.attempts != null && <small>发送 {l.attempts} 次</small>}
              </td>
            </tr>
          ))}
        </Table>
      ) : (
        !r.error && <Empty icon={Cable} title="暂无请求记录" />
      )}
    </section>
  );
}
function ProxyControls() {
  const s = useStudio(),
    { notify, confirm } = useFeedback(),
    { pending, run } = useAction(),
    direct = s.directBypassResource,
    status = direct.data,
    p = s.proxy;
  const endpoint = p ? (p.baseUrl ?? `http://${p.settings.host}:${p.settings.port}`) : '';
  return (
    <div className="stack page-sections">
      {s.proxyResource.error && <Notice retry={s.proxyResource.reload}>{s.proxyResource.error}</Notice>}
      {p ? (
        <section className="card proxy-card">
          <div className="spread">
            <div className="actions">
              <Badge tone={p.running ? 'good' : 'muted'} dot>
                {p.running ? '运行中' : '已停止'}
              </Badge>
              <button
                className="endpoint"
                onClick={() => void copyText(endpoint, notify)}
                title="复制代理地址"
              >
                <code>{endpoint}</code>
                <Copy size={13} />
              </button>
            </div>
            <Btn
              icon={p.running ? Square : Play}
              kind={p.running ? 'secondary' : 'primary'}
              busy={pending === 'power'}
              disabled={!!pending}
              onClick={() =>
                void run('power', async () => {
                  if (
                    p.running &&
                    Object.values(p.takeover).some(Boolean) &&
                    !(await confirm('停止代理？', '已接管的客户端将暂时无法连接。', '停止'))
                  )
                    return;
                  const out = p.running ? await api.stopProxy() : await api.startProxy();
                  s.proxyResource.replace(out);
                  s.overview.reload();
                  notify(out.running ? '代理已启动' : '代理已停止');
                })
              }
            >
              {p.running ? '停止' : '启动'}
            </Btn>
          </div>
          <div className="proxy-metrics metrics">
            <Metric label="接管客户端" value={Object.values(p.takeover).filter(Boolean).length} />
            <Metric label="请求数" value={num(p.requestCount)} />
            <Metric label="启动时间" value={time(p.startedAt)} />
          </div>
          <SettingsForm proxy={p} key={JSON.stringify(p.settings)} />
          {p.lastError && <Notice tone="bad">{p.lastError}</Notice>}
        </section>
      ) : (
        s.proxyResource.loading && <Skeleton />
      )}
      <section className="grouped-list direct-shortcut" aria-label="网络直连（绕过代理）">
        <div className="setting-row">
          <div className="grow">
            <b>网络直连（绕过代理）</b>
            <small>{!status ? (direct.loading ? '正在读取…' : '状态未知') : status.config.mode === 'skip-proxy' ? '仅跳过系统代理 · 使用系统路由' : status.bridgeRunning && status.selected
              ? `当前网卡：${status.selected.name}` : `物理网卡 · ${status.config.interfaceName || '自动选择'}`}</small>
          </div>
          {status && <span role="status"><DirectBypassBadge status={status} /></span>}
          <Toggle label="启用绕过代理直连" on={!!status?.config.enabled} disabled={!status || !!pending}
            change={() => status && void run('direct', async () => {
              direct.replace(await api.updateDirectBypass({ enabled: !status.config.enabled }));
              void s.recheckStartupNetwork().catch(() => {});
            })} />
          <Btn kind="ghost" icon={ArrowRight} onClick={() => s.navigate('/extensions', 'preferences')}>详细设置</Btn>
        </div>
        {direct.error && <Notice tone="bad" retry={direct.reload}>{direct.error}</Notice>}
        {status?.config.enabled && status.config.mode === 'physical-nic' && status.error && <Notice tone="bad">{status.error}</Notice>}
      </section>
      <StartupNetworkBanner />
      <section className="stack">
        <Section title="客户端一键代理接管" />
        <div className="grouped-list">
          {(['claude', 'codex', 'gemini', 'antigravity', 'deepseek-harness'] as const).map((a) => {
            const on = !!p?.takeover[a],
              current = s.providers.data?.some((v) => v.appType === a && v.isCurrent),
              label = appName[a], Icon = appIcon[a];
            const restart = a === 'deepseek-harness' ? '重启 DeepSeek Harness 生效' : a === 'antigravity' ? '请重新打开终端运行 agy' : '';
            const hint = a === 'claude' ? '启用与关闭接管均应用于已安装的 Claude Code CLI 或 Claude Desktop；两者共存时同时更新。' : restart;
            return (
              <div className="setting-row" key={a}>
                <Icon size={16} />
                <div className="grow"><b>{label}</b>{hint && <small>{hint}</small>}</div>
                <small>
                  {!p ? '状态未知' : on ? '已接管' : !current ? '请先启用供应商' : '直连'}
                </small>
                <Toggle
                  on={on}
                  label={`接管 ${label}`}
                  disabled={!!pending || !p || (!current && !on)}
                  change={() =>
                    void run(a, async () => {
                      const out = await api.takeover({ appType: a, enable: !on });
                      s.proxyResource.replace(out.proxy);
                      s.overview.reload();
                      const note = [systemNote(out.system), !out.system.warnings?.length && restart].filter(Boolean).join(' · ');
                      notify(on ? '已恢复客户端配置' : '已接管客户端', note);
                    })
                  }
                />
              </div>
            );
          })}
        </div>
      </section>
    </div>
  );
}
export default function LocalProxyView() {
  const tabs = [['', '代理与接管'], ['speed', '极速模式'], ['routes', '跨协议路由'], ['logs', '请求日志']] as const;
  const s = useStudio();
  const tab = tabs.find(([key]) => key === s.tab)?.[0] ?? '';
  return <div className="stack page-sections">
    <Choices tabs label="本地代理" items={tabs} value={tab} change={key => s.navigate('/proxy', key)} />
    {tab === 'routes' ? <RouteManager /> : tab === 'logs' ? <Logs /> : tab === 'speed' ? <FastModeBar /> : <ProxyControls />}
  </div>;
}
