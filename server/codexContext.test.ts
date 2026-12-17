import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { DEFAULT_GPT_FAST_CONFIG } from '../shared/constants.js';
import { createManagementApp, createRuntime } from './app.js';
import { cliPaths } from './configFiles.js';
import { SwitchDb } from './db.js';
import { parseToml, redactToml, updateTomlFields } from './surgicalToml.js';

function withIsolatedEnv<T>(fn: (dirs: { home: string; data: string }) => Promise<T>): Promise<T> {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-ctx-'));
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

test('updateTomlFields writes, updates, removes numeric fields and redactToml preserves context limits', () => {
  const initial = 'model = "gpt-6.3-astra"\n[model_providers.custom]\nexperimental_bearer_token = "sk-secret-123"\n';
  const withLimits = updateTomlFields(initial, [], { model_context_window: 500000, model_auto_compact_token_limit: 450000 });
  const parsed = parseToml(withLimits);
  assert.equal(parsed.model_context_window, 500000);
  assert.equal(parsed.model_auto_compact_token_limit, 450000);

  const updated = updateTomlFields(withLimits, [], { model_context_window: 1000000, model_auto_compact_token_limit: 900000 });
  assert.equal(parseToml(updated).model_context_window, 1000000);
  assert.equal(parseToml(updated).model_auto_compact_token_limit, 900000);

  const redacted = redactToml(updated);
  assert.match(redacted, /model_context_window = 1000000/);
  assert.match(redacted, /model_auto_compact_token_limit = 900000/);
  assert.match(redacted, /experimental_bearer_token = "\[REDACTED\]"/);
  assert.ok(!redacted.includes('sk-secret-123'));

  const cleared = updateTomlFields(updated, [], { model_context_window: null, model_auto_compact_token_limit: null });
  const parsedCleared = parseToml(cleared);
  assert.equal(parsedCleared.model_context_window, undefined);
  assert.equal(parsedCleared.model_auto_compact_token_limit, undefined);
  assert.equal(parsedCleared.model, 'gpt-6.3-astra');
});

test('PUT /api/fast-mode validates, syncs, previews, and clears Codex context window and auto-compact limit', async () => {
  await withIsolatedEnv(async () => {
    const db = new SwitchDb();
    const runtime = createRuntime({ db, directBypass: { systemRoute: true } });
    const app = createManagementApp(undefined, runtime);
    const server = await new Promise<import('node:http').Server>(resolve => {
      const s = app.listen(0, '127.0.0.1', () => resolve(s));
    });
    const port = (server.address() as import('node:net').AddressInfo).port;
    const api = async (route: string, method = 'GET', body?: unknown): Promise<{ status: number; json: any }> => {
      const res = await fetch(`http://127.0.0.1:${port}/api/${route}`, {
        method,
        headers: body !== undefined ? { 'Content-Type': 'application/json' } : {},
        body: body !== undefined ? JSON.stringify(body) : undefined,
      });
      return { status: res.status, json: res.status === 204 ? null : await res.json() };
    };
    try {
      const created = await api('providers', 'POST', {
        name: 'Codex Context Test', appType: 'codex', protocol: 'openai-responses',
        baseUrl: 'https://ai.pukitcore.com/v1', apiKey: 'sk-context-fixture-secret',
        model: 'gpt-6.3-astra', availableModels: ['gpt-6.3-astra', 'gpt-6.2-astra'],
      });
      assert.equal(created.status, 201);
      const id = created.json.id;
      const act = await api(`providers/${id}/activate`, 'POST', { applyToSystem: true });
      assert.equal(act.status, 200);

      // Default gpt-6.3-astra gets 1050000 context window without explicit override
      const f = cliPaths();
      const defaultCatalog = JSON.parse(fs.readFileSync(f.catalog, 'utf8'));
      const m63Default = defaultCatalog.models.find((m: any) => m.slug === 'gpt-6.3-astra');
      assert.equal(m63Default.context_window, 1050000);
      assert.equal(parseToml(fs.readFileSync(f.codex, 'utf8')).model_context_window, undefined);

      // Reject auto-compact >= context window
      const invalid = await api('fast-mode', 'PUT', {
        config: { ...DEFAULT_GPT_FAST_CONFIG, codexContextWindow: 500000, codexAutoCompactTokenLimit: 500000 },
        applyToCodex: true,
      });
      assert.equal(invalid.status, 400);

      // Apply custom 500K context window and 450K auto-compact threshold
      const applied = await api('fast-mode', 'PUT', {
        config: { ...DEFAULT_GPT_FAST_CONFIG, codexContextWindow: 500000, codexAutoCompactTokenLimit: 450000 },
        applyToCodex: true,
      });
      assert.equal(applied.status, 200);
      assert.equal(applied.json.config.codexContextWindow, 500000);
      assert.equal(applied.json.config.codexAutoCompactTokenLimit, 450000);

      const toml = parseToml(fs.readFileSync(f.codex, 'utf8'));
      assert.equal(toml.model_context_window, 500000);
      assert.equal(toml.model_auto_compact_token_limit, 450000);

      const cat = JSON.parse(fs.readFileSync(f.catalog, 'utf8'));
      const m63 = cat.models.find((m: any) => m.slug === 'gpt-6.3-astra');
      const m62 = cat.models.find((m: any) => m.slug === 'gpt-6.2-astra');
      assert.equal(m63.context_window, 500000);
      assert.ok(m63.max_context_window >= 500000);
      assert.equal(m63.auto_compact_token_limit, 450000);
      assert.equal(m62.context_window, 500000);
      assert.equal(m62.max_context_window, 500000);
      assert.equal(m62.auto_compact_token_limit, 450000);

      // Diff preview keeps numeric limits visible while redacting secrets
      const diff = await api(`providers/${id}/preview-diff`);
      assert.equal(diff.status, 200);
      const tomlDiff = diff.json.files.find((x: any) => x.path.endsWith('config.toml'));
      const catDiff = diff.json.files.find((x: any) => x.path.endsWith('phuket-switch-model-catalog.json'));
      assert.match(tomlDiff.after, /model_context_window = 500000/);
      assert.match(tomlDiff.after, /model_auto_compact_token_limit = 450000/);
      assert.ok(!tomlDiff.after.includes('sk-context-fixture-secret'));
      assert.match(catDiff.after, /"auto_compact_token_limit": 450000/);

      // Clear both overrides -> removes TOML fields cleanly
      const cleared = await api('fast-mode', 'PUT', {
        config: { ...DEFAULT_GPT_FAST_CONFIG, codexContextWindow: null, codexAutoCompactTokenLimit: null },
        applyToCodex: true,
      });
      assert.equal(cleared.status, 200);
      const tomlAfterClear = parseToml(fs.readFileSync(f.codex, 'utf8'));
      assert.equal(tomlAfterClear.model_context_window, undefined);
      assert.equal(tomlAfterClear.model_auto_compact_token_limit, undefined);
    } finally {
      server.close();
      await runtime.close();
    }
  });
});
