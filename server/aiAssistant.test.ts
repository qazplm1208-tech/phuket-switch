import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import type { StartupNetworkProbeOutcome } from '../shared/types.js';
import { createManagementApp, createRuntime } from './app.js';
import { cliPaths } from './configFiles.js';
import { SwitchDb } from './db.js';
import { parseToml } from './surgicalToml.js';

function withIsolatedEnv<T>(fn: (dirs: { home: string; data: string }) => Promise<T>): Promise<T> {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-assistant-'));
  const home = path.join(root, 'home'), data = path.join(root, 'data');
  fs.mkdirSync(home, { recursive: true }); fs.mkdirSync(data, { recursive: true });
  const prevHome = process.env.PHUKET_SWITCH_USER_HOME, prevData = process.env.PHUKET_SWITCH_HOME;
  process.env.PHUKET_SWITCH_USER_HOME = home; process.env.PHUKET_SWITCH_HOME = data;
  return fn({ home, data }).finally(() => {
    if (prevHome === undefined) delete process.env.PHUKET_SWITCH_USER_HOME; else process.env.PHUKET_SWITCH_USER_HOME = prevHome;
    if (prevData === undefined) delete process.env.PHUKET_SWITCH_HOME; else process.env.PHUKET_SWITCH_HOME = prevData;
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 3 });
  });
}

function okProbe(latencyMs = 42, proxyUrl?: string): StartupNetworkProbeOutcome {
  return {
    ok: true,
    configured: true,
    statusCode: 200,
    latencyMs,
    ...(proxyUrl ? { proxyUrl } : { mode: 'skip-proxy' as const }),
    error: null,
    testedAt: new Date().toISOString(),
  };
}

function failProbe(error = '连接超时', proxyUrl?: string): StartupNetworkProbeOutcome {
  return {
    ok: false,
    configured: true,
    statusCode: null,
    latencyMs: 8000,
    ...(proxyUrl ? { proxyUrl } : { mode: 'skip-proxy' as const }),
    error,
    testedAt: new Date().toISOString(),
  };
}

test('assistant defaults to DeepSeek-1017, executes plain-language tool loop, preserves reasoning_content, and scrubs secrets', async () => {
  await withIsolatedEnv(async () => {
    const db = new SwitchDb();
    const seenBodies: any[] = [];
    let callIdx = 0;

    const mockFetch: typeof fetch = async (input, init) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      assert.match(url, /\/v1\/chat\/completions$/);
      const body = JSON.parse(String(init?.body ?? '{}'));
      seenBodies.push(body);
      callIdx++;

      if (callIdx === 1) {
        return Response.json({
          choices: [{
            message: {
              role: 'assistant',
              content: '',
              reasoning_content: '先查看当前工作台状态，再调整 Codex 上下文和网络直连。',
              tool_calls: [{ id: 'tc_1', type: 'function', function: { name: 'inspect_workspace_state', arguments: '{}' } }],
            },
          }],
          usage: { prompt_tokens: 120, completion_tokens: 25 },
        });
      }
      if (callIdx === 2) {
        return Response.json({
          choices: [{
            message: {
              role: 'assistant',
              content: '',
              reasoning_content: '已拿到当前状态，现在修改 Codex 上下文并开启跳过代理直连。',
              tool_calls: [
                {
                  id: 'tc_2',
                  type: 'function',
                  function: {
                    name: 'configure_codex_options',
                    arguments: JSON.stringify({ codexContextWindow: 500000, codexAutoCompactTokenLimit: 450000, applyToCodex: true }),
                  },
                },
                {
                  id: 'tc_3',
                  type: 'function',
                  function: {
                    name: 'configure_direct_bypass',
                    arguments: JSON.stringify({ enabled: true, mode: 'skip-proxy' }),
                  },
                },
              ],
            },
          }],
          usage: { prompt_tokens: 240, completion_tokens: 40 },
        });
      }
      // Deliberately echo a secret in model text to prove scrubbing removes it.
      return Response.json({
        choices: [{
          message: {
            role: 'assistant',
            content: '已帮你把 Codex 上下文设为 500K、自动压缩 450K，并开启了网络直连。测试脱敏：sk-deepseek-super-secret-key-9999',
          },
        }],
        usage: { prompt_tokens: 310, completion_tokens: 30 },
      });
    };

    const runtime = createRuntime({
      db,
      fetch: mockFetch,
      directBypass: { systemRoute: true },
      startupNetworkCheck: {
        probeDirect: async () => okProbe(35),
        probeProxy: async () => failProbe('代理拒绝连接', 'http://127.0.0.1:7890'),
      },
    });
    const app = createManagementApp(undefined, runtime);
    const server = await new Promise<import('node:http').Server>(resolve => {
      const s = app.listen(0, '127.0.0.1', () => resolve(s));
    });
    const port = (server.address() as import('node:net').AddressInfo).port;
    const callApi = async (route: string, method = 'GET', body?: unknown): Promise<{ status: number; json: any }> => {
      const res = await fetch(`http://127.0.0.1:${port}/api/${route}`, {
        method,
        headers: body !== undefined ? { 'Content-Type': 'application/json' } : {},
        body: body !== undefined ? JSON.stringify(body) : undefined,
      });
      return { status: res.status, json: res.status === 204 ? null : await res.json() };
    };

    try {
      // Seed Codex provider + Deepseek-1017 local provider
      const codexRes = await callApi('providers', 'POST', {
        name: 'Pro 500',
        appType: 'codex',
        protocol: 'openai-responses',
        baseUrl: 'https://ai.pukitcore.com/v1',
        apiKey: 'sk-codex-secret-1234567890',
        model: 'gpt-6.3-astra',
        availableModels: ['gpt-6.3-astra'],
      });
      assert.equal(codexRes.status, 201);
      await callApi(`providers/${codexRes.json.id}/activate`, 'POST', { applyToSystem: true });

      const dsRes = await callApi('providers', 'POST', {
        name: 'Deepseek-1017',
        appType: 'deepseek-harness',
        protocol: 'openai-responses',
        baseUrl: 'https://ai.pukitcore.com/v1',
        apiKey: 'sk-deepseek-super-secret-key-9999',
        phuketGroupId: 127,
        phuketGroupName: 'Deepseek-1017',
        phuketPlatform: 'deepseek',
        model: 'deepseek-v4.1-flash',
        availableModels: ['deepseek-v4.1-flash'],
      });
      assert.equal(dsRes.status, 201);

      // Default status automatically binds to Deepseek-1017 without exposing raw key
      const st = await callApi('assistant/status');
      assert.equal(st.status, 200);
      assert.equal(st.json.config.source, 'auto-deepseek');
      assert.equal(st.json.resolved.ready, true);
      assert.equal(st.json.resolved.model, 'deepseek-v4.1-flash');
      assert.equal(st.json.resolved.wireApi, 'openai-completions');
      assert.ok(!JSON.stringify(st.json).includes('sk-deepseek-super-secret-key-9999'));

      // Run plain-language auto-config chat
      const plan = await callApi('assistant/chat', 'POST', {
        messages: [{ role: 'user', content: '把 Codex 上下文设为 500K，自动压缩 450K，顺便把网络直连打开' }],
        mode: 'configure',
      });
      assert.equal(plan.status,200);
      assert.equal(plan.json.changed,false);
      assert.match(plan.json.approval.preview,/500000/);
      assert.ok(!JSON.stringify(plan.json).includes('sk-deepseek-super-secret-key-9999'));
      assert.equal(db.state('directBypass').enabled, false);
      const decision={id:plan.json.approval.id,approved:true};
      const chat = await callApi('assistant/decision','POST',decision);
      assert.equal((await callApi('assistant/decision','POST',decision)).status,409);
      assert.equal(chat.status, 200);
      assert.equal(chat.json.changed, true);
      assert.equal(chat.json.rescueSuggested, false);
      assert.equal(chat.json.steps.length, 3);
      assert.ok(chat.json.steps.every((s: any) => s.ok));
      assert.ok(!chat.json.reply.includes('sk-deepseek-super-secret-key-9999'));
      assert.match(chat.json.reply, /\[已隐藏\]/);
      assert.equal(chat.json.usage.inputTokens, 670);
      assert.equal(chat.json.usage.outputTokens, 95);

      // Verify reasoning_content was preserved in round 2 assistant turn for DeepSeek thinking compatibility
      const round2AssistantMsg = seenBodies[1].messages.find((m: any) => m.role === 'assistant');
      assert.equal(round2AssistantMsg.reasoning_content, '先查看当前工作台状态，再调整 Codex 上下文和网络直连。');

      // Verify actual disk config + DB state mutated cleanly
      const toml = parseToml(fs.readFileSync(cliPaths().codex, 'utf8'));
      assert.equal(toml.model_context_window, 500000);
      assert.equal(toml.model_auto_compact_token_limit, 450000);
      assert.equal(db.state('directBypass').enabled, true);
      assert.equal(db.state('directBypass').mode, 'skip-proxy');
    } finally {
      server.close();
      await runtime.close();
    }
  });
});

test('assistant supports switching models (OpenAI Responses SSE & Anthropic) and degrades gracefully on 403 balance error', async () => {
  await withIsolatedEnv(async () => {
    const db = new SwitchDb();
    let mode: 'responses' | 'anthropic' | 'balance403' = 'responses';
    let responsesTurn = 0;
    let anthTurn = 0;

    const mockFetch: typeof fetch = async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
      if (mode === 'balance403') {
        return Response.json({ error: { message: 'Insufficient user balance. Please top up.' } }, { status: 403 });
      }
      if (mode === 'responses') {
        assert.match(url, /\/v1\/responses$/);
        responsesTurn++;
        if (responsesTurn === 1) {
          const sse = [
            'event: response.completed',
            `data: ${JSON.stringify({
              type: 'response.completed',
              response: {
                output: [{ type: 'function_call', call_id: 'call_r1', name: 'configure_proxy', arguments: JSON.stringify({ autoRetryCount: 3 }) }],
                usage: { input_tokens: 50, output_tokens: 15 },
              },
            })}`,
            '',
            '',
          ].join('\n');
          return new Response(sse, { status: 200, headers: { 'content-type': 'text/event-stream' } });
        }
        return Response.json({
          output: [{ type: 'message', content: [{ type: 'output_text', text: '已将代理自动重试次数调高到 3 次。' }] }],
          usage: { input_tokens: 80, output_tokens: 20 },
        });
      }
      assert.match(url, /\/v1\/messages$/);
      anthTurn++;
      if (anthTurn === 1) {
        return Response.json({
          content: [{ type: 'tool_use', id: 'toolu_1', name: 'list_providers', input: {} }],
          usage: { input_tokens: 60, output_tokens: 12 },
        });
      }
      return Response.json({
        content: [{ type: 'text', text: '已检查所有供应商，一切正常。' }],
        usage: { input_tokens: 90, output_tokens: 18 },
      });
    };

    const runtime = createRuntime({ db, fetch: mockFetch, directBypass: { systemRoute: true } });
    const app = createManagementApp(undefined, runtime);
    const server = await new Promise<import('node:http').Server>(resolve => {
      const s = app.listen(0, '127.0.0.1', () => resolve(s));
    });
    const port = (server.address() as import('node:net').AddressInfo).port;
    const callApi = async (route: string, method = 'GET', body?: unknown): Promise<{ status: number; json: any }> => {
      const res = await fetch(`http://127.0.0.1:${port}/api/${route}`, {
        method,
        headers: body !== undefined ? { 'Content-Type': 'application/json' } : {},
        body: body !== undefined ? JSON.stringify(body) : undefined,
      });
      return { status: res.status, json: res.status === 204 ? null : await res.json() };
    };

    try {
      const gpt = await callApi('providers', 'POST', {
        name: 'GPT Astra', appType: 'codex', protocol: 'openai-responses',
        baseUrl: 'https://ai.pukitcore.com/v1', apiKey: 'sk-gpt-fixture-key-1234',
        model: 'gpt-6.3-astra', availableModels: ['gpt-6.3-astra'],
      });
      const claude = await callApi('providers', 'POST', {
        name: 'Claude Max', appType: 'claude', protocol: 'anthropic-messages',
        baseUrl: 'https://ai.pukitcore.com', apiKey: 'sk-claude-fixture-key-5678',
        model: 'claude-sonnet-5-5', availableModels: ['claude-sonnet-5-5'],
      });

      // Switch to GPT provider (auto-detects openai-responses)
      const cfgGpt = await callApi('assistant/config', 'PUT', {
        source: 'provider', providerId: gpt.json.id, model: 'gpt-6.3-astra',
      });
      assert.equal(cfgGpt.status, 200);
      assert.equal(cfgGpt.json.resolved.wireApi, 'openai-responses');

      const pending = await callApi('assistant/chat','POST',{messages:[{role:'user',content:'修改代理设置'}]});
      const before = db.state('proxySettings');
      const cancelled = await callApi('assistant/decision','POST',{id:pending.json.approval.id, approved:false});
      assert.equal(cancelled.json.changed,false);
      assert.deepEqual(db.state('proxySettings'),before);
      assert.equal((await callApi('assistant/decision','POST',{id:pending.json.approval.id,approved:true})).status,409);
      responsesTurn = 0;
      const plan = await callApi('assistant/chat', 'POST', {
        messages: [{ role: 'user', content: '把代理自动重试改成 3 次' }],
      });
      assert.equal(plan.json.changed,false);
      const r1 = await callApi('assistant/decision','POST',{id:plan.json.approval.id,approved:true});
      assert.equal(r1.status, 200);
      assert.equal(r1.json.changed, true);
      assert.equal(db.state('proxySettings').autoRetryCount, 3);

      // Switch to Claude provider (auto-detects anthropic-messages)
      mode = 'anthropic';
      const cfgClaude = await callApi('assistant/config', 'PUT', {
        source: 'provider', providerId: claude.json.id,
      });
      assert.equal(cfgClaude.status, 200);
      assert.equal(cfgClaude.json.resolved.wireApi, 'anthropic-messages');

      const r2 = await callApi('assistant/chat', 'POST', {
        messages: [{ role: 'user', content: '帮我列出供应商' }],
      });
      assert.equal(r2.status, 200);
      assert.equal(r2.json.steps[0].tool, 'list_providers');
      assert.match(r2.json.reply, /一切正常/);

      // Simulate 403 insufficient balance -> graceful response suggesting offline rescue
      mode = 'balance403';
      const r3 = await callApi('assistant/chat', 'POST', {
        messages: [{ role: 'user', content: '帮我修一下网络' }],
      });
      assert.equal(r3.status, 200);
      assert.equal(r3.json.rescueSuggested, true);
      assert.equal(r3.json.errorCode, 'INSUFFICIENT_BALANCE');
      assert.match(r3.json.reply, /余额|离线救急工具箱/);
    } finally {
      server.close();
      await runtime.close();
    }
  });
});

test('offline emergency rescue works with zero LLM dependency: diagnose, restart proxy, disable takeover, flip direct bypass, restore backup', async () => {
  await withIsolatedEnv(async () => {
    const db = new SwitchDb();
    const runtime = createRuntime({
      db,
      directBypass: { systemRoute: true },
      startupNetworkCheck: {
        probeDirect: async () => okProbe(28),
        probeProxy: async () => failProbe('ECONNREFUSED', 'http://127.0.0.1:7890'),
      },
    });
    const app = createManagementApp(undefined, runtime);
    const server = await new Promise<import('node:http').Server>(resolve => {
      const s = app.listen(0, '127.0.0.1', () => resolve(s));
    });
    const port = (server.address() as import('node:net').AddressInfo).port;
    const callApi = async (route: string, method = 'GET', body?: unknown): Promise<{ status: number; json: any }> => {
      const res = await fetch(`http://127.0.0.1:${port}/api/${route}`, {
        method,
        headers: body !== undefined ? { 'Content-Type': 'application/json' } : {},
        body: body !== undefined ? JSON.stringify(body) : undefined,
      });
      return { status: res.status, json: res.status === 204 ? null : await res.json() };
    };

    try {
      // Seed Codex provider, enable takeover, then stop proxy to simulate broken takeover + log 504 error
      const created = await callApi('providers', 'POST', {
        name: 'Codex Rescue', appType: 'codex', protocol: 'openai-responses',
        baseUrl: 'https://ai.pukitcore.com/v1', apiKey: 'sk-rescue-fixture-0001',
        model: 'gpt-6.3-astra', availableModels: ['gpt-6.3-astra'],
      });
      await callApi(`providers/${created.json.id}/activate`, 'POST', { applyToSystem: true });
      // Pick ephemeral free port for proxy test
      const currentSettings = db.state('proxySettings');
      db.setState('proxySettings', { ...currentSettings, port: 0 });
      await callApi('proxy/takeover', 'POST', { appType: 'codex', enable: true });
      await callApi('proxy/stop', 'POST');
      db.addLog({
        id: 'log-504',
        createdAt: new Date().toISOString(),
        appType: 'codex',
        protocol: 'openai-responses',
        providerId: created.json.id,
        providerName: 'Codex Rescue',
        model: 'gpt-6.3-astra',
        effectiveModel: 'gpt-6.3-astra',
        statusCode: 504,
        latencyMs: 30000,
        failoverCount: 0,
        error: 'Gateway Timeout',
      });

      // 1. Diagnose all (offline, no AI key configured at all!)
      const diag = await callApi('assistant/rescue', 'POST', { action: 'diagnose_all' });
      assert.equal(diag.status, 200);
      assert.equal(diag.json.ok, true);
      assert.equal(runtime.startupNetworkCheck.getResult().dnsFlush, null);
      assert.ok(diag.json.findings.some((f: any) => f.id === 'proxy-stopped-with-takeover' && f.recommendedAction === 'restart_proxy'));
      assert.ok(diag.json.findings.some((f: any) => f.id === 'recent-proxy-errors'));
      assert.ok(diag.json.findings.some((f: any) => f.id === 'network-check' && f.recommendedAction === 'enable_direct_bypass'));

      // 2. Restart proxy
      const restarted = await callApi('assistant/rescue', 'POST', { action: 'restart_proxy' });
      assert.equal(restarted.status, 200);
      assert.equal(restarted.json.ok, true);
      assert.equal(runtime.proxy.getStatus().running, true);

      // 3. Enable direct bypass
      const enabledBypass = await callApi('assistant/rescue', 'POST', { action: 'enable_direct_bypass' });
      assert.equal(enabledBypass.status, 200);
      assert.equal(db.state('directBypass').enabled, true);

      // 4. Disable broken takeover -> restores direct Codex config
      const disabledTakeover = await callApi('assistant/rescue', 'POST', { action: 'disable_broken_takeover', appType: 'codex' });
      assert.equal(disabledTakeover.status, 200);
      assert.equal(db.state('proxyTakeover').codex, false);

      // 5. Restore latest backup
      const restored = await callApi('assistant/rescue', 'POST', { action: 'restore_latest_backup', appType: 'codex' });
      assert.equal(restored.status, 200);
      assert.equal(restored.json.ok, true);
      assert.equal(restored.json.changed, true);
    } finally {
      server.close();
      await runtime.close();
    }
  });
});
