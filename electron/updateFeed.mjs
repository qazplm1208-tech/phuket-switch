import { JSON_SCHEMA, load } from 'js-yaml';
import semver from 'semver';

// 运行时即使在响应头到达后没有及时终止网络流，也要释放正在等待的读取操作。
async function* updateChunks(response, signal) {
  const reader = response.body.getReader();
  const stop = () => { void reader.cancel().catch(() => {}); };
  let done = false;
  signal.addEventListener('abort', stop, { once: true });
  try {
    for (;;) {
      signal.throwIfAborted();
      const item = await reader.read();
      signal.throwIfAborted();
      if (item.done) { done = true; return; }
      if (item.value.length) yield item.value;
    }
  } finally {
    signal.removeEventListener('abort', stop);
    if (!done && !signal.aborted) stop();
    reader.releaseLock();
  }
}

const maxMetadata = 1024 * 1024;
const stable = v => typeof v === 'string' && /^\d+\.\d+\.\d+$/.test(v) && semver.valid(v) === v;
// 1.x 只接收本通道的正式版。即使 GitHub 的 latest 指到原生版，也不能取它的附件。
export const legacyStable = v => stable(v) && v.startsWith('1.');
export const installerName = version => 'Phuket.Switch.Setup.' + version + '.exe';
const assetHosts = new Set(['release-assets.githubusercontent.com', 'objects.githubusercontent.com', 'github-releases.githubusercontent.com']);

// 仅供更新器专用的无缓存会话使用。包括 GitHub 返回的临时下载重定向，地址不持久化。
export function trustedUpdateUrl(raw, owner, repo) {
  const url = URL.parse(raw);
  if (!url || url.protocol !== 'https:' || url.port || url.username || url.password) return false;
  if (url.hostname === 'github.com') return url.pathname.startsWith('/' + owner + '/' + repo + '/releases/');
  if (url.hostname === 'api.github.com') return url.pathname.startsWith('/repos/' + owner + '/' + repo + '/releases/');
  return assetHosts.has(url.hostname);
}

export class UpdateError extends Error {
  constructor(kind = 'network', retryAfterMs = 0, status = 0) {
    super('更新请求未完成。');
    this.kind = kind;
    this.retryAfterMs = retryAfterMs;
    this.status = status;
  }
}

function httpFailure(response) {
  const after = response.headers.get('retry-after');
  let wait = 0;
  if (after) wait = /^\d+$/.test(after) ? Number(after) * 1000 : Date.parse(after) - Date.now();
  if (response.headers.get('x-ratelimit-remaining') === '0') {
    wait = Math.max(wait || 0, Number(response.headers.get('x-ratelimit-reset')) * 1000 - Date.now());
  }
  return new UpdateError('network', Math.min(24 * 3600_000, Math.max(0, wait || 0)), response.status);
}

function manifest(bytes, expectedVersion) {
  let data;
  try { data = load(bytes.toString('utf8'), { schema: JSON_SCHEMA }); } catch { throw new UpdateError('manifest'); }
  const version = data?.version;
  if (!legacyStable(version) || data.draft || data.prerelease || (expectedVersion && expectedVersion !== version)) throw new UpdateError('manifest');
  const name = installerName(version);
  const matches = Array.isArray(data.files) ? data.files.filter(f => f?.url === name) : [];
  const file = matches.length === 1 && matches[0];
  if (!file || !Number.isSafeInteger(file.size) || file.size <= 0 || file.size > 1024 ** 3 ||
      typeof file.sha512 !== 'string' || !/^[a-zA-Z0-9+/]{86}==$/.test(file.sha512) ||
      Buffer.from(file.sha512, 'base64').toString('base64') !== file.sha512 ||
      (data.sha512 != null && data.sha512 !== file.sha512) || (data.path != null && data.path !== name)) {
    throw new UpdateError('manifest');
  }
  // 只接受本项目约定的安装包，不把清单中的其他绝对路径、外部地址或可执行参数交给安装器。
  return { version, path: name, sha512: file.sha512,
    files: [{ url: name, sha512: file.sha512, size: file.size, isAdminRightsRequired: file.isAdminRightsRequired === true }],
    releaseDate: typeof data.releaseDate === 'string' ? data.releaseDate : undefined,
    releaseNotes: typeof data.releaseNotes === 'string' ? data.releaseNotes : undefined,
    releaseName: typeof data.releaseName === 'string' ? data.releaseName : undefined,
    minimumSystemVersion: typeof data.minimumSystemVersion === 'string' ? data.minimumSystemVersion : undefined,
    stagingPercentage: Number.isFinite(data.stagingPercentage) ? data.stagingPercentage : undefined };
}

export function createUpdateFeed({ net, owner, repo, currentVersion, checkTimeoutMs = 30_000, idleTimeoutMs = 60_000 }) {
  const releases = 'https://github.com/' + owner + '/' + repo + '/releases';
  const api = 'https://api.github.com/repos/' + owner + '/' + repo + '/releases';
  const pinned = (version, name) => releases + '/download/v' + version + '/' + name;
  const knownReleases = new Map();
  const blockedUntil = new Map();
  let preferApi = false;

  // 独立会话在每次实际发起网络请求前校验目的地，包括浏览器自动跟随的每一跳。
  net.webRequest?.onBeforeRequest((details, done) => done({ cancel: !trustedUpdateUrl(details.url, owner, repo) }));

  async function fetchFile(url, { json, range, signal, streaming = false } = {}, consume) {
    if (!trustedUpdateUrl(url, owner, repo)) throw new UpdateError('manifest');
    const host = new URL(url).hostname;
    const left = (blockedUntil.get(host) || 0) - Date.now();
    if (left > 0) throw new UpdateError('network', left);
    const controller = new AbortController();
    const combined = signal ? AbortSignal.any([controller.signal, signal]) : controller.signal;
    const timer = setTimeout(() => controller.abort(), streaming ? idleTimeoutMs : checkTimeoutMs);
    // 清单和块表要能容忍低速传输，但不能被持续的无效小包永久占住。
    const deadline = streaming ? undefined : setTimeout(() => controller.abort(), 4 * checkTimeoutMs);
    timer.unref?.();
    deadline?.unref?.();
    let response;
    try {
      combined.throwIfAborted();
      response = await net.fetch(url, {
        headers: { Accept: json ? 'application/vnd.github+json' : 'application/octet-stream',
          'User-Agent': 'PhuketSwitch/' + currentVersion, ...(range && { Range: range }) },
        credentials: 'omit', cache: 'no-store', bypassCustomProtocolHandlers: true, signal: combined,
      });
      if (response.url && !trustedUpdateUrl(response.url, owner, repo)) throw new UpdateError('manifest');
      if (response.status !== 200 && !(range && response.status === 206)) {
        const error = httpFailure(response);
        if (error.retryAfterMs) blockedUntil.set(host, Date.now() + error.retryAfterMs);
        throw error;
      }
      if (!response.body) throw new UpdateError();
      // 大包只限制连接及连续空闲时间，持续有进度的慢连接不按总耗时切断。
      const chunks = updateChunks(response, combined);
      return await consume(response, chunks, () => timer.refresh());
    } catch (err) {
      if (signal?.aborted) throw new UpdateError('cancelled');
      if (controller.signal.aborted) throw new UpdateError();
      throw err;
    } finally {
      clearTimeout(timer); clearTimeout(deadline);
      if (response?.body && !response.body.locked) void response.body.cancel().catch(() => {});
    }
  }

  async function smallFile(url, options, max = maxMetadata) {
    return fetchFile(url, options, async (_response, body, touch) => {
      const chunks = [];
      let length = 0;
      for await (const chunk of body) {
        touch();
        length += chunk.length;
        if (length > max) throw new UpdateError('manifest');
        chunks.push(chunk);
      }
      return Buffer.concat(chunks);
    });
  }

  async function release(version, signal) {
    if (version && knownReleases.has(version)) return knownReleases.get(version);
    const bytes = await smallFile(api + (version ? '/tags/v' + version : '/latest'), { json: true, signal });
    let row;
    try { row = JSON.parse(bytes.toString('utf8')); } catch { throw new UpdateError('manifest'); }
    const tag = typeof row?.tag_name === 'string' && row.tag_name.replace(/^v/, '');
    if (row?.draft || row?.prerelease || (semver.valid(tag) && !legacyStable(tag))) throw new UpdateError('channel');
    if (!legacyStable(tag) || (version && tag !== version) || !Array.isArray(row.assets)) {
      throw new UpdateError('manifest');
    }
    if (knownReleases.size > 3) knownReleases.clear();
    knownReleases.set(tag, row);
    return row;
  }
  async function assetUrl(version, name, signal) {
    const result = await release(version, signal);
    const asset = result.assets.find(item => item?.name === name);
    if (!Number.isSafeInteger(asset?.id) || asset.id <= 0) throw new UpdateError('manifest');
    return api + '/assets/' + asset.id;
  }

  // 主入口和备用入口均为本仓库公开发布的文件。不转发登录态、令牌或模型密钥。
  async function either(primary, secondary) {
    try { return await primary(); }
    catch (first) {
      try { return await secondary(); }
      catch (last) {
        if (first?.retryAfterMs > (last?.retryAfterMs || 0)) throw first;
        throw last;
      }
    }
  }
  const latest = async () => manifest(await smallFile(releases + '/latest/download/latest.yml'));
  async function windows() {
    knownReleases.clear();
    preferApi = false;
    return either(latest, async () => {
      const result = await release();
      const version = result.tag_name.replace(/^v/, '');
      return either(async () => {
        const info = manifest(await smallFile(await assetUrl(version, 'latest.yml')), version);
        preferApi = true;
        return info;
      }, async () => manifest(await smallFile(pinned(version, 'latest.yml')), version));
    });
  }
  async function manual() {
    try { return await release(); }
    catch (err) {
      if (err?.kind === 'channel') return null;
      // 便携版和 Mac 的安装包列表以正式发布页为准，不能从 Windows 清单猜架构和链接。
      try {
        const info = await latest();
        return { tag_name: 'v' + info.version, body: info.releaseNotes, published_at: info.releaseDate, assets: [] };
      } catch (second) {
        if (err?.status === 404 && second?.status === 404) return null;
        throw err?.retryAfterMs > (second?.retryAfterMs || 0) ? err : second;
      }
    }
  }

  async function asset(version, name, options, consume) {
    if (!legacyStable(version) || ![installerName(version), installerName(version) + '.blockmap'].includes(name)) {
      throw new UpdateError('manifest');
    }
    // 交付首字节前可换入口。正文中断后下轮按落盘进度重算 Range，优先换用另一入口。
    let started = false;
    async function attempt(useApi) {
      const url = useApi ? await assetUrl(version, name, options.signal) : pinned(version, name);
      if (!consume) {
        const bytes = await smallFile(url, options, 4 * maxMetadata);
        options.signal?.throwIfAborted();
        // 块表返回 200 也可能是网页或损坏数据。解码通过才选定入口，未开始写入安装包。
        return options.decode ? options.decode(bytes) : bytes;
      }
      return fetchFile(url, { ...options, streaming: true }, async (response, body, touch) => {
        if (/text\/|json|xml/i.test(response.headers.get('content-type') || '')) throw new UpdateError('content');
        started = true;
        return consume(response, body, touch);
      });
    }
    const primary = preferApi;
    try { return await attempt(primary); }
    catch (first) {
      if (options.signal?.aborted || first?.status === 416) throw first;
      if (started) { preferApi = !primary; throw first; }
      try {
        const value = await attempt(!primary);
        preferApi = !primary;
        return value;
      } catch (second) {
        if (started) preferApi = !primary;
        if (!started && first?.retryAfterMs > (second?.retryAfterMs || 0)) throw first;
        throw second;
      }
    }
  }
  return { windows, manual, asset, pinned };
}
