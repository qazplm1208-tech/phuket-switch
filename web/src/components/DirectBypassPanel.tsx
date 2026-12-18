import { useState } from 'react';
import { Activity, ArrowRight, RefreshCw, Save } from 'lucide-react';
import { PHUKET_BASE_URL } from '@shared/constants';
import type { DirectBypassProbeResult, DirectBypassStatus, UpdateDirectBypassRequest } from '@shared/types';
import { api } from '../api/client';
import { isMacPlatform, ms, nicLabels } from '../lib/display';
import { useAction } from '../lib/feedback';
import { useResource } from '../lib/resource';
import { useStudio } from '../lib/studio';
import { Badge, Btn, Choices, Field, Notice, Section, Skeleton, Toggle } from './ui';
import StartupNetworkBanner from './StartupNetworkBanner';

const modes = [
  ['physical-nic', '物理网卡直连（绕过代理 + TUN）'],
  ['skip-proxy', '仅跳过系统代理'],
] as const;

export function DirectBypassBadge({ status }: { status: DirectBypassStatus }) {
  if (!status.config.enabled) return <Badge dot>未启用</Badge>;
  if (status.config.mode === 'skip-proxy') return <Badge dot tone="good">绕过系统代理</Badge>;
  return status.bridgeRunning ? <Badge dot tone="good">物理网卡直连中</Badge> : <Badge dot tone="amber">已启用 · 待连接</Badge>;
}

export default function DirectBypassPanel() {
  const s = useStudio();
  const r = s.directBypassResource, status = r.data, config = status?.config;
  const inventory = useResource(config?.mode === 'physical-nic' ? `adapters:${JSON.stringify([config.interfaceName, config.dnsServers])}` : null,
    signal => api.directBypass({ refreshAdapters: true }, signal));
  const { pending, run } = useAction(), busy = !!pending;
  function refresh() {
    r.reload();
    inventory.reload();
  }
  // A null draft follows the saved value. Refreshes and unrelated PUTs leave an edit in progress alone.
  const [nicDraft, setNic] = useState<string | null>(null), [dnsDraft, setDns] = useState<string | null>(null);
  const [url, setUrl] = useState(''), [result, setResult] = useState<DirectBypassProbeResult | null>(null);
  const nic = nicDraft ?? config?.interfaceName ?? '', dns = dnsDraft ?? config?.dnsServers.join(', ') ?? '';
  const adapters = inventory.data?.adapters ?? status?.adapters ?? [];
  const missing = [...new Set([config?.interfaceName, nic])].filter(name => name && !adapters.some(a => a.name === name));
  const labels = nicLabels(isMacPlatform());
  const selected = status?.bridgeRunning ? status.selected : (inventory.data ?? status)?.selected;
  const statusError = (config?.enabled && !status?.bridgeRunning && status?.error) || (inventory.data ?? status)?.error;

  function save(patch: UpdateDirectBypassRequest) {
    void run('save', async () => {
      const saved = await api.updateDirectBypass(patch);
      r.replace(saved);
      if (config?.mode === 'physical-nic') inventory.replace(saved); // Discard any pre-save scan.
      if (patch.interfaceName !== undefined) setNic(null);
      if (patch.dnsServers !== undefined) setDns(null);
      setResult(null);
      void s.recheckStartupNetwork().catch(() => {});
    });
  }
  function probe() {
    void run('probe', async () => {
      setResult(null);
      const probeResult = await api.probeDirectBypass({ url: url.trim() || undefined });
      setResult(probeResult);
      // A probe can restart a previously unavailable physical bridge.
      if (config?.enabled && config.mode === 'physical-nic') refresh();
    });
  }

  return <section className="stack direct-bypass" aria-label="网络直连（绕过代理）">
    <StartupNetworkBanner />
    <Section title="网络直连（绕过代理）" actions={<>
      {status && <span role="status"><DirectBypassBadge status={status} /></span>}
      <Btn icon={RefreshCw} busy={r.loading || inventory.loading} disabled={busy} onClick={refresh}>刷新网卡</Btn>
    </>} />
    {r.error && <Notice tone="bad" retry={r.reload}>{r.error}</Notice>}
    {inventory.error && <Notice tone="bad" retry={inventory.reload}>{inventory.error}</Notice>}
    {!status && r.loading && <Skeleton />}
    {status && config && <>
      {statusError && <Notice tone="bad">{statusError}{config.mode === 'physical-nic'
        ? ' 可改用「仅跳过系统代理」，无需 Python 或物理网卡。' : ' 网卡检测不影响「仅跳过系统代理」模式。'}</Notice>}
      <div className="grouped-list">
        <div className="setting-row">
          <div className="grow"><b>启用绕过代理直连</b><small>仅控制本应用原有直连方式。上方服务专用策略优先，系统路由可能经过 TUN。</small></div>
          <Toggle label="启用绕过代理直连" on={config.enabled} disabled={busy} change={() => save({ enabled: !config.enabled })} />
        </div>
        <div className="setting-row">
          <b className="grow">直连模式</b>
          <Choices label="直连模式" items={modes} value={config.mode} disabled={busy} change={mode => { if (mode !== config.mode) save({ mode }); }} />
        </div>
        {config.mode === 'physical-nic' && <>
          <form className="setting-row adapter-fields" onSubmit={e => {
            e.preventDefault();
            save({ interfaceName: nic.trim(), dnsServers: dns.trim().split(/[,，\s]+/).filter(Boolean) });
          }}>
            <Field label={labels.field}><select value={nic} disabled={busy} onChange={e => setNic(e.target.value)}>
              <option value="">{labels.auto}</option>
              {missing.map(name => <option key={name} value={name}>{name}（未检测到）</option>)}
              {adapters.map(a => <option key={a.index ?? a.name} value={a.name}>
                {[a.name, a.ipv4 || a.ipv6, a.metric != null && `${labels.rank} ${a.metric}`].filter(Boolean).join(' · ')}
              </option>)}
            </select></Field>
            <Field label="DNS 服务器（可选）" hint="留空时自动使用物理网卡 DNS。"><input value={dns} disabled={busy} onChange={e => setDns(e.target.value)}
              placeholder="例如 223.5.5.5, 119.29.29.29" /></Field>
            <Btn type="submit" icon={Save} disabled={busy || (nicDraft === null && dnsDraft === null)}>保存网卡与 DNS</Btn>
          </form>
          <div className="setting-row">
            <div className="grow">{selected ? <>
              <b>{status.bridgeRunning ? '当前网卡' : '候选网卡'}：{selected.name}</b>
              <small>IPv4：{selected.ipv4 || '—'} · IPv6：{selected.ipv6 || '—'}</small>
              <small>网关：{selected.gateway || '—'} · DNS：{selected.dnsServers.join(', ') || '—'}</small>
            </> : <small>{inventory.loading ? '正在检测物理网卡…' : '未检测到候选网卡'}</small>}</div>
            <Badge tone={status.bridgeRunning ? 'good' : 'muted'}>{status.bridgeRunning ? '直连桥运行中' : '直连桥未运行'}</Badge>
          </div>
        </>}
        <div className="setting-row">
          <div className="grow"><b>AI 文件直连下载（断点续传 / 并行 / 种子）</b><small>可部署内置直连脚本并写入 AI 客户端规则，让 AI 下载文件不走代理。</small></div>
          <Btn icon={ArrowRight} onClick={() => s.navigate('/extensions', 'direct-download')}>前往配置</Btn>
        </div>
        <form className="setting-row direct-fields" onSubmit={e => { e.preventDefault(); probe(); }}>
          <Field label="测试地址（可选）"><input value={url} disabled={busy} placeholder={PHUKET_BASE_URL} onChange={e => { setUrl(e.target.value); setResult(null); }} /></Field>
          <Btn icon={Activity} type="submit" busy={pending === 'probe'} disabled={busy}>测试当前路径</Btn>
        </form>
        {result && <div className="setting-row" role="status">
          <Badge tone={result.ok ? 'good' : 'bad'}>{result.ok ? '可达' : '测试失败'}</Badge>
          <div className="grow"><b>{result.statusCode != null ? `HTTP ${result.statusCode}` : '无 HTTP 响应'} · {ms(result.latencyMs)}</b>
            <small>{result.bypassUsed ? (result.mode === 'physical-nic' ? '已使用网卡桥' : '系统路由，可能经过 TUN') : '未指定直连'}{result.route && ` · ${result.route.name}`}{result.error && ` · ${result.error}`}</small>
          </div>
        </div>}
      </div>
    </>}
  </section>;
}
