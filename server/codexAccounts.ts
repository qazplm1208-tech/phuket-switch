import fs from 'node:fs';
import path from 'node:path';
import { createHash, randomUUID } from 'node:crypto';
import type { CodexAccountsView, CodexQuota, CodexQuotaWindow } from '../shared/types.js';
import { ApiError, getDataDir, isRecord, own } from './common.js';
import { cliPaths, checkUnlinkedPath, managedText, parseJson } from './configFiles.js';
import { parseToml } from './surgicalToml.js';
import { SwitchDb } from './db.js';
import { CodexHistory, type HistoryAction, type HistoryRunner } from './codexHistory.js';
import { officialConfig, officialConfigIssue, useOfficialAccount } from './codexOfficialRoute.js';
import { AccountError, accountMessage, CodexLaunchError, findCodex, isCodexExecutable, missingCodex, runCodex, type CodexRunner, type CodexTask } from './codexRpc.js';

interface Encryption {
  isAsyncEncryptionAvailable(): Promise<boolean>;
  getSelectedStorageBackend?(): string;
  encryptStringAsync(text: string): Promise<Buffer>;
  decryptStringAsync(data: Buffer): Promise<{ result: string }>;
}
interface Options {
  encryption: Encryption;
  open: (url: string) => Promise<void>;
  locate?: () => string | undefined;
  run?: CodexRunner;
  historyRunner?: HistoryRunner;
}

const cleanPlan = (v: unknown) => typeof v === 'string' && /^[\w -]{1,40}$/.test(v) ? v : null;
const invalid = () => new AccountError('未能识别完整的 ChatGPT 登录，请先在 Codex 重新登录。');
const accountChanged = () => new AccountError('Codex 的登录或配置发生了变化，请刷新账号后重试。');
const hash = (id: string) => createHash('sha256').update(id).digest('hex').slice(0, 24);

// 声明只用于区分显示身份，是否可用由官方服务核验。工作区相同的不同成员也需要分开。
function profile(raw: string) {
  const doc = parseJson(raw), tokens = own(doc.tokens);
  if (doc.auth_mode !== 'chatgpt' || typeof tokens.id_token !== 'string' || !tokens.access_token || !tokens.refresh_token) throw invalid();
  let claims;
  try { claims = JSON.parse(Buffer.from(tokens.id_token.split('.')[1], 'base64url').toString('utf8')); } catch { throw invalid(); }
  const auth = own(claims?.['https://api.openai.com/auth']);
  const workspace = tokens.account_id ?? auth.chatgpt_account_id, user = auth.chatgpt_user_id || claims?.sub || claims?.email;
  if (!workspace || typeof workspace !== 'string' || !user || typeof user !== 'string' ||
      (auth.chatgpt_account_id && workspace !== auth.chatgpt_account_id)) throw invalid();
  const id = hash(JSON.stringify([workspace, user]));
  const label = typeof claims.email === 'string' && /^[^\s@]{1,100}@[^\s@]{1,150}$/.test(claims.email) ? claims.email : 'ChatGPT · ' + id.slice(0, 6);
  return { raw, id, label, workspace, plan: cleanPlan(auth.chatgpt_plan_type) };
}
type Profile = ReturnType<typeof profile>;

function live() {
  const f = cliPaths(), config = managedText(f.codex), doc = parseToml(config ?? '');
  const issue = officialConfigIssue(doc);
  if (issue) throw new AccountError(issue);
  const raw = managedText(f.auth), current = raw && parseJson(raw).auth_mode === 'chatgpt' ? profile(raw) : null;
  return { config, raw, current, official: !!current && officialConfig(doc) && doc.model_catalog_json !== path.basename(f.catalog) };
}
function quotaWindow(input: unknown): CodexQuotaWindow | null {
  const w = own(input);
  if (!Number.isFinite(w.usedPercent) || w.usedPercent < 0) return null;
  return {
    usedPercent: Math.min(100, w.usedPercent),
    minutes: Number.isFinite(w.windowDurationMins) && w.windowDurationMins > 0 ? w.windowDurationMins : null,
    resetsAt: Number.isFinite(w.resetsAt) && w.resetsAt > 0 && w.resetsAt < 8_640_000_000_000 ? w.resetsAt * 1000 : null,
  };
}

export function readQuota(value: unknown, workspace: string): CodexQuota {
  const data = own(value);
  if (data.accountId != null && data.accountId !== workspace) throw accountChanged();
  const limits = own(data.rateLimits), byId = own(data.rateLimitsByLimitId);
  const candidates = new Map<string, Record<string, unknown>>();
  if (Object.keys(limits).length) candidates.set(limits.limitId || 'codex', limits);
  for (const [key, bucket] of Object.entries(byId)) if (isRecord(bucket)) candidates.set(bucket.limitId || key, bucket);
  const buckets: CodexQuota['buckets'] = [];
  for (const [key, bucket] of candidates) {
    const windows = [quotaWindow(bucket.primary), quotaWindow(bucket.secondary)].filter((w): w is CodexQuotaWindow => w !== null);
    const name = key === 'codex' ? 'Codex' : String(bucket.limitName || key).slice(0, 64);
    if (windows.length) buckets.push({ name, windows });
  }
  const wallet = own(limits.credits ?? own(byId.codex).credits);
  const credits = wallet.unlimited === true ? '不限量' : typeof wallet.balance === 'string' && /^\d+(\.\d+)?$/.test(wallet.balance) ? wallet.balance : null;
  const allowed = typeof data.ordinaryUsageAllowed === 'boolean' ? data.ordinaryUsageAllowed : null;
  if (!buckets.length && credits === null && allowed === null) throw new AccountError('官方没有返回可用的额度数据，请稍后刷新。');
  return { checkedAt: Date.now(), allowed, credits, buckets, plan: cleanPlan(limits.planType ?? own(byId.codex).planType) };
}

export class CodexAccounts {
  private readonly vault = path.join(getDataDir(), 'codex-accounts.enc');
  private readonly results = new Map<string, { quota?: CodexQuota; error?: string }>();
  private job?: { controller: AbortController; login: boolean; finished: Promise<unknown> };
  private binary?: string;
  private closing = false;
  private readonly conversations = new CodexHistory();

  constructor(private readonly options: Options) {}
  private executable() {
    // 商店更新会移除带版本号的旧目录。托盘常驻时也要检查已缓存的路径。
    if (!this.binary || !isCodexExecutable(this.binary)) this.binary = (this.options.locate ?? findCodex)();
    return this.binary;
  }
  private async run(home: string, task: CodexTask, signal: AbortSignal) {
    const binary = this.executable();
    if (!binary) throw new AccountError(missingCodex);
    const invoke = this.options.run ?? runCodex;
    try { return await invoke(binary, home, task, signal); }
    catch (error) {
      // 如果更新恰好发生在检查和启动之间，只允许用另一个路径补启动一次。
      if (!(error instanceof CodexLaunchError) || signal.aborted || this.closing) throw error;
      this.binary = undefined;
      const replacement = this.executable();
      if (!replacement || replacement === binary) throw error;
      return invoke(replacement, home, task, signal);
    }
  }
  private async storage() {
    const s = this.options.encryption;
    if (!await s.isAsyncEncryptionAvailable() || s.getSelectedStorageBackend?.() === 'basic_text') {
      throw new AccountError('系统安全存储不可用，只能查看当前账号，无法保存或切换备用账号。');
    }
    checkUnlinkedPath(this.vault);
    return s;
  }
  private async saved() {
    const store = await this.storage();
    if (!fs.existsSync(this.vault)) return new Map<string, Profile>();
    try {
      const file = JSON.parse((await store.decryptStringAsync(fs.readFileSync(this.vault))).result);
      if (file.version !== 1 || !Array.isArray(file.accounts)) throw invalid();
      const result = new Map<string, Profile>();
      for (const raw of file.accounts) { const item = profile(raw); result.set(item.id, item); }
      return result;
    } catch { throw new AccountError('无法解密已保存的账号。请使用原系统用户打开 Phuket Switch，原文件未覆盖。'); }
  }
  private async save(items: Map<string, Profile>) {
    const store = await this.storage();
    if (!items.size) { fs.rmSync(this.vault, { force: true }); return; }
    const tmp = this.vault + '.' + randomUUID();
    fs.mkdirSync(path.dirname(this.vault), { recursive: true, mode: 0o700 });
    try {
      const encrypted = await store.encryptStringAsync(JSON.stringify({ version: 1, accounts: [...items.values()].map(p => p.raw) }));
      fs.writeFileSync(tmp, encrypted, { flag: 'wx', mode: 0o600, flush: true });
      fs.renameSync(tmp, this.vault);
    } finally { fs.rmSync(tmp, { force: true }); }
  }
  async list(): Promise<CodexAccountsView> {
    const view: CodexAccountsView = { accounts: [], official: false, signingIn: !!this.job?.login };
    try {
      const { current, official } = live();
      view.official = official;
      const items = new Map<string, Profile>();
      if (current) items.set(current.id, current);
      try {
        for (const [id, p] of await this.saved()) if (!items.has(id)) items.set(id, p);
      } catch (e) { view.storageWarning = accountMessage(e); }
      if (!this.executable()) view.unavailable = missingCodex;
      for (const { id, label, plan } of items.values()) {
        view.accounts.push({ id, label, plan, current: id === current?.id, ...this.results.get(id) });
      }
    } catch (e) { view.unavailable = accountMessage(e); }
    return view;
  }
  private async perform<T>(login: boolean, work: (signal: AbortSignal) => Promise<T>) {
    if (this.closing || this.job) throw new AccountError('正在处理其他账号操作，请稍后重试。');
    const controller = new AbortController();
    const finished = Promise.resolve().then(() => work(controller.signal));
    this.job = { controller, login, finished };
    try { return await finished; }
    catch (e) {
      if (e instanceof ApiError && /[\u4e00-\u9fff]/.test(e.message)) throw new AccountError(e.message);
      throw new AccountError(accountMessage(e));
    } finally { this.job = undefined; }
  }
  async history(action: HistoryAction, value: unknown, arg?: unknown) {
    return this.perform(false, async signal => {
      const binary = this.executable();
      if (!binary) throw new AccountError(missingCodex);
      return this.conversations.request(action, value, arg, signal, binary, live, this.options.historyRunner);
    });
  }
  async cancel() {
    if (this.job?.login) { this.job.controller.abort(); await this.job.finished.catch(() => {}); }
  }
  async close() {
    this.closing = true;
    this.job?.controller.abort();
    await this.job?.finished.catch(() => {});
  }

  // 新登录和备用账号分别使用临时 CODEX_HOME，回收子进程之后再读取轮换的登录并清理目录。
  private async isolated<T>(work: (home: string, file: string) => Promise<T>) {
    const dir = path.dirname(this.vault);
    checkUnlinkedPath(dir);
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    const home = fs.mkdtempSync(path.join(dir, 'codex-signin-'));
    try { return await work(home, path.join(home, 'auth.json')); }
    finally { fs.rmSync(home, { recursive: true, force: true, maxRetries: 4, retryDelay: 100 }); }
  }
  async add() {
    await this.perform(true, async signal => {
      live();
      const items = await this.saved();
      await this.isolated(async (home, file) => {
        await this.run(home, { type: 'login', open: this.options.open }, signal);
        if (signal.aborted) throw new AccountError('已取消登录。');
        const added = profile(fs.readFileSync(file, 'utf8'));
        if (added.id === live().current?.id) throw new AccountError('这个账号已经在 Codex 登录，请在浏览器中选择其他账号。');
        items.set(added.id, added);
        await this.save(items);
        this.results.delete(added.id);
      });
    });
    return this.list();
  }
  async remove(id: string) {
    await this.perform(false, async () => {
      if (live().current?.id === id) throw new AccountError('当前账号不能移除，请先切换到其他账号。');
      const items = await this.saved();
      if (!items.delete(id)) throw accountChanged();
      await this.save(items); this.results.delete(id);
    });
    return this.list();
  }
  private async check(p: Profile, inactive: Map<string, Profile> | null, signal: AbortSignal) {
    const query = async (home: string) => readQuota(await this.run(home, { type: 'quota' }, signal), p.workspace);
    try {
      let quota;
      if (inactive) {
        quota = await this.isolated(async (home, file) => {
          fs.writeFileSync(file, p.raw, { flag: 'wx', mode: 0o600 });
          try { return await query(home); }
          finally {
            const next = fs.readFileSync(file, 'utf8');
            if (next !== p.raw) {
              const renewed = profile(next);
              if (renewed.id !== p.id) throw accountChanged();
              inactive.set(p.id, renewed); await this.save(inactive);
            }
          }
        });
      } else {
        quota = await query(path.dirname(cliPaths().auth));
        if (live().current?.id !== p.id) throw accountChanged();
      }
      this.results.set(p.id, { quota });
    } catch (e) {
      this.results.set(p.id, { quota: this.results.get(p.id)?.quota, error: accountMessage(e) });
      throw e;
    }
  }
  async refresh(id: string) {
    await this.perform(false, async signal => {
      const { current } = live();
      const items = current?.id === id ? null : await this.saved();
      const p = items ? items.get(id) : current;
      if (!p) throw accountChanged();
      try { await this.check(p, items, signal); }
      catch (error) { if (!this.results.get(id)?.error) throw error; }
    });
    return this.list();
  }
  async activate(id: string, expected: string | null) {
    await this.perform(false, async signal => {
      const before = live();
      if ((before.current?.id ?? null) !== expected) throw accountChanged();
      const items = await this.saved();
      let target = before.current;
      if (target?.id !== id) {
        const saved = items.get(id);
        if (!saved) throw accountChanged();
        await this.check(saved, items, signal);
        target = items.get(id)!;
      }
      if (signal.aborted || live().raw !== before.raw || live().config !== before.config) throw accountChanged();
      // 先持久化最新的原登录，写入失败时仍可继续使用原账号。
      if (before.current && before.current.id !== target.id) {
        items.set(before.current.id, before.current);
        await this.save(items);
      }
      if (signal.aborted) throw accountChanged();
      const db = new SwitchDb();
      try { db.transaction(() => useOfficialAccount(db, before.raw, target.raw, before.config)); }
      finally { db.close(); }
    });
    return this.list();
  }
}
