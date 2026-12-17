import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { acceptWebSocket, connectWebSocket, type WebSocketConnection } from './wsCodec.js';
import { createManagementApp, createRuntime } from './app.js';
import { SwitchDb } from './db.js';

function withIsolatedEnv<T>(fn: (dirs: { home: string; data: string }) => Promise<T>): Promise<T> {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-cache-'));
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

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.once('error', reject);
    s.listen(0, '127.0.0.1', () => {
      const { port } = s.address() as net.AddressInfo;
      s.close(err => (err ? reject(err) : resolve(port)));
    });
  });
}

async function readBody(req: http.IncomingMessage) {
  const chunks: Buffer[] = [];
  for await (const c of req) chunks.push(Buffer.from(c));
  return JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
}

function acceptWithHeaders(req: http.IncomingMessage, socket: import('node:net').Socket, head: Buffer, extraHeaders: Record<string, string>) {
  // Wrap socket.write once to append extra 101 response headers (e.g. x-codex-turn-state).
  const origWrite = socket.write.bind(socket);
  let patched = false;
  (socket as any).write = (chunk: any, ...rest: any[]) => {
    if (!patched && typeof chunk === 'string' && chunk.startsWith('HTTP/1.1 101')) {
      patched = true;
      const extra = Object.entries(extraHeaders).map(([k, v]) => `${k}: ${v}\r\n`).join('');
      chunk = chunk.replace('\r\n\r\n', `\r\n${extra}\r\n`);
    }
    return origWrite(chunk, ...rest);
  };
  return acceptWebSocket(req, socket, head);
}

test('HTTP proxy preserves Codex session_id/x-codex-turn-state request & response headers, native Claude session header, and cross-protocol caching', async () => {
  await withIsolatedEnv(async () => {
    const db = new SwitchDb();
    const runtime = createRuntime({ db, directBypass: { systemRoute: true } });
    const app = createManagementApp(undefined, runtime);

    const gptSeen: { headers: http.IncomingHttpHeaders; body: any }[] = [];
    const claudeSeen: { headers: http.IncomingHttpHeaders; body: any }[] = [];

    const upstream = http.createServer(async (req, res) => {
      const body = await readBody(req);
      if (req.url?.startsWith('/v1/responses')) {
        gptSeen.push({ headers: req.headers, body });
        res.writeHead(200, {
          'content-type': 'application/json',
          'x-codex-turn-state': 'turn-state-from-upstream-1',
        });
        res.end(JSON.stringify({
          id: 'resp_http_1',
          status: 'completed',
          output: [{ type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'ok' }] }],
          usage: { input_tokens: 100, input_tokens_details: { cached_tokens: 80 }, output_tokens: 5, total_tokens: 105 },
        }));
        return;
      }
      if (req.url?.startsWith('/v1/messages')) {
        claudeSeen.push({ headers: req.headers, body });
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({
          id: 'msg_1',
          type: 'message',
          role: 'assistant',
          content: [{ type: 'text', text: 'ok' }],
          stop_reason: 'end_turn',
          usage: { input_tokens: 10, cache_read_input_tokens: 90, output_tokens: 5 },
        }));
        return;
      }
      res.writeHead(404).end();
    });
    await new Promise<void>(resolve => upstream.listen(0, '127.0.0.1', resolve));
    const upstreamBase = `http://127.0.0.1:${(upstream.address() as import('node:net').AddressInfo).port}`;

    const mgmt = await new Promise<http.Server>(resolve => {
      const s = app.listen(0, '127.0.0.1', () => resolve(s));
    });
    const mgmtPort = (mgmt.address() as import('node:net').AddressInfo).port;
    const callApi = async (route: string, method = 'GET', body?: unknown) => {
      const res = await fetch(`http://127.0.0.1:${mgmtPort}/api/${route}`, {
        method,
        headers: body !== undefined ? { 'Content-Type': 'application/json' } : {},
        body: body !== undefined ? JSON.stringify(body) : undefined,
      });
      return res.json() as Promise<any>;
    };

    try {
      const gpt = await callApi('providers', 'POST', {
        name: 'GPT', appType: 'codex', protocol: 'openai-responses',
        baseUrl: `${upstreamBase}/v1`, apiKey: 'sk-gpt-cache-test-key',
        model: 'gpt-6.3-astra', availableModels: ['gpt-6.3-astra'],
      });
      await callApi(`providers/${gpt.id}/activate`, 'POST', { applyToSystem: false });

      const claude = await callApi('providers', 'POST', {
        name: 'Claude', appType: 'claude', protocol: 'anthropic-messages',
        baseUrl: upstreamBase, apiKey: 'sk-claude-cache-test-key',
        model: 'claude-sonnet-5-5', availableModels: ['claude-sonnet-5-5'],
      });
      await callApi(`providers/${claude.id}/activate`, 'POST', { applyToSystem: false });

      await callApi('routes', 'PUT', {
        rules: [
          { enabled: true, sourceClient: 'codex', sourceModel: 'claude-sonnet-5-5', targetProviderId: claude.id, targetModel: 'claude-sonnet-5-5' },
          { enabled: true, sourceClient: 'claude', sourceModel: 'gpt-6.3-astra', targetProviderId: gpt.id, targetModel: 'gpt-6.3-astra' },
        ],
      });

      db.setState('proxySettings', { ...db.state('proxySettings'), port: await freePort() });
      const { baseUrl } = await callApi('proxy/start', 'POST');

      // 1. Native HTTP Codex /v1/responses forwards session_id, thread_id, x-codex-turn-state, user-agent, originator
      //    and returns upstream x-codex-turn-state back to client, while stripping private metadata/cookies.
      const r1 = await fetch(`${baseUrl}/v1/responses`, {
        method: 'POST',
        headers: {
          'content-type': 'application/json',
          session_id: 'codex-sess-001',
          thread_id: 'codex-thread-001',
          'x-codex-turn-state': 'client-turn-state-0',
          'x-codex-turn-metadata': 'must-not-forward',
          'x-openai-actor-authorization': 'local-actor',
          cookie: 'must-not-forward=1',
          'user-agent': 'codex_cli_rs/0.99',
          originator: 'codex_cli_rs',
        },
        body: JSON.stringify({ model: 'gpt-6.3-astra', input: 'hello', prompt_cache_key: 'codex-sess-001' }),
      });
      assert.equal(r1.status, 200);
      assert.equal(r1.headers.get('x-codex-turn-state'), 'turn-state-from-upstream-1');
      await r1.json();
      assert.equal(gptSeen[0].headers['session_id'], 'codex-sess-001');
      assert.equal(gptSeen[0].headers['thread_id'], 'codex-thread-001');
      assert.equal(gptSeen[0].headers['x-codex-turn-state'], 'client-turn-state-0');
      assert.equal(gptSeen[0].headers['user-agent'], 'codex_cli_rs/0.99');
      assert.equal(gptSeen[0].headers['originator'], 'codex_cli_rs');
      assert.equal(gptSeen[0].headers['x-codex-turn-metadata'], undefined);
      assert.equal(gptSeen[0].headers['x-openai-actor-authorization'], undefined);
      assert.equal(gptSeen[0].headers['cookie'], undefined);

      // 2. Native HTTP Claude /v1/messages forwards x-claude-code-session-id & x-app verbatim.
      const r2 = await fetch(`${baseUrl}/v1/messages`, {
        method: 'POST',
        headers: {
          'content-type': 'application/json',
          'anthropic-version': '2023-06-01',
          'anthropic-beta': 'claude-code-20250219',
          'x-claude-code-session-id': 'cc-sess-xyz',
          'x-app': 'cli',
          'user-agent': 'claude-cli/2.1.0',
        },
        body: JSON.stringify({ model: 'claude-sonnet-5-5', max_tokens: 64, messages: [{ role: 'user', content: 'hi' }] }),
      });
      assert.equal(r2.status, 200);
      await r2.json();
      assert.equal(claudeSeen[0].headers['x-claude-code-session-id'], 'cc-sess-xyz');
      assert.equal(claudeSeen[0].headers['x-app'], 'cli');
      assert.equal(claudeSeen[0].headers['x-api-key'], 'sk-claude-cache-test-key');

      // 3. Cross-protocol Codex -> Claude adds Anthropic cache_control breakpoints + x-claude-code-session-id + metadata.user_id.
      const r3 = await fetch(`${baseUrl}/v1/responses`, {
        method: 'POST',
        headers: { 'content-type': 'application/json', session_id: 'codex-to-claude-sess' },
        body: JSON.stringify({
          model: 'claude-sonnet-5-5',
          prompt_cache_key: 'codex-to-claude-sess',
          instructions: 'You are a coding assistant.',
          tools: [{ type: 'function', name: 'read_file', parameters: { type: 'object', properties: {} } }],
          input: [
            { role: 'user', content: 'turn 1' },
            { role: 'assistant', content: [{ type: 'output_text', text: 'reply 1' }] },
            { role: 'user', content: 'turn 2' },
          ],
        }),
      });
      assert.equal(r3.status, 200);
      await r3.json();
      const translatedToClaude = claudeSeen[1];
      assert.equal(translatedToClaude.headers['x-claude-code-session-id'], 'codex-to-claude-sess');
      assert.deepEqual(translatedToClaude.body.metadata, { user_id: 'codex-to-claude-sess' });
      assert.deepEqual(translatedToClaude.body.system[0].cache_control, { type: 'ephemeral' });
      assert.deepEqual(translatedToClaude.body.tools[0].cache_control, { type: 'ephemeral' });
      assert.deepEqual(translatedToClaude.body.messages.at(-1).content.at(-1).cache_control, { type: 'ephemeral' });

      // 4. Cross-protocol Claude -> GPT derives stable prompt_cache_key + session_id header from Claude metadata.user_id across turns.
      const metaUserId = 'user_abc_account_def_session_11111111-2222-3333-4444-555555555555';
      for (const turnText of ['first', 'second']) {
        const res = await fetch(`${baseUrl}/v1/messages`, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({
            model: 'gpt-6.3-astra',
            max_tokens: 64,
            system: 'sys prompt',
            metadata: { user_id: metaUserId },
            messages: [{ role: 'user', content: turnText }],
          }),
        });
        assert.equal(res.status, 200);
        await res.json();
      }
      assert.equal(gptSeen[1].body.prompt_cache_key, '11111111-2222-3333-4444-555555555555');
      assert.equal(gptSeen[2].body.prompt_cache_key, '11111111-2222-3333-4444-555555555555');
      assert.equal(gptSeen[1].headers['session_id'], '11111111-2222-3333-4444-555555555555');
      assert.equal(gptSeen[2].headers['session_id'], '11111111-2222-3333-4444-555555555555');
    } finally {
      mgmt.close();
      upstream.close();
      await runtime.close();
    }
  });
});

test('WebSocket proxy preserves underscore session_id, captures & replays 101 x-codex-turn-state on reconnect, and retains prewarm prompt_cache_key', async () => {
  await withIsolatedEnv(async () => {
    const db = new SwitchDb();
    const runtime = createRuntime({ db, directBypass: { systemRoute: true } });

    const upgradeHeaders: http.IncomingHttpHeaders[] = [];
    const frames: any[] = [];
    let upgradeCount = 0;

    const upstream = http.createServer((_req, res) => res.writeHead(404).end());
    upstream.on('upgrade', (req, socket, head) => {
      upgradeCount++;
      upgradeHeaders.push({ ...req.headers });
      const ws = acceptWithHeaders(req, socket as import('node:net').Socket, head, {
        'x-codex-turn-state': `upstream-ws-state-${upgradeCount}`,
      });
      void (async () => {
        for await (const raw of ws) {
          const frame = JSON.parse(String(raw));
          frames.push(frame);
          if (frames.length === 1) {
            await ws.sendText(JSON.stringify({
              type: 'response.completed',
              response: { id: 'resp_ws_1', status: 'completed', output: [{ type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'first' }] }], usage: { input_tokens: 100, input_tokens_details: { cached_tokens: 0 }, output_tokens: 5 } },
            }));
            // Close upstream socket after turn 1 so turn 2 forces a reconnect that must replay x-codex-turn-state!
            await ws.close(1000, 'idle');
            return;
          }
          await ws.sendText(JSON.stringify({
            type: 'response.completed',
            response: { id: 'resp_ws_2', status: 'completed', output: [{ type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'second' }] }], usage: { input_tokens: 120, input_tokens_details: { cached_tokens: 100 }, output_tokens: 5 } },
          }));
        }
      })();
    });
    await new Promise<void>(resolve => upstream.listen(0, '127.0.0.1', resolve));
    const upstreamBase = `http://127.0.0.1:${(upstream.address() as import('node:net').AddressInfo).port}`;

    try {
      const p = db.createProvider({
        name: 'Codex WS', appType: 'codex', protocol: 'openai-responses',
        baseUrl: `${upstreamBase}/v1`, apiKey: 'sk-ws-cache-test-key',
        model: 'gpt-6.3-astra', availableModels: ['gpt-6.3-astra'],
      });
      db.setCurrentProvider('codex', p.id);
      db.setState('proxySettings', { ...db.state('proxySettings'), port: await freePort(), openaiWebSocket: true });
      const proxyStatus = await runtime.proxy.start();

      const client: WebSocketConnection = await connectWebSocket(
        new URL(`${proxyStatus.baseUrl}/v1/responses`),
        {
          session_id: 'codex-ws-underscore-id',
          thread_id: 'codex-ws-thread-id',
          'x-codex-turn-state': 'initial-client-state',
          'user-agent': 'codex_cli_rs/1.0',
          originator: 'codex_cli_rs',
        },
        AbortSignal.timeout(5000),
      );

      const sendTurn = async (payload: Record<string, unknown>) => {
        await client.sendText(JSON.stringify({ type: 'response.create', model: 'gpt-6.3-astra', store: false, ...payload }));
        const out: any[] = [];
        for await (const msg of client) {
          const ev = JSON.parse(String(msg));
          out.push(ev);
          if (ev.type === 'response.completed' || ev.type === 'response.failed' || ev.type === 'error') break;
        }
        return out;
      };

      // Prewarm with prompt_cache_key + prompt_cache_retention + reasoning
      const warm = await sendTurn({
        generate: false,
        instructions: 'sys',
        prompt_cache_key: 'codex-ws-underscore-id',
        prompt_cache_retention: '24h',
        reasoning: { effort: 'high' },
        input: [],
      });
      const warmId = warm.at(-1).response.id;
      assert.equal(upgradeHeaders.length, 1);
      assert.equal(upgradeHeaders[0]['session_id'], 'codex-ws-underscore-id');
      assert.equal(upgradeHeaders[0]['thread_id'], 'codex-ws-thread-id');
      assert.equal(upgradeHeaders[0]['x-codex-turn-state'], 'initial-client-state');

      // Turn 1 consumes prewarm (omitting prompt_cache_key/retention/reasoning) -> all restored!
      const t1 = await sendTurn({ previous_response_id: warmId, input: [{ role: 'user', content: 'turn 1' }] });
      assert.equal(t1.at(-1).response.id, 'resp_ws_1');
      assert.equal(frames[0].prompt_cache_key, 'codex-ws-underscore-id');
      assert.equal(frames[0].prompt_cache_retention, '24h');
      assert.deepEqual(frames[0].reasoning, { effort: 'high' });

      // Wait briefly for upstream close frame to propagate, then send turn 2 (continuation) -> reconnects with captured 101 x-codex-turn-state!
      await new Promise(r => setTimeout(r, 80));
      const t2 = await sendTurn({ previous_response_id: 'resp_ws_1', input: [{ role: 'user', content: 'turn 2' }] });
      assert.equal(t2.at(-1).response.id, 'resp_ws_2');
      assert.equal(upgradeHeaders.length, 2);
      assert.equal(upgradeHeaders[1]['session_id'], 'codex-ws-underscore-id');
      assert.equal(upgradeHeaders[1]['x-codex-turn-state'], 'upstream-ws-state-1');

      await client.close();
    } finally {
      upstream.close();
      await runtime.close();
    }
  });
});
