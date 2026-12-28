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

const sourceId = 'cfc78a43-567b-4199-bdee-666666666666';
const destId = 'caf81e23-89c9-4003-92e3-333333333333';
const src = { id: sourceId, modelProvider:'custom', updatedAt:13, status:{type:'notLoaded'}, name:'例子 sk-do-not-expose',
  preview:'私有正文', cwd:'私有目录', projectId:'mock-project' };
const branch = { id:destId, modelProvider:'openai',forkedFromId:sourceId,updatedAt:18,status:{type:'notLoaded'} };
const tail = {data:[{id:'last-turn',status:'completed'}],nextCursor:null};
type HistoryRunner = import('./codexHistory.js').HistoryRunner;
function mockHistory() {
  const calls: Array<{method:string;params:Record<string,any>}> = [];
  const replies: Array<Record<string,any>> = [];
  const runner: HistoryRunner = async (_,dir,signal,work) => {
    assert.equal(dir,home);assert.equal(signal.aborted,false);
    return work(async (method,params)=>{
      calls.push({method,params});
      assert.notEqual(method,'turn/start');
      if (method==='thread/list') assert.equal(params.currentAccountOnly,true);
      const next=replies.shift();
      if (!next) throw new Error('模拟命令中断');
      return next;
    });
  };
  const service=new CodexAccounts({encryption,open:async()=>{},locate:()=>'codex',historyRunner:runner});
  const list=async()=>{
    replies.push({data:[src],nextCursor:'私有游标'});
    const page=await service.history('threads','');
    if (!('items' in page)) throw new Error('缺少本地对话');
    return page;
  };
  return {calls,replies,service,list};
}
test('对话列表仅显示另一线路可见主对话，不返回正文、目录或内部游标；换账号或配置必须重选',async()=>{
  const {calls,replies,service}=mockHistory();
  const input={data:[src,{...src,parentThreadId:'parent'},{...src,attachedToThreadId:'parent'},{...src,archived:true},
    {...src,ephemeral:true},branch,{...src,id:'bad'}],nextCursor:'私有游标'};
  replies.push(input);
  const page=await service.history('threads','codex://threads/'+sourceId);
  assert.ok('items' in page);
  assert.equal(page.target,'openai');
  assert.equal(page.items.length,1);
  assert.deepEqual(calls[0].params.includedThreadIds,[sourceId]);
  assert.deepEqual(calls[0].params.modelProviders,['custom']);
  for (const word of [src.cwd,src.preview,sourceId,'私有游标','sk-do-not-expose']) assert.ok(!JSON.stringify(page).includes(word));
  const ticket=page.items[0].ticket;
  await assert.rejects(service.history('continue',ticket,false),/确认/);
  await assert.rejects(service.history('continue',sourceId,true),/刷新/);
  await assert.rejects(service.history('threads','changed',page.next),/刷新/);
  await assert.rejects(service.history('threads','codex://threads/../../a'),/有效/);
  fs.writeFileSync(files.auth,auth('two'));
  await assert.rejects(service.history('continue',ticket,true),/刷新/);
  fs.writeFileSync(files.auth,auth('one'));
  fs.appendFileSync(files.codex,'\n# 变化\n');
  await assert.rejects(service.history('transcript',ticket,true),/刷新/);
  assert.equal(calls.length,1);
  await service.close();
});
test('对话在官方和 API 间接续：只分支一次；重复点击、重启后定位已有分支，不启动新一轮', async()=>{
  for (const dir of ['openai','custom']) {
    const from=dir==='openai'?src:{...src,modelProvider:'openai'};
    const to={...branch,modelProvider:dir};
    fs.writeFileSync(files.codex,'model_provider="'+dir+'"\n[model_providers.custom]\nname="示例"\nbase_url="http://127.0.0.1:1/v1"\n');
    for (let n=0;n<2;n++){
      const {calls,replies,service}=mockHistory();
      replies.push({data:[from]});
      const page=await service.history('threads','');
      assert.ok('items' in page);
      if (!n) replies.push({data:[from]},tail,{config:{model_provider:dir}},{thread:to,modelProvider:dir},tail,{data:[to]},{},{},tail);
      else replies.push({data:[from]},tail,{data:[to]},tail);
      const result=await service.history('continue',page.items[0].ticket,true);
      assert.deepEqual(result,{id:destId,existing:!!n,warning:''});
      const forks=calls.filter(c=>c.method==='thread/fork');
      assert.equal(forks.length,n?0:1);
      if (!n) {
        assert.deepEqual(forks[0].params,{threadId:sourceId,modelProvider:dir,lastTurnId:'last-turn',excludeTurns:true,deferGoalContinuation:true});
        const rename=calls.find(c=>c.method==='thread/name/set');
        assert.equal(rename?.params.threadId,destId);
        assert.ok(!rename?.params.name.includes('sk-do-not-expose'));
        assert.equal(calls.find(c=>c.method==='thread/metadata/update')?.params.projectId,'mock-project');
      }
      await service.close();
    }
  }
  const db=new SwitchDb();
  try {
    const rows=db.state('codexThreadCopies');
    assert.equal(rows.length,2);
    assert.deepEqual(Object.keys(rows[0]).sort(),['id','source','target','turn']);
  }finally{db.close();}
});
function saveCopy() {
  const db = new SwitchDb();
  try { db.setState('codexThreadCopies',[{source:sourceId,turn:'last-turn',target:'openai',id:destId}]); }
  finally { db.close(); }
}
const turnPage = (ids:string[], nextCursor:string|null=null) => ({
  data:ids.map(id=>({id,status:'completed',itemsView:'notLoaded',items:[]})),nextCursor,
});
test('接续校验：已回退的分支不能冒充完整历史，留旧分支并从源另建一次',async()=>{
  saveCopy();
  const {calls,replies,service,list}=mockHistory();
  const ticket=(await list()).items[0].ticket;
  const listed={data:[{...branch,forkedFromId:null}]};
  const replacement={...branch,id:'54106bc7-1425-4c19-969e-df8495ac924c',projectId:src.projectId};
  replies.push({data:[src]},tail,listed,{thread:branch},turnPage(['second','first']),
    listed,turnPage(['second'],'older'),tail,{config:{model_provider:'openai'}},
    {thread:replacement,modelProvider:'openai'},tail,{data:[replacement]}, {},tail);
  const made=await service.history('continue',ticket,true);
  assert.ok('id' in made && !made.existing && made.id===replacement.id);
  assert.match(made.warning,/旧分支.*保留|保留.*旧分支/);
  replies.push({data:[src]},tail,{data:[replacement]},turnPage(['newer','last-turn']));
  const reused=await service.history('continue',ticket,true);
  assert.deepEqual(reused,{id:replacement.id,existing:true,warning:''});
  const forks=calls.filter(c=>c.method==='thread/fork');
  assert.deepEqual(forks.map(c=>c.params),[{threadId:sourceId,modelProvider:'openai',
    lastTurnId:'last-turn',excludeTurns:true,deferGoalContinuation:true}]);
  assert.deepEqual(calls.filter(c=>c.method==='thread/read').map(c=>c.params),[{threadId:destId,includeTurns:false}]);
  assert.deepEqual(calls.filter(c=>c.method==='thread/name/set').map(c=>c.params.threadId),[replacement.id]);
  assert.ok(!calls.some(c=>['thread/items/list','thread/resume','thread/revert','turn/start'].includes(c.method)));
  assert.ok(calls.filter(c=>c.method==='thread/turns/list').every(c=>c.params.itemsView==='notLoaded'&&c.params.sortDirection==='desc'));
  await service.close();
});

test('接续校验：跨页定位源末轮而不是只看最新轮次，保留后续内容',async()=>{
  saveCopy();
  const {calls,replies,service,list}=mockHistory();
  const ticket=(await list()).items[0].ticket;
  const target={data:[branch]};
  const first={...turnPage(['later'],'older'),itemsRevision:'v1'};
  replies.push({data:[src]},tail,target,first,{...turnPage(['last-turn','first']),itemsRevision:'v1'},
    target,first,tail);
  const result=await service.history('continue',ticket,true);
  assert.deepEqual(result,{id:destId,existing:true,warning:''});
  const pages=calls.filter(c=>c.method==='thread/turns/list'&&c.params.threadId===destId);
  assert.deepEqual(pages.map(c=>c.params.cursor),[null,'older',null]);
  assert.ok(calls.every(c=>['thread/list','thread/turns/list'].includes(c.method)));
  await service.close();
});

test('接续校验：不可见、来源不符、在途、不完整分页或验证中发生变化均禁止复用和另建',async()=>{
  saveCopy();
  const {calls,replies,service,list}=mockHistory();
  const ticket=(await list()).items[0].ticket;
  const target={data:[branch]}, noParent={data:[{...branch,forkedFromId:null}]};
  const older=turnPage(['later'],'older'), missing=turnPage(['second','first']);
  const cases=[
    [],[{data:[]}],[{data:[{...branch,archived:true}]}],[{data:[{...branch,forkedFromId:destId}]}],
    [noParent],[noParent,{thread:{...branch,forkedFromId:null}}],[noParent,{thread:{...branch,id:sourceId}}],
    [{data:[{...branch,status:{type:'active'}}]}],[{data:[{...branch,status:{type:'systemError'}}]}],
    [target],[target,{data:[{id:'last-turn',status:'inProgress'}],nextCursor:null}],
    [target,{data:[{id:'bad',status:'unknown'}],nextCursor:null}],
    [target,{data:[{id:'last-turn',status:'completed',itemsView:'full'}],nextCursor:null}],
    [target,{data:[]}],[target,turnPage([],'bad')],[target,{data:null,nextCursor:null}],
    [target,older],[target,older,turnPage(['other'],'older')],[target,older,turnPage(['later'])],
    [target,{...older,itemsRevision:'v1'},{...tail,itemsRevision:'v2'}],
    [target,missing,{data:[{...branch,updatedAt:22}]}],[target,missing,target,turnPage(['changed'])],
    [target,missing,target,turnPage(['second']),turnPage(['changed'])],
    [target,...Array.from({length:32},(_,i)=>turnPage(['later-'+i],'cursor-'+i))],
  ];
  for(const test of cases) {
    calls.length=0;
    replies.push({data:[src]},tail,...test);
    await assert.rejects(service.history('continue',ticket,true),/仅文字|刷新/);
    assert.ok(calls.every(c=>['thread/list','thread/turns/list','thread/read'].includes(c.method)));
    assert.ok(calls.filter(c=>c.method==='thread/turns/list'&&c.params.threadId===destId).length<=32);
    replies.length=0;
  }
  const db=new SwitchDb();
  try { assert.equal(db.state('codexThreadCopies')[0].id,destId); } finally { db.close(); }
  await service.close();
});

test('进行中、刷过的新轮次、失效和拒绝确认的条目不能接续；创建结果不明不自动重发', async()=>{
  const {calls,replies,service,list}=mockHistory();
  const page=await list();
  const ticket=page.items[0].ticket;
  replies.push({data:[src]},{data:[{id:'now',status:'inProgress'}]});
  await assert.rejects(service.history('continue',ticket,true),/仍在运行/);
  replies.push({data:[{...src,status:{type:'systemError'}}]});
  await assert.rejects(service.history('continue',ticket,true),/刷新/);
  replies.push({data:[{...src,updatedAt:77}]});
  await assert.rejects(service.history('continue',ticket,true),/刷新/);
  replies.push({data:[src]},tail,{config:{model_provider:'custom'}});
  await assert.rejects(service.history('continue',ticket,true),/刷新/);
  assert.equal(calls.filter(c=>c.method==='thread/fork').length,0);
  replies.push({data:[src]},tail,{config:{model_provider:'openai'}});
  await assert.rejects(service.history('continue',ticket,true),/未确认/);
  await assert.rejects(service.history('continue',ticket,true),/刷新/);
  assert.equal(calls.filter(c=>c.method==='thread/fork').length,1);
  await service.close();
});
test('仅文字退路按页读取，忽略推理、工具、进度、文件、图片及其他非文字内容',async()=>{
  const {calls,replies,service,list}=mockHistory();
  const page=await list();
  const ticket=page.items[0].ticket;
  replies.push({data:[src]},tail,{data:[{item:{type:'agentMessage',phase:'final_answer',text:'结果'}},
    {item:{type:'agentMessage',phase:'commentary',text:'不复制'}},{item:{type:'reasoning',text:'不复制'}}],nextCursor:'older'},
    {data:[{item:{type:'commandExecution',text:'不复制'}},{item:{type:'userMessage',content:[{type:'text',text:'问题'},{type:'localImage',path:'不复制'}]}}]},tail);
  const r=await service.history('transcript',ticket,true);
  assert.deepEqual(r,{text:'用户：问题\n\n助手：结果',partial:false});
  assert.ok(!calls.some(c=>c.method==='thread/fork'));
  assert.deepEqual(calls.filter(c=>c.method==='thread/items/list').map(c=>c.params.cursor),[null,'older']);
  await service.close();
});
