import fs from 'node:fs';
import { createHash } from 'node:crypto';
import { allowedGroupModels, canCreateGroupKey, defaultBaseUrlForApp, MAX_SUBAGENT_CONTEXT_TOKENS, MIN_SUBAGENT_CONTEXT_TOKENS, MODEL_SLUG, PHUKET_BASE_URL, pickRecommendedModel, providerModelNames } from '../shared/constants.js';
import type { ApplySubagentRequest, ApplySubagentResult, PhuketGroup, RemoveSubagentRequest, SubagentDiffPreview, SubagentStatus, SubagentTestRequest, SubagentTestResult } from '../shared/types.js';
import { parseSubagentBase, subagentApiRoot } from '../shared/subagentEndpoint.js';
import { ApiError, bad, elapsed, isRecord, missing, now, secretField } from './common.js';
import { commitFiles, jsonText, managedText, parseJson, subagentPaths, type Plan } from './configFiles.js';
import { maskApiKey, type StoredSubagentConfig as StoredConfig, type StoredSubagentProfile as StoredProfile, type SwitchDb } from './db.js';
import type { PhuketClient } from './phuketClient.js';
import { readAstraUserEnvKey } from './subagentEnvironment.js';
import { checkUserKeyDestinations, harnessStates, installPlan, uninstallPlan, useUserEnv } from './subagentHarnesses.js';
import { bundledScript, detectPython, handshake } from './subagentPython.js';
import { redactDshYaml } from './dshYaml.js';
import { redactToml } from './surgicalToml.js';
import { adaptiveFetch, readBodyBytes } from './upstreamTransport.js';
import { configKeys, publicConfig, publicStrings, scrub, secrets } from './subagentRedaction.js';

export type { StoredConfig, StoredProfile };
const mask = '[REDACTED]';
function safeJson(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(safeJson);
  if (!isRecord(value)) return value;
  const publicField = (k: string, v: unknown) => ['ASTRA_KEY_STORAGE', 'keywords'].includes(k) || (['ASTRA_MAX_CONTEXT_TOKENS', 'ASTRA_COMPACT_TRIGGER_TOKENS'].includes(k) && typeof v === 'string' && /^\d{1,7}$/.test(v)) || (k === 'max_context_tokens' && typeof v === 'number' && Number.isSafeInteger(v));
  return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, (secretField(k) && !publicField(k, v)) || /headers/i.test(k) ? mask : safeJson(v)]));
}
function safeFile(file: string, text: string | null, keys: string[]) {
  if (text === null) return null;
  if (file.endsWith('.py')) return `# Python script; ${Buffer.byteLength(text)} bytes; SHA-256 ${createHash('sha256').update(text).digest('hex')}`;
  const sanitized = /\.ya?ml$/i.test(file) ? redactDshYaml(text, 'patch') : file.endsWith('.toml') ? redactToml(text) : file.endsWith('.json') ? jsonText(publicStrings(safeJson(parseJson(text)), keys)) : text;
  return scrub(sanitized, keys);
}
export function getSubagentStatus(db: SwitchDb): SubagentStatus {
  const c = db.state('subagent'), python = detectPython(c.pythonPath), userKey = readAstraUserEnvKey();
  const keys = secrets(db, userKey ?? ''), config = publicConfig(c, keys);
  const harnesses = harnessStates(c, python.executable ?? 'python', db.state('directBypass'), db.state('directDownload'), config);
  return { config, ...publicStrings({ python, userEnvHasKey: !!userKey, runtimeScriptPath: subagentPaths().runtime, harnesses, updatedAt: now() }, keys) };
}
function sameOrigin(base: string, credentialBase: string) {
  const origin = parseSubagentBase(base)?.origin;
  if (!origin || origin !== parseSubagentBase(credentialBase)?.origin) throw bad('Supply a new manual key when changing the provider origin.');
}
const resetSource = { keyId: null, keyName: '', providerId: null, groupId: null, groupName: '' };
const clampContext = (n: number) => Math.max(MIN_SUBAGENT_CONTEXT_TOKENS, Math.min(MAX_SUBAGENT_CONTEXT_TOKENS, n));
const validKey = (s: string) => /^[\x21-\x7e]{1,16384}$/.test(s);
type Connection = StoredConfig | StoredProfile;
type Selection = Omit<ApplySubagentRequest, 'profiles' | 'targets'>;
type Resolution = { db: SwitchDb; phuket: PhuketClient; groups?: PhuketGroup[]; keys: string[]; userKey: string | null; pending: (() => Promise<void>)[] | null };
async function groupCredential(r: Resolution, req: Selection, c: Connection) {
  const { db, phuket, pending } = r, s = db.state('phuketSession');
  if (!s) throw new ApiError(401, 'LOGIN_REQUIRED', 'Sign in to select a Phuket group key.');
  if (req.baseUrl) sameOrigin(req.baseUrl, PHUKET_BASE_URL);
  const keyById = async (id: number) => {
    const k = await phuket.getRawKeyById(s.token, id);
    r.keys.push(k.key);
    if (k.item.status !== 'active' || (req.groupId !== undefined && req.groupId !== k.item.group_id)) throw bad('The key is not active in the selected group.');
    return k;
  };
  let found = req.phuketKeyId !== undefined ? await keyById(req.phuketKeyId) : null;
  const id = req.groupId ?? found?.item.group_id;
  const group = (r.groups ??= await phuket.getMergedGroups(s.token)).find(g => g.id === id);
  if (!group?.protocol || !group.supportedAppTypes.length) throw bad('Choose an inference group.');
  const models = allowedGroupModels(group);
  c.protocol = req.protocol ?? group.protocol;
  c.model = req.model ?? pickRecommendedModel(models, group.protocol) ?? c.model;
  c.baseUrl = req.baseUrl ?? defaultBaseUrlForApp(group.supportedAppTypes[0], group);
  sameOrigin(c.baseUrl, PHUKET_BASE_URL);
  if (!found && pending && !req.autoCreatePhuketKey) {
    for (let page = 1; page <= 10000; page++) {
      const batch = await phuket.listKeys(s.token, page, 100);
      for (const k of batch.items.filter(k => k.status === 'active' && k.group_id === id)) {
        try { found = await keyById(k.id); break; }
        catch (e) { if (!(e instanceof ApiError) || ![404, 409].includes(e.status)) throw e; }
      }
      if (found || batch.items.length < 100 || page * 100 >= batch.total) break;
    }
  }
  Object.assign(c, resetSource, { groupId: group.id, groupName: group.name, keyId: found?.item.id ?? null, keyName: found?.item.name ?? '', keySource: 'phuket-group', apiKey: found?.key ?? mask });
  if (!found && pending) {
    if (!canCreateGroupKey(group, s.account.allowed_groups)) throw bad('The account cannot create a key for this group.');
    pending.push(async () => {
      const name = 'id' in c ? `phuket-switch-subagent-${c.id}` : 'phuket-switch-subagent';
      const k = await phuket.createKey(s.token, { name, group_id: group.id });
      r.keys.push(k.key);
      if (!validKey(k.key) || k.item.group_id !== group.id || k.item.status !== 'active') throw bad('The new group key is not usable.');
      Object.assign(c, { keyId: k.item.id, keyName: k.item.name, apiKey: k.key, maskedKey: maskApiKey(k.key) });
    });
  }
  return models;
}
async function resolveConnection(r: Resolution, req: Selection, c: Connection, prev?: Connection) {
  let models: string[] = [];
  if (req.providerId) {
    const p = r.db.provider(req.providerId);
    c.baseUrl = req.baseUrl ?? p.baseUrl; sameOrigin(c.baseUrl, p.baseUrl);
    Object.assign(c, resetSource, { providerId: p.id, keySource: 'provider', keyName: p.name, apiKey: p.apiKey, groupId: p.phuketGroupId ?? null, groupName: p.phuketGroupName ?? '',
      model: req.model ?? p.model ?? c.model, protocol: req.protocol ?? p.protocol });
    models = providerModelNames(p);
  } else if (req.apiKey !== undefined) Object.assign(c, resetSource, { keySource: 'manual', apiKey: req.apiKey });
  else if (req.phuketKeyId || req.groupId || req.autoCreatePhuketKey) models = await groupCredential(r, req, c);
  else if (req.keepExistingKey !== false && prev?.apiKey) {
    sameOrigin(c.baseUrl, prev.baseUrl);
    const { keyId, keyName, providerId, groupId, groupName, keySource, apiKey } = prev;
    Object.assign(c, { keyId, keyName, providerId, groupId, groupName, keySource, apiKey });
    if ('models' in prev) models = prev.models;
  } else if ('keyStorage' in c && c.keyStorage === 'user-env' && r.userKey && prev) {
    sameOrigin(c.baseUrl, prev.baseUrl);
    Object.assign(c, resetSource, { keySource: 'user-env', apiKey: useUserEnv(c) ? '' : r.userKey });
  } else if (!r.pending) Object.assign(c, resetSource, { keySource: 'manual', apiKey: mask });
  else throw bad('Choose a provider or supply an API key for each subagent connection.');
  if (!parseSubagentBase(c.baseUrl) || (!validKey(c.apiKey) && !(c.keySource === 'user-env' && !c.apiKey))) throw bad('Invalid subagent connection settings.');
  c.maskedKey = maskApiKey(c.apiKey);
  return models;
}
async function resolveConfig(r: Resolution, req: ApplySubagentRequest) {
  const old = r.db.state('subagent');
  const { targets, profiles, providerId, groupId, apiKey, phuketKeyId, autoCreatePhuketKey, keepExistingKey, ...options } = req;
  const c: StoredConfig = { ...old, ...options, targets: { ...old.targets }, profiles: old.profiles ?? [] };
  if (req.pythonPath === '') delete c.pythonPath;
  c.maxContextTokens = clampContext(c.maxContextTokens);
  await resolveConnection(r, req, c, old);
  if (profiles !== undefined) {
    c.profiles = [];
    for (const input of profiles) {
      const { id, name, protocol, baseUrl, model, notes } = input, prev = old.profiles.find(p => p.id.toLowerCase() === id.toLowerCase());
      const p: StoredProfile = { ...resetSource, id, name, enabled: input.enabled ?? true, protocol, baseUrl, model, models: [], keySource: 'manual', apiKey: '', maskedKey: '',
        reasoningEffort: input.reasoningEffort ?? c.reasoningEffort, maxContextTokens: clampContext(input.maxContextTokens ?? c.maxContextTokens), ...(notes !== undefined ? { notes } : {}) };
      const models = await resolveConnection(r, input, p, prev);
      p.models = [...new Set([p.model, ...(input.models ?? models).filter(m => MODEL_SLUG.test(m))])];
      c.profiles.push(p);
    }
  }
  for (const id of targets) c.targets[id] = true;
  return c;
}
function planFor(db: SwitchDb, req: ApplySubagentRequest, c: StoredConfig, preview: boolean, keys: string[]) {
  const python = detectPython(c.pythonPath);
  if (!preview && !python.meetsMinimum) throw bad(python.error!);
  const plan = installPlan(req.targets, c, python.executable ?? 'python', fs.readFileSync(bundledScript(), 'utf8'), db.state('directBypass'), db.state('directDownload'), keys);
  if (useUserEnv(c)) checkUserKeyDestinations(c.baseUrl, plan, !!c.apiKey);
  return plan;
}
async function prepare(db: SwitchDb, phuket: PhuketClient, req: ApplySubagentRequest, preview: boolean) {
  const userKey = readAstraUserEnvKey(), keys = secrets(db, [userKey ?? '', req.apiKey ?? '', ...(req.profiles ?? []).map(p => p.apiKey ?? '')]);
  const r: Resolution = { db, phuket, userKey, keys, pending: preview ? null : [] };
  try {
    const c = await resolveConfig(r, req);
    const displaySafePlan = () => {
      const all = secrets(db, [...keys, ...configKeys(c)]);
      // Do not retain credentials quoted in display text: after a rotation a later GET no longer knows the old key.
      c.keyName = scrub(c.keyName, all); c.groupName = scrub(c.groupName, all);
      if (c.customInstructions) c.customInstructions = scrub(c.customInstructions, all);
      if (req.profiles !== undefined) for (const p of c.profiles) {
        p.name = scrub(p.name, all).slice(0, 80); p.keyName = scrub(p.keyName, all); p.groupName = scrub(p.groupName, all);
        if (p.notes) p.notes = scrub(p.notes, all).slice(0, 200);
      }
      return { c, plan: planFor(db, req, c, preview, all), keys: all };
    };
    const prepared = displaySafePlan();
    if (r.pending?.length) {
      // Validate every destination (including output-only files) and the interpreter before minting even the first key.
      const f = subagentPaths();
      for (const file of prepared.plan.keys()) {
        const before = managedText(file);
        if (file === f.pluginProfiles || file === f.runtimeProfiles) parseJson(before);
      }
      for (const create of r.pending) await create();
      return displaySafePlan();
    }
    return prepared;
  } catch (e) {
    if (e instanceof ApiError) { const all = secrets(db, keys); throw new ApiError(e.status, scrub(e.code, all), scrub(e.message, all)); }
    throw e;
  }
}
export async function previewSubagent(db: SwitchDb, phuket: PhuketClient, req: ApplySubagentRequest): Promise<SubagentDiffPreview> {
  const { c, plan, keys } = await prepare(db, phuket, req, true);
  const warnings = useUserEnv(c) ? ['The default ASTRA_API_KEY is not written to MCP files. Restart the harness after changing Windows user environment variables.'] : ['Selected MCP configurations will contain the default API key.'];
  if (c.profiles.some(p => p.enabled)) warnings.push('Enabled extra profiles store their API keys in profiles.json (mode 0o600), including in user-env mode.');
  if (!detectPython(c.pythonPath).meetsMinimum) warnings.push('Python 3.10 or later is required to apply.');
  return { files: [...plan].map(([file, after]) => ({ path: file, before: safeFile(file, managedText(file), keys), after: safeFile(file, after?.toString() ?? null, keys) })), warnings };
}
function commit(db: SwitchDb, c: StoredConfig, plan: Plan, reason: string, writeKey = false): ApplySubagentResult {
  const old = db.state('subagent');
  if (JSON.stringify(c) !== JSON.stringify(old) || [...plan].some(([file, after]) => managedText(file) !== after)) c.updatedAt = now();
  plan.subagent = { config: c, ...(writeKey && useUserEnv(c) && c.apiKey ? { userKey: c.apiKey } : {}) };
  const system = commitFiles(db, 'codex', reason, plan);
  return { system, status: getSubagentStatus(db) };
}
export async function applySubagent(db: SwitchDb, phuket: PhuketClient, req: ApplySubagentRequest): Promise<ApplySubagentResult> {
  const { c, plan } = await prepare(db, phuket, req, false);
  return commit(db, c, plan, 'Apply subagent', true);
}
export function removeSubagent(db: SwitchDb, req: RemoveSubagentRequest): ApplySubagentResult {
  const c = db.state('subagent'), plan = uninstallPlan(req.targets, req.removeRules !== false, c);
  for (const id of req.targets) c.targets[id] = false;
  return commit(db, c, plan, 'Remove subagent');
}
export async function testSubagent(db: SwitchDb, req: SubagentTestRequest, send: typeof fetch = fetch): Promise<SubagentTestResult> {
  const start = performance.now(), c = db.state('subagent');
  const profile = req.profileId ? c.profiles.find(p => p.id.toLowerCase() === req.profileId!.toLowerCase()) : null;
  if (req.profileId && !profile) throw missing('Subagent profile');
  const selected = profile ?? (req.providerId ? db.provider(req.providerId) : c);
  const model = profile?.model ?? req.model ?? selected.model ?? c.model, protocol = profile?.protocol ?? req.protocol ?? selected.protocol;
  const python = detectPython(req.pythonPath ?? c.pythonPath), base = profile?.baseUrl ?? req.baseUrl ?? selected.baseUrl;
  const parsedBase = parseSubagentBase(base);
  if (!parsedBase) throw bad('Invalid subagent API base URL.');
  const result: SubagentTestResult = { ok: false, latencyMs: 0, pythonExecutable: python.executable, pythonVersion: python.version, serverVersion: null, toolsCount: 0, tools: [], effectiveModel: model, effectiveProtocol: protocol, testedAt: now() };
  if (!python.meetsMinimum || !python.executable) result.error = python.error;
  else try {
    const handshakeStart = performance.now();
    const { tools, version } = await handshake(python.executable, model, protocol);
    Object.assign(result, { tools, toolsCount: tools.length, serverVersion: version, handshakeLatencyMs: elapsed(handshakeStart), ok: true });
  } catch { result.error = 'The bundled Python server did not complete its MCP handshake.'; }
  if (req.testUpstream) {
    const key = profile?.apiKey ?? req.apiKey ?? (selected.apiKey || (selected === c && c.keyStorage === 'user-env' ? readAstraUserEnvKey() : null));
    result.upstreamOk = null;
    if (key) {
      if (!req.apiKey) sameOrigin(base, selected.baseUrl);
      const modelsUrl = subagentApiRoot(parsedBase, protocol) + '/models';
      const headers = new Headers(protocol === 'gemini-native' ? { 'x-goog-api-key': key } : protocol === 'anthropic-messages' ? { 'x-api-key': key, 'anthropic-version': '2023-06-01' } : { authorization: `Bearer ${key}` });
      try {
        const response = await adaptiveFetch(modelsUrl, { method: 'GET', headers, redirect: 'error', signal: AbortSignal.timeout(10000) }, send);
        if (!response.ok) { await response.body?.cancel(); result.upstreamError = `Models request returned HTTP ${response.status}.`; result.upstreamOk = false; }
        else {
          const data = JSON.parse((await readBodyBytes(response, 1024 * 1024)).toString());
          result.upstreamOk = Array.isArray(data?.data ?? data?.models ?? data);
          if (!result.upstreamOk) result.upstreamError = 'The server did not return a model list.';
        }
      } catch { result.upstreamOk = false; result.upstreamError = 'The models endpoint could not be verified.'; }
      result.ok &&= result.upstreamOk;
    }
  }
  result.latencyMs = elapsed(start); return publicStrings(result, secrets(db, req.apiKey ?? ''));
}
