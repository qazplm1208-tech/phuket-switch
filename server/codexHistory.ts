// 仅桌面主进程可调用。历史归 Codex 管理，不直接编辑 SQLite、rollout 或认证文件。
import { createHash, randomUUID } from 'node:crypto';
import path from 'node:path';
import type { CodexThreadPage, CodexThreadResult, CodexTranscript } from '../shared/types.js';
import { APP_VERSION } from '../shared/constants.js';
import { isRecord, own, redactRecognizable } from './common.js';
import { cliPaths } from './configFiles.js';
import { parseToml } from './surgicalToml.js';
import { SwitchDb } from './db.js';
import { AccountError, startCodexProcess } from './codexRpc.js';

export type HistoryAction = 'threads' | 'continue' | 'transcript';
type View = CodexThreadPage | CodexThreadResult | CodexTranscript;
type Row = Record<string, any>;
type Call = (method: string, params: Row) => Promise<Row>;
type Live = () => { config: string | null; current: { id: string } | null; official: boolean };
export type HistoryRunner = (binary: string, home: string, signal: AbortSignal, work: (call: Call) => Promise<View>) => Promise<View>;
type Pick = { id: string; updated: number };
type Provider = CodexThreadPage['target'];
const uncertain = '创建结果未确认。请先在 Codex 查看最近对话，不要立即重复创建。';
const bad = () => new AccountError('当前 Codex 不支持此对话操作，或记录暂时不可用。请更新 Codex 后重试。');
const changed = () => new AccountError('对话、账号或目标线路已变化，请刷新列表再试。');
const unverified = () => new AccountError('无法核实旧分支的来源或进度，未另建分支。请在 Codex 检查该分支后刷新重试，或改用「仅文字」。');
const busyBranch = () => new AccountError('旧分支仍在运行，请等任务结束后刷新重试，或改用「仅文字」。');
const branchPageSize = 64, maxBranchPages = 32;
const valid = (id: unknown): id is string => typeof id === 'string' && /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(id) && !/^0+(-0+)+$/.test(id);
const clean = (text: string) => redactRecognizable(text).replace(/\b(?:ghp_|github_pat_|AKIA)[\w-]{8,}|\bBasic\s+[^\s"']+|(?:token|api[_-]?key|password|cookie|secret|authorization)["']?\s*[:=]\s*["']?[^&\s"';,]+/gi, '[已隐藏]').replaceAll('\0', '');
function title(row: Row) {
  const v = typeof row.name === 'string' ? row.name.trim() : '';
  return v ? [...clean(v).replace(/\s+/g, ' ')].slice(0, 72).join('') : '未命名对话 · ' + row.id.slice(0, 8);
}
function context(live: Live) {
  const { config, current, official } = live();
  const doc = parseToml(config ?? ''), profile = own(own(doc.profiles)[String(doc.profile ?? '')]);
  const custom = doc.model_provider === 'custom' && !Object.hasOwn(profile,'model_provider') && isRecord(own(doc.model_providers).custom);
  if (!official && !custom) throw new AccountError('请先启用 Codex API 供应商或切换到已登录的官方订阅，再接续对话。');
  const target: Provider = official ? 'openai' : 'custom';
  const source: Provider = official ? 'custom' : 'openai';
  return { target, source, key: createHash('sha256').update(JSON.stringify([target, current?.id, config])).digest('hex') };
}
function visible(row: unknown, provider: Provider): row is Row {
  return isRecord(row) && valid(row.id) && row.modelProvider === provider && !row.ephemeral && !row.archived &&
    row.parentThreadId == null && row.attachedToThreadId == null && !/^subagent$/i.test(String(row.source)) && !own(row.source).subAgent;
}
const listArgs = (provider: Provider) => ({ modelProviders: [provider], currentAccountOnly: true, archived: false, limit: 20,
  sortKey: 'updated_at', sortDirection: 'desc', useStateDbOnly: true });
async function find(call: Call, provider: Provider, id: string) {
  const { data } = await call('thread/list', { ...listArgs(provider), includedThreadIds: [id], limit: 1 });
  if (!Array.isArray(data)) throw bad();
  if (!data.length) return;
  if (data.length !== 1 || !visible(data[0], provider) || data[0].id !== id) throw changed();
  return data[0] as Row;
}
async function head(call: Call, id: string): Promise<string> {
  const result = await call('thread/turns/list', { threadId: id, itemsView: 'notLoaded', limit: 1, sortDirection: 'desc' });
  const last = result.data?.[0];
  if (last?.status === 'inProgress') throw new AccountError('这条对话仍在运行，请等它结束后再接续。');
  if (!last || !['completed','failed','interrupted'].includes(last.status) || typeof last.id !== 'string' ||
    !last.id || last.id.length > 192 || /\p{Cc}/u.test(last.id)) throw new AccountError('未找到可接续的对话记录，请先在 Codex 完成一轮对话。');
  return last.id;
}

// 记录只能用于定位。列表先限定当前账号；部分引擎不在索引里保留来源，才补读无轮次的元数据。
async function branchContains(call: Call, target: Provider, source: string, id: string, turn: string) {
  if (!valid(id) || id === source) throw unverified();
  const checked: Call = async (method,params) => {
    try { return await call(method,params); } catch { throw unverified(); }
  };
  function idle(row: Row) {
    if (row.status?.type === 'active') throw busyBranch();
    if (!['idle','notLoaded'].includes(row.status?.type)) throw unverified();
  }
  async function listed() {
    const row = await find(call,target,id).catch(()=>{throw unverified();});
    if (!row || !Number.isSafeInteger(row.updatedAt) ||
        (row.forkedFromId != null && row.forkedFromId !== source)) throw unverified();
    idle(row);
    return row;
  }
  const branch = await listed();
  if (branch.forkedFromId == null) {
    const {thread} = await checked('thread/read',{threadId:id,includeTurns:false});
    if (!visible(thread,target) || thread.id !== id || thread.forkedFromId !== source) throw unverified();
    idle(thread);
  }

  // 只查轮次头。后续新轮次不影响复用；只有走到明确的分页末尾才允许判定原末轮缺失。
  const opaque = (v: unknown) => typeof v === 'string' && v.trim() && Buffer.byteLength(v) <= 8192;
  async function read(limit: number, cursor: string | null) {
    const {data,nextCursor,itemsRevision} = await checked('thread/turns/list',
      {threadId:id,itemsView:'notLoaded',sortDirection:'desc',limit,cursor});
    if (!Array.isArray(data) || data.length > limit || (nextCursor !== null && (!data.length || !opaque(nextCursor))) ||
        (itemsRevision != null && !opaque(itemsRevision))) throw unverified();
    const ids = data.map(row=>{
      if (row?.status === 'inProgress') throw busyBranch();
      if (!['completed','failed','interrupted'].includes(row?.status) || typeof row.id !== 'string' ||
          !row.id.trim() || Buffer.byteLength(row.id)>192 || /\p{Cc}/u.test(row.id) ||
          (row.itemsView != null && row.itemsView !== 'notLoaded')) throw unverified();
      return row.id as string;
    });
    return {ids,nextCursor,revision:itemsRevision ?? null};
  }
  const cursors = new Set<string>(), seen = new Set<string>();
  const first = await read(branchPageSize,null);
  let page = first;
  for (let n=1; n<=maxBranchPages; n++) {
    if (page.revision !== first.revision) throw unverified();
    for (const key of page.ids) {
      if (seen.has(key)) throw unverified();
      seen.add(key);
    }
    const found = seen.has(turn);
    if (found || page.nextCursor === null) {
      // 长扫描或即将另建时复核两端。旧版没有版本号，也要防止同秒内发生回退或续写。
      if (n > 1 || !found) {
        if ((await listed()).updatedAt !== branch.updatedAt) throw unverified();
        const latest = await read(1,null);
        if (latest.revision !== first.revision || latest.ids[0] !== first.ids[0]) throw unverified();
        if (await head(checked,source) !== turn) throw changed();
      }
      return found;
    }
    if (n === maxBranchPages || cursors.has(page.nextCursor)) throw unverified();
    cursors.add(page.nextCursor);
    page = await read(branchPageSize,page.nextCursor);
  }
  throw unverified();
}

function visibleText(item: unknown) {
  if (!isRecord(item)) return;
  if (item.type === 'userMessage' && Array.isArray(item.content)) {
    const text = item.content.filter(part => part?.type === 'text' && typeof part.text === 'string').map(part => part.text).join('\n');
    if (text.trim()) return '用户：' + clean(text);
  }
  if (item.type === 'agentMessage' && (item.phase == null || item.phase === 'final_answer') && typeof item.text === 'string' && item.text.trim())
    return '助手：' + clean(item.text);
}
async function transcript(call: Call, id: string): Promise<CodexTranscript> {
  const lines: string[] = [];
  let rest = 32_000, cursor: string | null = null, partial = false;
  pages: for (let i = 0; i < 32; i++) {
    const page = await call('thread/items/list', { threadId: id, limit: 8, sortDirection: 'desc', cursor });
    if (!Array.isArray(page.data)) throw bad();
    for (const entry of page.data) {
      const line = visibleText(entry.item);
      if (!line) continue;
      const chars = [...line];
      if (chars.length > rest) {
        if (!lines.length) lines.push(chars.slice(0, rest).join(''));
        partial = true; break pages;
      }
      lines.push(line); rest = Math.max(0, rest - chars.length - 2);
    }
    partial = page.nextCursor != null;
    if (!partial) break;
    if (typeof page.nextCursor !== 'string' || page.nextCursor === cursor) throw bad();
    cursor = page.nextCursor;
  }
  if (!lines.length) throw new AccountError('未找到可复制的用户文字或最终回复。');
  return { text: (partial ? '（仅最近可见文字，内容有截断）\n\n' : '') + lines.reverse().join('\n\n'), partial };
}
// 串行收发，只接受请求对应的响应；忽略通知，不将底层错误或原文传给渲染层。
const run: HistoryRunner = async (binary, home, signal, work) => {
  signal.throwIfAborted();
  const child = startCodexProcess(binary,home,false);
  const closed = new Promise<void>(resolve => child.once('close', () => resolve()));
  const interrupted = () => new AccountError('Codex 对话接口已中断，请稍后刷新。');
  let failed: AccountError | undefined, id = 0, buffer = Buffer.alloc(0);
  let waiting: { resolve: (v: Row) => void; reject: (err: Error) => void } | undefined;
  const fail = (err: AccountError) => { failed = err; waiting?.reject(err); waiting = undefined; };
  const abort = () => fail(interrupted());
  child.once('error',abort); child.once('close',abort);
  child.stdin.on('error', abort); child.stdout.on('error', abort);
  const timer = setTimeout(() => fail(new AccountError('读取本机对话超时，请稍后刷新。')), 45_000);
  signal.addEventListener('abort', abort, { once:true });
  child.stdout.on('data',(chunk: Buffer) => {
    if (failed) return;
    buffer = Buffer.concat([buffer,chunk]);
    for (;;) {
      const end = buffer.indexOf(10);
      if ((end < 0 ? buffer.length : end) > 2 * 1024 * 1024) { fail(new AccountError('Codex 返回的数据过大，请缩小范围重试。')); return; }
      if (end < 0) return;
      const line = buffer.subarray(0, end).toString('utf8');
      buffer = buffer.subarray(end+1);
      let msg: unknown;
      try { msg = JSON.parse(line); } catch { continue; }
      if (!waiting || !isRecord(msg) || msg.id !== id || msg.method != null) continue;
      if (msg.error || !isRecord(msg.result)) waiting.reject(bad()); else waiting.resolve(msg.result);
      waiting = undefined;
    }
  });
  const send = (msg: Row) => child.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...msg }) + '\n');
  const call: Call = (method,params) => new Promise<Row>((resolve,reject) => {
    if (failed || signal.aborted || waiting || !child.stdin.writable) {reject(failed || interrupted()); return;}
    waiting = { resolve,reject };
    send({ id: ++id, method, params });
  });
  try {
    await call('initialize', { clientInfo: { name: 'phuket_switch', title: 'Phuket Switch', version: APP_VERSION }, capabilities: {experimentalApi:true} });
    send({method:'initialized',params:{}});
    return await work(call);
  } finally {
    clearTimeout(timer); signal.removeEventListener('abort',abort);
    child.stdin.end();
    const force = setTimeout(() => child.kill(), 2000);
    await closed; clearTimeout(force);
  }
};

function withDb<T>(work: (db: SwitchDb) => T) {
  const db = new SwitchDb();
  try {return work(db);} finally {db.close();}
}
export class CodexHistory {
  private picks = new Map<string,Pick>();
  private page?: { key: string; issued: number; next: string | null; cursor: string | null; query: string };
  async request(action: HistoryAction, value: unknown, arg: unknown, signal: AbortSignal, binary: string, live: Live, runner: HistoryRunner = run): Promise<View> {
    const { target, source, key } = context(live);
    const current = () => this.page?.key === key && performance.now() - this.page.issued < 600_000;
    const recheck = () => {if (context(live).key !== key || signal.aborted) throw changed();};
    const home = path.dirname(cliPaths().codex);
    if (action === 'threads') {
      if (typeof value !== 'string' || [...value].length > 100 || /\p{Cc}/u.test(value)) throw new AccountError('请用不超过 100 字的标题或对话编号搜索。');
      const query = value.trim();
      const params: Row = listArgs(source);
      if (arg != null) {
        if (!valid(arg) || !current() || this.page?.next !== arg || query !== this.page.query) throw changed();
        params.cursor = this.page.cursor;
      }
      if (query.startsWith('codex://threads/') || valid(query)) {
        const id = query.replace(/^codex:\/\/threads\//,'');
        if (!valid(id)) throw new AccountError('对话链接不是有效的 Codex 会话编号。');
        params.includedThreadIds = [id];
      } else if (query) params.searchTerm = query;
      return runner(binary,home,signal,async call => {
        const page = await call('thread/list',params);
        recheck();
        if (!Array.isArray(page.data)) throw bad();
        const items: CodexThreadPage['items'] = [];
        this.picks.clear();
        for (const row of page.data) {
          if (!visible(row,source) || !Number.isSafeInteger(row.updatedAt)) continue;
          const ticket = randomUUID();
          this.picks.set(ticket,{ id:row.id, updated:row.updatedAt });
          items.push({ ticket, title:title(row), updatedAt:row.updatedAt, shortId:row.id.slice(0,8), busy:row.status?.type === 'active' });
        }
        const cursor = typeof page.nextCursor === 'string' && page.nextCursor.length <= 8192 ? page.nextCursor : null;
        const next = cursor ? randomUUID() : null;
        this.page = { key, issued:performance.now(), next, cursor, query };
        return {target,items,next};
      });
    }
    if (!['continue','transcript'].includes(action) || !valid(value) || arg !== true) throw new AccountError('请先选择一条对话并确认操作。');
    const pick = this.picks.get(value);
    if (!pick || !current()) throw changed();
    let sent = false;
    try {
      return await runner(binary,home,signal,async call => {
        const row = await find(call,source,pick.id);
        if (!row || row.updatedAt !== pick.updated || row.status?.type === 'active') throw changed();
        if (action === 'continue' && !['idle','notLoaded'].includes(row.status?.type)) throw changed();
        const turn = await head(call,pick.id);
        if (action === 'transcript') {
          const result = await transcript(call,pick.id);
          if (await head(call,pick.id) !== turn) throw changed();
          recheck();
          return result;
        }
        const prior = withDb(db => {
          const receipts = db.state('codexThreadCopies');
          if (!Array.isArray(receipts)) throw unverified();
          return receipts.findLast(r => r.source === pick.id && r.turn === turn && r.target === target);
        });
        if (prior && await branchContains(call,target,pick.id,prior.id,turn)) {
          recheck();
          return {id:prior.id,existing:true,warning:''};
        }
        const {config} = await call('config/read',{includeLayers:false});
        if (!isRecord(config) || (config.model_provider ?? 'openai') !== target) throw changed();
        recheck();
        // 固定已确认的末轮，并推迟持久目标。绝不调用 turn/start 或在响应丢失时重试创建。
        sent = true;
        const result = await call('thread/fork',{threadId:pick.id,modelProvider:target,lastTurnId:turn,excludeTurns:true,deferGoalContinuation:true});
        const branch = result.thread;
        if (!visible(branch,target) || result.modelProvider !== target || branch.forkedFromId !== pick.id ||
            branch.id === pick.id || branch.id === prior?.id) throw bad();
        const id = branch.id as string;
        if (await head(call,id) !== turn || !await find(call,target,id)) throw bad();
        recheck();
        let warning = prior ? '旧分支已不含所选末轮，已从原对话另建分支。旧分支保留不变。' : '';
        try {
          withDb(db => db.transaction(() => {
            const saved = db.state('codexThreadCopies').filter(r => r.source !== pick.id || r.target !== target);
            db.setState('codexThreadCopies',[...saved,{ source:pick.id,turn,target,id }].slice(-256));
          }));
        } catch {warning += '本地索引未保存，请保留下方对话链接。';}
        try {await call('thread/name/set',{threadId:id,name:'【'+(target==='openai'?'官方':'API')+'续聊】'+title(row)});}
        catch {warning += '已创建，但未能设置标题。';}
        if (row.projectId && branch.projectId !== row.projectId) {
          try {await call('thread/metadata/update',{threadId:id,projectId:row.projectId});}
          catch {warning += '请在 Codex 手动选择项目。';}
        }
        try {if (await head(call,pick.id) !== turn) warning += '原对话刚有新内容，本次只接续到已确认的轮次。';}
        catch {warning += '请核对原对话的最新一轮。';}
        return {id,existing:false,warning};
      });
    } catch (e) {
      if (!sent) throw e;
      this.picks.clear();
      throw new AccountError(uncertain);
    }
  }
}
