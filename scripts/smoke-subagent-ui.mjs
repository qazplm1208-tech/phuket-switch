// Run with system Node after npm run build. Real renderer, API and Python; fixture-only providers and homes.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { randomUUID } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';

const root = path.resolve(import.meta.dirname, '..'), secret = 'opaque-ui-only-credential-93', customBase = 'https://api.deepseek.com/v1';
const fixtureProxyPort = 31847, profileSecret = process.env.PHUKET_UI_FIXTURE_ID || randomUUID();
function seedAstraUsage(data, home) {
  const stamp = Date.now() / 1000, model = 'fixture-astra', sessionId = 'fixture-session';
  const snapshot = (dir, id, value) => {
    fs.mkdirSync(path.join(data, dir), { recursive: true });
    fs.writeFileSync(path.join(data, dir, `${id}.json`), JSON.stringify(value));
  };
  snapshot('sessions', sessionId, { session_id: sessionId, cwd: home, mode: 'readonly', reasoning_effort: 'high', model,
    protocol: 'openai-responses', profile: 'audit', turns: 4, last_input_tokens: 125000, max_context_tokens: 1000000, compactions: 1, chunk_compactions: 2,
    total_input_tokens: 200000, total_cached_tokens: 50000, total_output_tokens: 3500, total_reasoning_tokens: 350, updated_at: stamp });
  snapshot('workers', 'fixture-worker', { worker_id: 'fixture-worker', worker_name: 'fixture-review', session_id: sessionId,
    status: 'completed', profile: 'relay', model, api_format: 'openai-responses', steps_used: 3, elapsed_s: 2.5, started_at: stamp - 2.5, finished_at: stamp,
    usage: { input_tokens: 900, cached_tokens: 450, output_tokens: 100, reasoning_tokens: 20 } });
}
function seedHarnessBus(data, workspace) {
  const team = path.join(data, 'bus', 'default'), logs = path.join(team, 'worklogs');
  fs.mkdirSync(logs, { recursive: true }); fs.mkdirSync(workspace, { recursive: true });
  const backend = 'backend-api-dev', frontend = 'frontend-ui-dev', qa = 'qa-security-auditor', now = Date.now() / 1000;
  const roles = { [backend]: '后端接口工程师', [frontend]: '前端界面工程师', [qa]: '测试与安全审查员' };
  const roster = Object.fromEntries(Object.entries(roles).map(([id, role_name]) => [id, { agent_id: id, role_name, harness_type: 'astra-native', workspace,
    mode: id === qa ? 'readonly' : 'edit', status: id === backend ? 'running' : 'idle', updated_at: now }]));
  const other = path.join(data, 'bus', 'other-team'); fs.mkdirSync(other, { recursive: true });
  fs.writeFileSync(path.join(other, 'roster.json'), JSON.stringify({ [frontend]: roster[frontend] }));
  const write = (name, value) => fs.writeFileSync(path.join(team, name), JSON.stringify(value) + '\n');
  write('roster.json', roster);
  write('messages.jsonl', { id: 'query-contract', from_agent: frontend, from_role: roles[frontend], to_agent: backend, kind: 'contract_query',
    subject: 'fixture-schema-contract', body: `请确认响应格式 ${secret}`, created_at: now });
  write('board.json', {
    potential_conflicts: [{ resource: 'npm-build', description: '共用构建目录', match_keywords: ['npm run build'] }],
    active_notices: { 'npm-build': { notice_id: 'active-build', holder_agent: backend, holder_role: roles[backend], command_summary: 'build-fixture-api', executed: false, posted_at: now } },
    queues: { 'npm-build': [frontend, qa].map((agent_id, i) => ({ agent_id, role_name: roles[agent_id], command_summary: 'npm run build', enqueued_at: now + i })) },
    pending_turns: { 'dev-port': { agent_id: qa, role_name: roles[qa], notified_at: now } },
    recent_events: [{ event: 'enqueued', resource: 'npm-build', agent_id: frontend, queue_position: 1, created_at: now }],
  });
  for (const agent_id of [backend, frontend]) {
    const rounds = agent_id === backend ? [1, 2] : [1];
    const rows = rounds.map(n => JSON.stringify({ id: `${agent_id}-${n}`, agent_id, role_name: roles[agent_id], round_number: n, harness_type: 'astra-native', workspace,
      model: 'fixture-model', status: 'completed', task_summary: `task-${agent_id}-${n}`, how_implemented: `implementation-${agent_id}-${n} ${profileSecret}`,
      files_changed: [`${agent_id}.ts`], commands_run: [{ command: `fixture-check --token ${secret}`, exit_code: 0 }], created_at: now + n }));
    fs.writeFileSync(path.join(logs, `${agent_id}.jsonl`), rows.join('\n') + '\n');
  }
}
function seedProxyUsage(db) {
  const base = { createdAt: new Date().toISOString(), appType: 'codex', protocol: 'openai-responses', providerId: null,
    model: 'requested-model', effectiveModel: 'proxy-model', statusCode: 200, latencyMs: 100, failoverCount: 0 };
  db.addLog({ ...base, id: 'legacy', appType: 'claude-desktop', model: 'legacy-model', effectiveModel: '', statusCode: 502, totalTokens: 77 });
  db.addLog({ ...base, id: 'without-cache', inputTokens: 80, outputTokens: 10 });
  db.addLog({ ...base, id: 'reported', appType: 'claude', translatedFrom: 'anthropic-messages', inputTokens: 120, cachedTokens: 60, outputTokens: 20, ttftMs: 8 });
  db.addLog({ ...base, id: 'miss', appType: 'deepseek-harness', translatedFrom: 'anthropic-messages', inputTokens: 40, cachedTokens: 0, outputTokens: 5 });
}
function accountUsageFixture(url, reads) {
  const start = url.searchParams.get('start_date'), end = url.searchParams.get('end_date');
  const days = 1 + (Date.parse(end) - Date.parse(start)) / 86400000;
  const sample = { requests: 12, input_tokens: 300, cache_read_tokens: 100, cache_creation_tokens: 10, output_tokens: 60, actual_cost: 3.25 };
  switch (url.pathname) {
    case '/api/v1/usage/dashboard/stats': return { total_requests: 42, today_requests: 12, total_tokens: 460, today_tokens: 120,
      total_input_tokens: 300, total_cache_read_tokens: 100, total_actual_cost: 12.5, today_actual_cost: 3.25 };
    case '/api/v1/usage/dashboard/trend': return { trend: [{ ...sample, date: start }] };
    case '/api/v1/usage/dashboard/models':
      reads.set(days, (reads.get(days) ?? 0) + 1);
      return { models: [{ ...sample, model: `account-${days}d` }] };
    case '/api/v1/usage': return { items: [18, 19].map(id => ({ id, api_key_id: id, model: 'account-call', input_tokens: 25,
      output_tokens: 10, duration_ms: 60, actual_cost: 0.12, created_at: `${end}T12:00:00Z` })) };
    default: return {};
  }
}
async function host() {
  // A single per-run directory, including Chromium's home and both buses; no shared preview server or scratch parent.
  const temp = fs.mkdtempSync(path.join(root, '.subagent-ui-'));
  try { await exercise(temp); }
  finally { fs.rmSync(temp, { recursive: true, force: true, maxRetries: 6, retryDelay: 150 }); }
}
async function exercise(temp) {
  const home = path.join(temp, 'user'), data = path.join(temp, 'plugin-data');
  for (const key of Object.keys(process.env)) if (key.startsWith('ASTRA_')) delete process.env[key];
  Object.assign(process.env, { PHUKET_SWITCH_USER_HOME: home, PHUKET_SWITCH_HOME: path.join(temp, 'db'), PLUGIN_DATA: data, PHUKET_HARNESS_DATA: path.join(home, 'harness-data'),
    TMP: temp, TEMP: temp, TMPDIR: temp, PYTHONUTF8: '1', PYTHONDONTWRITEBYTECODE: '1', ASTRA_API_KEY: 'fixture-env-token' });
  fs.mkdirSync(path.join(home, '.cursor'), { recursive: true });
  seedAstraUsage(data, home);
  const usageReads = new Map();
  const { createRuntime, createManagementApp } = await import('../dist/server/app.js');
  // Gemini is deliberately first: native group defaults must not depend on catalog order.
  const group = { id: 124, name: '测试 Gemini 分组', platform: 'gemini', status: 'active', models: ['gemini-2.5-pro', 'gemini-2.5-flash', 'gemini-9-image', 'gemini-8-flash-lite', 'gemini-other'].map(name => ({ name })) };
  const groups = [group, { id: 106, name: '受限 Claude', platform: 'anthropic', status: 'active', operating_access: { allowed: false } },
    { id: 107, name: 'Claude', platform: 'anthropic', status: 'active' }, { id: 65, name: 'GPT', platform: 'openai', status: 'active' },
    { id: 800, name: '反重力', platform: 'antigravity', status: 'active' }, { id: 127, name: 'DeepSeek', platform: 'deepseek', status: 'active' },
    { id: 128, name: 'Grok', platform: 'xai', status: 'active' }];
  const exampleKey = { id: 18, name: '测试密钥', key: 'fixture-group-credential', status: 'active', group_id: 124 };
  const keys = [exampleKey, { ...exampleKey, id: 19, status: 'inactive' }];
  const runtime = createRuntime({ directBypass: { systemRoute: true }, fetch: async (u, init) => {
    const url = new URL(String(u)); let value = {};
    if (url.hostname === 'catalog.invalid') { assert.ok(new Headers(init.headers).get('authorization') === 'Bearer fixture-provider-credential', 'catalog fixture authorization'); return Response.json({ data: [] }); }
    if (url.href === customBase + '/models') { assert.ok(new Headers(init.headers).get('authorization') === `Bearer ${secret}`, 'custom fixture authorization'); return Response.json({ data: [] }); }
    assert.equal(url.origin, 'https://ai.pukitcore.com');
    value = accountUsageFixture(url, usageReads);
    if (url.pathname.endsWith('/model-plaza') || url.pathname.endsWith('/groups/available')) value = groups;
    if (url.pathname.endsWith('/keys')) {
      if (init.method === 'POST') {
        const { name, group_id } = JSON.parse(init.body); assert.equal(group_id, group.id);
        const id = 18 + keys.length;
        value = { id, name, group_id, key: `fixture-issued-${id}`, status: 'active' };
        keys.unshift({ ...value, key: '****' }); // Only the issue response contains the full new key.
      } else value = { items: keys, total: keys.length };
    }
    if (url.pathname.endsWith('/auth/me')) value = { id: 221, email: 'desktop@example.invalid', balance: 82.5, total_recharged: 95 };
    return Response.json({ data: value });
  } });
  runtime.db.createProvider({ name: '测试供应商', appType: 'codex', protocol: 'openai-responses', baseUrl: 'https://catalog.invalid/v1', apiKey: 'fixture-provider-credential', model: 'provider-model', availableModels: ['provider-other'] });
  const server = http.createServer(createManagementApp(undefined, runtime));
  runtime.db.setState('proxySettings', { ...runtime.db.state('proxySettings'), port: fixtureProxyPort });
  const requests = {}, tests = [], worklogReads = []; let lastPath = '(no requests)';
  server.prependListener('request', req => { const route = req.url; lastPath = route.split('?')[0];
    if (lastPath === '/api/harness/worklogs') worklogReads.push(Object.fromEntries(new URL(route, 'http://localhost').searchParams));
    if (!(req.method === 'PUT' && route === '/api/harness') && !['/api/subagent/apply','/api/subagent/preview-diff','/api/subagent/test','/api/harness/preview-diff','/api/harness/apply'].includes(route)) return;
    let body = ''; req.on('data', b => body += b); req.on('end', () => { const data = JSON.parse(body); if (route === '/api/subagent/test') tests.push(data); else requests[route] = data; }); });
  let child;
  try {
    seedProxyUsage(runtime.db);
    await runtime.directBypass.updateConfig({ interfaceName: 'Fixture Ethernet' }); // Saved adapter is offline in this fixture.
    server.listen(0, '127.0.0.1'); await once(server, 'listening');
    const env = { ...process.env, PHUKET_UI_FIXTURE_ID: profileSecret, PHUKET_UI_TEST_ORIGIN: `http://127.0.0.1:${server.address().port}` }; delete env.ELECTRON_RUN_AS_NODE;
    child = spawn(createRequire(import.meta.url)('electron'), [`--user-data-dir=${path.join(temp, 'chromium')}`, '--no-proxy-server', '--disable-background-networking', import.meta.filename], { env, stdio: 'inherit', windowsHide: true });
    const timer = setTimeout(() => { console.error('UI smoke timed out; last request:', lastPath); child.kill(); }, 90000);
    try { assert.equal((await once(child, 'exit'))[0], 0); } finally { clearTimeout(timer); }
    assert.ok(usageReads.get(1) >= 1 && usageReads.get(7) >= 1 && usageReads.get(30) >= 2, 'dated dashboards and manual refresh reached the upstream');
    assert.ok(isDeepStrictEqual(requests['/api/subagent/apply'], requests['/api/subagent/preview-diff']), 'preview and apply use identical snapshots');
    assert.equal(requests['/api/subagent/apply'].enableChunkCompaction, false);
    assert.equal(requests['/api/subagent/apply'].compactTriggerPct, 75); assert.equal(requests['/api/subagent/apply'].compactKeepRecentGroups, 0);
    assert.ok(isDeepStrictEqual(requests['/api/harness/apply'], requests['/api/harness/preview-diff']), 'Harness confirmation writes the previewed snapshot');
    assert.ok(requests['/api/harness'] && !Object.hasOwn(requests['/api/harness'], 'agents') && !Object.hasOwn(requests['/api/harness/apply'], 'agents'), 'saving and deploying dynamic settings do not overwrite a legacy roster');
    assert.deepEqual(requests['/api/harness/apply'].targets, ['cursor']);
    assert.deepEqual(worklogReads, [{ teamId: 'default', agentId: 'backend-api-dev', limit: '15' }], 'only one explicitly selected agent was fetched');
    console.log('Harness preview passed: 10-tool handshake, Cursor coexistence, scoped bus clear, FIFO board, one redacted agent log request, and preview/apply parity.');
    const applied = requests['/api/subagent/apply'], customTests = tests.filter(t => t.baseUrl === customBase);
    assert.ok(applied.apiKey === secret); assert.equal(applied.model, 'my-custom:8b'); assert.equal(applied.baseUrl, customBase);
    assert.deepEqual(applied.profiles.map(p => p.id), ['gemini','relay','audit']);
    const [team, relay, audit] = applied.profiles;
    assert.equal(team.groupId, group.id); assert.ok(!('apiKey' in team) && !('phuketKeyId' in team) && !('autoCreatePhuketKey' in team));
    assert.deepEqual(team.models, group.models.map(m => m.name)); assert.ok(relay.providerId && !('apiKey' in relay));
    assert.deepEqual(relay.models, ['provider-model','provider-other']);
    assert.ok(audit.apiKey === profileSecret && !('providerId' in audit) && !('groupId' in audit)); assert.deepEqual(audit.models, ['audit-main','audit-alt','audit-qa']);
    assert.ok(isDeepStrictEqual(tests.filter(t => t.profileId), [{ profileId: 'relay', testUpstream: true }]));
    assert.deepEqual(customTests.map(t => t.testUpstream), [false, true, true]);
    assert.ok(!Object.hasOwn(customTests[0], 'apiKey')); assert.ok(customTests.slice(1).every(t => t.apiKey === secret));
    for (const r of [applied, ...customTests]) for (const field of ['providerId','groupId','phuketKeyId','autoCreatePhuketKey','keepExistingKey']) assert.ok(!Object.hasOwn(r, field));
    assert.equal(runtime.db.state('subagent').keySource, 'manual');
    const imported = runtime.db.providers().filter(p => p.phuketGroupId === group.id);
    assert.equal(imported.length, 4);
    for (const [name, app, key] of [['Claude form', 'claude', exampleKey.key], [exampleKey.name, 'claude', exampleKey.key],
      ['Harness form', 'deepseek-harness', 'fixture-issued-20'], ['Harness issued', 'deepseek-harness', 'fixture-issued-21']]) {
      const p = imported.find(p => p.name === name); assert.ok(p, name); assert.equal(p.appType, app); assert.ok(p.apiKey === key, 'expected fixture credential');
      assert.equal(p.protocol, app === 'claude' ? 'anthropic-messages' : 'gemini-native');
      assert.equal(p.baseUrl, 'https://ai.pukitcore.com'); assert.equal(p.model, 'gemini-2.5-pro');
      if (app === 'claude') assert.deepEqual(p.claudeModelMap, { opus: p.model, sonnet: p.model, defaultModel: p.model, haiku: 'gemini-2.5-flash' });
    }
    assert.deepEqual(runtime.db.state('directBypass'), { enabled: false, mode: 'skip-proxy', interfaceName: 'Fixture Ethernet',
      dnsServers: ['192.0.2.53', '2001:db8::53'], applyToSubagent: false });
  } finally {
    if (child && child.exitCode === null && !child.killed) child.kill();
    server.closeAllConnections(); await new Promise(resolve => server.close(resolve)); await runtime.close();
  }
}
async function renderer({ app, BrowserWindow, session }) {
  const mac = process.platform === 'darwin';
  const nicField = mac ? '物理网卡（Wi-Fi / 有线网卡）' : '物理网卡';
  const origin = process.env.PHUKET_UI_TEST_ORIGIN; assert.ok(origin && process.env.PHUKET_SWITCH_USER_HOME);
  await app.whenReady(); session.defaultSession.webRequest.onBeforeRequest((d, cb) => cb({ cancel: !d.url.startsWith(origin + '/') }));
  const w = new BrowserWindow({ show: false, width: 1060, height: 820, webPreferences: { sandbox: true, nodeIntegration: false, contextIsolation: true } });
  const errors = [];
  w.webContents.on('console-message', event => {
    if ([secret, profileSecret, 'fixture-env-token', 'fixture-provider-credential'].some(k => event.message.includes(k))) errors.push('Fixture credential reached the renderer console.');
    if (event.level === 'error') errors.push(event.message);
  });
  w.webContents.on('render-process-gone', (_event, details) => errors.push(`Renderer exited: ${details.reason}`));
  const js = code => w.webContents.executeJavaScript(code), wait = async (code, what) => { for (let i=0;i<240;i++) { if (await js(code)) return; await delay(40); } throw Error('UI timeout: ' + what); };
  async function claudeInstallations() {
    const { cliPaths } = await import('../dist/server/configFiles.js');
    const { claude, claudeDesktopMeta } = cliPaths();
    const dir = path.dirname(claude);
    const seed = file => { fs.mkdirSync(path.dirname(file), { recursive: true }); fs.writeFileSync(file, '{}'); };
    async function check(prefix) {
      await w.loadURL(origin + '/');
      const button = "[...document.querySelectorAll('.client-switch button')].find(b=>b.textContent==='Claude')";
      await wait(`!!(${button})`, 'Claude client button'); await js(`${button}.click()`);
      await wait(`document.querySelector('.hub .footnote')?.textContent.startsWith(${JSON.stringify(prefix)})`, prefix);
    }
    await check('默认写入 Claude Code CLI');
    seed(claude); await check('已检测 Claude Code CLI。');
    fs.renameSync(dir, dir + '-fixture');
    seed(claudeDesktopMeta); await check('已检测 Claude Desktop');
    fs.renameSync(dir + '-fixture', dir); await check('已检测 Claude Code CLI + Claude Desktop');
  }
  async function page() {
    await w.loadURL(origin + '/subagent'); await wait("document.querySelectorAll('.subagent-harness').length === 9", 'nine targets');
    await js(`addEventListener('error', e => console.error('Page error:', e.message));
      addEventListener('unhandledrejection', e => console.error('Unhandled rejection:', e.reason));
      window.btn = (s, parent=document) => [...parent.querySelectorAll('button')].find(x=>x.textContent.trim()===s);
      window.field = (name, parent=document) => [...parent.querySelectorAll('.field')].find(l=>l.querySelector('span')?.textContent===name)?.querySelector('input,select,textarea');
      window.pfield = name => field(name, document.querySelector('.subagent-profile-body'));
      window.card = id => [...document.querySelectorAll('.subagent-profile-card')].find(el => el.querySelector('.subagent-profile-info code')?.textContent==='profile="'+id+'"');
      window.setValue = (el,v) => { Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el),'value').set.call(el,v);el.dispatchEvent(new Event(el.tagName==='SELECT'?'change':'input',{bubbles:true})); };
      window.setField = (name,v) => setValue(field(name),v);
      Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async s=>{window.copied=s}}});void 0`);
  }
  const click = name => js(`btn(${JSON.stringify(name)}).click()`), set = (name,v) => js(`setField(${JSON.stringify(name)},${JSON.stringify(v)})`);
  const pset = (name,v) => js(`setValue(pfield(${JSON.stringify(name)}),${JSON.stringify(v)})`);
  const leaks = async () => { assert.ok(!await js(`[document.documentElement.outerHTML, JSON.stringify(localStorage), JSON.stringify(sessionStorage)].some(s => ${JSON.stringify([secret, profileSecret])}.some(key => s.includes(key)))`), 'credentials stay out of HTML and browser storage'); };
  async function addProfiles() {
    const id = '分组标识 (profile ID)', url = '接口 Base URL', footer = "document.querySelector('.subagent-footer-state').textContent";
    await click('从 PhuketAI 分组添加');
    assert.ok(await js("pfield('推理分组').value==='124' && pfield('分组密钥').value==='auto' && pfield('默认模型').value==='gemini-2.5-pro' && pfield('可选模型目录').value.includes('gemini-other') && !!card('gemini')"));
    const groupUrl = await js("pfield('接口 Base URL').value");
    await pset(url, 'https://changed.invalid/v1'); assert.ok(await js("pfield('分组新密钥')?.type==='password' && btn('预览变更 Diff').disabled"));
    await pset('分组新密钥', profileSecret); await pset(url, 'https://second.invalid/v1'); assert.ok(await js("pfield('分组新密钥').value===''"));
    await pset(url, groupUrl); assert.ok(await js("!pfield('分组新密钥')"));
    await click('从已有供应商添加'); assert.ok(await js("pfield('默认模型').value==='provider-model' && pfield('可选模型目录').value.includes('provider-other')"));
    await pset(id, 'GEMINI'); assert.ok(await js(`btn('预览变更 Diff').disabled && ${footer}.includes('不能重复')`));
    await pset(id, 'Default'); assert.ok(await js(`btn('预览变更 Diff').disabled && ${footer}.includes('default')`));
    await pset(id, 'relay'); await pset(url, 'https://changed.invalid/v1'); assert.ok(await js("pfield('分组新密钥')?.type==='password'"));
    await pset(url, 'https://catalog.invalid/v1');
    await click('手动自定义分组'); await pset(id,'audit'); await pset('显示名称','复核组'); await pset(url,'https://review.invalid/v1');
    await pset('默认模型','audit-main'); await pset('分组 API 密钥', profileSecret);
    await js(`document.querySelector('.subagent-profile-body [aria-label="显示分组 API 密钥"]').click()`); await leaks();
    await pset('可选模型目录','invalid model'); assert.ok(await js(`btn('预览变更 Diff').disabled && ${footer}.includes('有效模型标识')`));
    await pset('可选模型目录',Array.from({ length: 100 }, (_,i) => 'm'+i).join(',')); assert.ok(await js(`btn('预览变更 Diff').disabled && ${footer}.includes('100')`));
    await pset('可选模型目录','audit-alt, audit-qa\naudit-alt'); await pset('默认推理强度','medium'); await pset('上下文上限（词元）','5711');
    assert.ok(await js(`btn('预览变更 Diff').disabled && ${footer}.includes('5,712')`)); await js("btn('400K', card('audit')).click()");
    await pset('用途说明（给主模型参考，可选）','PHUKET_SWITCH_SUBAGENT_TEST'); assert.ok(await js("btn('预览变更 Diff').disabled")); await pset('用途说明（给主模型参考，可选）','代码审查');
    await js("card('audit').querySelector('[role=switch]').click()"); assert.ok(await js("document.querySelector('.subagent-profiles').textContent.includes('已启用 2 / 3')"));
    await js("card('audit').querySelector('[role=switch]').click()");
    await click('手动自定义分组'); await js("document.querySelector('.subagent-profile-card:last-child [aria-label^=删除]').click()");
    assert.ok(await js("document.querySelectorAll('.subagent-profile-card').length===3 && !btn('预览变更 Diff').disabled")); await leaks();
  }
  const probe = async () => {
    await js("document.querySelector('.subagent-test-actions input').click()"); await click('验证子代理');
    await wait("document.querySelector('.subagent-result')?.textContent.includes('模型列表可访问')", 'model discovery');
  };
  async function harnessPreview() {
    const home = process.env.PHUKET_SWITCH_USER_HOME, data = process.env.PHUKET_HARNESS_DATA;
    assert.equal(data, path.join(home, 'harness-data'));
    const workspace = path.join(home, 'worktrees', 'backend-api-dev'); seedHarnessBus(data, workspace);
    const { subagentPaths, harnessPaths } = await import('../dist/server/configFiles.js');
    const mcpFile = subagentPaths().cursorMcp, readServers = () => JSON.parse(fs.readFileSync(mcpFile, 'utf8')).mcpServers;
    const existing = readServers()['gpt-astra-subagent']; assert.ok(existing && !readServers()['phuket-harness'], 'pre-existing Cursor Subagent deployment');
    const nav = p => js(`document.querySelector('.sidebar a[href="${p}"]').click()`);
    const cursor = `document.querySelector('.harness-view [aria-label="选择 Cursor"]')`, pane = "document.querySelector('.harness-monitor [role=tabpanel]')";
    const deploy = "btn('部署预览版到所选客户端（1）')";
    await nav('/harness'); await wait("location.pathname==='/harness' && document.querySelectorAll('.harness-view .subagent-harness').length===9", 'independent Harness page');
    assert.ok(await js(`document.querySelector('.sidebar a[href="/harness"][aria-current=page] .nav-preview-badge').textContent==='预览版' && document.querySelectorAll('main h1').length===1 && document.querySelector('h1 .badge.amber').textContent==='预览版'`));
    assert.deepEqual(await js("[...document.querySelectorAll('.harness-runtimes code')].map(el=>el.textContent)"), ['astra-native','claude-code','codex','gemini-cli','deepseek-harness','opencode']);
    const runtimeLabel = '默认子代理运行器', runtimeSwitch = name => `document.querySelector('.harness-runtimes [aria-label="允许 ${name}"]')`;
    const flip = name => js(`${runtimeSwitch(name)}.click()`);
    assert.ok(await js(`!document.querySelector('.harness-view').textContent.includes('职能子代理列表') && ![...document.querySelectorAll('.harness-view button')].some(b=>/后端接口工程师|前端界面工程师|测试与安全审查员|自定义职能代理/.test(b.textContent))`), 'no static role presets');
    assert.ok(await js(`document.querySelector('.harness-runtimes').closest('section').querySelector('h2').textContent.includes('含 Claude Code') && ${runtimeSwitch('Claude Code')}.closest('li').querySelector('code').textContent==='claude-code' && field('${runtimeLabel}').querySelector('[value="claude-code"]').textContent==='Claude Code (claude-code)'`));
    assert.ok(await js(`(() => {const paths=document.querySelector('[aria-label="选择 Claude（CLI / 桌面端）"]').closest('li').querySelector('.subagent-paths');return paths.textContent.includes('Claude Code CLI 配置') && paths.textContent.includes('同步写入 · Claude Desktop 配置') && !!document.querySelector('[aria-label="选择 Antigravity（反重力）"]')})()`));
    await set(runtimeLabel, 'claude-code'); await flip('Claude Code');
    assert.ok(await js(`field('${runtimeLabel}').value==='astra-native' && !field('${runtimeLabel}').querySelector('[value="claude-code"]')`), 'disabling the default chooses the first remaining runtime');
    for (const name of ['Codex', 'Gemini CLI', 'DeepSeek Harness', 'OpenCode']) await flip(name);
    assert.ok(await js(`${runtimeSwitch('Astra 内置原生')}.disabled && field('${runtimeLabel}').options.length===1`), 'last runtime cannot be disabled');
    await flip('Claude Code'); await set(runtimeLabel, 'claude-code'); await set('默认工作区模式', 'worktree'); await set('默认执行模式', 'readonly'); await set('默认基础工作区', workspace);

    const noteLabel = '模型/分组说明（可选）', auditNote = `document.querySelector('.harness-models li[aria-label$=" · audit"] input')`;
    const scrubbedNote = '擅长复核契约 [REDACTED]';
    assert.deepEqual(await js("[...document.querySelectorAll('.harness-profile-list .badge code')].map(el=>el.textContent)"), ['default','gemini','relay','audit']);
    assert.ok(await js(`document.querySelector('.harness-models h2').textContent==='可用模型与说明' && document.querySelector('.harness-models').textContent.includes('Gemini 原生') && ${auditNote}.placeholder==='代码审查' && !${auditNote}.value && ${auditNote}.maxLength===200`));
    await js(`${cursor}.click()`); await set(noteLabel, 'PHUKET_SWITCH_NOTE');
    assert.ok(await js(`document.querySelector('.subagent-footer-state').textContent.includes('模型说明') && btn('仅保存配置').disabled && btn('预览变更 Diff').disabled && ${deploy}.disabled`));
    await set(noteLabel, ' '); // Whitespace-only notes should not create an override.
    await click('补充指定单个模型说明'); await set('模型标识', 'constructor');
    assert.ok(await js("field('单个模型说明（可选）').disabled"));
    await set('模型标识', 'temporary-model'); await set('单个模型说明（可选）', '临时说明'); await js("document.querySelector('[aria-label=删除单个模型说明]').click()");
    await click('audit-alt'); await set('单个模型说明（可选）', '按需复核');
    await js(`setValue(${auditNote}, ${JSON.stringify('擅长复核契约 ' + profileSecret)})`);
    await click('预览变更 Diff'); await wait(`document.querySelector('dialog .diff-grid') && document.querySelector('dialog').textContent.includes('${scrubbedNote}')`, 'unsaved note is scrubbed in the diff');
    assert.ok(!await js(`document.querySelector('dialog').outerHTML.includes(${JSON.stringify(profileSecret)})`), 'diff does not expose the pasted fixture key'); await click('取消');
    await click('构建打包 (npm-build)'); await set('资源标识', 'fixture-build-lock'); await set('冲突原因', '共用构建输出目录'); await set('匹配命令关键词', 'npm run build, vite build');
    await js(`${cursor}.click()`); assert.ok(await js("btn('预览变更 Diff').disabled && !btn('仅保存配置').disabled"));
    await click('仅保存配置'); await wait("document.querySelector('.toast-stack').textContent.includes('Harness 配置已保存')", 'save without targets');
    await wait(`${auditNote}.value==='${scrubbedNote}'`, 'saved model note is redacted'); await leaks();
    assert.ok(await js(`fetch('/api/harness').then(r=>r.json()).then(({config:c})=>c.modelNotes.audit==='${scrubbedNote}' && c.modelNotes['audit-alt']==='按需复核' && Object.keys(c.modelNotes).length===2 && !c.agents.length && c.defaultRuntime==='claude-code')`), 'public saved status contains only the two nonempty annotations and no static agents');
    assert.ok(!readServers()['phuket-harness'] && !fs.existsSync(harnessPaths().runtimeConfig), 'save does not deploy');
    await click('验证 Harness'); await wait("document.querySelector('.harness-test-result')?.textContent.includes('MCP 握手成功')", 'real Harness handshake');
    assert.ok(await js(`(() => {const r=document.querySelector('.harness-test-result');return r.querySelectorAll('.tags code').length===10 && ['10 个','1.3.1-preview','harness_read_worklogs','harness_board_status','动态派单模式就绪'].every(t=>r.textContent.includes(t)) && !r.querySelector('tbody')})()`), 'v1.3.1 dynamic-only handshake');
    await js(`${cursor}.click()`); await click('预览变更 Diff'); await wait("document.querySelector('dialog .diff-grid') && document.querySelector('dialog').textContent.includes('harness.json')", 'Harness diff'); await leaks();
    assert.ok(await js("document.querySelector('dialog').textContent.includes('[REDACTED]') && document.querySelector('dialog').textContent.includes('phuket-harness')"));
    assert.ok(!readServers()['phuket-harness'], 'preview does not deploy');
    await click('确认并写入'); await wait(`!document.querySelector('dialog[open]') && ${cursor}.closest('li').textContent.includes('已部署 · 2 个运行器')`, 'confirmed Harness deployment');
    const hosts = readServers(); assert.ok(isDeepStrictEqual(hosts['gpt-astra-subagent'], existing), 'Subagent MCP entry unchanged');
    assert.equal(hosts['phuket-harness']?.env.HARNESS_CONFIG_FILE, harnessPaths().runtimeConfig);
    const deployed = JSON.parse(fs.readFileSync(harnessPaths().runtimeConfig, 'utf8'));
    assert.deepEqual(deployed.agents, []); assert.deepEqual(deployed.allowed_runtimes, ['astra-native', 'claude-code']);
    assert.deepEqual([deployed.default_runtime, deployed.default_workspace_mode, deployed.default_mode, deployed.default_workspace], ['claude-code','worktree','readonly',workspace]);
    assert.ok(isDeepStrictEqual(deployed.model_notes, { audit: scrubbedNote, 'audit-alt': '按需复核' }), 'private config only stores scrubbed model notes');
    assert.equal(deployed.default_conflict_resources[0].resource, 'fixture-build-lock');
    assert.deepEqual(deployed.default_conflict_resources[0].match_keywords, ['npm run build', 'vite build']);
    await js(`document.querySelector('[aria-label="Cursor 配置片段"]').click()`); await wait("document.querySelectorAll('dialog .subagent-snippet').length===2", 'Harness snippets'); await leaks();
    await js(`document.querySelector('[aria-label="复制Harness 分工规则"]').click()`);
    assert.ok(await js(`window.copied.includes('harness_read_worklogs') && !${JSON.stringify([secret, profileSecret])}.some(k=>window.copied.includes(k))`));
    await js("document.querySelector('dialog [aria-label=关闭]').click()");
    await click('单代理轮次实现记录'); await wait(`field('查阅代理')?.options.length===3 && ${pane}.textContent.includes('按需单代理查阅')`, 'worklog summaries only');
    assert.ok(await js(`!${pane}.textContent.includes('implementation-') && !field('查阅代理').value`));
    await set('查阅代理', 'backend-api-dev'); await wait(`${pane}.textContent.includes('implementation-backend-api-dev-2 [REDACTED]')`, 'selected worklog redacted');
    assert.deepEqual(await js("[...document.querySelectorAll('.harness-rounds h4')].map(el=>el.textContent)"), ['task-backend-api-dev-1','task-backend-api-dev-2']);
    assert.ok(await js(`${pane}.textContent.includes('退出码 0') && !${pane}.textContent.includes('implementation-frontend-ui-dev')`)); await leaks();
    await set('团队', 'other-team'); await wait(`${pane}?.textContent.includes('当前团队暂无轮次记录') && !document.querySelector('.harness-rounds')`, 'team selection hides old details');
    await click('清空当前团队数据'); await wait("!!btn('确认清空')", 'clear only the other team'); await click('确认清空');
    await wait("document.querySelector('.toast-stack').textContent.includes('当前团队数据已清空')", 'clear confirmed');
    assert.deepEqual(JSON.parse(fs.readFileSync(path.join(data, 'bus', 'other-team', 'roster.json'), 'utf8')), {});
    await set('团队', 'default'); await click('点对点通信总线'); await wait(`${pane}?.textContent.includes('fixture-schema-contract')`, 'fixture message');
    assert.ok(await js(`${pane}.textContent.includes('契约询问') && ${pane}.textContent.includes('请确认响应格式 [REDACTED]') && ${pane}.querySelectorAll('tbody tr').length===3`)); await leaks();
    await click('防冲突留言板'); await wait(`${pane}?.textContent.includes('build-fixture-api')`, 'active build notice');
    assert.ok(await js(`${pane}.textContent.includes('[到号待认领]') && ${pane}.textContent.includes('enqueued')`));
    assert.deepEqual(await js(`[...${pane}.querySelector('ol').children].map(li=>li.querySelector('code').textContent)`), ['frontend-ui-dev','qa-security-auditor']);
    const [width, height] = w.getContentSize(); w.setContentSize(440, 700);
    await wait('innerWidth===440', 'narrow Harness layout');
    assert.ok(await js(`(() => {const a=document.querySelector('.sidebar a[href="/harness"]'), b=a.querySelector('em').getBoundingClientRect(), r=a.getBoundingClientRect();return b.width>0 && b.left>=r.left && b.right<=r.right && b.bottom<=r.bottom && [...document.querySelectorAll('main,.harness-panel')].every(el=>el.scrollWidth<=el.clientWidth+1)})()`), 'narrow Harness panels and visible sidebar pill');
    w.setContentSize(width, height); await leaks();
    await js(`document.querySelector('[aria-label="移除 Cursor"]').click()`); await wait("!!btn('确认移除')", 'confirm single Harness removal'); await click('取消');
    assert.ok(readServers()['phuket-harness']); await click('移除全部已部署'); await click('确认移除');
    await wait(`!document.querySelector('dialog[open]') && !btn('移除全部已部署') && !${cursor}.checked`, 'removed only Harness');
    const remaining = readServers(); assert.ok(!remaining['phuket-harness'] && isDeepStrictEqual(remaining['gpt-astra-subagent'], existing), 'Harness removal leaves original Subagent intact');
    assert.equal(errors.length, 0, 'no Harness renderer errors');
    await nav('/subagent'); await wait("!!card('relay') && document.querySelectorAll('.subagent-harness .badge.good').length===3", 'original Subagent deployment preserved');
    await js("document.querySelector('.subagent-fields details:not([open]) summary')?.click()");
  }
  async function titlebarLayouts() {
    w.setContentSize(920, 700);
    for (const platform of ['win32', 'darwin']) {
      // Exercise the actual Titlebar branches without exposing Electron IPC to the fixture page.
      await js(`window.phuketDesktop = { isElectron: true, platform: '${platform}', onMaximizeChange: () => () => {}, isMaximized: async () => false }; btn('Claude', document.querySelector('.client-switch')).click()`);
      await wait(`innerWidth===920 && document.querySelector('.titlebar').classList.contains('platform-mac')===${platform === 'darwin'} && !!document.querySelector('.window-buttons')===${platform === 'win32'}`, `${platform} titlebar`);
      assert.ok(await js(`(() => {
        const header=document.querySelector('.titlebar'), rect=el=>el.getBoundingClientRect(), buttons=[...header.querySelectorAll('.client-switch button')];
        const first=rect(buttons[0]), last=rect(buttons.at(-1));
        return first.left>=rect(header.querySelector('.brand')).right && last.right<=rect(header.querySelector('.title-actions')).left &&
          header.scrollWidth<=header.clientWidth && buttons.every((b,i)=>b.clientWidth>=b.scrollWidth && rect(b).width>0 && rect(b).top===first.top && (!i || rect(b).left>=rect(buttons[i-1]).right));
      })()`), `${platform}: six unobstructed client buttons at 920px`);
    }
    await js("delete window.phuketDesktop; btn('Codex', document.querySelector('.client-switch')).click()");
  }
  async function providerFlows() {
    const clients = [['Claude',107], ['Codex',65], ['Gemini',124], ['反重力',800], ['DeepSeek',127], ['Grok · 国产',128]];
    const ids = ['claude','codex','gemini','antigravity','deepseek-harness','gpt-native'];
    assert.deepEqual(await js("[...document.querySelectorAll('.client-switch button')].map(b=>b.textContent)"), clients.map(([label])=>label));
    await titlebarLayouts();
    for (const [client, id] of clients) {
      await js(`btn(${JSON.stringify(client)}, document.querySelector('.client-switch')).click()`);
      if (client === 'Claude') assert.ok(await js("document.querySelector('.hub').textContent.includes('已检测 Claude Code CLI + Claude Desktop')"));
      if (client === 'DeepSeek') assert.ok(await js("['DeepSeek Harness','~/.dsh/profiles/desktop/cordis.patch.yml','~/.dsh/.credentials.yaml'].every(t=>document.querySelector('.hub').textContent.includes(t))"));
      await click('添加配置'); await wait(`field('配置来源')?.value==='${id}'`, `${client} native group`); await click('取消');
    }
    await click('Claude'); await click('添加配置');
    await wait("field('配置来源')?.value==='107'", 'Claude form catalog ready'); await set('配置来源', '124');
    await wait("field('客户端')?.value==='claude' && field('API 密钥')?.value==='key:18'", 'Gemini group keeps Claude client and uses existing key');
    assert.deepEqual(await js("[...field('客户端').options].map(o=>o.value)"), ids.slice(0, -1));
    assert.equal(await js("field('端点地址 · Anthropic').value"), 'https://ai.pukitcore.com');
    await set('Haiku', 'gemini-other'); await click('自动填充全部');
    assert.deepEqual(await js("['默认模型','Opus','Sonnet','Haiku'].map(label=>field(label).value)"), ['gemini-2.5-pro','gemini-2.5-pro','gemini-2.5-pro','gemini-2.5-flash']);
    await set('供应商名称', 'Claude form'); await click('保存配置');
    await wait("document.querySelector('.provider-list')?.textContent.includes('Claude form')", 'saved Claude form');
    await click('从分组添加'); await wait("!!btn('我的密钥')", 'group tabs'); await click('我的密钥');
    const importKey = "document.querySelector('tbody tr button[aria-label=导入到供应商]')";
    await wait(`${importKey}?.disabled===false`, 'import existing key'); await js(`${importKey}.click()`);
    await wait("fetch('/api/providers?appType=claude').then(r=>r.json()).then(ps=>ps.some(p=>p.name==='测试密钥'))", 'existing key imported for Claude');

    await click('DeepSeek'); await click('添加配置'); await wait("field('配置来源')?.value==='127'", 'DeepSeek native group');
    await set('配置来源', '');
    assert.deepEqual(await js("[...field('客户端').options].map(o=>o.value)"), ids);
    const protocols = ['openai-responses','anthropic-messages','gemini-native'];
    assert.deepEqual(await js("[...field('供应商协议').options].map(o=>o.value)"), protocols);
    for (const protocol of protocols) await set('供应商协议', protocol);
    await set('端点地址 · Gemini', 'https://custom.invalid');
    for (const [id, label, suffix] of [[65,'GPT Responses','/v1'], [107,'Anthropic',''], [800,'Gemini','/antigravity'], [124,'Gemini','']]) {
      await set('配置来源', String(id));
      assert.equal(await js(`field('端点地址 · ${label}').value`), 'https://ai.pukitcore.com' + suffix);
      assert.ok(await js("field('客户端').value==='deepseek-harness' && !field('供应商协议')"));
    }
    await set('配置来源', ''); await set('供应商协议', 'anthropic-messages');
    await set('端点地址 · Anthropic', 'https://manual.invalid'); await set('供应商名称', 'Custom Harness');
    await set('API 密钥', secret); await set('默认模型', ':custom:'); await set('自定义模型', 'manual-model');
    await click('保存配置');
    await wait("document.querySelector('.provider-list')?.textContent.includes('Custom Harness')", 'saved custom Harness');
    await js("document.querySelector('.provider [aria-label=编辑]').click()");
    assert.ok(await js("field('供应商协议').value==='anthropic-messages' && field('端点地址 · Anthropic').value==='https://manual.invalid' && field('默认模型').value==='manual-model'"));
    await click('取消'); await click('从分组添加');
    const card = "[...document.querySelectorAll('.group-card')].find(c=>c.querySelector('h3').textContent==='测试 Gemini 分组')";
    await wait(`${card}?.textContent.includes('多协议')`, 'Gemini multi-protocol card');
    assert.ok(await js("[...document.querySelectorAll('.group-card .badge')].some(b=>b.textContent==='DeepSeek Harness')"));
    await js(`btn('添加为供应商', ${card}).click()`);
    await wait("field('配置来源')?.value==='124' && field('客户端')?.value==='deepseek-harness' && field('API 密钥')?.value==='key:18'", 'Gemini card keeps Harness selection');
    await set('API 密钥', 'auto'); await set('供应商名称', 'Harness form'); await click('保存配置');
    await wait("document.querySelector('.provider-list')?.textContent.includes('Harness form')", 'saved Harness form with auto-created key');
    assert.ok(await js("(() => { const metadata=[...document.querySelectorAll('.provider')].find(p=>p.querySelector('h3').textContent==='Harness form').querySelector('.metadata'); return ['Gemini','gemini-2.5-pro'].every(t=>metadata.textContent.includes(t)); })()"));
    await click('从分组添加'); await wait(`!!(${card})`, 'Gemini card reloaded');
    await js(`btn('用此分组新建密钥', ${card}).click()`); await wait("field('绑定分组')?.value==='124'", 'new key for Gemini group');
    await set('名称', 'Harness issued'); await click('创建密钥');
    await wait("!!document.querySelector('.issued')", 'one-time key available'); await click('导入到供应商');
    await wait("btn('已导入')?.disabled===true", 'new key imported for DeepSeek Harness');
  }
  async function usagePage() {
    const metrics = () => js("[...document.querySelectorAll('.usage-view .metric strong')].map(el => el.textContent)");
    const cells = n => js(`[...document.querySelectorAll('.usage-view table')[${n}].tBodies[0].rows].map(r => [...r.cells].map(c => c.textContent))`);
    const nav = path => js(`document.querySelector('.sidebar a[href="${path}"]').click()`);
    await nav('/usage');
    await wait("btn('PhuketAI 账户')?.ariaSelected==='true' && document.querySelector('.usage-view')?.textContent.includes('测试密钥')", 'account tab and active key name');
    assert.deepEqual(await metrics(), ['82.5 credits','3.25 credits','12.5 credits','12','120','100']);
    assert.deepEqual((await cells(1)).map(row => row[2]), ['测试密钥','#19']);
    assert.ok(await js("document.querySelector('.usage-view .metrics').textContent.includes('占输入 25%')"));
    for (const [days, name] of [[7,'近 7 天'],[1,'今天'],[30,'近 30 天']]) {
      await click(name);
      await wait(`!!document.querySelector('[aria-label="${name}消耗与请求趋势"] svg') && !!document.querySelector('progress[aria-label="account-${days}d 费用占比"]')`, name + ' dashboard');
    }
    await js("document.querySelector('[aria-label=刷新账户用量]').click()");
    await wait("!document.querySelector('[aria-label=刷新账户用量]').disabled", 'refreshed dashboard');
    await click('本地代理');
    await wait("location.hash==='#proxy' && document.querySelector('.usage-view tbody')?.textContent.includes('legacy-model')", 'proxy usage');
    assert.deepEqual(await metrics(), ['4','75%','352','37.5%','100 ms']);
    assert.ok(await js("['已上报 2 次','8 ms'].every(detail => document.querySelector('.usage-view .metrics').textContent.includes(detail))"));
    const summaryClients = (await cells(0)).map(r=>r[1]).sort();
    assert.deepEqual(summaryClients, ['Claude','Claude Desktop','Codex','DeepSeek Harness']);
    const requests = await cells(1);
    assert.equal(requests.length, 4);
    assert.deepEqual(requests.find(r => r[2] === 'legacy-model').slice(3,8), ['502','—','—','—','77']);
    await click('子代理');
    await wait("location.hash==='#subagent' && document.querySelector('.usage-view')?.textContent.includes('fixture-review')", 'session and worker usage');
    assert.deepEqual(await metrics(), ['1','200,000','25%','3,500','203,500']);
    assert.deepEqual((await cells(0))[0].slice(-2), ['3,500含推理 350','203,500']);
    const [session] = await cells(1), [worker] = await cells(2);
    assert.deepEqual(session.slice(0,2), ['fixture-session','fixture-astraprofile="audit"']);
    assert.ok(session[5].includes('125,000 / 1,000,000') && session[5].includes('12.5%'));
    assert.deepEqual(worker.slice(0,7), ['fixture-review','已完成','fixture-astraprofile="relay"','3','2.5 s','1,000','50%']);
    assert.ok(await js("document.querySelector('main').scrollWidth <= document.querySelector('main').clientWidth+1"), 'usage tables stay inside the page');
    await click('前往子代理配置'); await wait("!!btn('查看用量')", 'subagent config'); await click('查看用量');
    await wait("location.pathname==='/usage' && location.hash==='#subagent' && btn('子代理')?.ariaSelected==='true'", 'subagent usage shortcut');
    await nav('/groups'); await wait("!!btn('账户与用量')", 'group tabs'); await click('账户与用量');
    await wait("!!btn('查看完整用量与调用明细')", 'account overview shortcut'); await click('查看完整用量与调用明细');
    await wait("location.pathname==='/usage' && location.hash==='#phuket' && btn('PhuketAI 账户')?.ariaSelected==='true'", 'account usage shortcut');
  }
  async function downloadPage() {
    assert.equal(await js("fetch('/api/direct-download').then(r=>r.status)"), 200);
    await click('详细设置'); await wait("!!btn('前往配置')", 'download settings shortcut');
    await js("window.downloadErrors=[]; addEventListener('error',e=>downloadErrors.push(e.message)); addEventListener('unhandledrejection',e=>downloadErrors.push(String(e.reason))); void 0");
    await click('前往配置');
    await wait("location.pathname==='/extensions' && location.hash==='#direct-download' && btn('AI 直连下载')?.getAttribute('aria-selected')==='true' && document.querySelectorAll('.direct-download input[type=checkbox]').length===8", 'eight direct download targets');
    assert.ok(await js("btn('写入脚本与规则').disabled && field('并行连接数（1–16）').value==='4' && field('重试次数（0–20）').value==='5'"));
    assert.equal(await js("btn('物理网卡直连（绕过代理 + TUN）').getAttribute('aria-pressed')"), 'true');
    await wait(`!!field(${JSON.stringify(nicField)})?.querySelector('option[value="Fixture Ethernet"]')`, 'saved offline download adapter');
    await click('仅跳过系统代理'); await click('选择已检测客户端');
    await wait("!btn('写入脚本与规则').disabled", 'detected download targets');
    const downloadTarget = name => `document.querySelector('.direct-download input[aria-label="选择 ${name}"]')`;
    assert.ok(await js(`${downloadTarget('Codex')}.checked && ${downloadTarget('Claude Code')}.checked && ${downloadTarget('DeepSeek Harness')}.checked`));
    assert.match((await js(`${downloadTarget('DeepSeek Harness')}.closest('label').querySelector('code').textContent`)).replaceAll('\\','/'), /\/\.dsh\/AGENTS\.md$/);
    assert.equal(await js("document.querySelectorAll('.direct-download input:checked').length"), 3);
    await set('并行连接数（1–16）','17'); assert.ok(await js("btn('预览变更').disabled"));
    await set('并行连接数（1–16）','6'); await click('预览变更');
    await wait("document.querySelector('dialog[open] .diff-grid') && document.querySelector('.download-diff').textContent.includes('direct_download.py')", 'download file diffs');
    assert.equal(await js("fetch('/api/direct-download').then(r=>r.json()).then(s=>s.scriptInstalled)"), false);
    await click('确认并写入'); await wait("!document.querySelector('dialog[open]') && document.querySelector('.direct-download').textContent.includes('已部署脚本') && !btn('移除所选').disabled && !!btn('移除全部')", 'deployed downloader');
    const paths = await js("fetch('/api/direct-download').then(r=>r.json()).then(s=>[s.scriptPath,s.cmdPath])");
    for (const [i,label] of ['复制Python 脚本路径', mac ? '复制macOS 启动器路径' : '复制Windows 启动器路径'].entries()) {
      await js(`document.querySelector('[aria-label="${label}"]').click()`); assert.equal(await js('window.copied'), paths[i]);
    }
    await js("[...document.querySelectorAll('.direct-download summary')].find(s=>s.textContent.startsWith('AI 规则预览')).click()");
    await click('复制 AI 规则'); assert.ok(await js("window.copied.includes('--system-route -c 6')"));
    await set('探测地址（可选）',' '+origin+'/api/health '); await click('自检并探测');
    await wait("document.querySelector('.direct-download .subagent-result')?.textContent.includes('探测成功')", 'loopback download metadata probe');
    assert.ok(await js("['System','/api/health','并行分片','DHT'].every(s=>document.querySelector('.direct-download .subagent-result').textContent.includes(s))"));
    for (const [width,theme] of [[920,'light'],[440,'dark']]) {
      w.setContentSize(width,700); await js(`document.documentElement.dataset.theme=${JSON.stringify(theme)}`); await delay(100);
      assert.ok(await js("[...document.querySelectorAll('.direct-download, .direct-download .setting-row')].every(el=>el.scrollWidth<=el.clientWidth+1)"), 'download panel overflow at '+width);
    }
    await js(`${downloadTarget('Codex')}.click()`); await js(`${downloadTarget('Cline')}.click()`);
    await click('移除所选'); await wait("!!btn('确认移除')", 'selected download targets');
    const selected = await js("document.querySelector('.dialog-copy').textContent");
    assert.match(selected, /Claude Code/); assert.match(selected, /DeepSeek Harness/); assert.doesNotMatch(selected, /Codex|Cline/); await click('确认移除');
    await wait("!document.querySelector('dialog[open]') && document.querySelectorAll('.direct-download .setting-row .badge.good').length===1 && !btn('移除全部').disabled", 'partial download removal');
    assert.ok(await js("fetch('/api/direct-download').then(r=>r.json()).then(s=>s.scriptInstalled && s.liveTargets.codex.injected && !s.liveTargets['claude-code'].injected)"));
    await js(`${downloadTarget('Codex')}.click()`); assert.ok(await js("btn('移除所选').disabled"));
    await click('移除全部'); await wait("!!btn('确认移除')", 'all download targets');
    const all = await js("document.querySelector('.dialog-copy').textContent");
    assert.match(all, /Codex/); assert.doesNotMatch(all, /Claude Code|Cline/); await click('确认移除');
    await wait("!document.querySelector('dialog[open]') && document.querySelector('.direct-download .badge')?.textContent==='未部署' && btn('移除所选').disabled && !btn('移除全部')", 'last download rule and shared scripts removed');
    assert.deepEqual(await js('window.downloadErrors'), []);
  }
  try {
    await claudeInstallations();
    await page(); assert.deepEqual(await js(`[...document.querySelectorAll('.sidebar nav a')].slice(-4).map(x=>x.pathname)`), ['/lab','/subagent','/harness','/extensions']);
    assert.ok(await js("document.querySelector('.subagent-profiles h2').textContent==='跨分组多模型子代理池' && document.querySelectorAll('[aria-label=允许模型自由选择模型与跨分组调度]').length===1"));
    const harness = name => `document.querySelector('.subagent-harness input[aria-label="选择 ${name}"]')`;
    const unified = 'Claude（CLI / 桌面端）';
    assert.ok(await js(`${harness(unified)}.closest('li').textContent.includes('同步写入 · Claude Desktop 配置') && !${harness('Claude Desktop')}`));
    assert.ok((await js(`${harness('DeepSeek Harness')}.closest('li').textContent`)).replaceAll('\\','/').includes('/.dsh/cordis.patch.yml'));
    const toggle = "document.querySelector('[role=switch][aria-label=允许模型自由选择模型与跨分组调度]')";
    const before = await js(`${toggle}.ariaChecked`); await js(`${toggle}.click()`); assert.notEqual(await js(`${toggle}.ariaChecked`), before); await js(`${toggle}.click()`);
    await click('验证子代理'); await wait("document.querySelector('.subagent-result')?.textContent.includes('astra_list_profiles')", 'profile discovery handshake');
    assert.ok(await js("['MCP 握手成功','7 个','astra_wait_worker'].every(t => document.querySelector('.subagent-result').textContent.includes(t))"));
    const { SUBAGENT_VERSION } = await import('../dist/shared/constants.js');
    assert.ok(await js(`document.querySelector('.subagent-result').textContent.includes(${JSON.stringify(SUBAGENT_VERSION)})`));
    assert.ok(await js("document.querySelector('.subagent-metrics').textContent.includes('已开启 · 88% 兜底') && document.querySelector('.subagent-compaction').textContent.includes('239,360')"));
    const localPreset = `http://127.0.0.1:${fixtureProxyPort}`;
    await wait(`field('接口 Base URL')?.placeholder===${JSON.stringify(localPreset)}`, 'configured local proxy port');
    await click('本地代理'); assert.equal(await js("field('接口 Base URL').value"), localPreset);
    await click('已有供应商'); await wait("field('默认子代理模型').value==='provider-model'", 'provider defaults'); await click('provider-other');
    await probe();
    await set('接口 Base URL','https://catalog.invalid:443/relay/v3'); assert.ok(!await js("field('新地址 API 密钥')"));
    await set('接口 Base URL','https://ark.cn-beijing.volces.com/api/v3/chat/completions/');
    assert.ok(await js("field('新地址 API 密钥')?.type==='password' && field('新地址 API 密钥').closest('.subagent-endpoint').textContent.includes('实际请求：https://ark.cn-beijing.volces.com/api/v3/responses')"));
    const preset = label => js(`btn(${JSON.stringify(label)}, document.querySelector('.subagent-endpoint')).click()`);
    await set('新地址 API 密钥','first-origin-only'); await preset('DeepSeek');
    assert.ok(await js("field('新地址 API 密钥').value==='' && field('默认子代理模型').value==='provider-other' && field('接口协议').value==='openai-chat'"));
    await set('新地址 API 密钥','invalid key'); assert.ok(await js("btn('预览变更 Diff').disabled && document.querySelector('.subagent-test-actions input').disabled"));
    await set('新地址 API 密钥', secret); await click('验证子代理'); await wait("document.querySelector('.subagent-result')?.textContent.includes('未探测')", 'local-only test'); await probe();
    await click('PhuketAI 分组'); await wait("!!btn('登录 PhuketAI')", 'guest login action'); await click('登录 PhuketAI'); await wait("!!document.querySelector('dialog[open]')", 'login dialog'); await js("document.querySelector('dialog[open] button[aria-label=关闭]').click()");
    await js("document.querySelector('.sidebar a[href=\"/usage\"]').click()");
    await wait("document.querySelector('.usage-view .empty')?.textContent.includes('登录 PhuketAI 查看账户与调用明细')", 'guest usage login gate');
    await js(`fetch('/api/phuket/login',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({token:'offline-guest-access'})}).then(r=>{if(!r.ok)throw Error('test login')})`);
    await page(); await set('凭据选择','env'); await set('接口 Base URL', customBase);
    assert.ok(await js("field('新地址 API 密钥')?.type==='password' && btn('预览变更 Diff').disabled"));
    await set('凭据选择','new'); await set('API 密钥', secret); await js("document.querySelector('[aria-label=\"显示API 密钥\"]').click()");
    assert.ok(await js(`field('API 密钥').type==='text' && field('API 密钥').value===${JSON.stringify(secret)}`));
    await js("document.querySelector('[aria-label=\"隐藏API 密钥\"]').click()"); await leaks();
    await click('PhuketAI 分组'); await wait("!!field('分组密钥')?.querySelector('option[value=\"key:18\"]')", 'group keys');
    assert.equal(await js("field('默认子代理模型').value"),'gemini-2.5-pro'); assert.ok(!await js("field('分组密钥').querySelector('option[value=\"key:19\"]')!==null"));
    await set('分组密钥','key:18'); await set('默认子代理模型','my-custom:8b'); await preset('DeepSeek');
    assert.ok(await js(`field('接口 Base URL').value===${JSON.stringify(customBase)} && field('接口协议').value==='openai-chat' && field('默认子代理模型').value==='my-custom:8b' && field('新地址 API 密钥').value===''`));
    await set('新地址 API 密钥', secret); await js("document.querySelector('[aria-label=\"显示新地址 API 密钥\"]').click()");
    assert.equal(await js("field('新地址 API 密钥').type"), 'text'); await js("document.querySelector('[aria-label=\"隐藏新地址 API 密钥\"]').click()");
    await probe(); await click('勾选已检测'); await click('1M');
    const context = '上下文上限（词元）';
    assert.equal(await js(`field(${JSON.stringify(context)}).value`), '1000000');
    assert.ok(await js("!btn('预览变更 Diff').disabled && document.querySelector('.subagent-compaction').textContent.includes('880,000')"));
    await set(context,'1000001');
    assert.ok(await js("btn('预览变更 Diff').disabled && document.querySelector('.subagent-footer-state').textContent.includes('1,000,000')"));
    await click('128K');
    await click('75%'); await set('分块保留最近交互组','0');
    await js("document.querySelector('[role=switch][aria-label=允许模型自主分块压缩]').click()");
    assert.ok(await js("document.querySelector('.subagent-compaction').textContent.includes('96,000')"));
    await js("document.querySelector('.subagent-fields summary').click()"); await set('密钥存储方式','mcp-env'); await set('默认执行模式','readonly');
    await js("document.querySelector('[aria-label=刷新子代理状态]').click()"); await wait("!document.querySelector('[aria-label=刷新子代理状态]').disabled", 'refresh'); assert.equal(await js("field('默认子代理模型').value"),'my-custom:8b');
    await click('全选'); assert.equal(await js("document.querySelectorAll('.subagent-harness input:checked').length"),9); await click('清空'); await click('勾选已检测');
    assert.ok(await js(`${harness(unified)}.checked`));
    for (const name of [unified, 'Codex', 'DeepSeek Harness']) await js(`${harness(name)}.click()`);
    await set('自动兜底触发阈值（%）','96'); assert.ok(await js("btn('预览变更 Diff').disabled && document.querySelector('.subagent-footer-state').textContent.includes('40 至 95')"));
    await click('75%'); await set('分块保留最近交互组','21'); assert.ok(await js("btn('预览变更 Diff').disabled && document.querySelector('.subagent-footer-state').textContent.includes('0 至 20')"));
    await set('分块保留最近交互组','0'); await addProfiles();
    await click('预览变更 Diff'); await wait("!!document.querySelector('dialog[open] .diff-grid')", 'diff dialog'); await leaks();
    assert.ok(await js("[...document.querySelectorAll('dialog .notice')].some(el => el.textContent.includes('私有 profiles.json（0o600）'))"));
    await js("document.querySelector('.modal-body').scrollTop=120");
    assert.ok(await js(`(() => { const body=document.querySelector('.modal-body'), foot=body.querySelector('.subagent-modal-foot'), a=body.getBoundingClientRect(), b=foot.getBoundingClientRect();
      return body.scrollTop>0 && Math.abs(a.bottom-b.bottom)<=1 && Math.abs(a.left-b.left)<=1 && Math.abs(body.clientWidth-b.width)<=1 && getComputedStyle(foot).zIndex==='3' && getComputedStyle(foot).backgroundColor!=='rgba(0, 0, 0, 0)'; })()`), 'sticky diff footer seals the scrollport');
    await click('确认并写入'); await wait("!document.querySelector('dialog[open]') && document.querySelectorAll('.subagent-harness .badge.good').length === 3", 'applied snapshot');
    assert.ok(await js("document.querySelector('.subagent-metrics').textContent.includes('3 个扩展分组') && [...document.querySelectorAll('.subagent-harness-badges')].filter(e=>e.textContent.includes('+3 个跨分组')).length===3"));
    await harnessPreview();
    await js("btn('验证上游',card('relay')).click()"); await wait("card('relay').querySelector('.subagent-result')?.textContent.includes('模型列表可访问')", 'saved profile upstream probe');
    await js("card('audit').querySelector('[aria-expanded]').click()"); assert.equal(await js("pfield('凭据选择').value"), 'saved');
    await pset('接口 Base URL','https://REVIEW.invalid:443/relay'); assert.ok(!await js("!!pfield('分组新密钥')"));
    await pset('接口 Base URL','https://other.invalid'); assert.ok(await js("pfield('分组新密钥')?.type==='password' && btn('预览变更 Diff').disabled"));
    await pset('接口 Base URL','https://review.invalid/v1'); await pset('分组标识 (profile ID)','renamed');
    assert.ok(await js("!!pfield('分组新密钥') && btn('预览变更 Diff').disabled && btn('验证上游',card('renamed')).disabled"));
    await pset('分组标识 (profile ID)','audit');
    assert.ok(await js("document.querySelector('.subagent-metrics').textContent.includes('仅自动压缩 · 75%') && field('分块保留最近交互组').value==='0'"));
    await js("document.querySelector('[aria-label=\"Codex 配置片段\"]').click()"); await wait("!!document.querySelector('.subagent-snippet')", 'snippet dialog'); await leaks();
    await js("document.querySelector('[aria-label=\"复制MCP 配置\"]').click()"); assert.ok(await js(`window.copied.includes('[REDACTED]') && !window.copied.includes(${JSON.stringify(secret)})`));
    await js("document.querySelector('[aria-label=\"复制分工规则\"]').click()"); assert.ok(await js("window.copied.includes('astra_run_task')")); await js("document.querySelector('dialog button[aria-label=关闭]').click()");
    await js("document.querySelector('[aria-label=\"DeepSeek Harness 配置片段\"]').click()");
    await wait("!!document.querySelector('.subagent-snippet')", 'Harness YAML snippet'); await leaks();
    await js("document.querySelector('[aria-label=\"复制MCP 配置\"]').click()");
    assert.ok(await js(`window.copied.includes('@deepseek-ai/dsh-mcp-client') && window.copied.includes('ASTRA_API_KEY: "[REDACTED]"') && !window.copied.includes(${JSON.stringify(secret)})`), 'copied YAML is redacted');
    await js("document.querySelector('dialog button[aria-label=关闭]').click()");
    assert.equal(await js("field('凭据选择').value"), 'saved');
    await set('凭据选择','new'); assert.ok(await js("field('API 密钥').value==='' && field('API 密钥').type==='password'")); await set('凭据选择','saved');
    await click('OpenRouter'); assert.equal(await js("field('新地址 API 密钥')?.value"), '');
    await set('密钥存储方式','user-env'); await js("document.querySelector('input[aria-label=\"选择 Codex\"]').click()");
    await set('新地址 API 密钥', 'new-origin-only');
    if (mac) {
      assert.ok(!await js("!!btn('改用独立 MCP 密钥存储（mcp-env）')"));
      await set('密钥存储方式','mcp-env');
    } else await click('改用独立 MCP 密钥存储（mcp-env）');
    assert.ok(await js("field('密钥存储方式').value==='mcp-env' && field('新地址 API 密钥').value==='new-origin-only'"));
    await set('默认子代理模型','new-model'); await wait("document.querySelector('.subagent-harness .badge.amber')?.textContent.includes('my-custom:8b')", 'drift badge');
    for (const [width,theme] of [[920,'light'],[440,'dark']]) {
      w.setContentSize(width,700); await js(`document.documentElement.dataset.theme=${JSON.stringify(theme)}`); await delay(100);
      assert.ok(await js("[...document.querySelectorAll('main,.subagent-profiles,.subagent-profile-head,.subagent-profile-body')].every(el=>el.scrollWidth<=el.clientWidth+1)"), 'profile layout overflow at '+width);
    }
    await js("document.querySelector('[aria-label=\"移除 Cursor\"]').click()"); await wait("!!btn('确认移除')", 'confirm remove'); await click('取消'); assert.equal(await js("document.querySelectorAll('.subagent-harness .badge.good').length"), 3);
    await js("document.querySelector('input[aria-label=\"选择 Windsurf\"]').click()");
    await js("document.querySelector('[aria-label=\"移除 Cursor\"]').click()"); await click('确认移除'); await wait("document.querySelectorAll('.subagent-harness .badge.good').length===2", 'single removal');
    assert.deepEqual(await js("[...document.querySelectorAll('.subagent-harness input:checked')].map(el=>el.ariaLabel)"), ['选择 DeepSeek Harness','选择 Windsurf']);
    assert.ok(await js("field('默认子代理模型').value==='new-model' && field('接口 Base URL').value==='https://openrouter.ai/api/v1' && field('接口协议').value==='openai-chat' && field('新地址 API 密钥').value==='new-origin-only'"));
    await click('移除全部已部署'); await click('确认移除'); await wait("document.querySelectorAll('.subagent-harness .badge.good').length===0", 'all removed');
    await usagePage();
    await js("document.querySelector('.sidebar a[href=\"/proxy\"]').click()");
    await wait("document.querySelector('.direct-shortcut .badge')?.textContent==='未启用'", 'direct shortcut');
    assert.deepEqual(await js("[...document.querySelectorAll('[role=switch][aria-label^=接管]')].map(el=>el.ariaLabel)"), ['接管 Claude','接管 Codex','接管 Gemini CLI','接管 反重力 (Antigravity CLI)','接管 DeepSeek Harness']);
    assert.ok(await js(`document.querySelector('[aria-label="接管 Claude"]').closest('.setting-row').textContent.includes('两者共存') && document.querySelector('[aria-label="接管 DeepSeek Harness"]').closest('.setting-row').textContent.includes('重启 DeepSeek Harness 生效')`));
    await click('请求日志'); await wait("document.querySelectorAll('main tbody tr').length===4", 'proxy request logs');
    assert.deepEqual(await js("[...document.querySelectorAll('main tbody tr')].map(tr=>tr.cells[1].firstChild.textContent).sort()"), ['Claude','Claude Desktop','Codex','DeepSeek Harness']);
    await click('代理与接管'); await wait("!!btn('详细设置')", 'proxy settings');
    await click('详细设置');
    await wait(`location.hash==='#preferences' && field(${JSON.stringify(nicField)})?.value==='Fixture Ethernet'`, 'offline adapter');
    assert.ok(await js(`field(${JSON.stringify(nicField)}).selectedOptions[0].textContent.includes('未检测到')`));
    const dnsField = 'DNS 服务器（可选）';
    await set(dnsField, 'invalid.invalid'); await click('保存网卡与 DNS');
    await wait("document.querySelector('.toast-stack').textContent.includes('DNS 服务器必须是 IPv4 或 IPv6 地址')", 'DNS validation');
    await set(dnsField, ' 192.0.2.53,  2001:db8::53 ');
    await js("document.querySelector('[aria-label=\"同步用于子代理（Astra MCP）\"]').click()");
    await wait("document.querySelector('[aria-label=\"同步用于子代理（Astra MCP）\"]').getAttribute('aria-checked')==='false'", 'subagent sync preference');
    await click('刷新网卡'); await wait("!btn('刷新网卡').disabled", 'adapter refresh');
    assert.equal(await js(`field(${JSON.stringify(dnsField)}).value`), ' 192.0.2.53,  2001:db8::53 ');
    await click('保存网卡与 DNS'); await wait(`field(${JSON.stringify(dnsField)}).value==='192.0.2.53, 2001:db8::53'`, 'DNS save');
    for (const [width,theme] of [[920,'light'],[440,'dark']]) {
      w.setContentSize(width,700); await js(`document.documentElement.dataset.theme=${JSON.stringify(theme)}`); await delay(100);
      assert.ok(await js("[...document.querySelectorAll('.direct-bypass, .direct-bypass .setting-row')].every(el=>el.scrollWidth<=el.clientWidth+1)"), 'direct panel overflow at '+width);
    }
    await click('仅跳过系统代理'); await wait("btn('仅跳过系统代理').getAttribute('aria-pressed')==='true'", 'skip-proxy mode');
    await js("document.querySelector('[aria-label=启用绕过代理直连]').click()");
    await wait("document.querySelector('.direct-bypass .badge')?.textContent==='绕过系统代理'", 'enabled direct badge');
    await set('测试地址（可选）', ' '+origin+'/api/health '); await click('测试直连');
    await wait("document.querySelector('.direct-bypass').textContent.includes('HTTP 200 · ') && document.querySelector('.direct-bypass').textContent.includes('未使用直连')", 'loopback probe result');
    await js("document.querySelector('.sidebar a[href=\"/proxy\"]').click()");
    await wait("document.querySelector('.direct-shortcut .badge')?.textContent==='绕过系统代理'", 'shortcut reflects enabled mode');
    await js("document.querySelector('.direct-shortcut [role=switch]').click()");
    await wait("document.querySelector('.direct-shortcut .badge')?.textContent==='未启用'", 'quick disable');
    await downloadPage();
    await js("document.querySelector('.sidebar a[href=\"/\"]').click()");
    await wait("!!document.querySelector('.provider button[aria-label=编辑]')", 'fixture provider');
    await js("document.querySelector('.provider button[aria-label=编辑]').click()");
    const providerUrl = url => js(`setValue(document.querySelector('dialog input[type=url]'),${JSON.stringify(url)})`);
    await providerUrl('https://CATALOG.invalid:443/other'); assert.ok(await js("!field('API 密钥').required"));
    await providerUrl('https://changed.invalid/v1'); await click('保存配置');
    assert.ok(await js("field('API 密钥').validity.valueMissing && document.querySelector('dialog').textContent.includes('不能保留当前密钥')"));
    await set('API 密钥','for-changed-origin'); await providerUrl('https://another.invalid/v1');
    assert.ok(await js("field('API 密钥').validity.valueMissing")); await click('取消');
    await click('跨协议路由'); await wait("btn('一键填充全部跨协议路由')?.disabled===false", 'route population available');
    await click('一键填充全部跨协议路由'); await wait("!!document.querySelector('.route-table tbody tr')", 'populate routes without Codex takeover');
    assert.deepEqual(await js("[...document.querySelector('.route-table .client-choice').options].map(o=>o.value)"), ['claude','codex','deepseek-harness']);
    await providerFlows();
    await w.loadURL(origin+'/extensions#backups'); await wait("document.querySelector('.backup-list')?.textContent.includes('部署子代理插件与配置') && document.querySelector('.backup-list')?.textContent.includes('移除子代理配置')", 'backups');
    assert.ok(await js("['部署 AI 直连下载脚本与规则','移除 AI 直连下载规则'].every(s=>document.querySelector('.backup-list').textContent.includes(s)) && [...document.querySelectorAll('.backup-list .badge')].filter(b=>b.textContent==='AI 直连下载').length===3"));
    assert.equal(errors.length, 0, 'renderer console and page errors');
    console.log('Renderer passed: 6 client tabs at 920px (Windows and macOS titlebars), 4 Claude installation states, 5 takeover cards, 9 MCP harnesses, 8 download targets. DeepSeek group and custom protocols, key imports, redacted YAML copy, proxy logs and usage, MCP deployment and download rules verified; 0 renderer errors.');
  } finally { w.destroy(); }
}
if (process.versions.electron) { const electron = await import('electron'); renderer(electron).then(() => electron.app.exit(0), e => { console.error(e); electron.app.exit(1); }); }
else await host();
