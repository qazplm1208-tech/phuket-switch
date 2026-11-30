import { spawn } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { isDeepStrictEqual } from 'node:util';
import TOML from '@iarna/toml';
import { APP_VERSION, HARNESS_RESOURCE_ID, HARNESS_VERSION } from '../shared/constants.js';
import { harnessPeerMessageKinds, harnessRuntimeTypes, type ApplyHarnessRequest, type ApplyHarnessResult, type HarnessBoardSnapshot, type HarnessBusMessage,
  type HarnessBusPeer, type HarnessBusSnapshot, type HarnessConfig, type HarnessDiffPreview, type HarnessProfileSummary, type HarnessStatus,
  type HarnessTestRequest, type HarnessTestResult, type HarnessWorklogAgentSummary, type HarnessWorklogEntry, type HarnessWorklogQuery, type HarnessWorklogResponse,
  type RemoveHarnessRequest, type SaveHarnessRequest } from '../shared/types.js';
import { bad, conflict, elapsed, getUserHome, isRecord, missing, now, secretField } from './common.js';
import { checkUnlinkedPath, commitFiles, harnessPaths, jsonText, managedText, parseJson, type Plan } from './configFiles.js';
import type { StoredSubagentConfig, SwitchDb } from './db.js';
import { redactDshYaml } from './dshYaml.js';
import { bundledHarnessScript, detectHarnessRuntimes, harnessClientStates, harnessInstallPlan, harnessServerName, harnessUninstallPlan, renderHarnessConfigFile } from './harnessHarnesses.js';
import { strictAntiChatterPreview } from './harnessTemplates.js';
import { pythonChildEnv } from './pythonEnv.js';
import { readAstraUserEnvKey } from './subagentEnvironment.js';
import { detectPython } from './subagentPython.js';
import { publicStrings, scrub, secrets } from './subagentRedaction.js';
import { parseToml, redactToml } from './surgicalToml.js';
import { applyHarness as applyInput, harnessBusQuery, harnessPublicText as text, harnessWorklogAgentId, harnessWorklogQuery, removeHarness as removeInput, saveHarness as saveInput, scrubModelNotes, storedHarnessConfig, testHarness as testInput } from './validation.js';

function connections(db: SwitchDb) {
  const sub = db.state('subagent'), userKey = readAstraUserEnvKey() || '';
  // Only a saved user-env connection is bound to this credential's origin. Never borrow an ambient key for a new default.
  if (!sub.apiKey && sub.keySource === 'user-env') sub.apiKey = userKey;
  return { sub, keys: secrets(db, [userKey, process.env.ASTRA_API_KEY ?? '']) };
}
function summaries(sub: StoredSubagentConfig): HarnessProfileSummary[] {
  return [{ id: 'default', name: sub.groupName || sub.keyName || 'Default', groupName: sub.groupName, protocol: sub.protocol, model: sub.model, models: [sub.model], isDefault: true, notes: '' },
    ...sub.profiles.filter(p => p.enabled).map(({ id, name, groupName, protocol, model, models, notes }) => ({ id, name, groupName, protocol, model, models, isDefault: false, notes: text(notes) }))];
}
export function getHarnessStatus(db: SwitchDb): HarnessStatus {
  const { sub, keys } = connections(db), saved = db.state('harness'), python = detectPython(sub.pythonPath);
  const config = { ...saved, modelNotes: scrubModelNotes(saved.modelNotes, keys) }, availableProfiles = publicStrings(summaries(sub), keys);
  return publicStrings({ preview: true, version: HARNESS_VERSION, config, python, runtimes: detectHarnessRuntimes(python), availableProfiles,
    clients: harnessClientStates(config, python.executable ?? 'python', db.state('directBypass'), availableProfiles), runtimeScriptPath: harnessPaths().runtimeServer,
    strictPromptPreview: strictAntiChatterPreview(config), updatedAt: now() }, keys);
}
function settings(db: SwitchDb, options: SaveHarnessRequest, keys: string[]) {
  // Scrub before persisting, not just at display time: a rotated credential will no longer be in the redaction set.
  const merged = { ...db.state('harness'), ...options };
  if (!merged.allowedRuntimes.includes(merged.defaultRuntime)) throw bad('The default runtime must be in allowedRuntimes.');
  const parsed = storedHarnessConfig.safeParse(publicStrings({ ...merged, modelNotes: scrubModelNotes(merged.modelNotes, keys) }, keys));
  if (!parsed.success) throw bad('Invalid harness configuration after credential redaction. Check IDs, paths and text lengths.');
  return parsed.data;
}
export function saveHarnessConfig(db: SwitchDb, req: SaveHarnessRequest): HarnessStatus {
  const c = settings(db, saveInput.parse(req), connections(db).keys);
  if (!isDeepStrictEqual(c, db.state('harness'))) db.setState('harness', { ...c, updatedAt: now() });
  return getHarnessStatus(db);
}
function prepare(db: SwitchDb, req: ApplyHarnessRequest, preview: boolean) {
  const { sub, keys } = connections(db), { targets, ...options } = applyInput.parse(req), python = detectPython(sub.pythonPath);
  if (!preview && !python.meetsMinimum) throw bad(python.error ?? 'Python 3.10 or later is required to deploy the harness.');
  const config = settings(db, { ...options, enabled: options.enabled ?? true }, keys);
  for (const id of targets) config.targets[id] = true;
  const plan = harnessInstallPlan(targets, config, sub, python.executable ?? 'python', keys, db.state('directBypass'), publicStrings(summaries(sub), keys));
  return { plan, config, keys, python };
}
function redactFields(value: unknown, keys: string[]): unknown {
  if (Array.isArray(value)) return value.map(v => redactFields(v, keys));
  if (typeof value === 'string') return scrub(value, keys);
  if (!isRecord(value) || value instanceof Date) return value;
  return Object.fromEntries(Object.entries(value).map(([k, v]) => {
    const budget = k === 'max_context_tokens' && Number.isSafeInteger(v) || ['ASTRA_MAX_CONTEXT_TOKENS', 'ASTRA_COMPACT_TRIGGER_TOKENS'].includes(k) && /^\d{1,7}$/.test(String(v));
    const keywords = k === 'match_keywords' && Array.isArray(v) && v.every(item => typeof item === 'string');
    return [scrub(k, keys), (!budget && !keywords && secretField(k)) || /headers/i.test(k) ? '[REDACTED]' : redactFields(v, keys)];
  }));
}
function safeFile(file: string, text: string | null, keys: string[]) {
  if (text === null) return null;
  if (file.endsWith('.py')) return `# Python script; ${Buffer.byteLength(text)} bytes; SHA-256 ${createHash('sha256').update(text).digest('hex')}`;
  if (file.endsWith('.json')) text = jsonText(redactFields(parseJson(text), keys));
  else if (/\.ya?ml$/i.test(file)) text = redactDshYaml(text, 'patch');
  else if (file.endsWith('.toml')) {
    text = redactToml(text);
    // TOML keys and string contents may be escaped. Check decoded fields and arbitrary HTTP headers, not just their spelling in the file.
    const tree = parseToml(text), safe = redactFields(tree, keys);
    if (!isDeepStrictEqual(tree, safe)) text = TOML.stringify(safe as ReturnType<typeof parseToml>);
  }
  return scrub(text, keys);
}
export function previewHarness(db: SwitchDb, req: ApplyHarnessRequest): HarnessDiffPreview {
  const { plan, keys, python } = prepare(db, req, true);
  const warnings = ['Selected runtimes store the default and enabled profile credentials in private harness.json files (mode 0600).'];
  if (!python.meetsMinimum) warnings.push('Python 3.10 or later is required to apply.');
  return { preview: true, warnings, files: [...plan].map(([file, next]) => ({ path: scrub(file, keys), before: safeFile(file, managedText(file), keys), after: safeFile(file, next?.toString() ?? null, keys) })) };
}
function commit(db: SwitchDb, plan: Plan, config: HarnessConfig, reason: string): ApplyHarnessResult {
  if (!isDeepStrictEqual(db.state('harness'), config) || [...plan].some(([file, next]) => managedText(file) !== (next?.toString() ?? null))) config.updatedAt = now();
  plan.harness = { config };
  const system = commitFiles(db, 'codex', reason, plan);
  return { system: publicStrings(system, secrets(db, process.env.ASTRA_API_KEY)), status: getHarnessStatus(db) };
}
export function applyHarness(db: SwitchDb, req: ApplyHarnessRequest): ApplyHarnessResult {
  const { plan, config } = prepare(db, req, false);
  return commit(db, plan, config, 'Apply multi-agent harness');
}
export function removeHarness(db: SwitchDb, req: RemoveHarnessRequest): ApplyHarnessResult {
  const { targets, removeRules } = removeInput.parse(req), config = db.state('harness'), plan = harnessUninstallPlan(targets, removeRules !== false);
  for (const id of targets) config.targets[id] = false;
  if (!Object.values(config.targets).some(Boolean)) config.enabled = false;
  return commit(db, plan, config, 'Remove multi-agent harness');
}

// A bounded, credential-free stdio conversation. Always reap the child, including on malformed output or timeout.
async function pythonLines<T>(exe: string, args: string[], cwd: string, env: NodeJS.ProcessEnv, interact: (line: () => Promise<string>, write: (s: string) => void) => Promise<T>) {
  const child = spawn(exe, ['-I', '-S', '-B', '-u', ...args], { cwd, env, stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true });
  const closed = new Promise<void>(resolve => child.once('close', () => resolve()));
  const lines = createInterface({ input: child.stdout }), iter = lines[Symbol.asyncIterator]();
  let timer: NodeJS.Timeout | undefined, bytes = 0;
  const failure = new Promise<never>((_, reject) => {
    const fail = () => reject(new Error('Python stdio check failed.'));
    child.once('error', fail); child.stdin.once('error', fail); timer = setTimeout(fail, 8000);
    child.stdout.on('data', b => { if ((bytes += b.length) > 128 * 1024) fail(); });
  });
  try {
    const line = async () => { const r = await iter.next(); if (r.done) throw new Error('Unexpected end of Python output.'); return r.value; };
    return await Promise.race([failure, interact(line, s => { child.stdin.write(s + '\n'); })]);
  } finally { clearTimeout(timer); lines.close(); child.stdin.end(); child.kill(); await closed; }
}
const tools = ['harness_list_agents', 'harness_run_agent', 'harness_spawn_agent', 'harness_agent_status', 'harness_wait_agent', 'harness_list_bus', 'harness_send_peer_message', 'harness_read_worklogs', 'harness_set_conflict_catalog', 'harness_board_status'];
async function handshake(exe: string, config: string) {
  const script = bundledHarnessScript(), dir = fs.mkdtempSync(path.join(os.tmpdir(), 'phuket-harness-check-'));
  try {
    const file = path.join(dir, 'harness.json'); fs.writeFileSync(file, config, { mode: 0o600, flag: 'wx' });
    const env = { ...pythonChildEnv(['SystemRoot', 'WINDIR', 'TEMP', 'TMP']), HOME: dir, USERPROFILE: dir, PHUKET_SWITCH_USER_HOME: dir, PHUKET_HARNESS_DATA: dir, PLUGIN_DATA: dir, HARNESS_CONFIG_FILE: file };
    return await pythonLines(exe, [script], dir, env, async (line, write) => {
      const send = (msg: object) => write(JSON.stringify({ jsonrpc: '2.0', ...msg }));
      const receive = async (id: number) => { const m = JSON.parse(await line()); if (m?.jsonrpc !== '2.0' || m.id !== id || !isRecord(m.result)) throw new Error(); return m.result; };
      send({ id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'Phuket Switch', version: APP_VERSION } } });
      const init = await receive(1);
      if (init.serverInfo?.name !== harnessServerName || init.serverInfo.version !== HARNESS_VERSION) throw new Error();
      send({ method: 'notifications/initialized' }); send({ id: 2, method: 'tools/list', params: {} });
      const list = (await receive(2)).tools;
      if (!Array.isArray(list) || list.length !== tools.length || !tools.every(n => list.some(t => t?.name === n))) throw new Error();
      return { tools: list.map(t => String(t.name)), serverVersion: HARNESS_VERSION, toolsCount: list.length };
    });
  } finally { fs.rmSync(dir, { recursive: true, force: true, maxRetries: 3 }); }
}
function workspaceExists(c: HarnessConfig, workspace: string) {
  if (!workspace) return true; // A caller can supply cwd at run time.
  const h = harnessPaths(), files = c.targets.antigravity ? [h.pluginConfig] : [];
  if (!files.length || Object.entries(c.targets).some(([id, enabled]) => id !== 'antigravity' && enabled)) files.push(h.runtimeConfig);
  const expanded = workspace.replace(/^~(?=[\\/]|$)/, () => getUserHome());
  return files.every(file => { try { return fs.statSync(path.resolve(path.dirname(file), expanded)).isDirectory(); } catch { return false; } });
}
export async function testHarness(db: SwitchDb, req: HarnessTestRequest): Promise<HarnessTestResult> {
  const start = performance.now(), { agentId, pythonPath } = testInput.parse(req), { sub, keys } = connections(db), c = db.state('harness');
  const python = detectPython(pythonPath ?? sub.pythonPath), runtimes = detectHarnessRuntimes(python), profiles = new Set(summaries(sub).map(p => p.id.toLowerCase()));
  const runtimeReady = runtimes.some(r => c.allowedRuntimes.includes(r.id) && r.available), workspaceReady = workspaceExists(c, c.defaultWorkspace);
  const selected = c.agents.filter(a => a.enabled && (!agentId || a.id === agentId));
  if (agentId && !selected.length) throw missing('Enabled harness agent');
  const agents = selected.map(a => {
    const workspace = a.workspace || c.defaultWorkspace, exists = workspaceExists(c, workspace), runtimeAvailable = runtimes.some(r => r.id === a.harnessType && r.available), profileFound = profiles.has(a.profileId.toLowerCase());
    const allowed = c.allowedRuntimes.includes(a.harnessType);
    const issues = [!exists && 'Workspace directory not found.', !allowed && 'Runtime is disabled in allowedRuntimes.', !runtimeAvailable && 'Runtime not available.', !profileFound && 'Enabled profile not found.'].filter(Boolean);
    return { agentId: a.id, roleName: a.roleName, harnessType: a.harnessType, runtimeAvailable, workspace, workspaceExists: exists, profileFound, ok: !issues.length, ...(issues.length ? { issue: issues.join(' ') } : {}) };
  });
  const result: HarnessTestResult = { ok: false, preview: true, latencyMs: 0, pythonExecutable: python.executable, pythonVersion: python.version, serverVersion: null, toolsCount: 0, tools: [], agents, testedAt: now() };
  if (!python.meetsMinimum || !python.executable) result.error = python.error ?? 'Python 3.10 or later is required.';
  else try {
    const at = performance.now(); Object.assign(result, await handshake(python.executable, renderHarnessConfigFile(c, sub, true, keys)), { handshakeLatencyMs: elapsed(at) });
    const issues = [!runtimeReady && 'No allowed harness runtime is available.', !workspaceReady && 'Default workspace directory not found.',
      agents.some(a => !a.ok) && 'One or more enabled agents failed readiness checks.'].filter(Boolean);
    result.ok = !issues.length;
    if (issues.length) result.error = issues.join(' ');
  } catch { result.error = 'The bundled harness server did not complete its MCP handshake.'; }
  result.latencyMs = elapsed(start); return publicStrings(result, keys);
}

const MAX_BUS_BYTES = 4 * 1024 * 1024;
function busPaths(requested?: string) {
  const teamId = harnessBusQuery.parse({ teamId: requested }).teamId ?? 'default';
  const data = process.env.PHUKET_HARNESS_DATA || process.env.PLUGIN_DATA || path.join(getUserHome(), '.gemini', 'antigravity', 'plugin_data', harnessServerName);
  const bus = path.resolve(data, 'bus'), team = path.join(bus, teamId);
  checkUnlinkedPath(team);
  return { teamId, bus, team };
}
function busStat(file: string) {
  checkUnlinkedPath(file);
  const stat = fs.lstatSync(file, { throwIfNoEntry: false });
  if (stat && !stat.isFile()) throw conflict('Refusing a non-regular harness bus file.');
  return stat;
}
function withBusFile<T>(file: string, read: (fd: number, size: number) => T) {
  const before = busStat(file);
  if (!before) return null;
  if (before.size > MAX_BUS_BYTES) throw conflict('Harness bus file exceeds the 4 MiB read limit.');
  const fd = fs.openSync(file, fs.constants.O_RDONLY | (fs.constants.O_NOFOLLOW ?? 0) | (fs.constants.O_NONBLOCK ?? 0));
  try {
    const stat = fs.fstatSync(fd);
    if (!stat.isFile() || stat.nlink !== 1 || stat.ino !== before.ino || stat.dev !== before.dev || stat.size > MAX_BUS_BYTES) throw conflict('Harness bus file changed; retry.');
    return read(fd, stat.size);
  } finally { fs.closeSync(fd); }
}
function readRange(fd: number, start: number, end: number) {
  const bytes = Buffer.allocUnsafe(end - start);
  for (let i = 0; i < bytes.length;) {
    const n = fs.readSync(fd, bytes, i, bytes.length - i, start + i);
    if (!n) throw conflict('Harness bus file changed; retry.');
    i += n;
  }
  return bytes;
}
const busText = (file: string) => withBusFile(file, (fd, size) => readRange(fd, 0, size).toString('utf8'));
function timestamp(v: unknown) {
  const ms = typeof v === 'number' ? v * 1000 : typeof v === 'string' ? Date.parse(v) : NaN, date = new Date(ms);
  return Number.isFinite(date.getTime()) ? date.toISOString() : null;
}
function busPeer(key: string, v: unknown): HarnessBusPeer[] {
  if (!isRecord(v) || !harnessRuntimeTypes.includes(v.harness_type) || !['idle', 'running', 'completed', 'failed'].includes(v.status) || !['edit', 'readonly'].includes(v.mode)) return [];
  return [{ agentId: text(v.agent_id ?? v.id ?? key), roleName: text(v.role_name), responsibility: text(v.responsibility), harnessType: v.harness_type,
    workspace: text(v.workspace), ownedPaths: Array.isArray(v.owned_paths) ? v.owned_paths.filter((s: unknown) => typeof s === 'string') : [], mode: v.mode, status: v.status, updatedAt: timestamp(v.updated_at) }];
}
function busMessage(v: unknown): HarnessBusMessage | null {
  if (!isRecord(v) || !harnessPeerMessageKinds.includes(v.kind) || !text(v.id) || !text(v.from_agent) || !text(v.to_agent)) return null;
  const createdAt = timestamp(v.created_at);
  return createdAt ? { id: v.id, fromAgent: v.from_agent, fromRole: text(v.from_role), toAgent: v.to_agent, kind: v.kind,
    subject: text(v.subject), body: text(v.body), replyTo: text(v.reply_to) || null, expectReply: v.expect_reply === true, createdAt } : null;
}
const strings = (v: unknown): string[] => Array.isArray(v) ? v.filter((s): s is string => typeof s === 'string').map(text) : [];
const rows = (v: unknown): Record<string, any>[] => Array.isArray(v) ? v.filter(isRecord) : [];
function busKeys(db: SwitchDb) {
  const env = Object.entries(process.env).flatMap(([name, value]) => value && /(?:^|_)(?:API_KEY|TOKEN|PASSWORD|SECRET)$/i.test(name) ? [value] : []);
  const sub = db.state('subagent');
  if (sub.keySource === 'user-env' && !sub.apiKey) env.push(readAstraUserEnvKey() ?? '');
  return secrets(db, env);
}
function boardSnapshot(team: string, keys: string[]): HarnessBoardSnapshot {
  const b = parseJson(busText(path.join(team, 'board.json')));
  // Resource names also occur as JSON property names; a value-only redactor misses those keys.
  const resources = (v: unknown) => Object.entries(isRecord(v) ? v : {}).filter(([name]) => HARNESS_RESOURCE_ID.test(name));
  return {
    potentialConflicts: rows(b.potential_conflicts).filter(r => HARNESS_RESOURCE_ID.test(text(r.resource))).map(r => ({ resource: text(r.resource), description: text(r.description), matchKeywords: strings(r.match_keywords) })),
    activeNotices: resources(b.active_notices).flatMap(([resource, n]) => {
      const postedAt = timestamp(n?.posted_at);
      return isRecord(n) && postedAt ? [{ noticeId: text(n.notice_id), resource, holderAgent: text(n.holder_agent), holderRole: text(n.holder_role), commandSummary: text(n.command_summary), executed: n.executed === true, postedAt }] : [];
    }),
    queues: Object.fromEntries(resources(b.queues).map(([resource, queue]) => [scrub(resource, keys), rows(queue).flatMap(w => {
      const enqueuedAt = timestamp(w.enqueued_at);
      return enqueuedAt ? [{ agentId: text(w.agent_id), roleName: text(w.role_name), commandSummary: text(w.command_summary), enqueuedAt }] : [];
    })])),
    pendingTurns: Object.fromEntries(resources(b.pending_turns).flatMap(([resource, turn]) => {
      const notifiedAt = timestamp(turn?.notified_at);
      return isRecord(turn) && notifiedAt ? [[scrub(resource, keys), { agentId: text(turn.agent_id), roleName: text(turn.role_name), notifiedAt }]] : [];
    })),
    recentEvents: rows(b.recent_events).slice(-100).flatMap(e => {
      const createdAt = timestamp(e.created_at), type = text(e.type ?? e.event), resource = text(e.resource), agentId = text(e.agent_id);
      if (!type || !createdAt) return [];
      // Runtime events use `event` and event-specific fields. Do not serialize the whole record into detail.
      const detail = text(e.detail) || [text(e.reason), text(e.outcome), Number.isSafeInteger(e.queue_position) ? `#${e.queue_position}` : '', strings(e.resources).join(', ')].filter(Boolean).join(': ');
      const id = text(e.id) || createHash('sha256').update(JSON.stringify([createdAt, type, resource, agentId, detail])).digest('hex').slice(0, 20);
      return [{ id, type, resource, agentId, detail, createdAt }];
    }),
  };
}
function worklogFiles(team: string) {
  const dir = path.join(team, 'worklogs'); checkUnlinkedPath(dir);
  const stat = fs.lstatSync(dir, { throwIfNoEntry: false });
  if (!stat) return [];
  if (!stat.isDirectory()) throw conflict('Harness worklogs must be a regular directory.');
  return fs.readdirSync(dir).filter(name => name.endsWith('.jsonl')).sort().map(name => path.join(dir, name));
}
function* jsonLines(file: string) {
  for (const [line] of (busText(file) ?? '').matchAll(/[^\r\n]+/g)) {
    let row: unknown;
    try { row = JSON.parse(line); } catch { continue; } // A concurrent append can leave an incomplete final line.
    if (isRecord(row)) yield row;
  }
}
// The runtime atomically replaces each JSONL and numbers rounds from one. Read from the end: the bus overview needs one row's metadata, never an agent's whole history.
function worklogTail<T>(file: string, agentId: string, limit: number, project: (r: Record<string, any>, createdAt: string) => T) {
  const entries: T[] = []; let totalRounds = 0;
  withBusFile(file, (fd, size) => {
    let lineEnd = size;
    const consume = (start: number) => {
      const end = lineEnd; lineEnd = start - 1;
      if (start >= end) return;
      let row: unknown;
      try { row = JSON.parse(readRange(fd, start, end).toString('utf8')); } catch (err) { if (err instanceof SyntaxError) return; throw err; }
      if (!isRecord(row) || row.agent_id !== agentId || !Number.isSafeInteger(row.round_number) || row.round_number <= 0) return;
      const createdAt = timestamp(row.created_at);
      if (!createdAt || !harnessRuntimeTypes.includes(row.harness_type)) return;
      if (!entries.length) totalRounds = row.round_number;
      entries.push(project(row, createdAt));
    };
    for (let end = size; end > 0 && entries.length < limit;) {
      const start = Math.max(0, end - 8192), block = readRange(fd, start, end);
      for (let i = block.length - 1; i >= 0 && entries.length < limit; i--) if (block[i] === 10) consume(start + i + 1);
      end = start;
    }
    if (entries.length < limit) consume(0);
  });
  return { entries: entries.reverse(), totalRounds };
}
function worklogAgents(team: string): HarnessWorklogAgentSummary[] {
  return worklogFiles(team).flatMap(file => {
    const agentId = path.basename(file, '.jsonl');
    if (!harnessWorklogAgentId.safeParse(agentId).success) return [];
    const { entries, totalRounds } = worklogTail(file, agentId, 1, (row, at) => ({ roleName: text(row.role_name), latestAt: at }));
    return [{ agentId, roundsCount: totalRounds, roleName: entries[0]?.roleName ?? '', latestAt: entries[0]?.latestAt ?? null }];
  });
}
export function getHarnessWorklogs(db: SwitchDb, req: HarnessWorklogQuery): HarnessWorklogResponse {
  const { agentId, limit, teamId: requested } = harnessWorklogQuery.parse(req), { team, teamId } = busPaths(requested);
  // This route never enumerates the directory or opens another agent's log.
  const rounds = worklogTail<HarnessWorklogEntry>(path.join(team, 'worklogs', agentId + '.jsonl'), agentId, limit, (row, createdAt) => ({
    id: text(row.id), roundNumber: row.round_number, agentId, roleName: text(row.role_name), harnessType: row.harness_type, workspace: text(row.workspace),
    model: text(row.model), taskSummary: text(row.task_summary), howImplemented: text(row.how_implemented), filesChanged: strings(row.files_changed),
    commandsRun: rows(row.commands_run).map(c => ({ command: text(c.command), exitCode: Number.isSafeInteger(c.exit_code) ? c.exit_code : null })), status: text(row.status), createdAt,
  }));
  return publicStrings({ preview: true, teamId, agentId, ...rounds, updatedAt: now() }, busKeys(db));
}
export function getHarnessBus(db: SwitchDb, requested?: string): HarnessBusSnapshot {
  const { teamId, bus, team } = busPaths(requested);
  const teams = fs.existsSync(bus) ? fs.readdirSync(bus, { withFileTypes: true }).filter(e => e.isDirectory() && harnessBusQuery.safeParse({ teamId: e.name }).success).map(e => e.name).sort() : [];
  const peers = Object.entries(parseJson(busText(path.join(team, 'roster.json')))).flatMap(([key, v]) => busPeer(key, v));
  const messages: HarnessBusMessage[] = [];
  for (const row of jsonLines(path.join(team, 'messages.jsonl'))) { const message = busMessage(row); if (message) messages.push(message); }
  const keys = busKeys(db);
  return publicStrings({ preview: true, teamId, teams, peers, messages, board: boardSnapshot(team, keys), worklogAgents: worklogAgents(team), updatedAt: now() }, keys);
}
function clearTeam(team: string) {
  const file = path.join(team, 'roster.json'), roster = parseJson(busText(file));
  const clear = ['messages.jsonl', 'read_state.json', 'board.json'].map(name => path.join(team, name)).concat(worklogFiles(team)).filter(p => busStat(p));
  const entries = Object.entries(roster), keep = entries.filter(([, row]) => !isRecord(row) || row.status !== 'idle');
  if (keep.length !== entries.length) {
    const tmp = file + '.tmp-' + randomUUID();
    try {
      checkUnlinkedPath(tmp); fs.writeFileSync(tmp, jsonText(Object.fromEntries(keep)), { flag: 'wx', mode: 0o600, flush: true });
      busStat(file); fs.renameSync(tmp, file);
    } finally { checkUnlinkedPath(tmp); fs.rmSync(tmp, { force: true }); }
  }
  for (const p of clear) { if (busStat(p)) fs.unlinkSync(p); }
}
export async function clearHarnessBus(db: SwitchDb, requested?: string) {
  const { team } = busPaths(requested), lock = path.join(team, '.bus.lock');
  const directory = fs.lstatSync(team, { throwIfNoEntry: false });
  if (!directory) return; // Missing team: don't create anything.
  if (!directory.isDirectory()) throw conflict('Harness team must be a directory.');
  busStat(lock); // Reject a linked lock; the runtime helper creates a missing one inside this team.
  // Use the same persistent flock/msvcrt lock even for an offline import: a worker can start claiming or appending during a clear.
  const python = detectPython(db.state('subagent').pythonPath);
  if (!python.meetsMinimum || !python.executable) throw conflict('Python is required to lock a live harness bus.');
  const source = 'import pathlib,runpy,sys\nh=runpy.run_path(sys.argv[1])\nwith h["_file_lock"](pathlib.Path(sys.argv[2])):\n print("locked",flush=True);sys.stdin.readline()';
  try {
    await pythonLines(python.executable, ['-c', source, bundledHarnessScript(), lock], team, pythonChildEnv(['SystemRoot', 'WINDIR', 'TEMP', 'TMP']), async line => {
      if (await line() !== 'locked') throw new Error();
      clearTeam(team);
    });
  } catch { throw conflict('Cannot safely clear the harness bus. Check for linked files or a busy team and retry.'); }
}
