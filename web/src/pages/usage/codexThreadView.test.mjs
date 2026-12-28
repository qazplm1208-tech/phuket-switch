import assert from 'node:assert/strict';
import { test } from 'node:test';
import { checkedRoute, rowBlocked, threadIdentity, threadSearch, threadTitle } from './codexThreadView.ts';

const id = '1234abcd-1234-5678-9abc-000000000001';
const item = { title: '同名对话', shortId: id.slice(0, 8), ticket: 'qa-a', updatedAt: 1711111111, busy: false };
const page = { target: 'openai', items: [item], next: null };

test('深链仅提交完整编号，标题按字符计数，不把短编号和无效链接当标题发送', () => {
  assert.deepEqual(threadSearch('  CODEX://threads/' + id.toUpperCase() + '/?from=test#section  '), { query: id });
  assert.deepEqual(threadSearch(id), { query: id });
  assert.deepEqual(threadSearch('  测试标题  '), { query: '测试标题' });
  assert.deepEqual(threadSearch('🌙'.repeat(100)), { query: '🌙'.repeat(100) });
  for (const raw of ['测'.repeat(101), '1234abcd', 'codex://threads/不完整', 'https://example.invalid',
    'codex://other/123', '00000000-0000-0000-0000-000000000000']) {
    assert.ok(threadSearch(raw).error);
    assert.equal(threadSearch(raw).query, '');
  }
});

test('目标方向依据返回值，深链错配、多条或未知目标均不可直接接续', () => {
  assert.match(checkedRoute(page, id), /目标：官方订阅/);
  assert.match(checkedRoute({ ...page, target: 'custom' }, ''), /目标：当前 API 供应商/);
  assert.match(checkedRoute({ ...page, items: [] }, id), /目标：官方订阅/);
  assert.throws(() => checkedRoute({ ...page, target: 'other' }, ''), /目标线路/);
  assert.throws(() => checkedRoute({ ...page, next: '下一页' }, id), /唯一匹配/);
  assert.throws(() => checkedRoute({ ...page, items: [item, item] }, id), /唯一匹配/);
  assert.throws(() => checkedRoute(page, id.replace('1234abcd', 'ffffffff')), /唯一匹配/);
});

test('同名对话保留各自行标识，无法区分、进行中的行不展示操作', () => {
  const other = { ...item, ticket: 'qa-b', shortId: 'ccccdddd' };
  assert.equal(rowBlocked(other, [item, other]), '');
  assert.match(threadIdentity(other), /短 ID ccccdddd/);
  assert.match(rowBlocked({ ...other, busy: true }, [item, other]), /正在进行/);
  const same = { ...item, ticket: 'qa-c' };
  assert.match(rowBlocked(same, [item, same]), /完整对话链接/);
  assert.equal(threadTitle({ ...item, title: '' }), '未命名对话');
  assert.equal(threadTitle({ ...item, title: '未命名对话 · ' + item.shortId }), '未命名对话');
  assert.ok(threadTitle({ ...item, title: '同名'.repeat(34) + '核对结尾' }).endsWith('核对结尾'));
});
