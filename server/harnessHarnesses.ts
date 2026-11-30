import fs from 'node:fs';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { HARNESS_VERSION } from '../shared/constants.js';
import { harnessRuntimeTypes, subagentHarnessIds, type DirectBypassConfig, type HarnessClientState, type HarnessConfig,
  type HarnessProfileSummary, type HarnessRuntimeInfo, type HarnessRuntimeType, type SubagentHarnessId as Id, type SubagentPythonInfo } from '../shared/types.js';
import { bad, conflict, getUserHome, isRecord, own } from './common.js';
import { harnessPaths, jsonText, managedText, parseJson, subagentPaths, type Plan } from './configFiles.js';
import type { StoredSubagentConfig } from './db.js';
import { bundledDirectFile } from './directFiles.js';
import { dshPatch, dumpDshYaml, isDshMap } from './dshYaml.js';
import { editHarnessBlock, harnessBlock } from './harnessRules.js';
import { renderHarnessRules, renderHarnessSkill } from './harnessTemplates.js';
import { bundledScript } from './subagentPython.js';
import { configKeys, publicStrings, scrub } from './subagentRedaction.js';
import { harnessPublicText, scrubModelNotes } from './validation.js';
import { parseToml, replaceTomlSubtree } from './surgicalToml.js';

export const harnessServerName = 'phuket-harness';
const names: Record<Id, string> = { antigravity: 'Antigravity', 'claude-code': 'Claude', codex: 'Codex', 'gemini-cli': 'Gemini CLI', 'deepseek-harness': 'DeepSeek Harness', cursor: 'Cursor', windsurf: 'Windsurf', opencode: 'OpenCode', cline: 'Cline' };
const commands = { 'claude-code': 'claude', codex: 'codex', 'gemini-cli': 'gemini', 'deepseek-harness': 'dsh', opencode: 'opencode' } satisfies Record<Exclude<HarnessRuntimeType, 'astra-native'>, string>;
function findExecutable(command: string, dirs: string[]) {
  for (const dir of dirs) for (const ext of process.platform === 'win32' ? ['.exe', '.cmd', '.bat'] : ['']) {
    const file = path.join(dir, command + ext);
    try {
      if (!fs.statSync(file, { throwIfNoEntry: false })?.isFile()) continue;
      if (process.platform !== 'win32') fs.accessSync(file, fs.constants.X_OK);
      return file;
    } catch { /* Unreadable PATH entry. Never run a CLI for detection. */ }
  }
  return null;
}
function runtimeSearchDirs() {
  const home = getUserHome(), isolated = process.env.PHUKET_SWITCH_USER_HOME !== undefined;
  const at = (...parts: string[]) => path.join(home, ...parts);
  const userBins = [at('.local', 'bin'), at('.claude', 'local')];
  const fallback = process.platform === 'win32'
    ? [path.join(!isolated && process.env.APPDATA || at('AppData', 'Roaming'), 'npm'), ...userBins,
      path.join(!isolated && process.env.LOCALAPPDATA || at('AppData', 'Local'), 'Programs', 'claude')]
    : [...(isolated ? [] : ['/opt/homebrew/bin', '/usr/local/bin']), ...userBins, at('.npm-global', 'bin')];
  const envDirs = (process.env.PATH ?? '').split(path.delimiter).map(d => d.replace(/^"(.*)"$/, '$1'));
  return [...new Set([...envDirs, ...fallback].filter(d => path.isAbsolute(d)))];
}
export function detectHarnessRuntimes(python: SubagentPythonInfo): HarnessRuntimeInfo[] {
  const dirs = runtimeSearchDirs();
  return harnessRuntimeTypes.map(id => {
    if (id === 'astra-native') return { id, name: 'Astra 内置原生', available: python.meetsMinimum, executable: python.executable, supportsNativePeerTools: true, note: 'Native peer tools; Python 3.10+ required.' };
    const executable = findExecutable(commands[id], dirs);
    return { id, name: id === 'claude-code' ? 'Claude Code' : names[id], available: !!executable, executable, supportsNativePeerTools: false, note: 'External CLI; peer messages use the peer CLI bridge.' };
  });
}
export function bundledHarnessScript() {
  const script = path.join(path.dirname(bundledScript()), 'harness_mcp_server.py');
  if (!fs.existsSync(script)) throw conflict('The bundled harness server is missing.');
  return script;
}
export function renderHarnessConfigFile(harness: HarnessConfig, subagent: StoredSubagentConfig, masked = false, keys = configKeys(subagent)) {
  const profile = (p: StoredSubagentConfig | StoredSubagentConfig['profiles'][number]) => {
    const extra = 'id' in p;
    const fields = { id: extra ? p.id : 'default', name: scrub(extra ? p.name : p.groupName || p.keyName || 'Default', keys), group_name: scrub(p.groupName, keys),
      enabled: true, protocol: p.protocol, base_url: p.baseUrl, model: p.model, models: extra ? p.models : [p.model], reasoning_effort: p.reasoningEffort,
      max_context_tokens: p.maxContextTokens, notes: harnessPublicText(scrub(extra ? p.notes ?? '' : '', keys)) };
    return { ...(masked ? publicStrings(fields, keys) : fields), api_key: masked ? '[REDACTED]' : p.apiKey };
  };
  const c = publicStrings(harness, keys);
  return jsonText({ version: 1, preview: true, enabled: c.enabled, default_workspace: c.defaultWorkspace, team_instructions: c.teamInstructions ?? '',
    strict_anti_chatter: c.strictAntiChatter, max_peer_messages_per_turn: c.maxPeerMessagesPerTurn, max_messages_per_pair: c.maxMessagesPerPair, allow_auto_wake_peer: c.allowAutoWakePeer,
    allowed_runtimes: c.allowedRuntimes, default_runtime: c.defaultRuntime, default_workspace_mode: c.defaultWorkspaceMode, default_mode: c.defaultMode, model_notes: scrubModelNotes(c.modelNotes, keys),
    dispatch_only_coordinator: c.dispatchOnlyCoordinator, auto_record_worklog: c.autoRecordWorklog, enable_conflict_board: c.enableConflictBoard,
    default_conflict_resources: c.defaultConflictResources.map(r => ({ resource: r.resource, description: r.description, match_keywords: r.matchKeywords })),
    default_profile: profile(subagent), profiles: subagent.profiles.filter(p => p.enabled).map(profile),
    agents: c.agents.map(a => ({ id: a.id, role_name: a.roleName, responsibility: a.responsibility, enabled: a.enabled, profile_id: a.profileId, model: a.model,
      reasoning_effort: a.reasoningEffort, max_context_tokens: a.maxContextTokens, workspace: a.workspace, workspace_mode: a.workspaceMode, owned_paths: a.ownedPaths,
      harness_type: a.harnessType, mode: a.mode, allow_outside_workspace: a.allowOutsideWorkspace, allow_shell: a.allowShell, max_steps: a.maxSteps,
      extra_args: a.extraArgs, allow_peer_messaging: a.allowPeerMessaging, custom_prompt: a.customPrompt ?? '' })),
  });
}

const dirExists = (dir: string) => fs.lstatSync(dir, { throwIfNoEntry: false })?.isDirectory() === true;
function paths(id: Id) {
  const h = harnessPaths(), f = subagentPaths();
  if (id === 'claude-code') {
    const cli = fs.existsSync(f.claudeMcp) || dirExists(path.dirname(f.claudeRules));
    const desktops = [f.desktopMcp, f.desktop3pMcp].filter(file => fs.existsSync(file) || dirExists(path.dirname(file)));
    const withCli = cli || !desktops.length, mcp = [...(withCli ? [f.claudeMcp] : []), ...desktops];
    return { mcp, all: [f.claudeMcp, f.desktopMcp, f.desktop3pMcp], rules: withCli ? f.claudeRules : null, root: path.dirname(withCli ? f.claudeRules : desktops[0]) };
  }
  const clients: Record<Exclude<Id, 'claude-code'>, [string, string | null]> = {
    antigravity: [h.pluginMcp, h.pluginRules], codex: [f.codexMcp, f.codexRules], 'gemini-cli': [f.geminiMcp, f.geminiRules], 'deepseek-harness': [f.dshMcp, f.dshRules],
    cursor: [f.cursorMcp, null], windsurf: [f.windsurfMcp, f.windsurfRules], opencode: [f.opencodeMcp, f.opencodeRules],
    cline: [dirExists(path.dirname(f.clineVsMcp)) ? f.clineVsMcp : f.clineMcp, h.clineRules],
  };
  const [file, rules] = clients[id];
  return { mcp: [file], all: id === 'cline' ? [f.clineMcp, f.clineVsMcp] : [file], rules,
    root: id === 'antigravity' ? path.join(getUserHome(), '.gemini', 'config') : id === 'cline' ? path.join(getUserHome(), '.cline') : path.dirname(file) };
}
const configPath = (id: Id, h: ReturnType<typeof harnessPaths>) => id === 'antigravity' ? h.pluginConfig : h.runtimeConfig;
function entry(id: Id, file: string, command: string, direct?: DirectBypassConfig) {
  const h = harnessPaths(), args = ['-u', id === 'antigravity' ? h.pluginServer : h.runtimeServer];
  const env = { PYTHONUTF8: '1', PYTHONIOENCODING: 'utf-8', PYTHONUNBUFFERED: '1', HARNESS_CONFIG_FILE: configPath(id, h),
    ...(process.env.PHUKET_SWITCH_USER_HOME !== undefined ? { PHUKET_SWITCH_USER_HOME: getUserHome() } : {}),
    ...(direct?.enabled && direct.applyToSubagent ? { ASTRA_DIRECT_BYPASS: direct.mode, ...(direct.interfaceName ? { ASTRA_DIRECT_INTERFACE: direct.interfaceName } : {}),
      ...(direct.dnsServers.length ? { ASTRA_DIRECT_DNS: direct.dnsServers.join(',') } : {}) } : {}) };
  if (id === 'opencode') return { type: 'local', command: [command, ...args], environment: env, enabled: true };
  return { command, args, env, ...(id === 'claude-code' && file === subagentPaths().claudeMcp ? { type: 'stdio' } : id === 'codex' ? { enabled: true, startup_timeout_sec: 30, tool_timeout_sec: 300 }
    : id === 'gemini-cli' ? { timeout: 300000 } : id === 'cline' ? { disabled: false, autoApprove: [] } : {}) };
}
const inserts = (item: unknown): unknown[] => isDshMap(item) && Array.isArray(item.insert) ? item.insert : [];
const ownedPlugin = (v: unknown): v is Record<string, unknown> => isDshMap(v) && v.id === harnessServerName;
function configNode(id: Id, text: string | null) {
  const doc = id === 'codex' ? parseToml(text ?? '') : parseJson(text), key = id === 'codex' ? 'mcp_servers' : id === 'opencode' ? 'mcp' : 'mcpServers';
  if (doc[key] !== undefined && !isRecord(doc[key])) throw conflict('MCP servers must be a table.');
  return { doc, key, servers: own(doc[key]) };
}
function installed(id: Id, src: string | null) {
  if (id === 'deepseek-harness') return dshPatch(src).flatMap(inserts).filter(ownedPlugin).map(p => own(p.config));
  const value = configNode(id, src).servers[harnessServerName];
  return isRecord(value) ? [value] : [];
}
// The document has already passed JSON.parse. Locate direct-member value spans so adding our entry never reserializes a foreign server (or rounds a foreign JSON number).
function jsonMembers(src: string, open: number) {
  const lexer = /"(?:\\.|[^"\\])*"|[{}\[\],:]|[^\s{}\[\],:"]+/g;
  lexer.lastIndex = open + 1;
  const next = () => { const token = lexer.exec(src); if (!token) throw conflict('Invalid JSON configuration.'); return token; };
  const fields: { key: string; at: number; start: number; end: number }[] = [];
  for (let name = next(); name[0] !== '}'; name = next()) {
    next(); // colon
    const value = next(); let depth = Number(value[0] === '{' || value[0] === '[');
    while (depth) {
      const [token] = next();
      if (token === '}' || token === ']') depth--; else if (token === '{' || token === '[') depth++;
    }
    fields.push({ key: JSON.parse(name[0]), at: name.index, start: value.index, end: lexer.lastIndex });
    if (next()[0] === '}') break;
  }
  return fields;
}
function editJsonMember(src: string, open: number, key: string, value: object | null) {
  const fields = jsonMembers(src, open), index = fields.findIndex(f => f.key === key), field = fields[index];
  if (fields.some((f, i) => f.key === key && i !== index)) throw conflict('Duplicate managed JSON member.');
  const prior = fields[index - 1]?.end ?? open + 1, nl = src.includes('\r\n') ? '\r\n' : '\n';
  if (!value) {
    if (!field) return src;
    const end = index === 0 && fields.length > 1 ? src.indexOf(',', field.end) + 1 : field.end;
    return src.slice(0, prior) + src.slice(end);
  }
  const indent = (pos: number) => /^[ \t]*/.exec(src.slice(src.lastIndexOf('\n', pos - 1) + 1, pos))![0];
  const spaces = fields.length ? indent((field ?? fields[0]).at) : indent(open) + '  ';
  const text = JSON.stringify(value, null, 2).replace(/\n/g, nl + spaces);
  if (field) return src.slice(0, field.start) + text + src.slice(field.end);
  const at = fields.at(-1)?.end ?? open + 1;
  return src.slice(0, at) + (fields.length ? ',' : '') + nl + spaces + JSON.stringify(key) + ': ' + text + src.slice(at);
}
function renderMcp(id: Id, src: string | null, value: ReturnType<typeof entry> | null) {
  if (id === 'deepseek-harness') {
    const patch = dshPatch(src), plugin = value && { id: harnessServerName, name: '@deepseek-ai/dsh-mcp-client', config: { serverName: harnessServerName, transport: 'stdio', toolCallTimeoutMs: 300000, ...value } };
    const nl = src?.includes('\r\n') ? '\r\n' : '\n', bom = src?.startsWith('\uFEFF') ? '\uFEFF' : '', body = (src ?? '').slice(bom.length);
    const fragment = (item: unknown) => dumpDshYaml([item]).replace(/\n/g, nl);
    const block = plugin ? fragment({ insert: [plugin] }) : '';
    const owned = patch.flatMap(inserts).filter(ownedPlugin);
    // Normal block-style patches can keep all foreign YAML verbatim (comments, tags, aliases and line endings).
    if (!owned.length) {
      if (!plugin) return src;
      const next = bom + block + body;
      try { if (isDeepStrictEqual(dshPatch(next), [{ insert: [plugin] }, ...patch])) return next; } catch { /* Flow-style patch; use the structured edit below. */ }
    } else if (owned.length === 1 && isDshMap(patch[0]) && Object.keys(patch[0]).length === 1 && inserts(patch[0]).length === 1 && inserts(patch[0])[0] === owned[0]) {
      const prefix = fragment(patch[0]);
      if (body.startsWith(prefix)) return (bom + block + body.slice(prefix.length)) || null;
    }
    let found = false;
    const next = patch.flatMap(item => {
      if (!isDshMap(item) || !inserts(item).some(ownedPlugin)) return [item];
      const insert = inserts(item).flatMap(p => { if (!ownedPlugin(p)) return [p]; const add = !found && plugin; found = true; return add ? [add] : []; });
      return insert.length || Object.keys(item).length > 1 ? [{ ...item, insert }] : [];
    });
    if (!found && !plugin) return src;
    if (!found) next.push({ insert: [plugin] }); // Do not inherit a foreign Cordis selector.
    return next.length ? dumpDshYaml(next) : null;
  }
  const { doc, key, servers } = configNode(id, src);
  if (!value && !Object.hasOwn(servers, harnessServerName)) return src;
  if (id === 'codex') {
    const source = src ?? '', section = [key, harnessServerName];
    const rest = Object.hasOwn(servers, harnessServerName) ? replaceTomlSubtree(source, section, null) : source;
    if (!value) return rest;
    // Do not introduce a freestanding blank line between the two managed tables: the surgical remover preserves all such lines as user text.
    const nl = source.includes('\r\n') ? '\r\n' : '\n';
    const stanza = replaceTomlSubtree('', section, value).replace(/\n\n(?=[ \t]*\[mcp_servers\.phuket-harness\.env\]\n)/g, '\n').replace(/\n/g, nl);
    const out = rest + (rest && !rest.endsWith('\n') ? nl : '') + stanza;
    parseToml(out); return out;
  }
  if (!value && id === 'antigravity' && Object.keys(servers).length === 1 && Object.keys(doc).length === 1) return null;
  if (src === null) return value ? jsonText({ [key]: { [harnessServerName]: value } }) : null;
  const root = src.indexOf('{'), maps = jsonMembers(src, root).filter(f => f.key === key);
  if (maps.length > 1) throw conflict('Duplicate MCP server tables in JSON.');
  return maps.length ? editJsonMember(src, maps[0].start, harnessServerName, value) : editJsonMember(src, root, key, value && { [harnessServerName]: value });
}
export function harnessClientStates(c: HarnessConfig, exe: string, direct?: DirectBypassConfig, profiles: HarnessProfileSummary[] = []): HarnessClientState[] {
  const counts = new Map<string, Pick<HarnessClientState, 'installedAgentCount' | 'installedRuntimeCount'>>(), h = harnessPaths();
  return subagentHarnessIds.map(id => {
    const p = paths(id), file = p.mcp[0], notes: string[] = [];
    const state: HarnessClientState = { id, name: names[id], detected: dirExists(p.root), installed: false, rulesInstalled: false, supportsRules: !!p.rules, installedAgentCount: 0,
      mcpPath: file, rulesPath: p.rules, snippet: renderMcp(id, null, entry(id, file, exe, direct))!,
      rulesSnippet: renderHarnessRules(c, id, profiles), notes };
    if (!p.rules) notes.push(id === 'cursor' ? 'Paste the rule in .cursor/rules/phuket-harness.mdc.' : 'Paste the rule into your project instructions.');
    if (p.mcp.length > 1) notes.push('Also manages: ' + p.mcp.slice(1).join(', '));
    try {
      for (const file of p.mcp) {
        const src = managedText(file); state.detected ||= src !== null || (id !== 'claude-code' && dirExists(path.dirname(file)));
        for (const server of installed(id, src)) {
          state.installed = true;
          const config = configPath(id, h);
          if (own(server.env ?? server.environment).HARNESS_CONFIG_FILE !== config) continue; // Never open a foreign path.
          if (!counts.has(config)) {
            const { agents, allowed_runtimes } = parseJson(managedText(config));
            counts.set(config, { installedAgentCount: Array.isArray(agents) ? agents.filter(a => isRecord(a) && a.enabled === true).length : 0,
              ...(Array.isArray(allowed_runtimes) ? { installedRuntimeCount: harnessRuntimeTypes.filter(id => allowed_runtimes.includes(id)).length } : {}) });
          }
          Object.assign(state, counts.get(config));
        }
      }
      if (p.rules) state.rulesInstalled = !!harnessBlock(managedText(p.rules) ?? '');
    } catch { notes.push('Configuration is invalid or is not a regular managed path.'); }
    return state;
  });
}
export function harnessInstallPlan(ids: Id[], c: HarnessConfig, sub: StoredSubagentConfig, exe: string, keys = configKeys(sub), direct?: DirectBypassConfig, profiles: HarnessProfileSummary[] = []): Plan {
  const plan: Plan = new Map(), h = harnessPaths(), config = renderHarnessConfigFile(c, sub, false, keys), display = publicStrings(c, keys);
  if (Buffer.byteLength(config) > 2 * 1024 * 1024) throw bad('Harness configuration exceeds the runtime limit of 2 MiB.');
  const server = fs.readFileSync(bundledHarnessScript(), 'utf8'), astra = fs.readFileSync(bundledScript(), 'utf8');
  const dns = fs.readFileSync(bundledDirectFile('direct_dns.py'), 'utf8'), net = fs.readFileSync(bundledDirectFile('direct_net.py'), 'utf8');
  if (ids.some(id => id !== 'antigravity')) {
    plan.set(h.runtimeConfig, config); plan.set(h.runtimeServer, server); plan.set(h.runtimeAstra, astra); plan.set(h.runtimeDirectDns, dns); plan.set(h.runtimeDirectNet, net);
  }
  for (const id of ids) {
    const p = paths(id);
    for (const file of p.mcp) plan.set(file, renderMcp(id, managedText(file), entry(id, file, exe, direct)));
    if (p.rules) {
      const src = managedText(p.rules);
      if (c.writeRules || src !== null) plan.set(p.rules, editHarnessBlock(src ?? '', c.writeRules ? renderHarnessRules(display, id, profiles) : null));
    }
    if (id === 'antigravity') {
      const manifest = parseJson(managedText(h.pluginManifest));
      plan.set(h.pluginManifest, jsonText({ ...manifest, name: harnessServerName, version: HARNESS_VERSION, displayName: 'Multi-Agent Harness (Preview / 预览版)',
        author: manifest.author ?? 'Phuket Switch', description: 'Coordinate scoped workspace agents with the phuket-harness MCP server.',
        mcpConfig: './mcp_config.json', rules: c.writeRules ? ['./rules/AGENTS.md'] : [], skills: ['./skills'] }));
      plan.set(h.pluginSkill, renderHarnessSkill(display, profiles)); plan.set(h.pluginConfig, config); plan.set(h.pluginServer, server); plan.set(h.pluginAstra, astra);
      plan.set(h.pluginDirectDns, dns); plan.set(h.pluginDirectNet, net);
    }
  }
  return plan;
}
export function harnessUninstallPlan(ids: Id[], removeRules: boolean): Plan {
  const plan: Plan = new Map(), h = harnessPaths();
  for (const id of ids) {
    const p = paths(id);
    for (const file of p.all) { const src = managedText(file); if (src !== null) plan.set(file, renderMcp(id, src, null)); }
    if (removeRules && p.rules) {
      const src = managedText(p.rules);
      if (src && harnessBlock(src)) {
        const rest = editHarnessBlock(src, null);
        plan.set(p.rules, (id === 'cline' || id === 'antigravity') && !rest.trim() ? null : rest);
      }
    }
    if (id === 'antigravity') {
      for (const file of [h.pluginManifest, h.pluginSkill, h.pluginConfig, h.pluginServer, h.pluginAstra, h.pluginDirectDns, h.pluginDirectNet]) plan.set(file, null);
    }
  }
  if (ids.some(id => id !== 'antigravity') && !subagentHarnessIds.some(id => id !== 'antigravity' && !ids.includes(id) && paths(id).all.some(file => {
    try { return installed(id, managedText(file)).length > 0; } catch { return true; }
  }))) for (const file of [h.runtimeConfig, h.runtimeServer, h.runtimeAstra, h.runtimeDirectDns, h.runtimeDirectNet]) plan.set(file, null);
  return plan;
}
