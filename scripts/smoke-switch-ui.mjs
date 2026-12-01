// Run with Node 24 after npm run build. No real account, external service or installed CLI is needed.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const root = path.resolve(import.meta.dirname, '..');
const { version } = JSON.parse(readFileSync(path.join(root, 'package.json'), 'utf8'));
const pages = [
  ['/', '供应商', '客户端总览'], ['/groups', '分组与密钥', 'Smoke catalog'], ['/usage', '用量', '账户概览'],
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
    runtime = createRuntime({ directBypass: { systemRoute: true }, fetch: async url => {
      const endpoint = new URL(url);
      if (endpoint.hostname === 'upstream.invalid') {
        if (endpoint.pathname === '/v1/models') return Response.json({ data: [{ id: 'smoke-chat' }] });
        if (endpoint.pathname === '/v1/usage') return Response.json({ balance: 4 });
      }
      assert.equal(endpoint.pathname, '/api/v1/model-plaza');
      return Response.json({ data: { groups: [{ id: 7, name: 'Smoke catalog', platform: 'openai', models: [] }] } });
    } });
    runtime.db.setState('settings', { ...runtime.db.state('settings'), autoCheckUpdates: false });
    server = createManagementApp(undefined, runtime).listen(0, '127.0.0.1');
    await once(server, 'listening');
    const tmp = path.join(dir, 'tmp'), profile = path.join(dir, 'profile');
    const env = { ...process.env, PHUKET_SWITCH_PORT: String(server.address().port), TMP: tmp, TEMP: tmp, TMPDIR: tmp,
      NODE_COMPILE_CACHE: path.join(tmp, 'compile'), XDG_CACHE_HOME: tmp, XDG_CONFIG_HOME: profile };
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
  const errors = [];
  // Attach before the renderer's first script. CDP observes uncaught exceptions, rejected promises,
  // console.error, and Chromium resource errors across full reloads, without patching the page.
  app.on('web-contents-created', (_event, wc) => {
    wc.on('preload-error', (_e, file, err) => errors.push(`${file}: ${err}`));
    wc.on('render-process-gone', (_e, details) => errors.push(details.reason));
    wc.debugger.attach('1.3');
    wc.debugger.on('message', (_e, method, p) => {
      if (method === 'Runtime.exceptionThrown') errors.push(p.exceptionDetails.exception?.description || p.exceptionDetails.text);
      if (method === 'Runtime.consoleAPICalled' && ['error', 'assert'].includes(p.type)) errors.push(p.args.map(a => a.value ?? a.description).join(' '));
      if (method === 'Log.entryAdded' && p.entry.level === 'error') errors.push(`${p.entry.text} ${p.entry.url || ''}`);
    });
    void Promise.all(['Runtime.enable', 'Log.enable'].map(m => wc.debugger.sendCommand(m))).catch(e => errors.push(e.message));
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
  await heading('欢迎使用 Phuket Switch · 新手使用教程');
  assert.equal(await run('phuketDesktop.isElectron && typeof require === "undefined"'), true);
  assert.equal(win.isVisible(), false);
  assert.ok(!(await api('settings')).seenTutorialVersion);
  assert.equal((await texts(`${guide} .chapter-button`)).length, 4);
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
  assert.deepEqual(await texts(`${guide} .guide-highlight b`), ['新版亮点']);
  await click(`${guide} li:first-child .chapter-body button`);
  await done();
  assert.equal(await run('location.pathname'), '/groups');
  assert.equal((await api('settings')).seenTutorialVersion, version);
  console.log(`PASS: first install, persisted dismissal, same-version reload, manual chapters and v1.0.0 → v${version}.`);

  const nav = 'nav[aria-label="主导航"] a';
  assert.deepEqual(await texts(nav), pages.map(p => p[1]));
  assert.deepEqual(await run(`Array.from(document.querySelectorAll(${js(nav)}), a => a.pathname)`), pages.map(p => p[0]));
  assert.doesNotMatch(await run(`${one('.sidebar')}.innerText`), /子代理|多代理|Harness/i);
  assert.match(await run(`${one('.proxy-pill')}.innerText`), /:15722[\s\S]*已停止/);
  const speedLabels = { standard: '标准', fast: '⚡ Fast', ultrafast: '⚡⚡ UltraFast' };
  assert.deepEqual(await texts('.speed-pill b'), [speedLabels[(await api('fast-mode')).speedMode]]);
  assert.match(await run(`${one('.account-pill')}.innerText`), /登录账户/);
  for (const page of pages) {
    await navigate(page);
    if (page[0] === '/') {
      assert.deepEqual(await texts('.client-heading b'), ['Claude Code', 'Codex', 'GPT Native', 'Gemini CLI', 'Antigravity', 'DeepSeek Harness']);
      await click('.client-tile[aria-label="DeepSeek Harness"]');
      await wait(`${one('main')}.innerText.includes('还没有 DeepSeek Harness 供应商')`, 'select DeepSeek Harness');
    } else if (page[0] === '/usage') {
      assert.deepEqual(await texts('main [role="tab"]'), ['PhuketAI 账户', '本地代理']);
      await click('main [role="tab"]:last-child');
      await wait(`${one('main')}.innerText.includes('暂无本地代理请求')`, 'proxy usage');
    }
  }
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
  assert.equal(win.getBackgroundColor().toLowerCase(), next === 'dark' ? '#121316' : '#f7f8fa');

  await api('providers', { appType: 'deepseek-harness', name: 'Smoke upstream', protocol: 'openai-responses',
    baseUrl: 'https://upstream.invalid/v1', model: 'smoke-chat', apiKey: 'sk-smoke-only' }, 'POST');
  await reload();
  await click('.client-tile[aria-label="DeepSeek Harness"]');
  const card = 'article.provider[aria-label="Smoke upstream"]';
  await click(`${card} [role="switch"]`);
  await wait(`${one(`${card} [role="switch"]`)}?.getAttribute('aria-checked') === 'true'`, 'persist failover');
  await click(`${card} .provider-tools .btn`);
  await wait(`${one(`${card} .provider-latency`)}?.textContent.includes('ms')`, 'latency result');
  await click(`${card} .provider-actions > .primary`);
  await wait(`${one('.active-summary strong')}?.textContent === 'Smoke upstream' &&
    ${one('.client-tile[aria-pressed="true"] .dot')}?.title === '已检测本地配置'`, 'switch and observe CLI write');
  assert.match(await run(`${one('.client-tile[aria-pressed="true"]')}.innerText`), /smoke-chat/);
  const [provider] = await api('providers');
  assert.ok(provider.isCurrent && provider.inFailoverQueue && provider.lastTestOk);
  assert.ok((await api('backups')).some(b => b.appType === 'deepseek-harness'));
  console.log('PASS: real provider activation, backup, latency, failover and observed DeepSeek CLI state.');
  for (const [width, height] of [[920, 620], [390, 780]]) {
    await wc.debugger.sendCommand('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
    await wait(`innerWidth === ${width} && (() => { const b = ${one(footer)}.getBoundingClientRect();
      return b.left < 40 && b.width > 0 && b.top > innerHeight / 2 && b.bottom <= innerHeight && ${one('main')}.scrollWidth <= ${one('main')}.clientWidth + 1; })()`, `sidebar footer and layout at ${width}px`);
  }
  assert.deepEqual(errors, []);
  console.log('PASS: seven routes, both usage sources, six clients, live strip, login, palette, theme, responsive footer; zero renderer errors.');
}

if (process.versions.electron) {
  const electron = await import('electron');
  // Electron emits ready only after its entry module has finished evaluating.
  void exercise(electron).then(() => electron.app.quit(), err => { console.error(err); electron.app.exit(1); });
} else {
  await launch();
}
