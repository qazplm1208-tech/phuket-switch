import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from 'react';
import { ArrowLeftRight, ArrowRight, Eye, EyeOff, LockKeyhole, Plus, RefreshCw, Trash2, UserRound, UsersRound } from 'lucide-react';
import type { CodexAccountView, CodexQuotaWindow } from '@shared/types';
import { Badge, Btn, Empty, IconBtn, Modal, Notice, Section, Skeleton } from '../../components/ui';
import { useAction, useFeedback } from '../../lib/feedback';
import { usePoll, useResource } from '../../lib/resource';
import { useStudio } from '../../lib/studio';
import { num } from '../../lib/display';
import CodexHistory from './CodexHistory';
import '../../styles/codexAccounts.css';

const date = (n: number) => new Date(n).toLocaleString('zh-CN', { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit', hour12: false });
const hiddenEmail = (label: string) => label.replace(/^(.{1,2})[^@]*(@.*)$/, '$1•••$2');
const planName = (name: string | null) => name ? ({ promax: 'Pro Max', plus: 'Plus', pro: 'Pro', free: 'Free', team: 'Team', business: 'Business', enterprise: 'Enterprise', edu: 'Edu' } as Record<string, string>)[name] || name : null;

function duration(minutes: number | null, i: number) {
  if (!minutes) return i ? '次要额度' : '主要额度';
  if (minutes === 10080) return '每周额度';
  return (minutes % 1440 === 0 ? minutes / 1440 + ' 天' : minutes % 60 === 0 ? minutes / 60 + ' 小时' : minutes + ' 分钟') + '额度';
}
function QuotaWindow({ item, index, name }: { item: CodexQuotaWindow; index: number; name: string }) {
  const remaining = 100 - item.usedPercent;
  const title = (name === 'Codex' ? '' : name + ' · ') + duration(item.minutes, index);
  const reset = item.resetsAt;
  return <div className={'cq-window' + (remaining <= 10 ? ' low' : '')}>
    <div className="spread"><span>{title}</span><strong>剩余 {num(remaining)}%</strong></div>
    <progress aria-label={title + '剩余'} max={100} value={remaining} />
    <small>{!reset ? '官方未提供重置时间' : reset <= Date.now() ? '已到重置时间，请刷新确认' : date(reset) + ' 重置'}</small>
  </div>;
}

export default function CodexAccounts() {
  const bridge = window.phuketDesktop?.codexAccounts;
  const s = useStudio(), { notify, confirm } = useFeedback(), { pending, run } = useAction();
  const { data, error, loading, replace, reload } = useResource(bridge ? 'codex-accounts' : null, () => bridge!.list());
  const [visible, reveal] = useState(false), [selected, choose] = useState<CodexAccountView | null>(null);
  const activity = s.threadActivity;
  const task = useSyncExternalStore(activity.subscribe, activity.snapshot);
  const recovering = useRef(task.pending || !!task.notice);
  const [activatedId, setActivatedId] = useState<string>();
  const auto = useRef(''), cancelled = useRef(false);
  const current = data?.accounts.find(a => a.current);
  const owner = (current?.id ?? '-') + ':' + String(data?.official);
  useLayoutEffect(() => {
    if (data || error) activity.reconcile(error || data?.unavailable ? undefined : owner);
  }, [activity, data, error, owner]);
  const adding = pending === 'add' || data?.signingIn;
  const busy = !!pending || !!adding || !!data?.unavailable || task.pending;
  const label = (account: CodexAccountView) => visible ? account.label : hiddenEmail(account.label);
  function refresh(id: string) {
    void run('quota-' + id, async () => { replace(await bridge!.refresh(id)); });
  }
  useEffect(() => {
    if (!current || busy || auto.current === current.id) return;
    auto.current = current.id;
    // 跨页恢复只核对本机账号，不因回执返回而额外发起额度请求。
    if (recovering.current) { recovering.current = false; return; }
    if (Date.now() - (current.quota?.checkedAt ?? 0) > 60_000) refresh(current.id);
  }, [current, busy]);
  usePoll(reload, 2000, !!data?.signingIn && !pending);
  useEffect(() => {
    const check = () => { if (!pending && !selected) reload(); };
    window.addEventListener('focus', check);
    return () => window.removeEventListener('focus', check);
  }, [pending, selected, reload]);
  if (!bridge) return <Empty icon={UsersRound} title="请在 Phuket Switch 桌面端管理 Codex 账号或接续旧对话" note="网页端无法读取本机对话或访问系统加密存储。" />;
  if (!data) return error ? <Notice retry={reload}>{error}</Notice> : <Skeleton rows={3} />;

  const add = () => void run('add', async () => {
    cancelled.current = false;
    try {
      const after = await bridge.add();
      replace(after);
      notify('已保存官方账号', '当前登录未改变。选择新账号即可切换。');
    } catch (err) { if (!cancelled.current) throw err; }
    finally { reload(); }
  });
  const cancel = async () => {
    cancelled.current = true;
    try { replace(await bridge.cancel()); } catch { notify('未能取消登录', '请稍后重试。', true); }
  };
  const activate = () => selected && void run('switch', async () => {
    try {
      const result = await bridge.activate(selected.id, current?.id ?? null);
      replace(result);
      s.refreshProviders(); s.proxyResource.reload();
      setActivatedId(selected.id);
    } finally { choose(null); reload(); }
  });
  const remove = (account: CodexAccountView) => void run('remove', async () => {
    if (!await confirm('移除备用账号？', '仅删除本机保存的「' + label(account) + '」登录。不会注销官方账号。', '移除')) return;
    replace(await bridge.remove(account.id));
    notify('已移除备用账号');
  });
  const addButton = <Btn kind="primary" icon={Plus} onClick={add} disabled={busy || !!data.storageWarning} busy={adding}>添加账号</Btn>;
  return <div className="cq-panel">
    <Section title="Codex 官方账号" count={data.accounts.length} actions={<>
      {data.accounts.length > 0 && <IconBtn icon={visible ? EyeOff : Eye} label={visible ? '隐藏账号邮箱' : '显示账号邮箱'} onClick={() => reveal(!visible)} />}
      {data.accounts.length > 1 && <Btn icon={RefreshCw} busy={pending === 'all'} disabled={busy} onClick={() => void run('all', async () => {
        for (const account of data.accounts) replace(await bridge.refresh(account.id));
      })}>刷新全部</Btn>}
      {!!data.accounts.length && addButton}
    </>} />
    {error && <Notice retry={reload}>{error}</Notice>}
    {data.unavailable && <Notice retry={reload}>{data.unavailable}</Notice>}
    {data.storageWarning && <Notice retry={reload}>{data.storageWarning}</Notice>}
    {adding && <div className="cq-wait card spread" role="status"><div><b>等待浏览器授权</b><p>在官方页面选择要添加的账号，完成后自动返回。</p></div><Btn onClick={() => void cancel()}>取消登录</Btn></div>}
    <CodexHistory key={owner + ':' + task.revision + ':' + !!(data.unavailable || error)} owner={owner} activity={activity} task={task}
      switched={!!activatedId && activatedId === current?.id && data.official}
      blocked={data.unavailable || error ? '暂时无法读取 Codex 配置。请按上方提示处理后重试。'
        : adding ? '请先完成或取消账号登录。'
        : pending?.startsWith('quota-') || pending === 'all' ? '额度刷新完成后即可选择对话。'
        : pending ? '正在处理账号操作，请稍候。' : ''} />
    {!data.accounts.length && !adding && <Empty icon={UsersRound} title="添加你的 ChatGPT 账号" note="使用系统浏览器登录，无需填写 API Key。已有 Codex 登录会自动显示。" action={addButton} />}
    {data.accounts.map(account => {
      const quota = account.quota, isActive = account.current && data.official;
      const plan = planName(quota?.plan || account.plan);
      const querying = pending === 'quota-' + account.id;
      return <article key={account.id} className={'card cq-account' + (isActive ? ' active' : '')} aria-label={label(account)}>
        <header className="cq-head">
          <span className="cq-avatar"><UserRound size={18} /></span>
          <div className="grow">
            <div className="cq-name"><h3>{label(account)}</h3>
              {plan && <Badge>{plan}</Badge>}
              {account.current && <Badge dot tone={isActive ? 'good' : 'amber'}>{isActive ? '当前配置' : '已登录 · 供应商模式'}</Badge>}
            </div>
            <small>{'账号 ' + account.id.slice(0, 6)}{quota && ' · ' + date(quota.checkedAt) + ' 更新'}{account.error && quota && ' · 上次结果'}</small>
          </div>
          <div className="actions">
            <Btn kind="ghost" icon={RefreshCw} disabled={busy} busy={querying} onClick={() => refresh(account.id)}>刷新额度</Btn>
            {!isActive && <Btn kind="primary" icon={ArrowLeftRight} disabled={busy || !!data.storageWarning} onClick={() => choose(account)}>{account.current ? '使用官方订阅' : '切换账号'}</Btn>}
            {!account.current && <IconBtn icon={Trash2} label="移除备用账号" disabled={busy} onClick={() => remove(account)} />}
          </div>
        </header>
        {account.error && <Notice tone="bad">{account.error}{quota && ' 下方保留上次数据。'}</Notice>}
        {quota && <>
          {quota.allowed === false && <Notice>官方暂未开放套餐内常规用量，请以官方客户端提示为准。</Notice>}
          <div className="cq-meters">
            {quota.buckets.flatMap((bucket, i) => bucket.windows.map((w, j) => <QuotaWindow item={w} index={j} name={bucket.name} key={i + '-' + j} />))}
            {quota.credits !== null && <div className="cq-balance"><small>额外点数</small><b>{quota.credits}</b></div>}
          </div>
          {!quota.buckets.length && <small>官方未提供分时额度。</small>}
        </>}
        {!quota && !account.error && <p className="cq-empty">{querying || pending === 'all' ? '正在向 Codex 查询…' : '尚未查询额度。可单独刷新，无需切换账号。'}</p>}
      </article>;
    })}
    <div className="cq-note"><LockKeyhole size={14} /><p>备用登录保存在本机系统加密存储中。额度来自 Codex，按官方返回的时间窗口展示，重置时间为本地时间。</p></div>
    <div className="cq-link"><Btn kind="ghost" icon={ArrowRight} onClick={() => s.selectClient('codex')}>前往 Codex 供应商</Btn></div>
    {selected && <Modal title="切换 Codex 官方账号" busy={!!pending} close={() => choose(null)}>
      <div className="form-stack">
        <p>将使用 <b>{label(selected)}</b>（{selected.id.slice(0, 6)}）的官方订阅。</p>
        {!data.official && <p>Codex 将改用官方线路。原供应商配置会保留，切回时恢复此前的接管方式。</p>}
        <p className="muted">切换不会关闭客户端。请等任务结束后重启 Codex。旧对话仍属于原线路，如需带到新线路，请选择「接续旧对话」。</p>
        <div className="modal-foot"><Btn onClick={() => choose(null)} disabled={!!pending}>取消</Btn>
          <Btn kind="primary" icon={ArrowLeftRight} busy={pending === 'switch'} disabled={loading} onClick={activate}>确认切换</Btn></div>
      </div>
    </Modal>}
  </div>;
}
