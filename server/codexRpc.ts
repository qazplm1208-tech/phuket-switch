import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { APP_VERSION } from '../shared/constants.js';
import { getUserHome, isRecord } from './common.js';

export class AccountError extends Error {}
// 只有操作系统未能创建进程时才会抛出此错误，已发出的登录与额度请求不得自动重放。
export class CodexLaunchError extends AccountError {
  constructor(code?: string) {
    super(code === 'EACCES' || code === 'EPERM'
      ? '系统拒绝启动 Codex，请检查应用的运行权限。'
      : code === 'ENOENT' || code === 'ENOTDIR'
        ? 'Codex 启动路径已失效，请等更新完成后重试。'
        : '无法启动 Codex，请检查安装。');
  }
}
export const accountMessage = (err: unknown) => err instanceof AccountError ? err.message : 'Codex 账号操作失败，请检查登录状态和本地文件权限。';
export const missingCodex = '未找到 Codex，请先安装 Codex 桌面端或官方命令行，再重新打开此页。';

export function isCodexExecutable(file: string) {
  if (!path.isAbsolute(file)) return false;
  try { fs.accessSync(file, fs.constants.X_OK); return fs.statSync(file).isFile(); } catch { return false; }
}

// 直接执行二进制程序，不经 cmd、PowerShell 脚本或当前目录下的同名程序。
export function findCodex(): string | undefined {
  const win = process.platform === 'win32', home = getUserHome(), dirs = (process.env.PATH ?? '').split(path.delimiter).filter(dir => path.isAbsolute(dir) && path.resolve(dir) !== process.cwd());
  if (!win) return ['/Applications/Codex.app/Contents/Resources/codex', path.join(home, 'Applications/Codex.app/Contents/Resources/codex'),
    '/Applications/ChatGPT.app/Contents/Resources/codex', '/opt/homebrew/bin/codex', '/usr/local/bin/codex',
    ...dirs.map(dir => path.join(dir, 'codex'))].find(isCodexExecutable);
  const apps = path.join(process.env.ProgramFiles || 'C:\\Program Files', 'WindowsApps');
  const fromApp = (root: string) => path.join(root, 'app', 'resources', 'codex.exe');
  try {
    const desktop = fs.readdirSync(apps).filter(n => /^OpenAI\.Codex_[\d.]+_(x64|arm64)__2p2nqsd0c76g0$/i.test(n))
      .sort((a, b) => b.localeCompare(a, 'en', { numeric: true })).map(n => fromApp(path.join(apps, n))).find(isCodexExecutable);
    if (desktop) return desktop;
  } catch { /* 普通用户可能无权枚举 WindowsApps。 */ }
  const arch = process.arch === 'arm64' ? 'aarch64' : 'x86_64';
  const npm = path.join(process.env.APPDATA || path.join(home, 'AppData', 'Roaming'), 'npm');
  for (const dir of new Set([npm, ...dirs])) {
    const root = path.join(dir, 'node_modules', '@openai', 'codex');
    const pkg = path.join(root, 'node_modules', '@openai', 'codex-win32-' + process.arch);
    const file = [path.join(dir, 'codex.exe'), ...[pkg, root].flatMap(folder => ['bin', 'codex'].map(sub =>
      path.join(folder, 'vendor', arch + '-pc-windows-msvc', sub, 'codex.exe')))].find(isCodexExecutable);
    if (file) return file;
  }
  try {
    const ps = path.join(process.env.SystemRoot || 'C:\\Windows', 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
    const root = execFileSync(ps, ['-NoProfile', '-NonInteractive', '-Command', '(Get-AppxPackage -Name OpenAI.Codex | Select-Object -First 1).InstallLocation'],
      { encoding: 'utf8', timeout: 4000, windowsHide: true, stdio: ['ignore', 'pipe', 'ignore'] }).trim();
    if (path.isAbsolute(root) && isCodexExecutable(fromApp(root))) return fromApp(root);
  } catch { /* 没有安装商店版本。 */ }
}

export type CodexTask = { type: 'quota' } | { type: 'login'; open: (url: string) => Promise<void> };
export type CodexRunner = (binary: string, home: string, task: CodexTask, signal: AbortSignal) => Promise<unknown>;

export function officialLoginUrl(value: unknown) {
  const url = typeof value === 'string' ? URL.parse(value) : null;
  if (!url || !['https://auth.openai.com', 'https://chatgpt.com'].includes(url.origin) || url.username || url.password) {
    throw new AccountError('Codex 返回了非官方授权地址，已停止登录。');
  }
  return url.href;
}

function rpcFailure(error: unknown) {
  const reason = isRecord(error) ? String(error.message || '') : '';
  if (/\b401\b|unauthori[sz]ed|expired|not authenticated|not logged in|reused|invalid_grant|refresh token/i.test(reason)) {
    return new AccountError('登录已失效，请重新添加该账号。当前账号未切换。');
  }
  if (/\b429\b|too many requests/i.test(reason)) return new AccountError('官方请求过于频繁，请稍后刷新。');
  if (/\b403\b|forbidden/i.test(reason)) return new AccountError('官方拒绝了请求，请检查账号权限或网络。');
  if (isRecord(error) && error.code === -32601) return new AccountError('此版本 Codex 不支持该功能，请更新 Codex。');
  return new AccountError('无法访问 Codex 官方服务，请检查网络和登录状态后重试。');
}

// 登录、额度和对话管理复用同一套进程隔离规则，不从父进程继承模型密钥。
export function startCodexProcess(binary: string, home: string, official: boolean) {
  const env: NodeJS.ProcessEnv = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (/^(path|systemroot|windir|userprofile|home|appdata|localappdata|temp|tmp|tmpdir|lang|lc_all|programfiles|programfiles\(x86\)|programdata|user|username|https?_proxy|all_proxy|no_proxy|ssl_cert_file|ssl_cert_dir)$/i.test(key)) env[key] = value;
  }
  env.CODEX_HOME = home;
  let child;
  try {
    child = spawn(binary, ['app-server', '-c', 'analytics.enabled=false', ...(official ? ['-c', 'model_provider="openai"'] : ['-c', 'check_for_update_on_startup=false'])], {
      cwd: home, env, stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true,
    });
  } catch (e) { throw new CodexLaunchError((e as NodeJS.ErrnoException).code); }
  return child;
}

// 每次操作独占一条 stdio 通道。登录由 Codex 处理回调，额度查询不创建对话、不发推理请求。
export const runCodex: CodexRunner = async (binary, home, task, signal) => {
  signal.throwIfAborted();
  const child = startCodexProcess(binary, home, true);
  const lines = createInterface({ input: child.stdout });
  const closed = new Promise<void>(resolve => child.once('close', () => resolve()));
  let loginId: string | undefined, done = false;
  let stop: () => void;
  const send = (id: number | undefined, method: string, params?: unknown) => {
    if (child.stdin.writable) child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
  };
  let timer: NodeJS.Timeout | undefined;
  try {
    return await new Promise<unknown>((resolve, reject) => {
      const fail = (error: Error) => { done = true; reject(error); };
      const success = (data?: unknown) => { done = true; resolve(data); };
      stop = () => fail(new AccountError('已取消登录或额度查询。'));
      signal.addEventListener('abort', stop, { once: true });
      timer = setTimeout(() => fail(new AccountError(task.type === 'login' ? '登录超时，请重新添加账号。' : '读取官方额度超时，请稍后刷新。')), task.type === 'login' ? 300_000 : 25_000);
      child.once('error', (e: NodeJS.ErrnoException) => fail(child.pid === undefined
        ? new CodexLaunchError(e.code) : new AccountError('Codex 通信中断，请重试。')));
      child.stdin.on('error', () => fail(new AccountError('Codex 通信中断，请重试。')));
      child.once('close', () => fail(new AccountError('Codex 提前退出，请检查客户端版本与配置。')));
      lines.on('line', line => {
        if (done) return;
        let msg;
        try { msg = JSON.parse(line); } catch { return; }
        if (!isRecord(msg)) return;
        if (msg.method === 'account/login/completed' && loginId && msg.params?.loginId === loginId) {
          if (msg.params.success === true) success();
          else fail(new AccountError('官方登录未完成，请重新添加账号。'));
          return;
        }
        if (msg.id !== 1 && msg.id !== 2) return;
        if (msg.error) { fail(rpcFailure(msg.error)); return; }
        if (msg.id === 1) {
          send(undefined, 'initialized');
          if (task.type === 'login') send(2, 'account/login/start', { type: 'chatgpt' });
          else send(2, 'account/rateLimits/read', { excludeResetCreditDetails: true });
        } else if (task.type === 'quota') {
          success(msg.result);
        } else {
          const result = msg.result;
          if (result?.type !== 'chatgpt' || typeof result.loginId !== 'string') { fail(new AccountError('未能创建官方登录，请更新 Codex。')); return; }
          loginId = result.loginId;
          try { void task.open(officialLoginUrl(result.authUrl)).catch(() => fail(new AccountError('无法打开系统浏览器，请检查默认浏览器。'))); }
          catch { fail(new AccountError('Codex 授权地址异常，已停止登录。')); }
        }
      });
      child.once('spawn', () => {
        if (!done) send(1, 'initialize', { clientInfo: { name: 'phuket_switch', title: 'Phuket Switch', version: APP_VERSION }, capabilities: {} });
      });
    });
  } finally {
    clearTimeout(timer);
    signal.removeEventListener('abort', stop!);
    if (loginId && signal.aborted) send(3, 'account/login/cancel', { loginId });
    child.stdin.end();
    const force = setTimeout(() => child.kill(), 1500);
    await closed; clearTimeout(force);
    lines.close();
  }
};
