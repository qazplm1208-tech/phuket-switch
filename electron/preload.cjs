const { contextBridge, ipcRenderer } = require('electron');

// Never pass the Electron event (or its sender) across the isolated bridge.
function subscribe(channel, callback) {
  if (typeof callback !== 'function') throw new TypeError('Expected a callback');
  const handler = (_event, value) => callback(value);
  ipcRenderer.on(channel, handler);
  return () => { ipcRenderer.removeListener(channel, handler); };
}

async function codexAccounts(action, id, expected) {
  const result = await ipcRenderer.invoke('codex:accounts', action, id, expected);
  if (result.error) throw new Error(result.error);
  return result.data;
}

async function localFeedback(action, input, updateStatus) {
  const result = await ipcRenderer.invoke('feedback:local', action, input, updateStatus)
    .catch(() => { throw new Error('无法访问本机反馈功能，请重新打开反馈窗口。'); });
  if (result.error) throw new Error(result.error);
  return result.data;
}

contextBridge.exposeInMainWorld('phuketDesktop', {
  isElectron: true,
  platform: process.platform,
  appVersion: require('../package.json').version,
  getVersion: () => ipcRenderer.invoke('app:getVersion'),
  updater: {
    getState: () => ipcRenderer.invoke('updater:getState'),
    check: () => ipcRenderer.invoke('updater:check'),
    download: () => ipcRenderer.invoke('updater:download'),
    install: version => ipcRenderer.invoke('updater:install', version),
    syncPreferences: (prefs) => ipcRenderer.invoke('updater:syncPreferences', prefs),
    onStateChange: (cb) => subscribe('updater:state', cb),
  },
  minimize: () => ipcRenderer.invoke('window:minimize'),
  toggleMaximize: () => ipcRenderer.invoke('window:toggleMaximize'),
  close: () => ipcRenderer.invoke('window:close'),
  isMaximized: () => ipcRenderer.invoke('window:isMaximized'),
  onMaximizeChange: (cb) => subscribe('window:maximized', cb),
  setTheme: (theme) => ipcRenderer.invoke('window:setTheme', theme),
  webLogin: () => ipcRenderer.invoke('auth:webLogin'),
  feedback: {
    preview: (input, updateStatus) => localFeedback('preview', input, updateStatus),
    discardPreview: ticket => localFeedback('discardPreview', ticket),
    submit: input => localFeedback('submit', input),
    status: input => localFeedback('status', input),
    result: input => localFeedback('result', input),
    receipts: () => localFeedback('receipts'),
    saveDraft: draft => localFeedback('saveDraft', draft),
    readDraft: () => localFeedback('readDraft'),
    clearDraft: confirmed => localFeedback('clearDraft', confirmed),
  },
  codexAccounts: {
    list: () => codexAccounts('list'),
    threads: (search, next) => codexAccounts('threads', search, next),
    continueThread: (ticket, confirm) => codexAccounts('continue', ticket, confirm),
    transcript: (ticket, confirm) => codexAccounts('transcript', ticket, confirm),
    add: () => codexAccounts('add'),
    cancel: () => codexAccounts('cancel'),
    refresh: id => codexAccounts('refresh', id),
    activate: (id, expected) => codexAccounts('activate', id, expected),
    remove: id => codexAccounts('remove', id),
  },
  openExternal: (url) => ipcRenderer.invoke('app:openExternal', url),
  onTrayChange: (cb) => subscribe('tray:changed', cb),
  quit: () => ipcRenderer.invoke('app:quit'),
});
