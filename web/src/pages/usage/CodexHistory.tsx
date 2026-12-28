import { useId, useLayoutEffect, useRef, useState } from 'react';
import { Copy, GitFork, Search } from 'lucide-react';
import type { CodexThreadPage, CodexThreadResult, CodexTranscript } from '@shared/types';
import { Btn, Modal, Notice, Section } from '../../components/ui';
import { copyText, useFeedback } from '../../lib/feedback';
import type { ActivitySnapshot, ThreadActivity } from '../../lib/threadActivity';
import { checkedRoute, rowBlocked, threadIdentity, threadSearch, threadTitle, type ThreadRow } from './codexThreadView';

type Choice = { row: ThreadRow; text: boolean };
type Page = CodexThreadPage & { route: string; number: number };

export default function CodexHistory({ blocked, owner, activity, task, switched }: {
  blocked: string; owner: string; activity: ThreadActivity; task: ActivitySnapshot; switched: boolean;
}) {
  const { pending } = task;
  const notice = activity.noticeFor(owner);
  const processing = activity.pendingHint();
  useLayoutEffect(() => () => activity.detach(), [activity]);
  const bridge = window.phuketDesktop?.codexAccounts;
  const { notify } = useFeedback(), prefix = useId();
  const [page, setPage] = useState<Page>();
  const [query, setQuery] = useState(''), [open, setOpen] = useState(false);
  const [picked, pick] = useState<Choice>(), [error, fail] = useState('');
  const [result, setResult] = useState<CodexThreadResult & { source: string }>();
  const [view, preview] = useState<CodexTranscript & { source: string }>();
  const searchField = useRef<HTMLInputElement>(null), receipt = useRef<HTMLDivElement>(null);
  const routeLabel = useRef<HTMLDivElement>(null), list = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const field = searchField.current;
    if (!page || !field) return;
    // 矮窗口里列表可能完全落在首屏外。只在本次查询返回时定位，不跟随后台刷新抢焦点。
    if (document.activeElement === document.body || document.activeElement?.closest('.cq-history')) {
      field.focus({ preventScroll: true });
      if (field.getBoundingClientRect().bottom + 176 > window.innerHeight) {
        field.form?.scrollIntoView({ block: 'start' });
      }
    }
  }, [page]);
  useLayoutEffect(() => {
    // 仅在回执挤走下方对话时定位，保留列表本身的滚动位置。
    if (result && list.current && list.current.getBoundingClientRect().bottom > window.innerHeight) {
      routeLabel.current?.scrollIntoView({ block: 'start' });
    } else if (result || view) receipt.current?.scrollIntoView({ block: 'nearest' });
  }, [result, view]);
  if (!bridge?.threads || !bridge.continueThread || !bridge.transcript) return <section className="card cq-history">
    <Section title="接续旧对话" />
    <p className="muted">当前桌面版本不支持接续，请使用支持对话接续的 Phuket Switch 桌面端。</p>
  </section>;

  const busy = !!blocked || pending;
  const search = threadSearch(query);
  const reset = () => { fail(''); pick(undefined); preview(undefined); setResult(undefined); };
  // 修改条件即撤下旧列表、票据和文字，不能对旧结果执行新查询的操作。
  const edit = (value: string) => { reset(); setPage(undefined); setQuery(value); };
  const load = (next?: string) => {
    if (busy || activity.snapshot().pending || search.error) return;
    const number = next && page ? page.number + 1 : 1;
    edit(search.query);
    setOpen(true);
    activity.run(owner, 'list', () => bridge.threads!(search.query, next),
      data => setPage({ ...data, number, route: checkedRoute(data, search.query) }),
      e => fail(e instanceof Error ? e.message : '读取本机对话失败，请刷新后重试。'));
  };
  const choose = (row: ThreadRow, text: boolean) => {
    reset();
    pick({ row, text });
  };
  const submit = () => {
    if (!picked || busy || activity.snapshot().pending || !page?.items.includes(picked.row) || rowBlocked(picked.row, page.items)) return;
    const source = threadIdentity(picked.row) + ' · ' + threadTitle(picked.row);
    reset();
    const failed = (e: unknown) => fail(e instanceof Error ? e.message : '无法接续，请刷新列表。');
    if (picked.text) {
      activity.run(owner, 'text', () => bridge.transcript!(picked.row.ticket, true),
        value => preview({ ...value, source }), failed);
    } else {
      activity.run(owner, 'fork', () => bridge.continueThread!(picked.row.ticket, true),
        value => setResult({ ...value, source }), failed);
    }
  };
  return <section className="card cq-history" aria-label="接续旧对话">
    <Section title="接续旧对话" actions={
      open ? <Btn disabled={pending} onClick={() => { setOpen(false); edit(''); }}>收起</Btn> :
        <Btn disabled={busy} icon={GitFork} aria-describedby={prefix + '-intro'} onClick={() => void load()}>选择对话</Btn>
    } />
    <p className="muted" id={prefix + '-intro'}>官方订阅和 API 供应商之间可接续旧对话。原对话保留，两个分支不会自动同步。</p>
    {switched && !open && <p role="status">已切换到 Codex 官方账号。请等任务结束后重启 Codex。要接续 API 线路的旧对话，请点「选择对话」。</p>}
    {blocked && <p className="muted" role="status">{blocked}</p>}
    {!open && (pending || notice) && <p role="status">
      {pending ? processing : notice}
    </p>}
    {open && <>
      <form className="cq-find" onSubmit={e => { e.preventDefault(); void load(); }}>
        <input ref={searchField} type="search" aria-label="查找旧对话" placeholder="标题、Codex 对话链接或完整 ID" value={query}
          autoComplete="off" spellCheck={false} aria-invalid={!!search.error} aria-describedby={prefix + '-search'}
          onChange={e => edit(e.target.value)} disabled={busy} />
        <Btn type="submit" icon={Search} busy={pending && !page} disabled={busy || !!search.error}>查询 / 刷新</Btn>
      </form>
      <div id={prefix + '-search'} role="status" className="muted cq-search-hint">
        {search.error || (pending ? processing
          : !page && !error ? '按 Enter 或点“查询 / 刷新”查看匹配项。清空后查询可返回完整列表。' : '')}
      </div>
      {error && <Notice tone="bad">{error}</Notice>}
      {page && <>
        <div ref={routeLabel} className="spread" role="status"><strong>{page.route}</strong><small className="muted">第 {page.number} 页 · 本机未归档主对话</small></div>
        {!page.items.length ? <p className="muted" role="status">未找到对话。请核对来源线路和当前账号；已归档的对话不在这里。未命名对话可用完整链接查找。</p>
          : page.items.some(row => threadTitle(row) === '未命名对话') && <p className="muted">未命名对话请核对短 ID 和更新时间，或粘贴完整对话链接查找。</p>}
        {result && <div className="cq-receipt" ref={receipt} role="status">
          <small>原对话 · {result.source}</small>
          <div className="spread">
            <strong>{result.existing ? '已找到原先的接续分支' : '已创建接续分支'} · {result.id.slice(0, 8)}</strong>
            <Btn icon={Copy} onClick={() => void copyText('codex://threads/' + result.id, notify)}>复制新对话链接</Btn>
          </div>
          <p>请在 Codex 打开新分支。若列表未刷新，等当前任务完成后重启 Codex。</p>
          {result.warning && <Notice>{result.warning}</Notice>}
        </div>}
        {view && <div className="cq-receipt" ref={receipt}>
          <small>原对话 · {view.source}</small>
          <div className="spread"><strong>{view.partial ? '仅最近部分文字，已截断' : '仅可见文字，不含推理与工具结果'}</strong>
            <div className="actions"><Btn icon={Copy} onClick={() => void copyText(view.text, notify)}>复制文字</Btn>
              <Btn onClick={() => preview(undefined)}>关闭预览</Btn></div></div>
          <textarea readOnly aria-label="文字预览" rows={6} value={view.text} />
        </div>}
        {!!page.items.length && <div className="cq-list" ref={list} role="list" aria-label="可核对的旧对话">
          {page.items.map((row, i) => {
            const description = prefix + '-row-' + i, reason = rowBlocked(row, page.items);
            return <div key={row.ticket} className="cq-row" role="listitem">
              <div className="grow" id={description}>
                <strong>{threadTitle(row)}</strong>
                <small className="muted">{threadIdentity(row)}</small>
              </div>
              {reason ? <small className="muted">{reason}</small> : <div className="actions">
                <Btn disabled={busy} aria-describedby={description} onClick={() => choose(row, true)}>仅文字</Btn>
                <Btn disabled={busy} aria-describedby={description} kind="primary" onClick={() => choose(row, false)}>接续对话</Btn>
              </div>}
            </div>;
          })}
        </div>}
        {(page.number > 1 || page.next) && <div className="actions">
          {page.number > 1 && <Btn disabled={busy} onClick={() => void load()}>回到首页</Btn>}
          {page.next && <Btn disabled={busy} onClick={() => void load(page.next!)}>下一页</Btn>}
        </div>}
        {picked && <Modal title={picked.text ? '预览可见文字？' : '在当前线路接续这条对话？'} className="cq-confirm"
          close={() => pick(undefined)} busy={pending} footer={<>
            <Btn onClick={() => pick(undefined)}>取消</Btn>
            <Btn kind="primary" disabled={busy} aria-describedby={prefix + '-check'} onClick={() => void submit()}>{picked.text ? '本地预览' : '确认接续'}</Btn>
          </>}>
          <div className="form-stack" id={prefix + '-check'}>
            <strong>{page.route}</strong>
            <p>{threadIdentity(picked.row)}</p>
            <strong>{threadTitle(picked.row)}</strong>
            {picked.text ? <p>只在本机预览最近的用户文字与最终回复，最多 32,000 字。不含工具输出、推理或附件，不创建分支，也不会自动发送。复制前请核对隐私信息。</p> : <>
              <p>请先等原任务结束。Codex 将在本机创建带历史的新分支；相同进度会优先定位已有分支。原对话保留，之后不会自动同步。</p>
              <Notice>不会自动发消息。继续聊天时，历史、工具结果和附件可能发往目标线路。旧推理或附件不兼容时可改用「仅文字」。</Notice>
            </>}
          </div>
        </Modal>}
      </>}
    </>}
  </section>;
}
