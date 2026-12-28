import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Copy, Eye, FileDown, FolderOpen, MessageSquareText, Save, ShieldCheck, Trash2 } from 'lucide-react';
import type { DesktopFeedback, FeedbackDiagnostics, FeedbackDraft, FeedbackReview } from '../desktop';
import { useFeedback } from '../lib/feedback';
import { useStudio } from '../lib/studio';
import { Btn, Modal } from './ui';
import FeedbackProgress from './FeedbackProgress';
import { canRetryDelivery, checkedTracking, progressHint, safeFeedbackMessage, writingHint, type DeliveryRecord, type FeedbackTracking } from './feedbackState';
import './FeedbackCenter.css';

const openEvent = 'phuket:open-feedback';
const categories = [
  ['config', '配置与切换'], ['network', '网络与代理'],
  ['bug', '问题报告'], ['usage', '用量与计费'], ['performance', '性能与卡顿'],
  ['interface', '更新与安装'], ['feature', '功能建议'], ['other', '其他'],
] as const;
const options = [
  ['environment', '版本与环境', '应用版本、系统和架构'],
  ['requests', '请求概况', '成功、失败及耗时中位数'],
  ['cache', '缓存汇总', '有效样本及缓存命中率'],
  ['update', '更新状态', '只附当前状态，不检查更新'],
] as const;

function desktopFeedback() {
  return window.phuketDesktop?.isElectron ? window.phuketDesktop.feedback : undefined;
}

// 入口只传固定分类，不带错误原文、请求、账号或诊断选项。
type EntryKind = 'other' | 'network' | 'interface';
export function FeedbackEntry({ sidebar = false, label = '反馈与建议', kind = 'other' }: { sidebar?: boolean; label?: string; kind?: EntryKind }) {
  if (!desktopFeedback()) return null;
  const open = () => window.dispatchEvent(new CustomEvent(openEvent, { detail: kind }));
  if (sidebar) return <button type="button" data-feedback="open" className="tutorial-link feedback-launcher" title={label} aria-label={label} onClick={open}>
    <MessageSquareText size={16} /><span>{label}</span>
  </button>;
  return <Btn data-feedback={kind === 'interface' ? 'open-update' : 'open-logs'} icon={MessageSquareText} onClick={open}>{label}</Btn>;
}

type Form = FeedbackDraft & { diagnostics: FeedbackDiagnostics };
function startForm(draft: FeedbackDraft = { kind: 'other', body: '' }): Form {
  return { ...draft, diagnostics: { environment: false, requests: false, cache: false, update: false } };
}
function download(markdown: string) {
  const file = new Blob([markdown], { type: 'text/markdown;charset=utf-8' });
  const link = document.createElement('a');
  const local = URL.createObjectURL(file);
  try {
    link.href = local;
    link.download = 'Phuket-Switch-反馈与建议.md';
    document.body.append(link);
    link.click();
  } finally {
    link.remove();
    window.setTimeout(() => URL.revokeObjectURL(local), 30_000);
  }
}

type Review = FeedbackReview & { source: Form };
type Submission = DeliveryRecord & { source: Form };

function FeedbackDialog({ bridge, kind, close }: { bridge: DesktopFeedback; kind: EntryKind; close: () => void }) {
  const { confirm } = useFeedback(), { updateState } = useStudio();
  const [form, setForm] = useState(() => startForm({ kind, body: '' }));
  const [saved, setSaved] = useState<FeedbackDraft | null>(null);
  const [review, setReview] = useState<Review>();
  const [info, setInfo] = useState<{ text: string; error?: boolean }>();
  const [busy, setBusy] = useState('');
  const [progress, setProgress] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [submission, setSubmission] = useState<Submission>();
  const [tracking, setTracking] = useState<FeedbackTracking>({ code: '' });
  const [expired, setExpired] = useState(false);
  const lock = useRef(false);
  const navigation = useRef<HTMLDivElement>(null), previewText = useRef<HTMLPreElement>(null);
  // 编辑产生新对象，即使改回原文也要重新预览。复制、导出和提交共享同一份快照。
  const active = review?.source === form ? review : undefined;
  const markdown = active?.markdown ?? '';
  const previous = submission?.source === form ? submission : undefined;
  const sent = previous?.state === 'sent';
  const retryable = canRetryDelivery(previous, tracking);
  const maySend = !!markdown && !!active?.ticket && !expired && (!previous || retryable);
  const size = Array.from(form.body).length, valid = !!form.body.trim() && size <= 4000;
  const dirty = !sent && !!form.body.trim() && (saved?.kind !== form.kind || saved.body !== form.body);
  useLayoutEffect(() => {
    const body = navigation.current?.closest('.modal-body');
    if (body) body.scrollTop = 0;
  }, [progress]);
  useLayoutEffect(() => {
    const text = previewText.current;
    if (!text || !active) return;
    text.scrollTop = 0;
    text.focus({ preventScroll: true });
    const panel = text.closest('.modal-body');
    if (panel && text.getBoundingClientRect().top >= panel.getBoundingClientRect().bottom - 60) {
      text.closest('.feedback-preview')?.scrollIntoView({ block: 'start' });
    }
  }, [active]);
  useEffect(() => {
    const ticket = review?.ticket;
    if (!ticket || !review.expiresAt) return;
    const timer = window.setTimeout(() => {
      setExpired(true); setConfirming(false);
    }, Math.max(0, review.expiresAt - Date.now()));
    return () => {
      window.clearTimeout(timer);
      void bridge.discardPreview(ticket).catch(() => {});
    };
  }, [bridge, review]);
  const replace = (next: Form) => {
    setForm(next); setReview(undefined); setSubmission(undefined); setInfo(undefined); setConfirming(false); setExpired(false);
  };
  const notice = (text: string, error = false) => setInfo(text ? { text: safeFeedbackMessage(text), error } : undefined);
  async function run(action: string, task: () => Promise<void>) {
    if (lock.current) return;
    lock.current = true;
    setBusy(action); setInfo(undefined);
    try { await task(); }
    catch (e) { notice(e instanceof Error ? e.message : '反馈操作未完成，请重试。', true); }
    finally { lock.current = false; setBusy(''); }
  }
  const leave = () => void run('close', async () => {
    if (!dirty || await confirm('关闭反馈窗口？', '当前编辑尚未保存，关闭后将丢失。不会自动发送或保存。', '放弃编辑')) close();
  });
  const preview = () => void run('preview', async () => {
    setReview(undefined); setExpired(false);
    if (tracking.current?.state === 'not_found') setTracking({ code: tracking.code });
    // 只使用已有状态枚举，不调用更新器，也不传递错误原文、地址或版本说明。
    const status = form.diagnostics.update && updateState
      ? updateState.retryAt ? 'retry' : updateState.error ? 'error' : updateState.status : undefined;
    const result = await bridge.preview(form, status);
    setReview({ source: form, ...result });
    notice(result.ticket && !previous ? '请核对预览。复制和导出不会提交。' : '已生成本机预览，可复制或导出。');
  });
  const save = () => void run('save', async () => {
    const draft = { kind: form.kind, body: form.body };
    await bridge.saveDraft(draft);
    setSaved(draft);
    notice('已加密保存到本机，仅包含分类和原文。');
  });
  const read = () => void run('read', async () => {
    const draft = await bridge.readDraft();
    if (!draft) { notice('本机还没有保存的草稿。'); return; }
    if (dirty && !await confirm('读取本机草稿？', '这会替换当前编辑的文字，所有诊断选项将关闭。', '读取并替换')) return;
    replace(startForm(draft)); setSaved(draft);
    notice('已读取草稿，诊断选项已全部关闭。');
  });
  const clear = () => void run('clear', async () => {
    if (!await confirm('清除本机草稿？', '已保存的草稿、当前输入和预览都会清除。查询凭条和已导出的文件不受影响。', '清除草稿')) return;
    await bridge.clearDraft(true);
    replace(startForm()); setSaved(null);
    notice('已清除本机草稿和当前输入。');
  });
  const copy = () => void run('copy', async () => {
    if (!markdown) return;
    try { await navigator.clipboard.writeText(markdown); notice('已复制预览中的 Markdown。'); }
    catch { notice('复制失败，请选中预览文字后手动复制。', true); }
  });
  const exportFile = () => {
    if (!markdown || lock.current) return;
    try { download(markdown); notice('已请求保存 Markdown 文件。'); }
    catch { notice('未能导出文件，请复制预览内容后自行保存。', true); }
  };
  const submit = () => void run('submit', async () => {
    if (!confirming || !maySend || !active?.ticket) return;
    setConfirming(false);
    setTracking({ code: previous?.code ?? tracking.code });
    // 不重读诊断，不传正文、地址或产品。主进程只认刚才核对过的短期票据。
    const delivery = await bridge.submit({ ticket: active.ticket, accept: true });
    setTracking(checkedTracking(delivery, delivery.code));
    setSubmission({ source: form, code: delivery.code, state: delivery.state });
    setProgress(true);
  });
  const switchTab = (tab: boolean) => { setProgress(tab); setInfo(undefined); };
  const update = (next: FeedbackTracking) => {
    setTracking(next);
    const delivery = next.current;
    if (delivery) setSubmission(s => s?.code === delivery.code ? { ...s, state: delivery.state } : s);
  };
  const retry = () => { switchTab(false); setConfirming(true); };
  const deliveryHint = progress ? progressHint(tracking) : writingHint(previous, tracking);
  const fallback = progress ? '查询和更新结果仅在你主动操作时联网。'
    : '草稿仅在本机加密保存。预览、复制和导出不会提交。';
  const status = busy === 'status' ? '正在查询最新进度…' : busy === 'result' ? '正在更新处理结果…'
    : busy === 'submit' ? '正在等待提交回执…' : busy === 'preview' ? '正在本机生成脱敏预览…'
    : [deliveryHint, info?.text, !progress && expired && !sent ? '预览已过期，请重新预览后再确认提交。' : ''].filter(Boolean).join(' ') || fallback;

  return <Modal title="反馈与建议" eyebrow="Phuket Switch" className="feedback-center" wide busy={!!busy} close={leave}
    footer={<>
      <p role={info?.error ? 'alert' : 'status'} className={'feedback-status' + (info?.error ? ' bad' : '')}>{status}</p>
      {progress ? <Btn className="feedback-return" onClick={() => switchTab(false)} disabled={!!busy}>返回撰写</Btn> :
        <div className="feedback-commands">
          <div className="actions">
            <Btn icon={FolderOpen} data-feedback="read" disabled={!!busy} busy={busy === 'read'} onClick={read}>读取草稿</Btn>
            <Btn icon={Save} data-feedback="save" disabled={!!busy || !valid} busy={busy === 'save'} onClick={save}
              title="使用系统安全存储加密保存分类和原文，替换上次的草稿">保存草稿</Btn>
            <Btn kind="ghost" icon={Trash2} data-feedback="clear" disabled={!!busy} onClick={clear}>清除草稿</Btn>
          </div>
          <div className="actions">
            <Btn kind={markdown ? 'secondary' : 'primary'} icon={Eye} data-feedback="preview" disabled={!!busy || !valid} busy={busy === 'preview'} onClick={preview}>
              {markdown ? '重新预览' : '生成脱敏预览'}
            </Btn>
            <Btn icon={Copy} data-feedback="copy" disabled={!markdown || !!busy} busy={busy === 'copy'} onClick={copy}>复制 Markdown</Btn>
            <Btn icon={FileDown} data-feedback="export" disabled={!markdown || !!busy} onClick={exportFile}>导出 .md</Btn>
            <Btn kind="primary" data-feedback="submit" disabled={!!busy || !maySend} busy={busy === 'submit'} onClick={() => setConfirming(true)}>
              {retryable ? '原码重试' : previous && tracking.stale && previous.code === tracking.code ? '请先查询'
                : sent ? '已提交' : previous ? '待核实' : '提交反馈'}
            </Btn>
          </div>
        </div>}
    </>}>
    <div ref={navigation} className="feedback-nav spread">
      <div className="segments" role="group" aria-label="反馈操作">
        <button type="button" data-feedback="write" disabled={!!busy} aria-pressed={!progress} className={!progress ? 'selected' : ''} onClick={() => switchTab(false)}>撰写反馈</button>
        <button type="button" data-feedback="progress" disabled={!!busy} aria-pressed={progress} className={progress ? 'selected' : ''} onClick={() => switchTab(true)}>查询进度</button>
      </div>
      <small>收件方：与 Codex Studio 共用的维护者私有收件箱</small>
    </div>
    {progress ? <FeedbackProgress bridge={bridge} tracking={tracking} busy={busy} run={run} notice={notice} onChange={update}
      retry={maySend && retryable ? retry : undefined} /> : <div className="feedback-columns">
      <div className="feedback-editor">
        <label className="feedback-kind">分类
          <select data-feedback="kind" value={form.kind} disabled={!!busy}
            onChange={e => replace({ ...form, kind: e.target.value as FeedbackDraft['kind'] })}>
            {categories.map(([key, name]) => <option key={key} value={key}>{name}</option>)}
          </select>
        </label>
        <label className="field feedback-text">
          <span className="spread">问题或建议<small className={size > 4000 ? 'bad' : ''}>{size} / 4000</small></span>
          <textarea autoFocus rows={4} maxLength={8000} spellCheck={false} autoComplete="off" autoCorrect="off"
            data-feedback="body" placeholder="写一句话即可，比如：打开请求日志后页面空白。" value={form.body} disabled={!!busy}
            onChange={e => replace({ ...form, body: e.target.value })} />
          <small>{size > 4000 ? '请将内容缩短到 4000 字以内。' : '请勿粘贴完整日志、对话、账号或凭据。'}</small>
        </label>
        <fieldset disabled={!!busy} className="feedback-options">
          <legend>附加诊断 <small>可选 · 仅在预览时读取</small></legend>
          <div>{options.map(([key, name, detail]) => <label key={key}>
            <input type="checkbox" data-feedback={key} checked={form.diagnostics[key]}
              onChange={e => replace({ ...form, diagnostics: { ...form.diagnostics, [key]: e.target.checked } })} />
            <span>{name}<small>{detail}</small></span>
          </label>)}</div>
        </fieldset>
        <small>请求与缓存只汇总最近 20 条模型请求，不附原始记录。</small>
      </div>
      <section className="feedback-preview" aria-label="脱敏预览">
        <div className="spread"><h3>脱敏预览</h3><small>Markdown</small></div>
        {markdown ? <pre ref={previewText} data-feedback="markdown" tabIndex={0} aria-label="完整脱敏内容">{markdown}</pre> : <div className="feedback-placeholder">
          <ShieldCheck size={25} />
          <b>先预览，再决定是否提交</b>
          <p>这里会显示完整的脱敏文本。修改内容或诊断选项后，需要重新预览。</p>
        </div>}
      </section>
    </div>}
    {confirming && active && maySend && <Modal title={retryable ? '确认以原查询码重试' : '确认提交反馈'}
      className="feedback-confirm" wide busy={!!busy} close={() => setConfirming(false)}
      footer={<><Btn autoFocus onClick={() => setConfirming(false)}>取消</Btn>
        <Btn kind="primary" data-feedback="confirm-submit" disabled={!!busy} onClick={e => { if (e.detail <= 1) submit(); }}>{retryable ? '确认原码重试' : '确认提交'}</Btn></>}>
      <div className="stack">
        <p>收件方：<b>与 Codex Studio 共用的维护者私有收件箱</b>。不会直接发布到 GitHub。</p>
        <p>产品：Phuket Switch（switch） · 分类：{categories.find(([key]) => key === active.kind)?.[1]}（{active.kind}）</p>
        <div><h3>标题</h3><p className="feedback-review-title">{active.title}</p></div>
        <div><h3>完整正文</h3><pre className="feedback-review-body">{active.body}</pre></div>
        <small>点击确认后，将发送上述产品、分类、标题和正文，以及查询码和确认标记。查询码会先在本机加密保存，服务端保留反馈 90 天。</small>
      </div>
    </Modal>}
  </Modal>;
}
export default function FeedbackCenter() {
  const [entry, setEntry] = useState<EntryKind>();
  const bridge = desktopFeedback();
  useEffect(() => {
    if (!bridge) return;
    const show = (event: Event) => {
      const kind = event instanceof CustomEvent ? event.detail : undefined;
      setEntry(current => current ?? (kind === 'interface' || kind === 'network' ? kind : 'other'));
    };
    window.addEventListener(openEvent, show);
    return () => window.removeEventListener(openEvent, show);
  }, [bridge]);
  return entry && bridge ? <FeedbackDialog bridge={bridge} kind={entry} close={() => setEntry(undefined)} /> : null;
}
