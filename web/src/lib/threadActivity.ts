import type { CodexThreadResult } from '@shared/types';

export type ActivitySnapshot = { pending: boolean; notice: string; revision: number };
type Operation = 'list' | 'text' | 'fork';
type Reply = { ok: true; value: unknown } | { ok: false; error: unknown };
type InFlight = { kind: Operation; revision: number; receive?: (reply: Reply) => void };

const warnings = [
  ['旧分支已不含所选末轮', '旧分支已不含所选末轮，已从原对话另建分支。旧分支保留不变。'],
  ['本地索引未保存', '本地索引未保存。请先在 Codex 最近对话中找到并保留该分支，不要重复创建。'],
  ['未能设置标题', '已创建，但未能设置标题。'],
  ['手动选择项目', '请在 Codex 手动选择项目。'],
  ['原对话刚有新内容', '原对话刚有新内容，本次只接续到已确认的轮次。'],
  ['请核对原对话的最新一轮', '请核对原对话的最新一轮。'],
] as const;
const uncertain = '创建结果未确认。请先在 Codex 查看最近对话，不要立即重复创建。';

// 跨页只允许固定提示，不保存错误原文、对话编号、标题或可复制链接。
function recovery(reply: Reply) {
  if (!reply.ok) {
    const text = reply.error instanceof Error ? reply.error.message : '';
    if (text.includes('旧分支仍在运行')) return '旧分支仍在运行。请等待结束后再选择对话，或改用「仅文字」。';
    if (text.includes('无法核实旧分支')) return '无法核实旧分支的来源或进度，未另建分支。请先在 Codex 核对旧分支。';
    if (/未确认|超时|中断|断开/.test(text)) return uncertain;
    return '接续失败。请先核对当前账号、线路和最近对话，需要重试时再点「选择对话」。';
  }
  const result = reply.value as CodexThreadResult;
  if (!result?.id) return uncertain;
  const text = typeof result.warning === 'string' ? result.warning : '';
  const notes = warnings.filter(([pattern]) => text.includes(pattern)).map(([, message]) => message).join('');
  const done = result.existing ? '已找到原先的接续分支。' : '已创建接续分支。';
  const follow = text.includes('本地索引未保存') ? '' : '请在 Codex 查看最近对话。如需再次接续，请重新选择并确认；进度变化时可能新建分支。';
  return done + (notes || (text ? '本次接续另有提示，请在 Codex 核对结果。' : '')) + follow;
}

// 每个工作台一个实例。操作未结束时始终持锁；离页立即断开所有包含行数据的回调。
export class ThreadActivity {
  private state: ActivitySnapshot = { pending: false, notice: '', revision: 0 };
  private listeners = new Set<() => void>();
  private job?: InFlight;
  private owner?: string;
  private expiry?: ReturnType<typeof setTimeout>;
  snapshot = () => this.state;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  private publish(notice: string, revision = this.state.revision) {
    clearTimeout(this.expiry);
    this.state = { pending: !!this.job, notice, revision };
    if (notice) this.expiry = setTimeout(() => {
      this.owner = undefined;
      this.publish('');
    }, 120_000);
    this.listeners.forEach(listener => listener());
  }
  detach() {
    if (this.job) this.job.receive = undefined;
    if (!this.job && !this.state.notice) this.owner = undefined;
  }
  invalidate() {
    this.detach();
    this.owner = undefined;
    this.publish('', this.state.revision + 1);
  }
  // 只比较桌面端已匿名化的账号标记和线路类型，不保留账号资料。
  noticeFor(owner: string) {
    return this.owner === owner ? this.state.notice : '';
  }
  pendingHint() {
    if (!this.job) return '';
    const label = { list: '读取对话列表', text: '仅文字预览', fork: '接续旧对话' }[this.job.kind];
    return label + '：正在处理中，请稍候。无需重新提交。';
  }
  reconcile(owner?: string) {
    if (this.owner !== undefined && this.owner !== owner) this.invalidate();
  }
  run<T>(owner: string, kind: Operation, request: () => Promise<T>,
    success: (value: T) => void, fail: (error: unknown) => void) {
    if (this.job) return false;
    const job: InFlight = {
      kind, revision: this.state.revision,
      receive: reply => {
        if (!reply.ok) return fail(reply.error);
        try { success(reply.value as T); } catch (e) { fail(e); }
      },
    };
    this.owner = owner;
    this.job = job;
    this.publish('');
    try { this.wait(job, request()); }
    catch (error) { this.finish(job, { ok: false, error }); }
    return true;
  }
  // 回包处理不捕获提交组件、请求闭包或原始选择票据。
  private wait(job: InFlight, request: Promise<unknown>) {
    void request.then(
      value => this.finish(job, { ok: true, value }),
      error => this.finish(job, { ok: false, error }),
    );
  }
  private finish(job: InFlight, reply: Reply) {
    if (this.job !== job) return;
    const valid = job.revision === this.state.revision;
    this.job = undefined;
    const notice = valid && job.kind === 'fork' ? recovery(reply) : '';
    if (!job.receive && !notice) this.owner = undefined;
    this.publish(notice);
    if (valid) job.receive?.(reply);
    job.receive = undefined;
  }
}
