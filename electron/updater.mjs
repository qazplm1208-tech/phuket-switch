import { createUpdateFeed } from './updateFeed.mjs';
import { SwitchUpdater } from './updateInstaller.mjs';
import semver from 'semver';

// Invalid versions are not update candidates. Never coerce an arbitrary Git tag into a version.
export function compareSemver(a, b) {
  return semver.valid(a) && semver.valid(b) ? semver.compare(a, b) : 0;
}

export function normalizeReleaseNotes(raw) {
  if (Array.isArray(raw)) return raw.map(entry => {
    const note = normalizeReleaseNotes(entry?.note);
    return note && [semver.valid(entry?.version), note].filter(Boolean).join('\n');
  }).filter(Boolean).join('\n\n').slice(0, 16000);
  if (typeof raw !== 'string') return '';
  // GitHub's Atom feed can contain HTML; the renderer always displays plain text.
  return raw.replace(/\r\n?/g, '\n').replace(/<li\b[^>]*>/gi, '• ')
    .replace(/<br\s*\/?>|<\/(?:p|li|h[1-6]|div|ul|ol)>/gi, '\n').replace(/<\/?[a-z][^>]*>/gi, '')
    .replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&amp;/g, '&')
    .replace(/\n{3,}/g, '\n\n').trim().slice(0, 16000);
}

function releaseLink(raw, prefix) {
  const url = typeof raw === 'string' && URL.parse(raw);
  return url && !url.username && !url.password && !url.search && !url.hash && url.href.startsWith(prefix) ? url.href : undefined;
}

export function parseGithubRelease(payload, currentVersion, repoUrl, mode = 'portable', arch = process.arch, platform = process.platform) {
  const version = semver.valid(payload?.tag_name);
  if (!version || payload.draft || payload.prerelease || semver.prerelease(version) || compareSemver(version, currentVersion) <= 0) {
    return { status: 'not-available' };
  }
  const releases = `${repoUrl}/releases`;
  const assets = (Array.isArray(payload.assets) ? payload.assets : []).filter(asset => typeof asset?.name === 'string'
    && releaseLink(asset.browser_download_url, `${releases}/download/`));
  let asset;
  if (mode === 'dmg' || (mode === 'dev' && platform === 'darwin')) {
    for (const ext of ['.dmg', '.zip']) {
      const candidates = assets.filter(({ name }) => name.toLowerCase().endsWith(ext));
      asset = candidates.find(({ name }) => name.toLowerCase().slice(0, -ext.length).split(/[^a-z0-9]+/).includes(arch)) ?? candidates[0];
      if (asset) break;
    }
  } else {
    const executables = assets.filter(({ name }) => /\.exe$/i.test(name));
    asset = executables.find(({ name }) => /\bsetup\b/i.test(name) === (mode === 'nsis')) ?? executables[0];
  }
  return { status: 'available', latestVersion: version, releaseName: typeof payload.name === 'string' && payload.name.trim() || `v${version}`,
    releaseNotes: normalizeReleaseNotes(payload.body), releaseDate: payload.published_at || undefined,
    releaseUrl: releaseLink(payload.html_url, `${releases}/tag/`) ?? `${releases}/tag/${encodeURIComponent(payload.tag_name)}`,
    downloadUrl: asset?.browser_download_url };
}

const messages = {
  check: '无法检查更新。请检查网络或代理设置，稍后重试。',
  download: '下载或校验更新失败。请重新检查更新，或前往 GitHub Releases 下载。',
  install: '无法启动安装程序。请退出应用并从 GitHub Releases 下载安装包。',
};
const retryDelays = [30_000, 120_000, 300_000, 900_000, 1800_000, 3600_000];
const timestamp = () => new Date().toISOString();
const positive = n => Number.isFinite(n) && n > 0 ? n : 0;

export function createUpdater({ app, net, isOnline, request, notify, prepareQuit, showInstallError, currentVersion, owner, repo, nativeUpdater, platform = process.platform, arch = process.arch, periodicIntervalMs = 4 * 60 * 60 * 1000 }) {
  const mode = !app.isPackaged ? 'dev' : platform === 'darwin' ? 'dmg'
    : platform === 'win32' ? (process.env.PORTABLE_EXECUTABLE_DIR ? 'portable' : 'nsis') : 'portable';
  const repoUrl = `https://github.com/${owner}/${repo}`;
  const initial = { mode, currentVersion, status: 'idle' };
  let state = initial, checking, activeDownload, installing = false, installErrorReported = false;
  let silentUpdateEnabled = true, autoCheckEnabled = true;
  let scheduled = false, startupTimer, periodicTimer, readingSettings = false, preferenceRevision = 0;
  const feed = createUpdateFeed({ net, owner, repo, currentVersion });
  const autoUpdater = mode === 'nsis' ? (nativeUpdater ?? new SwitchUpdater(feed)) : undefined;
  let retry, checkFailures = 0, downloadFailures = 0, offeredVersion;
  function publish(next) { state = { ...initial, ...next }; notify('updater:state', state); return state; }
  function clearRetry(refresh = false) {
    if (!retry) return;
    clearTimeout(retry.timer);
    clearInterval(retry.poll);
    retry = undefined;
    if (refresh && state.retryAt) {
      const { retryAt, retryOperation, ...next } = state;
      publish(next);
    }
  }
  function planRetry(operation, err) {
    clearRetry();
    if (!scheduled || !autoCheckEnabled || installing || (operation === 'download' && !silentUpdateEnabled)) return {};
    const n = operation === 'download' ? downloadFailures++ : checkFailures++;
    // 定时重新取清单，避免某个已被替换的旧文件长期阻塞后续版本。
    const refreshFeed = operation === 'download' && (n % 3 === 2 || err?.status === 404 || err?.kind === 'integrity');
    const backoff = retryDelays[Math.min(n, retryDelays.length - 1)];
    const minimum = Math.max(err?.retryAfterMs || 0, err?.kind === 'integrity' ? 15 * 60_000 : 0);
    if (backoff >= periodicIntervalMs && minimum <= periodicIntervalMs) return {};
    const delay = Math.max(backoff, minimum);
    const job = retry = { operation, notBefore: Date.now() + minimum };
    const run = () => {
      if (retry !== job) return;
      clearRetry(true);
      void backgroundCheck(false, operation === 'download' && !refreshFeed);
    };
    job.timer = setTimeout(run, delay);
    job.timer.unref?.();
    // 只在重试期间检查本机联网状态，不发探测包。恢复后仍遵守服务端等待时间。
    if (isOnline) {
      let offline = !isOnline();
      job.poll = setInterval(() => {
        if (!isOnline()) offline = true;
        else if (offline && Date.now() >= job.notBefore) run();
      }, 5000);
      job.poll.unref?.();
    }
    return { retryAt: new Date(Date.now() + delay).toISOString(), retryOperation: operation };
  }
  function failCheck(err) {
    if (!checking || checking.failed) return;
    checking.failed = true;
    const prior = checking.previous.status === 'available' ? checking.previous : initial;
    const next = checking.silent ? prior : { status: 'error', error: messages.check, checkedAt: timestamp() };
    publish({ ...next, ...planRetry('check', err) });
  }
  function nativeRelease(info) {
    const version = semver.valid(info?.version);
    return { latestVersion: version, releaseName: info.releaseName || `v${version}`,
      releaseNotes: normalizeReleaseNotes(info.releaseNotes), releaseDate: info.releaseDate,
      releaseUrl: `${repoUrl}/releases/tag/v${version}`, checkedAt: timestamp() };
  }
  function installFailed() {
    if (installErrorReported) return;
    installErrorReported = true;
    // Cleanup already removed the tray and backend. Don't leave a hidden, unusable app.
    autoUpdater.autoInstallOnAppQuit = false;
    try { publish({ status: 'error', error: messages.install, checkedAt: timestamp() }); } finally {
      try { showInstallError(messages.install); } finally { app.quit(); }
    }
  }
  if (autoUpdater) {
    autoUpdater.autoDownload = false;
    autoUpdater.autoInstallOnAppQuit = silentUpdateEnabled;
    autoUpdater.allowPrerelease = false;
    autoUpdater.logger = null;
    autoUpdater.on('checking-for-update', () => publish({ status: 'checking' }));
    autoUpdater.on('update-available', info => {
      if (activeDownload || installing || state.status === 'downloaded') return;
      clearRetry();
      checkFailures = 0;
      if (offeredVersion !== info.version) { offeredVersion = info.version; downloadFailures = 0; }
      publish({ ...nativeRelease(info), status: 'available' });
      if (silentUpdateEnabled && (!checking?.background || (scheduled && autoCheckEnabled))) void download({ silent: true });
    });
    autoUpdater.on('update-not-available', () => {
      clearRetry();
      checkFailures = downloadFailures = 0;
      publish({ status: 'not-available', checkedAt: timestamp() });
    });
    autoUpdater.on('download-progress', p => {
      if (activeDownload) publish({ ...state, progress: {
        percent: Math.min(100, Math.round(positive(p.percent))), transferred: positive(p.transferred), total: positive(p.total), bytesPerSecond: positive(p.bytesPerSecond),
        differential: !!p.differential, resumed: !!p.resumed,
      } });
    });
    autoUpdater.on('update-downloaded', info => {
      activeDownload = undefined;
      clearRetry();
      checkFailures = downloadFailures = 0;
      publish({ ...nativeRelease(info), status: 'downloaded' });
    });
    autoUpdater.on('error', err => {
      if (installing) installFailed();
      else if (activeDownload) downloadFailed(activeDownload, err);
      else if (checking && state.status === 'checking') failCheck(err);
    });
  }

  const checkBlocked = () => installing || state.status === 'downloading' || state.status === 'downloaded';
  async function check({ silent = false, background = false } = {}) {
    if (checking) { if (!silent) { checking.silent = false; checking.background = false; } return state; }
    if (checkBlocked()) return state;
    clearRetry(true);
    checking = { silent, background, previous: state };
    try {
      if (autoUpdater) {
        await autoUpdater.checkForUpdates(); // 由原生事件统一更新状态和候选版本。
      } else {
        publish({ status: 'checking' });
        const release = parseGithubRelease(await feed.manual(), currentVersion, repoUrl, mode, arch, platform);
        checkFailures = 0;
        publish({ ...release, checkedAt: timestamp() });
      }
    } catch (err) { failCheck(err); } finally { checking = undefined; }
    return state;
  }
  function downloadFailed(attempt, err) {
    // 原生更新器可能同时发出 error 并拒绝同一个下载 Promise。
    if (activeDownload !== attempt) return;
    activeDownload = undefined;
    const storageError = err?.kind === 'storage' || ['ENOSPC','EPERM','EACCES','EROFS'].includes(err?.code);
    const next = storageError || err?.kind === 'cancelled' || err?.code === 'ERR_UPDATER_INVALID_SIGNATURE'
      ? {} : planRetry('download', err);
    const retained = !!err?.partialBytes && (!state.progress?.total || err.partialBytes < state.progress.total);
    if (attempt.silent || next.retryAt || retained) {
      const previous = { ...attempt.available, ...next };
      if (retained) previous.partialBytes = err.partialBytes;
      if (storageError) previous.error = '无法写入更新缓存，请检查磁盘空间和目录权限后重试。';
      else if (err?.code === 'ERR_UPDATER_INVALID_SIGNATURE') previous.error = '安装包签名验证失败，未安装此版本。';
      else if (err?.kind === 'integrity') previous.error = '安装包校验未通过，已丢弃损坏文件。';
      else if (!attempt.silent) previous.error = '更新下载中断，请检查网络后重试。';
      publish(previous);
    } else publish({ status: 'error', error: messages.download, checkedAt: timestamp() });
  }
  async function download({ silent = false } = {}) {
    if (!autoUpdater || state.status !== 'available' || activeDownload || installing) throw new Error('当前没有可自动下载的更新。');
    clearRetry();
    const { retryAt, retryOperation, error, partialBytes, ...available } = state;
    const attempt = activeDownload = { silent, available };
    publish({ ...available, status: 'downloading', silentDownloading: silent });
    try { await autoUpdater.downloadUpdate(); } catch (err) { downloadFailed(attempt, err); }
    return state;
  }
  async function install() {
    if (!autoUpdater || state.status !== 'downloaded' || installing) throw new Error('请先完成更新下载。');
    installing = true;
    // Native errors may arrive after quitAndInstall returns. Keep the install phase until exit.
    try { await prepareQuit(); await autoUpdater.quitAndInstall(true, true); }
    catch { installFailed(); }
    return state;
  }
  function updatePeriodicTimer() {
    if (!scheduled || !autoCheckEnabled) {
      clearInterval(periodicTimer); periodicTimer = undefined;
    } else if (!periodicTimer) {
      periodicTimer = setInterval(() => void backgroundCheck(false), periodicIntervalMs);
      periodicTimer.unref?.();
    }
  }
  function syncPreferences({ autoCheckUpdates, autoSilentUpdate }) {
    for (const value of [autoCheckUpdates, autoSilentUpdate]) {
      if (value !== undefined && typeof value !== 'boolean') throw new TypeError('更新偏好必须是布尔值。');
    }
    if (installing) return;
    ++preferenceRevision;
    autoCheckEnabled = autoCheckUpdates ?? autoCheckEnabled;
    const wasSilent = silentUpdateEnabled;
    silentUpdateEnabled = autoSilentUpdate ?? silentUpdateEnabled;
    if (!autoCheckEnabled || (!silentUpdateEnabled && retry?.operation === 'download')) clearRetry(true);
    if (wasSilent && !silentUpdateEnabled && activeDownload?.silent) autoUpdater?.cancelTransfer?.();
    updatePeriodicTimer();
    if (!autoUpdater) return;
    autoUpdater.autoInstallOnAppQuit = silentUpdateEnabled;
    if (!wasSilent && silentUpdateEnabled) {
      if (state.status === 'available') void download({ silent: true });
      // BaseUpdater skips registering its quit handler when a manual download finishes while opted out.
      if (state.status === 'downloaded') autoUpdater.addQuitHandler?.();
    }
  }
  async function backgroundCheck(startup, resumeDownload = false) {
    if (readingSettings || installing || retry || (!startup && (checking || checkBlocked()))) return;
    const revision = preferenceRevision;
    readingSettings = true;
    try {
      const settings = await request('/settings');
      if (!scheduled || revision !== preferenceRevision) return;
      syncPreferences({ autoCheckUpdates: settings.autoCheckUpdates ?? true, autoSilentUpdate: settings.autoSilentUpdate ?? true });
      if (!autoCheckEnabled || (startup && state.status !== 'idle') || checking || checkBlocked()) return;
      if (resumeDownload && state.status === 'available') {
        if (silentUpdateEnabled) await download({ silent: true });
      } else await check({ silent: true, background: true });
    } catch {
      // 读取本地偏好失败时只重试读设置，绝不在未知授权状态下访问更新源。
      if (scheduled && !installing && !retry && !checkBlocked() && revision === preferenceRevision) {
        const next = planRetry(resumeDownload ? 'download' : 'check');
        if (next.retryAt) publish({ ...state, ...next });
      }
    } finally { readingSettings = false; }
  }
  function cancelStartupCheck() {
    scheduled = false; ++preferenceRevision;
    clearRetry(true);
    autoUpdater?.cancelTransfer?.();
    clearTimeout(startupTimer); startupTimer = undefined;
    updatePeriodicTimer();
  }
  function scheduleStartupCheck() {
    if (scheduled) cancelStartupCheck();
    scheduled = true;
    startupTimer = setTimeout(() => { startupTimer = undefined; void backgroundCheck(true); }, 8000);
    startupTimer.unref?.();
    updatePeriodicTimer();
  }
  return { getState: () => state, check, download, install, syncPreferences, scheduleStartupCheck, cancelStartupCheck };
}
