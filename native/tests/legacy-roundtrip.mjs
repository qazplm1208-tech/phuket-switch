// Phuket Switch 1.5.13 → Rust 无界面版 → 1.5.13。
// 运行：node native/tests/legacy-roundtrip.mjs；加 --keep 可保留本轮隔离样本。
// 只有子进程载入旧版库。旧库和 Rust 使用同一个临时 profile，不借用本机客户端配置。

import assert from 'node:assert/strict';
import { fork, spawn } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import { setTimeout as delay } from 'node:timers/promises';

const script = fileURLToPath(import.meta.url);
const project = path.resolve(path.dirname(script), '../..');
const scratch = path.join(project, '.desktop', 'native', 'legacy-db');
const binary = process.platform === 'win32' ? 'phuket-switch.exe' : 'phuket-switch';
const sourceExe = process.env.PHUKET_TEST_EXE
  ? path.resolve(process.env.PHUKET_TEST_EXE)
  : [path.join(project,'native','target','release',binary),
    path.join(project,'.desktop','native','target','x86_64-pc-windows-msvc','release',binary),
    path.join(project,'.desktop','native','target','release',binary)].find(p=>fs.existsSync(p))
    ?? path.join(project,'native','target','release',binary);
const version = '1.5.13';
const seconds = 6;
const forbidden = '禁止访问真实配置或越过隔离目录。';
const pending = new Set();
const failures = [];
let count = 0;
let stage = '预检';

class TestError extends Error {}
function requireThat(ok, message) {
  ++count;
  if (!ok) throw new TestError(message);
}

// 只输出失败项和字段位置，不打印断言两侧的数据、接口响应正文或子进程原始日志。
function firstDifference(got, want, at = '') {
  if (got && want && typeof got === 'object' && typeof want === 'object') {
    for (const key of new Set([...Object.keys(want), ...Object.keys(got)])) {
      if (!isDeepStrictEqual(got[key], want[key])) {
        const safeKey = /^[A-Za-z0-9_/-]{1,60}$/.test(key) ? key : '字段';
        return firstDifference(got[key], want[key], at + '.' + safeKey);
      }
    }
  }
  return at;
}
function same(message, got, want) {
  ++count;
  try { assert.deepStrictEqual(got, want); }
  catch { failures.push(stage + '：' + message + firstDifference(got, want)); }
}
function errorText(error) {
  if (error instanceof TestError) return error.message;
  const code = /^[A-Z0-9_]+$/.test(error?.code ?? '') ? '（' + error.code + '）' : '';
  return stage + '失败' + code + '，请检查本地构建、旧版依赖和隔离目录权限。';
}
const digest = raw => createHash('sha256').update(raw).digest('hex');
const localBase = 'http://127.0.0.1:1';
const beforePrompt = '\uFEFF# 原始提示词\r\n中文、空白和 CRLF 需原样恢复。  \r\n';
const afterPrompt = '# 旧版写入的模拟提示词\n第二行\n';
const newClaudePrompt = '旧版创建的临时 Claude 提示词\n';
const extraKey = 'roundtrip.unowned.1.5.13';
const extraRaw = '{ "future": [null, false, 23, {"key":"中文扩展字段"}], "format": "1.5.13" }';
const editPatch = { notes: '由 Rust 修改 · 保留分组与凭据\n第二行', priority: 27, inFailoverQueue: false };
const oldPromptPatch = { name: '旧预设 · Rust 已改名', content: '# 修改后\n不写入实际客户端。' };
const addedPrompt = { name: 'Rust 新建预设', appType: 'codex', content: '仅写入临时库的 Markdown。\n' };

function location(root) {
  const home = path.join(root, 'home'), data = path.join(root, 'data');
  return {
    home, data, db: path.join(data, 'phuket-switch.db'), tmp: path.join(root, 'tmp'),
    resources: path.join(root, 'resources'), app: path.join(root, 'app'),
    codex: path.join(home, '.codex'), claude: path.join(home, '.claude'),
    roaming: path.join(home, 'AppData', 'Roaming'), local: path.join(home, 'AppData', 'Local'),
    ready: path.join(root, 'ready.port'),
  };
}
function envFor(root) {
  const f = location(root);
  const env = {
    PHUKET_SWITCH_HOME: f.data, PHUKET_SWITCH_USER_HOME: f.home, PHUKET_SWITCH_RESOURCES: f.resources,
    HOME: f.home, USERPROFILE: f.home, APPDATA: f.roaming, LOCALAPPDATA: f.local, CODEX_HOME: f.codex,
    CLAUDE_CONFIG_DIR: f.claude, GEMINI_CLI_HOME: path.join(f.home, '.gemini'),
    XDG_CONFIG_HOME: path.join(f.home, '.config'), XDG_DATA_HOME: path.join(f.home, '.local', 'share'),
    XDG_CACHE_HOME: path.join(f.home, '.cache'), TEMP: f.tmp, TMP: f.tmp, TMPDIR: f.tmp,
    NO_PROXY: '127.0.0.1,localhost,::1', NODE_USE_ENV_PROXY: '0',
  };
  // 不继承 Node 预加载脚本、应用登录、代理、云端凭据、真实用户目录和服务端口。
  if (process.platform === 'win32') {
    for (const key of ['SystemRoot','WINDIR','SystemDrive','ComSpec']) {
      if (process.env[key]) env[key] = process.env[key];
    }
    env.HOMEDRIVE = path.parse(f.home).root.slice(0, 2);
    env.HOMEPATH = f.home.slice(2);
    env.PATH = [path.dirname(process.execPath), path.join(env.SystemRoot, 'System32')].join(path.delimiter);
  } else {
    env.PATH = '/usr/bin:/bin';
    env.LANG = 'C.UTF-8';
  }
  return env;
}
function checkRoot(root) {
  requireThat(path.dirname(root) === scratch && /^case-[A-Za-z0-9]{6}$/.test(path.basename(root)), forbidden);
  for (const dir of [path.dirname(path.dirname(scratch)), path.dirname(scratch), scratch, root]) {
    const meta = fs.lstatSync(dir);
    requireThat(meta.isDirectory() && !meta.isSymbolicLink(), forbidden);
  }
  requireThat(path.dirname(fs.realpathSync(root)) === fs.realpathSync(scratch), forbidden);
}
function isolatedDir() {
  for (const dir of [path.dirname(path.dirname(scratch)), path.dirname(scratch)]) {
    const st = fs.lstatSync(dir);
    requireThat(st.isDirectory() && !st.isSymbolicLink(), forbidden);
  }
  if (!fs.existsSync(scratch)) fs.mkdirSync(scratch, { mode: 0o700 });
  requireThat(fs.lstatSync(scratch).isDirectory() && !fs.lstatSync(scratch).isSymbolicLink(), forbidden);
  const root = fs.mkdtempSync(path.join(scratch, 'case-'));
  checkRoot(root);
  const f = location(root);
  for (const dir of [f.codex, f.claude, f.roaming, f.local, f.data, f.tmp, f.app, f.resources]) {
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  }
  return root;
}
function inventory(dir, prefix = '') {
  const out = {};
  for (const item of fs.readdirSync(dir, { withFileTypes: true })) {
    const file = path.join(dir, item.name), name = prefix + item.name;
    requireThat(!item.isSymbolicLink(), forbidden);
    if (item.isDirectory()) Object.assign(out, inventory(file, name + '/'));
    else {
      requireThat(item.isFile(), forbidden);
      out[name] = digest(fs.readFileSync(file));
    }
  }
  return out;
}
function pathsForPrompt(f) {
  return [path.join(f.codex, 'AGENTS.md'), path.join(f.claude, 'CLAUDE.md')];
}
function backupBytes(f, id) {
  requireThat(typeof id === 'string' && /^[A-Za-z0-9_-]{1,200}$/.test(id), '备份编号不合法。');
  const dir = path.join(f.data, 'backups', id);
  requireThat(!fs.lstatSync(dir).isSymbolicLink(), forbidden);
  return inventory(dir);
}

async function legacyModules(root) {
  checkRoot(root);
  const f = location(root);
  const expected = envFor(root);
  for (const name of ['PHUKET_SWITCH_HOME','PHUKET_SWITCH_USER_HOME','PHUKET_SWITCH_RESOURCES',
    'HOME','USERPROFILE','APPDATA','LOCALAPPDATA','CODEX_HOME','TEMP','TMP','TMPDIR']) {
    requireThat(process.env[name] === expected[name], '旧库加载前环境隔离检查失败：' + name);
  }
  requireThat(os.homedir() === f.home && path.resolve(os.tmpdir()) === f.tmp, forbidden);
  const load = name => import(pathToFileURL(path.join(project, 'dist', name)).href);
  const constants = await load('shared/constants.js');
  requireThat(constants.APP_VERSION === version, 'dist 不是 1.5.13，拒绝把其他版本当作旧版测试。');
  const old = await load('server/db.js');
  const files = await load('server/configFiles.js');
  const sync = await load('server/configSync.js');
  const { DatabaseSync } = await import('node:sqlite');
  requireThat(old.getDataDir() === f.data, forbidden);
  const paths = files.cliPaths();
  requireThat(paths.codex === path.join(f.codex, 'config.toml') && paths.auth === path.join(f.codex, 'auth.json'), forbidden);
  requireThat(Object.values(paths).every(file => file.startsWith(f.home + path.sep)), forbidden);
  return { ...old, ...files, ...sync, DatabaseSync, paths, f };
}

function rawSnapshot(lib) {
  const db = new lib.DatabaseSync(lib.f.db, { readOnly: true });
  try {
    db.exec('PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;');
    same('数据库完整性', db.prepare('PRAGMA integrity_check').get().integrity_check, 'ok');
    same('外键完整性', db.prepare('PRAGMA foreign_key_check').all(), []);
    const rows = query => db.prepare(query).all().map(r => ({ ...r }));
    return {
      kv: Object.fromEntries(rows('SELECT key,value FROM kv_state ORDER BY key').map(r => [r.key, r.value])),
      logs: rows('SELECT id,metadata FROM proxy_logs ORDER BY rowid'),
      extra: rows('SELECT id, hex(payload) AS content FROM legacy_roundtrip_extra'),
      schema: rows("SELECT name,sql FROM sqlite_schema WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY name"),
      providers: rows('SELECT * FROM providers ORDER BY id'),
      prompts: rows('SELECT * FROM prompts ORDER BY id'),
      backups: rows('SELECT * FROM backups ORDER BY id'),
    };
  } finally { db.close(); }
}

function seed(lib) {
  const { SwitchDb, paths, f } = lib;
  const db = new SwitchDb();
  let result;
  try {
    const tag = randomUUID();
    const key = app => 'TEST_ONLY_' + tag + '_' + app;
    const fast = { ...db.state('fastMode'), strategy: 'hybrid', codexContextWindow: 500000,
      codexAutoCompactTokenLimit: 450000, fastModelMap: { 'gpt-6.3-astra': 'gpt-6.3-astra-fast' } };
    const settings = { ...db.state('settings'), theme: 'dark', language: 'zh-CN',
      autoCheckUpdates: false, autoSilentUpdate: false, seenTutorialVersion: version, defaultGptFastConfig: fast };
    const proxySettings = { ...db.state('proxySettings'), requestTimeoutMs: 60000, autoRetryCount: 4, logRequests: true };
    const takeover = Object.fromEntries(lib.apps.map(name => [name, false]));
    const add = (appType, protocol, model, priority, extra = {}) => db.createProvider({
      appType, name: '旧版 · ' + appType + ' ' + priority, protocol,
      baseUrl: localBase + '/' + appType + (protocol === 'openai-responses' ? '/v1' : ''),
      apiKey: key(appType + priority), model, availableModels: [model, model + '-alt'], priority,
      inFailoverQueue: true, notes: '合成样本 ' + tag + '\n中文备注', ...extra,
    });
    const primary = add('codex', 'openai-responses', 'gpt-6.3-astra', 10, {
      phuketGroupId: 49, phuketGroupName: '本地合成分组', phuketPlatform: 'openai', rateMultiplier: 0.125,
      lastTestOk: false, lastLatencyMs: 117, lastTestedAt: '2026-01-02T03:04:05.000Z', codexFastConfig: fast,
    });
    const reserve = add('codex', 'openai-responses', 'gpt-6.2-sol', 20, { lastTestOk: true, lastLatencyMs: 0 });
    const claude = add('claude', 'anthropic-messages', 'claude-fixture', 30, {
      claudeModelMap: { opus: 'opus-fixture', sonnet: 'sonnet-fixture', haiku: 'haiku-fixture', defaultModel: 'sonnet-fixture' },
    });
    const rest = [
      add('gemini', 'gemini-native', 'gemini-fixture', 40), add('antigravity', 'gemini-native', 'agy-fixture', 50),
      add('gpt-native', 'openai-responses', 'gpt-fixture', 60),
      add('deepseek-harness', 'openai-responses', 'deepseek-fixture', 70),
    ];
    for (const p of [primary, claude, ...rest]) db.setCurrentProvider(p.appType, p.id);
    const routes = [{ id: randomUUID(), sourceClient: 'codex', sourceModel: 'claude-alias',
      targetProviderId: claude.id, targetModel: claude.model, enabled: false }];
    const download = { ...db.state('directDownload'), connections: 9, retries: 2, resume: false,
      maxRate: '2.5MB', customInstructions: '合成的下载偏好，不下发文件。' };
    // 只验证会话字段的离线存取和脱敏，不登录、不刷新令牌、不请求账号或额度接口。
    const session = { token: key('offline-session'), refreshToken: key('offline-refresh'),
      account: { id: 7101, username: '合成账号', email: 'test@example.invalid', allowed_groups: [49], balance: 0 } };
    const state = { settings, fastMode: fast, proxySettings, proxyTakeover: takeover,
      proxyOriginalConfigs: {}, phuketSession: session, modelRoutes: routes, directDownload: download,
      codexResumeProxy: false, codexCatalogRouteSlugs: ['legacy-route-name'],
      antigravityModelBindings: { demo: 'gemini-api://127.0.0.1:1/fixture/v1beta/models/agy-fixture' },
      codexOfficialDefaults: { model: 'official-fixture', model_provider: null, model_context_window: 240000 },
      imagePrompt: { ...db.state('imagePrompt'), baseUrl: localBase + '/v1', apiKey: key('image'), customInstructions: '仅做往返校验' },
      aiAssistant: { ...db.state('aiAssistant'), baseUrl: localBase + '/v1', apiKey: key('assistant'), hasKey: true },
    };
    db.transaction(() => { for (const [k, v] of Object.entries(state)) db.setState(k, v); });
    const prompt = db.createPrompt({ appType: 'codex', name: '旧系统提示词', content: '旧预设\n第一行\n' });
    db.enablePrompt(prompt);
    db.createPrompt({ appType: 'claude', name: '保留不变的预设', content: '不可丢失\r\n第二行' });
    const log = { appType: 'codex', providerId: primary.id, providerName: primary.name, model: primary.model,
      method: 'POST', path: '/v1/responses', protocol: primary.protocol, attempts: 1, status: 200, elapsedMs: 17,
      createdAt: '2026-01-02T03:04:05.000Z', outcome: 'success', inputTokens: 38, outputTokens: 11 };
    db.addLog({ ...log, id: randomUUID(), keptMetadata: { flag: false, unit: '合成字段' } }, 7101);
    db.addLog({ ...log, id: randomUUID(), outcome: 'duplicate', status: 409, guardReason: '模拟历史标记',
      guardRemainingMs: 777, retryBlocked: true, previousStatus: 502, error: '模拟历史错误' }, 7102);
    db.addLog({ ...log, id: randomUUID(), outcome: 'rate_limited', status: 429, retryAfterMs: 4321 });
    const write = (file, body) => {
      requireThat(file.startsWith(f.home + path.sep), forbidden);
      fs.writeFileSync(file, body, { flag: 'wx', mode: 0o600 });
    };
    write(paths.codex, '# 隔离样本，禁止覆盖\r\nmodel = "official-fixture"\r\nmodel_reasoning_effort = "high"\r\n');
    write(paths.auth, JSON.stringify({ auth_mode: 'chatgpt', tokens: { access_token: key('session'), account_id: 'synthetic' } }));
    write(paths.claude, JSON.stringify({ env: { KEEP: '只在临时目录保留' }, language: 'zh-CN' }));
    write(paths.codexPrompt, beforePrompt);
    const plan = new Map([[paths.codexPrompt, afterPrompt], [paths.claudePrompt, newClaudePrompt]]);
    const first = lib.commitFiles(db, 'codex', 'Apply prompt preset', plan);
    requireThat(first.applied && first.backupId, '旧版没有成功创建真实备份清单。');
    same('旧库创建两个模拟文件备份', first.changedPaths, pathsForPrompt(f));
    same('旧库所有接管标志关闭', db.state('proxyTakeover'), takeover);
    result = {
      tag, primary: primary.id, reserve: reserve.id, prompt: prompt.id, backupId: first.backupId,
      providers: db.providers(), publicProviders: db.providers().map(lib.toProviderView),
      prompts: db.prompts(), logs: db.logs(), backups: db.backups(), routes, settings, fast, proxySettings, takeover,
      secrets: [...db.providers().map(p => p.apiKey), key('session'), key('assistant'), key('image'), key('new'),
        session.token, session.refreshToken],
      newProvider: { appType: 'codex', name: 'Rust 新建供应商', protocol: 'openai-responses',
        model: 'gpt-synthetic-native', availableModels: ['gpt-synthetic-native','gpt-synthetic-alt'],
        apiKey: key('new'), baseUrl: localBase + '/new/v1', notes: '新增后回到 1.5.13 读取', priority: 13, inFailoverQueue: true },
    };
  } finally { db.close(); }

  // 模拟 1.x 其他功能留下的未知设置与独立表；旧库的 setState 只更新已存在行。
  const sql = new lib.DatabaseSync(f.db);
  try {
    sql.prepare('INSERT INTO kv_state(key,value) VALUES(?,?)').run(extraKey, extraRaw);
    sql.exec("CREATE TABLE legacy_roundtrip_extra(id INTEGER PRIMARY KEY, payload BLOB NOT NULL); INSERT INTO legacy_roundtrip_extra VALUES(17,x'00FF120034');");
  } finally { sql.close(); }
  result.raw = rawSnapshot(lib);
  result.homeFiles = inventory(f.home);
  result.backupFiles = backupBytes(f, result.backupId);
  return result;
}

function expectedProviders(old, native) {
  return old.providers.map(p => {
    if (p.id === old.primary) return { ...p, isCurrent: false, updatedAt: native.active.updatedAt };
    if (p.id === old.reserve) return { ...p, ...editPatch, updatedAt: native.changed.updatedAt };
    return p;
  });
}

function verifyLegacy(lib, old, native) {
  const { SwitchDb, f, paths } = lib;
  const raw = rawSnapshot(lib);
  same('Rust 保留未知设置原文', raw.kv[extraKey], extraRaw);
  same('Rust 未改写原始日志和计费归属', raw.logs, old.raw.logs);
  same('Rust 未丢弃额外表中的二进制内容', raw.extra, old.raw.extra);
  for (const schema of old.raw.schema) {
    same('保留表及索引定义 ' + schema.name, raw.schema.find(row => row.name === schema.name), schema);
  }
  for (const [key, value] of Object.entries(old.raw.kv)) {
    if (!['settings','fastMode'].includes(key)) same('Rust 未改动其他设置 ' + key, raw.kv[key], value);
  }
  const db = new SwitchDb();
  try {
    same('旧版读回 Rust 设置', db.state('settings'), native.settings);
    same('旧版读回 Rust Fast 设置', db.state('fastMode'), native.fast);
    same('旧版读回全部旧路由', db.state('modelRoutes'), old.routes);
    same('旧版读回代理参数及显式 60 秒超时', db.state('proxySettings'), old.proxySettings);
    same('旧版读回全关闭的接管状态', db.state('proxyTakeover'), old.takeover);
    same('旧版离线读回完整的合成登录态', db.state('phuketSession'), JSON.parse(old.raw.kv.phuketSession));
    same('旧版读回未知设置', db.state(extraKey), JSON.parse(extraRaw));
    same('旧版读回原日志展示数据', db.logs(), old.logs);
    for (const owner of [7101, 7102, 7999]) {
      const expected = old.logs.items.filter(row => {
        const original = old.raw.logs.find(item => row.id === item.id);
        const recorded = JSON.parse(original.metadata)._billingOwner;
        return recorded == null || recorded === owner;
      });
      same('旧版计费归属隔离 ' + owner, db.billingLogs(owner), expected);
    }
    same('旧版供应商总数', db.providers().length, old.providers.length + 1);
    for (const p of expectedProviders(old, native)) {
      same('旧版读回原供应商 ' + p.appType + ' ' + p.priority, db.provider(p.id), p);
    }
    const added = db.provider(native.active.id);
    same('旧库能读取新增供应商的完整模拟密钥及其余字段', added, { ...native.active, apiKey: old.newProvider.apiKey });
    same('旧版读取新增供应商展示态', lib.toProviderView(added), native.active);
    same('旧版当前 Codex 供应商唯一', db.providers('codex').filter(p => p.isCurrent).map(p => p.id), [native.active.id]);
    for (const p of old.providers.filter(p => p.appType !== 'codex' && p.isCurrent)) {
      same('旧版其他当前供应商不变 ' + p.appType, db.current(p.appType), p);
    }
    same('旧版提示词内容、启用标志及顺序', db.prompts(), native.prompts);
    same('旧版能够列出新旧备份', db.backups(), native.backups);
    same('旧版重新打开未重写备份原文', backupBytes(f, old.backupId), old.backupFiles);
    const oldPlan = lib.readBackupPlan(db, old.backupId).plan;
    same('原备份按字节保留 BOM 与 CRLF', oldPlan.get(paths.codexPrompt)?.toString('utf8'), beforePrompt);
    same('原备份保留不存在的文件', oldPlan.get(paths.claudePrompt), null);
    const undo = lib.readBackupPlan(db, native.undo).plan;
    same('旧版读 Rust 备份中的 Codex 原文', undo.get(paths.codexPrompt)?.toString('utf8'), afterPrompt);
    same('旧版读 Rust 备份中的 Claude 原文', undo.get(paths.claudePrompt)?.toString('utf8'), newClaudePrompt);
    same('旧版重新打开未主动改动模拟客户端文件', inventory(f.home), native.homeFiles);
  } finally { db.close(); }

  const reopened = rawSnapshot(lib);
  // 两个实现都可以追加新字段或表，但旧版仅打开数据库不能损坏 Rust 写入的任何现有记录。
  for (const table of ['providers', 'prompts', 'backups', 'logs', 'extra', 'schema']) {
    same('1.5.13 打开并关闭后未改写 ' + table, reopened[table], raw[table]);
  }
  for (const [k, v] of Object.entries(raw.kv)) {
    same('旧版重开后状态仍在 ' + k, reopened.kv[k], v);
  }

  stage = '旧版反向恢复';
  const again = new SwitchDb();
  let rollback;
  try {
    // 仅还原刚由 Rust 在临时 home 生成、且路径已明确核对过的两份提示词备份。
    const { plan } = lib.readBackupPlan(again, native.undo);
    requireThat(isDeepStrictEqual([...plan.keys()], pathsForPrompt(f)), forbidden);
    rollback = lib.restoreBackup(again, native.undo);
    same('旧库能实际还原 Rust 的备份', rollback.changedPaths, pathsForPrompt(f));
    requireThat(rollback.applied && rollback.backupId !== native.undo, '旧版未创建独立的反向恢复快照。');
    same('反向恢复后所有客户端文件逐字节回到初始状态', inventory(f.home), old.homeFiles);
    same('旧库反向恢复后原始日志仍在', again.logs(), old.logs);
    same('旧库反向恢复后 Rust 新增供应商仍在', again.current('codex').id, native.active.id);
    same('旧库反向恢复后接管仍为关闭', again.state('proxyTakeover'), old.takeover);
    same('旧库反向恢复后仍保留全部设置', again.state('settings'), native.settings);
    same('旧库反向恢复后保留新旧预设', again.prompts(), native.prompts);
    same('旧库反向恢复新增一份备份', again.backups().length, native.backups.length + 1);
  } finally { again.close(); }
  const final = rawSnapshot(lib);
  same('最终原始日志和归属完整', final.logs, old.raw.logs);
  same('最终未知设置保持字节一致', final.kv[extraKey], extraRaw);
  same('最终扩展表保持一致', final.extra, old.raw.extra);
  return { providers: final.providers.length, prompts: final.prompts.length, logs: final.logs.length,
    backups: final.backups.length, originalSettings: Object.keys(old.raw.kv).length };
}

function localApi(port, secrets, child) {
  requireThat(Number.isInteger(port) && port > 0 && port <= 65535, '临时管理端口无效。');
  return (method, route, input, status = 200) => new Promise((resolve, reject) => {
    requireThat(pending.has(child) && child.exitCode === null && child.signalCode === null, '临时服务已退出，停止后续请求。');
    requireThat(route.startsWith('/api/') && !route.includes('://') && !route.includes('..'), '不允许访问非本机管理接口。');
    const body = input === undefined ? null : Buffer.from(JSON.stringify(input));
    const req = http.request({ hostname: '127.0.0.1', port, path: route, method, agent: false,
      headers: body ? { 'Content-Type': 'application/json', 'Content-Length': body.length } : {} }, res => {
      let bytes = 0;
      const chunks = [];
      res.on('data', chunk => {
        bytes += chunk.length;
        if (bytes > 4 * 1024 * 1024) res.destroy(new TestError('接口响应超过测试上限。'));
        else chunks.push(chunk);
      });
      res.on('error', reject);
      res.on('end', () => {
        try {
          const text = Buffer.concat(chunks).toString('utf8');
          requireThat(!secrets.some(secret => text.includes(secret)), method + ' ' + route + ' 回显了模拟凭据。');
          requireThat(res.statusCode === status, method + ' ' + route + ' 返回 ' + res.statusCode + '，预期 ' + status + '。');
          resolve(text ? JSON.parse(text) : null);
        } catch (e) { reject(e); }
      });
    });
    req.setTimeout(3000, () => req.destroy(new TestError('本机管理请求超时：' + route)));
    req.on('error', reject);
    req.end(body);
  });
}

async function exercise(root, port, old, child) {
  const f = location(root);
  const api = localApi(port, old.secrets, child);
  const get = path => api('GET', path);
  const proxyOff = async () => {
    const value = await get('/api/proxy/status');
    requireThat(value.running === false && value.baseUrl === null && isDeepStrictEqual(value.takeover, old.takeover),
      '临时代理状态异常，已停止后续写操作。');
    same('代理设置和显式超时未被重置', value.settings, old.proxySettings);
  };
  stage = 'Rust 读取 1.5.13';
  same('管理接口仅响应本机测试', (await get('/api/health')).ok, true);
  const providers = await get('/api/providers');
  // 除每轮唯一的就绪文件，还用本轮数据库标记确认连接的是刚启动的子进程。
  requireThat(providers.some(p => p.id === old.primary && p.notes.includes(old.tag)), '响应不属于本轮合成库，拒绝写入。');
  await proxyOff();
  same('读取所有旧供应商、掩码、模型及队列', providers, old.publicProviders);
  same('Claude Desktop 兼容查询', await get('/api/providers?appType=claude-desktop'),
    old.publicProviders.filter(p => p.appType === 'claude'));
  same('读取旧设置', await get('/api/settings'), old.settings);
  same('读取旧速度与上下文配置', await get('/api/fast-mode'), old.fast);
  same('读取旧路由', await get('/api/routes'), old.routes);
  same('读取旧提示词及启用状态', await get('/api/extensions/prompts'), old.prompts);
  same('读取真实旧备份清单', await get('/api/backups'), old.backups);
  const allLogs = await get('/api/proxy/logs?limit=100');
  same('日志归属隐藏和历史未发送记录转换', allLogs, old.logs);
  same('日志游标分页', await get('/api/proxy/logs?limit=1&cursor=' + old.logs.items[0].id),
    { total: old.logs.total, items: [old.logs.items[1]] });
  same('既有未发送记录不会被还原为推理请求', allLogs.items.slice(0, 2).map(log => [log.outcome, log.attempts]),
    [['not_sent', 0], ['not_sent', 0]]);
  const overview = await get('/api/overview');
  same('本地概览可以读取合成账号且未回显凭据', [overview.phuket?.authenticated, overview.phuket?.account?.id], [true, 7101]);
  same('六类当前供应商', overview.currentProviders.map(p => p.id).sort(), old.providers.filter(p => p.isCurrent).map(p => p.id).sort());
  same('只识别隔离的模拟官方登录', overview.liveCliStates.find(v => v.appType === 'codex')?.codexOfficial, true);
  const preview = await get('/api/providers/' + old.primary + '/preview-diff');
  same('预览不含交互登录文件', preview.files.some(v => v.path === path.join(f.codex, 'auth.json')), false);
  requireThat(preview.files.length > 0 && preview.files.every(v => v.path.startsWith(f.home + path.sep)), forbidden);
  same('读取和预览不写模拟客户端', inventory(f.home), old.homeFiles);
  same('读取和预览不创建快照', await get('/api/backups'), old.backups);

  stage = 'Rust 修改模拟库';
  const preferences = { ...old.settings, theme: 'light', seenTutorialVersion: 'native-fixture' };
  same('更新偏好不丢失既有字段', await api('PUT', '/api/settings', preferences), preferences);
  const changed = await api('PUT', '/api/providers/' + old.reserve, editPatch);
  const previous = old.publicProviders.find(p => p.id === old.reserve);
  same('修改旧供应商保留未指定字段', changed, { ...previous, ...editPatch, updatedAt: changed.updatedAt });
  const created = await api('POST', '/api/providers', old.newProvider, 201);
  requireThat(typeof created.id === 'string' && /^[\w-]+$/.test(created.id), '新增供应商编号无效。');
  const { apiKey, ...withoutKey } = old.newProvider;
  const maskedKey = apiKey.slice(0, 7) + '...' + apiKey.slice(-4);
  same('新供应商掩码及字段', created, { ...withoutKey, maskedKey, id: created.id, isCurrent: false,
    createdAt: created.createdAt, updatedAt: created.updatedAt });
  const activated = await api('POST', '/api/providers/' + created.id + '/activate', { applyToSystem: false });
  same('只改当前选择，不下发客户端配置', activated.system, { applied: false, backupId: null, changedPaths: [] });
  const active = activated.provider;
  same('新供应商成为当前项', active, { ...created, isCurrent: true, updatedAt: active.updatedAt });
  const fast = { ...old.fast, enabled: false, speedMode: 'standard', serviceTier: 'default',
    strategy: 'tier_only', codexContextWindow: 800000, codexAutoCompactTokenLimit: 720000 };
  const savedFast = await api('PUT', '/api/fast-mode', { config: fast, applyToCodex: false });
  same('Fast 仅修改数据库', savedFast, { config: fast, system: { applied: false, backupId: null, changedPaths: [] } });
  const settings = { ...preferences, defaultGptFastConfig: fast };
  same('速度偏好和通用设置保持一致', await get('/api/settings'), settings);
  same('新旧当前供应商不冲突', (await get('/api/providers?appType=codex')).filter(v => v.isCurrent).map(v => v.id), [active.id]);
  const edited = await api('PUT', '/api/extensions/prompts/' + old.prompt, oldPromptPatch);
  same('修改旧预设后取消过期启用标志', edited, { ...old.prompts[0], ...oldPromptPatch, enabled: false });
  const newPrompt = await api('POST', '/api/extensions/prompts', addedPrompt, 201);
  same('新增预设没有自动应用', newPrompt, { ...addedPrompt, id: newPrompt.id, enabled: false });
  const prompts = await get('/api/extensions/prompts');
  same('读取全部新旧预设', prompts, [edited, old.prompts[1], newPrompt]);
  same('修改设置与供应商不下发任何文件', inventory(f.home), old.homeFiles);
  await proxyOff();

  stage = 'Rust 恢复旧版模拟备份';
  const prior = await get('/api/backups');
  requireThat(prior.length === 1 && prior[0].id === old.backupId &&
    isDeepStrictEqual(prior[0].files, pathsForPrompt(f)), '还原目标并非隔离的两份提示词，拒绝继续。');
  const undo = await api('POST', '/api/backups/' + old.backupId + '/restore', {});
  requireThat(undo.applied && undo.backupId !== old.backupId && undo.backupId, 'Rust 还原旧备份时未生成撤销备份。');
  same('只写入两份隔离提示词', undo.changedPaths, pathsForPrompt(f));
  const homeFiles = { ...old.homeFiles, '.codex/AGENTS.md': digest(Buffer.from(beforePrompt)) };
  delete homeFiles['.claude/CLAUDE.md'];
  same('旧备份恢复原始字节且未改认证与其他文件', inventory(f.home), homeFiles);
  same('旧备份目录未被覆盖', backupBytes(f, old.backupId), old.backupFiles);
  const backups = await get('/api/backups');
  same('保留旧备份并添加新备份', backups.map(v => v.id), [undo.backupId, old.backupId]);
  requireThat(isDeepStrictEqual(backups[0].files, pathsForPrompt(f)), forbidden);
  same('Rust 操作未产生代理推理日志', await get('/api/proxy/logs'), old.logs);
  await proxyOff();
  return { active, changed, settings, fast, prompts, backups, homeFiles, undo: undo.backupId };
}

function watch(child) {
  pending.add(child);
  child.stdout?.resume();
  child.stderr?.resume();
  return new Promise(resolve => {
    let error = null;
    child.once('error', e => { error = e.code ?? 'CREATE_PROCESS'; });
    child.once('close', (code, signal) => {
      pending.delete(child);
      resolve({ code, signal, error });
    });
  });
}
function stop(child) {
  if (pending.has(child) && child.exitCode == null && child.signalCode == null) child.kill();
}
async function worker(root, kind, input) {
  checkRoot(root);
  const child = fork(script, ['--worker', kind], {
    cwd: root, env: envFor(root), execArgv: ['--no-warnings'], windowsHide: true, silent: true, serialization: 'advanced',
  });
  const closed = watch(child);
  const timeout = setTimeout(() => stop(child), 18000);
  let reply;
  child.once('message', result => { reply = result; });
  try {
    child.send(input ?? {}, err => { if (err) stop(child); });
    const result = await closed;
    requireThat(reply && !reply.error && result.code === 0, reply?.error ?? '旧版子进程异常退出。');
    count += reply.count;
    failures.push(...reply.failures);
    return reply.value;
  } finally {
    clearTimeout(timeout);
    stop(child);
    await closed;
  }
}

async function runNative(root, seed) {
  checkRoot(root);
  const f = location(root);
  const exe = path.join(f.app, binary);
  fs.copyFileSync(sourceExe, exe, fs.constants.COPYFILE_EXCL);
  if (process.platform !== 'win32') fs.chmodSync(exe, 0o700);
  requireThat(fs.existsSync(f.db) && !fs.existsSync(f.ready), '无法定位旧版模拟库或临时就绪文件已存在。');
  const child = spawn(exe, ['--headless','--offline-start','--profile',root,'--port','0',
    '--ready-file',f.ready,'--quit-after',String(seconds)], {
    cwd: root, env: envFor(root), windowsHide: true, shell: false, stdio: ['ignore','pipe','pipe'],
  });
  const closed = watch(child);
  const timeout = setTimeout(() => stop(child), (seconds + 22) * 1000);
  try {
    const until = Date.now() + 15000;
    let port;
    while (Date.now() < until && pending.has(child)) {
      if (fs.existsSync(f.ready)) {
        const content = fs.readFileSync(f.ready,'utf8').trim();
        if (/^\d{1,5}$/.test(content)) { port = Number(content); break; }
      }
      await delay(35);
    }
    requireThat(port && pending.has(child), '无界面版未在规定时间内写入本轮就绪端口。');
    const result = await exercise(root, port, seed, child);
    stage = 'Rust 正常退出';
    const ended = await closed;
    requireThat(ended.code === 0 && !ended.signal && !ended.error, 'Rust 无界面版未按 --quit-after 正常退出。');
    same('Rust 退出后未额外改动客户端文件', inventory(f.home), result.homeFiles);
    return result;
  } finally {
    clearTimeout(timeout);
    stop(child);
    await closed;
  }
}

async function main() {
  const args = process.argv.slice(2);
  requireThat(args.every(arg => arg === '--keep'), '用法：node native/tests/legacy-roundtrip.mjs [--keep]');
  const keep = args.includes('--keep');
  for (const file of [sourceExe, path.join(project,'dist/server/db.js'), path.join(project,'dist/server/configFiles.js'),
    path.join(project,'dist/server/configSync.js'), path.join(project,'dist/shared/constants.js')]) {
    requireThat(fs.existsSync(file) && fs.lstatSync(file).isFile(), '缺少项目本地构建文件：' + path.relative(project, file));
  }
  requireThat(typeof process.getBuiltinModule === 'function' && Number(process.versions.node.split('.')[0]) >= 22,
    '请使用支持 node:sqlite 的 Node.js 版本。');
  const root = isolatedDir();
  const interrupt = () => {
    for (const child of pending) stop(child);
    process.exitCode = 130;
  };
  process.once('SIGINT', interrupt);
  process.once('SIGTERM', interrupt);
  try {
    stage = '旧版建库';
    const old = await worker(root, 'seed');
    console.log('1/3  1.5.13 已建立合成库并退出，包含 ' + old.providers.length + ' 个供应商、' + old.logs.total + ' 条日志和可恢复备份。');
    stage = '启动隔离无界面版';
    const native = await runNative(root, old);
    console.log('2/3  Rust 完成本机读写及旧备份还原，未启动代理，已按时退出。');
    stage = '旧版复读';
    const result = await worker(root, 'verify', { old, native });
    console.log('3/3  1.5.13 已重新打开并还原 Rust 备份：' + result.providers + ' 个供应商、' +
      result.prompts + ' 个预设、' + result.logs + ' 条日志、' + result.backups + ' 份备份；逐项核对 ' + result.originalSettings + ' 行原设置。');
    if (failures.length) {
      for (const issue of failures) console.error('不兼容：' + issue);
      throw new TestError('往返联调发现 ' + failures.length + ' 个不一致项。');
    }
    console.log('往返联调通过。合成数据与隔离边界共 ' + count + ' 项断言。');
  } finally {
    process.removeListener('SIGINT', interrupt);
    process.removeListener('SIGTERM', interrupt);
    checkRoot(root);
    if (keep) console.log('保留本轮隔离目录：' + root);
    else if (!pending.size) fs.rmSync(root, { recursive:true, force:true, maxRetries:6, retryDelay:100 });
  }
}

if (process.argv[2] === '--worker' && process.send) {
  process.once('message', async input => {
    let result;
    try {
      const kind = process.argv[3];
      requireThat(['seed','verify'].includes(kind), '无效的隔离测试阶段。');
      stage = kind === 'seed' ? '旧版建库' : '旧版复读';
      const lib = await legacyModules(process.cwd());
      const value = kind === 'seed' ? seed(lib) : verifyLegacy(lib, input.old, input.native);
      result = { value, failures, count };
    } catch (e) {
      result = { error: errorText(e) };
      process.exitCode = 1;
    }
    process.send(result, () => process.disconnect());
  });
} else {
  main().catch(e => {
    console.error(errorText(e));
    process.exitCode = 1;
  });
}
