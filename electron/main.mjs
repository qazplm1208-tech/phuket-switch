import { app, BrowserWindow, dialog, ipcMain, Menu, nativeImage, nativeTheme, net, safeStorage, session, shell, Tray } from 'electron';
import path from 'node:path';
import { ensureBackend, parseResolvedProxy, request, selectUiURL, stopOwnedBackend, webURL } from './backend.mjs';
import { createTray } from './tray.mjs';
import { createUpdater } from './updater.mjs';
import { createWebLogin } from './web-login.mjs';
import { CodexAccounts } from '../dist/server/codexAccounts.js';
import { accountMessage } from '../dist/server/codexRpc.js';
import { FeedbackClient } from '../dist/server/feedback.js';

const isMac = process.platform === 'darwin';
const isWin = process.platform === 'win32';
const __dirname = import.meta.dirname;
const iconPath = path.join(__dirname, 'icon.png');
const webLogin = createWebLogin(BrowserWindow, iconPath);
let mainWindow = null, tray = null, uiOrigin, windowReady = false, isQuitting = false;
let updater, cleanup, cleanupComplete = false, quitAfterCleanup, codexAccounts;

function prepareQuit() {
  if (!cleanup) {
    isQuitting = true;
    updater?.cancelStartupCheck();
    tray?.destroy(); tray = null;
    cleanup = Promise.allSettled([webLogin.cancel(), codexAccounts?.close(), stopOwnedBackend()]).then(() => { cleanupComplete = true; });
  }
  return cleanup;
}

function quit() { isQuitting = true; app.quit(); }

function showWindow() {
  if (!windowReady || isQuitting || !mainWindow || mainWindow.isDestroyed()) return;
  if (mainWindow.isMinimized()) mainWindow.restore();
  mainWindow.show();
  mainWindow.focus();
}

function notify(channel, value) {
  const contents = mainWindow?.webContents;
  if (contents && !contents.isDestroyed() && webURL(contents.getURL())?.origin === uiOrigin) contents.send(channel, value);
}

function registerIPC() {
  function handle(channel, handler) {
    ipcMain.handle(channel, (event, ...args) => {
      const contents = mainWindow?.webContents;
      if (!contents || event.sender !== contents || event.senderFrame !== contents.mainFrame ||
          webURL(event.senderFrame?.url)?.origin !== uiOrigin) throw new Error('Untrusted desktop IPC sender');
      return handler(mainWindow, ...args);
    });
  }
  handle('window:minimize', (win) => win.minimize());
  handle('window:toggleMaximize', (win) => {
    if (win.isMaximized()) win.unmaximize(); else win.maximize();
  });
  handle('window:close', (win) => win.close());
  handle('window:isMaximized', (win) => win.isMaximized());
  handle('window:setTheme', (win, theme) => win.setBackgroundColor(theme === 'dark' ? '#09090B' : '#FAFAFA'));
  handle('app:openExternal', (_win, value) => {
    const url = webURL(value);
    if (!url) throw new Error('Only HTTP(S) URLs are allowed');
    return shell.openExternal(url.href);
  });
  handle('auth:webLogin', win => isQuitting ? { cancelled: true } : webLogin.open(win));
  // 官方登录仅限受信任的桌面主窗口，不向本地 HTTP 管理端口提供凭据操作。
  codexAccounts = new CodexAccounts({ encryption: safeStorage, open: url => shell.openExternal(url) });
  handle('codex:accounts', async (_win, action, id, expected) => {
    if (isQuitting) return { error: '应用正在退出。' };
    try {
      if (action === 'list') return { data: await codexAccounts.list() };
      if (action === 'threads' || action === 'continue' || action === 'transcript') {
        return { data: await codexAccounts.history(action, id, expected) };
      }
      if (action === 'add') return { data: await codexAccounts.add() };
      if (action === 'cancel') { await codexAccounts.cancel(); return { data: await codexAccounts.list() }; }
      const valid = value => typeof value === 'string' && /^[a-f0-9]{24}$/.test(value);
      if (valid(id)) {
        if (action === 'refresh') return { data: await codexAccounts.refresh(id) };
        if (action === 'remove') return { data: await codexAccounts.remove(id) };
        if (action === 'activate' && (expected === null || valid(expected))) return { data: await codexAccounts.activate(id, expected) };
      }
      return { error: '无效的账号操作，请刷新后重试。' };
    } catch (error) { return { error: accountMessage(error) }; }
  });
  // 只允许现有主窗口经受信任的 IPC 使用本机反馈，不注册管理接口。
  const feedback = new FeedbackClient({ encryption: safeStorage, version: () => app.getVersion(), fetch: globalThis.fetch });
  handle('feedback:local', (_win, action, input, updateStatus) => isQuitting
    ? { error: '应用正在退出。' } : feedback.handle(action, input, updateStatus));
  handle('app:getVersion', () => app.getVersion());
  handle('updater:getState', () => updater.getState());
  handle('updater:check', () => updater.check());
  handle('updater:download', () => updater.download());
  handle('updater:install', (_win, version) => {
    if (typeof version !== 'string' || !version) throw new Error('请确认要安装的版本。');
    return updater.install(version);
  });
  handle('updater:syncPreferences', (_win, prefs) => updater.syncPreferences(prefs));
  handle('app:quit', quit);
}

function createWindow() {
  const win = new BrowserWindow({
    title: 'Phuket Switch', width: 1140, height: 760, minWidth: 920, minHeight: 620,
    backgroundColor: nativeTheme.shouldUseDarkColors ? '#09090B' : '#FAFAFA', show: false,
    ...(isMac ? { titleBarStyle: 'hiddenInset', trafficLightPosition: { x: 14, y: 15 } }
      : { frame: false, autoHideMenuBar: true, icon: iconPath }),
    webPreferences: { preload: path.join(__dirname, 'preload.cjs'), contextIsolation: true, nodeIntegration: false, sandbox: false },
  });
  mainWindow = win;
  win.once('ready-to-show', () => { windowReady = true; showWindow(); });
  win.on('maximize', () => notify('window:maximized', true));
  win.on('unmaximize', () => notify('window:maximized', false));
  win.on('close', (event) => { if (!isQuitting) { event.preventDefault(); win.hide(); } });
  win.once('closed', () => { mainWindow = null; windowReady = false; });
  const contents = win.webContents;
  for (const navigation of ['will-navigate', 'will-redirect']) {
    contents.on(navigation, (event) => { if (webURL(event.url)?.origin !== uiOrigin) event.preventDefault(); });
  }
  contents.setWindowOpenHandler(({ url }) => {
    const target = webURL(url);
    if (target?.protocol === 'https:') void shell.openExternal(target.href).catch(console.error);
    return { action: 'deny' };
  });
  return win;
}

app.commandLine.appendSwitch('proxy-bypass-list', '<-loopback>;localhost;127.0.0.1;[::1]');

async function resolvePhuketProxy() {
  let timer;
  try {
    const result = await Promise.race([session.defaultSession.resolveProxy('https://ai.pukitcore.com'),
      new Promise(resolve => { timer = setTimeout(resolve, 2000, 'DIRECT'); })]);
    return parseResolvedProxy(result);
  } catch { return undefined; } finally { clearTimeout(timer); }
}

if (!app.requestSingleInstanceLock()) {
  app.quit();
} else {
  if (isWin) app.setAppUserModelId('com.phuketcore.switch');
  app.on('window-all-closed', () => { if (!isMac) quit(); });
  app.on('second-instance', showWindow);
  app.on('activate', showWindow);
  app.on('before-quit', event => {
    if (!cleanupComplete) {
      event.preventDefault();
      quitAfterCleanup ??= prepareQuit().then(() => app.quit());
    }
  });
  app.whenReady().then(async () => {
    const ui = selectUiURL(app.isPackaged, process.env.PHUKET_DEV_URL);
    uiOrigin = ui.origin;
    await ensureBackend(() => isQuitting, await resolvePhuketProxy());
    if (isQuitting) return;
    if (isMac) {
      Menu.setApplicationMenu(Menu.buildFromTemplate([
        { label: app.name, submenu: [{ role: 'about' }, { type: 'separator' }, { role: 'hide' }, { role: 'hideOthers' }, { role: 'unhide' }, { type: 'separator' }, { role: 'quit' }] },
        { label: 'Edit', submenu: [{ role: 'undo' }, { role: 'redo' }, { type: 'separator' }, { role: 'cut' }, { role: 'copy' }, { role: 'paste' }, { role: 'selectAll' }] },
        { label: 'Window', submenu: [{ role: 'minimize' }, { role: 'zoom' }, { type: 'separator' }, { role: 'close' }] },
      ]));
    } else Menu.setApplicationMenu(null);
    // A tray/manual check can run before the eight-second startup check. Honor the saved opt-out first.
    const updatePrefs = await request('/settings').catch(() => ({ autoSilentUpdate: false }));
    if (isQuitting) return;
    // 更新请求使用独立的非持久会话，沿用系统网络，不接触主窗口登录态。
    const updateSession = session.fromPartition('phuket-switch-updates', { cache: false });
    updater = createUpdater({ app, net: updateSession, isOnline: () => net.isOnline(), request, notify, prepareQuit, platform: process.platform, arch: process.arch, showInstallError: detail => dialog.showErrorBox('Phuket Switch', detail),
      currentVersion: app.getVersion(), owner: 'qazplm1208-tech', repo: 'phuket-switch' });
    updater.syncPreferences(updatePrefs);
    registerIPC();
    const win = createWindow();
    tray = createTray({ dialog, Menu, nativeImage, Tray, iconPath, isMac, trayIconPath: isMac ? path.join(__dirname, 'trayTemplate.png') : iconPath,
      request, showWindow, quit, updater, notify: topic => notify('tray:changed', topic),
      openUpdates: () => {
        showWindow(); notify('tray:changed', 'updates');
        if (['idle', 'not-available', 'error'].includes(updater.getState().status)) void updater.check();
      } });
    await win.loadURL(ui.href);
    if (!isQuitting) updater.scheduleStartupCheck();
  }).catch((error) => {
    if (!isQuitting) { dialog.showErrorBox('Phuket Switch', error.message); quit(); }
  });
}
