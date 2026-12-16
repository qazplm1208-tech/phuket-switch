import { Activity, Globe, RefreshCw, Wifi } from 'lucide-react';
import type { StartupNetworkCheckResult, StartupNetworkProbeOutcome } from '@shared/types';
import { api } from '../api/client';
import { ms } from '../lib/display';
import { useAction, useFeedback } from '../lib/feedback';
import { useStudio } from '../lib/studio';
import { Badge, Btn } from './ui';

/** 直连探测结果的状态徽标 */
function DirectBadge({ probe }: { probe: StartupNetworkProbeOutcome | null }) {
  if (!probe) return <Badge tone="muted">检测中</Badge>;
  if (!probe.configured) return <Badge tone="muted">未配置</Badge>;
  return <Badge tone={probe.ok ? 'good' : 'bad'}>{probe.ok ? '可达' : '不可达'}</Badge>;
}

/** 代理探测结果的状态徽标 */
function ProxyBadge({ probe }: { probe: StartupNetworkProbeOutcome | null }) {
  if (!probe) return <Badge tone="muted">检测中</Badge>;
  if (!probe.configured || !probe.proxyUrl) return <Badge tone="muted">未配置</Badge>;
  return <Badge tone={probe.ok ? 'good' : 'bad'}>{probe.ok ? '可达' : '不可达'}</Badge>;
}

/** 拼接状态码、耗时与错误信息 */
function probeDetail(probe: StartupNetworkProbeOutcome) {
  if (!probe.ok) {
    const fallback = [probe.statusCode != null ? `HTTP ${probe.statusCode}` : '', probe.latencyMs != null ? ms(probe.latencyMs) : '']
      .filter(Boolean)
      .join(' · ');
    return probe.error || fallback || '连接失败';
  }
  return [
    probe.statusCode != null ? `HTTP ${probe.statusCode}` : '已连接',
    probe.latencyMs != null ? ms(probe.latencyMs) : '',
  ]
    .filter(Boolean)
    .join(' · ');
}

/** 启动网络检测标题栏徽标 */
function statusBadge(result: StartupNetworkCheckResult | null, running: boolean) {
  if (running || !result || result.status !== 'completed') return { label: '检测中…', tone: 'muted' };
  const rec = result.recommendation;
  if (rec?.kind === 'all_failed') return { label: '异常', tone: 'bad' };
  if (
    rec?.kind === 'recovered_after_dns_flush' ||
    (result.dnsFlush?.attempted && result.dnsFlush.succeeded && !rec?.needsAttention)
  ) {
    return { label: '已清空 DNS', tone: 'good' };
  }
  if (rec?.needsAttention) return { label: '建议切换', tone: 'amber' };
  return { label: '正常', tone: 'good' };
}

export default function StartupNetworkBanner() {
  const s = useStudio();
  const { notify } = useFeedback();
  const { pending, run } = useAction();
  const result = s.startupNetwork;
  const running = s.startupNetworkRunning || result?.status === 'idle' || result?.status === 'running';
  // 没有任何结果且未在检测时（例如旧版服务不支持该接口）不渲染占位卡片
  if (!result && !running) return null;

  const badge = statusBadge(result, running);
  const direct = result?.direct ?? null;
  const proxy = result?.proxy ?? null;
  const rec = result?.recommendation ?? null;
  const dnsFlush = result?.dnsFlush ?? null;
  const bypassEnabled = s.directBypassResource.data?.config.enabled ?? null;
  const applyTarget = rec?.suggestedDirectBypassEnabled ?? null;
  const canApply = applyTarget !== null && bypassEnabled !== null && bypassEnabled !== applyTarget;

  const directSummary = !direct
    ? '等待检测…'
    : [
        direct.mode === 'physical-nic' ? '物理网卡直连' : '直接连接',
        direct.route?.name,
        probeDetail(direct),
      ]
        .filter(Boolean)
        .join(' · ');
  const proxySummary = !proxy
    ? '等待检测…'
    : [proxy.proxyUrl || '未检测到系统代理', probeDetail(proxy)].filter(Boolean).join(' · ');

  function recheck() {
    void run('recheck', async () => {
      await s.recheckStartupNetwork();
    });
  }

  function applyBypass() {
    if (applyTarget === null) return;
    void run('apply', async () => {
      const saved = await api.updateDirectBypass({ enabled: applyTarget });
      s.directBypassResource.replace(saved);
      notify(
        applyTarget ? '已开启直连' : '已改走系统代理',
        applyTarget ? '已切换为绕过代理直连。' : '已关闭绕过代理直连，流量将走系统代理。',
      );
      await s.recheckStartupNetwork();
    });
  }

  return (
    <section className="grouped-list startup-network" aria-label="启动网络检测">
      <div className="setting-row">
        <Activity size={16} />
        <div className="grow">
          <b>启动网络检测</b>
          <small>{result?.targetUrl ? `目标：${result.targetUrl}` : '正在检测直连与系统代理的可用性…'}</small>
        </div>
        <span role="status">
          <Badge tone={badge.tone} dot>
            {badge.label}
          </Badge>
        </span>
        <Btn icon={RefreshCw} busy={pending === 'recheck'} disabled={!!pending} onClick={recheck}>
          重新检测
        </Btn>
      </div>
      <div className="setting-row" role="status">
        <Wifi size={16} />
        <div className="grow">
          <b>直连检测</b>
          <small>{directSummary}</small>
        </div>
        <DirectBadge probe={direct} />
      </div>
      <div className="setting-row" role="status">
        <Globe size={16} />
        <div className="grow">
          <b>代理检测</b>
          <small>{proxySummary}</small>
        </div>
        <ProxyBadge probe={proxy} />
      </div>
      {dnsFlush?.attempted && (
        <div className="setting-row" role="status">
          <Globe size={16} />
          <div className="grow">
            <b>已自动清理 DNS 缓存</b>
            <small>
              {`直连与代理均不可达，已自动执行 DNS 缓存清理（${dnsFlush.command ?? '—'}）${
                dnsFlush.succeeded ? '并完成复测' : `（执行失败：${dnsFlush.error ?? '未知错误'}）`
              }`}
            </small>
          </div>
        </div>
      )}
      {rec && (
        <div className="setting-row">
          <div className="grow">
            <b>{rec.title}</b>
            <small>{rec.summary}</small>
          </div>
          {canApply && (
            <Btn kind="primary" busy={pending === 'apply'} disabled={!!pending || running} onClick={applyBypass}>
              {applyTarget ? '一键开启直连' : '一键改走代理'}
            </Btn>
          )}
        </div>
      )}
    </section>
  );
}
