import { sanitizeImagePrompt, IMAGE_PROMPT_START } from './imagePromptText.js';
import fs from 'node:fs';
import path from 'node:path';
import { randomUUID } from 'node:crypto';
import type { AppType, DirectDownloadConfig, SystemApplyResult } from '../shared/types.js';
import { directDownloadConfig } from './validation.js';
import { agyEnvNote, readAgyEnv, validAgyEnv, writeAgyEnv, type AgyEnv } from './agyEnvironment.js';
import type { SwitchDb } from './db.js';
import { assertNotCcSwitch, conflict, getDataDir, getUserHome, isRecord, missing, now, notApplied } from './common.js';

export const CLAUDE_DESKTOP_PROFILE_ID = '00000000-0000-4000-8000-000000157220';
export const CLAUDE_DESKTOP_PROFILE_NAME = 'Phuket Switch';
export function claudeDesktopConfigDir() {
  const home = getUserHome(), local = path.join(home, 'AppData', 'Local');
  const root = process.platform === 'win32' ? (process.env.PHUKET_SWITCH_USER_HOME ? local : process.env.LOCALAPPDATA || local)
    : process.platform === 'darwin' ? path.join(home, 'Library', 'Application Support') : path.join(home, '.config');
  return path.join(root, 'Claude-3p', 'configLibrary');
}
export function cliPaths() {
  const home = getUserHome(), claude = path.join(home, '.claude'), codex = path.join(home, '.codex'), desktop = claudeDesktopConfigDir();
  const dsh = path.join(home, '.dsh');
  return { dshCredentials: path.join(dsh, '.credentials.yaml'), dshDesktopPatch: path.join(dsh, 'profiles', 'desktop', 'cordis.patch.yml'),
    dshRules: path.join(dsh, 'AGENTS.md'),
    geminiEnv: path.join(home, '.gemini', '.env'), geminiSettings: path.join(home, '.gemini', 'settings.json'), antigravitySettings: path.join(home, '.gemini', 'antigravity-cli', 'settings.json'),
    claudeDesktopMeta: path.join(desktop, '_meta.json'), claudeDesktopProfile: path.join(desktop, `${CLAUDE_DESKTOP_PROFILE_ID}.json`),
    claude: path.join(claude, 'settings.json'), codex: path.join(codex, 'config.toml'), auth: path.join(codex, 'auth.json'), catalog: path.join(codex, 'phuket-switch-model-catalog.json'), claudeMcp: path.join(home, '.claude.json'), claudePrompt: path.join(claude, 'CLAUDE.md'), codexPrompt: path.join(codex, 'AGENTS.md') };
}
export function directDownloadPaths() {
  const home = getUserHome(), dir = path.join(home, '.phuket-switch', 'direct-download'), at = (name: string) => path.join(dir, name);
  const plugin = path.join(home, '.gemini', 'config', 'plugins', 'phuket-direct-download');
  return { dir, script: at('direct_download.py'), torrent: at('direct_torrent.py'), net: at('direct_net.py'), dns: at('direct_dns.py'),
    antigravityPluginManifest: path.join(plugin, 'plugin.json'), antigravityRules: path.join(plugin, 'rules', 'AGENTS.md'),
    geminiRules: path.join(home, '.gemini', 'GEMINI.md'), windsurfRules: path.join(home, '.codeium', 'windsurf', 'memories', 'global_rules.md'),
    opencodeRules: path.join(home, '.config', 'opencode', 'AGENTS.md'),
    cmd: at(process.platform === 'win32' ? 'phuket-dl.cmd' : 'phuket-dl'), clineRules: path.join(home, '.cline', 'rules', 'phuket-direct-download.md') };
}
export function checkUnlinkedPath(file: string) {
  assertNotCcSwitch(file);
  const home = getUserHome();
  // All components from the target through the home (inclusive) must be unlinked. Don't
  // traverse above an isolated home: on macOS /var and /tmp are system symlinks. For a
  // Windows LOCALAPPDATA outside the home, continue checking up to its volume root.
  for (let p = path.resolve(file); ; p = path.dirname(p)) {
    if (fs.lstatSync(p, { throwIfNoEntry: false })?.isSymbolicLink()) throw conflict('Refusing to follow a symlinked CLI configuration.');
    if (path.relative(home, p) === '' || path.dirname(p) === p) break;
  }
}
function checkTarget(file: string) {
  const { dir: _dir, ...downloadFiles } = directDownloadPaths();
  if (!Object.values(cliPaths()).includes(file) && !Object.values(downloadFiles).includes(file)) throw conflict('Path is not a managed CLI configuration.');
  checkUnlinkedPath(file);
}
export function managedBytes(file: string) { checkTarget(file); return bytes(file); }
export function managedText(file: string) { return managedBytes(file)?.toString('utf8') ?? null; }
export function desktopConfigText(file: string) {
  if (path.dirname(file) !== claudeDesktopConfigDir()) throw conflict('Invalid Claude Desktop profile path.');
  checkUnlinkedPath(file);
  return textFile(file);
}
function bytes(file: string): Buffer | null {
  try { return fs.readFileSync(file); } catch (e) { if ((e as NodeJS.ErrnoException).code === 'ENOENT') return null; throw e; }
}
export const textFile = (file: string) => bytes(file)?.toString('utf8') ?? null;
export const jsonText = (obj: unknown) => JSON.stringify(obj, null, 2) + '\n';
export function parseJson(text: string | null): Record<string, any> {
  if (text === null) return {};
  try { const data: unknown = JSON.parse(text.replace(/^\uFEFF/, '')); if (isRecord(data)) return data; } catch { /* no parser excerpts in errors */ }
  throw conflict('Invalid JSON configuration; no changes were made.');
}
function atomicWrite(file: string, content: Buffer | null) {
  checkTarget(file);
  if (content === null) { fs.rmSync(file, { force: true }); return; }
  fs.mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 });
  const tmp = `${file}.phuket-tmp-${randomUUID()}`;
  const mode = process.platform !== 'win32' && file === directDownloadPaths().cmd ? 0o700 : 0o600;
  try { fs.writeFileSync(tmp, content, { flag: 'wx', mode, flush: true }); fs.renameSync(tmp, file); }
  finally { fs.rmSync(tmp, { force: true }); }
}
type AgySnapshot = { bindings: Record<string, string>; env?: AgyEnv };
type DownloadSnapshot = { config: DirectDownloadConfig };
export type Plan = Map<string, string | Buffer | null> & { antigravity?: AgySnapshot; directDownload?: DownloadSnapshot };
type Original = { file: string; content: Buffer | null };
function snapshot(db: SwitchDb, appType: AppType, reason: string, originals: Original[], agy?: AgySnapshot, download?: DownloadSnapshot) {
  const createdAt = now(), id = createdAt.replace(/[:.]/g, '-') + '-' + randomUUID();
  const dir = path.join(getDataDir(), 'backups', id); assertNotCcSwitch(dir);
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  try {
    const manifest = originals.map(({ file, content }, i) => {
      if (content !== null) fs.writeFileSync(path.join(dir, `${i}.original`), content, { mode: 0o600, flag: 'wx', flush: true });
      return { path: file, existed: content !== null };
    });
    if (download) fs.writeFileSync(path.join(dir, 'direct-download.json'), jsonText(download), { mode: 0o600, flag: 'wx', flush: true });
    if (agy) fs.writeFileSync(path.join(dir, 'antigravity.json'), jsonText(agy), { mode: 0o600, flag: 'wx', flush: true });
    fs.writeFileSync(path.join(dir, 'manifest.json'), jsonText(manifest), { mode: 0o600, flag: 'wx', flush: true });
    db.addBackup({ id, appType, createdAt, reason, files: originals.map(f => f.file) });
  } catch (e) { fs.rmSync(dir, { recursive: true, force: true }); throw e; }
  return id;
}
function safePromptBytes(db: SwitchDb, file: string, content: Buffer | null) {
  if (!content || !content.includes(IMAGE_PROMPT_START)) return content;
  const f = cliPaths();
  if (file !== f.codexPrompt && file !== f.claudePrompt) return content;
  return Buffer.from(sanitizeImagePrompt(content.toString('utf8'), db.state('imagePrompt'), db.state('proxySettings').port));
}

export function migrateImagePrompts(db: SwitchDb) {
  const f = cliPaths();
  const plan: Plan = new Map();
  for (const file of [f.codexPrompt, f.claudePrompt]) {
    const original = managedBytes(file);
    const clean = safePromptBytes(db, file, original);
    if (original && clean && !original.equals(clean)) plan.set(file, clean);
  }
  if (plan.size) commitFiles(db, plan.has(f.codexPrompt) ? 'codex' : 'claude', '更新生图提示词，移除明文凭据', plan);
}

export function commitFiles(db: SwitchDb, app: AppType, reason: string, plan: Plan, { forceSnapshot = false, createBackup = true, skipAuthBackup = false } = {}): SystemApplyResult {
  const agy = app === 'antigravity' ? plan.antigravity : undefined;
  const previous = agy ? { bindings: db.state('antigravityModelBindings'), env: readAgyEnv() } : undefined;
  const envChanged = !!(previous?.env && agy?.env && (previous.env.GEMINI_API_KEY !== agy.env.GEMINI_API_KEY || previous.env.GOOGLE_GEMINI_BASE_URL !== agy.env.GOOGLE_GEMINI_BASE_URL));
  const note = agy ? { warnings: [agyEnvNote()] } : {};
  const originals: Original[] = [], changes: Original[] = [];
  for (const [file, value] of plan) {
    checkTarget(file);
    const content = bytes(file), next = safePromptBytes(db, file, typeof value === 'string' ? Buffer.from(value) : value);
    const changed = next === null ? content !== null : !content?.equals(next);
    if (changed || forceSnapshot || envChanged) originals.push({ file, content });
    if (changed) changes.push({ file, content: next });
  }
  const previousDownload = plan.directDownload ? { config: db.state('directDownload') } : undefined;
  const downloadChanged = plan.directDownload && JSON.stringify(previousDownload?.config) !== JSON.stringify(plan.directDownload.config);
  if (!originals.length && !downloadChanged && !envChanged) return { ...notApplied(), ...note };
  // 账号切换时旧登录已进入系统加密存储，只在内存里保留本次写入的回滚副本。
  const saved = skipAuthBackup ? originals.filter(f => f.file !== cliPaths().auth) : originals;
  const backupId = (forceSnapshot || createBackup) && (saved.length || downloadChanged || envChanged)
    ? snapshot(db, app, reason, saved.map(({ file, content }) => ({ file, content: safePromptBytes(db, file, content) })), previous, previousDownload) : null;
  const written = new Set<string>();
  let writingEnv = false;
  try {
    for (const f of changes) { atomicWrite(f.file, f.content); written.add(f.file); }
    if (envChanged && agy?.env) { writingEnv = true; writeAgyEnv(agy.env); }
    if (plan.directDownload) db.setState('directDownload', plan.directDownload.config);
    if (agy) db.setState('antigravityModelBindings', agy.bindings);
  } catch (e) {
    for (const f of originals.reverse()) if (written.has(f.file)) atomicWrite(f.file, f.content);
    if (writingEnv && previous?.env) writeAgyEnv(previous.env);
    throw e;
  }
  return { applied: true, backupId, changedPaths: changes.map(c => c.file), ...note };
}
export function readBackupPlan(db: SwitchDb, id: string) {
  const entry = db.backups(id)[0]; if (!entry) throw missing('Backup');
  if (!/^[\w-]+$/.test(entry.id)) throw conflict('Invalid backup ID.');
  const dir = path.join(getDataDir(), 'backups', entry.id);
  const manifest = JSON.parse(fs.readFileSync(path.join(dir, 'manifest.json'), 'utf8')) as unknown;
  if (!Array.isArray(manifest) || manifest.length !== entry.files.length) throw conflict('Incomplete backup manifest.');
  const plan: Plan = new Map();
  for (const [i, m] of manifest.entries()) {
    if (!isRecord(m) || m.path !== entry.files[i] || typeof m.existed !== 'boolean') throw conflict('Invalid backup manifest.');
    checkTarget(m.path); plan.set(m.path, m.existed ? fs.readFileSync(path.join(dir, `${i}.original`)) : null);
  }
  if (entry.appType === 'antigravity') {
    const extra = parseJson(textFile(path.join(dir, 'antigravity.json')));
    if (!isRecord(extra.bindings) || !Object.values(extra.bindings).every(v => typeof v === 'string') || (extra.env !== undefined && !validAgyEnv(extra.env))) throw conflict('Incomplete Antigravity backup.');
    plan.antigravity = { bindings: extra.bindings, env: extra.env };
  }
  const downloadFile = path.join(dir, 'direct-download.json');
  if (fs.existsSync(downloadFile)) {
    const config = parseJson(textFile(downloadFile)).config;
    // v1.2.0 snapshots have the other required targets but predate the .dsh rules target.
    if (isRecord(config?.targets) && !Object.hasOwn(config.targets, 'deepseek-harness')) config.targets['deepseek-harness'] = false;
    const parsed = directDownloadConfig.safeParse(config);
    if (!parsed.success) throw conflict('Incomplete direct downloader backup.');
    plan.directDownload = { config: parsed.data };
  }
  return { entry, plan };
}
