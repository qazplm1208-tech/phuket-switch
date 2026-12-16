import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type TestContext } from 'node:test';
import type { StartupNetworkCheckResult, StartupNetworkProbeOutcome } from '../shared/types.js';
import { createManagementApp, createRuntime } from './app.js';
import { flushDnsCache, type StartupNetworkCheckOptions } from './startupNetworkCheck.js';

function outcome(latencyMs: number | null): StartupNetworkProbeOutcome {
  const ok = latencyMs !== null;
  return { ok, configured: true, latencyMs, statusCode: ok ? 200 : null, error: ok ? null : 'offline', testedAt: new Date().toISOString() };
}

function fixture(context: TestContext, options: StartupNetworkCheckOptions = {}) {
  const home = process.env.PHUKET_SWITCH_HOME, root = mkdtempSync(join(tmpdir(), 'phuket-startup-'));
  process.env.PHUKET_SWITCH_HOME = root;
  const runtime = createRuntime({ startupNetworkCheck: {
    probeDirect: async () => outcome(40), probeProxy: async () => outcome(200),
    flushDns: async () => { throw new Error('unexpected flush'); }, ...options,
  } });
  context.after(async () => {
    try { await runtime.close(); } finally {
      if (home === undefined) delete process.env.PHUKET_SWITCH_HOME; else process.env.PHUKET_SWITCH_HOME = home;
      rmSync(root, { recursive: true, force: true, maxRetries: 3 });
    }
  });
  return runtime;
}

for (const [description, direct, proxy, enabled, kind, suggested] of [
  ['direct faster', 40, 200, false, 'use_direct', true],
  ['proxy faster', 250, 40, true, 'use_proxy', false],
  ['small proxy advantage', 100, 80, true, 'keep_direct', true],
  ['proxy unavailable', 50, null, false, 'use_direct', true],
  ['direct unavailable', null, 100, true, 'use_proxy', false],
  ['proxy already selected', null, 100, false, 'keep_proxy', false],
] as const) {
  test(`startup check: ${description}`, async context => {
    const { db, startupNetworkCheck } = fixture(context, {
      probeDirect: async () => outcome(direct), probeProxy: async () => outcome(proxy),
    });
    db.setState('directBypass', { ...db.state('directBypass'), enabled });
    const result = await startupNetworkCheck.run();
    assert.equal(result.status, 'completed');
    assert.equal(result.recommendation?.kind, kind);
    assert.equal(result.recommendation?.suggestedDirectBypassEnabled, suggested);
    assert.equal(result.recommendation?.needsAttention, suggested !== enabled);
    assert.equal(result.dnsFlush, null);
    assert.equal(db.state('directBypass').enabled, enabled);
  });
}

test('healthy direct connection with no proxy stays silent', async context => {
  const { startupNetworkCheck } = fixture(context, { probeProxy: async () => ({ ...outcome(null), configured: false }) });
  const result = await startupNetworkCheck.run();
  assert.equal(result.recommendation?.kind, 'keep_direct');
  assert.equal(result.recommendation?.needsAttention, false);
  assert.equal(result.recommendation?.suggestedDirectBypassEnabled, null);
  assert.equal(result.dnsFlush, null);
});

for (const recovered of [true, false]) {
  test(`both paths fail, flush DNS once and ${recovered ? 'recover' : 'remain offline'}`, async context => {
    let flushes = 0, directCalls = 0, proxyCalls = 0;
    const { startupNetworkCheck } = fixture(context, {
      probeDirect: async () => { directCalls++; return outcome(flushes && recovered ? 45 : null); },
      probeProxy: async () => { proxyCalls++; return outcome(null); },
      flushDns: async () => {
        flushes++;
        return { attempted: true, succeeded: true, command: 'fixture', flushedAt: new Date().toISOString(), error: null };
      },
    });
    const result = await startupNetworkCheck.run();
    assert.deepEqual([flushes, directCalls, proxyCalls], [1, 2, 2]);
    assert.equal(result.initialDirect?.ok, false);
    assert.equal(result.initialProxy?.ok, false);
    assert.equal(result.dnsFlush?.succeeded, true);
    assert.equal(result.recheckedAfterFlush, true);
    assert.equal(result.direct?.ok, recovered);
    assert.equal(result.recommendation?.kind, recovered ? 'recovered_after_dns_flush' : 'all_failed');
    assert.equal(result.recommendation?.suggestedDirectBypassEnabled, recovered ? true : null);
    assert.equal(result.recommendation?.needsAttention, true);
  });
}

test('runOnStartup shares pending work and does not rerun after completion', async context => {
  let calls = 0;
  const { startupNetworkCheck } = fixture(context, { probeDirect: async () => { calls++; return outcome(10); } });
  const first = startupNetworkCheck.runOnStartup();
  assert.equal(startupNetworkCheck.getResult().status, 'running');
  assert.equal(startupNetworkCheck.runOnStartup(), first);
  const result = await first;
  assert.deepEqual(await startupNetworkCheck.runOnStartup(), result);
  assert.equal(calls, 1);
  await startupNetworkCheck.run();
  assert.equal(calls, 2);
});

test('close aborts both in-flight probes without starting DNS recovery', async context => {
  let aborted = 0;
  const probe: NonNullable<StartupNetworkCheckOptions['probeDirect']> = async (_url, signal) => new Promise((_resolve, reject) => {
    signal.addEventListener('abort', () => { aborted++; reject(signal.reason); }, { once: true });
  });
  const { startupNetworkCheck } = fixture(context, { probeDirect: probe, probeProxy: probe });
  const pending = startupNetworkCheck.run();
  startupNetworkCheck.close();
  const result = await pending;
  assert.equal(aborted, 2);
  assert.equal(result.dnsFlush, null);
  assert.equal(result.recommendation, null);
});

test('DNS flush uses platform commands, Linux fallback, and handles unsupported platforms', async () => {
  const signal = new AbortController().signal;
  for (const [platform, expected] of [
    ['win32', ['ipconfig.exe /flushdns']],
    ['darwin', ['dscacheutil -flushcache', 'killall -HUP mDNSResponder']],
    ['linux', ['resolvectl flush-caches', 'systemd-resolve --flush-caches']],
    ['freebsd', []],
  ] as const) {
    const commands: string[] = [];
    const result = await flushDnsCache(platform, signal, async (file, args, options) => {
      assert.equal(options.windowsHide, true);
      assert.equal(options.signal, signal);
      commands.push([file, ...args].join(' '));
      if (file === 'resolvectl') throw new Error('not installed');
    });
    assert.deepEqual(commands, expected);
    assert.equal(result.succeeded, !!expected.length);
    assert.equal(result.attempted, !!expected.length);
  }
  const denied = await flushDnsCache('win32', signal, async () => { throw new Error('denied'); });
  assert.equal(denied.attempted, true);
  assert.equal(denied.succeeded, false);
  assert.ok(denied.error);
});

test('GET reads cached startup result; POST validates and runs the requested target', async context => {
  const targets: string[] = [];
  const runtime = fixture(context, { probeDirect: async url => { targets.push(url.href); return outcome(20); } });
  const server = createServer(createManagementApp(undefined, runtime));
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  context.after(() => new Promise<void>(resolve => server.close(() => resolve())));
  const address = server.address();
  assert.ok(address && typeof address === 'object');
  const endpoint = `http://127.0.0.1:${address.port}/api/network/startup-check`;
  const read = async () => (await fetch(endpoint)).json() as Promise<StartupNetworkCheckResult>;
  const post = (body: object) => fetch(endpoint, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
  assert.equal((await read()).status, 'idle');
  for (const url of ['http://127.0.0.1/', 'file:///tmp', 'https://user:pass@example.com/']) assert.equal((await post({ url })).status, 400);
  assert.deepEqual(targets, []);
  const url = 'https://example.com/check';
  const response = await post({ url });
  assert.equal(response.status, 200);
  const result = await response.json() as StartupNetworkCheckResult;
  assert.equal(result.status, 'completed');
  assert.equal(result.targetUrl, url);
  assert.deepEqual(await read(), result);
  assert.deepEqual(targets, [url]);
  assert.equal((await post({})).status, 200);
  assert.equal(targets.length, 2);
});
