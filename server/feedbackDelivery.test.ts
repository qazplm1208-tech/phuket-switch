//! 仅使用进程内传输替身和临时密文目录。失败断言不输出查询码、正文或模拟服务的错误原文。
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, test } from 'node:test';
import { FeedbackClient } from './feedback.js';

const saved = { PHUKET_SWITCH_HOME: process.env.PHUKET_SWITCH_HOME, PHUKET_SWITCH_USER_HOME: process.env.PHUKET_SWITCH_USER_HOME };
let root: string, file: string;
beforeEach(() => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-feedback-public-'));
  process.env.PHUKET_SWITCH_USER_HOME = path.join(root, 'home');
  process.env.PHUKET_SWITCH_HOME = path.join(root, 'data');
  file = path.join(root, 'data', 'feedback-receipts-v2.enc');
});
afterEach(() => {
  for (const [key, value] of Object.entries(saved)) {
    if (value === undefined) delete process.env[key]; else process.env[key] = value;
  }
  fs.rmSync(root, { recursive: true, force: true, maxRetries: 4 });
});

const origin = 'https://codex-studio-feedback.infinitenacre257.chatgpt.site';
const repo = 'https://github.com/qazplm1208-tech/phuket-switch/issues/';
const codeOf = () => 'FB1-' + randomBytes(32).toString('base64url');
const draft = { kind: 'config', body: '合成文字：应用配置后，切换按钮未启用。' };
const base = { ok: true, product: 'switch', id: 'CS-SyntheticExample', status: 'received', message: '', updatedAt: 1798300000000 };
type Mock = (url: string, init: RequestInit) => Promise<Response>;
function fixture(transport: Mock) {
  const vault = new Map<string, string>(), requests: {url: string; init: RequestInit}[] = [];
  const encryption = {
    isAsyncEncryptionAvailable: async () => true,
    getSelectedStorageBackend: () => 'gnome_libsecret',
    async encryptStringAsync(text: string) {
      const bytes = randomBytes(48);
      vault.set(bytes.toString('hex'), text);
      return bytes;
    },
    async decryptStringAsync(bytes: Buffer) {
      const result = vault.get(bytes.toString('hex'));
      if (!result) throw Error('私密数据错误');
      return { result };
    },
  };
  const make = () => new FeedbackClient({ encryption, version: () => '1.5.13',
    fetch: async (url, init) => { requests.push({ url, init }); return transport(url, init); },
  });
  return { make, client: make(), requests, encryption, vault };
}
async function call(client: FeedbackClient, action: string, input?: unknown) {
  const reply = await client.handle(action, input);
  if (reply.error || !reply.data) assert.fail('未得到预期的本机反馈操作结果：' + action);
  return reply.data as Record<string, any>;
}
const submit = (client: FeedbackClient, ticket: string) => call(client, 'submit', { ticket, accept: true });

test('短期预览只认可当前票据和明确确认，篡改正文、地址、产品、过期或撤销一律不发送', async t => {
  t.mock.timers.enable({ apis: ['Date'], now: 1798300000000 });
  const { client, requests, make } = fixture(async () => Response.json(base));
  const first = await call(client, 'preview', draft);
  assert.ok(first.ticket && first.expiresAt === Date.now() + 15 * 60000);
  const input = { ticket: first.ticket, accept: true };
  for (const bad of [{}, { ...input, accept: 'true' }, { ...input, accept: false }, { ...input, ticket: '错误' },
    { ...input, product: 'studio' }, { ...input, body: '被修改' }, { ...input, code: codeOf() },
    { ...input, url: '不应支持' }, { ...input, headers: {} }, { ...input, key: '无效' }]) {
    assert.ok((await client.handle('submit', bad)).error);
  }
  assert.ok((await make().handle('submit', input)).error);
  const second = await call(client, 'preview', { ...draft, kind: 'network' });
  assert.ok((await client.handle('submit', input)).error);
  await client.handle('discardPreview', second.ticket);
  assert.ok((await client.handle('submit', { ticket: second.ticket, accept: true })).error);
  const third = await call(client, 'preview', draft);
  t.mock.timers.tick(15 * 60000);
  assert.ok((await client.handle('submit', { ticket: third.ticket, accept: true })).error);
  assert.equal(requests.length, 0);
  assert.equal(fs.existsSync(file), false);
});

test('先加密落盘再提交；固定产品、请求头、目的地、白名单回执和原码更新，不重读诊断', async () => {
  let persistedBeforeSend = false;
  const fx = fixture(async (url, init) => {
    const raw = JSON.parse(String(init.body));
    if (url.endsWith('/feedback')) {
      const bytes = fs.readFileSync(file);
      const plain = fx.vault.get(bytes.toString('hex')) ?? '';
      persistedBeforeSend = !bytes.includes(Buffer.from(raw.code)) && plain.includes(raw.code) && !plain.includes('合成文字') &&
        !plain.includes('版本环境') && !plain.includes(raw.title);
    }
    return Response.json({ ...base, status: raw.result ?? 'received', issueUrl: repo + '123',
      secret: '私密信息', error: '私密错误', body: '私密正文', code: raw.code }, { status: url.endsWith('/feedback') ? 201 : 200 });
  });
  const { client, requests } = fx;
  const preview = await call(client, 'preview', { ...draft, diagnostics: { environment: true, cache: true } });
  assert.equal(requests.length, 0);
  assert.ok(preview.markdown.includes('与 Codex Studio 共用的维护者私有收件箱'));
  const result = await submit(client, preview.ticket);
  assert.ok(persistedBeforeSend);
  const { code } = result;
  assert.ok(/^FB1-[\w-]{43}$/.test(code) && Buffer.from(code.slice(4), 'base64url').length === 32);
  assert.ok(result.state === 'sent' && result.receipt.id === base.id && result.receipt.issueUrl === repo + '123');
  assert.ok(!JSON.stringify(result.receipt).includes('私密') && !JSON.stringify(result.receipt).includes(code));
  const sent = JSON.parse(String(requests[0].init.body));
  assert.deepEqual(Object.keys(sent).sort(), ['accept','body','code','kind','product','title']);
  assert.ok(sent.title === preview.title && sent.body === preview.body && sent.kind === preview.kind && sent.accept === true);
  assert.ok((await client.handle('submit', { ticket: preview.ticket, accept: true })).error);
  assert.ok((await client.handle('result', { code, accept: false, result: 'resolved' })).error);
  assert.ok((await client.handle('result', { code: codeOf(), accept: true, result: 'open' })).error);
  assert.ok((await client.handle('result', { code, accept: true, result: 'closed' })).error);
  assert.ok((await client.handle('status', { code, product: 'studio' })).error);
  const queried = await call(client, 'status', { code });
  assert.ok(queried.receipt.product === 'switch');
  for (const decision of ['resolved','open']) {
    const reply = await call(client, 'result', { code, result: decision, accept: true });
    assert.ok(reply.receipt.status === decision);
  }
  assert.deepEqual(requests.map(r => r.url), ['feedback','status','result','result'].map(name => origin + '/api/' + name));
  for (const {url,init} of requests) {
    assert.equal(init.method, 'POST');
    assert.equal(init.redirect, 'error');
    assert.equal(init.credentials, 'omit');
    assert.equal(init.cache, 'no-store');
    assert.equal(init.referrerPolicy, 'no-referrer');
    assert.ok(init.signal instanceof AbortSignal);
    assert.deepEqual(Object.fromEntries(new Headers(init.headers)), {
      accept: 'application/json', 'cache-control': 'no-cache, no-store',
      'content-type': 'application/json; charset=utf-8', 'x-studio-action': '1',
    });
    const payload = JSON.parse(String(init.body));
    assert.ok(payload.product === 'switch' && payload.code === code && !url.includes(code));
    if (url.endsWith('/status')) assert.deepEqual(Object.keys(payload).sort(), ['code','product']);
    if (url.endsWith('/result')) assert.deepEqual(Object.keys(payload).sort(), ['accept','code','product','result']);
  }
  const local = await call(fx.make(), 'receipts');
  assert.ok(local.length === 1 && local[0].id === base.id && local[0].code === code && !local[0].digest);
  assert.equal(requests.length, 4);
});

test('断线后只允许原码查询；明确未找到后再次确认原样重试，不重复建单', async () => {
  let posts = 0, lookups = 0;
  const fx = fixture(async url => {
    if (url.endsWith('/status')) {
      if (++lookups === 1) return Response.json({ ok: false, error: '不可回显' }, { status: 503 });
      return Response.json({ ok: false, error: '不可回显' }, { status: 404 });
    }
    if (++posts === 1) throw Error('不可回显');
    return Response.json(base);
  });
  const p = await call(fx.client, 'preview', draft);
  const lost = await submit(fx.client, p.ticket);
  assert.ok(lost.state === 'pending' && !lost.receipt && !lost.notice.includes('不可回显'));
  const { code } = lost;
  assert.ok((await submit(fx.client, p.ticket)).code === code);
  const resumed = fx.make();
  const retained = await call(resumed, 'receipts');
  assert.ok(retained.length === 1 && retained[0].code === code && !retained[0].id);
  const next = await call(resumed, 'preview', draft);
  assert.ok((await submit(resumed, next.ticket)).state === 'pending');
  assert.equal(fx.requests.length, 1);
  const unavailable = await resumed.handle('status', { code });
  assert.ok(unavailable.error && !unavailable.error.includes('不可回显'));
  assert.ok((await submit(resumed, next.ticket)).state === 'pending');
  assert.equal(posts, 1);
  const missing = await call(resumed, 'status', { code });
  assert.ok(missing.state === 'not_found' && missing.retryable);
  assert.equal(posts, 1);
  const delivered = await submit(resumed, next.ticket);
  assert.ok(delivered.code === code && delivered.receipt.id === base.id);
  assert.equal(posts, 2);
  assert.ok(fx.requests[0].init.body === fx.requests.at(-1)?.init.body);
  const again = await call(resumed, 'preview', draft);
  assert.ok((await submit(resumed, again.ticket)).code === code);
  assert.equal(posts, 2);
});

test('重新采样导致诊断改变时，先查原码，不把变化后的内容当作原文重试', async () => {
  const fx = fixture(async url => {
    if (url.endsWith('/feedback')) throw Error('模拟丢包');
    return Response.json({ ok: false, error: '没有记录' }, { status: 404 });
  });
  const input = { ...draft, diagnostics: { update: true } };
  const before = await fx.client.handle('preview', input, 'idle');
  assert.ok(before.data?.ticket);
  const first = await submit(fx.client, before.data.ticket);
  const next = await fx.client.handle('preview', input, 'available');
  assert.ok(next.data?.ticket);
  const fresh = next.data.ticket;
  const blocked = await submit(fx.client, fresh);
  assert.ok(blocked.state === 'pending' && blocked.code === first.code);
  assert.equal(fx.requests.length, 1);
  const missing = await call(fx.client, 'status', { code: first.code });
  assert.ok(!missing.retryable);
  assert.ok((await fx.client.handle('submit', { ticket: fresh, accept: true })).error);
  assert.equal(fx.requests.length, 2);
  const original = await fx.client.handle('preview', input, 'idle');
  assert.ok(original.data?.ticket);
  const again = await submit(fx.client, original.data.ticket);
  assert.ok(again.code === first.code && fx.requests[0].init.body === fx.requests[2].init.body);
});

test('服务已收到但回执丢失，凭原码查到后不再重投', async () => {
  const fx = fixture(async url => {
    if (url.endsWith('/feedback')) throw Error('模拟断线');
    return Response.json({ ...base, status: 'working', message: '正在排查。' });
  });
  const review = await call(fx.client, 'preview', draft);
  const first = await submit(fx.client, review.ticket);
  const { code } = first;
  const found = await call(fx.client, 'status', { code });
  assert.ok(found.receipt.id === base.id && found.receipt.status === 'working');
  assert.ok((await submit(fx.client, review.ticket)).state === 'sent');
  assert.equal(fx.requests.length, 2);
  const local = await call(fx.make(), 'receipts');
  assert.ok(local[0].id === base.id);
  assert.ok(![...fx.vault.values()].some(raw => raw.includes('正在排查')));
});

test('错误产品、跨仓库链接、异常字段、跳转、超限响应和服务错误均不能当成送达', async () => {
  const replies = [
    ...[{ product: 'studio' }, { product: undefined }, { ok: false }, { status: 'invalid' }, { updatedAt: -1 },
      { id: 'CS-abc' }, { message: '字'.repeat(501) }, { message: codeOf() },
      ...[repo + '01',repo + '0',repo + '1?ref=x',repo + '2#tag',repo + '1/',repo + '1/../2',
        'https://github.com/qazplm1208-tech/codex-studio/issues/1','https://user@github.com/qazplm1208-tech/phuket-switch/issues/3',
        'http://github.com/qazplm1208-tech/phuket-switch/issues/2'].map(issueUrl => ({ issueUrl }))].map(v => Response.json({ ...base, ...v })),
    Response.json({ ...base, junk: '非白名单'.repeat(2300) }),
    new Response('不是合法回执', { headers: { 'content-type': 'application/json' } }),
    new Response(JSON.stringify(base), { headers: { 'content-type': 'text/html' } }),
    new Response(null, { status: 307, headers: { location: 'https://example.invalid/other' } }),
    Response.json({ ok: false, error: '不可回显的服务器文字' }, { status: 429 }),
  ];
  const fx = fixture(async () => replies.shift()!);
  const total = replies.length;
  for (let i = 0; i < total; i++) {
    const preview = await call(fx.client, 'preview', { ...draft, body: draft.body + i });
    const reply = await submit(fx.client, preview.ticket);
    assert.ok(reply.state === 'pending' && !reply.receipt);
    assert.ok(!reply.notice.includes('不可回显'));
  }
  assert.equal(fx.requests.length, total);
});

test('非规范查询码、伪造确认和串号回执不能改动进度', async () => {
  let answer: object = base;
  const fx = fixture(async () => Response.json(answer));
  const code = codeOf();
  for (const invalid of ['', 'FB1-' + 'A'.repeat(43), 'FB1-' + Buffer.alloc(32, 17).toString('base64url'),
    code.slice(0,-1) + 'B', code + '=', code + '\n', code.slice(0,-1), 'CS-SyntheticExample']) {
    assert.ok((await fx.client.handle('status', { code: invalid })).error);
  }
  assert.ok((await fx.client.handle('result', { code, accept: true, result: 'open' })).error);
  assert.equal(fx.requests.length, 0);
  await call(fx.client, 'status', { code });
  assert.equal(fs.existsSync(file), false);
  answer = { ...base, id: 'CS-DifferentExample', status: 'open' };
  assert.ok((await fx.client.handle('result', { code, result: 'open', accept: true })).error);
  answer = { ...base, product: 'studio' };
  assert.ok((await fx.client.handle('status', { code })).error);
  assert.ok((await fx.client.handle('result', { code, result: 'resolved', accept: true })).error);
  assert.equal(fx.requests.length, 3);
});

test('安全存储不可用、密文损坏、写入失败时，预览仍可用，提交绝不出站', async () => {
  for (const mode of ['basic_text','unavailable','write','broken']) {
    const fx = fixture(async () => Response.json(base));
    if (mode === 'basic_text') fx.encryption.getSelectedStorageBackend = () => mode;
    if (mode === 'unavailable') fx.encryption.isAsyncEncryptionAvailable = async () => false;
    if (mode === 'write') fx.encryption.encryptStringAsync = async () => { throw Error('不可回显'); };
    if (mode === 'broken') { fs.mkdirSync(path.dirname(file)); fs.writeFileSync(file, '损坏的凭条'); }
    const preview = await call(fx.client, 'preview', draft);
    assert.ok(preview.markdown.includes('Phuket Switch'));
    const result = await fx.client.handle('submit', { ticket: preview.ticket, accept: true });
    assert.ok(result.error && !result.error.includes('不可回显'));
    assert.equal(fx.requests.length, 0);
  }
  assert.equal(fs.readFileSync(file, 'utf8'), '损坏的凭条');
});

test('并发连点只发一次，等待系统加密时撤销预览则不会出站', async () => {
  const fx = fixture(async () => Response.json(base));
  const p = await call(fx.client, 'preview', draft);
  const input = { ticket: p.ticket, accept: true };
  const first = fx.client.handle('submit', input);
  const second = await fx.client.handle('submit', input);
  assert.ok(second.error && (await first).data);
  assert.equal(fx.requests.length, 1);
  const next = await call(fx.client, 'preview', { ...draft, body: '另一个合成样本。' });
  const pending = fx.client.handle('submit', { ticket: next.ticket, accept: true });
  await fx.client.handle('discardPreview', next.ticket);
  assert.ok((await pending).error);
  assert.equal(fx.requests.length, 1);
});
