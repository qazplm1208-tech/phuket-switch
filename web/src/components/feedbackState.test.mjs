import assert from 'node:assert/strict';
import { test } from 'node:test';
import { canRetryDelivery, checkedTracking, safeFeedbackMessage, trackingHint, verifiedReceipt, writingHint } from './feedbackState.ts';

const synthetic = mark => 'FB1-' + mark.repeat(42) + 'A';
const code = synthetic('A');
const id = 'CS-' + 'x'.repeat(16);
const receipt = { ok: true, product: 'switch', id, status: 'received', message: '仅合成进度', updatedAt: 1 };
const sent = { code, state: 'sent', receipt };

test('查询和更新重新核实前不恢复旧回执；保留原码但不允许凭码直接更新', () => {
  const valid = checkedTracking(sent, code);
  assert.equal(verifiedReceipt(valid)?.status, 'received');
  for (const stale of ['status', 'result']) {
    const track = { code, stale };
    assert.equal(verifiedReceipt(track), undefined);
    assert.match(trackingHint(stale), /手动查询/);
    assert.match(writingHint(sent, track), /手动查询/);
    assert.equal(canRetryDelivery(sent, track), false);
  }
  assert.equal(verifiedReceipt(checkedTracking({ state: 'sent', code }, code)), undefined);
});

test('错误产品、错码、与本人选择不符的处理结果不产生可操作详情', () => {
  assert.throws(() => checkedTracking(sent, synthetic('B')), /不符/);
  assert.throws(() => checkedTracking({ ...sent, receipt: { ...receipt, product: 'studio' } }, code), /不符/);
  assert.throws(() => checkedTracking(sent, code, { id, result: 'resolved' }), /不符/);
  const resolved = { ...sent, receipt: { ...receipt, status: 'resolved' } };
  assert.throws(() => checkedTracking(resolved, code, { id: '其他记录', result: 'resolved' }), /不符/);
  assert.equal(verifiedReceipt(checkedTracking(resolved, code, { id, result: 'resolved' }))?.status, 'resolved');
  assert.ok(!safeFeedbackMessage('错误：' + code).includes(code));
});

test('只有刚核对的同码未找到且允许重试时才显示重试；待确认状态不冒充已读或未发送', () => {
  const missing = { code, state: 'not_found', retryable: true };
  const track = checkedTracking(missing, code);
  assert.equal(canRetryDelivery(missing, track), true);
  assert.equal(canRetryDelivery(missing, { code }), false);
  assert.equal(canRetryDelivery({ ...missing, code: synthetic('B') }, track), false);
  assert.equal(canRetryDelivery(missing, checkedTracking({ ...missing, retryable: false }, code)), false);
  const pending = { state: 'pending', code };
  const text = writingHint(pending, { code, stale: 'status' });
  assert.match(text, /尚未确认送达/);
  assert.doesNotMatch(text, /已收到|未发送/);
  assert.equal(canRetryDelivery(pending, track), false);
});
