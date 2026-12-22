import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Provider, ProxyRequestLog } from '../shared/types.js';
import type { SwitchDb } from './db.js';
import { acquireRequest } from './inferenceGuard.js';
import { StreamMetrics } from './streamMetrics.js';

function fixture() {
  const db = {} as SwitchDb;
  const provider = { id: 'test', baseUrl: 'http://127.0.0.1:1', apiKey: 'fixture' } as Provider;
  const claim = (requestId: string, extra: Record<string,string> = {}, signal = new AbortController().signal) => {
    const log = { appType: 'codex', statusCode: 200, attempts: 1 } as ProxyRequestLog;
    const metrics = new StreamMetrics(performance.now());
    const headers: Record<string,string> = { 'x-client-request-id': requestId, ...extra };
    const pending = acquireRequest(db, provider, log, '/v1/responses', {model:'test', input:'同一条消息'},
      name => headers[name], 'test-session', signal);
    return { log, metrics, pending };
  };
  return claim;
}

const duplicate = { code: 'DUPLICATE_REQUEST', status: 409 };

test('下一条请求先到时只允许一个等待者，旧请求取消后只放行一次', async () => {
  const claim = fixture();
  const first = claim('one');
  const releaseFirst = await first.pending;
  const next = claim('two');
  const concurrent = claim('three');
  await assert.rejects(concurrent.pending, duplicate);
  assert.equal(concurrent.log.attempts, 0);
  first.log.statusCode = 499;
  first.metrics.observe({type:'response.output_text.delta',delta:'部分内容'});
  releaseFirst!(first.metrics, true);
  const releaseNext = await next.pending;
  assert.ok(releaseNext);
  // 旧请求迟到的清理操作不得删除新请求的登记。
  releaseFirst!(first.metrics, true);
  const other = claim('four');
  releaseNext(next.metrics);
  await assert.rejects(other.pending, duplicate);
});

test('并发副本不会因上一条正常完成而补发，已取消的等待者不会占用后续位置', async () => {
  const claim = fixture();
  const first = claim('one');
  const release = await first.pending;
  const ac = new AbortController();
  const abandoned = claim('abandoned', {}, ac.signal);
  ac.abort();
  await assert.rejects(abandoned.pending, {name:'AbortError'});
  const second = claim('two');
  first.metrics.observe({type:'response.completed', response:{status:'completed'}});
  release!(first.metrics);
  await assert.rejects(second.pending, duplicate);
  assert.equal(second.log.attempts, 0);
  const retry = claim('three');
  (await retry.pending)!(retry.metrics);
});

test('旧请求仍在执行时等待有上限，等待超时不解除旧请求保护', async t => {
  t.mock.timers.enable({apis:['setTimeout']});
  const claim = fixture();
  const first = claim('one');
  const release = await first.pending;
  const pending = claim('two');
  t.mock.timers.tick(200);
  await assert.rejects(pending.pending, duplicate);
  const next = claim('three');
  first.log.statusCode = 499;
  release!(first.metrics, true);
  (await next.pending)!(next.metrics);
});

test('收到客户端停止后，显式幂等键继续保护原操作，改用新的键可重发', async () => {
  for (const header of ['idempotency-key', 'x-idempotency-key']) {
    const claim = fixture();
    const first = claim('one', {[header]:'operation'});
    const release = await first.pending;
    first.log.statusCode = 499;
    release!(first.metrics, true);
    await assert.rejects(claim('two', {[header]:'operation'}).pending, duplicate);
    const next = claim('two', {[header]:'new-operation'});
    (await next.pending)!(next.metrics);
  }
});

test('上游结果不确定或已出现失败证据时，客户端随后关闭也不能清掉保护', async t => {
  t.mock.timers.enable({apis:['Date']});
  const claim = fixture();
  const first = claim('one');
  const release = await first.pending;
  first.log.statusCode = 499;
  first.log.retryBlocked = 'result';
  first.metrics.observe({type:'response.failed',response:{usage:{input_tokens:10}}});
  release!(first.metrics, true);
  await assert.rejects(claim('two').pending, {...duplicate,message:/30 秒/});
  t.mock.timers.tick(30_001);
  await assert.rejects(claim('one').pending, {...duplicate,message:/90 秒/});
  t.mock.timers.tick(90_000);
  const later = claim('one');
  (await later.pending)!(later.metrics);
});
