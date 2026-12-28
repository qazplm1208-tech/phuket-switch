import { createUpdateFeed, installerName, legacyStable } from './updateFeed.mjs';
import { installerPresent, SwitchUpdater, verifyInstaller } from './updateInstaller.mjs';
import semver from 'semver';

// 不把任意标签强制转换成更新版本。
export function compareSemver(a, b) {
  return semver.valid(a) && semver.valid(b) ? semver.compare(a, b) : 0;
}

export function normalizeReleaseNotes(raw) {
  if (Array.isArray(raw)) return raw.map(entry => {
    const note = normalizeReleaseNotes(entry?.note);
    return note && [semver.valid(entry?.version), note].filter(Boolean).join('\n');
  }).filter(Boolean).join('\n\n').slice(0, 16000);
  if (typeof raw !== 'string') return '';
  // GitHub 更新说明可能包含 HTML，渲染端只显示纯文本。
  return raw.replace(/\r\n?/g, '\n').replace(/<li\b[^>]*>/gi, '• ')
    .replace(/<br\s*\/?>|<\/(?:p|li|h[1-6]|div|ul|ol)>/gi, '\n').replace(/<\/?[a-z][^>]*>/gi, '')
    .replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&amp;/g, '&')
    .replace(/\n{3,}/g, '\n\n').trim().slice(0, 16000);
}

export function parseGithubRelease(payload, currentVersion, repoUrl, mode = 'portable', arch = process.arch, platform = process.platform) {
  const tag = payload?.tag_name;
  const version = typeof tag === 'string' && tag.replace(/^v/, '');
  if (!legacyStable(version) || payload.draft || payload.prerelease || compareSemver(version, currentVersion) <= 0) {
    return { status: 'not-available' };
  }
  const releases = `${repoUrl}/releases`;
  const assets = Array.isArray(payload.assets) ? payload.assets : [];
  const names = [];
  if (mode === 'dmg' || (mode === 'dev' && platform === 'darwin')) {
    if (arch === 'x64' || arch === 'arm64') {
      for (const ext of ['dmg', 'zip']) {
        names.push(`Phuket.Switch.${version}-${arch}.${ext}`, `Phuket.Switch-${version}-${arch}.${ext}`);
      }
    }
  } else if (arch === 'x64' && (mode === 'nsis' || mode === 'portable' || platform === 'win32')) {
    names.push(mode === 'nsis' ? installerName(version) : `Phuket.Switch.${version}.exe`);
  }
  // 版本、文件名和链接必须逐项吻合；缺包时只打开对应版本发布页，不猜另一个架构或安装方式。
  const name = names.find(name => assets.some(a => a?.name === name && a.browser_download_url === `${releases}/download/${tag}/${name}`));
  return { status: 'available', latestVersion: version, releaseName: typeof payload.name === 'string' && payload.name.trim() || `v${version}`,
    releaseNotes: normalizeReleaseNotes(payload.body), releaseDate: payload.published_at || undefined,
    releaseUrl: `${releases}/tag/${tag}`, downloadUrl: name && `${releases}/download/${tag}/${name}` };
}

const messages = {
  check: '无法检查更新。请检查网络或代理设置，稍后重试。',
  missing: '已下载的更新包丢失、损坏或无法读取，请重新下载。',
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
  let state = initial, checking, activeDownload, ready, installing = false, installErrorReported = false;
  let finishingDownload = false, invalidated = false;
  let silentUpdateEnabled = true, autoCheckEnabled = true;
  let scheduled = false, startupTimer, periodicTimer, readingSettings = false, preferenceRevision = 0, recheckPending = false;
  const feed = createUpdateFeed({ net, owner, repo, currentVersion });
  const autoUpdater = mode === 'nsis' ? (nativeUpdater ?? new SwitchUpdater(feed)) : undefined;
  let retry, checkFailures = 0, downloadFailures = 0, offeredVersion;
  function publish(next) {
    state = { ...initial, ...next };
    delete state.readyVersion;
    if (ready && state.status === 'available') state.readyVersion = ready.version;
    notify('updater:state', state);
    return state;
  }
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
    if (err?.kind === 'channel') return keepReadyOrCurrent();
    const prior = ['available', 'downloaded'].includes(checking.previous.status) ? checking.previous : initial;
    const next = checking.silent ? prior : { ...(prior === initial ? { status: 'error' } : prior), error: messages.check, checkedAt: timestamp() };
    publish({ ...next, ...planRetry('check', err) });
  }
  function nativeRelease(info) {
    const version = semver.valid(info?.version);
    return { latestVersion: version, releaseName: info.releaseName || `v${version}`,
      releaseNotes: normalizeReleaseNotes(info.releaseNotes), releaseDate: info.releaseDate,
      releaseUrl: `${repoUrl}/releases/tag/v${version}`, checkedAt: timestamp() };
  }
  function keepReadyOrCurrent(info) {
    clearRetry();
    checkFailures = downloadFailures = 0;
    if (!ready) return publish({ status: 'not-available', checkedAt: timestamp() });
    // 缓存或清单倒退不能用另一个版本替换已经验过的包，也不能接管它的安装许可。
    autoUpdater.restoreReadyOffer?.();
    const changed = info?.version === ready.version && info.sha512 && info.sha512 !== ready.sha512;
    return publish({ ...nativeRelease(ready), status: 'downloaded',
      ...(changed && { error: '同一版本的更新清单已变化，已保留原先校验通过的安装包。' }) });
  }
  function forgetReady(retryDownload) {
    const lost = ready;
    ready = undefined;
    invalidated = true;
    autoUpdater.autoInstallOnAppQuit = false;
    autoUpdater.forgetInstaller?.();
    if (state.status === 'downloaded') {
      const retryState = retryDownload && !retry ? planRetry('download') : {};
      publish({ ...state, ...nativeRelease(lost), status: 'available', error: messages.missing, ...retryState });
    } else publish({ ...state, error: messages.missing });
  }
  function getState() {
    if (!installing && !checking && !activeDownload && ready?.downloadedFile && !installerPresent(ready)) forgetReady(true);
    return state;
  }
  function installFailed() {
    if (installErrorReported) return;
    installErrorReported = true;
    // 清理后托盘和后端都已退出，不能让窗口留在不可用的隐藏状态。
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
      if (activeDownload || installing) return;
      if (!legacyStable(info?.version) || info.draft || info.prerelease || (ready && compareSemver(info.version, ready.version) <= 0)) {
        return keepReadyOrCurrent(info);
      }
      clearRetry();
      checkFailures = 0;
      if (offeredVersion !== info.version) { offeredVersion = info.version; downloadFailures = 0; }
      publish({ ...nativeRelease(info), status: 'available' });
      if (silentUpdateEnabled && (!checking?.background || (scheduled && autoCheckEnabled))) void download({ silent: true });
    });
    autoUpdater.on('update-not-available', keepReadyOrCurrent);
    autoUpdater.on('download-progress', p => {
      if (activeDownload) publish({ ...state, progress: {
        percent: Math.min(100, Math.round(positive(p.percent))), transferred: positive(p.transferred), total: positive(p.total), bytesPerSecond: positive(p.bytesPerSecond),
        differential: !!p.differential, resumed: !!p.resumed,
      } });
    });
    autoUpdater.on('update-downloaded', info => {
      activeDownload = undefined;
      clearRetry();
      if (!legacyStable(info?.version) || info.draft || info.prerelease) {
        invalidated = true;
        autoUpdater.autoInstallOnAppQuit = false;
        return keepReadyOrCurrent();
      }
      ready = info;
      invalidated = false;
      autoUpdater.autoInstallOnAppQuit = silentUpdateEnabled;
      checkFailures = downloadFailures = 0;
      publish({ ...nativeRelease(info), status: 'downloaded' });
      runPendingCheck();
    });
    autoUpdater.on('error', err => {
      if (installing) installFailed();
      else if (activeDownload) downloadFailed(activeDownload, err);
      else if (checking && state.status === 'checking') failCheck(err);
    });
  }

  const checkBlocked = () => installing || !!activeDownload || finishingDownload;
  async function check({ silent = false, background = false } = {}) {
    if (checking) { if (!silent) { checking.silent = false; checking.background = false; } return state; }
    if (checkBlocked()) return state;
    recheckPending = false;
    clearRetry(true);
    checking = { silent, background, previous: state };
    try {
      if (autoUpdater) {
        if (ready?.downloadedFile && !await verifyInstaller(ready)) {
          forgetReady(false);
          checking.previous = state;
        }
        if (checking.background && (!scheduled || !autoCheckEnabled)) return state;
        await autoUpdater.checkForUpdates(); // 由原生事件统一更新状态和候选版本。
      } else {
        publish({ status: 'checking' });
        const release = parseGithubRelease(await feed.manual(), currentVersion, repoUrl, mode, arch, platform);
        checkFailures = 0;
        publish({ ...release, checkedAt: timestamp() });
      }
    } catch (err) { failCheck(err); } finally { checking = undefined; runPendingCheck(); }
    return getState();
  }
  function downloadFailed(attempt, err) {
    // 原生更新器可能同时发出 error 并拒绝同一个下载 Promise。
    if (activeDownload !== attempt) return;
    activeDownload = undefined;
    const storageError = err?.kind === 'storage' || ['ENOSPC','EPERM','EACCES','EROFS'].includes(err?.code);
    const next = storageError || err?.kind === 'cancelled' || err?.code === 'ERR_UPDATER_INVALID_SIGNATURE'
      ? {} : planRetry('download', err);
    const retained = !!err?.partialBytes && (!state.progress?.total || err.partialBytes < state.progress.total);
    if (attempt.silent || next.retryAt || retained || ready) {
      const previous = { ...attempt.available, ...next };
      if (retained) previous.partialBytes = err.partialBytes;
      if (storageError) previous.error = '无法写入更新缓存，请检查磁盘空间和目录权限后重试。';
      else if (err?.code === 'ERR_UPDATER_INVALID_SIGNATURE') previous.error = '安装包签名验证失败，未安装此版本。';
      else if (err?.kind === 'integrity') previous.error = '安装包校验未通过，已丢弃损坏文件。';
      else if (!attempt.silent) previous.error = '更新下载中断，请检查网络后重试。';
      publish(previous);
    } else publish({ status: 'error', error: messages.download, checkedAt: timestamp() });
    runPendingCheck();
  }
  async function download({ silent = false } = {}) {
    getState();
    if (!autoUpdater || state.status !== 'available' || checkBlocked() || (checking && !silent)) throw new Error('当前没有可自动下载的更新。');
    clearRetry();
    const { retryAt, retryOperation, error, partialBytes, ...available } = state;
    const attempt = activeDownload = { silent, available };
    finishingDownload = true;
    publish({ ...available, status: 'downloading', silentDownloading: silent });
    try { await autoUpdater.downloadUpdate(); } catch (err) { downloadFailed(attempt, err); }
    // 就绪事件早于原生下载 Promise 结束。等缓存落盘后再补查，避免下一版复用上一版的下载任务。
    finally { finishingDownload = false; runPendingCheck(); }
    return state;
  }
  async function install(expected = ready?.version) {
    if (!autoUpdater || !ready || checking || activeDownload || finishingDownload || installing) throw new Error('请先完成更新下载。');
    // 确认弹窗显示时可能又完成了一次后台下载，以主进程实际持有的就绪包为准。
    if (expected !== ready.version) throw new Error('已下载的更新发生变化，请重新确认版本。');
    installing = true;
    if (ready.downloadedFile && !await verifyInstaller(ready)) {
      installing = false;
      forgetReady(true);
      throw new Error(messages.missing);
    }
    clearRetry();
    // 原生错误可能晚于 quitAndInstall 返回，直到退出前都保持安装状态。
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
  function runPendingCheck() {
    if (!recheckPending || !scheduled || !autoCheckEnabled || readingSettings || checking || checkBlocked() || retry) return;
    recheckPending = false;
    void backgroundCheck(false);
  }
  function syncPreferences({ autoCheckUpdates, autoSilentUpdate }, fromTimer = false) {
    for (const value of [autoCheckUpdates, autoSilentUpdate]) {
      if (value !== undefined && typeof value !== 'boolean') throw new TypeError('更新偏好必须是布尔值。');
    }
    if (installing) return;
    ++preferenceRevision;
    const wasChecking = autoCheckEnabled;
    autoCheckEnabled = autoCheckUpdates ?? autoCheckEnabled;
    const wasSilent = silentUpdateEnabled;
    silentUpdateEnabled = autoSilentUpdate ?? silentUpdateEnabled;
    if (!autoCheckEnabled || (!silentUpdateEnabled && retry?.operation === 'download')) clearRetry(true);
    if (wasSilent && !silentUpdateEnabled && activeDownload?.silent) autoUpdater?.cancelTransfer?.();
    updatePeriodicTimer();
    if (!autoCheckEnabled) recheckPending = false;
    else if (!wasChecking && scheduled && !fromTimer) {
      // 同一轮保存可能同步多次；只补一次检查，且不能让旧的设置读取结果覆盖新偏好。
      recheckPending = true;
      queueMicrotask(runPendingCheck);
    }
    if (!autoUpdater) return;
    autoUpdater.autoInstallOnAppQuit = silentUpdateEnabled && !invalidated;
    if (!wasSilent && silentUpdateEnabled) {
      if (state.status === 'available' && !recheckPending && !checking && !checkBlocked()) void download({ silent: true });
      // 手动下载时关闭了静默安装，原生更新器就不会注册退出钩子。
      if (ready) autoUpdater.addQuitHandler?.();
    }
  }
  async function backgroundCheck(startup, resumeDownload = false) {
    if (readingSettings || installing || retry || (!startup && (checking || checkBlocked()))) return;
    const revision = preferenceRevision;
    readingSettings = true;
    try {
      const settings = await request('/settings');
      if (!scheduled || revision !== preferenceRevision) return;
      syncPreferences({ autoCheckUpdates: settings.autoCheckUpdates ?? true, autoSilentUpdate: settings.autoSilentUpdate ?? true }, true);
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
    } finally { readingSettings = false; runPendingCheck(); }
  }
  function cancelStartupCheck() {
    scheduled = false; recheckPending = false; ++preferenceRevision;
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
  return { getState, check, download, install, syncPreferences, scheduleStartupCheck, cancelStartupCheck };
}
