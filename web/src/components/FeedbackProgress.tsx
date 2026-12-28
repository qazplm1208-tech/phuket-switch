import { useState } from 'react';
import { Copy, ExternalLink, Eye, EyeOff, FolderOpen, Search } from 'lucide-react';
import type { DesktopFeedback, FeedbackReceipt, LocalFeedbackEntry } from '../desktop';
import { Badge, Btn, Modal } from './ui';
import { checkedTracking, feedbackStatuses as statuses, safeFeedbackMessage, validFeedbackCode, verifiedReceipt, type FeedbackTracking } from './feedbackState';

const stamp = (value: number) => new Date(value).toLocaleString('zh-CN', { hour12: false });
const issuePattern = /^https:\/\/github\.com\/qazplm1208-tech\/phuket-switch\/issues\/[1-9]\d{0,9}$/;

interface Props {
  bridge: DesktopFeedback;
  tracking: FeedbackTracking;
  busy: string;
  run: (name: string, task: () => Promise<void>) => Promise<void>;
  onChange: (value: FeedbackTracking) => void;
  notice: (text: string, error?: boolean) => void;
  retry?: () => void;
}

export default function FeedbackProgress({ bridge, tracking, busy, run, onChange, notice, retry }: Props) {
  const { code, current } = tracking;
  const [shown, setShown] = useState(false);
  const [entries, setEntries] = useState<LocalFeedbackEntry[]>();
  const [answer, setAnswer] = useState<{ receipt: FeedbackReceipt; result: 'resolved' | 'open' }>();
  const receipt = verifiedReceipt(tracking);
  const issue = receipt?.issueUrl && issuePattern.test(receipt.issueUrl) ? receipt.issueUrl : undefined;
  const valid = validFeedbackCode(code);
  function edit(value: string, stale?: FeedbackTracking['stale']) {
    onChange({ code: value.trim(), stale });
    setShown(false); setAnswer(undefined); setEntries(undefined); notice('');
  }
  const query = () => void run('status', async () => {
    if (!valid) return;
    // 主进程在请求开始时即撤销上次的更新授权，切页后也不能恢复旧详情。
    edit(code);
    try { onChange(checkedTracking(await bridge.status({ code }), code)); }
    catch (e) { onChange({ code, stale: 'status' }); throw e; }
  });
  const local = () => void run('receipts', async () => {
    edit(code, tracking.stale);
    const records = await bridge.receipts();
    setEntries(records);
    if (!records.length) notice('本机没有最近 90 天的反馈凭条。');
  });
  const copy = () => void run('copy-code', async () => {
    try { await navigator.clipboard.writeText(code); notice('已复制查询码，请妥善保管。'); }
    catch { notice('复制失败，请显示查询码后手动复制。', true); }
  });
  const respond = () => void run('result', async () => {
    if (!answer || !receipt || answer.receipt !== receipt || answer.result === receipt.status) return;
    edit(code);
    try {
      const result = await bridge.result({ code, result: answer.result, accept: true });
      onChange(checkedTracking(result, code, { id: receipt.id, result: answer.result }));
      notice('已更新处理结果。');
    } catch (e) { onChange({ code, stale: 'result' }); throw e; }
  });
  return <section className="feedback-progress stack" aria-label="凭码查询进度">
    <div className="spread">
      <h3>Phuket Switch 查询码</h3>
      <Btn icon={FolderOpen} data-feedback="receipts" disabled={!!busy} busy={busy === 'receipts'} onClick={local}>读取本机凭条</Btn>
    </div>
    <div className="feedback-query">
      <input data-feedback="code" aria-label="反馈查询码" type={shown ? 'text' : 'password'} placeholder="请输入完整的 FB1- 查询码"
        spellCheck={false} autoComplete="off" autoCapitalize="off" autoCorrect="off" disabled={!!busy} maxLength={80}
        value={code} onChange={e => edit(e.target.value)} />
      <Btn icon={shown ? EyeOff : Eye} disabled={!code || !!busy} onClick={() => setShown(v => !v)}>{shown ? '隐藏' : '显示'}</Btn>
      <Btn icon={Copy} disabled={!valid || !!busy} data-feedback="copy-code" onClick={copy}>复制查询码</Btn>
      <Btn kind="primary" icon={Search} data-feedback="status" disabled={!valid || !!busy} busy={busy === 'status'} onClick={query}>查询进度</Btn>
    </div>
    <small>凭码即可查看进度、更新处理结果，无需登录。请勿公开查询码。选取本机凭条只会填入查询码，不会自动联网。</small>
    {!!entries?.length && <div className="feedback-history" aria-label="本机加密凭条">
      {entries.map((entry, i) => <button type="button" disabled={!!busy} key={i} data-feedback="receipt"
        onClick={() => { edit(entry.code); notice('已填入查询码，点击“查询进度”获取最新状态。'); }}>
        <span>{entry.id || '待核实送达状态'}</span><small>{stamp(entry.createdAt)}</small>
      </button>)}
    </div>}
    {current && (current.notice || !receipt) && <div className="feedback-notice" role="status">
      <b>{current.state === 'pending' ? '尚未确认送达' : current.state === 'not_found' ? '未查到记录'
        : receipt ? '已有回执' : '已有本机凭条，请查询最新进度'}</b>
      {current.notice && <p>{safeFeedbackMessage(current.notice)}</p>}
      {current.state === 'not_found' && current.retryable && retry && <Btn data-feedback="retry" disabled={!!busy} onClick={retry}>核对原文并重试</Btn>}
      {current.state === 'not_found' && !(current.retryable && retry) &&
        <small>如已保留相同的本机草稿，请重新预览原文。相同内容会沿用原查询码。</small>}
    </div>}
    {receipt && <div className="feedback-receipt stack" data-feedback="receipt-detail">
      <div className="spread"><h3>Phuket Switch · {receipt.id}</h3><Badge>{statuses[receipt.status]}</Badge></div>
      <p>{receipt.message || '维护者暂未补充进展。'}</p>
      <small>更新于 {stamp(receipt.updatedAt)} · 服务保留反馈 90 天</small>
      <div className="actions">
        {receipt.status !== 'resolved' && <Btn data-feedback="result-resolved" disabled={!!busy} onClick={() => setAnswer({ receipt, result: 'resolved' })}>已解决</Btn>}
        {receipt.status !== 'open' && <Btn data-feedback="result-open" disabled={!!busy} onClick={() => setAnswer({ receipt, result: 'open' })}>仍有问题</Btn>}
        {issue && <Btn icon={ExternalLink} disabled={!!busy} onClick={() => void run('issue', async () => {
          try { await window.phuketDesktop?.openExternal(issue); }
          catch { notice('无法打开此反馈对应的公开问题。', true); }
        })}>查看公开问题 #{issue.split('/').at(-1)}</Btn>}
      </div>
    </div>}
    {answer && receipt && answer.receipt === receipt && <Modal title="确认更新处理结果" close={() => setAnswer(undefined)} busy={!!busy}
      footer={<><Btn autoFocus disabled={!!busy} onClick={() => setAnswer(undefined)}>取消</Btn>
        <Btn kind="primary" data-feedback="confirm-result" disabled={!!busy} onClick={e => { if (e.detail <= 1) respond(); }}>确认更新</Btn></>}>
      <p>将 Phuket Switch 反馈 {receipt.id} 标记为“{statuses[answer.result]}”？</p>
      <p className="feedback-status">只向与 Codex Studio 共用的维护者私有收件箱发送产品、原查询码和处理结果，不再次发送反馈正文。</p>
    </Modal>}
  </section>;
}
