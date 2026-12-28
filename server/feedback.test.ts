import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { afterEach, beforeEach, test } from 'node:test';
import { runInNewContext } from 'node:vm';
import { FeedbackClient, previewFeedback } from './feedback.js';

const saved = { PHUKET_SWITCH_HOME: process.env.PHUKET_SWITCH_HOME, PHUKET_SWITCH_USER_HOME: process.env.PHUKET_SWITCH_USER_HOME };
let root: string, dir: string, file: string;
beforeEach(() => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-feedback-'));
  process.env.PHUKET_SWITCH_USER_HOME = path.join(root, 'home');
  process.env.PHUKET_SWITCH_HOME = dir = path.join(root, 'data');
  file = path.join(dir, 'feedback-electron-v1.enc');
});
afterEach(() => {
  for (const [key, value] of Object.entries(saved)) {
    if (value === undefined) delete process.env[key]; else process.env[key] = value;
  }
  fs.rmSync(root, { recursive: true, force: true, maxRetries: 4 });
});

// 模拟安全存储。文件只落随机引用，测试明文仅存在本次用例的内存里。
function fixture() {
  const vault = new Map<string, string>();
  let versions = 0, storage = 0;
  const encryption = {
    async isAsyncEncryptionAvailable() { storage++; return true; },
    getSelectedStorageBackend: () => 'gnome_libsecret',
    async encryptStringAsync(text: string) {
      const id = randomBytes(40);
      vault.set(id.toString('hex'), text);
      return id;
    },
    async decryptStringAsync(data: Buffer) {
      const result = vault.get(data.toString('hex'));
      if (!result) throw Error('内部私密错误不可回显：' + file);
      return { result };
    },
  };
  const open = () => new FeedbackClient({ encryption, version: () => { versions++; return '1.5.13'; } });
  return { open, handle: open(), encryption, vault, reads: () => [versions, storage] };
}
const draft = { kind: 'network', body: '切换本机代理后，打开请求日志时空白。' };
const other = { kind: 'config', body: '更换配置没有生效。' };
async function sample(diagnostics: object, updateStatus?: unknown) {
  const result = await fixture().handle.handle('preview', { ...draft, diagnostics }, updateStatus);
  const preview = result.data;
  if (!preview || typeof preview !== 'object' || !('markdown' in preview) || typeof preview.markdown !== 'string' ||
      !('body' in preview) || typeof preview.body !== 'string') {
    assert.fail('应返回预览内容。');
  }
  return { body: preview.body, markdown: preview.markdown };
}
function seed(rows: object[]) {
  fs.mkdirSync(dir, { recursive: true });
  const db = new DatabaseSync(path.join(dir, 'phuket-switch.db'));
  try {
    db.exec('CREATE TABLE proxy_logs(id TEXT,metadata TEXT NOT NULL)');
    const add = db.prepare('INSERT INTO proxy_logs(id,metadata) VALUES(?,?)');
    for (const [i, row] of rows.entries()) add.run('私密记录-' + i, JSON.stringify(row));
    add.run('异常行', '{');
  } finally { db.close(); }
}

test('本机预览的八个类型、默认值、首行标题和完整正文可独立复用', () => {
  const input = { body: '打开请求日志后页面空白。\r\n第二行\n\n第四行' };
  const result = previewFeedback(input);
  assert.deepEqual(Object.keys(result).sort(), ['body', 'kind', 'markdown', 'title']);
  assert.equal(result.kind, 'other');
  assert.equal(result.title, '打开请求日志后页面空白。');
  assert.equal(result.body, '打开请求日志后页面空白。\n第二行\n\n第四行');
  assert.ok(Object.isFrozen(result));
  assert.ok(result.markdown.includes('## 正文\n\n    打开请求日志后页面空白。\n    第二行\n    \n    第四行'));
  assert.match(result.markdown, /本机生成，未发送/);
  assert.doesNotMatch(result.body, /未发送|附加诊断/);
  for (const [kind, label] of Object.entries({
    bug: '问题报告', config: '配置与切换', network: '网络与代理', usage: '用量与计费',
    performance: '性能与卡顿', interface: '更新与安装', feature: '功能建议', other: '其他',
  })) {
    const item = previewFeedback({ ...input, kind });
    assert.equal(item.kind, kind);
    assert.ok(item.markdown.includes('类型：' + label));
  }
  assert.equal(previewFeedback({ body: '🙂'.repeat(4000) }).title, '🙂'.repeat(72));
  assert.throws(() => previewFeedback({ body: '字'.repeat(4000), diagnostics: { cache: true } }), /4000/);
});

test('纯预览不读未选择的诊断，快照只用一次，未知信息和自由文本不回显', async () => {
  const lazy = { get version(): string { throw Error('不应读取版本'); },
    get recent(): never { throw Error('不应查询请求'); }, get updateStatus(): never { throw Error('不应读取更新'); } };
  assert.equal(previewFeedback(draft, lazy).body, draft.body);
  const fx = fixture();
  assert.deepEqual(fx.reads(), [0, 0]);
  assert.deepEqual((await fx.handle.handle('preview', draft)).data, previewFeedback(draft));
  assert.deepEqual(fx.reads(), [0, 0]);
  assert.equal(fs.existsSync(dir), false);
  const preview = await fx.handle.handle('preview', { ...draft, diagnostics: { environment: true } });
  assert.match(JSON.stringify(preview.data), /Phuket Switch 1\.5\.13/);
  assert.deepEqual(fx.reads(), [1, 0]);
  assert.equal(fs.existsSync(dir), false);
  assert.match((await sample({ update: true }, 'retry')).body, /更新状态：等待重试/);
  const invalid = previewFeedback({ ...draft, diagnostics: { environment: true, update: true } },
    { version: '伪装版本', arch: '伪装架构', platform: '伪装系统', updateStatus: '伪装状态' });
  assert.doesNotMatch(invalid.markdown, /伪装/);
  assert.match(invalid.body, /更新状态：未知/);
  let reads = 0;
  const snap = previewFeedback({ ...draft, diagnostics: { cache: true, requests: true } }, {
    get recent() { reads++; return [{ ok: 1, input: 20, cached: 10 }]; },
  });
  assert.equal(reads, 1);
  assert.match(snap.body, /50\.0%/);
});

test('不接受额外字段、无效类型、控制字符、超长输入、附件和私钥', () => {
  for (const value of [
    null, [], { kind: 'style', body: '反馈' }, { body: '  ' }, { body: 7 }, { body: '字'.repeat(4001) },
    { body: '试验\u202e文' }, { body: '试验\x00文' }, { body: '试验\ud800文' },
    { body: '-----BEGIN PRIVATE KEY-----' }, { body: 'data:image/png;base64,无效' },
    { ...draft, product: '其他' }, { ...draft, endpoint: '不可指定' }, { ...draft, title: '不可绕过脱敏' },
    { ...draft, diagnostics: { cache: 'yes' } }, { ...draft, diagnostics: { logs: true } }, { ...draft, diagnostics: null },
  ]) assert.throws(() => previewFeedback(value), /[\u4e00-\u9fff]/);
});

test('遮蔽中英文路径、空格、文件地址和共享目录，保留路径后面的故障描述', () => {
  for (const [body, expected] of [
    ['演练文件 D:\\PreviewDemo\\draft.txt 调整窗口时暂时不见了。', '演练文件 [本机路径] 调整窗口时暂时不见了。'],
    ['打开“D:\\演 练\\报告 1.md”后出现空白。', '打开“[本机路径]”后出现空白。'],
    ['目录 /home/alice/项目 缓存/测试 点击失效。', '目录 [本机路径] 点击失效。'],
    ['D:\\a\\x.txt和 C:\\b\\y.txt 都失败。', '[本机路径]和 [本机路径] 都失败。'],
    ['file:///C:/demo/a.txt 弹窗不消失', '[本机路径] 弹窗不消失'],
    ['示例路径 \\\\files\\work\\dir one\\a.csv。', '示例路径 [本机路径]。'],
    ['%APPDATA%\\example\\file.json: 出错。', '[本机路径]: 出错。'],
  ]) assert.equal(previewFeedback({ body }).body, expected);
});

test('脱敏先于标题截取，Markdown 纯文本不解释链接、脚本或嵌套标记', () => {
  const raw = [
    '报错 sk-private-sample-123456 private@example.invalid 13812345678',
    'Bearer private-1234567890', 'Cookie: SID=private; other=private', 'session_id: private',
    '密码："private value" api_key="private fixture" refresh_token=private',
    'FB1-' + 'x'.repeat(43), '9fd44189-e8bf-42b1-b3af-a45da6fec678',
    '## 伪标题', '\x60\x60\x60', '[提示](https://private.invalid/check)', '<script>测试</script>',
    '<https://private.invalid/x>', '127.0.0.1:7000',
  ].join('\n');
  const p = previewFeedback({ body: raw });
  assert.doesNotMatch(JSON.stringify(p), /private|13812345678|FB1-|9fd44189|https:|<script>|127\.0\.0\.1/);
  assert.match(p.markdown, /\n    ## 伪标题\n    \x60\x60\x60/);
  assert.ok(p.markdown.includes('    ' + p.title));
});

test('地址、代理凭据、环境变量、相对路径和不可见字符必须在核对前处理', () => {
  const raw = [
    '连接异常 https:\\/\\/private.invalid/a?secret=private',
    '本机 [2001:db8::a]:8080、2001:db8::8、198.51.100.2:1234',
    'OPENAI_API_KEY=private-value，ANTHROPIC_AUTH_TOKEN="private value"',
    '目录 ../private/a.txt 或 /workspace/private/settings.json 无法保存',
    '主机 private.invalid 和 sk-\u200bprivate12345',
    'cookie: a=private; b=private',
  ].join('\n');
  const p = previewFeedback({ body: raw });
  assert.doesNotMatch(JSON.stringify(p), /private|198\.51\.100\.2|2001:db8|https:/);
  assert.match(p.body, /连接异常/);
  for (const body of ['https://example.invalid/one', '{"messages":[{"role":"user","content":"对话正文"}]}', 'data:\u200bimage/png;base64,AA']) {
    assert.throws(() => previewFeedback({ body }), /链接|对话|附件/);
  }
});

test('反馈保留技术名称、明确接口与错误码，不放行相邻私有路径或查询参数',()=>{
  for(const body of [
    'Rust 的 Report::build 和 std::fs::File 在 12:35:46 返回 409。',
    'GET /v1/models 有效，POST /v1/responses 返回 400。',
    'session_id 不应该填错；HTTP/SSE，缓存 4096/5000，版本 v1.5.13。',
    'session_expired、thread_not_found 和 previous_response_not_found。',
  ])assert.equal(previewFeedback({body}).body,body);
  for(const path of ['/v1/responses?key=PrivateMarker','/v1/models/PrivateMarker','/custom/PrivateMarker',
    '/v1/PrivateMarker','/v1/responses#PrivateMarker','/v1/responses.PrivateMarker',
    '/v1/responses.json?param=PrivateMarker','/PrivateMarker']) {
    const p=previewFeedback({body:'POST '+path+' 返回 HTTP 401/403。'});
    assert.doesNotMatch(JSON.stringify(p),/PrivateMarker/);
    assert.ok(p.body.includes('返回 HTTP 401/403'));
  }
  const ip=previewFeedback({body:'失败 IP:2001:db8::41 和 [::1]:8080。'});
  assert.doesNotMatch(ip.body,/2001:db8|::1|8080/);
});

test('反馈在截取标题前处理身份字段，拒绝对话、请求正文及转义片段',()=>{
  for(const field of ['账号','用户名','account','user_id','session-id','thread_id','prompt_cache_key','previous_response_id',
    '账号名','用户ID','Thread ID','conversationTag','X-Codex-Turn-State']){
    const p=previewFeedback({body:field+'：“非公开 PrivateMarker”，返回 401。'});
    assert.doesNotMatch(JSON.stringify(p),/非公开|PrivateMarker/);
    assert.match(p.body,/返回 401/);
  }
  for(const value of ['PrivateMarker＠example.invalid','resp_PrivateMarker','msg_PrivateMarker','thread_not_found_PrivateMarker',
    'localhost:1234/api/PrivateMarker','[2001:db8::1]:8888/PrivateMarker','api.scope.xyz/PrivateMarker','PrivateMarker@example.invalid/profile']){
    assert.doesNotMatch(JSON.stringify(previewFeedback({body:'报错 '+value})),/PrivateMarker/);
  }
  for(const value of ['{"input":"PrivateMarker"}','{"messages":[{"role":"assistant","content":"PrivateMarker"}]}',
    '{"request_body":"PrivateMarker"}','{"type":"response.output_text.delta","delta":"PrivateMarker"}',
    '{"contents":[{"role":"model","parts":[{"text":"PrivateMarker"}]}]}','{"\\u0069nput":"PrivateMarker"}',
    '"role":"developer","content":"PrivateMarker"',String.raw`{\"input\":[\"PrivateMarker\"]}`]) {
    assert.throws(()=>previewFeedback({body:'出错：'+value}),/原始对话或请求/);
  }
  const encoded=JSON.stringify(JSON.stringify({user_id:'PrivateMarker'}));
  assert.throws(()=>previewFeedback({body:encoded}),/转义/);
});

test('筛选后取最近 20 条：兼容无 inference 的旧记录，排除文件、取消、未发送、辅助和更早样本', async () => {
  const base = { model: '私密模型', statusCode: 200, providerName: '私密供应商', url: '私密地址', account: '私密账号' };
  const skip = [
    { fileAction: 'get' }, { model: 'files:upload' }, { model: ' \t ' }, { model: null }, { inference: false },
    { attempts: 0 }, { outcome: 'not_sent' }, { outcome: 'duplicate' }, { outcome: 'rate_limited' }, { outcome: 'cancelled' }, { statusCode: 499 },
  ];
  seed([
    { ...base, inputTokens: 100000, cachedTokens: 99999, statusCode: 429 },
    { ...base, inputTokens: 100, cachedTokens: 50, latencyMs: 101, firstTokenMs: 10 },
    { ...base, inference: true, inputTokens: 300, cachedTokens: 0, latencyMs: 103, firstTokenMs: 11 },
    ...Array.from({length: 15}, () => ({ ...base, ttftMs: 500, cacheHitRatePct: 100 })),
    { ...base, statusCode: 502, inputTokens: 200, cachedTokens: 100, firstTokenMs: 6000, error: '私密报错' },
    { ...base, streamInterrupted: true }, { ...base, outcome: 'incomplete' },
    ...skip.map(v => ({ ...base, inputTokens: 5000, cachedTokens: 5000, ...v })),
  ]);
  const preview = await sample({ requests: true, cache: true });
  assert.match(preview.body, /最近 20 条.*成功 17 条，失败 3 条/);
  assert.match(preview.body, /耗时中位数 102 ms（2 条）/);
  assert.match(preview.body, /首字延迟中位数 10\.5 ms（2 条）/);
  assert.match(preview.body, /2 条，读缓存 50 \/ 输入 400 词元，合计命中率 12\.5%/);
  assert.doesNotMatch(preview.markdown, /私密|5000|6000|版本环境|更新状态/);
  const requests = await sample({ requests: true });
  assert.doesNotMatch(requests.body, /缓存汇总|词元/);
  assert.doesNotMatch((await sample({ cache: true })).body, /耗时中位数|成功 17 条/);
});

test('无数据库、未知结果、无效缓存不填零；已报告的零命中保留', async () => {
  const opts = { requests: true, cache: true };
  const empty = await sample(opts);
  assert.equal(fs.existsSync(dir), false);
  assert.doesNotMatch(empty.body, /0\.0%|0 ms|成功 0/);
  const row = { inference: true, statusCode: 200, inputTokens: 100 };
  seed([
    { model: '旧版', ttftMs: 90 }, { ...row }, { ...row, cachedTokens: null }, { ...row, cachedTokens: -1 },
    { ...row, cachedTokens: 101 }, { ...row, cachedTokens: '0' }, { ...row, cachedTokens: false },
    { ...row, cachedTokens: 2.5 }, { ...row, cachedTokens: 0, inputTokens: 0 },
    { ...row, cachedTokens: 1, statusCode: 502 },
  ]);
  const summary = (await sample(opts)).body;
  assert.doesNotMatch(summary, /0\.0%|0 ms|读缓存 0/);
  assert.match(summary, /结果未知 1 条/);
  assert.match(summary, /首字延迟中位数未知/);
  assert.match(summary, /缓存汇总.*未知/);
  const explicit = previewFeedback({ ...draft, diagnostics: opts }, { recent: [{ ok: 1, latency: 0, cached: 0, input: 100 }] });
  assert.match(explicit.body, /命中率 0\.0%/);
  assert.match(explicit.body, /耗时中位数 0 ms/);
});

test('草稿仅经用户操作加密落盘、可跨实例读取和清除，不保存诊断或预览', async () => {
  const fx = fixture();
  assert.deepEqual(await fx.handle.handle('readDraft'), { data: null });
  assert.equal(fs.existsSync(dir), false);
  assert.ok((await fx.handle.handle('saveDraft', { ...draft, diagnostics: { update: true } })).error);
  assert.deepEqual(await fx.handle.handle('saveDraft', draft), { data: true });
  assert.deepEqual(fs.readdirSync(dir), [path.basename(file)]);
  const bytes = fs.readFileSync(file);
  assert.ok(!bytes.includes(Buffer.from(draft.body)));
  assert.deepEqual(JSON.parse(fx.vault.get(bytes.toString('hex'))!), { version: 1, draft });
  assert.deepEqual(await fx.open().handle('readDraft'), { data: draft });
  assert.deepEqual(await fx.handle.handle('saveDraft', other), { data: true });
  assert.deepEqual(await fx.open().handle('readDraft'), { data: other });
  assert.ok((await fx.handle.handle('clearDraft', false)).error);
  assert.ok(fs.existsSync(file));
  assert.deepEqual(await fx.handle.handle('clearDraft', true), { data: true });
  assert.equal(fs.existsSync(file), false);
});

test('拒绝明文回退、安全存储不可用和损坏的加密返回，错误不带原文或路径', async () => {
  for (const mode of ['unavailable', 'basic_text', 'plain', 'failure', 'invalid']) {
    const fx = fixture();
    if (mode === 'unavailable') fx.encryption.isAsyncEncryptionAvailable = async () => false;
    if (mode === 'basic_text') fx.encryption.getSelectedStorageBackend = () => 'basic_text';
    if (mode === 'plain') fx.encryption.encryptStringAsync = async text => Buffer.from(text);
    if (mode === 'failure') fx.encryption.encryptStringAsync = async () => { throw Error('内部私密错误：' + file); };
    if (mode === 'invalid') fx.encryption.encryptStringAsync = async () => Buffer.from('无法解密的密文');
    const result = await fx.handle.handle('saveDraft', draft);
    assert.ok(result.error);
    assert.doesNotMatch(result.error, /内部私密错误|feedback-electron|切换本机代理/);
    assert.equal(fs.existsSync(dir), false);
    assert.deepEqual((await fx.handle.handle('preview', draft)).data, previewFeedback(draft));
  }
});

test('损坏、格式不匹配和超限的草稿绝不覆盖，只有用户确认才允许清除', async () => {
  fs.mkdirSync(dir);
  const fx = fixture();
  for (const raw of [Buffer.alloc(0), Buffer.from('异常密文'), Buffer.alloc(65537),
    await fx.encryption.encryptStringAsync('{'),
    await fx.encryption.encryptStringAsync(JSON.stringify({ version: 9, draft })),
    await fx.encryption.encryptStringAsync(JSON.stringify({ version: 1, draft: { body: '缺少分类' } })),
  ]) {
    fs.writeFileSync(file, raw);
    for (const result of [await fx.handle.handle('readDraft'), await fx.handle.handle('saveDraft', other)]) {
      assert.match(result.error ?? '', /未覆盖/);
      assert.doesNotMatch(result.error ?? '', /内部私密错误|feedback-electron/);
      assert.ok(fs.readFileSync(file).equals(raw));
    }
  }
  assert.ok((await fx.handle.handle('clearDraft')).error);
  assert.deepEqual(await fx.handle.handle('clearDraft', true), { data: true });
  assert.equal(fs.existsSync(file), false);
});

test('并发操作和加密期间外部改动不会覆盖原文件；拒绝跟随硬链接', async () => {
  const fx = fixture();
  assert.ok((await fx.handle.handle('saveDraft', draft)).data);
  const original = fx.encryption.encryptStringAsync;
  const changed = randomBytes(48);
  fx.encryption.encryptStringAsync = async text => {
    assert.ok((await fx.handle.handle('clearDraft', true)).error);
    fs.writeFileSync(file, changed);
    return original(text);
  };
  assert.match((await fx.handle.handle('saveDraft', other)).error ?? '', /发生变化/);
  assert.ok(fs.readFileSync(file).equals(changed));
  fs.linkSync(file, path.join(dir, '另一个文件'));
  assert.ok((await fx.handle.handle('clearDraft', true)).error);
  assert.ok(fs.readFileSync(file).equals(changed));
});

test('桌面桥只暴露专用操作，不提供自定义地址、文件路径或通用通讯入口', async () => {
  const calls: unknown[][] = [];
  let desktop: any;
  runInNewContext(fs.readFileSync(new URL('../electron/preload.cjs', import.meta.url), 'utf8'), {
    process: { platform: 'win32' },
    require(id: string) {
      if (id === '../package.json') return { version: '1.0.0' };
      assert.equal(id, 'electron');
      return { contextBridge: { exposeInMainWorld(name: string, api: object) {
        assert.equal(name, 'phuketDesktop'); desktop = api;
      } }, ipcRenderer: { invoke: async (...args: unknown[]) => { calls.push(args); return { data: true }; } } };
    },
  });
  assert.deepEqual(Object.keys(desktop.feedback).sort(),
    ['clearDraft', 'discardPreview', 'preview', 'readDraft', 'receipts', 'result', 'saveDraft', 'status', 'submit']);
  assert.equal(calls.length, 0);
  await desktop.feedback.preview(draft);
  await desktop.feedback.readDraft();
  await desktop.feedback.saveDraft(draft);
  await desktop.feedback.clearDraft(true);
  await desktop.feedback.discardPreview('模拟票据');
  await desktop.feedback.submit({ ticket: '模拟票据', accept: true });
  await desktop.feedback.status({ code: '模拟凭条' });
  await desktop.feedback.result({ code: '模拟凭条', result: 'open', accept: true });
  await desktop.feedback.receipts();
  assert.deepEqual(calls.map(c => c.slice(0, 2)), ['preview', 'readDraft', 'saveDraft', 'clearDraft',
    'discardPreview', 'submit', 'status', 'result', 'receipts'].map(a => ['feedback:local', a]));
  const fx = fixture();
  assert.ok((await fx.handle.handle('send', draft)).error);
  assert.ok((await fx.handle.handle('readDraft', { path: '不能指定' })).error);
  assert.equal(fs.existsSync(dir), false);
});
