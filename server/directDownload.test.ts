import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import type { AddressInfo } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, test } from 'node:test';
import { directDownloadTargets as ids, type DirectDownloadDiffPreview, type DirectDownloadStatus, type DirectDownloadTestResult } from '../shared/types.js';
import { createManagementApp, createRuntime } from './app.js';
import { cliPaths, directDownloadPaths, managedText } from './configFiles.js';
import { DIRECT_DOWNLOAD_END as end, DIRECT_DOWNLOAD_START as start, directDownloadBlock, renderDirectDownloadRule } from './directDownloadRules.js';
import { renderDownloadLauncher } from './directDownloadManager.js';
import { bundledDirectFile } from './directFiles.js';
import { IMAGE_PROMPT_START, IMAGE_PROMPT_END } from './imagePrompt.js';

let runtime: ReturnType<typeof createRuntime>, root: string, home: string, base: string, servers: http.Server[], saved: NodeJS.ProcessEnv;
const read = (p: string) => fs.readFileSync(p, 'utf8');
function write(p: string, contents: string) { fs.mkdirSync(path.dirname(p), { recursive: true }); fs.writeFileSync(p, contents); }
async function listen(handler: http.RequestListener) {
  const server = http.createServer(handler);
  await new Promise<void>((resolve, reject) => server.once('error', reject).listen(0, '127.0.0.1', resolve));
  servers.push(server); return `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
}
beforeEach(async () => {
  root = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-dl-')); home = path.join(root, 'user home'); fs.mkdirSync(home);
  saved = { PHUKET_SWITCH_HOME: process.env.PHUKET_SWITCH_HOME, PHUKET_SWITCH_USER_HOME: process.env.PHUKET_SWITCH_USER_HOME, PHUKET_SWITCH_PYTHON: process.env.PHUKET_SWITCH_PYTHON };
  Object.assign(process.env, { PHUKET_SWITCH_HOME: path.join(root, 'db'), PHUKET_SWITCH_USER_HOME: home });
  servers = []; runtime = createRuntime(); base = (await listen(createManagementApp(root, runtime))) + '/api/';
});
afterEach(async () => {
  try {
    await runtime.close();
    await Promise.all(servers.map(s => new Promise<void>(resolve => { s.close(() => resolve()); s.closeAllConnections(); })));
  } finally {
    for (const [k, v] of Object.entries(saved)) { if (v === undefined) delete process.env[k]; else process.env[k] = v; }
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 3 });
  }
});
async function api(resource: string, body?: unknown, code = 200) {
  const r = await fetch(base+resource, { method: body === undefined ? 'GET' : 'POST', signal: AbortSignal.timeout(16000),
    ...(body === undefined ? {} : { headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) }) });
  const data = await r.json() as any; assert.equal(r.status, code, JSON.stringify(data.error)); return data;
}
const win = process.platform === 'win32', launcherName = win ? 'phuket-dl.cmd' : 'phuket-dl';
const dd = (suffix = '', body?: unknown, code = 200) => api('direct-download'+suffix, body, code);
const req = { targets: ids, mode: 'physical-nic', interfaceName: 'Office Ethernet', dnsServers: ['192.0.2.53','2001:db8::53'],
  connections: 8, retries: 2, maxRate: '2.5MB', resume: false, customInstructions: 'Report the SHA-256.' };

test('Darwin launchers quote both paths, preserve argv and generate native shell rules', () => {
  const exe = "/opt/Python's Tools/python3", script = "/tmp/user's $HOME/direct_download.py";
  assert.equal(renderDownloadLauncher(exe, script, 'darwin'), `#!/bin/sh\nexec '/opt/Python'\\''s Tools/python3' -u '/tmp/user'\\''s $HOME/direct_download.py' "$@"\n`);
  assert.match(renderDownloadLauncher(null, script, 'darwin'), /^#!\/bin\/sh\nexec 'python3' -u /);
  assert.throws(() => renderDownloadLauncher(exe, 'line\nbreak', 'darwin'), /Unsafe path/);
  const config = runtime.db.state('directDownload'), route = { mode: 'physical-nic' as const, interfaceName: 'Office $LAN', dnsServers: [] };
  const sh = renderDirectDownloadRule(config, { script }, route, exe, 'darwin');
  assert.ok(sh.includes(`\n\`\`\`sh\n"${exe}" -u "/tmp/user's \\$HOME/direct_download.py" --physical-nic --interface="Office \\$LAN"`));
  assert.match(sh, /physical network interface/); assert.doesNotMatch(sh, /Windows|PowerShell/i);
  assert.match(renderDirectDownloadRule(config, { script }, route, null, 'darwin'), /```sh\npython3 -u /);
  const ps = renderDirectDownloadRule(config, { script: 'C:\\User Files\\direct_download.py' }, route, 'C:\\Tools\\python.exe', 'win32');
  assert.ok(ps.includes('```powershell\n& "C:\\Tools\\python.exe" -u "C:\\User Files\\direct_download.py" --physical-nic --interface="Office `$LAN"'));
});

test('a linked temp ancestor is allowed, but a linked home or managed subtree is rejected', () => {
  const realRoot = path.join(root, 'private'), alias = path.join(root, 'system-alias'), user = path.join(realRoot, 'user'), outside = path.join(root, 'outside');
  fs.mkdirSync(user, { recursive: true }); fs.mkdirSync(outside);
  const link = (target: string, dest: string) => fs.symlinkSync(target, dest, win ? 'junction' : 'dir');
  link(realRoot, alias);
  process.env.PHUKET_SWITCH_USER_HOME = path.join(alias, 'user');
  const f = directDownloadPaths(); write(f.script, 'local content');
  assert.equal(managedText(f.script), 'local content');
  fs.renameSync(f.dir, path.join(user, 'previous')); link(outside, f.dir);
  assert.throws(() => managedText(f.script), /symlinked/); assert.deepEqual(fs.readdirSync(outside), []);
  const homeLink = path.join(realRoot, 'linked-user'); link(user, homeLink);
  process.env.PHUKET_SWITCH_USER_HOME = homeLink;
  assert.throws(() => managedText(cliPaths().codexPrompt), /symlinked/);
});

test('defaults, target detection, summarized preview and validation have no persistent side effects', async () => {
  const before: DirectDownloadStatus = await dd(), f = directDownloadPaths();
  assert.deepEqual(before.config, { enabled: false, mode: 'physical-nic', interfaceName: '', dnsServers: [], connections: 4, retries: 5,
    maxRate: '', resume: true, enableTorrent: true, targets: Object.fromEntries(ids.map(id => [id, false])) });
  assert.equal(runtime.db.state('directBypass').enabled, false);
  assert.match(before.previewMarkdown, /--physical-nic\b/);
  assert.ok(before.python.meetsMinimum); assert.equal(before.scriptInstalled, false); assert.equal(before.runtimeDir, f.dir); assert.equal(before.scriptPath, f.script); assert.equal(before.cmdPath, f.cmd);
  assert.deepEqual(Object.keys(before.liveTargets), ids); assert.equal(before.liveTargets['deepseek-harness'].path, path.join(home, '.dsh', 'AGENTS.md')); assert.ok(Object.values(before.liveTargets).every(t => !t.detected && !t.exists && !t.injected));
  const secret = 'fixture-manual-value'; runtime.db.setState('imagePrompt', { ...runtime.db.state('imagePrompt'), apiKey: secret });
  const src = `User notes\r\n${IMAGE_PROMPT_START}\r\n${secret}\r\n${IMAGE_PROMPT_END}\r\n`;
  write(cliPaths().codexPrompt, src);
  const preview: DirectDownloadDiffPreview = await dd('/preview-diff', req);
  assert.equal(preview.files.length, ids.length + 6); assert.deepEqual(preview.warnings, []); assert.ok(!JSON.stringify(preview).includes(secret));
  for (const k of ['script', 'torrent', 'dns', 'net'] as const) {
    const file = preview.files.find(v => v.path === f[k])!;
    const data = fs.readFileSync(bundledDirectFile(path.basename(f[k]) as 'direct_download.py'));
    assert.equal(file.before, null); assert.ok(file.after?.includes(`${data.length} bytes; SHA-256 ${createHash('sha256').update(data).digest('hex')}`));
  }
  assert.match(preview.files.find(v => v.path === f.cmd)!.after!, process.platform === 'win32' ? /^@echo off/ : /^#!\/bin\/sh\nexec /);
  for (const token of ['-c 8', '--retries 2', '--max-rate 2.5MB', '--no-resume', '--physical-nic', '--interface="Office Ethernet"', '--dns 192.0.2.53,2001:db8::53', '--bt-info', '--bt-select', req.customInstructions]) assert.ok(preview.previewMarkdown.includes(token), token);
  for (const patch of [{ targets: [] }, { targets: ['cursor'] }, { targets: ['codex','codex'] }, { dnsServers: ['invalid'] }, { dnsServers: Array(5).fill('::1') }, { interfaceName: 'x\ny' },
    { interfaceName: 'x'.repeat(129) }, { connections: 17 }, { connections: 1.5 }, { retries: -1 }, { retries: 21 }, { maxRate: '-1M' }, { maxRate: '10P' }, { mode: 'auto' },
    { customInstructions: start }, { customInstructions: 'a'.repeat(2001) }, { scriptPath: 'other.py' }]) await dd('/apply', { ...req, ...patch }, 400);
  await dd('/remove', { targets: [] }, 400);
  for (const url of ['http://@127.0.0.1', 'http://a:b@127.0.0.1', 'file:///local', 'http://']) await dd('/test', { url }, 400);
  const after: DirectDownloadStatus = await dd(); assert.deepEqual(after.config, before.config); assert.ok(after.liveTargets.codex.detected && after.liveTargets.codex.exists);
  assert.equal(after.liveTargets.codex.injected, false); assert.deepEqual(fs.readdirSync(home), ['.codex']); assert.equal(read(cliPaths().codexPrompt), src); assert.deepEqual(runtime.db.backups(), []);
  assert.throws(() => managedText(f.dir), /not a managed/); assert.throws(() => managedText(path.join(f.dir,'arbitrary.py')), /not a managed/);
});

test('apply deploys five exact runtime files and preserves notes and other marker blocks for all eight targets', async () => {
  const before: DirectDownloadStatus = await dd(), f = directDownloadPaths();
  const original = `Personal $& notes\r\n${IMAGE_PROMPT_START}\r\nimg\r\n${IMAGE_PROMPT_END}\r\n`;
  for (const t of Object.values(before.liveTargets)) write(t.path, original);
  const { status, system } = await dd('/apply', req); assert.equal(system.applied, true); assert.equal(system.changedPaths.length, ids.length + 6);
  assert.equal(runtime.db.backups(system.backupId)[0].reason, 'Apply direct downloader'); assert.ok(status.scriptInstalled && status.config.enabled);
  assert.deepEqual(fs.readdirSync(f.dir).sort(), ['direct_dns.py','direct_download.py','direct_net.py','direct_torrent.py',launcherName]);
  for (const name of ['direct_download.py','direct_torrent.py','direct_net.py','direct_dns.py'] as const) assert.deepEqual(fs.readFileSync(path.join(f.dir,name)), fs.readFileSync(bundledDirectFile(name)));
  if (win) assert.ok(read(f.cmd).includes(`"${status.python.executable}" -I -S -B -u "%~dp0direct_download.py" %*`));
  else { assert.equal(read(f.cmd), renderDownloadLauncher(status.python.executable, f.script)); assert.equal(fs.statSync(f.cmd).mode & 0o777, 0o700); }
  for (const id of ids) {
    const t = status.liveTargets[id], src = read(t.path);
    assert.ok(t.injected && status.config.targets[id]); assert.equal(t.id, id); assert.ok(src.startsWith(original));
    assert.equal(src.split(start).length, 2); assert.equal(directDownloadBlock(src)?.replaceAll('\r\n','\n'), status.previewMarkdown);
  }
  const repeat = await dd('/apply', req); assert.equal(repeat.system.applied, false); assert.equal(repeat.status.config.updatedAt, status.config.updatedAt);
  const refreshed = await dd('/apply', { targets: ['codex'], enableTorrent: false, mode: 'skip-proxy' });
  assert.ok(!refreshed.status.previewMarkdown.includes('magnet:')); assert.ok(!read(cliPaths().codexPrompt).includes('--bt-info'));
  assert.ok(read(cliPaths().claudePrompt).includes('--bt-info')); assert.ok(read(cliPaths().codexPrompt).includes('--system-route'));
});

test('DeepSeek Harness download rules preserve personal policy and restore a backup without the newer target flag', async () => {
  const f = cliPaths(), targets = ['deepseek-harness'], original = '# Personal policy\r\n';
  write(f.dshRules, original);
  const result = await dd('/apply', { targets }); assert.ok(result.status.liveTargets[targets[0]].injected);
  assert.ok(read(f.dshRules).startsWith(original)); assert.ok(directDownloadBlock(read(f.dshRules)));
  const backup = path.join(process.env.PHUKET_SWITCH_HOME!, 'backups', result.system.backupId, 'direct-download.json');
  const old = JSON.parse(read(backup)); delete old.config.targets['deepseek-harness']; write(backup, JSON.stringify(old));
  await api(`backups/${result.system.backupId}/restore`, {}); assert.equal(read(f.dshRules), original);
  assert.equal(runtime.db.state('directDownload').targets['deepseek-harness'], false);
  await dd('/apply', { targets }); await dd('/remove', { targets }); assert.equal(read(f.dshRules), original);
});

test('Antigravity downloader registers and removes its standalone plugin without modifying other plugins', async () => {
  const f = directDownloadPaths(), targets = ['antigravity'];
  const other = path.join(path.dirname(path.dirname(f.antigravityPluginManifest)), 'other-plugin', 'rules', 'AGENTS.md');
  write(other, 'Unrelated plugin rules\n');
  const { status } = await dd('/apply', { targets });
  const manifest = JSON.parse(read(f.antigravityPluginManifest));
  assert.equal(manifest.name, 'phuket-direct-download'); assert.deepEqual(manifest.rules, ['./rules/AGENTS.md']);
  assert.equal(path.resolve(path.dirname(f.antigravityPluginManifest), manifest.rules[0]), status.liveTargets.antigravity.path);
  assert.ok(read(f.antigravityRules).includes(`${process.platform === 'win32' ? '& ' : ''}"${status.python.executable}" -u "${f.script}"`));
  await dd('/remove', { targets }); assert.equal(fs.existsSync(f.antigravityPluginManifest), false); assert.equal(fs.existsSync(f.antigravityRules), false);
  assert.equal(read(other), 'Unrelated plugin rules\n');
});

test('applying Codex and Claude presets preserves all active managed instructions', async () => {
  runtime.db.setState('imagePrompt', { ...runtime.db.state('imagePrompt'), apiKey: 'test-value', enabled: true, targets: { claude: true, codex: true } });
  await dd('/apply', { targets: ['codex','claude-code'] });
  for (const [id,file] of [['codex',cliPaths().codexPrompt],['claude',cliPaths().claudePrompt]] as const) {
    const block = directDownloadBlock(read(file)), preset = runtime.db.createPrompt({ appType: id, name: 'preset', content: 'New prompt\n' });
    await api(`extensions/prompts/${preset.id}/apply`, {});
    const text = read(file); assert.equal(directDownloadBlock(text), block); assert.ok(text.includes(IMAGE_PROMPT_START) && text.startsWith('New prompt'));
  }
});

test('restoring a backup restores original bytes, missing files and the previous DB config', async () => {
  const before: DirectDownloadStatus = await dd(), f = directDownloadPaths();
  const original = '\uFEFFnotes with CRLF\r\n'; write(cliPaths().codexPrompt, original); write(f.cmd, 'old launcher\r\n');
  const applied = await dd('/apply', { ...req, targets: ['codex','cline'] });
  const undo = await api(`backups/${applied.system.backupId}/restore`, {}); assert.ok(undo.applied);
  assert.deepEqual(runtime.db.state('directDownload'), before.config); assert.equal(read(cliPaths().codexPrompt), original); assert.equal(read(f.cmd), 'old launcher\r\n');
  assert.deepEqual(fs.readdirSync(f.dir), [launcherName]); assert.equal(fs.existsSync(f.clineRules), false);
  await api(`backups/${undo.backupId}/restore`, {}); assert.deepEqual(runtime.db.state('directDownload'), applied.status.config); assert.ok((await dd()).scriptInstalled);
});

test('remove is surgical and consults live unselected markers before removing shared files', async () => {
  const f = directDownloadPaths(), cli = cliPaths(); write(cli.codexPrompt, 'user notes\n');
  const applied = await dd('/apply', { targets: ['codex','cline'] }); const block = directDownloadBlock(read(f.clineRules))!;
  write(f.geminiRules, 'outside\n'+block+'\n'); // Simulate an existing injection not recorded in the database.
  const one = await dd('/remove', { targets: ['codex','cline'] }); assert.ok(one.status.config.enabled && one.status.config.targets['gemini-cli'] && one.status.scriptInstalled);
  assert.equal(read(cli.codexPrompt), 'user notes\n'); assert.equal(fs.existsSync(f.clineRules), false);
  const keep = await dd('/remove', { targets: ['gemini-cli'], removeScripts: false }); assert.equal(keep.status.config.enabled, false); assert.ok(keep.status.scriptInstalled);
  assert.equal(read(f.geminiRules), 'outside\n'); write(path.join(f.dir,'keep.txt'), 'not managed');
  const last = await dd('/remove', { targets: ['cline'] }); assert.equal(last.status.scriptInstalled, false); assert.deepEqual(fs.readdirSync(f.dir), ['keep.txt']);
  assert.equal(runtime.db.backups(last.system.backupId)[0].reason, 'Remove direct downloader'); assert.notEqual(last.system.backupId, applied.system.backupId);
  await api(`backups/${last.system.backupId}/restore`, {}); assert.ok((await dd()).scriptInstalled);
  write(f.clineRules, 'my own note\n'); await dd('/apply', { targets: ['cline'] }); await dd('/remove', { targets: ['cline'] }); assert.equal(read(f.clineRules), 'my own note\n');
});

test('ambiguous markers, Windsurf overflow and missing Python fail before deployment', async () => {
  const f = directDownloadPaths(), codex = cliPaths().codexPrompt, baseConfig = runtime.db.state('directDownload');
  for (const text of [start, end+'\n'+start, start+start+end]) {
    write(codex, text); await dd('/apply', req, 409); assert.equal(read(codex), text);
  }
  write(codex, 'ok'); write(f.windsurfRules, 'x'.repeat(11990)); await dd('/preview-diff', req, 409); await dd('/apply', req, 409);
  write(f.windsurfRules, 'ok'); process.env.PHUKET_SWITCH_PYTHON = path.join(home, 'missing', 'python');
  assert.ok((await dd('/preview-diff', req)).warnings.length); await dd('/apply', req, 400); const check = await dd('/test', {}); assert.equal(check.ok, false); assert.ok(check.error);
  assert.equal(fs.existsSync(f.dir), false); assert.deepEqual(runtime.db.backups(), []); assert.deepEqual(runtime.db.state('directDownload'), baseConfig);
});

test('real isolated Python self-check and read-only loopback HTTP probe run against the bundled and deployed scripts', async () => {
  const bundled: DirectDownloadTestResult = await dd('/test', {});
  assert.ok(bundled.ok && bundled.pythonExecutable && bundled.pythonVersion); assert.equal(bundled.scriptVersion,'1.1.0'); assert.ok(bundled.capabilities.includes('magnet')); assert.equal(bundled.probe, undefined);
  assert.deepEqual(fs.readdirSync(home), []);
  const seen: string[] = []; const url = await listen((q,r) => {
    seen.push(`${q.method} ${q.url} ${q.headers.range ?? ''}`);
    if (q.url === '/start') { r.writeHead(302, { location: '/file.bin' }).end(); return; }
    if (q.method === 'HEAD') { r.writeHead(405).end(); return; }
    r.writeHead(206, { 'content-range': 'bytes 0-0/456', 'content-type': 'application/octet-stream', 'content-length': 1 }).end('x');
  });
  await dd('/apply', { mode: 'physical-nic', interfaceName: 'not a real adapter', targets: ['codex'] });
  const probe: DirectDownloadTestResult = await dd('/test', { url: url+'/start' });
  assert.equal(probe.ok, true, probe.error); assert.equal(probe.probe?.route?.systemRoute, true);
  assert.deepEqual([probe.probe?.url, probe.probe?.finalUrl, probe.probe?.filename, probe.probe?.totalSize, probe.probe?.contentType, probe.probe?.acceptRanges],
    [url+'/start', url+'/file.bin', 'file.bin', 456, 'application/octet-stream', true]);
  assert.deepEqual(seen, ['HEAD /start ', 'HEAD /file.bin ', 'GET /start bytes=0-0', 'GET /file.bin bytes=0-0']);
  const f = directDownloadPaths(); assert.equal(fs.existsSync(path.join(f.dir,'file.bin')), false); assert.equal(fs.existsSync(path.join(f.dir,'__pycache__')), false);
  // Prove the deployed script was selected, not a silently successful fallback to the bundled copy.
  write(f.script, read(f.script).replace("VERSION = '1.1.0'", "VERSION = '1.0.9'")); assert.equal((await dd('/test', {})).scriptVersion, '1.0.9');
  fs.unlinkSync(f.torrent); const broken = await dd('/test', {}); assert.equal(broken.ok, false); assert.ok(broken.error);
});

test('follow-bypass previews and applies the effective download route', async () => {
  const follow = { mode: 'follow-bypass', targets: ['codex'] };
  assert.match((await dd('/preview-diff', follow)).previewMarkdown, /--system-route\b/);
  runtime.db.setState('directBypass', { enabled: true, mode: 'physical-nic', interfaceName: 'Fixture NIC', dnsServers: ['192.0.2.1'] });
  const preview = await dd('/preview-diff', follow); assert.ok(preview.previewMarkdown.includes('--interface="Fixture NIC"') && preview.previewMarkdown.includes('--dns 192.0.2.1'));
  await dd('/apply', follow);
  assert.equal(directDownloadBlock(read(cliPaths().codexPrompt))?.replaceAll('\r\n','\n'), preview.previewMarkdown);
});
