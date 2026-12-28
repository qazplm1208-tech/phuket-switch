import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { readFileSync } from 'node:fs';
import { test, type TestContext } from 'node:test';
import { setImmediate as nextTurn } from 'node:timers/promises';
import { APP_VERSION, GITHUB_REPO_OWNER as owner, GITHUB_REPO_NAME as repo, GITHUB_REPO_URL as repoUrl } from '../shared/constants.js';

const { compareSemver, normalizeReleaseNotes, parseGithubRelease, createUpdater } = await import(new URL('../electron/updater.mjs', import.meta.url).href);
const version = '1.0.0';
const asset = (name: string) => ({ name, browser_download_url: `${repoUrl}/releases/download/v1.0.1/${name}` });
const setup = asset('Phuket.Switch.Setup.1.0.1.exe'), portable = asset('Phuket.Switch.1.0.1.exe');
const release = { tag_name: 'v1.0.1', name: 'Maintenance', published_at: '2026-11-24T00:00:00Z', body: 'First\r\nSecond',
  html_url: `${repoUrl}/releases/tag/v1.0.1`, assets: [asset('latest.yml'), setup, portable] };
const opts = { owner, repo, platform: 'win32', arch: 'x64', currentVersion: version, app: { isPackaged: false }, request: async () => ({}),
  notify() {}, prepareQuit: async () => {}, net: { fetch: async () => Response.json(release) } };

test('stable release configuration agrees with the lockfile, updater feed and Windows identity', () => {
  const manifest = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
  const lock = JSON.parse(readFileSync(new URL('../package-lock.json', import.meta.url), 'utf8'));
  assert.equal(APP_VERSION, manifest.version);
  assert.equal(lock.version, APP_VERSION);
  assert.equal(lock.packages[''].version, APP_VERSION);
  assert.equal(manifest.homepage, repoUrl); assert.equal(manifest.repository.url, repoUrl + '.git');
  assert.equal(manifest.build.appId, 'com.phuketcore.switch');
  assert.deepEqual(manifest.build.publish, [{ provider: 'github', owner, repo, releaseType: 'release' }]);
});

test('semver precedence handles v-prefix, numeric components, build metadata and prereleases', () => {
  assert.equal(compareSemver('v1.10.0', '1.2.3'), 1); assert.equal(compareSemver('v1.0.0+build.1', version), 0);
  assert.equal(compareSemver('1.0.0-rc.11', '1.0.0-rc.2'), 1); assert.equal(compareSemver('1.0.0-rc.1', version), -1);
  assert.equal(compareSemver('0.9.1', version), -1); assert.equal(compareSemver('other-tag', version), 0);
});

test('release notes normalize GitHub Markdown, Atom HTML and native changelog arrays to bounded text', () => {
  assert.equal(normalizeReleaseNotes(release.body), 'First\nSecond'); assert.equal(normalizeReleaseNotes(null), '');
  assert.equal(normalizeReleaseNotes([{ version: '1.0.2', note: '<ul><li>A &amp; B</li></ul>' }, { note: 'Fix' }, null]), '1.0.2\n• A & B\n\nFix');
  assert.ok(normalizeReleaseNotes('a'.repeat(50000)).length <= 16000);
});

test('1.x 只显示更高的正式版本，便携版不回退到安装版、原生版或错误架构', () => {
  for (const value of [null, {}, { tag_name: 'v0.9.9' }, { tag_name: 'v1.0.0' }, { ...release, prerelease: true }, { ...release, draft: true },
    { tag_name: 'v3.0.0-beta.1' }, { tag_name: 'release-latest' }, { ...release, tag_name: 'v2.0.0' },
    { ...release, tag_name: 'v1.5.14-preview.1' }]) assert.equal(parseGithubRelease(value, version, repoUrl).status, 'not-available');
  assert.deepEqual(parseGithubRelease(release, version, repoUrl, 'portable', 'x64'), { status: 'available', latestVersion: '1.0.1', releaseName: 'Maintenance',
    releaseDate: release.published_at, releaseNotes: 'First\nSecond', releaseUrl: release.html_url, downloadUrl: portable.browser_download_url });
  assert.equal(parseGithubRelease({ ...release, assets: [portable, setup] }, version, repoUrl, 'nsis', 'x64').downloadUrl, setup.browser_download_url);
  for (const assets of [[setup], [asset('Phuket.Switch.Native.2.0.0.exe')], [asset('Phuket.Switch.1.0.1-arm64.exe')],
    [{ ...portable, browser_download_url: setup.browser_download_url }], [{ ...portable, browser_download_url: portable.browser_download_url.replace('v1.0.1', 'v2.0.0') }]]) {
    assert.equal(parseGithubRelease({ ...release, assets }, version, repoUrl, 'portable', 'x64').downloadUrl, undefined);
  }
  assert.equal(parseGithubRelease(release, version, repoUrl, 'portable', 'arm64').downloadUrl, undefined);
  const unsafe = parseGithubRelease({ ...release, html_url: 'https://example.invalid/tag', assets: [{ ...portable, browser_download_url: 'file:///bad.exe' }] }, version, repoUrl);
  assert.equal(unsafe.downloadUrl, undefined); assert.equal(unsafe.releaseUrl, release.html_url);
});

test('macOS 只选当前架构的 DMG 或 ZIP，缺包时只提供对应版本发布页', () => {
  const dmg = (arch: string) => asset(`Phuket.Switch-1.0.1-${arch}.dmg`), zip = (arch: string) => asset(`Phuket.Switch-1.0.1-${arch}.zip`);
  for (const [arch, other] of [['x64', 'arm64'], ['arm64', 'x64']]) {
    const pick = (assets: ReturnType<typeof asset>[]) => parseGithubRelease({ ...release, assets }, version, repoUrl, 'dmg', arch, 'darwin').downloadUrl;
    const invalid = { ...dmg(arch), browser_download_url: 'https://example.invalid/foreign.dmg' };
    assert.equal(pick([invalid, setup, dmg(other), zip(arch), dmg(arch)]), dmg(arch).browser_download_url);
    assert.equal(pick([zip(arch), dmg(other), invalid]), zip(arch).browser_download_url);
    assert.equal(pick([setup, invalid, zip(other), zip(arch)]), zip(arch).browser_download_url);
    assert.equal(pick([zip(other)]), undefined);
    assert.equal(pick([dmg(other), asset(`Phuket.Switch.Native.2.0.0-${arch}.dmg`)]), undefined);
    const current = asset(`Phuket.Switch.1.0.1-${arch}.zip`);
    assert.equal(pick([dmg(other), current]), current.browser_download_url);
    assert.equal(pick([setup, invalid]), undefined);
  }
});

test('macOS 安装版和开发版均按实际产物命名匹配架构，只允许手动下载', async () => {
  const arm = asset('Phuket.Switch.1.0.1-arm64.dmg'), intel = asset('Phuket.Switch.1.0.1-x64.dmg');
  for (const isPackaged of [false, true]) {
    const u = createUpdater({ ...opts, platform: 'darwin', arch: 'arm64', app: { isPackaged },
      net: { fetch: async () => Response.json({ ...release, assets: [setup, intel, arm] }) } });
    assert.equal(u.getState().mode, isPackaged ? 'dmg' : 'dev');
    assert.equal((await u.check()).downloadUrl, arm.browser_download_url);
    await assert.rejects(u.download()); await assert.rejects(u.install());
  }
});

test('manual portable and dev checks use public GitHub metadata, handle 404 and never install', async t => {
  const previous = process.env.PORTABLE_EXECUTABLE_DIR;
  process.env.PORTABLE_EXECUTABLE_DIR = 'fixture';
  t.after(() => { if (previous === undefined) delete process.env.PORTABLE_EXECUTABLE_DIR; else process.env.PORTABLE_EXECUTABLE_DIR = previous; });
  for (const isPackaged of [true, false]) {
    let status = 200;
    const u = createUpdater({ ...opts, app: { isPackaged }, net: { fetch: async (url: string, init: RequestInit) => {
      if (url === repoUrl + '/releases/latest/download/latest.yml') return new Response(null,{status});
      assert.equal(url, `https://api.github.com/repos/${owner}/${repo}/releases/latest`);
      assert.deepEqual(init.headers, { Accept: 'application/vnd.github+json', 'User-Agent': 'PhuketSwitch/1.0.0' });
      assert.ok(init.signal); assert.equal(init.credentials, 'omit'); return Response.json(release, { status });
    } } });
    assert.equal(u.getState().mode, isPackaged ? 'portable' : 'dev');
    assert.equal((await u.check()).downloadUrl, portable.browser_download_url);
    await assert.rejects(u.install(), /先完成/); await assert.rejects(u.download(), /没有可自动下载/);
    status = 404; assert.equal((await u.check()).status, 'not-available'); assert.ok(u.getState().checkedAt);
    status = 403; assert.equal((await u.check()).status, 'error'); assert.equal((await u.check({ silent: true })).status, 'idle');
  }
});

test('startup waits 8 seconds, respects opt-out and settings failures, and stays idle on offline errors', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval'] });
  let auto = false, availableSettings = true, reads = 0, calls = 0; const statuses: string[] = [];
  const u = createUpdater({ ...opts, request: async (path: string) => { assert.equal(path, '/settings'); reads++; if (!availableSettings) throw Error(); return { autoCheckUpdates: auto }; },
    net: { fetch: async () => { calls++; throw Error('fixture-secret'); } }, notify: (channel: string, s: { status: string }) => { assert.equal(channel, 'updater:state'); statuses.push(s.status); } });
  u.scheduleStartupCheck(); t.mock.timers.tick(7999); assert.equal(reads, 0);
  t.mock.timers.tick(1); await nextTurn(); assert.equal(reads, 1); assert.equal(calls, 0);
  auto = true; availableSettings = false; u.scheduleStartupCheck(); t.mock.timers.tick(8000); await nextTurn(); assert.equal(calls, 0);
  availableSettings = true; u.scheduleStartupCheck(); t.mock.timers.tick(8000); await nextTurn();
  assert.equal(calls, 2); // 公开 API 和正式版清单各试一次。
  assert.deepEqual(statuses.slice(-2), ['checking', 'idle']); assert.equal(u.getState().error, undefined);
  assert.equal(u.getState().retryOperation, 'check'); assert.ok(u.getState().retryAt);
  u.scheduleStartupCheck(); u.cancelStartupCheck(); t.mock.timers.tick(8000); assert.equal(reads, 3);
});

test('default schedule checks after eight seconds, then at the four-hour interval', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval'] });
  const fetch = t.mock.fn(async () => Response.json(release));
  const u = createUpdater({ ...opts, net: { fetch } });
  u.scheduleStartupCheck(); t.after(u.cancelStartupCheck);
  t.mock.timers.tick(8000); await nextTurn(); assert.equal(fetch.mock.callCount(), 1);
  t.mock.timers.tick(4 * 60 * 60 * 1000 - 8001); await nextTurn(); assert.equal(fetch.mock.callCount(), 1);
  t.mock.timers.tick(1); await nextTurn(); assert.equal(fetch.mock.callCount(), 2);
});

test('packaged windows ignore PHUKET_DEV_URL; dev windows accept only local HTTP(S) origins', async () => {
  const { backendURL, selectUiURL } = await import(new URL('../electron/backend.mjs', import.meta.url).href);
  for (const value of ['https://remote.invalid', 'file:///local', 'http://localhost:5173', undefined]) assert.equal(selectUiURL(true, value).href, backendURL.href);
  assert.equal(selectUiURL(false, undefined).href, backendURL.href);
  for (const url of ['http://localhost:5173/', 'http://127.0.0.1:5173/ui', 'https://[::1]:3000/']) assert.equal(selectUiURL(false, url).href, url);
  for (const value of ['https://remote.invalid', 'http://localhost.example', 'http://user@localhost:80', 'file:///local', 'not a URL']) assert.throws(() => selectUiURL(false, value), /loopback/);
});

test('tray speed actions apply the freshly read Codex preset both during and outside takeover', async () => {
  const { createTray } = await import(new URL('../electron/tray.mjs', import.meta.url).href);
  type Item = { type?: string; enabled?: boolean; click?(): void };
  class Tray extends EventEmitter {
    menu: Item[] = []; setToolTip() {} isDestroyed() { return false; } popUpContextMenu(menu: Item[]) { this.menu = menu; }
  }
  const Menu = { buildFromTemplate: (items: Item[]) => items }, nativeImage = { createFromPath: () => ({ resize() {} }) };
  for (const codex of [true, false]) {
    const preset = { speedMode: 'standard', enabled: false, serviceTier: 'default', catalogSpeedVariants: false };
    const writes: unknown[] = [], changed: string[] = [];
    const tray = createTray({ Menu, nativeImage, Tray, showWindow() {}, quit() {}, notify: (topic: string) => changed.push(topic),
      dialog: { showMessageBox: assert.fail }, request: async (route: string, options?: { body: unknown }) => {
        if (route === '/proxy/status') return { running: true, settings: { port: 15722 }, takeover: { codex } };
        assert.equal(route, '/fast-mode'); if (options) writes.push(options); return { ...preset };
      } }) as Tray;
    tray.emit('right-click'); await nextTurn(); preset.catalogSpeedVariants = true;
    const button = tray.menu.filter(row => row.type === 'radio')[1]; assert.ok(button.enabled); button.click!(); await nextTurn();
    assert.deepEqual(writes, [{ method: 'PUT', body: { config: { ...preset, speedMode: 'fast', enabled: true, serviceTier: 'priority' }, applyToCodex: true } }]);
    assert.deepEqual(changed, ['fast-mode']);
  }
});

test('the Mac template tray keeps its Retina image and builds a fresh menu on either mouse button', async () => {
  const { createTray } = await import(new URL('../electron/tray.mjs', import.meta.url).href);
  const menus: unknown[] = [], image = { template: false, setTemplateImage(value: boolean) { this.template = value; }, resize: assert.fail };
  class Tray extends EventEmitter {
    constructor(icon: unknown) { super(); assert.equal(icon, image); }
    setToolTip() {} isDestroyed() { return false; } popUpContextMenu(menu: unknown) { menus.push(menu); }
  }
  let reads = 0;
  const tray = createTray({ isMac: true, trayIconPath: 'trayTemplate.png', Tray, showWindow: assert.fail,
    Menu: { buildFromTemplate: (items: unknown) => items }, nativeImage: { createFromPath(file: string) { assert.equal(file, 'trayTemplate.png'); return image; } },
    request: async () => { reads++; return null; } });
  assert.ok(image.template);
  for (const event of ['click', 'right-click']) { tray.emit(event); await nextTurn(); }
  assert.equal(reads, 4); assert.equal(menus.length, 2); assert.notEqual(menus[0], menus[1]);
});

test('install failures after cleanup are reported without secrets and quit once, including late native errors', async t => {
  const previous = process.env.PORTABLE_EXECUTABLE_DIR; delete process.env.PORTABLE_EXECUTABLE_DIR;
  t.after(() => { if (previous !== undefined) process.env.PORTABLE_EXECUTABLE_DIR = previous; });
  for (const kind of ['throw', 'reject', 'event']) {
    const order: string[] = [], secret = 'installer-private-detail'; let dialog = '';
    const native = Object.assign(new EventEmitter(), { autoInstallOnAppQuit: true, quitAndInstall() {
      order.push('install'); if (kind === 'throw') throw Error(secret); if (kind === 'reject') return Promise.reject(Error(secret));
    } });
    const u = createUpdater({ ...opts, app: { isPackaged: true, quit() { assert.equal(native.autoInstallOnAppQuit, false); order.push('quit'); } }, nativeUpdater: native,
      prepareQuit: async () => { order.push('cleanup'); }, showInstallError(msg: string) { dialog = msg; order.push('dialog'); },
      notify(_: string, s: { status: string }) { if (s.status === 'error') order.push('notify'); } });
    native.emit('update-downloaded', { version: '1.0.1' }); await u.install();
    if (kind === 'event') assert.deepEqual(order, ['cleanup', 'install']);
    native.emit('error', Error(secret)); native.emit('error', Error(secret));
    assert.equal(u.getState().status, 'error'); assert.equal(u.getState().error, dialog); assert.ok(dialog && !dialog.includes(secret));
    assert.deepEqual(order, ['cleanup', 'install', 'notify', 'dialog', 'quit']);
  }
});

function nativeFixture(t: TestContext) {
  const previous = process.env.PORTABLE_EXECUTABLE_DIR; delete process.env.PORTABLE_EXECUTABLE_DIR;
  t.after(() => { if (previous !== undefined) process.env.PORTABLE_EXECUTABLE_DIR = previous; });
  return Object.assign(new EventEmitter(), { autoDownload: true, autoInstallOnAppQuit: false, allowPrerelease: true,
    checkForUpdates: t.mock.fn(async () => {}), downloadUpdate: t.mock.fn(async () => {}), quitAndInstall: t.mock.fn() });
}
const patchInfo = { version: '1.0.1', releaseName: 'Patch', releaseNotes: '<p>Fix</p>' };

test('NSIS auto-download is independent of scheduled checks; live preferences also control installation on quit', async t => {
  const native = nativeFixture(t);
  const u = createUpdater({ ...opts, app: { isPackaged: true }, nativeUpdater: native });
  u.syncPreferences({ autoCheckUpdates: false, autoSilentUpdate: false });
  native.emit('update-available', patchInfo);
  assert.equal(u.getState().status, 'available'); assert.equal(native.autoInstallOnAppQuit, false);
  assert.equal(native.downloadUpdate.mock.callCount(), 0);
  u.syncPreferences({ autoSilentUpdate: true });
  assert.equal(native.downloadUpdate.mock.callCount(), 1); assert.equal(native.autoInstallOnAppQuit, true);
  native.emit('download-progress', { percent: 30 });
  assert.equal(u.getState().silentDownloading, true); assert.equal(u.getState().progress.percent, 30);
  u.syncPreferences({ autoSilentUpdate: false }); u.syncPreferences({ autoSilentUpdate: true });
  assert.equal(native.downloadUpdate.mock.callCount(), 1);
  native.emit('update-downloaded', patchInfo);
  u.syncPreferences({ autoSilentUpdate: false }); assert.equal(native.autoInstallOnAppQuit, false);
  u.syncPreferences({ autoSilentUpdate: true }); assert.equal(native.autoInstallOnAppQuit, true);
  assert.equal(native.quitAndInstall.mock.callCount(), 0, 'no background event may restart the app');
});

test('normal NSIS quit honors the latest opt-in, even for a download staged while opted out', async t => {
  const prior = process.env.PORTABLE_EXECUTABLE_DIR; delete process.env.PORTABLE_EXECUTABLE_DIR;
  t.after(() => { if (prior !== undefined) process.env.PORTABLE_EXECUTABLE_DIR = prior; });
  const { NsisUpdater } = await import('electron-updater');
  for (const enabledAtQuit of [false, true]) {
    let onQuit: ((code: number) => void) | undefined;
    const adapter = { version, onQuit: (cb: (code: number) => void) => { onQuit = cb; } };
    const native = new NsisUpdater(null, adapter as ConstructorParameters<typeof NsisUpdater>[1]);
    // Exercise BaseUpdater's actual quit hook; never launch an installer in the test process.
    const hooks = native as unknown as { install(silent: boolean, relaunch: boolean): boolean; addQuitHandler(): void };
    const install = t.mock.method(hooks, 'install', () => true);
    const u = createUpdater({ ...opts, app: { isPackaged: true }, nativeUpdater: native });
    u.syncPreferences({ autoSilentUpdate: false });
    native.emit('update-downloaded', { ...patchInfo, downloadedFile: 'test.exe', files: [], path: 'test.exe', sha512: '', releaseDate: release.published_at });
    hooks.addQuitHandler();
    assert.equal(typeof onQuit, 'undefined');
    u.syncPreferences({ autoSilentUpdate: true });
    if (!enabledAtQuit) u.syncPreferences({ autoSilentUpdate: false });
    assert.equal(install.mock.callCount(), 0); assert.ok(onQuit); onQuit(0);
    assert.deepEqual(install.mock.calls.map(call => call.arguments), enabledAtQuit ? [[true, false]] : []);
  }
});

test('NSIS silent failure restores the exact offer; a manual retry reports a sanitized error', async t => {
  const native = nativeFixture(t), statuses: string[] = []; let offer: unknown;
  const u = createUpdater({ ...opts, app: { isPackaged: true }, nativeUpdater: native,
    notify: (_: string, state: { status: string }) => { statuses.push(state.status); if (state.status === 'available') offer ??= state; } });
  native.downloadUpdate.mock.mockImplementation(async () => {
    native.emit('download-progress', { percent: 12 }); native.emit('error', Error('private download detail'));
    throw Error('private download detail');
  });
  native.checkForUpdates.mock.mockImplementation(async () => { native.emit('update-available', patchInfo); });
  await u.check(); await nextTurn();
  assert.equal(native.downloadUpdate.mock.callCount(), 1);
  assert.deepEqual(statuses, ['available', 'downloading', 'downloading', 'available']);
  assert.deepEqual(u.getState(), offer); assert.ok(u.getState().checkedAt);
  assert.equal(u.getState().releaseNotes, 'Fix'); assert.equal(u.getState().releaseUrl, release.html_url);
  await u.download(); assert.equal(u.getState().status, 'error');
  assert.ok(!u.getState().error.includes('private')); assert.equal(statuses.filter(s => s === 'error').length, 1);
});

test('周期检查跳过忙碌任务，已下载时仍查新但不重复下载', async t => {
  t.mock.timers.enable({ apis: ['setInterval', 'setTimeout'] });
  const native = nativeFixture(t);
  const prefs = { autoCheckUpdates: true, autoSilentUpdate: false };
  const request = t.mock.fn(async () => ({ ...prefs }));
  const u = createUpdater({ ...opts, request, periodicIntervalMs: 100, app: { isPackaged: true }, nativeUpdater: native });
  const tick = async () => { t.mock.timers.tick(100); await nextTurn(); };
  u.scheduleStartupCheck(); t.after(u.cancelStartupCheck);
  let finish!: () => void;
  native.checkForUpdates.mock.mockImplementationOnce(() => new Promise<void>(r => { finish = r; }));
  await tick(); assert.equal(native.autoInstallOnAppQuit, false); assert.equal(native.checkForUpdates.mock.callCount(), 1);
  await tick(); assert.equal(request.mock.callCount(), 1); finish(); await nextTurn();
  prefs.autoSilentUpdate = true;
  native.checkForUpdates.mock.mockImplementation(async () => { native.emit('update-available', patchInfo); });
  native.downloadUpdate.mock.mockImplementationOnce(async () => { throw Error('offline'); });
  await tick(); assert.equal(native.autoInstallOnAppQuit, true); assert.equal(u.getState().status, 'available');
  await tick(); assert.equal(native.downloadUpdate.mock.callCount(), 2); assert.equal(u.getState().status, 'downloading');
  await tick(); native.emit('update-downloaded', patchInfo); await tick();
  assert.equal(request.mock.callCount(), 4); assert.equal(native.checkForUpdates.mock.callCount(), 4);
  assert.equal(native.downloadUpdate.mock.callCount(), 2); assert.equal(u.getState().status, 'downloaded');
  assert.equal(native.quitAndInstall.mock.callCount(), 0);
});

test('重新启用自动检查会立即补查一次，不重复注册定时器，退出时取消待补查任务', async t => {
  t.mock.timers.enable({ apis: ['setInterval', 'setTimeout'] });
  const prefs = { autoCheckUpdates: true }, request = t.mock.fn(async () => ({ ...prefs }));
  const fetch = t.mock.fn(async () => Response.json(release));
  const u = createUpdater({ ...opts, periodicIntervalMs: 100, request, net: { fetch } });
  const tick = async (ms: number) => { t.mock.timers.tick(ms); await nextTurn(); };
  u.scheduleStartupCheck(); t.after(u.cancelStartupCheck);
  prefs.autoCheckUpdates = false; await tick(100); assert.equal(fetch.mock.callCount(), 0);
  await tick(300); assert.equal(request.mock.callCount(), 1);
  prefs.autoCheckUpdates = true; u.syncPreferences(prefs); u.syncPreferences(prefs);
  await nextTurn(); assert.equal(fetch.mock.callCount(), 1);
  await tick(99); assert.equal(fetch.mock.callCount(), 1); await tick(1); assert.equal(fetch.mock.callCount(), 2);
  u.syncPreferences({ autoCheckUpdates: false }); await tick(300); assert.equal(request.mock.callCount(), 3);
  u.syncPreferences(prefs); u.cancelStartupCheck(); await tick(9000);
  assert.equal(fetch.mock.callCount(), 2); assert.equal(request.mock.callCount(), 3);
});

test('cancel or live opt-out during a settings read prevents a stale background check', async t => {
  t.mock.timers.enable({ apis: ['setInterval', 'setTimeout'] });
  for (const cancel of [true, false]) {
    let resolve!: (v: object) => void;
    const fetch = t.mock.fn(async () => Response.json(release));
    const u = createUpdater({ ...opts, request: () => new Promise(r => { resolve = r; }), net: { fetch } });
    u.scheduleStartupCheck(); t.mock.timers.tick(8000);
    if (cancel) u.cancelStartupCheck(); else u.syncPreferences({ autoCheckUpdates: false });
    resolve({ autoCheckUpdates: true }); await nextTurn(); assert.equal(fetch.mock.callCount(), 0); assert.equal(u.getState().status, 'idle');
    u.cancelStartupCheck();
  }
});

test('NSIS manual native events drive download state and explicit silent restart waits for cleanup', async t => {
  const native = nativeFixture(t);
  let finishCleanup!: () => void;
  const states: string[] = [], cleanup = new Promise<void>(resolve => { finishCleanup = resolve; });
  const u = createUpdater({ ...opts, app: { isPackaged: true }, nativeUpdater: native, prepareQuit: () => cleanup,
    notify: (_: string, s: { status: string }) => states.push(s.status) });
  assert.deepEqual([native.autoDownload, native.autoInstallOnAppQuit, native.allowPrerelease], [false, true, false]);
  assert.equal(u.getState().mode, 'nsis'); await assert.rejects(u.install());
  native.checkForUpdates.mock.mockImplementation(async () => { native.emit('checking-for-update'); native.emit('update-not-available'); });
  assert.equal((await u.check()).status, 'not-available');
  native.checkForUpdates.mock.mockImplementation(async () => { native.emit('error', Error('fixture-secret')); throw Error('fixture-secret'); });
  assert.equal((await u.check({ silent: true })).status, 'idle'); assert.equal((await u.check()).status, 'error'); assert.ok(!JSON.stringify(u.getState()).includes('fixture-secret'));
  const info = patchInfo;
  u.syncPreferences({ autoSilentUpdate: false });
  native.checkForUpdates.mock.mockImplementation(async () => { native.emit('checking-for-update'); native.emit('update-available', info); });
  assert.equal((await u.check()).status, 'available'); assert.equal(native.downloadUpdate.mock.callCount(), 0);
  native.downloadUpdate.mock.mockImplementation(async () => { native.emit('download-progress', { percent: 42, transferred: 42, total: 100, bytesPerSecond: 3 }); });
  await u.download(); assert.equal(u.getState().progress.percent, 42); assert.equal((await u.check()).status, 'downloading');
  await assert.rejects(u.install()); native.emit('update-downloaded', info); assert.equal((await u.check()).status, 'downloaded');
  await assert.rejects(u.install('1.0.9999'), /重新确认/);
  const installing = u.install(info.version); await assert.rejects(u.install()); assert.equal(native.quitAndInstall.mock.callCount(), 0);
  finishCleanup(); await installing; assert.deepEqual(native.quitAndInstall.mock.calls[0].arguments, [true, true]);
  assert.ok(states.includes('downloading') && states.includes('downloaded')); assert.equal(u.getState().releaseNotes, 'Fix');
});

test('网络检查失败按 30 秒、2 分钟退避，重连可提前恢复，检查成功清除重试', async t=>{
  t.mock.timers.enable({apis:['Date','setInterval','setTimeout'],now:Date.now()});
  const native=nativeFixture(t);
  let online=true, failures=2;
  native.checkForUpdates.mock.mockImplementation(async()=>{
    native.emit('checking-for-update');
    if(failures-->0){
      const err=Error('不记录临时地址或连接信息');
      native.emit('error',err);throw err;
    }
    native.emit('update-not-available',{version});
  });
  const u=createUpdater({...opts,app:{isPackaged:true},nativeUpdater:native,isOnline:()=>online});
  const tick=async(ms:number)=>{t.mock.timers.tick(ms);await nextTurn();};
  u.scheduleStartupCheck(); t.after(u.cancelStartupCheck);
  await tick(8000);
  assert.equal(Date.parse(u.getState().retryAt)-Date.now(),30000);
  assert.doesNotMatch(JSON.stringify(u.getState()),/临时地址/);
  await tick(29999);assert.equal(native.checkForUpdates.mock.callCount(),1);
  await tick(1);assert.equal(native.checkForUpdates.mock.callCount(),2);
  assert.equal(Date.parse(u.getState().retryAt)-Date.now(),120000);
  online=false;await tick(5000);online=true;await tick(5000);
  assert.equal(native.checkForUpdates.mock.callCount(),3);
  assert.equal(u.getState().status,'not-available');
  assert.equal(u.getState().retryAt,undefined);
  await tick(200000);assert.equal(native.checkForUpdates.mock.callCount(),3);
});

test('已就绪版本可手动和自动复查，失败或清单倒退不丢安装许可，新版本才开始下载', async t => {
  t.mock.timers.enable({ apis: ['Date', 'setInterval', 'setTimeout'], now: Date.now() });
  const native = nativeFixture(t);
  const u = createUpdater({ ...opts, app: { isPackaged: true }, nativeUpdater: native });
  const tick = async (ms: number) => { t.mock.timers.tick(ms); await nextTurn(); };
  const ready = { ...patchInfo, version: '1.0.2', sha512: '已校验' };
  native.emit('update-downloaded', ready);
  u.scheduleStartupCheck(); t.after(u.cancelStartupCheck);
  native.checkForUpdates.mock.mockImplementationOnce(async () => {
    native.emit('checking-for-update');
    const err = Error('不得出现在界面上的地址');
    native.emit('error', err); throw err;
  });
  native.checkForUpdates.mock.mockImplementation(async () => {
    native.emit('checking-for-update');
    native.emit('update-available', patchInfo);
  });
  const failed = await u.check();
  assert.equal(failed.status, 'downloaded'); assert.equal(failed.latestVersion, '1.0.2');
  assert.equal(failed.retryOperation, 'check'); assert.doesNotMatch(failed.error, /不得出现/);
  assert.equal(native.autoInstallOnAppQuit, true);
  await tick(30_000);
  assert.equal(native.checkForUpdates.mock.callCount(), 2);
  assert.equal(u.getState().retryAt, undefined);
  assert.equal(u.getState().latestVersion, '1.0.2');
  native.emit('update-not-available', { version });
  native.emit('update-available', { ...ready, sha512: '替换过的包' });
  assert.match(u.getState().error, /清单已变化/);
  assert.equal(native.downloadUpdate.mock.callCount(), 0);
  const newer = { ...patchInfo, version: '1.0.3' };
  native.checkForUpdates.mock.mockImplementation(async () => { native.emit('update-available', newer); });
  native.downloadUpdate.mock.mockImplementationOnce(async () => { throw Error('断网'); });
  native.downloadUpdate.mock.mockImplementation(async () => { native.emit('update-downloaded', newer); });
  await u.check(); await nextTurn();
  assert.equal(u.getState().latestVersion, '1.0.3');
  assert.equal(u.getState().readyVersion, '1.0.2');
  assert.equal(u.getState().retryOperation, 'download');
  await tick(30_000);
  assert.equal(u.getState().status, 'downloaded'); assert.equal(u.getState().latestVersion, '1.0.3');
  assert.equal(u.getState().readyVersion, undefined);
  assert.equal(native.quitAndInstall.mock.callCount(), 0);
});

test('自动检查重新启用时丢弃还在读取的旧偏好，只按新偏好补查一次', async t => {
  t.mock.timers.enable({ apis: ['setInterval', 'setTimeout'] });
  const native = nativeFixture(t);
  let finish!: (value: object) => void;
  let reads = 0;
  const request = async () => ++reads === 1 ? new Promise(resolve => { finish = resolve; }) : { autoCheckUpdates: true, autoSilentUpdate: false };
  const u = createUpdater({ ...opts, request, app: { isPackaged: true }, nativeUpdater: native });
  u.scheduleStartupCheck(); t.after(u.cancelStartupCheck);
  t.mock.timers.tick(8_000);
  u.syncPreferences({ autoCheckUpdates: false });
  u.syncPreferences({ autoCheckUpdates: true });
  finish({ autoCheckUpdates: false }); await nextTurn();
  assert.equal(reads, 2);
  assert.equal(native.checkForUpdates.mock.callCount(), 1);
  assert.equal(native.autoInstallOnAppQuit, false);
});

test('下载中重开自动检查不打断传输，完成后查新一次，不重下原包', async t => {
  t.mock.timers.enable({ apis: ['setInterval', 'setTimeout'] });
  const native = nativeFixture(t);
  const u = createUpdater({ ...opts, app: { isPackaged: true }, nativeUpdater: native });
  u.syncPreferences({ autoCheckUpdates:false });
  u.scheduleStartupCheck(); t.after(u.cancelStartupCheck);
  let flushed!: () => void;
  native.downloadUpdate.mock.mockImplementationOnce(() => new Promise<void>(resolve => { flushed = resolve; }));
  native.checkForUpdates.mock.mockImplementation(async () => { native.emit('update-available', patchInfo); });
  await u.check();
  assert.equal(u.getState().status, 'downloading');
  u.syncPreferences({ autoCheckUpdates:true }); await nextTurn();
  assert.equal(native.checkForUpdates.mock.callCount(), 1);
  native.emit('update-downloaded', patchInfo); await nextTurn();
  assert.equal(native.checkForUpdates.mock.callCount(), 1);
  flushed(); await nextTurn();
  assert.equal(native.checkForUpdates.mock.callCount(), 2);
  assert.equal(native.downloadUpdate.mock.callCount(), 1);
  assert.equal(u.getState().status, 'downloaded');
});

test('网络恢复也不提前越过上游限流；下载失败单独重试，不再次检查或启动安装程序',async t=>{
  t.mock.timers.enable({apis:['Date','setInterval','setTimeout'],now:Date.now()});
  const native=nativeFixture(t);
  let online=false;
  native.checkForUpdates.mock.mockImplementation(async()=>{native.emit('update-available',patchInfo);});
  native.downloadUpdate.mock.mockImplementationOnce(async()=>{
    native.emit('download-progress',{total:1000,transferred:320,percent:32});
    const err=Object.assign(Error('临时文件地址，不得转发'),{partialBytes:320,retryAfterMs:65000});
    native.emit('error',err);throw err;
  });
  native.downloadUpdate.mock.mockImplementation(async()=>{native.emit('update-downloaded',patchInfo);});
  const u=createUpdater({...opts,app:{isPackaged:true},nativeUpdater:native,isOnline:()=>online});
  const tick=async(ms:number)=>{t.mock.timers.tick(ms);await nextTurn();};
  u.scheduleStartupCheck();t.after(u.cancelStartupCheck);
  await tick(8000);
  assert.equal(u.getState().partialBytes,320);
  assert.equal(u.getState().retryOperation,'download');
  assert.equal(Date.parse(u.getState().retryAt)-Date.now(),65000);
  assert.doesNotMatch(JSON.stringify(u.getState()),/临时文件/);
  online=true;await tick(64999);
  assert.equal(native.downloadUpdate.mock.callCount(),1);
  await tick(1);await tick(100000);
  assert.equal(native.downloadUpdate.mock.callCount(),2);
  assert.equal(native.checkForUpdates.mock.callCount(),1);
  assert.equal(native.quitAndInstall.mock.callCount(),0);
  assert.equal(u.getState().status,'downloaded');
  assert.equal(u.getState().retryAt,undefined);
});

test('用户手动继续、停用检查、停用静默下载或正常退出均清除旧下载定时器',async t=>{
  t.mock.timers.enable({apis:['Date','setInterval','setTimeout'],now:Date.now()});
  for(const action of ['continue','check','silent','exit']){
    const native=nativeFixture(t);
    native.checkForUpdates.mock.mockImplementation(async()=>{native.emit('update-available',patchInfo);});
    native.downloadUpdate.mock.mockImplementationOnce(async()=>{throw Error('断线');});
    native.downloadUpdate.mock.mockImplementation(async()=>{native.emit('update-downloaded',patchInfo);});
    const u=createUpdater({...opts,app:{isPackaged:true},nativeUpdater:native});
    u.scheduleStartupCheck();t.mock.timers.tick(8000);await nextTurn();
    assert.equal(u.getState().retryOperation,'download');
    if(action==='continue')await u.download();
    if(action==='check')u.syncPreferences({autoCheckUpdates:false});
    if(action==='silent')u.syncPreferences({autoSilentUpdate:false});
    if(action==='exit')u.cancelStartupCheck();
    assert.equal(u.getState().retryAt,undefined);
    t.mock.timers.tick(3600_000);await nextTurn();
    assert.equal(native.downloadUpdate.mock.callCount(),action==='continue'?2:1,action);
    assert.equal(native.checkForUpdates.mock.callCount(),1);
    u.cancelStartupCheck();
  }
});

test('读取更新偏好暂时失败只重试本地读取，发现关闭检查后不访问外网',async t=>{
  t.mock.timers.enable({apis:['Date','setInterval','setTimeout'],now:Date.now()});
  let reads=0;
  const request=async()=>{if(++reads===1)throw Error();return {autoCheckUpdates:false};};
  const native=nativeFixture(t),u=createUpdater({...opts,app:{isPackaged:true},request,nativeUpdater:native});
  u.scheduleStartupCheck();t.after(u.cancelStartupCheck);
  for(const ms of [8000,30000,4*3600_000]){t.mock.timers.tick(ms);await nextTurn();}
  assert.equal(native.checkForUpdates.mock.callCount(),0);
  assert.equal(reads,2);assert.equal(u.getState().retryAt,undefined);
});
