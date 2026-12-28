import assert from 'node:assert/strict';
import { test } from 'node:test';
import { ThreadActivity } from './threadActivity.ts';

const tick = () => new Promise(resolve => setImmediate(resolve));
const owner = 'synthetic-a:official';
const noop = () => {};

test('切走后拒绝同任务连击，原页面回调释放，完成状态不含原始回包', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const activity = new ThreadActivity();
  const gate = Promise.withResolvers();
  let calls = 0, renders = 0;
  const submit = () => activity.run(owner, 'fork', () => { calls++; return gate.promise; }, () => renders++, () => renders++);
  assert.equal(submit(), true);
  activity.detach();
  activity.reconcile(owner);
  for (let i = 0; i < 3; i++) assert.equal(submit(), false);
  assert.equal(calls, 1);
  gate.resolve({ id: '合成分支编号', existing: false, warning: '旧分支已不含所选末轮。合成私文。本地索引未保存。' });
  await tick();
  assert.equal(renders, 0);
  const done = activity.snapshot();
  assert.equal(done.pending, false);
  assert.equal(activity.noticeFor('synthetic-b:official'), '');
  assert.equal(activity.noticeFor(owner), done.notice);
  assert.match(done.notice, /另建分支.*旧分支保留不变.*本地索引未保存/);
  assert.doesNotMatch(JSON.stringify(done), /synthetic-a|合成|下方链接/);
  t.mock.timers.tick(119_999);
  assert.ok(activity.snapshot().notice);
  t.mock.timers.tick(1);
  assert.equal(activity.snapshot().notice, '');
  assert.equal(calls, 1);
});

test('账号或配置失效时丢弃回执，待原操作真正结束后才能再次提交', async () => {
  for (const change of [a => a.reconcile('synthetic-b:official'), a => a.reconcile('synthetic-a:api'), a => a.invalidate()]) {
    const a = new ThreadActivity(), gate = Promise.withResolvers();
    let delivered = false;
    a.run(owner, 'fork', () => gate.promise, () => { delivered = true; }, noop);
    change(a);
    a.reconcile(owner);
    assert.equal(a.run(owner, 'fork', () => Promise.resolve({}), noop, noop), false);
    gate.resolve({ id: '合成分支编号', existing: true, warning: '' });
    await tick();
    assert.equal(a.snapshot().pending || delivered, false);
    assert.equal(a.snapshot().notice, '');
    assert.ok(a.run(owner, 'fork', async () => ({ id: '合成新编号', existing: true, warning: '' }), noop, noop));
    await tick();
    assert.match(a.snapshot().notice, /已找到原先/);
    change(a);
    assert.equal(a.snapshot().notice, '');
  }
});

test('失败和结果未确认分开提示；不自动补交，不保留异常原文', async () => {
  const a = new ThreadActivity();
  let calls = 0;
  for (const [text, expected] of [
    ['读取失败', /接续失败/],
    ['创建结果未确认', /不要立即重复创建/],
    ['旧分支仍在运行', /等待结束/],
    ['无法核实旧分支的来源', /未另建分支/],
  ]) {
    a.run(owner, 'fork', async () => { calls++; throw new Error(text + '：合成私文'); }, noop, noop);
    a.detach();
    await tick();
    assert.match(a.snapshot().notice, expected);
    assert.doesNotMatch(a.snapshot().notice, /合成私文/);
  }
  assert.equal(calls, 4);
  a.invalidate();
});

test('离页后即使标题或文字请求才完成，也不重新显示或留存明文', async () => {
  const a = new ThreadActivity();
  for (const kind of ['list', 'text']) {
    let shows = 0;
    a.run(owner, kind, async () => ({ title: '合成标题', ticket: '合成票据', text: '合成原文' }), () => shows++, noop);
    a.detach();
    await tick();
    assert.equal(shows, 0);
    assert.deepEqual(a.snapshot(), { pending: false, notice: '', revision: 0 });
  }
});

test('处理中提示区分列表、文字和接续；换号时保留不带对象的锁', async () => {
  for (const [kind, label] of [['list', '读取对话列表'], ['text', '仅文字预览'], ['fork', '接续旧对话']]) {
    const activity = new ThreadActivity(), gate = Promise.withResolvers();
    activity.run(owner, kind, () => gate.promise, noop, noop);
    activity.detach();
    activity.reconcile('synthetic-b:official');
    assert.equal(activity.pendingHint(), label + '：正在处理中，请稍候。无需重新提交。');
    assert.ok(activity.snapshot().pending);
    gate.resolve({ id: '合成分支编号', title: '合成标题', text: '合成正文' });
    await tick();
    assert.equal(activity.pendingHint(), '');
    assert.equal(activity.snapshot().notice, '');
  }
});
