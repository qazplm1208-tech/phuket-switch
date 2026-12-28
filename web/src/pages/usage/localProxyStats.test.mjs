import assert from 'node:assert/strict';
import { test } from 'node:test';
import { allFilters, amount, cachePair, cachePercent, conversation, inScope, localBilling, summarize, totalTokens, unassigned } from './localProxyStats.ts';

function sample(id, inputTokens = 100, cachedTokens = 50, patch = {}) {
  return { id, inputTokens, cachedTokens, cacheHitRatePct: 98.99, outputTokens: 10, statusCode: 200,
    attempts: 1, outcome: 'completed', inference: true, latencyMs: 30, firstTokenMs: 6, appType: 'codex',
    model: '小模型', effectiveModel: '模型甲', providerId: '供应商甲', upstreamTransport: 'http', conversationTag: '会话甲', ...patch };
}
test('S0：读取 50 / 配对输入 1000，加权 5%，最新有效 50%，覆盖 2 / 3', () => {
  const logs = [sample('a'), sample('b', 900, 0, { cacheHitRatePct: null }), sample('c', 300, null)];
  const report = summarize(logs);
  assert.equal(report.weighted, '5%');
  assert.equal(report.latestRate, '50%');
  assert.equal(report.coverage, 2);
  assert.equal(report.successes, 3);
  assert.equal(report.input, 1300n);
  assert.deepEqual(report.trend.map(p => p.row.id), ['b', 'a']);
  assert.equal(summarize([sample('new', 10000, null), ...logs]).latest?.row.id, 'a');
});
test('仅支持成对的非负安全整数；未知、明确 0 和四舍五入各自可辨', () => {
  const missing = [sample('a', 50, null), sample('b', 0, 0), sample('c', 10, 11),
    ...[-1, 0.5, Infinity, Number.NaN, 2 ** 53, '25'].flatMap(value => [sample('d', value, 0), sample('e', 100, value)])];
  assert.ok(missing.every(l => cachePair(l) == null));
  const report = summarize(missing);
  assert.deepEqual([report.weighted, report.latestRate, report.coverage, report.trend.length], ['—', '—', 0, 0]);
  const explicit = summarize([sample('zero', 100, 0), ...missing]);
  assert.deepEqual([explicit.weighted, explicit.latestRate, explicit.coverage], ['0%', '0%', 1]);
  for (const [input, label] of [[32, '3.13%'], [20000, '0.01%'], [40000, '<0.01%'], [3, '33.33%']]) {
    assert.equal(cachePercent(1, input), label);
    assert.equal(summarize([sample('round', input, 1)]).weighted, label);
  }
  assert.equal(totalTokens(sample('x', 100, 0, { totalTokens: -5 })), 110);
  assert.equal(totalTokens(sample('x', 100, 0, { totalTokens: 120 })), 120);
});
test('失败、取消、未发出与辅助操作分开，趋势的 20 条限制不改变总比例', () => {
  const skipped = [{ outcome: 'failed' }, { outcome: 'truncated' }, { outcome: 'incomplete' },
    { error: '合成错误' }, { statusCode: 503 }, { streamInterrupted: true }, { attempts: 0 },
    { outcome: 'not_sent' }, { outcome: 'cancelled' }, { statusCode: 499 }, { inference: false },
    { fileAction: 'upload' }, { model: 'files:content' }].map((v, i) => sample(String(i), 100, 100, v));
  const report = summarize([...skipped, sample('ok', 80, 20)]);
  assert.deepEqual([report.cancelled, report.unsent, report.requests, report.successes, report.failed], [2, 2, 7, 1, 6]);
  assert.deepEqual([report.input, report.weighted, report.latestRate, report.trend.length], [80n, '25%', '25%', 1]);
  const long = summarize([...Array.from({ length: 20 }, (_, i) => sample(String(i), 100, 0)), sample('old', 100, 100)]);
  assert.deepEqual([long.trend.length, long.coverage, long.weighted, long.latestRate], [20, 21, '4.76%', '0%']);
});
test('不靠匿名共享键猜会话，模型、供应商、连接可组合筛选且不混账', () => {
  const rows = [
    sample('a', 900, 0, { nativeCache: { continuity: 'anonymous', sessionKey: 'client' } }),
    sample('b', 900, 0, { nativeCache: { diagnostic: 'anonymous' } }),
    sample('c', 100, 77, { nativeCache: { continuity: 'first', sessionKey: 'client' }, effectiveModel: '模型乙', upstreamTransport: 'websocket' }),
    sample('d', 100, null, { conversationTag: '会话乙', providerId: '供应商乙', effectiveModel: '   ' }),
  ];
  const scope = f => rows.filter(row => inScope(row, { ...allFilters, ...f }));
  assert.equal(conversation(rows[0]), '');
  assert.deepEqual(scope({ tag: '会话甲' }).map(v => v.id), ['c']);
  assert.equal(summarize(scope({ tag: unassigned })).weighted, '0%');
  assert.equal(summarize(scope({ tag: '会话甲', model: '模型乙', wire: 'websocket' })).weighted, '77%');
  assert.equal(summarize(scope({ provider: '供应商乙', model: '小模型' })).weighted, '—');
  const receipt = { eligible: ['a', 'b', 'c'], ambiguous: [], items: [] };
  assert.deepEqual(localBilling(rows, receipt).groups.map(g => g.tag), ['', '会话甲']);
});
test('实扣只合计唯一匹配，异常或缺失分项不按零计，失败和取消保留已核实金额', () => {
  const rows = [...'abcdefgh'].map(id => sample(id));
  rows[4].outcome = 'cancelled'; rows[5].outcome = 'not_sent'; rows[6].statusCode = 502;
  const bills = { eligible: [...'abcdefgh'], ambiguous: ['c'], partial: true, items: [
    { logId: 'a', actualCost: 0.1, cacheReadCost: 0.02, cacheWriteCost: 0.01 },
    { logId: 'b', actualCost: 0.2, cacheReadCost: 0.2, cacheWriteCost: 0.1 },
    { logId: 'c', actualCost: 90 }, { logId: 'd', actualCost: 2 }, { logId: 'd', actualCost: 3 },
    { logId: 'e', actualCost: 0 }, { logId: 'f', actualCost: 80 }, { logId: 'g', actualCost: 0.000000005 },
    { logId: 'h', actualCost: -0.000000001 }, { logId: 'other', actualCost: 80 },
  ] };
  const all = localBilling([...rows, rows[0]], bills);
  assert.deepEqual([all.matched, all.pending, all.ambiguous, all.other], [4, 3, 2, 2]);
  assert.deepEqual([all.actual, all.read, all.write, all.otherCost].map(amount), ['0.30000001', '—', '—', '0.00000001']);
  assert.equal(all.charges.get('d'), 'ambiguous');
  assert.ok(!all.charges.has('f'));
  const scoped = localBilling([rows[0]], bills);
  assert.deepEqual([scoped.actual, scoped.read, scoped.write].map(amount), ['0.10', '0.02', '0.01']);
  assert.equal(amount(localBilling([rows[4]], bills).actual), '0.00');
  assert.equal(amount(localBilling([], bills).actual), '—');
});
