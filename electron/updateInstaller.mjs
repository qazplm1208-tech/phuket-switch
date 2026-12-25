import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { lstat, mkdir, open, readFile, readdir, rename, unlink, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { gunzipSync } from 'node:zlib';
import pkg from 'electron-updater';
import { installerName, UpdateError } from './updateFeed.mjs';

class SwitchProvider extends pkg.Provider {
  constructor(options, updater, runtime) {
    super({ ...runtime, isUseMultipleRangeRequest: false });
    this.feed = options.feed;
  }
  getLatestVersion() { return this.feed.windows(); }
  resolveFiles(info) {
    const file = info.files[0];
    return [{ url: new URL(this.feed.pinned(info.version, file.url)), info: file }];
  }
}

// 仍由 NSIS 负责已下载缓存校验、签名验证、原子就绪和退出安装。
// 在它的差分下载扩展点统一准备安装文件。传输失败抛错，不触发第二个不支持续传的全包下载。
export class SwitchUpdater extends pkg.NsisUpdater {
  constructor(feed, adapter) {
    super({ provider: 'custom', updateProvider: SwitchProvider, feed }, adapter);
    this.disableWebInstaller = true;
  }
  cancelTransfer() { this.transfer?.abort(); }
  async doDownloadUpdate(options) {
    const controller = this.transfer = new AbortController();
    const cancel = () => controller.abort();
    const token = options.cancellationToken;
    token.onCancel(cancel);
    try {
      return await super.doDownloadUpdate(options);
    } finally {
      this.transfer = undefined;
      token.removeListener('cancel', cancel);
    }
  }
  async differentialDownloadInstaller(file, options, destination, provider, oldName) {
    const { info } = options.updateInfoAndProvider;
    const signal = this.transfer.signal;
    signal.throwIfAborted();
    await prepareInstaller({ feed: provider.feed, cache: this.downloadedUpdateHelper.cacheDir,
      oldVersion: this.currentVersion.version, oldName, destination, version: info.version,
      file: file.info, signal, progress: data => this.emit('download-progress', data) });
    return false;
  }
}

function blockMap(bytes, size) {
  const map = JSON.parse(gunzipSync(bytes, { maxOutputLength: 8 * 1024 * 1024 }).toString('utf8'));
  const data = map?.files?.[0];
  if (map?.files?.length !== 1 || data?.offset !== 0 || !Array.isArray(data.sizes) || !Array.isArray(data.checksums) ||
      data.sizes.length > 100_000 || data.sizes.length !== data.checksums.length ||
      data.sizes.some(n => !Number.isSafeInteger(n) || n <= 0) || data.sizes.reduce((n, size) => n + size, 0) !== size ||
      data.checksums.some(key => typeof key !== 'string' || !key)) throw new UpdateError('manifest');
  return map;
}

async function fileSize(file) {
  try {
    const stat = await lstat(file);
    if (!stat.isFile() || stat.nlink !== 1) throw new UpdateError('storage');
    return stat.size;
  } catch (error) {
    if (error.code !== 'ENOENT') throw error;
    return 0;
  }
}

async function deltaPlan({ cache, oldName, oldVersion, feed, version, file, destination, signal }) {
  try {
    const oldSize = await fileSize(path.join(cache, oldName));
    if (!oldSize) return;
    const getMap = v => feed.asset(v, installerName(v) + '.blockmap', { signal });
    const cached = path.join(cache, 'current.blockmap');
    let previous;
    try {
      if (await fileSize(cached) <= 4 * 1024 * 1024) previous = blockMap(await readFile(cached), oldSize);
    } catch { /* 本地没有可用块表时按旧版本重新获取。 */ }
    previous ??= blockMap(await getMap(oldVersion), oldSize);
    const bytes = await getMap(version);
    const target = blockMap(bytes, file.size);
    if (target.version !== previous.version) return;
    // 仅差分路径使用现有版本的块计划器；打包时若其内部路径变化，仍可启动软件和下载整包。
    const { computeOperations, OperationKind } = await import('electron-updater/out/differentialDownloader/downloadPlanBuilder.js');
    const plan = computeOperations(previous, target, { info() {}, warn() {} });
    const remote = plan.filter(op => op.kind === OperationKind.DOWNLOAD);
    // 极度碎片化时大量握手反而更慢；改用一次连续传输。
    if (remote.length > 96 || remote.reduce((n, op) => n + op.end - op.start, 0) >= file.size * .9) return;
    await writeFile(path.join(path.dirname(destination), 'current.blockmap'), bytes, { flag: 'wx' });
    return plan.map(op => ({ ...op, local: op.kind === OperationKind.COPY }));
  } catch (error) {
    signal.throwIfAborted();
    if (error?.retryAfterMs || error?.kind === 'storage') throw error;
    // 旧安装包或块表缺失时，降级为可续传的全包。
  }
}

async function verified(file, sha512, signal) {
  const hash = createHash('sha512');
  for await (const bytes of createReadStream(file, { signal })) hash.update(bytes);
  return hash.digest('base64') === sha512;
}

async function partFile(cache, sha512) {
  // pending 由原生更新器在失败时清空；同一摘要的断点文件单独存放，跨重启有效。
  const folder = path.join(cache, 'phuket-resume');
  await mkdir(folder, { recursive: true, mode: 0o700 });
  if (!(await lstat(folder)).isDirectory()) throw new UpdateError('storage');
  const name = Buffer.from(sha512, 'base64').toString('hex') + '.part';
  for (const entry of await readdir(folder, { withFileTypes: true })) {
    if (entry.isFile() && /^[0-9a-f]{128}\.part$/.test(entry.name) && entry.name !== name) {
      await unlink(path.join(folder, entry.name)).catch(() => {});
    }
  }
  return path.join(folder, name);
}

async function transfer(ctx, partial, offset, plan) {
  const { signal, feed, version, file, progress } = ctx;
  const total = file.size;
  const out = await open(partial, offset ? 'r+' : 'wx', 0o600);
  let old, transferred = offset, last = 0, network = 0, resumed = offset > 0;
  let differential = !!plan;
  function report(force = false) {
    const now = Date.now();
    if (!force && now - last < 400) return;
    progress({ transferred, total, percent: Math.min(99, Math.floor(transferred * 100 / total)),
      differential, resumed, bytesPerSecond: last && now > last ? Math.round(1000 * network / (now - last)) : 0 });
    network = 0; last = now;
  }
  async function write(chunk, fromWeb) {
    let written = 0;
    while (written < chunk.length) {
      signal.throwIfAborted();
      const { bytesWritten } = await out.write(chunk, written, chunk.length - written, transferred);
      if (!bytesWritten) throw new UpdateError('storage');
      written += bytesWritten;
      transferred += bytesWritten;
      if (fromWeb) network += bytesWritten;
    }
    report();
  }
  async function reset() {
    await out.truncate(0);
    transferred = 0;
    resumed = differential = false;
    report(true);
  }
  async function downloadUntil(end) {
    const range = transferred || end !== total ? 'bytes=' + transferred + '-' + (end - 1) : undefined;
    await feed.asset(version, file.url, { range, signal }, async (response, body, touch) => {
      const size = response.headers.get('content-length');
      const complete = response.status === 200;
      const limit = complete ? total : end;
      const expected = complete ? total : end - transferred;
      if (size != null && Number(size) !== expected) throw new UpdateError('range');
      if (!complete && response.headers.get('content-range')?.toLowerCase() !==
          'bytes ' + transferred + '-' + (end - 1) + '/' + total) throw new UpdateError('range');
      // 不支持 Range 的出口直接返回全包，不能把它拼接在已下载内容之后。
      if (complete && range) await reset();
      for await (const chunk of body) {
        touch();
        if (transferred + chunk.length > limit) throw new UpdateError('range');
        await write(chunk, true);
      }
      if (transferred !== limit) throw new UpdateError();
    });
  }
  try {
    report(true);
    if (plan) {
      old = await open(path.join(ctx.cache, ctx.oldName), 'r');
      const buffer = Buffer.allocUnsafe(512 * 1024);
      let start = 0;
      for (const op of plan) {
        const end = start + op.end - op.start;
        if (transferred < end) {
          if (op.local) {
            while (transferred < end) {
              const { bytesRead } = await old.read(buffer, 0, Math.min(end - transferred, buffer.length), op.start + transferred - start);
              if (!bytesRead) throw new UpdateError('range');
              await write(buffer.subarray(0, bytesRead), false);
            }
          } else await downloadUntil(end);
        }
        if (transferred === total) break;
        start = end;
      }
    } else await downloadUntil(total);
    if (transferred !== total) throw new UpdateError('range');
    await out.sync();
  } finally {
    report(true);
    await old?.close().catch(() => {});
    await out.close();
  }
}

export async function prepareInstaller(ctx) {
  const { cache, file, destination, signal } = ctx;
  const partial = await partFile(cache, file.sha512);
  let offset = await fileSize(partial);
  if (!offset || offset > file.size) {
    await unlink(partial).catch(err => { if (err.code !== 'ENOENT') throw err; });
    offset = 0;
  }
  // 块表或断点损坏时最多重置一次；普通断网不删断点、不立刻重下整包。
  for (let pass = 0; pass < 2; pass++) {
    signal.throwIfAborted();
    let plan;
    try {
      if (!pass && offset < file.size) plan = await deltaPlan(ctx);
      if (offset < file.size) await transfer(ctx, partial, offset, plan);
      if (await fileSize(partial) !== file.size || !await verified(partial, file.sha512, signal)) {
        throw new UpdateError('integrity');
      }
      signal.throwIfAborted();
      await rename(partial, destination);
      return;
    } catch (error) {
      const err = signal.aborted ? new UpdateError('cancelled') : error;
      if (err.status !== 416 && err.kind !== 'range' && err.kind !== 'integrity') {
        err.partialBytes = await fileSize(partial).catch(() => 0);
        if (!err.partialBytes) await unlink(partial).catch(() => {});
        throw err;
      }
      await unlink(partial).catch(e => { if (e.code !== 'ENOENT') throw e; });
      if (pass || (!offset && !plan)) throw err;
      offset = 0;
    }
  }
}
