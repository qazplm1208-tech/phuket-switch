import { afterEach, beforeEach, test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { CodexAccounts, readQuota } from './codexAccounts.js';
import { AccountError, CodexLaunchError, officialLoginUrl, runCodex, type CodexRunner } from './codexRpc.js';
import { cliPaths, managedText } from './configFiles.js';
import { getLiveCliStates } from './configSync.js';
import { SwitchDb } from './db.js';

const original = { home: process.env.PHUKET_SWITCH_USER_HOME, data: process.env.PHUKET_SWITCH_HOME };
let root: string, home: string, vault: string, files: ReturnType<typeof cliPaths>, manager: CodexAccounts;
let action: CodexRunner, available: boolean;
const secrets = new Map<string, string>();
const encryption = {
  isAsyncEncryptionAvailable: async () => available,
  async encryptStringAsync(text: string) { const ref = randomBytes(24); secrets.set(ref.toString('hex'), text); return ref; },
  async decryptStringAsync(data: Buffer) { const value = secrets.get(data.toString('hex')); if (!value) throw Error('测试密文无效'); return { result: value }; },
};
const client = () => new CodexAccounts({ encryption, locate: () => 'codex', run: (...args) => action(...args), open: async () => {} });
const auth = (user: string, workspace = 'shared', marker = 'a') => {
  const id = Buffer.from(JSON.stringify({ sub: user, email: user + '@example.invalid', 'https://api.openai.com/auth': {
    chatgpt_user_id: user, chatgpt_plan_type: 'pro', chatgpt_account_id: workspace,
  } })).toString('base64url');
  return JSON.stringify({ auth_mode: 'chatgpt', tokens: { id_token: 'header.' + id + '.test', access_token: 'private-' + user + marker, refresh_token: 'refresh-' + user + marker, account_id: workspace } });
};
const window = (percent: number, minutes = 300) => ({ usedPercent: percent, windowDurationMins: minutes, resetsAt: 1900000010 });
const usage = (accountId = 'shared') => ({ accountId, ordinaryUsageAllowed: true, rateLimits: { limitId: 'codex', primary: window(15), secondary: window(32, 10080), planType: 'plus', credits: { balance: '12.50' } } });
const scratch = () => fs.readdirSync(path.dirname(vault)).filter(n => n.startsWith('codex-signin-'));
beforeEach(() => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), 'ps-official-'));
  process.env.PHUKET_SWITCH_USER_HOME = path.join(root, 'user');
  process.env.PHUKET_SWITCH_HOME = path.join(root, 'data');
  files = cliPaths(); home = path.dirname(files.auth);
  vault = path.join(process.env.PHUKET_SWITCH_HOME, 'codex-accounts.enc');
  fs.mkdirSync(home, { recursive: true }); fs.writeFileSync(files.auth, auth('one'));
  fs.writeFileSync(files.codex, 'model = "gpt-test"\n[model_providers.custom]\nbase_url = "https://old.invalid"\n');
  available = true;
  action = async (_, dir, task) => {
    if (task.type === 'login') {
      assert.notEqual(dir, home);
      fs.writeFileSync(path.join(dir, 'auth.json'), auth('two'));
    } else return usage();
  };
  manager = client();
});
afterEach(async () => {
  await manager.close(); secrets.clear();
  if (original.home === undefined) delete process.env.PHUKET_SWITCH_USER_HOME; else process.env.PHUKET_SWITCH_USER_HOME = original.home;
  if (original.data === undefined) delete process.env.PHUKET_SWITCH_HOME; else process.env.PHUKET_SWITCH_HOME = original.data;
  fs.rmSync(root, { recursive: true, force: true, maxRetries: 3 });
});

test('常驻期间 Codex 目录更换，刷新额度和添加账号都能重新找到新程序', async () => {
  const binaries = ['v1', 'v2', 'v3'].map(version => path.join(root, version, 'codex.exe'));
  for (const file of binaries) {
    fs.mkdirSync(path.dirname(file)); fs.writeFileSync(file, '测试占位文件', { mode: 0o700 });
  }
  const used: string[] = [];
  let searches = 0;
  manager = new CodexAccounts({ encryption, open: async () => {},
    locate: () => { searches++; return binaries.find(file => fs.existsSync(file)); },
    run: async (binary, ...args) => { used.push(binary); return action(binary, ...args); },
  });
  const [one] = (await manager.list()).accounts;
  await manager.list(); assert.equal(searches, 1);
  fs.unlinkSync(binaries[0]);
  assert.ok((await manager.refresh(one.id)).accounts[0].quota);
  fs.unlinkSync(binaries[1]);
  assert.equal((await manager.add()).accounts.length, 2);
  assert.deepEqual(used, binaries.slice(1)); assert.equal(searches, 3);
  fs.unlinkSync(binaries[2]);
  assert.match((await manager.list()).unavailable!, /未找到 Codex/);
  fs.writeFileSync(binaries[2], '再次可用', { mode: 0o700 });
  assert.equal((await manager.list()).unavailable, undefined);
  assert.equal(managedText(files.auth), auth('one'));
});

test('在检查与创建进程之间更新，只重试尚未启动的进程且只使用新路径', async () => {
  const stale = path.join(root, 'codex-old.exe');
  const calls: string[] = [];
  manager = new CodexAccounts({ encryption, open: async () => {},
    locate: () => calls.length ? process.execPath : stale,
    run: async (binary, dir, task, signal) => {
      calls.push(binary);
      if (binary === stale) return runCodex(binary, dir, task, signal);
      return action(binary, dir, task, signal);
    },
  });
  const result = await manager.add();
  assert.deepEqual(calls, [stale, process.execPath]);
  assert.equal(result.accounts.length, 2);
  assert.equal(managedText(files.auth), auth('one')); assert.deepEqual(scratch(), []);
});

test('相同路径拒绝执行、已启动后的网络错误均不重复登录，错误不暴露本机路径', async () => {
  let attempts = 0, searches = 0;
  manager = new CodexAccounts({ encryption, open: async () => {},
    locate: () => { searches++; return process.execPath; },
    run: async () => {
      if (++attempts === 1) throw new CodexLaunchError('EACCES');
      throw new AccountError('官方请求过于频繁，请稍后刷新。');
    },
  });
  await assert.rejects(manager.add(), /运行权限/);
  assert.equal(attempts, 1); assert.equal(searches, 2);
  await assert.rejects(manager.add(), /过于频繁/);
  assert.equal(attempts, 2); assert.equal(searches, 2);
  await assert.rejects(runCodex(path.join(root, 'missing-private-name'), root, { type: 'quota' }, new AbortController().signal), e =>
    e instanceof CodexLaunchError && !e.message.includes('missing-private-name'));
  assert.deepEqual(scratch(), []);
});

test('读取当前账号和额度时不保存凭据，忽略未选中的自定义供应商', async () => {
  const view = await manager.list(), [account] = view.accounts;
  assert.ok(account.current && view.official);
  const [live] = getLiveCliStates([], undefined, ['codex']);
  assert.ok(live.codexOfficial); assert.equal(live.baseUrl, null); assert.equal(live.providerId, null);
  action = async (_, dir) => { assert.equal(dir, home); return { ...usage(), trace: 'secret-trace', accountId: 'shared' }; };
  const next = await manager.refresh(account.id), q = next.accounts[0].quota!;
  assert.equal(q.credits, '12.50'); assert.equal(q.plan, 'plus'); assert.equal(q.allowed, true);
  assert.deepEqual(q.buckets[0].windows.map(w => [w.minutes, w.usedPercent, w.resetsAt]), [[300, 15, 1900000010000], [10080, 32, 1900000010000]]);
  assert.doesNotMatch(JSON.stringify(next), /private-|refresh-|id_token|shared|secret-trace/);
  assert.equal(fs.existsSync(vault), false); assert.equal(managedText(files.auth), auth('one'));
});

test('官方只给周额度时不补齐短窗口，额度为零、未返回和不可使用分开处理', () => {
  const bucket = { limitId: 'codex', primary: window(100, 10080), secondary: null };
  const q = readQuota({ rateLimits: bucket, rateLimitsByLimitId: { codex: bucket, reviews: { primary: window(0) } }, ordinaryUsageAllowed: false }, 'shared');
  assert.equal(q.buckets.length, 2); assert.equal(q.buckets[0].windows.length, 1); assert.equal(q.buckets[0].windows[0].usedPercent, 100);
  assert.equal(q.buckets[1].windows[0].usedPercent, 0); assert.equal(q.credits, null); assert.equal(q.allowed, false);
  assert.throws(() => readQuota({}, 'shared'), /未.*额度|没有返回/);
  assert.throws(() => readQuota(usage('elsewhere'), 'shared'), /变化/);
  assert.equal(readQuota({ rateLimits: { credits: { unlimited: true } } }, 'shared').credits, '不限量');
});

test('同工作区两名成员分开加密，添加去重，备用查询会续存轮换凭据，双向切换保留最新原登录', async () => {
  const initial = managedText(files.codex);
  const first = await manager.add(), [one, two] = first.accounts;
  assert.equal(first.accounts.length, 2); assert.equal((await manager.add()).accounts.length, 2);
  assert.notEqual(one.id, two.id); assert.equal(managedText(files.auth), auth('one'));
  assert.equal(managedText(files.codex), initial);
  assert.doesNotMatch(fs.readFileSync(vault, 'utf8'), /two|private-|refresh-|id_token/);
  assert.deepEqual(scratch(), []);
  action = async (_, dir) => {
    assert.notEqual(dir, home);
    assert.equal(fs.readFileSync(path.join(dir, 'auth.json'), 'utf8'), auth('two'));
    fs.writeFileSync(path.join(dir, 'auth.json'), auth('two', 'shared', 'b'));
    return usage();
  };
  const viewed = await manager.refresh(two.id);
  assert.equal(viewed.accounts[1].quota?.credits, '12.50'); assert.equal(viewed.accounts[0].quota, undefined);
  assert.equal(managedText(files.auth), auth('one')); assert.deepEqual(scratch(), []);
  action = async () => usage();
  fs.writeFileSync(files.auth, auth('one', 'shared', 'newest'));
  await manager.close(); manager = client();
  assert.equal((await manager.activate(two.id, one.id)).accounts[0].id, two.id);
  assert.equal(managedText(files.auth), auth('two', 'shared', 'b'));
  await assert.rejects(manager.remove(two.id), /当前账号/);
  await assert.rejects(manager.activate(one.id, one.id), /变化/);
  assert.equal((await manager.activate(one.id, two.id)).accounts[0].id, one.id);
  assert.equal(managedText(files.auth), auth('one', 'shared', 'newest')); assert.equal(managedText(files.codex), initial);
  assert.equal((await manager.remove(two.id)).accounts.length, 1);
  const db = new SwitchDb(); try { assert.equal(db.backups().length, 0); } finally { db.close(); }
});

test('取消登录和并发操作不会改动当前账号，临时文件会清除', async () => {
  let started!: () => void;
  const ready = new Promise<void>(done => { started = done; });
  action = async (_, dir, __, signal) => {
    fs.writeFileSync(path.join(dir, 'auth.json'), auth('two')); started();
    await once(signal, 'abort');
  };
  const adding = manager.add(); await ready;
  assert.equal((await manager.list()).signingIn, true);
  await assert.rejects(manager.add(), /正在处理/);
  const cancelled = assert.rejects(adding, /取消/);
  await manager.cancel(); await cancelled;
  assert.deepEqual(scratch(), []); assert.equal(fs.existsSync(vault), false);
  assert.equal((await manager.list()).signingIn, false); assert.equal(managedText(files.auth), auth('one'));
});

test('账号不符、网络失败和外部登录变化都不会覆盖现有登录或泄露服务端报错', async () => {
  const [one, two] = (await manager.add()).accounts;
  await manager.refresh(two.id);
  action = async () => { throw new Error('private-authorization-header'); };
  const failed = (await manager.refresh(two.id)).accounts[1];
  assert.ok(failed.error && failed.quota); assert.doesNotMatch(failed.error, /private-/);
  await assert.rejects(manager.activate(two.id, one.id), /操作失败/);
  action = async () => usage('wrong');
  await assert.rejects(manager.activate(two.id, one.id), /变化/);
  assert.equal(managedText(files.auth), auth('one'));
  action = async () => { fs.writeFileSync(files.auth, auth('external')); return usage(); };
  await assert.rejects(manager.activate(two.id, one.id), /变化/);
  assert.equal(managedText(files.auth), auth('external')); assert.deepEqual(scratch(), []);
});

test('受管存储、官方域名覆盖、工作区策略、密文损坏均拒绝不安全写入', async () => {
  const [one, two] = (await manager.add()).accounts;
  for (const text of ['cli_auth_credentials_store="keyring"', 'openai_base_url="https://other.invalid/v1"', 'chatgpt_base_url="https://chatgpt.com.other.invalid/backend-api"', 'forced_login_method="api"', '[features]\nchatgpt_account_switching=true']) {
    fs.writeFileSync(files.codex, text);
    assert.ok((await manager.list()).unavailable);
    await assert.rejects(manager.activate(two.id, one.id), AccountError);
  }
  fs.writeFileSync(files.codex, 'forced_chatgpt_workspace_id="other"');
  await assert.rejects(manager.activate(two.id, one.id), /工作区/);
  assert.equal(managedText(files.auth), auth('one'));
  fs.writeFileSync(files.codex, '');
  available = false;
  assert.ok((await manager.list()).storageWarning);
  assert.ok((await manager.refresh(one.id)).accounts[0].quota);
  await assert.rejects(manager.add(), /安全存储/);
  available = true;
  fs.writeFileSync(vault, 'corrupt');
  await assert.rejects(manager.add(), /解密/);
  assert.equal(fs.readFileSync(vault, 'utf8'), 'corrupt');
  assert.equal(managedText(files.auth), auth('one'));
});

test('只允许官方 HTTPS 登录页，无凭据和任意端口', () => {
  assert.equal(officialLoginUrl('https://auth.openai.com/oauth/authorize?state=sample'), 'https://auth.openai.com/oauth/authorize?state=sample');
  for (const url of ['https://auth.openai.com:444', 'http://auth.openai.com', 'https://auth.openai.com.invalid', 'https://third@auth.openai.com/', 'file:///tmp/login', undefined]) {
    assert.throws(() => officialLoginUrl(url), /非官方/);
  }
});
