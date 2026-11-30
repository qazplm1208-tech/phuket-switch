import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, test } from 'node:test';
import { HARNESS_VERSION, isDescriptiveAgentId } from '../shared/constants.js';
import { harnessRuntimeTypes, subagentHarnessIds as ids, type HarnessAgentConfig, type HarnessBusSnapshot, type HarnessDiffPreview, type HarnessStatus, type HarnessTestResult, type HarnessWorklogResponse, type SubagentHarnessId } from '../shared/types.js';
import { createManagementApp, createRuntime } from './app.js';
import { harnessPaths, jsonText, subagentPaths } from './configFiles.js';
import { SwitchDb } from './db.js';
import { dshPatch, isDshMap } from './dshYaml.js';
import { bundledHarnessScript, detectHarnessRuntimes, harnessServerName } from './harnessHarnesses.js';
import { HARNESS_END, HARNESS_START, harnessBlock } from './harnessRules.js';
import { bundledScript } from './subagentPython.js';
import { subagentBlock } from './subagentRules.js';
import { parseToml } from './surgicalToml.js';
import { saveHarness, storedHarnessConfig } from './validation.js';

const envKeys = ['PHUKET_SWITCH_USER_HOME', 'PHUKET_SWITCH_HOME', 'PHUKET_HARNESS_DATA', 'PLUGIN_DATA', 'ASTRA_API_KEY'] as const;
const astra = 'gpt-astra-subagent', secret = 'opaque-default-credential', extra = 'opaque-extra-credential', providerKey = 'opaque-provider-credential';
const toolNames = ['harness_agent_status', 'harness_board_status', 'harness_list_agents', 'harness_list_bus', 'harness_read_worklogs', 'harness_run_agent', 'harness_send_peer_message', 'harness_set_conflict_catalog', 'harness_spawn_agent', 'harness_wait_agent'];
let old: NodeJS.ProcessEnv, root: string, home: string, runtime: ReturnType<typeof createRuntime>, server: http.Server, origin: string;
const read = (file: string) => fs.readFileSync(file, 'utf8');
const write = (file: string, data: string) => { fs.mkdirSync(path.dirname(file), { recursive: true }); fs.writeFileSync(file, data); };
const agent = (patch: Partial<HarnessAgentConfig> = {}): HarnessAgentConfig => ({ id: 'schema-reviewer', roleName: 'Schema Reviewer', responsibility: 'Verify the public API schema', enabled: true, profileId: 'default',
  reasoningEffort: 'high', maxContextTokens: 64000, workspace: home, workspaceMode: 'dedicated', ownedPaths: ['shared'], harnessType: 'astra-native', mode: 'readonly', allowOutsideWorkspace: false,
  allowShell: false, maxSteps: 0, extraArgs: [], allowPeerMessaging: true, ...patch });
function noSecrets(value: unknown, ...others: string[]) {
  for (const key of [secret, extra, providerKey, ...others]) assert.ok(!JSON.stringify(value).includes(key), 'Public response disclosed a private field.');
}
beforeEach(async () => {
  old = Object.fromEntries(envKeys.map(k => [k, process.env[k]]));
  root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-team-test-'))); home = path.join(root, 'home'); fs.mkdirSync(home);
  process.env.PHUKET_SWITCH_USER_HOME = home; process.env.PHUKET_SWITCH_HOME = path.join(root, 'state');
  delete process.env.PHUKET_HARNESS_DATA; delete process.env.PLUGIN_DATA; delete process.env.ASTRA_API_KEY;
  runtime = createRuntime({ fetch: async () => { throw new Error('The harness management API must work offline.'); } });
  server = http.createServer(createManagementApp(root, runtime));
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve)); origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}/api/`;
});
afterEach(async () => {
  try {
    const closed = new Promise<void>(resolve => server.close(() => resolve())); server.closeAllConnections(); await closed; await runtime.close();
  } finally {
    for (const k of envKeys) { if (old[k] === undefined) delete process.env[k]; else process.env[k] = old[k]; }
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 5 });
  }
});
async function api(method: string, route: string, body?: unknown, status = 200) {
  const res = await fetch(origin + route, { method, ...(body === undefined ? {} : { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }) });
  const data = res.status === 204 ? await res.text() : await res.json() as any;
  assert.equal(res.status, status, `${method} ${route}: ${data?.error?.message ?? ''}`); return data;
}
const get = async (): Promise<HarnessStatus> => api('GET', 'harness');
function assertDisciplines(value: string) {
  for (const rule of ['主代理仅派单', '目标', '验收标准', '具名专家', '除非用户明确要求主代理直接分析或实现', '各自工作区和运行时读码、设计、实现、验证',
    '每轮自动记录具体做法', '日常派单不查日志', 'harness_read_worklogs(agent_id="<single_id>")', '每次只查一个代理', '严禁唤醒全队合写',
    'harness_set_conflict_catalog', 'conflict_resources', 'board_list / board_claim', '立即取消本次执行', 'FIFO', '其他任务', '[BOARD TURN READY]', '仅执行完毕后才 board_release', 'STRICT ANTI-CHATTER']) {
    assert.ok(value.includes(rule), `Missing discipline: ${rule}`);
  }
}
function servers(id: SubagentHarnessId, file: string): Record<string, any> {
  if (id === 'deepseek-harness') return Object.fromEntries(dshPatch(read(file)).filter(isDshMap).flatMap(p => Array.isArray(p.insert) ? p.insert : []).map(p => [p.id, p.config]));
  const doc = id === 'codex' ? parseToml(read(file)) : JSON.parse(read(file));
  return doc.mcp_servers ?? doc.mcp ?? doc.mcpServers;
}

test('strict harness inputs accept descriptive roles and reject generic IDs, traversal, ambiguous rules, controls and out-of-range limits', async () => {
  for (const id of ['agent1', 'agent-1-2', 'worker', 'test', 'tmp123', 'GENERAL', 'schema--review', 'bad-', 'ab', 'u'.repeat(49)]) {
    assert.equal(isDescriptiveAgentId(id), false); assert.equal(saveHarness.safeParse({ agents: [agent({ id })] }).success, false);
  }
  for (const id of ['schema-reviewer', 'api2-design', 'frontend1']) assert.ok(isDescriptiveAgentId(id));
  for (const patch of [{ responsibility: 'abc' }, { roleName: 'x' }, { extraArgs: ['--arg\u0000'] }, { extraArgs: Array(21).fill('x') }, { ownedPaths: ['../x'] },
    { ownedPaths: ['src\\..\\x'] }, { ownedPaths: ['/var/x'] }, { ownedPaths: ['C:drive-relative'] }, { ownedPaths: Array(31).fill('x') }, { workspace: 'path\n' },
    { customPrompt: HARNESS_START }, { roleName: 'PHUKET_SWITCH_SUBAGENT_END' }, { maxSteps: 201 }]) assert.ok(!saveHarness.safeParse({ agents: [agent(patch)] }).success);
  for (const req of [{ agents: [agent(), agent()] }, { agents: Array.from({ length: 17 }, (_, i) => agent({ id: `doc-review-${i}` })) }, { enabled: 'true' },
    { maxPeerMessagesPerTurn: 0 }, { maxPeerMessagesPerTurn: 13 }, { maxMessagesPerPair: 11 }, { writeRules: 1 }, { agents: [agent({ responsibility: 'do\twork' })] }, { targets: ['codex'] }]) {
    await api('PUT', 'harness', req, 400);
  }
  const initial = await get(); assert.equal(initial.version, HARNESS_VERSION); assert.equal(initial.preview, true); assert.equal(initial.config.updatedAt, null);
  assert.deepEqual(initial.runtimes.map(r => r.id), [...harnessRuntimeTypes]); assert.equal(initial.clients.length, ids.length); assert.ok(initial.clients.every(c => !c.installed));
  assert.deepEqual([initial.config.enabled, initial.config.strictAntiChatter, initial.config.maxPeerMessagesPerTurn, initial.config.maxMessagesPerPair, initial.config.allowAutoWakePeer], [false, true, 4, 3, true]);
  runtime.db.setState('harness', { agents: [], targets: { codex: true, 'legacy-target': true } } as any);
  const normalized = runtime.db.state('harness'); assert.equal(normalized.strictAntiChatter, true); assert.deepEqual(Object.keys(normalized.targets), [...ids]); assert.ok(normalized.targets.codex);
});

test('coordinator policies validate, persist on partial PUT, deploy with scrubbed keywords, and restore current and legacy backups', async () => {
  const h = harnessPaths(), cfg = (await get()).config, newFields = ['dispatchOnlyCoordinator', 'autoRecordWorklog', 'enableConflictBoard', 'defaultConflictResources'] as const;
  const withoutPolicies = (value: typeof cfg) => Object.fromEntries(Object.entries(value).filter(([k]) => !(newFields as readonly string[]).includes(k)));
  runtime.db.setState('harness', withoutPolicies(cfg) as typeof cfg);
  assert.deepEqual(newFields.map(k => runtime.db.state('harness')[k]), [true, true, true, []]);
  const resource = { resource: 'db:migrate', description: 'Exclusive schema migration', matchKeywords: ['migrate'] };
  for (const patch of [{ resource: 'a' }, { resource: 'Upper' }, { resource: 'db/unsafe' }, { resource: 'x'.repeat(65) }, { description: '' }, { description: 'x'.repeat(201) },
    { matchKeywords: ['x'] }, { matchKeywords: ['x'.repeat(81)] }, { matchKeywords: Array(13).fill('valid') }]) await api('PUT', 'harness', { defaultConflictResources: [{ ...resource, ...patch }] }, 400);
  for (const value of [[resource, resource], Array.from({ length: 25 }, (_, i) => ({ ...resource, resource: `db${i}` }))]) await api('PUT', 'harness', { defaultConflictResources: value }, 400);
  for (const field of newFields.slice(0, 3)) await api('PUT', 'harness', { [field]: 'false' }, 400);
  runtime.db.setState('subagent', { ...runtime.db.state('subagent'), apiKey: secret });
  const input = { dispatchOnlyCoordinator: false, enableConflictBoard: false, autoRecordWorklog: false,
    defaultConflictResources: [{ ...resource, description: `Exclusive ${secret}`, matchKeywords: ['migrate', secret, 'sk-clipboard-key'] }] };
  const saved: HarnessStatus = await api('PUT', 'harness', input); noSecrets(saved, 'sk-clipboard-key');
  const { config } = await api('PUT', 'harness', { teamInstructions: 'Keep notes short' });
  assert.deepEqual(newFields.map(k => config[k]), [false, false, false, [{ resource: resource.resource, description: 'Exclusive [REDACTED]', matchKeywords: ['migrate', '[REDACTED]', '[REDACTED]'] }]]);
  noSecrets(runtime.db.state('harness'), 'sk-clipboard-key');
  const diff: HarnessDiffPreview = await api('POST', 'harness/preview-diff', { targets: ['codex'] }); noSecrets(diff, 'sk-clipboard-key');
  assert.deepEqual(JSON.parse(diff.files.find(f => f.path === h.runtimeConfig)!.after!).default_conflict_resources[0].match_keywords, config.defaultConflictResources[0].matchKeywords);
  const { system } = await api('POST', 'harness/apply', { targets: ['codex'], dispatchOnlyCoordinator: true, autoRecordWorklog: true, enableConflictBoard: true });
  const deployed = JSON.parse(read(h.runtimeConfig)); assert.deepEqual([deployed.dispatch_only_coordinator, deployed.auto_record_worklog, deployed.enable_conflict_board], [true, true, true]);
  assert.deepEqual(deployed.default_conflict_resources, [{ resource: resource.resource, description: 'Exclusive [REDACTED]', match_keywords: config.defaultConflictResources[0].matchKeywords }]);
  await api('POST', `backups/${system.backupId}/restore`, {}); assert.deepEqual(runtime.db.state('harness'), config);
  const backup = path.join(process.env.PHUKET_SWITCH_HOME!, 'backups', system.backupId, 'harness.json');
  write(backup, jsonText({ config: withoutPolicies(config) }));
  await api('POST', `backups/${system.backupId}/restore`, {}); assert.deepEqual(newFields.map(k => runtime.db.state('harness')[k]), [true, true, true, []]);
});

test('dynamic dispatch options validate the merged policy, survive restart and restore v1.3.0 presets', async () => {
  const fields = ['allowedRuntimes', 'defaultRuntime', 'defaultWorkspaceMode', 'defaultMode', 'modelNotes'] as const;
  const initial = (await get()).config, defaults = [[...harnessRuntimeTypes], 'astra-native', 'dedicated', 'edit', {}];
  assert.deepEqual(fields.map(k => initial[k]), defaults); assert.deepEqual(initial.agents, []);
  const legacy = Object.fromEntries(Object.entries(initial).filter(([k]) => !(fields as readonly string[]).includes(k)));
  delete legacy.agents; assert.deepEqual(storedHarnessConfig.parse(legacy).agents, []);
  runtime.db.setState('harness', { ...legacy, agents: [agent()] } as typeof initial);
  assert.deepEqual(fields.map(k => runtime.db.state('harness')[k]), defaults);
  for (const body of [{ allowedRuntimes: [] }, { allowedRuntimes: ['unknown'] }, { allowedRuntimes: ['codex'] }, { defaultRuntime: 'python' },
    { allowedRuntimes: ['opencode'], defaultRuntime: 'codex' }, { defaultWorkspaceMode: 'private' }, { defaultMode: 'shell' },
    { modelNotes: { default: 'x'.repeat(201) } }, { modelNotes: { default: 'line\n' } }, { modelNotes: { default: 'PHUKET_SWITCH_custom' } },
    { modelNotes: { 'bad key': 'x' } }, { modelNotes: { ['__proto__']: 'invalid' } }, { modelNotes: { default: 123 } },
    { modelNotes: Object.fromEntries(Array.from({ length: 61 }, (_, i) => [`model-${i}`, 'hint'])) }]) await api('PUT', 'harness', body, 400);
  assert.ok(saveHarness.safeParse({ modelNotes: Object.fromEntries(Array.from({ length: 60 }, (_, i) => [`org/model:${i}`, 'x'.repeat(200)])) }).success);
  runtime.db.setState('subagent', { ...runtime.db.state('subagent'), apiKey: secret });
  const policy = { allowedRuntimes: ['claude-code', 'astra-native'], defaultRuntime: 'claude-code', defaultWorkspaceMode: 'worktree', defaultMode: 'readonly' };
  const saved: HarnessStatus = await api('PUT', 'harness', { ...policy, allowedRuntimes: ['claude-code', 'astra-native', 'claude-code'], agents: [],
    modelNotes: { default: `Fast ${secret}`, 'org/model:latest': 'sk-clipboard-key password="private value"', [secret]: 'not a model ID', 'sk-key-paste': 'not a profile' } });
  const safeNotes = { default: 'Fast [REDACTED]', 'org/model:latest': '[REDACTED] password=[REDACTED]' };
  assert.deepEqual(saved.config.modelNotes, safeNotes); assert.deepEqual(saved.config.allowedRuntimes, policy.allowedRuntimes); noSecrets(saved, 'sk-clipboard-key', 'sk-key-paste');
  const config = (await api('PUT', 'harness', { teamInstructions: 'Keep changes scoped' })).config;
  const reopened = new SwitchDb(); try { assert.deepEqual(reopened.state('harness'), config); } finally { reopened.close(); }
  await api('POST', 'harness/preview-diff', { targets: ['codex'], defaultRuntime: 'gemini-cli' }, 400);
  const { system } = await api('POST', 'harness/apply', { targets: ['codex'] });
  const file = harnessPaths().runtimeConfig, catalog = JSON.parse(read(file));
  assert.deepEqual([catalog.allowed_runtimes, catalog.default_runtime, catalog.default_workspace_mode, catalog.default_mode, catalog.model_notes, catalog.agents],
    [policy.allowedRuntimes, 'claude-code', 'worktree', 'readonly', safeNotes, []]);
  await api('PUT', 'harness', { modelNotes: {}, defaultRuntime: 'astra-native', defaultMode: 'edit' });
  await api('POST', `backups/${system.backupId}/restore`, {}); assert.deepEqual(runtime.db.state('harness'), config); assert.ok(!fs.existsSync(file));
  const backup = path.join(process.env.PHUKET_SWITCH_HOME!, 'backups', system.backupId, 'harness.json');
  write(backup, jsonText({ config: { ...legacy, agents: [agent()] } }));
  await api('POST', `backups/${system.backupId}/restore`, {}); const restored = (await get()).config;
  assert.deepEqual(restored.agents, [agent()]); assert.deepEqual(fields.map(k => restored[k]), defaults);
});

test('dynamic rules and skill expose enabled models, notes and allowed harnesses without advertising unrelated providers', async () => {
  const h = harnessPaths(), base = 'https://example.invalid/v1';
  await api('POST', 'subagent/apply', { targets: ['codex'], model: 'gpt-work', apiKey: secret, profiles: [
    { id: 'ccmax', name: 'Claude', enabled: true, protocol: 'anthropic-messages', model: 'claude-sonnet-5-5', models: ['claude-opus'], notes: 'Contract reviews', apiKey: extra, baseUrl: base },
    { id: 'offline', name: 'Disabled', enabled: false, protocol: 'openai-chat', model: 'offline-model', apiKey: 'disabled-key', baseUrl: base }] });
  runtime.db.createProvider({ name: 'Private provider', appType: 'claude', protocol: 'anthropic-messages', model: 'not-in-subagent', baseUrl: base, apiKey: providerKey });
  const req = { targets: ['antigravity', 'windsurf'], allowedRuntimes: ['astra-native', 'claude-code'], modelNotes: { 'claude-sonnet-5-5': 'UI checks', default: `Quick ${providerKey}` } };
  const diff: HarnessDiffPreview = await api('POST', 'harness/preview-diff', req); noSecrets(diff, 'not-in-subagent', 'offline-model', 'disabled-key');
  const { status }: { status: HarnessStatus } = await api('POST', 'harness/apply', req);
  assert.deepEqual(status.availableProfiles.map(p => [p.id, p.notes]), [['default', ''], ['ccmax', 'Contract reviews']]); noSecrets(status, 'offline-model', 'not-in-subagent', 'disabled-key');
  assert.equal(status.clients.find(c => c.id === 'claude-code')!.name, 'Claude');
  for (const c of status.clients.filter(c => c.installed)) { assert.equal(c.installedAgentCount, 0); assert.equal(c.installedRuntimeCount, 2); }
  for (const value of [...status.clients.map(c => c.rulesSnippet), read(h.pluginRules), read(h.pluginSkill), read(subagentPaths().windsurfRules)]) {
    assertDisciplines(value); assert.doesNotMatch(value, /No enabled agents|offline-model|not-in-subagent/);
    for (const token of ['agent_id', 'agent1/worker/test', 'model/profile', 'cwd/workspace_mode', 'harness_type', 'Models & Notes', 'default=gpt-work', 'ccmax=claude-sonnet-5-5', 'Contract reviews', 'UI checks', 'Allowed Harnesses: astra-native, claude-code']) assert.ok(value.includes(token), `Rule missing ${token}`);
    noSecrets(value);
  }
  assert.ok(!read(h.pluginConfig).includes(providerKey)); assert.ok(!read(h.runtimeConfig).includes('not-in-subagent'));
  const many = Object.fromEntries(['default', 'ccmax', 'claude-sonnet-5-5', 'claude-opus', ...Array.from({ length: 56 }, (_, i) => `model-${i}`)].map(id => [id, 'n'.repeat(200)]));
  const crowded: HarnessStatus = await api('PUT', 'harness', { modelNotes: many, teamInstructions: 'x'.repeat(8000) });
  for (const c of crowded.clients.filter(c => c.id !== 'antigravity')) { assertDisciplines(c.rulesSnippet); assert.ok(c.rulesSnippet.replace(/\r?\n/g, '\r\n').length <= (c.id === 'windsurf' ? 1400 : 1800)); }
});

test('preview, install, remove and restore preserve independently installed Subagent servers and marked rules on every client', async () => {
  const s = subagentPaths(), h = harnessPaths();
  for (const file of [s.claudeMcp, s.desktopMcp, s.desktop3pMcp, s.clineVsMcp]) write(file, jsonText({ mcpServers: { foreign: { command: 'local', headers: { X: 'opaque-foreign-header' } } } }));
  write(s.codexMcp, '# user comment\r\n[mcp_servers.other]\r\ncommand = "local"\r\n[mcp_servers.other."http_hea\\u0064ers"]\r\nX = "opaque-foreign-header"\r\n');
  for (const file of [s.codexRules, s.claudeRules, s.dshRules, s.opencodeRules, s.geminiRules, s.windsurfRules]) write(file, '# Project rules\r\nKeep these.\r\n');
  const sub = await api('POST', 'subagent/apply', { targets: [...ids], apiKey: secret, keyStorage: 'mcp-env',
    profiles: [{ id: 'code-group', name: 'Code group', enabled: true, apiKey: extra, protocol: 'openai-responses', model: 'code-model', baseUrl: 'https://example.invalid/v1' },
      { id: 'inactive', name: 'Not available', enabled: false, apiKey: 'disabled-private-key', protocol: 'openai-chat', model: 'inactive-model', baseUrl: 'https://example.invalid/v1' }] });
  const subBefore = runtime.db.state('subagent'), previous = new Map<string, string>();
  for (const file of Object.values(s).filter(file => fs.existsSync(file))) previous.set(file, read(file));
  runtime.db.createProvider({ name: 'Local', appType: 'codex', protocol: 'openai-responses', baseUrl: 'https://example.invalid/v1', apiKey: providerKey });
  const req = { agents: [agent({ model: 'schema-model', responsibility: `Review contracts: ${providerKey}` }), agent({ id: 'docs-writer', profileId: 'code-group', customPrompt: `Use ${extra} only locally` }), agent({ id: 'private-research', enabled: false })],
    teamInstructions: `Review local files ${secret}; sk-unrecognized-paste`, maxMessagesPerPair: 5 };
  const saved: HarnessStatus = await api('PUT', 'harness', req);
  assert.equal(saved.config.agents.length, 3); assert.ok(saved.config.updatedAt); noSecrets(saved, 'sk-unrecognized-paste', 'disabled-private-key'); noSecrets(runtime.db.state('harness'), 'sk-unrecognized-paste');
  assert.deepEqual(saved.availableProfiles.map(p => [p.id, p.isDefault]), [['default', true], ['code-group', false]]);
  const prior = runtime.db.state('harness'), backups = runtime.db.backups().length;
  const apply = { targets: [...ids] }, diff: HarnessDiffPreview = await api('POST', 'harness/preview-diff', apply);
  assert.ok(diff.preview); noSecrets(diff, 'opaque-foreign-header', 'disabled-private-key'); assert.equal(runtime.db.backups().length, backups); assert.deepEqual(runtime.db.state('harness'), prior);
  const configPreview = JSON.parse(diff.files.find(f => f.path === h.runtimeConfig)!.after!); assert.equal(configPreview.default_profile.api_key, '[REDACTED]'); assert.equal(configPreview.profiles[0].api_key, '[REDACTED]');
  for (const [file, bytes] of previous) assert.equal(read(file), bytes); assert.ok(!fs.existsSync(h.runtimeServer));
  assert.equal(diff.files.find(f => f.path === h.pluginServer)!.before, null); assert.match(diff.files.find(f => f.path === h.pluginServer)!.after!, /SHA-256/);
  const applied = await api('POST', 'harness/apply', apply), status: HarnessStatus = applied.status; noSecrets(applied, 'disabled-private-key', 'opaque-foreign-header');
  assert.ok(applied.system.backupId); assert.ok(status.config.enabled); assert.ok(Object.values(status.config.targets).every(Boolean));
  assert.equal(read(h.runtimeServer), read(bundledHarnessScript())); assert.equal(read(h.pluginAstra), read(bundledScript())); assert.equal(read(h.runtimeConfig), read(h.pluginConfig));
  const catalog = JSON.parse(read(h.pluginConfig)); assert.equal(catalog.strict_anti_chatter, true); assert.equal(catalog.max_messages_per_pair, 5); assert.equal(catalog.default_profile.api_key, secret);
  assert.deepEqual(catalog.profiles.map((p: { id: string; api_key: string }) => [p.id, p.api_key]), [['code-group', extra]]);
  assert.deepEqual([catalog.agents[1].profile_id, catalog.agents[1].workspace_mode, catalog.agents[1].allow_shell], ['code-group', 'dedicated', false]);
  assert.ok(!read(h.runtimeConfig).includes('disabled-private-key'));
  if (process.platform !== 'win32') assert.equal(fs.statSync(h.runtimeConfig).mode & 0o777, 0o600);
  assertDisciplines(status.strictPromptPreview); assertDisciplines(read(h.pluginSkill));
  for (const c of status.clients) {
    assertDisciplines(c.rulesSnippet); if (c.rulesPath) assertDisciplines(read(c.rulesPath));
    assert.ok(c.installed); assert.equal(c.installedAgentCount, 2); assert.equal(c.rulesInstalled, c.supportsRules);
    for (const name of toolNames) assert.ok(c.rulesSnippet.includes(name)); assert.match(c.rulesSnippet, /watch_command/);
    if (c.id !== 'antigravity') {
      const size = c.rulesSnippet.replace(/\r?\n/g, '\r\n').length;
      assert.ok(size <= (c.id === 'windsurf' ? 1400 : 1800), `${c.id} rule is ${size} characters`);
    }
    const hosts = servers(c.id, c.mcpPath), e = hosts[harnessServerName];
    assert.equal((e.env ?? e.environment).HARNESS_CONFIG_FILE, c.id === 'antigravity' ? h.pluginConfig : h.runtimeConfig);
    if (c.id !== 'antigravity') assert.ok(hosts[astra]);
    if (c.id === 'deepseek-harness') { assert.equal(e.serverName, harnessServerName); assert.match(read(c.mcpPath), /@deepseek-ai\/dsh-mcp-client/); }
    if (c.id === 'cline') assert.equal(c.rulesPath, h.clineRules);
    if (c.supportsRules) assert.ok(harnessBlock(read(c.rulesPath!)));
  }
  for (const client of sub.status.harnesses) {
    assert.ok(servers(client.id, client.mcpPath)[astra]);
    if (client.rulesPath) assert.equal(subagentBlock(read(client.rulesPath)), subagentBlock(previous.get(client.rulesPath)!));
  }
  for (const file of [s.desktopMcp, s.desktop3pMcp]) { const both = JSON.parse(read(file)).mcpServers; assert.ok(both[harnessServerName]); assert.deepEqual(both[astra], JSON.parse(previous.get(file)!).mcpServers[astra]); }
  for (const file of [s.pluginManifest, s.pluginMcp, s.pluginRules, s.pluginSkill, s.pluginProfiles, s.pluginServer, s.clineRules]) assert.equal(read(file), previous.get(file));
  assert.equal(JSON.parse(read(h.pluginManifest)).version, HARNESS_VERSION); assert.match(read(h.pluginSkill), /Preview \/ 预览版/); assert.match(read(h.pluginSkill), /docs-writer/);
  const again = await api('POST', 'harness/apply', apply); assert.equal(again.system.applied, false, `Reapply changed: ${again.system.changedPaths.join(', ')}`); assert.equal(again.system.backupId, null);
  const some = await api('POST', 'harness/remove', { targets: ['claude-code'], removeRules: false }); assert.ok(!some.status.config.targets['claude-code']); assert.ok(harnessBlock(read(s.claudeRules))); assert.ok(fs.existsSync(h.runtimeServer));
  const removed = await api('POST', 'harness/remove', apply); assert.ok(!removed.status.config.enabled); assert.ok(removed.status.clients.every((c: any) => !c.installed && !c.rulesInstalled));
  assert.ok(!Object.values(h).some(file => fs.existsSync(file))); assert.deepEqual(runtime.db.state('subagent'), subBefore);
  // The Subagent installer produced canonical host files. Every byte (including TOML comments and CRLF rules) survives the round trip.
  for (const [file, bytes] of previous) assert.equal(read(file), bytes, file);
  await api('POST', `backups/${removed.system.backupId}/restore`, {}); assert.ok(fs.existsSync(h.runtimeServer)); assert.equal((await get()).config.targets.codex, true);
  await api('POST', `backups/${applied.system.backupId}/restore`, {}); assert.deepEqual(runtime.db.state('harness'), prior);
  for (const [file, bytes] of previous) assert.equal(read(file), bytes); assert.deepEqual(runtime.db.state('subagent'), subBefore);
});

test('hand-formatted JSON servers, YAML patches and Subagent rules survive harness installation byte for byte', async () => {
  const s = subagentPaths(), targets = ['claude-code', 'deepseek-harness'];
  const foreign = '"gpt-astra-subagent" : { "args": ["{", "}", "\\\""], "value": 90071992547409931234 }';
  const json = '\uFEFF{\r\n\t"owner": "me",\r\n\t"mcpServers" : {  ' + foreign + '  }\r\n}';
  const yaml = '# Keep this comment and spacing\r\n- insert:\r\n    - id: gpt-astra-subagent # already installed\r\n      name: "@deepseek-ai/dsh-mcp-client"\r\n      config: { command: local }\r\n';
  const subRules = `<!-- PHUKET_SWITCH_SUBAGENT_START -->\r\nMy rule\r\n<!-- PHUKET_SWITCH_SUBAGENT_END -->\r\n`;
  write(s.claudeMcp, json); write(s.dshMcp, yaml); write(s.claudeRules, subRules);
  await api('POST', 'harness/apply', { targets });
  assert.ok(read(s.claudeMcp).includes(foreign)); assert.ok(read(s.dshMcp).endsWith(yaml)); assert.ok(read(s.claudeRules).startsWith(subRules));
  assert.equal((await api('POST', 'harness/apply', { targets })).system.applied, false);
  await api('POST', 'harness/remove', { targets }); assert.equal(read(s.claudeMcp), json); assert.equal(read(s.dshMcp), yaml); assert.equal(read(s.claudeRules), subRules);
  const nested = HARNESS_START + '\r\n' + subRules + HARNESS_END;
  write(s.claudeRules, nested); const before = runtime.db.backups().length;
  await api('POST', 'harness/apply', { targets }, 409); assert.equal(read(s.claudeRules), nested); assert.equal(read(s.claudeMcp), json); assert.equal(runtime.db.backups().length, before);
});

test('refuses linked destinations and invalid backup state without committing files or changing the roster', async () => {
  const h = harnessPaths(), outside = path.join(root, 'other'), serverDir = path.dirname(h.runtimeServer);
  fs.mkdirSync(outside); fs.mkdirSync(path.dirname(serverDir), { recursive: true }); fs.symlinkSync(outside, serverDir, process.platform === 'win32' ? 'junction' : 'dir');
  const before = runtime.db.state('harness');
  await api('POST', 'harness/apply', { agents: [agent()], targets: ['codex'] }, 409); assert.deepEqual(runtime.db.state('harness'), before); assert.equal(runtime.db.backups().length, 0); assert.deepEqual(fs.readdirSync(outside), []);
  fs.unlinkSync(serverDir); const { system } = await api('POST', 'harness/apply', { agents: [agent()], targets: ['codex'] });
  const backup = path.join(process.env.PHUKET_SWITCH_HOME!, 'backups', system.backupId, 'harness.json'), orig = JSON.parse(read(backup)); assert.ok(storedHarnessConfig.safeParse(orig.config).success);
  write(backup, jsonText({ config: { ...orig.config, agents: [agent({ id: 'worker' })] } }));
  await api('POST', `backups/${system.backupId}/restore`, {}, 409); assert.equal(runtime.db.state('harness').agents[0].id, 'schema-reviewer'); assert.ok(fs.existsSync(h.runtimeServer));
});

test('bus projects and redacts only allowed fields, respects overrides and clears exactly one team under the runtime lock', async () => {
  const data = path.join(home, '.gemini', 'antigravity', 'plugin_data', 'phuket-harness'); const empty: HarnessBusSnapshot = await api('GET', 'harness/bus');
  assert.equal(empty.teamId, 'default'); assert.deepEqual(empty.teams, []); assert.ok(!fs.existsSync(data));
  runtime.db.setState('subagent', { ...runtime.db.state('subagent'), apiKey: secret });
  process.env.PLUGIN_DATA = path.join(home, 'plugin'); process.env.PHUKET_HARNESS_DATA = path.join(home, 'selected');
  const bus = path.join(process.env.PHUKET_HARNESS_DATA, 'bus'), dir = path.join(bus, 'docs-team');
  const running = { agent_id: 'schema-reviewer', role_name: `Review ${secret}`, responsibility: 'Check the schema', harness_type: 'astra-native', workspace: home, owned_paths: ['shared'], mode: 'edit', status: 'running', updated_at: 1720000000, owner_pid: 123, turn_id: 'private-turn-id' };
  const roster = { 'schema-reviewer': running, 'docs-writer': { ...running, agent_id: 'docs-writer', status: 'idle' } };
  const message = { id: 'm1', from_agent: 'schema-reviewer', from_role: 'Schema Reviewer', to_agent: 'docs-writer', kind: 'contract_query', subject: 'API type', body: `Verify ${secret} and sk-private-paste`, expect_reply: true, reply_to: null, created_at: 1720000001.25, private_field: 'private-extra' };
  write(path.join(dir, 'roster.json'), jsonText(roster)); write(path.join(dir, 'messages.jsonl'), JSON.stringify(message) + '\n{partial'); write(path.join(dir, 'read_state.json'), '{}'); write(path.join(dir, '.bus.lock'), '');
  write(path.join(bus, 'default', 'messages.jsonl'), 'keep-default');
  const got: HarnessBusSnapshot = await api('GET', 'harness/bus?teamId=docs-team'); noSecrets(got, 'sk-private-paste', 'private-turn-id', 'private-extra');
  assert.deepEqual(got.teams, ['default', 'docs-team']); assert.equal(got.messages.length, 1); assert.equal(got.messages[0].body, 'Verify [REDACTED] and [REDACTED]');
  assert.equal(got.peers[0].agentId, 'schema-reviewer'); assert.equal(got.peers[0].updatedAt, new Date(1720000000000).toISOString()); assert.equal(got.messages[0].createdAt, new Date(1720000001250).toISOString());
  assert.equal(await api('DELETE', 'harness/bus?teamId=docs-team', undefined, 204), ''); assert.deepEqual(JSON.parse(read(path.join(dir, 'roster.json'))), { 'schema-reviewer': running });
  assert.ok(!fs.existsSync(path.join(dir, 'messages.jsonl')) && !fs.existsSync(path.join(dir, 'read_state.json'))); assert.equal(read(path.join(bus, 'default', 'messages.jsonl')), 'keep-default');
  delete process.env.PHUKET_HARNESS_DATA; assert.deepEqual((await api('GET', 'harness/bus')).teams, []); assert.ok(!fs.existsSync(process.env.PLUGIN_DATA));
  await api('DELETE', 'harness/bus', { teamId: 'unused' }, 204); assert.ok(!fs.existsSync(process.env.PLUGIN_DATA));
});

test('bus exposes only worklog metadata and redacted board DTOs; detail is explicitly single-agent, bounded and isolated by team', async () => {
  const bus = path.join(process.env.PHUKET_HARNESS_DATA = path.join(home, 'coordination'), 'bus'), team = path.join(bus, 'release-team');
  const logs = path.join(team, 'worklogs'), review = 'schema-reviewer', docs = 'docs-writer', res = 'db:migrate';
  const url = 'harness/worklogs?teamId=release-team', teamUrl = 'harness/bus?teamId=release-team';
  runtime.db.setState('subagent', { ...runtime.db.state('subagent'), apiKey: secret });
  process.env.ASTRA_API_KEY = extra;
  const when = 1720000000, iso = (s: number) => new Date(s * 1000).toISOString();
  const board = { potential_conflicts: [{ resource: res, description: `DB changes ${secret}`, match_keywords: ['migrate', extra], hidden: 'not-public' }],
    active_notices: { [res]: { notice_id: 'ntc-1', resource: res, holder_agent: review, holder_role: 'Reviewer', command_summary: `migrate --token ${secret}`, executed: true, posted_at: when } },
    queues: { [res]: [{ agent_id: docs, role_name: 'Writer', command_summary: 'apply docs migration', enqueued_at: when + 1 }], [secret]: [] },
    pending_turns: { 'repo:build': { agent_id: docs, role_name: 'Writer', notified_at: when + 2, command_summary: 'not-public' } },
    recent_events: [{ event: 'released', resource: res, agent_id: review, reason: 'done', outcome: `ok ${extra}`, created_at: when + 3, hidden: 'not-public' }] };
  write(path.join(team, 'board.json'), jsonText(board)); write(path.join(team, 'messages.jsonl'), '');
  const entry = (agent_id: string, round_number: number) => ({ id: `wl-${round_number}`, round_number, agent_id, role_name: `Role ${agent_id}`, harness_type: 'astra-native', workspace: home, model: 'astra',
    task_summary: `Only show ${agent_id} details`, how_implemented: `Implementation-${agent_id}-${round_number} ${secret} password="unknown pasted value"`, files_changed: ['schema.ts'],
    commands_run: [{ command: `test ${extra}`, exit_code: 0, raw_output: 'not-public' }, { command: 'inspect', exit_code: null }], status: 'completed', created_at: when + round_number, other: 'not-public' });
  const log = (id: string) => path.join(logs, id + '.jsonl');
  write(log(review), Array.from({ length: 13 }, (_, i) => JSON.stringify(entry(review, i + 1))).join('\r\n') + '\n{incomplete');
  write(log(docs), JSON.stringify(entry(docs, 1)) + '\n'); write(path.join(logs, 'notes.md'), 'preserve');
  const other = path.join(bus, 'other-team', 'worklogs', review + '.jsonl'); write(other, JSON.stringify(entry(review, 1)));
  const snapshot: HarnessBusSnapshot = await api('GET', teamUrl); noSecrets(snapshot, 'Implementation-', 'Only show', 'howImplemented', 'not-public', 'unknown pasted value');
  assert.deepEqual(snapshot.worklogAgents, [{ agentId: docs, roleName: 'Role ' + docs, roundsCount: 1, latestAt: iso(when + 1) }, { agentId: review, roleName: 'Role ' + review, roundsCount: 13, latestAt: iso(when + 13) }]);
  assert.deepEqual(snapshot.board.potentialConflicts, [{ resource: res, description: 'DB changes [REDACTED]', matchKeywords: ['migrate', '[REDACTED]'] }]);
  assert.deepEqual(snapshot.board.activeNotices, [{ noticeId: 'ntc-1', resource: res, holderAgent: review, holderRole: 'Reviewer', commandSummary: 'migrate --token [REDACTED]', executed: true, postedAt: iso(when) }]);
  assert.deepEqual(snapshot.board.queues[res], [{ agentId: docs, roleName: 'Writer', commandSummary: 'apply docs migration', enqueuedAt: iso(when + 1) }]);
  assert.deepEqual(snapshot.board.pendingTurns['repo:build'], { agentId: docs, roleName: 'Writer', notifiedAt: iso(when + 2) });
  assert.ok(snapshot.board.recentEvents[0].id); assert.equal(snapshot.board.recentEvents[0].detail, 'done: ok [REDACTED]'); assert.equal(snapshot.board.recentEvents[0].type, 'released');
  await api('GET', url, undefined, 400);
  for (const invalid of ['', 'all', '*', '../foo', 'docs/writer', '..\\foo', 'schema-reviewer,docs-writer', 'worker', 'con']) await api('GET', url + '&agentId=' + encodeURIComponent(invalid), undefined, 400);
  await api('GET', url + `&agentId=${docs}&agentId=${review}`, undefined, 400);
  for (const invalid of ['0', '51', '1.5', '', '10&limit=11']) await api('GET', url + `&agentId=${docs}&limit=${invalid}`, undefined, 400);
  const result: HarnessWorklogResponse = await api('GET', url + '&agentId=' + review); noSecrets(result, docs, 'unknown pasted value', 'not-public');
  assert.equal(result.totalRounds, 13); assert.deepEqual(result.entries.map(e => e.roundNumber), [4, 5, 6, 7, 8, 9, 10, 11, 12, 13]);
  const one: HarnessWorklogResponse = await api('GET', url + `&agentId=${review}&limit=1`); assert.deepEqual(one.entries.map(e => e.roundNumber), [13]);
  assert.deepEqual(one.entries[0].commandsRun, [{ command: 'test [REDACTED]', exitCode: 0 }, { command: 'inspect', exitCode: null }]); assert.deepEqual(one.entries[0].filesChanged, ['schema.ts']);
  assert.deepEqual((await api('GET', url + '&agentId=missing-reviewer')).entries, []); assert.ok(!fs.existsSync(log('missing-reviewer')));
  // A selected read must not even open a sibling log; this one would fail the 4 MiB safety check.
  write(log(docs), 'x'.repeat(4 * 1024 * 1024 + 1)); assert.equal((await api('GET', url + '&agentId=' + review)).entries.length, 10);
  await api('GET', url + '&agentId=' + docs, undefined, 409);
  await api('DELETE', teamUrl, undefined, 204); assert.ok(fs.existsSync(path.join(team, '.bus.lock'))); assert.ok(!fs.existsSync(path.join(team, 'board.json')) && !fs.existsSync(path.join(team, 'messages.jsonl')));
  assert.deepEqual(fs.readdirSync(logs), ['notes.md']); assert.equal(read(other), JSON.stringify(entry(review, 1)));
  const cleared: HarnessBusSnapshot = await api('GET', teamUrl); assert.deepEqual(cleared.worklogAgents, []);
  assert.deepEqual(cleared.board, { potentialConflicts: [], activeNotices: [], queues: {}, pendingTurns: {}, recentEvents: [] });
});

test('linked worklogs and board paths fail closed before any bus clear writes', async () => {
  const team = path.join(process.env.PLUGIN_DATA = path.join(home, 'team-data'), 'bus', 'default'), dir = path.join(team, 'worklogs'), other = path.join(root, 'other');
  const message = path.join(team, 'messages.jsonl'), file = path.join(other, 'docs-writer.jsonl'); write(message, 'preserve messages'); write(file, 'outside the bus');
  const link = (at: string) => fs.symlinkSync(other, at, process.platform === 'win32' ? 'junction' : 'dir');
  for (const at of [dir, path.join(dir, 'docs-writer.jsonl'), path.join(team, 'board.json')]) {
    fs.mkdirSync(path.dirname(at), { recursive: true }); link(at);
    await api('GET', 'harness/bus', undefined, 409); await api('DELETE', 'harness/bus', {}, 409);
    if (at !== path.join(team, 'board.json')) await api('GET', 'harness/worklogs?agentId=docs-writer', undefined, 409);
    assert.equal(read(file), 'outside the bus'); assert.equal(read(message), 'preserve messages'); fs.unlinkSync(at);
  }
});

test('bus rejects traversal, oversized files, and linked team or file paths for reading and clearing', async () => {
  const data = process.env.PLUGIN_DATA = path.join(home, 'bus-fixture'), team = path.join(data, 'bus', 'default'), elsewhere = path.join(root, 'other');
  const message = path.join(elsewhere, 'messages.jsonl'); write(message, 'must not be read or erased'); fs.mkdirSync(path.dirname(team), { recursive: true });
  await api('GET', 'harness/bus?teamId=..%2Fescape', undefined, 400); await api('DELETE', 'harness/bus', { teamId: '..\\escape' }, 400);
  fs.symlinkSync(elsewhere, team, process.platform === 'win32' ? 'junction' : 'dir'); await api('GET', 'harness/bus', undefined, 409); await api('DELETE', 'harness/bus', {}, 409); assert.equal(read(message), 'must not be read or erased');
  fs.unlinkSync(team); fs.mkdirSync(team); write(path.join(team, 'messages.jsonl'), 'x'.repeat(4 * 1024 * 1024 + 1)); await api('GET', 'harness/bus', undefined, 409);
  fs.unlinkSync(path.join(team, 'messages.jsonl')); fs.symlinkSync(elsewhere, path.join(team, 'roster.json'), process.platform === 'win32' ? 'junction' : 'dir');
  await api('GET', 'harness/bus', undefined, 409); await api('DELETE', 'harness/bus', {}, 409); assert.equal(read(message), 'must not be read or erased');
});

test('MCP test checks the real server, all ten tools and enabled agent readiness without running an agent', async () => {
  const a = agent(); await api('PUT', 'harness', { agents: [a, agent({ id: 'quality-auditor', enabled: false, profileId: 'absent' })] });
  const result: HarnessTestResult = await api('POST', 'harness/test', {}); assert.equal(result.ok, true, result.error); assert.equal(result.preview, true); assert.equal(result.serverVersion, HARNESS_VERSION);
  assert.ok(result.handshakeLatencyMs !== undefined); assert.deepEqual(result.tools.sort(), toolNames); assert.equal(result.toolsCount, 10); assert.deepEqual(result.agents, [{ agentId: a.id, roleName: a.roleName, harnessType: a.harnessType,
    runtimeAvailable: true, workspace: a.workspace, workspaceExists: true, profileFound: true, ok: true }]);
  assert.ok(!fs.existsSync(harnessPaths().runtimeConfig)); assert.ok(!fs.existsSync(path.join(home, '.gemini')));
  const failed = agent({ id: 'quality-auditor', profileId: 'absent', workspace: path.join(home, 'missing') }); await api('PUT', 'harness', { agents: [a, failed] });
  const bad = await api('POST', 'harness/test', { agentId: failed.id }); assert.equal(bad.toolsCount, 10); assert.ok(!bad.ok && !bad.agents[0].workspaceExists && !bad.agents[0].profileFound); assert.equal(bad.agents.length, 1);
  const unavailable = await api('POST', 'harness/test', { pythonPath: path.join(home, 'missing', 'python') }); assert.ok(!unavailable.ok); assert.equal(unavailable.toolsCount, 0); assert.ok(unavailable.error);
});

test('dynamic-only readiness requires the v1.3.1 ten-tool handshake, a usable allowed runtime and a valid default workspace', async () => {
  const interpreter = (await get()).python.executable; assert.ok(interpreter);
  const before = process.env.PATH;
  try {
    process.env.PATH = path.join(home, 'empty-path');
    const check = (): Promise<HarnessTestResult> => api('POST', 'harness/test', { pythonPath: interpreter });
    await api('PUT', 'harness', { agents: [], allowedRuntimes: ['claude-code', 'astra-native'], defaultRuntime: 'claude-code', defaultWorkspace: home });
    const ok = await check(); assert.equal(ok.ok, true, ok.error); assert.equal(ok.serverVersion, '1.3.1-preview');
    assert.deepEqual(ok.agents, []); assert.equal(ok.toolsCount, 10); assert.deepEqual(ok.tools.sort(), toolNames);
    await api('PUT', 'harness', { allowedRuntimes: ['claude-code'] });
    const missingCli = await check(); assert.ok(!missingCli.ok); assert.equal(missingCli.toolsCount, 10); assert.match(missingCli.error!, /allowed.*runtime/i);
    const cli = path.join(home, '.local', 'bin', process.platform === 'win32' ? 'claude.exe' : 'claude'); write(cli, 'must never run'); fs.chmodSync(cli, 0o700);
    assert.ok((await check()).ok);
    await api('PUT', 'harness', { defaultWorkspace: path.join(home, 'missing'), agents: [agent({ harnessType: 'claude-code' })] });
    const missingDir = await check(); assert.equal(missingDir.ok, false); assert.match(missingDir.error!, /default workspace/i); assert.ok(missingDir.agents[0].ok);
  } finally { if (before === undefined) delete process.env.PATH; else process.env.PATH = before; }
});

test('GUI discovery finds Claude in home install directories without consulting host AppData or running a CLI', async () => {
  const envKeys = ['PATH', 'APPDATA', 'LOCALAPPDATA', 'USERPROFILE'] as const, env = { ...process.env };
  const win = process.platform === 'win32', exe = win ? 'claude.cmd' : 'claude';
  const detect = () => detectHarnessRuntimes({ available: true, meetsMinimum: true, executable: null, version: null });
  try {
    process.env.PATH = '.'; process.env.APPDATA = path.join(root, 'host-roaming'); process.env.LOCALAPPDATA = path.join(root, 'host-local'); process.env.USERPROFILE = path.join(root, 'host-home');
    for (const dir of [path.join(process.env.APPDATA, 'npm'), path.join(process.env.LOCALAPPDATA, 'Programs', 'claude'), path.join(process.env.USERPROFILE, '.local', 'bin')]) write(path.join(dir, exe), 'host CLI');
    assert.deepEqual(detect().map(r => r.name), ['Astra 内置原生', 'Claude Code', 'Codex', 'Gemini CLI', 'DeepSeek Harness', 'OpenCode']);
    assert.equal(detect().find(r => r.id === 'claude-code')!.available, false);
    const dirs = [path.join(home, '.local', 'bin'), path.join(home, '.claude', 'local'), ...(win ? [path.join(home, 'AppData', 'Roaming', 'npm'), path.join(home, 'AppData', 'Local', 'Programs', 'claude')] : [path.join(home, '.npm-global', 'bin')])];
    for (const dir of dirs) {
      const file = path.join(dir, exe); write(file, 'not an executable script'); fs.chmodSync(file, 0o700);
      assert.equal(detect().find(r => r.id === 'claude-code')!.executable, file); fs.unlinkSync(file);
    }
  } finally { for (const k of envKeys) { if (env[k] === undefined) delete process.env[k]; else process.env[k] = env[k]; } }
});

test('external runtime discovery checks executable files in absolute PATH entries without launching a command', () => {
  const prior = process.env.PATH, bin = path.join(root, 'bin'), ext = process.platform === 'win32' ? '.cmd' : '', file = path.join(bin, 'claude' + ext);
  write(file, 'not an executable script'); fs.chmodSync(file, 0o700); fs.mkdirSync(path.join(bin, 'codex' + ext));
  try {
    process.env.PATH = ['.', bin].join(path.delimiter); const runtimes = detectHarnessRuntimes({ available: false, meetsMinimum: false, executable: null, version: null });
    assert.deepEqual(runtimes.filter(r => r.available).map(r => r.id), ['claude-code']); assert.equal(runtimes.find(r => r.id === 'claude-code')?.executable, file);
    assert.deepEqual(runtimes.filter(r => r.supportsNativePeerTools).map(r => r.id), ['astra-native']);
  } finally { process.env.PATH = prior; }
});
