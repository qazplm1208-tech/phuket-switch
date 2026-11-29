import fs from 'node:fs';
import path from 'node:path';
import { SUBAGENT_VERSION } from '../shared/constants.js';
import type { DirectBypassConfig, DirectDownloadConfig } from '../shared/types.js';
import { bundledDirectFile } from './directFiles.js';
import { subagentHarnessIds, subagentProtocols, type SubagentConfig, type SubagentHarnessId as Id, type SubagentHarnessState } from '../shared/types.js';
import { parseSubagentBase } from '../shared/subagentEndpoint.js';
import { conflict, getUserHome, isRecord, own } from './common.js';
import { directDownloadPaths, jsonText, managedText, parseJson, subagentPaths, type Plan } from './configFiles.js';
import { dshPatch, dumpDshYaml, isDshMap } from './dshYaml.js';
import { parseToml, replaceTomlSubtree } from './surgicalToml.js';
import { editSubagentBlock, subagentBlock } from './subagentRules.js';
import { renderSubagentRules as ruleText, renderSubagentSkill, withoutLegacyNativeRules } from './subagentTemplates.js';

import type { StoredSubagentConfig as StoredConfig } from './db.js';
import { configKeys, publicConfig, publicStrings, scrub } from './subagentRedaction.js';
export const serverName = 'gpt-astra-subagent';
const names: Record<Id, string> = { antigravity: 'Antigravity', 'claude-code': 'Claude', codex: 'Codex', 'gemini-cli': 'Gemini CLI', 'deepseek-harness': 'DeepSeek Harness', cursor: 'Cursor', windsurf: 'Windsurf', opencode: 'OpenCode', cline: 'Cline' };
const dirExists = (p: string) => fs.lstatSync(p, { throwIfNoEntry: false })?.isDirectory() === true;
export const useUserEnv = (c: SubagentConfig) => c.keyStorage === 'user-env' && process.platform === 'win32';
function paths(id: Id) {
  const f = subagentPaths();
  if (id === 'claude-code') {
    const hasCli = fs.existsSync(f.claudeMcp) || dirExists(path.dirname(f.claudeRules));
    const hasDesktopStd = fs.existsSync(f.desktopMcp) || dirExists(path.dirname(f.desktopMcp));
    const hasDesktop3p = fs.existsSync(f.desktop3pMcp) || dirExists(path.dirname(f.desktop3pMcp));
    const mcp = [...(hasCli ? [f.claudeMcp] : []), ...(hasDesktopStd ? [f.desktopMcp] : []), ...(hasDesktop3p ? [f.desktop3pMcp] : [])];
    return { mcp: mcp.length ? mcp : [f.claudeMcp], rules: hasCli || (!hasDesktopStd && !hasDesktop3p) ? f.claudeRules : null,
      root: path.dirname(!hasCli && mcp.length ? mcp[0] : f.claudeRules) };
  }
  const files: Record<Exclude<Id, 'claude-code'>, [string[], string | null, string]> = {
    antigravity: [[f.pluginMcp], f.pluginRules, path.join(getUserHome(), '.gemini', 'config')],
    'deepseek-harness': [[f.dshMcp], f.dshRules, path.dirname(f.dshMcp)], codex: [[f.codexMcp], f.codexRules, path.dirname(f.codexMcp)],
    'gemini-cli': [[f.geminiMcp], f.geminiRules, path.dirname(f.geminiMcp)],
    cursor: [[f.cursorMcp], null, path.dirname(f.cursorMcp)],
    windsurf: [[f.windsurfMcp], f.windsurfRules, path.dirname(f.windsurfMcp)], opencode: [[f.opencodeMcp], f.opencodeRules, path.dirname(f.opencodeMcp)],
    cline: [[f.clineMcp], f.clineRules, path.join(getUserHome(), '.cline')],
  };
  const [mcp, rules, root] = files[id];
  if (id === 'cline' && dirExists(path.dirname(f.clineVsMcp))) mcp.splice(0, 1, f.clineVsMcp);
  return { mcp, rules, root };
}
const profilePath = (id: Id, f: ReturnType<typeof subagentPaths>) => id === 'antigravity' ? f.pluginProfiles : f.runtimeProfiles;
export function renderProfilesFile(c: StoredConfig, masked = false, keys = configKeys(c)) {
  // Default authentication stays in its original key store. Disabled credentials stay in SQLite.
  const defaults = publicStrings({ name: c.groupName || c.keyName || '默认分组', group_name: c.groupName, models: [c.model], notes: '' }, keys);
  const profiles = c.profiles.filter(p => p.enabled).map(p => {
    const fields = { id: p.id, name: scrub(p.name, keys), group_name: scrub(p.groupName, keys), enabled: p.enabled, protocol: p.protocol,
      base_url: p.baseUrl, model: p.model, models: p.models, reasoning_effort: p.reasoningEffort, max_context_tokens: p.maxContextTokens, notes: scrub(p.notes ?? '', keys) };
    return { ...(masked ? publicStrings(fields, keys) : fields), api_key: masked ? '[REDACTED]' : p.apiKey };
  });
  return jsonText({ version: 1, default: defaults, profiles });
}
function entry(id: Id, c: StoredConfig, command: string, direct: DirectBypassConfig, download: DirectDownloadConfig, file: string, masked = false) {
  const f = subagentPaths(), args = ['-u', id === 'antigravity' ? f.pluginServer : f.runtime];
  const env = { PYTHONUTF8: '1', PYTHONIOENCODING: 'utf-8', PYTHONUNBUFFERED: '1',
    ASTRA_PROFILES_FILE: profilePath(id, f), ASTRA_BASE_URL: c.baseUrl, ASTRA_MODEL: c.model, ASTRA_PROTOCOL: c.protocol, ASTRA_DEFAULT_REASONING_EFFORT: c.reasoningEffort, ASTRA_REASONING_EFFORT: c.reasoningEffort,
    ASTRA_DEFAULT_MODE: c.defaultMode, ASTRA_ALLOW_MODEL_OVERRIDE: c.allowModelOverride ? '1' : '0', ASTRA_MAX_CONTEXT_TOKENS: String(c.maxContextTokens),
    ASTRA_ALLOW_MODEL_COMPACTION: c.enableChunkCompaction ? '1' : '0',
    ASTRA_COMPACT_TRIGGER_TOKENS: String(Math.max(5584, Math.min(c.maxContextTokens, Math.round(c.maxContextTokens * c.compactTriggerPct / 100)))),
    ASTRA_COMPACT_KEEP_RECENT_GROUPS: String(c.compactKeepRecentGroups),
    ...(download.enabled ? { ASTRA_DIRECT_DOWNLOAD_SCRIPT: directDownloadPaths().script } : {}),
    ...(direct.enabled && direct.applyToSubagent ? { ASTRA_DIRECT_BYPASS: direct.mode,
      ...(direct.interfaceName ? { ASTRA_DIRECT_INTERFACE: direct.interfaceName } : {}),
      ...(direct.dnsServers.length ? { ASTRA_DIRECT_DNS: direct.dnsServers.join(',') } : {}) } : {}),
    ASTRA_KEY_STORAGE: useUserEnv(c) ? 'user-env' : 'mcp-env',
    ...(process.env.PHUKET_SWITCH_USER_HOME !== undefined ? { PHUKET_SWITCH_USER_HOME: getUserHome() } : {}),
    ...(!useUserEnv(c) && c.apiKey ? { ASTRA_API_KEY: masked ? '[REDACTED]' : c.apiKey } : {}) };
  if (id === 'opencode') return { type: 'local', command: [command, ...args], environment: env, enabled: true };
  return { command, args, env, ...(id === 'claude-code' && file === f.claudeMcp ? { type: 'stdio' } : id === 'codex' ? { enabled: true, startup_timeout_sec: 30, tool_timeout_sec: 300 } :
    id === 'gemini-cli' ? { timeout: 300000 } : id === 'cline' ? { disabled: false, autoApprove: [] } : {}) };
}
function configNode(id: Id, src: string | null) {
  const doc = id === 'codex' ? parseToml(src ?? '') : parseJson(src), key = id === 'codex' ? 'mcp_servers' : id === 'opencode' ? 'mcp' : 'mcpServers';
  if (doc[key] !== undefined && !isRecord(doc[key])) throw conflict('MCP servers must be a table.');
  return { doc, key, servers: own(doc[key]) };
}
const isOurPlugin = (value: unknown): value is Record<string, unknown> => isDshMap(value) && value.id === serverName;
function dshInserts(item: unknown): unknown[] {
  return isDshMap(item) && Array.isArray(item.insert) ? item.insert : [];
}
function installedEntries(id: Id, src: string | null) {
  if (id === 'deepseek-harness') return dshPatch(src).flatMap(dshInserts).filter(isOurPlugin).map(item => own(item.config));
  return [configNode(id, src).servers[serverName]].filter(isRecord);
}
function renderDshMcp(src: string | null, value: ReturnType<typeof entry> | null) {
  const patch = dshPatch(src);
  const plugin = value && { id: serverName, name: '@deepseek-ai/dsh-mcp-client',
    config: { serverName, transport: 'stdio', toolCallTimeoutMs: 300000, ...value } };
  let found = false;
  const next = patch.flatMap(item => {
    const items = dshInserts(item);
    if (!isDshMap(item) || !items.some(isOurPlugin)) return [item];
    const insert = items.flatMap(child => {
      if (!isOurPlugin(child)) return [child];
      const replacement = plugin && !found ? [plugin] : []; found = true; return replacement;
    });
    return insert.length || Object.keys(item).length > 1 ? [{ ...item, insert }] : [];
  });
  if (!found) {
    if (!plugin) return src;
    // Join a plain insertion when available, but never inherit a foreign selector or anchor.
    const index = next.findIndex(item => isDshMap(item) && Object.keys(item).length === 1 && Array.isArray(item.insert));
    if (index < 0) next.push({ insert: [plugin] });
    else next[index] = { insert: [...dshInserts(next[index]), plugin] };
  }
  return next.length ? dumpDshYaml(next) : null;
}
function renderMcp(id: Id, src: string | null, value: ReturnType<typeof entry> | null) {
  if (id === 'deepseek-harness') return renderDshMcp(src, value);
  const { doc, key, servers } = configNode(id, src);
  if (!value && !Object.hasOwn(servers, serverName)) return src;
  if (id === 'codex') return replaceTomlSubtree(src ?? '', [key, serverName], value);
  const next = { ...servers };
  if (value) next[serverName] = value; else delete next[serverName];
  if (id === 'antigravity' && !value && !Object.keys(next).length && Object.keys(doc).length === 1) return null;
  return jsonText({ ...doc, [key]: next });
}
export function harnessStates(c: StoredConfig, exe: string, direct: DirectBypassConfig, download: DirectDownloadConfig, display = publicConfig(c, configKeys(c))): SubagentHarnessState[] {
  const counts = new Map<string, number>(), f = subagentPaths();
  const profileCount = (file: string) => {
    if (!counts.has(file)) {
      const { profiles } = parseJson(managedText(file));
      counts.set(file, Array.isArray(profiles) ? profiles.filter(p => isRecord(p) && p.enabled === true).length : 0);
    }
    return counts.get(file)!;
  };
  return subagentHarnessIds.map(id => {
    const p = paths(id), value = entry(id, c, exe, direct, download, p.mcp[0], true), notes: string[] = [];
    const rulesSnippet = (id === 'cursor' ? '---\ndescription: Phuket subagent\nalwaysApply: true\n---\n' : '') + ruleText(display, id);
    const state: SubagentHarnessState = { id, name: names[id], detected: dirExists(p.root), installed: false, rulesInstalled: false, supportsRules: !!p.rules,
      installedModel: null, installedProtocol: null, installedProfileCount: 0, mcpPath: p.mcp[0], rulesPath: p.rules, snippet: renderMcp(id, null, value)!, rulesSnippet, notes };
    if (!p.rules) notes.push(id === 'cursor' ? 'Paste the rule in .cursor/rules/phuket-subagent.mdc.' : 'Paste the rule manually into your project instructions.');
    if (p.mcp.length > 1) notes.push('Also manages: ' + p.mcp.slice(1).join(', '));
    try {
      for (const file of p.mcp) {
        const src = managedText(file); state.detected ||= src !== null || (id !== 'claude-code' && dirExists(path.dirname(file)));
        for (const server of installedEntries(id, src)) {
          state.installed = true;
          const env = own(server.env ?? server.environment);
          state.installedModel = typeof env.ASTRA_MODEL === 'string' ? env.ASTRA_MODEL : null;
          state.installedProtocol = subagentProtocols.includes(env.ASTRA_PROTOCOL) ? env.ASTRA_PROTOCOL : null;
          // Only open this harness's managed catalog, never a path supplied by a foreign MCP entry.
          const catalog = profilePath(id, f);
          if (env.ASTRA_PROFILES_FILE === catalog) {
            try { state.installedProfileCount = profileCount(catalog); }
            catch { notes.push('The installed profile catalog could not be read.'); }
          }
        }
      }
      if (p.rules) state.rulesInstalled = !!subagentBlock(managedText(p.rules) ?? '');
    } catch { notes.push('Configuration is invalid or is not a regular managed path.'); }
    return state;
  });
}
function allMcpFiles(id: Id) {
  const f = subagentPaths();
  return id === 'claude-code' ? [f.claudeMcp, f.desktopMcp, f.desktop3pMcp] : id === 'cline' ? [f.clineMcp, f.clineVsMcp] : paths(id).mcp;
}
function* mcpLocations() {
  for (const id of subagentHarnessIds) for (const file of allMcpFiles(id)) yield { id, file };
}
export const planTouchesMcp = (plan: Plan) => [...mcpLocations()].some(({ file }) => plan.has(file));
// A user-key write affects untouched entries too; a file-only restore changes just the entries in the plan.
export function checkUserKeyDestinations(baseUrl: string | null, plan: Plan, includeUntouched = true) {
  const origin = baseUrl && parseSubagentBase(baseUrl)?.origin;
  for (const { id, file } of mcpLocations()) {
    if (!includeUntouched && !plan.has(file)) continue;
    const src = plan.has(file) ? plan.get(file)?.toString() : managedText(file);
    if (src == null) continue;
    for (const server of installedEntries(id, src)) {
      const env = own(id === 'opencode' ? server.environment : server.env);
      if (!(typeof env.ASTRA_API_KEY === 'string' && env.ASTRA_API_KEY) && (!origin || typeof env.ASTRA_BASE_URL !== 'string' || parseSubagentBase(env.ASTRA_BASE_URL)?.origin !== origin)) {
        throw conflict('Another harness uses the Windows user key at a different or unknown origin. Update it too, or select MCP key storage.');
      }
    }
  }
}
export function installPlan(ids: Id[], c: StoredConfig, exe: string, script: string, direct: DirectBypassConfig, download: DirectDownloadConfig, keys = configKeys(c)): Plan {
  const f = subagentPaths(), plan: Plan = new Map(), display = publicConfig(c, keys), catalog = renderProfilesFile(c, false, keys);
  const helpers = (dns: string, net: string) => {
    if (direct.enabled && direct.applyToSubagent) {
      plan.set(dns, fs.readFileSync(bundledDirectFile('direct_dns.py'), 'utf8'));
      plan.set(net, fs.readFileSync(bundledDirectFile('direct_net.py'), 'utf8'));
    }
  };
  if (ids.some(id => id !== 'antigravity')) { plan.set(f.runtimeProfiles, catalog); plan.set(f.runtime, script); helpers(f.runtimeDirectDns, f.runtimeDirectNet); }
  for (const id of ids) {
    const p = paths(id), block = ruleText(display, id);
    for (const file of p.mcp) plan.set(file, renderMcp(id, managedText(file), entry(id, c, exe, direct, download, file)));
    if (p.rules) {
      const before = managedText(p.rules);
      const src = id === 'antigravity' ? withoutLegacyNativeRules(before ?? '') : before ?? '';
      if (c.writeRules || before !== null) plan.set(p.rules, editSubagentBlock(src, c.writeRules ? block : null));
    }
    if (id === 'antigravity') {
      const manifest = parseJson(managedText(f.pluginManifest));
      if (manifest.mcpServers === './mcp_config.json') delete manifest.mcpServers; // Stage 1 used the wrong manifest key.
      plan.set(f.pluginManifest, jsonText({ ...manifest, name: serverName, version: SUBAGENT_VERSION, displayName: `${c.model} Subagent`,
        description: `Plan and review with Antigravity; delegate workspace tasks to ${c.model} via ${c.protocol}.`,
        author: manifest.author ?? 'Phuket Switch', keywords: ['subagent', 'mcp', 'coding', c.protocol],
        mcpConfig: './mcp_config.json', rules: c.writeRules ? ['./rules/AGENTS.md'] : [], skills: ['./skills'],
        suggestedPrompts: [`规划当前项目的改造方案，并交由 ${c.model} 子代理完成实现与测试`, `并行派出多个 ${c.model} 子代理分别修改不同模块并汇总验收`, `让 ${c.model} 在只读模式下审查当前代码变更并给出修复建议`],
      }));
      plan.set(f.pluginProfiles, catalog); plan.set(f.pluginServer, script); helpers(f.pluginDirectDns, f.pluginDirectNet);
      plan.set(f.pluginSkill, renderSubagentSkill(display));
    }
  }
  return plan;
}
export function uninstallPlan(ids: Id[], removeRules: boolean, c: StoredConfig): Plan {
  const plan: Plan = new Map(), f = subagentPaths();
  for (const id of ids) {
    const p = paths(id);
    for (const file of allMcpFiles(id)) {
      const src = managedText(file);
      if (src !== null) plan.set(file, renderMcp(id, src, null));
    }
    if (removeRules && p.rules) {
      const src = managedText(p.rules);
      if (src !== null && subagentBlock(src)) {
        const rest = editSubagentBlock(src, null);
        plan.set(p.rules, (id === 'cline' || id === 'antigravity') && !rest.trim() ? null : rest);
      }
    }
    if (id === 'antigravity') {
      for (const file of [f.pluginProfiles, f.pluginServer, f.pluginDirectDns, f.pluginDirectNet, f.pluginSkill, f.pluginManifest]) plan.set(file, null);
    }
  }
  // Unselected harnesses (including a second Cline installation) may still use this script.
  const stillUsed = subagentHarnessIds.some(id => id !== 'antigravity' && !ids.includes(id) &&
    allMcpFiles(id).some(file => {
      try { return installedEntries(id, managedText(file)).length > 0; } catch { return true; }
    }));
  if (!stillUsed) plan.set(f.runtimeProfiles, null);
  if (!stillUsed && ids.some(id => id !== 'antigravity') && Object.values(c.targets).some(Boolean)) {
    for (const file of [f.runtime, f.runtimeDirectDns, f.runtimeDirectNet]) plan.set(file, null);
  }
  return plan;
}
