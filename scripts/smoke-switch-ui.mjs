// Run with Node 24 after npm run build. No real account, external service or installed CLI is needed.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createRequire } from 'node:module';
import { createServer } from 'node:net';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const root = path.resolve(import.meta.dirname, '..');
const { version } = JSON.parse(readFileSync(path.join(root, 'package.json'), 'utf8'));
const pages = [
  ['/', '供应商', '客户端总览'], ['/assistant', 'AI 配置助手', '离线救急工具箱'], ['/groups', '分组与密钥', 'Smoke catalog'], ['/usage', '用量', '登录 PhuketAI 查看账户与调用明细'],
  ['/monitor', '通道监控', '本地端点探活'], ['/proxy', '本地代理', '客户端一键代理接管'],
  ['/lab', '测速实验', '常见错误码排查指南'], ['/extensions', '扩展与设置', '尚未配置 MCP 服务器'],
];
const { stringify: js } = JSON;

async function launch() {
  assert.ok(existsSync(path.join(root, 'dist/web/index.html')), 'Run npm run build first');
  const dir = mkdtempSync(path.join(root, '.smoke-switch-ui-'));
  let runtime, server;
  try {
    for (const name of ['home', 'profile', 'tmp']) mkdirSync(path.join(dir, name));
    process.env.PHUKET_SWITCH_USER_HOME = path.join(dir, 'home');
    process.env.PHUKET_SWITCH_HOME = path.join(dir, 'db');
    const { createManagementApp, createRuntime } = await import('../dist/server/app.js');
    // The public catalog and upstream provider are fixtures. All local management routes are real.
    const probe = async () => ({ok:true,configured:true,statusCode:401,latencyMs:40,error:null,testedAt:new Date().toISOString()});
    runtime = createRuntime({ directBypass: { systemRoute: true },
      startupNetworkCheck: {probeDirect:probe,probeProxy:probe,discover: async () => ({proxy:null,required:false,excluded:false,source:'none'})},
      fetch: async url => {
      const endpoint = new URL(url);
      if (endpoint.hostname === 'upstream.invalid') {
        if (endpoint.pathname === '/v1/models') return Response.json({ data: [{ id: 'smoke-chat' }] });
        if (endpoint.pathname === '/v1/usage') return Response.json({ balance: 4 });
      }
      const accountFixtures = {
        '/api/v1/user/agreement': { required: false }, '/api/v1/auth/me': { id: 42, email: 'audit@example.invalid', balance: 12 },
        '/api/v1/groups/available': [], '/api/v1/groups/rates': {},
        '/api/v1/usage/dashboard/stats': { today_requests: 17 }, '/api/v1/usage/dashboard/models': [],
        '/api/v1/usage/dashboard/trend': [], '/api/v1/usage': [], '/api/v1/keys': { items: [], total: 0 },
      };
      if (Object.hasOwn(accountFixtures, endpoint.pathname)) return Response.json({ data: accountFixtures[endpoint.pathname] });
      assert.equal(endpoint.pathname, '/api/v1/model-plaza');
      return Response.json({ data: { groups: [
        { id: 7, name: 'Smoke catalog', platform: 'openai', models: [] },
        { id: 153, name: 'Pro500 UltraFast', platform: 'openai', models: [] },
        { id: 32, name: 'Image', platform: 'openai', models: [{ name: 'gpt-image-2' }] },
      ] } });
    } });
    await runtime.startupNetworkCheck.runOnStartup();
    runtime.db.setState('settings', { ...runtime.db.state('settings'), autoCheckUpdates: false });
    server = createManagementApp(undefined, runtime).listen(0, '127.0.0.1');
    await once(server, 'listening');
    const tmp = path.join(dir, 'tmp'), profile = path.join(dir, 'profile');
    const env = { ...process.env, APPDATA: profile, LOCALAPPDATA: profile, PHUKET_SWITCH_PORT: String(server.address().port), TMP: tmp, TEMP: tmp, TMPDIR: tmp,
      NODE_COMPILE_CACHE: path.join(tmp, 'compile'), XDG_CACHE_HOME: tmp, XDG_CONFIG_HOME: profile };
    delete env.NODE_OPTIONS;
    delete env.ELECTRON_RUN_AS_NODE;
    delete env.PHUKET_DEV_URL;
    const child = spawn(createRequire(import.meta.url)('electron'), [
      `--user-data-dir=${profile}`, '--disable-gpu', '--disable-background-networking', import.meta.filename,
    ], { cwd: root, env, stdio: ['ignore', 'inherit', 'inherit', 'ipc'], windowsHide: true });
    const timeout = setTimeout(() => child.kill('SIGKILL'), 90000);
    try { assert.equal((await once(child, 'close'))[0], 0, 'Electron verification failed'); }
    finally { clearTimeout(timeout); }
  } finally {
    try {
      if (server?.listening) {
        const closed = once(server, 'close'); server.close(); server.closeAllConnections(); await closed;
      }
    } finally {
      try { await runtime?.close(); }
      finally { rmSync(dir, { force: true, recursive: true, maxRetries: 15, retryDelay: 150 }); }
    }
  }
  console.log('PASS: Electron exited, management listener closed, disposable homes and profile removed.');
}

async function exercise({ app, dialog }) {
  const errors = [], usageReads = [];
  let adapterScans = 0;
  // Attach before the renderer's first script. CDP observes uncaught exceptions, rejected promises,
  // console.error, and Chromium resource errors across full reloads, without patching the page.
  app.on('web-contents-created', (_event, wc) => {
    wc.on('preload-error', (_e, file, err) => errors.push(`${file}: ${err}`));
    wc.on('render-process-gone', (_e, details) => errors.push(details.reason));
    wc.debugger.attach('1.3');
    wc.debugger.on('message', (_e, method, p) => {
      if (method === 'Network.requestWillBeSent' && p.request.method === 'GET') {
        const url = new URL(p.request.url);
        if (url.pathname === '/api/phuket/usage') usageReads.push(url.search);
        if (url.pathname === '/api/network/direct-bypass' && url.searchParams.get('refreshAdapters') !== 'false') adapterScans++;
      }
      if (method === 'Runtime.exceptionThrown') errors.push(p.exceptionDetails.exception?.description || p.exceptionDetails.text);
      if (method === 'Runtime.consoleAPICalled' && ['error', 'assert'].includes(p.type)) errors.push(p.args.map(a => a.value ?? a.description).join(' '));
      if (method === 'Log.entryAdded' && p.entry.level === 'error') errors.push(`${p.entry.text} ${p.entry.url || ''}`);
    });
    void Promise.all(['Runtime.enable', 'Log.enable', 'Network.enable'].map(m => wc.debugger.sendCommand(m))).catch(e => errors.push(e.message));
  });
  dialog.showErrorBox = (title, text) => { console.error(title, text); app.exit(1); };
  process.once('disconnect', () => app.exit(1));
  const created = once(app, 'browser-window-created');
  app.on('browser-window-created', (_e, win) => {
    // Exercise production startup/preload/IPC without raising a window over the user's desktop.
    win.show = win.focus = () => {};
    win.webContents.setBackgroundThrottling(false);
  });
  await import('../electron/main.mjs');
  const [, win] = await created, wc = win.webContents;
  const run = code => wc.executeJavaScript(code, true);
  const one = selector => `document.querySelector(${js(selector)})`;
  const texts = selector => run(`Array.from(document.querySelectorAll(${js(selector)}), e => e.textContent.trim())`);
  async function wait(code, description) {
    const deadline = Date.now() + 10000;
    do {
      assert.deepEqual(errors, [], description);
      if (await run(code)) return;
      await delay(35);
    } while (Date.now() < deadline);
    throw Error(`Timed out: ${description}\n${await run('document.body.innerText.slice(0, 1000)')}`);
  }
  const click = async selector => {
    await wait(`${one(selector)}?.getBoundingClientRect().width > 0 && !${one(selector)}.disabled`, `click ${selector}`);
    await run(`${one(selector)}.click()`);
  };
  const guide = 'dialog.tutorial-modal[open]';
  const heading = title => wait(`${one(`${guide} h2`)}?.textContent === ${js(title)}`, title);
  const done = () => wait(`!${one(guide)}`, 'guide dismissed');
  const reload = async () => { const loaded = once(wc, 'did-finish-load'); wc.reload(); await loaded; };
  const api = (route, body, method = 'PUT') => run(`(async () => {
    const r = await fetch('/api/' + ${js(route)}, ${body === undefined ? '{}' : js({ method, headers: { 'Content-Type': 'application/json' }, body: js(body) })});
    if (!r.ok) throw Error('API ' + r.status + ': ' + await r.text()); return r.json(); })()`);
  async function navigate([route, name, marker]) {
    await click(`nav[aria-label="主导航"] a[href="${route}"]`);
    await wait(`location.pathname === ${js(route)} && ${one('main h1')}?.textContent === ${js(name)} &&
      ${one('main')}?.innerText.includes(${js(marker)}) && !${one('main .skeleton')}`, `render ${route}`);
  }
  const viewport = (width, height) => wc.debugger.sendCommand('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
  const customChevrons = selector => run(`(() => {
    const selects = [...document.querySelectorAll(${js(selector)})];
    return selects.length > 0 && selects.every(el => {
      const s = getComputedStyle(el);
      if (matchMedia('(forced-colors: active)').matches) return s.appearance === 'auto' && s.backgroundImage === 'none';
      return s.appearance === 'none' && s.backgroundImage.includes('data:image/svg+xml') &&
        (!CSS.supports('selector(select::picker-icon)') || getComputedStyle(el, '::picker-icon').display === 'none');
    });
  })()`);
  const sameRowEdge = (selector, edge) => run(`(() => {
    const nodes = document.querySelectorAll(${js(selector)});
    return nodes.length >= 2 && Math.abs(nodes[0].getBoundingClientRect()[${js(edge)}] - nodes[1].getBoundingClientRect()[${js(edge)}]) < 1;
  })()`);
  await heading('欢迎使用 Phuket Switch · 新手使用教程');
  await viewport(1280, 800);
  assert.equal(await run(`document.activeElement === ${one(guide)}`), true, 'guide focuses its dialog, not its close button');
  assert.equal(await run('phuketDesktop.isElectron && typeof require === "undefined"'), true);
  assert.equal(win.isVisible(), false);
  assert.ok(!(await api('settings')).seenTutorialVersion);
  assert.equal((await texts(`${guide} .chapter-button`)).length, 6);
  await click(`${guide} .modal-footer .btn`);
  await done();
  assert.equal((await api('settings')).seenTutorialVersion, version);
  assert.equal(await run("localStorage.getItem('phuket-switch.seenTutorialVersion')"), version);
  await reload();
  // This text is only rendered AFTER settings hydrate (not merely when the shell mounts).
  await wait(`${one('.hub-footnote')}?.innerText.includes('切换前自动备份')`, 'saved settings rehydrated');
  assert.equal(await run(`!!${one(guide)}`), false);
  const footer = '.sidebar footer button[aria-label="使用教程"]';
  await click(footer);
  await heading('Phuket Switch · 使用教程');
  await click(`${guide} li:nth-child(2) .chapter-button`);
  await click(`${guide} li:nth-child(2) .chapter-body button`);
  await done();
  await api('settings', { ...await api('settings'), seenTutorialVersion: '1.0.0' });
  await reload();
  await heading(`已更新至 v${version} · 使用教程与新版亮点`);
  assert.deepEqual(await texts(`${guide} .guide-highlight b`), [`v${version} 新版亮点`]);
  await click(`${guide} li:first-child .chapter-body button`);
  await done();
  assert.equal(await run('location.pathname'), '/assistant');
  assert.equal((await api('settings')).seenTutorialVersion, version);
  console.log(`PASS: first install, persisted dismissal, same-version reload, manual chapters and v1.0.0 → v${version}.`);

  const nav = 'nav[aria-label="主导航"] a';
  assert.deepEqual(await texts(nav), pages.map(p => p[1]));
  assert.deepEqual(await run(`Array.from(document.querySelectorAll(${js(nav)}), a => a.pathname)`), pages.map(p => p[0]));
  assert.doesNotMatch(await run(`${one('.sidebar')}.innerText`), /子代理|多代理|Harness/i);
  assert.match(await run(`${one('.proxy-pill')}.innerText`), /:15722[\s\S]*已停止/);
  const speedLabels = { standard: '标准', fast: '⚡ Fast', ultrafast: '⚡⚡ UltraFast' };
  assert.deepEqual(await texts('.speed-pill b'), [speedLabels[(await api('fast-mode')).speedMode]]);
  assert.match(await run(`${one('.account-pill')}.innerText`), /登录 PhuketAI/);
  for (const page of pages) {
    await navigate(page);
    if (page[0] === '/') {
      assert.deepEqual(await texts('.client-heading b'), ['Claude Code', 'Codex', 'GPT Native', 'Gemini CLI', 'Antigravity CLI', 'DeepSeek Harness']);
      await click('.client-tile[aria-label="DeepSeek Harness"]');
      await wait(`${one('main')}.innerText.includes('还没有 DeepSeek Harness 供应商')`, 'select DeepSeek Harness');
    } else if (page[0] === '/groups') {
      assert.ok(await sameRowEdge('.group-card > .actions', 'bottom'), 'catalog actions share a baseline');
      for (const [index, title] of [[3, '查看账户与用量'], [2, '查看和管理密钥'], [4, '余额充值']]) {
        await click(`main [role="tab"]:nth-child(${index})`);
        await wait(`${one('main .empty')}?.innerText.includes(${js(title)}) && !${one('main .skeleton, main .notice')}`, 'clean guest gate');
        assert.equal((await texts('main button')).filter(t => t.startsWith('登录')).length, 1);
      }
      assert.deepEqual(await texts('main .empty .actions button'), ['登录', '前往官网充值']);
    } else if (page[0] === '/usage') {
      assert.deepEqual(await texts('main [role="tab"]'), ['PhuketAI 账户', 'Codex 官方', '本地代理']);
      assert.deepEqual(await texts('main .empty strong'), ['登录 PhuketAI 查看账户与调用明细']);
      await click('main [role="tab"]:last-child');
      await wait(`${one('main')}.innerText.includes('暂无本地代理请求')`, 'proxy usage');
      const kpiCols = () => run(`(() => { const cells = Array.from(${one('.proxy-kpis')}.children, e => e.getBoundingClientRect());
        return cells.filter(r => Math.abs(r.top - cells[0].top) < 1).length; })()`);
      for (const [width, columns] of [[1280, 5], [920, 3], [390, 2]]) {
        await viewport(width, 800);
        assert.equal(await kpiCols(), columns);
      }
      await viewport(1280, 800);
    } else if (page[0] === '/proxy') {
      await wait(`${one('.net-optimizer')}?.innerText.includes('复制脱敏报告')`, '网络诊断入口');
      assert.equal(await run(`${one('[aria-label="服务出口策略"]')}.value`), 'inherit');
      const ws = 'input[name="openaiWebSocket"]';
      assert.equal(await run(`!!${one(ws)}`), false, '代理表单不再显示 WebSocket 勾选项');
      // 模拟旧版已开启 WS 的配置，保留兼容性，不能依赖已移除的界面选项。
      const settings = (await api('proxy/status')).settings, probe = createServer().listen(0, '127.0.0.1');
      await once(probe, 'listening'); const { port } = probe.address(); await new Promise(resolve => probe.close(resolve));
      try {
        assert.equal(settings.openaiWebSocket, false);
        await api('proxy/settings', { ...settings, port, openaiWebSocket: true });
        const { baseUrl } = await api('proxy/start', {}, 'POST');
        const { connectWebSocket } = await import('../dist/server/wsCodec.js');
        const client = await connectWebSocket(new URL('/v1/responses', baseUrl), {}, AbortSignal.timeout(4000));
        try {
          await client.sendText(js({ type: 'response.create', model: 'smoke', input: 'fixture' }));
          assert.equal(JSON.parse(await client.readMessage()).error.code, 'NO_PROVIDER');
        } finally { await client.close(); }
      } finally { await api('proxy/stop', {}, 'POST'); await api('proxy/settings', settings); }
      await click('main [role="tab"]:last-child');
      await wait(`${one('.model-route')}?.innerText.includes('WS')`, 'WebSocket request log badge');
      await click('main [role="tab"]:first-child');
      await click('.proxy-form > .check:last-of-type input');
      await click('.proxy-form button[type="submit"]');
      await wait(`${one('.proxy-form button[type="submit"]')}.disabled && document.body.innerText.includes('代理设置已保存') && !${one(ws)}`, '删除勾选项后仍可保存其他设置');
      const savedProxy = (await api('proxy/status')).settings;
      assert.equal(savedProxy.openaiWebSocket, false);
      assert.equal(savedProxy.logRequests, !settings.logRequests);
      const switchSelector = '[role="switch"][aria-label="启用绕过代理直连"]';
      await wait(`!${one(switchSelector)}.disabled && ${one('.direct-shortcut')}.innerText.includes('未启用')`, 'proxy bypass status');
      assert.equal(adapterScans, 0, 'proxy shortcut must not wait for NIC discovery');
      assert.deepEqual(await texts('.setting-row:has([aria-label^="接管 "]) b'), ['Claude Code', 'Codex', 'Gemini CLI', 'Antigravity CLI', 'DeepSeek Harness']);
      await click('.direct-shortcut .btn');
      await wait(`${one('.direct-bypass')}?.innerText.includes('直连桥未运行') && !${one(switchSelector)}.disabled`, 'preferences bypass status');
      for (const theme of ['light', 'dark']) {
        await click(`[aria-label="主题"] button:nth-child(${theme === 'light' ? 2 : 3})`);
        await wait(`document.documentElement.dataset.theme === ${js(theme)} && !${one('.theme-toggle')}.disabled`, 'preferences theme');
        assert.ok(await run(`(() => {
          const f = ${one('.adapter-fields')}, input = f.querySelector('input'), select = f.querySelector('select');
          const style = getComputedStyle(input), ctx = document.createElement('canvas').getContext('2d');
          ctx.font = style.font;
          return input.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight) >= ctx.measureText(input.placeholder).width &&
            select.getBoundingClientRect().top === input.getBoundingClientRect().top && f.querySelector('button').getBoundingClientRect().top >= input.getBoundingClientRect().bottom;
        })()`), `DNS and adapter layout in ${theme}`);
        assert.ok(await customChevrons('.adapter-fields select'), `adapter dropdown indicator in ${theme}`);
      }
      const silentToggle = '.software-updates [role="switch"][aria-label="后台静默更新"]';
      assert.equal(await run('typeof phuketDesktop.updater.syncPreferences'), 'function');
      assert.equal(await run(`${one(silentToggle)}.getAttribute('aria-checked')`), 'true');
      const actual = await run('phuketDesktop.updater.getState()');
      const staged = { ...actual, mode: 'nsis', latestVersion: '9.0.1' };
      wc.send('updater:state', { ...staged, status: 'available', partialBytes: 4_000_000 });
      await wait(`${one('.software-updates')}.innerText.includes('已保留 4.0 MB') && ${one('.software-updates')}.innerText.includes('继续下载')`, '保留断点和手动继续下载');
      wc.send('updater:state', { ...staged, status: 'downloading', silentDownloading: true, progress: { percent: 42, transferred: 4_200_000, total: 10_000_000 } });
      await wait(`${one('.software-updates')}.innerText.includes('正在后台下载 v9.0.1（42%）')`, 'silent download progress');
      wc.send('updater:state', { ...staged, status: 'downloading', progress: { percent: 67, transferred: 6_700_000, total: 10_000_000, resumed: true, differential: true } });
      await wait(`${one('.software-updates')}.innerText.includes('正在续传 · 差分更新')`, '差分续传标签');
      wc.send('updater:state', { ...staged, status: 'downloaded' });
      await click('.sidebar .update-badge.ready');
      await wait(`location.hash === '#updates' && ${one('.software-updates')}.innerText.includes('退出应用时自动静默安装')`, 'staged update destination');
      await click(silentToggle);
      await wait(`${one(silentToggle)}.getAttribute('aria-checked') === 'false' && !${one(silentToggle)}.disabled`, 'saved silent opt-out');
      assert.equal((await api('settings')).autoSilentUpdate, false);
      assert.ok(!(await run(`${one('.update-result.ready')}.textContent`)).includes('退出应用时自动静默安装'));
      await click('.update-result.ready .primary');
      await wait(`${one('dialog[open] h2')}?.textContent === '重启并安装更新？'`, 'explicit restart confirmation');
      await click('dialog[open] [aria-label="关闭"]');
      await click(silentToggle);
      await wait(`${one(silentToggle)}.getAttribute('aria-checked') === 'true' && !${one(silentToggle)}.disabled`, 'saved silent opt-in');
      assert.equal((await api('settings')).autoCheckUpdates, false);
      wc.send('updater:state', actual);
      await click('[aria-label="直连模式"] button:last-child');
      await wait(`!${one(switchSelector)}.disabled && !${one('.adapter-fields')}`, 'skip-proxy mode');
      await click(switchSelector);
      await wait(`${one(switchSelector)}.getAttribute('aria-checked') === 'true' && !${one(switchSelector)}.disabled`, 'enable shared switch');
      await click('.proxy-pill');
      await wait(`${one('.direct-shortcut [role="switch"]')}?.getAttribute('aria-checked') === 'true'`, 'proxy reflects saved preference');
      await click('.direct-shortcut [role="switch"]');
      await wait(`${one('.direct-shortcut')}?.innerText.includes('未启用')`, 'disable shared switch');
    }
  }
  assert.deepEqual(usageReads, [], 'guest account, keys, recharge and proxy usage tabs make no account usage reads');
  await click('.proxy-pill');
  await wait(`location.pathname === '/proxy'`, 'proxy status jump');
  await click('.speed-pill');
  await wait(`location.hash === '#speed' && !!${one('.fast-bar')}`, 'speed controls');
  await click('.account-pill');
  await wait(`${one('dialog[open] h2')}?.textContent === '登录 PhuketAI'`, 'account login');
  await click('dialog[open] button[aria-label="关闭"]');
  await click('.jump-trigger');
  await click('dialog[open] .jump-row');
  await wait(`location.pathname === '/' && !${one('dialog[open]')}`, 'command palette navigation');
  const next = await run(`document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark'`);
  await click(`.titlebar button[aria-label="切换到${next === 'dark' ? '深' : '浅'}色"]`);
  await wait(`document.documentElement.dataset.theme === ${js(next)} && !${one('.window-tools > .icon-btn')}.disabled`, 'theme saved');
  assert.equal((await api('settings')).theme, next);
  assert.equal(win.getBackgroundColor().toLowerCase(), next === 'dark' ? '#09090b' : '#fafafa');

  await api('providers', { appType: 'deepseek-harness', name: 'Smoke upstream', protocol: 'openai-responses',
    baseUrl: 'https://upstream.invalid/v1', model: 'smoke-chat', apiKey: 'sk-smoke-only' }, 'POST');
  await api('providers', { appType: 'deepseek-harness', name: 'Pro500 UltraFast', protocol: 'openai-responses',
    baseUrl: 'https://upstream.invalid/v1', model: 'smoke-chat-long-model-with-wrapping-badges', apiKey: 'sk-smoke-second',
    phuketGroupId: 153, phuketGroupName: 'VIP专属分组 Pro 500 UltraFast', rateMultiplier: 1.5 }, 'POST');
  await reload();
  await click('.client-tile[aria-label="DeepSeek Harness"]');
  const card = 'article.provider[aria-label="Smoke upstream"]';
  await wait(`document.querySelectorAll('article.provider').length === 2`, 'provider comparison cards');
  assert.ok(await sameRowEdge('.provider-settings', 'top') && await sameRowEdge('.provider-actions', 'top'), 'provider card baselines');
  const splitGap = await run(`(() => { const [activate, options] = ${one(`${card} .split`)}.children;
    return options.getBoundingClientRect().left - activate.getBoundingClientRect().right; })()`);
  assert.ok(Math.abs(splitGap) < 0.01, `split button gap: ${splitGap}px`);
  await click(`${card} [aria-label="切换选项"]`);
  await wait(`${one('dialog[open] h2')}?.textContent === '切换供应商'`, 'split button options');
  await click('dialog[open] [aria-label="关闭"]');
  await click(`${card} [role="switch"]`);
  await wait(`${one(`${card} [role="switch"]`)}?.getAttribute('aria-checked') === 'true'`, 'persist failover');
  await click(`${card} .provider-tools .btn`);
  await wait(`${one(`${card} .provider-latency`)}?.textContent.includes('ms')`, 'latency result');
  await click(`${card} .provider-switch > .primary`);
  await wait(`${one('.active-summary strong')}?.textContent === 'Smoke upstream' &&
    ${one('.client-tile[aria-pressed="true"] .dot')}?.title === '已检测本地配置'`, 'switch and observe CLI write');
  assert.match(await run(`${one('.client-tile[aria-pressed="true"]')}.innerText`), /smoke-chat/);
  const provider = (await api('providers')).find(p => p.name === 'Smoke upstream');
  assert.ok(provider.isCurrent && provider.inFailoverQueue && provider.lastTestOk);
  assert.ok((await api('backups')).some(b => b.appType === 'deepseek-harness'));
  console.log('PASS: real provider activation, backup, latency, failover and observed DeepSeek CLI state.');
  await wc.loadURL(new URL('/lab#fast', wc.getURL()).href);
  const lab = 'main div:not([hidden]) > .lab-grid';
  for (const title of ['对比结果', '对话响应']) {
    if (title === '对话响应') await click('main [role="tab"]:last-child');
    await wait(`${one(`${lab} .lab-result h2`)}?.textContent === ${js(title)}`, title);
    const [form, result] = await run(`Array.from(${one(lab)}.children, el => {
      const { top, bottom } = el.getBoundingClientRect(); return [top, bottom];
    })`);
    assert.deepEqual(form, result, `${title}: card borders align`);
    assert.ok(await customChevrons(`${lab} select`), `${title}: single dropdown indicators`);
  }
  await navigate(pages[7]);
  await click('main [role="tab"]:nth-child(3)');
  await wait(`!!${one('.image-prompt-config select')} && !!${one('.image-prompt-path')}`, 'image prompt fields and paths');
  const readyForNative = `document.querySelectorAll('.image-prompt-status-target').length === 3 && ${one('.image-prompt-targets input')}?.checked &&
    ${one('main')}.innerText.includes('去激活 Codex 供应商') && ${one('.image-prompt-preview details')}?.open === false`;
  await wait(readyForNative, 'native-only image setup, provider prerequisite and collapsed script preview');
  for (const [width, columns] of [[1280, 3], [390, 1]]) {
    await viewport(width, 800);
    await wait(`innerWidth === ${width} && ['.image-prompt-status-target', '.image-prompt-targets label'].every(s => {
      const cards = [...document.querySelectorAll(s)].map(el => el.getBoundingClientRect());
      return cards.length === 3 && new Set(cards.map(r => Math.round(r.left))).size === ${columns} &&
        new Set(cards.map(r => Math.round(r.top))).size === ${3 / columns};
    }) && ${one('main')}.scrollWidth <= ${one('main')}.clientWidth + 1`, `native image layout at ${width}px`);
  }
  await viewport(1280, 800);
  assert.equal(await run(`getComputedStyle(${one('.image-prompt-config select')}).appearance`), 'none');
  assert.ok(await run(`Array.from(document.querySelectorAll('.image-prompt-path')).every(p => getComputedStyle(p).overflowWrap === 'anywhere' && p.scrollWidth <= p.clientWidth + 1)`));
  await navigate(pages[4]);
  assert.equal(await run(`getComputedStyle(${one('.local-probes td:nth-child(4)')}).textAlign`), 'right');
  await navigate(pages[3]);
  assert.deepEqual(usageReads, [], 'a current provider still does not unlock account usage');
  await navigate(pages[0]);
  for (const [width, height] of [[920, 620], [390, 780]]) {
    await viewport(width, height);
    await wait(`innerWidth === ${width} && (() => { const b = ${one(footer)}.getBoundingClientRect();
      return b.left < 40 && b.width > 0 && b.top > innerHeight / 2 && b.bottom <= innerHeight && ${one('main')}.scrollWidth <= ${one('main')}.clientWidth + 1; })()`, `sidebar footer and layout at ${width}px`);
  }
  await api('phuket/login', { token: 'smoke-account-session' }, 'POST');
  await reload();
  await navigate(['/usage', '用量', '账户概览']);
  await wait(`${one('.usage-view .metric:nth-child(4) strong')}?.textContent === '17'`, 'signed-in dashboard');
  await navigate(pages[2]);
  await click('main [role="tab"]:nth-child(3)');
  await wait(`${one('main .metric:nth-child(4) strong')}?.textContent === '17'`, 'signed-in group usage');
  assert.ok(usageReads.length >= 2, 'both account dashboards read usage after login');
  assert.deepEqual(errors, []);
  console.log('PASS: zero guest usage reads, both signed-in dashboards, shared bypass controls, 1280x800 card and DNS layout, responsive KPIs; zero renderer errors.');
}

if (process.versions.electron) {
  const electron = await import('electron');
  // Electron emits ready only after its entry module has finished evaluating.
  void exercise(electron).then(() => electron.app.quit(), err => { console.error(err); electron.app.exit(1); });
} else {
  await launch();
}
