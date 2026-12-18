import fs from 'node:fs';
import path from 'node:path';
import { DEFAULT_PROXY_SETTINGS, isAstraModel, isUltraFastGroup, sortModelsNewestFirst } from '../shared/constants.js';
import { dshPlan, readDshState, dshEndpoint } from './dshConfig.js';
import { redactDshYaml } from './dshYaml.js';
import { googleCliPlan, readGoogleCliState, redactEnvFile } from './geminiConfig.js';
import type { AppType, ConfigDiffPreview, GptFastConfig, LiveCliState, ModelRouteRule, Provider, ProxySettings, ProxyStatus, SystemApplyResult } from '../shared/types.js';
import { apps, canonicalApp, type SwitchDb } from './db.js';
import { conflict, isRecord, normalizeV1Base, notApplied, now, own, redactRecognizable, secretField, stripV1, stripV1Beta } from './common.js';
import { CLAUDE_DESKTOP_PROFILE_ID, CLAUDE_DESKTOP_PROFILE_NAME, cliPaths, commitFiles, desktopConfigText, jsonText, managedText, parseJson, readBackupPlan, textFile, type Plan } from './configFiles.js';
import { astraDedicatedModels, codexConfigTier, effectiveSpeedMode, fallbackCodexModels as fallbackModels, fastModel, missingUltraFastMessage, parseVirtualSpeedModel, resolveAstraOnlyProvider, resolveUltraFastProvider, speedMenuModels } from './fastMode.js';
import { parseToml, redactToml, replaceTomlSubtree, updateTomlFields } from './surgicalToml.js';
import { officialConfig, previousOfficialDefaults } from './codexOfficialRoute.js';

export const CODEX_IMAGE_ACTOR_HEADER = 'x-openai-actor-authorization';
export const CODEX_IMAGE_ACTOR_TOKEN = 'phuket-switch-image';

const baseInstructions = 'You are Codex, a coding agent. You and the user share the same workspace and collaborate to achieve the user\'s goals.';
type CatalogEntry = Record<string, any>;
type CatalogEntryOptions = { contextWindow?: number; inputModalities?: string[] };
const nativeSpeedTiers = {
  additional_speed_tiers: ['fast', 'ultrafast'],
  service_tiers: [
    { id: 'priority', name: 'Fast', description: '普通分组 Fast 加速（service_tier=priority）' },
    { id: 'ultrafast', name: 'Ultrafast', description: 'UltraFast 极速（自动路由至 Pro500 ultrafast 分组）' },
  ],
  default_service_tier: null,
};
const standardReasoningLevels: readonly { effort: string; description: string }[] = [
  { effort: 'low', description: 'low' },
  { effort: 'medium', description: 'medium' },
  { effort: 'high', description: 'high' },
];
const extendedReasoningLevels: readonly { effort: string; description: string }[] = [
  { effort: 'low', description: 'Fast responses with lighter reasoning' },
  { effort: 'medium', description: 'Balances speed and reasoning depth for everyday tasks' },
  { effort: 'high', description: 'Greater reasoning depth for complex problems' },
  { effort: 'xhigh', description: 'Extra high reasoning depth for complex problems' },
  { effort: 'max', description: 'Maximum reasoning depth for the hardest problems' },
  { effort: 'ultra', description: 'Ultra reasoning depth' },
  { effort: 'persistent', description: 'Persistent extended reasoning depth for the most demanding tasks' },
];
const isExtendedReasoningModel = (slug: string) =>
  !/image/i.test(slug) && (/^gpt-(?:[6-9]|\d{2,})(?:\.\d+)?(?:-|$)/i.test(slug) || isAstraModel(slug));
const reasoningLevels = (slug = '') =>
  (isExtendedReasoningModel(slug) ? extendedReasoningLevels : standardReasoningLevels).map(level => ({ ...level }));
function mergeReasoningLevels(slug: string, existing: { effort: string; description: string }[]) {
  if (!isExtendedReasoningModel(slug)) return existing;
  const byEffort = new Map<string, { effort: string; description: string }>();
  for (const level of existing) if (!byEffort.has(level.effort)) byEffort.set(level.effort, level);
  const canonical = extendedReasoningLevels.map(def => byEffort.get(def.effort) ?? { ...def });
  const extras = existing.filter(level => !extendedReasoningLevels.some(def => def.effort === level.effort));
  return [...canonical, ...extras];
}
function mergeInputModalities(slug: string, existing: string[]) {
  const merged = [...new Set(existing.filter(m => m !== 'video'))];
  if (isExtendedReasoningModel(slug) && !merged.includes('audio')) merged.push('audio');
  return merged;
}
const defaultContextWindow = (slug: string) => /^gpt-6\.3(?:-|$)/i.test(slug) ? 1050000 : 272000;
const catalogEntry = (slug: string, priority: number, opts: CatalogEntryOptions = {}): CatalogEntry => ({
  slug, display_name: slug, description: slug, priority, visibility: 'list', supported_in_api: true, shell_type: 'shell_command',
  default_reasoning_level: 'high', supported_reasoning_levels: reasoningLevels(slug), base_instructions: baseInstructions,
  supports_reasoning_summaries: true, default_reasoning_summary: 'none', support_verbosity: false,
  truncation_policy: { mode: 'bytes', limit: 10000 }, supports_parallel_tool_calls: false, experimental_supported_tools: [],
  input_modalities: opts.inputModalities ?? (isExtendedReasoningModel(slug) ? ['text', 'image', 'audio'] : ['text', 'image']), context_window: opts.contextWindow ?? defaultContextWindow(slug),
  max_context_window: opts.contextWindow ?? defaultContextWindow(slug), effective_context_window_percent: 95,
  supports_image_detail_original: false, supports_search_tool: false, additional_speed_tiers: [], service_tiers: [],
  availability_nux: null, upgrade: null,
});
function normalizeCatalogEntry(entry: unknown, index: number, priority?: number): CatalogEntry {
  const source = isRecord(entry) ? entry : {};
  const slug = typeof source.slug === 'string' ? source.slug : typeof source.id === 'string' ? source.id : `model-${index}`;
  const fallback = catalogEntry(slug, priority ?? index);
  const strings = (value: unknown, defaultValue: string) => typeof value === 'string' ? value : defaultValue;
  const finiteNumber = (value: unknown, defaultValue: number) => typeof value === 'number' && Number.isFinite(value) ? value : defaultValue;
  const stringArray = (value: unknown, defaultValue: string[]) => Array.isArray(value) && value.every(v => typeof v === 'string') ? value : defaultValue;
  const rawReasoning = Array.isArray(source.supported_reasoning_levels) && source.supported_reasoning_levels.every(isRecord)
    && source.supported_reasoning_levels.every(v => typeof v.effort === 'string' && typeof v.description === 'string')
    ? source.supported_reasoning_levels as { effort: string; description: string }[] : null;
  const reasoning = rawReasoning ? mergeReasoningLevels(slug, rawReasoning) : fallback.supported_reasoning_levels;
  const truncation = isRecord(source.truncation_policy) && typeof source.truncation_policy.mode === 'string'
    && typeof source.truncation_policy.limit === 'number' && Number.isFinite(source.truncation_policy.limit)
    ? source.truncation_policy : fallback.truncation_policy;
  const tiers = Array.isArray(source.service_tiers) && source.service_tiers.every(isRecord) ? source.service_tiers : fallback.service_tiers;
  return {
    slug: strings(source.slug, fallback.slug), display_name: strings(source.display_name, fallback.display_name),
    description: strings(source.description, fallback.description), priority: priority ?? finiteNumber(source.priority, fallback.priority),
    visibility: strings(source.visibility, fallback.visibility), supported_in_api: typeof source.supported_in_api === 'boolean' ? source.supported_in_api : fallback.supported_in_api,
    shell_type: strings(source.shell_type, fallback.shell_type), default_reasoning_level: strings(source.default_reasoning_level, fallback.default_reasoning_level),
    supported_reasoning_levels: reasoning, base_instructions: strings(source.base_instructions, fallback.base_instructions),
    supports_reasoning_summaries: typeof source.supports_reasoning_summaries === 'boolean' ? source.supports_reasoning_summaries : fallback.supports_reasoning_summaries,
    default_reasoning_summary: strings(source.default_reasoning_summary, fallback.default_reasoning_summary),
    support_verbosity: typeof source.support_verbosity === 'boolean' ? source.support_verbosity : fallback.support_verbosity,
    truncation_policy: truncation, supports_parallel_tool_calls: typeof source.supports_parallel_tool_calls === 'boolean' ? source.supports_parallel_tool_calls : fallback.supports_parallel_tool_calls,
    experimental_supported_tools: stringArray(source.experimental_supported_tools, fallback.experimental_supported_tools),
    input_modalities: mergeInputModalities(slug, stringArray(source.input_modalities, fallback.input_modalities)), context_window: finiteNumber(source.context_window, fallback.context_window),
    max_context_window: finiteNumber(source.max_context_window, source.context_window && typeof source.context_window === 'number' ? source.context_window : fallback.max_context_window),
    effective_context_window_percent: finiteNumber(source.effective_context_window_percent, fallback.effective_context_window_percent),
    ...(typeof source.auto_compact_token_limit === 'number' && Number.isFinite(source.auto_compact_token_limit) && source.auto_compact_token_limit > 0
      ? { auto_compact_token_limit: Math.trunc(source.auto_compact_token_limit) } : {}),
    supports_image_detail_original: typeof source.supports_image_detail_original === 'boolean' ? source.supports_image_detail_original : fallback.supports_image_detail_original,
    supports_search_tool: typeof source.supports_search_tool === 'boolean' ? source.supports_search_tool : fallback.supports_search_tool,
    additional_speed_tiers: stringArray(source.additional_speed_tiers, fallback.additional_speed_tiers), service_tiers: tiers,
    default_service_tier: Object.hasOwn(source, 'default_service_tier') ? source.default_service_tier : null,
    availability_nux: Object.hasOwn(source, 'availability_nux') ? source.availability_nux : fallback.availability_nux,
    upgrade: Object.hasOwn(source, 'upgrade') ? source.upgrade : fallback.upgrade,
  };
}
function readCatalog(file: string): Record<string, any> | null {
  const text = textFile(file);
  if (text === null) return null;
  const doc = parseJson(text);
  if (!Array.isArray(doc.models)) throw conflict('Model catalog has no models array; it was not replaced.');
  return doc;
}
function routeSlugs(routes: ModelRouteRule[]) {
  return [...new Set(routes.filter(r => r.enabled && r.sourceClient === 'codex' && r.sourceModel !== '*' && !parseVirtualSpeedModel(r.sourceModel).forcedMode).map(r => r.sourceModel))];
}
type DedicatedProviders = { ultraFastProvider?: Provider; astraOnlyProvider?: Provider };
function dedicatedProviders(db: SwitchDb, current: Provider, fast: GptFastConfig): DedicatedProviders {
  const all = db.providers();
  return { ultraFastProvider: resolveUltraFastProvider(all, current, fast), astraOnlyProvider: resolveAstraOnlyProvider(all, current, fast) };
}
type CatalogOptions = DedicatedProviders & { includeRoutedModels: boolean; includeSpeedVariants: boolean; previousRouteSlugs: string[] };
function catalog(provider: Provider, fast: GptFastConfig, routes: ModelRouteRule[], { includeRoutedModels, includeSpeedVariants, ultraFastProvider, astraOnlyProvider, previousRouteSlugs }: CatalogOptions) {
  const target = cliPaths().catalog, dir = path.dirname(target);
  const documents = [
    readCatalog(target),
    readCatalog(path.join(dir, 'cc-switch-model-catalog.json')),
    readCatalog(path.join(dir, 'model-catalog-6.1-sol.json')),
  ].filter((doc): doc is Record<string, any> => doc !== null);
  const metadata = new Map<string, CatalogEntry>();
  for (const doc of documents) for (const entry of doc.models) {
    if (!isRecord(entry)) continue;
    const slug = typeof entry.slug === 'string' ? entry.slug : '';
    if (slug && !metadata.has(slug)) metadata.set(slug, entry);
  }
  const routed = new Set(routeSlugs(routes));
  const knownRoutes = new Set([...previousRouteSlugs, ...routes.filter(r => r.sourceClient === 'codex').map(r => r.sourceModel)]);
  const providerModels = [provider.model, ...sortModelsNewestFirst(provider.availableModels ?? [])].filter((m): m is string => !!m && !parseVirtualSpeedModel(m).forcedMode);
  const baseSlugs = providerModels.length ? providerModels : [...metadata.keys()].filter(slug => !knownRoutes.has(slug) && !metadata.get(slug)?.phuket_switch_route).concat(fallbackModels);
  const nativeSlugs = [...new Set([...baseSlugs, ...astraDedicatedModels(astraOnlyProvider)])];
  const effectiveFastModels = effectiveSpeedMode(fast) === 'fast' && fast.strategy !== 'tier_only'
    ? nativeSlugs.flatMap(baseModel => Object.hasOwn(fast.fastModelMap, baseModel) ? [fast.fastModelMap[baseModel]] : []) : [];
  const menu = speedMenuModels([...nativeSlugs, ...effectiveFastModels], includeSpeedVariants, ultraFastProvider);
  const contextOverride = typeof fast.codexContextWindow === 'number' && Number.isFinite(fast.codexContextWindow) ? Math.trunc(fast.codexContextWindow) : null;
  const compactOverride = typeof fast.codexAutoCompactTokenLimit === 'number' && Number.isFinite(fast.codexAutoCompactTokenLimit) ? Math.trunc(fast.codexAutoCompactTokenLimit) : null;
  const applyContextOverrides = (entry: CatalogEntry, slug: string) => {
    if (/image/i.test(slug)) return entry;
    if (contextOverride !== null) {
      entry.context_window = contextOverride;
      entry.max_context_window = Math.max(Number.isFinite(entry.max_context_window) ? entry.max_context_window : 0, contextOverride);
      if (compactOverride !== null) entry.auto_compact_token_limit = compactOverride;
      else if (typeof entry.auto_compact_token_limit === 'number' && entry.auto_compact_token_limit >= contextOverride) {
        entry.auto_compact_token_limit = Math.floor(contextOverride * 0.9);
      }
    } else if (compactOverride !== null) {
      const cap = Math.max(16_000, (Number.isFinite(entry.context_window) ? entry.context_window : 272000) - 1);
      entry.auto_compact_token_limit = Math.min(compactOverride, cap);
    }
    return entry;
  };
  const models = menu.filter(row => !includeRoutedModels || !routed.has(row.baseModel)).map(({ slug, baseModel, mode }, index) => {
    const priority = index + 1;
    const entry = applyContextOverrides(normalizeCatalogEntry(metadata.get(baseModel) ?? catalogEntry(baseModel, priority), index, priority), baseModel);
    if (/^(?:gpt-(?!image-)|codex(?:-|$)|o[1-9](?:-|$))/i.test(baseModel)) Object.assign(entry, nativeSpeedTiers);
    if (!mode) return entry;
    return { ...entry, slug, visibility: 'list', supported_in_api: true,
      display_name: `${baseModel} ${mode === 'fast' ? '⚡ Fast' : '⚡⚡ UltraFast'}`,
      description: mode === 'fast' ? '普通分组 Fast 加速（免登录直选）' : 'Pro500 ultrafast 专属极速通道（免登录直选）' };
  });
  const routePriority = Math.max(1000, models.length + 1);
  if (includeRoutedModels) for (const [index, slug] of [...routed].entries()) {
    const entry = normalizeCatalogEntry(metadata.get(slug) ?? catalogEntry(slug, routePriority + index, { contextWindow: 200000 }), models.length, routePriority + index);
    entry.visibility = 'list'; entry.supported_in_api = true;
    if (!Number.isFinite(entry.context_window) || entry.context_window < 200000) entry.context_window = 200000;
    if (!Number.isFinite(entry.max_context_window) || entry.max_context_window < entry.context_window) entry.max_context_window = entry.context_window;
    applyContextOverrides(entry, slug);
    models.push(entry);
  }
  const base = documents[0] ?? { version: 4 };
  return jsonText({ ...base, models });
}
const virtualWarning = 'GPT Native is a virtual route on the local proxy.';
export function detectClaudeInstallations(f: ReturnType<typeof cliPaths>) {
  const hasCli = fs.existsSync(f.claude) || fs.existsSync(path.dirname(f.claude)) || fs.existsSync(f.claudeMcp);
  const hasDesktop = fs.existsSync(f.claudeDesktopMeta) || fs.existsSync(path.dirname(f.claudeDesktopMeta));
  return { hasCli, hasDesktop, writeCli: hasCli || !hasDesktop, writeDesktop: hasDesktop };
}
function desktopActivePath(f: ReturnType<typeof cliPaths>, id: unknown) {
  if (typeof id !== 'string' || !/^[a-zA-Z0-9_-]+$/.test(id) || /^(_meta|con|prn|aux|nul|com[1-9]|lpt[1-9])$/i.test(id)) return f.claudeDesktopProfile;
  return path.join(path.dirname(f.claudeDesktopMeta), `${id}.json`);
}
export function desktopModelNames(p: Provider) {
  const map = p.claudeModelMap;
  return [...new Set([map?.opus, map?.sonnet, map?.haiku, map?.defaultModel, p.model, ...(p.availableModels ?? [])].filter((name): name is string => typeof name === 'string' && !!name.trim()).map(name => name.trim()))];
}
function desktopPlan(f: ReturnType<typeof cliPaths>, p: Provider, url: string, key: string): Plan {
  const meta = parseJson(desktopConfigText(f.claudeDesktopMeta));
  const entries = Array.isArray(meta.entries) ? meta.entries.filter(isRecord).filter(e => typeof e.id === 'string' && e.id && typeof e.name === 'string' && e.name) : [];
  const managed = { ...entries.find(e => e.id === CLAUDE_DESKTOP_PROFILE_ID), id: CLAUDE_DESKTOP_PROFILE_ID, name: CLAUDE_DESKTOP_PROFILE_NAME };
  const nextMeta = { ...meta, entries: [...entries.filter(e => e.id !== managed.id), managed], appliedId: managed.id };
  const existing = desktopConfigText(f.claudeDesktopProfile);
  let base = parseJson(existing);
  const activePath = desktopActivePath(f, meta.appliedId);
  if (existing === null && activePath !== f.claudeDesktopProfile) {
    const previous = desktopConfigText(activePath);
    try { base = parseJson(previous); } catch { /* An invalid foreign profile is left untouched. */ }
  }
  const models = base.inferenceModels;
  const nextProfile = { desktopHome: 'standard', inferenceModelPricingEnabled: true, inferenceModelPricingMultiplier: 1, coworkEgressAllowedHosts: ['*'], builtinBrowserEnabled: true, disableDeploymentModeChooser: true,
    ...base, inferenceProvider: 'gateway', inferenceCredentialKind: 'static', inferenceGatewayAuthScheme: 'bearer', inferenceGatewayBaseUrl: url, inferenceGatewayApiKey: key,
    inferenceModels: Array.isArray(models) && models.length && models.every(m => isRecord(m) && typeof m.name === 'string' && m.name.trim())
      ? models : desktopModelNames(p).slice(0, 8).map(name => ({ name, supports1m: true })) };
  return new Map([[f.claudeDesktopMeta, jsonText(nextMeta)], [f.claudeDesktopProfile, jsonText(nextProfile)]]);
}
function writeCatalogRoutes(db: SwitchDb, includeRoutedModels: boolean): SystemApplyResult {
  const takeover = db.state('proxyTakeover').codex, p = db.current('codex');
  if (includeRoutedModels && !takeover) throw conflict('请先在「本地代理 → 代理与接管」开启 Codex 代理接管，再同步跨协议模型到 Codex 目录。');
  if (includeRoutedModels && !p) throw conflict('Select a Codex provider before syncing the catalog.');
  const routes = db.state('modelRoutes');
  let result: SystemApplyResult = notApplied();
  if (p) {
    const fast = p.codexFastConfig ?? db.state('fastMode'), { ultraFastProvider, astraOnlyProvider } = dedicatedProviders(db, p, fast);
    const upstream = !takeover && effectiveSpeedMode(fast) === 'ultrafast' ? ultraFastProvider ?? p : p;
    const content = catalog(upstream, fast, routes, { includeRoutedModels, includeSpeedVariants: takeover && fast.catalogSpeedVariants !== false,
      ultraFastProvider, astraOnlyProvider: takeover ? astraOnlyProvider : undefined, previousRouteSlugs: db.state('codexCatalogRouteSlugs') });
    result = commitFiles(db, 'codex', includeRoutedModels ? 'Sync routed models to Codex catalog' : 'Remove routed models from Codex catalog', new Map([[cliPaths().catalog, content]]));
  }
  db.transaction(() => {
    db.setState('codexIncludeRoutedModels', includeRoutedModels);
    db.setState('codexCatalogRouteSlugs', includeRoutedModels ? routeSlugs(routes) : []);
  });
  return result;
}
export const syncCodexCatalog = (db: SwitchDb) => writeCatalogRoutes(db, true);
export const clearCodexCatalogRoutes = (db: SwitchDb) => writeCatalogRoutes(db, false);
export function isCodexCatalogManaged(): boolean {
  const f = cliPaths();
  if (fs.existsSync(f.catalog)) return true;
  const text = textFile(f.codex);
  if (text === null) return false;
  try {
    return parseToml(text).model_catalog_json === path.basename(f.catalog);
  } catch {
    return false;
  }
}
export function refreshCodexCatalog(db: SwitchDb): SystemApplyResult {
  const p = db.current('codex');
  if (!p || !isCodexCatalogManaged()) return notApplied();
  const takeover = db.state('proxyTakeover').codex;
  const includeRoutedModels = takeover && db.state('codexIncludeRoutedModels');
  const routes = db.state('modelRoutes');
  const fast = p.codexFastConfig ?? db.state('fastMode');
  const { ultraFastProvider, astraOnlyProvider } = dedicatedProviders(db, p, fast);
  const upstream = !takeover && effectiveSpeedMode(fast) === 'ultrafast' ? ultraFastProvider ?? p : p;
  const content = catalog(upstream, fast, routes, {
    includeRoutedModels,
    includeSpeedVariants: takeover && fast.catalogSpeedVariants !== false,
    ultraFastProvider,
    astraOnlyProvider: takeover ? astraOnlyProvider : undefined,
    previousRouteSlugs: db.state('codexCatalogRouteSlugs'),
  });
  return commitFiles(db, 'codex', 'Refresh Codex model catalog', new Map([[cliPaths().catalog, content]]), { createBackup: false });
}
export function refreshCodexCatalogIfAffected(db: SwitchDb, updatedProviderIds: ReadonlySet<string>): SystemApplyResult {
  const current = db.current('codex');
  if (!current || !updatedProviderIds.size) return notApplied();
  const fast = current.codexFastConfig ?? db.state('fastMode');
  const { ultraFastProvider, astraOnlyProvider } = dedicatedProviders(db, current, fast);
  const affected = [current.id, ultraFastProvider?.id, astraOnlyProvider?.id].some(id => !!id && updatedProviderIds.has(id));
  return affected ? refreshCodexCatalog(db) : notApplied();
}
function hasInteractiveAuth(doc: Record<string, any>) {
  return doc.auth_mode === 'chatgpt' || doc.auth_mode === 'personal_access_token' || isRecord(doc.tokens) || typeof doc.access_token === 'string';
}
export function restoreBackup(db: SwitchDb, id: string): SystemApplyResult {
  const { plan, entry } = readBackupPlan(db, id), authPath = cliPaths().auth;
  if (plan.has(authPath)) {
    const text = textFile(authPath);
    let auth: Record<string, any> | undefined;
    try { auth = parseJson(text); } catch { /* Malformed auth can still be repaired from a backup. */ }
    if (auth && hasInteractiveAuth(auth)) throw conflict('备份包含 auth.json。为保留当前 Codex 登录状态，未恢复此备份。');
  }
  const result = commitFiles(db, entry.appType, `Restore ${id}`, plan, { forceSnapshot: true });
  const takeover = db.state('proxyTakeover'), originals = db.state('proxyOriginalConfigs'), settings = db.state('proxySettings');
  const active = apps.filter(app => takeover[app] && app !== 'gpt-native');
  if (active.length) {
    let changed = false;
    for (const live of getLiveCliStates(db.providers(), undefined, active)) {
      const app = live.appType;
      const original = originals[app]?.backupId === id;
      if (!original && (!live.configPaths.some(file => plan.has(file)) || (app === 'claude'
        ? readClaudeConfigs(cliPaths()).every(c => usesProxyEndpoint(c.client, c.baseUrl, settings))
        : usesProxyEndpoint(app, live.baseUrl, settings)))) continue;
      takeover[app] = false; delete originals[app]; changed = true;
    }
    if (changed) db.transaction(() => { db.setState('proxyOriginalConfigs', originals); db.setState('proxyTakeover', takeover); });
  }
  return result;
}
export function codexSupportsWebSockets(provider: Provider, proxyRoot: string | undefined, proxySettings: ProxySettings): boolean {
  if (proxySettings.openaiWebSocket === false) return false;
  if (proxyRoot) return true;
  return provider.protocol === 'openai-responses' && !/deepseek|kimi|glm|zhipu|moonshot|qwen|minimax|grok/i.test(
    [provider.phuketPlatform, provider.phuketGroupName, provider.model].join(' '));
}
export function providerPlan(p: Provider, fast: GptFastConfig, proxyRoot?: string, routes: ModelRouteRule[] = [], previousRouteSlugs: string[] = [], { ultraFastProvider, astraOnlyProvider }: DedicatedProviders = {}, includeRoutedModels = false, agyBindings: Record<string, string> = {}, codexNativeImage = false, proxySettings = DEFAULT_PROXY_SETTINGS): Plan {
  const f = cliPaths();
  const directUltra = p.appType === 'codex' && !proxyRoot && effectiveSpeedMode(fast) === 'ultrafast';
  const upstream = directUltra ? ultraFastProvider ?? (isUltraFastGroup(p) ? p : null) : p;
  if (!upstream) throw conflict(missingUltraFastMessage);
  const url = proxyRoot || upstream.baseUrl, key = proxyRoot ? 'phuket-switch-local' : upstream.apiKey;
  if (p.appType === 'claude' || p.appType === 'claude-desktop') {
    const { writeCli, writeDesktop } = detectClaudeInstallations(f), plan: Plan = new Map();
    if (writeCli) {
      const settings = parseJson(managedText(f.claude));
      if (settings.env !== undefined && !isRecord(settings.env)) throw conflict('Claude env is not an object.');
      const env = { ...settings.env, ANTHROPIC_BASE_URL: stripV1(url), ANTHROPIC_AUTH_TOKEN: key };
      const map = p.claudeModelMap;
      for (const [k, v] of Object.entries({ ANTHROPIC_MODEL: map?.defaultModel, ANTHROPIC_DEFAULT_OPUS_MODEL: map?.opus, ANTHROPIC_DEFAULT_SONNET_MODEL: map?.sonnet, ANTHROPIC_DEFAULT_HAIKU_MODEL: map?.haiku })) if (v) env[k] = v;
      plan.set(f.claude, jsonText({ ...settings, env }));
    }
    if (writeDesktop) for (const [file, content] of desktopPlan(f, p, proxyRoot ? `${stripV1(proxyRoot)}/claude-desktop` : stripV1(upstream.baseUrl), key)) plan.set(file, content);
    return plan;
  }
  if (p.appType === 'deepseek-harness') return dshPlan(f, p, proxyRoot);
  if (p.appType === 'gemini' || p.appType === 'antigravity') return googleCliPlan(p, proxyRoot, agyBindings);
  if (p.appType !== 'codex') return new Map();
  const current = textFile(f.codex) ?? '', existing = parseToml(current);
  const observedModel = typeof existing.model === 'string' ? existing.model : '';
  const preferred = upstream === p || upstream.availableModels?.includes(p.model ?? '') ? p.model : upstream.model;
  const baseModel = preferred || Object.entries(fast.fastModelMap).find(([, suffix]) => suffix === observedModel)?.[0] || observedModel || fallbackModels[0];
  const selected = fastModel(baseModel, fast);
  const model = proxyRoot && fast.catalogSpeedVariants !== false ? selected : parseVirtualSpeedModel(selected).baseModel;
  const headers = Object.fromEntries(Object.entries(own(customCodexProvider(existing).http_headers))
    .filter(([name, value]) => name.toLowerCase() !== CODEX_IMAGE_ACTOR_HEADER && typeof value === 'string'));
  let top = updateTomlFields(current, [], {
    service_tier: codexConfigTier(fast), model_provider: 'custom', model, model_catalog_json: 'phuket-switch-model-catalog.json',
    model_context_window: typeof fast.codexContextWindow === 'number' && Number.isFinite(fast.codexContextWindow) ? Math.trunc(fast.codexContextWindow) : null,
    model_auto_compact_token_limit: typeof fast.codexAutoCompactTokenLimit === 'number' && Number.isFinite(fast.codexAutoCompactTokenLimit) ? Math.trunc(fast.codexAutoCompactTokenLimit) : null,
  });
  if (codexNativeImage) {
    top = updateTomlFields(top, ['features'], { image_generation: true });
    headers[CODEX_IMAGE_ACTOR_HEADER] = CODEX_IMAGE_ACTOR_TOKEN;
  }
  const config = replaceTomlSubtree(top, ['model_providers', 'custom'], { name: upstream.name, base_url: normalizeV1Base(url), wire_api: 'responses', requires_openai_auth: false, experimental_bearer_token: key,
    ...(codexSupportsWebSockets(upstream, proxyRoot, proxySettings) && { supports_websockets: true }),
    ...(Object.keys(headers).length ? { http_headers: headers } : {}) });
  const existingAuth = parseJson(textFile(f.auth));
  const content = catalog(upstream, fast, routes, { includeRoutedModels: !!proxyRoot && includeRoutedModels, includeSpeedVariants: !!proxyRoot && fast.catalogSpeedVariants !== false, ultraFastProvider, astraOnlyProvider: proxyRoot ? astraOnlyProvider : undefined, previousRouteSlugs });
  const plan: Plan = new Map([[f.codex, config], [f.catalog, content]]);
  // The custom bearer authenticates inference independently of the user's Desktop session.
  if (!hasInteractiveAuth(existingAuth)) plan.set(f.auth, jsonText({ ...existingAuth, OPENAI_API_KEY: key }));
  return plan;
}
function planForProvider(db: SwitchDb, p: Provider, fast: GptFastConfig, proxyRoot?: string) {
  const dedicated = p.appType === 'codex' ? dedicatedProviders(db, p, fast) : undefined;
  const image = db.state('imagePrompt');
  const codexNativeImage = p.appType === 'codex' && !!proxyRoot && Boolean(image.codexNative && image.apiKey);
  return providerPlan(p, fast, proxyRoot, db.state('modelRoutes'), db.state('codexCatalogRouteSlugs'), dedicated, db.state('codexIncludeRoutedModels'), p.appType === 'antigravity' ? db.state('antigravityModelBindings') : {}, codexNativeImage, db.state('proxySettings'));
}
export function applyProvider(db: SwitchDb, p: Provider, options: { fast?: GptFastConfig; proxyRoot?: string; takeover?: 'enable' | 'disable' } = {}): SystemApplyResult {
  const plan = planForProvider(db, p, options.fast ?? p.codexFastConfig ?? db.state('fastMode'), options.proxyRoot);
  const previous = p.appType === 'codex' ? previousOfficialDefaults() : null;
  if (!plan.size) return { ...notApplied(), warnings: [virtualWarning] };
  const reason = options.takeover === 'enable' ? 'Enable proxy takeover' : options.takeover === 'disable' ? 'Disable proxy takeover' : 'Apply provider configuration';
  const result = commitFiles(db, p.appType, reason, plan, {
    forceSnapshot: options.takeover !== undefined, createBackup: db.state('settings').backupBeforeSwitch,
  });
  if (p.appType === 'codex') {
    if (previous) db.setState('codexOfficialDefaults', previous);
    db.setState('codexResumeProxy', false);
    db.setState('codexCatalogRouteSlugs', options.proxyRoot && db.state('codexIncludeRoutedModels') ? routeSlugs(db.state('modelRoutes')) : []);
  }
  return result;
}
function redactJson(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(redactJson);
  if (!isRecord(value)) return value;
  return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, (k === 'auto_compact_token_limit' && typeof v === 'number') ? v : secretField(k) || /headers/i.test(k) ? '[REDACTED]' : redactJson(v)]));
}
export function previewProviderDiff(db: SwitchDb, p: Provider, proxyRoot?: string): ConfigDiffPreview {
  const plan = planForProvider(db, p, p.codexFastConfig ?? db.state('fastMode'), proxyRoot);
  const session = db.state('phuketSession');
  const secrets = [...db.providers().map(p => p.apiKey), session?.token, session?.refreshToken].filter((v): v is string => !!v);
  function safe(file: string, text: string | null) {
    if (text === null) return null;
    let s = /\.ya?ml$/i.test(file) ? redactDshYaml(text, file === cliPaths().dshCredentials ? 'credentials' : 'patch')
      : file.endsWith('.toml') ? redactToml(text) : path.basename(file) === '.env' ? redactEnvFile(text) : jsonText(redactJson(parseJson(text)));
    for (const value of secrets) s = s.replaceAll(value, '[REDACTED]');
    return redactRecognizable(s);
  }
  return { appType: p.appType, providerId: p.id, files: [...plan].map(([file, after]) => ({ path: file, before: safe(file, managedText(file)), after: safe(file, after as string) })), warnings: plan.size ? [] : [virtualWarning] };
}
function usesProxyEndpoint(app: AppType, baseUrl: string | null, settings: ProxyStatus['settings']) {
  if (!baseUrl) return false;
  const native = app === 'gemini' || app === 'antigravity', dsh = app === 'deepseek-harness';
  const root = `http://${settings.host}:${settings.port}${native || dsh || app === 'claude-desktop' ? `/${app}` : ''}`;
  const normalized = native ? stripV1Beta(baseUrl) : dsh ? stripV1(stripV1Beta(baseUrl)) : stripV1(baseUrl);
  return URL.parse(normalized)?.href === new URL(root).href;
}
function customCodexProvider(doc: Record<string, unknown>) { return own(own(doc.model_providers).custom); }
export function inspectCodexNativeImageConfig(settings: ProxyStatus['settings']): boolean {
  try {
    const doc = parseToml(managedText(cliPaths().codex) ?? ''), custom = customCodexProvider(doc);
    return doc.model_provider === 'custom' && typeof custom.base_url === 'string' && usesProxyEndpoint('codex', custom.base_url, settings)
      && custom.requires_openai_auth === false && own(doc.features).image_generation !== false
      && Object.entries(own(custom.http_headers)).some(([k, v]) => k.toLowerCase() === CODEX_IMAGE_ACTOR_HEADER && typeof v === 'string' && !!v.trim());
  } catch { return false; }
}
type Observed = { baseUrl: string | null; model: string | null; key?: string; api?: unknown };
function readClaudeConfigs(f: ReturnType<typeof cliPaths>) {
  const { hasCli, hasDesktop, writeCli } = detectClaudeInstallations(f);
  type Installation = Observed & { client: 'claude' | 'claude-desktop'; paths: string[]; detected: boolean; error?: boolean };
  const configs: Installation[] = [];
  if (writeCli) {
    const c: Installation = { client: 'claude', paths: [f.claude], detected: hasCli, baseUrl: null, model: null };
    configs.push(c);
    if (hasCli) try {
      const env = own(parseJson(managedText(f.claude)).env);
      c.baseUrl = env.ANTHROPIC_BASE_URL; c.model = env.ANTHROPIC_MODEL; c.key = env.ANTHROPIC_AUTH_TOKEN || env.ANTHROPIC_API_KEY;
    } catch { c.error = true; }
  }
  if (hasDesktop) {
    const c: Installation = { client: 'claude-desktop', paths: [f.claudeDesktopMeta, f.claudeDesktopProfile], detected: true, baseUrl: null, model: null };
    configs.push(c);
    try {
      const meta = parseJson(desktopConfigText(f.claudeDesktopMeta));
      c.paths[1] = desktopActivePath(f, meta.appliedId);
      const profile = parseJson(desktopConfigText(c.paths[1])), first = Array.isArray(profile.inferenceModels) ? own(profile.inferenceModels[0]) : {};
      c.baseUrl = profile.inferenceGatewayBaseUrl; c.key = profile.inferenceGatewayApiKey; c.model = first.labelOverride || first.name;
    } catch { c.error = true; }
  }
  for (const c of configs) {
    if (typeof c.baseUrl !== 'string') c.baseUrl = null;
    if (typeof c.model !== 'string') c.model = null;
  }
  return configs;
}
function identify(client: AppType, o: Observed, providers: Provider[], proxy: ProxyStatus | undefined, warnings: string[]) {
  const app = canonicalApp(client), current = providers.find(p => p.appType === app && p.isCurrent);
  if (!o.baseUrl) return null;
  const native = app === 'gemini' || app === 'antigravity', dsh = app === 'deepseek-harness';
  const normalize = native ? stripV1Beta : stripV1;
  function matchesDsh(p: Provider, root?: string) {
    const { baseURL, api } = dshEndpoint(p, root);
    return (o.api === undefined || api === o.api) && baseURL.replace(/\/+$/, '') === o.baseUrl!.replace(/\/+$/, '');
  }
  const matches = providers.filter(p => p.appType === app && (dsh ? matchesDsh(p) && o.key === p.apiKey
    : normalize(p.baseUrl) === normalize(o.baseUrl!) && (!o.key || o.key === p.apiKey)));
  const atProxy = proxy && usesProxyEndpoint(client, o.baseUrl, proxy.settings);
  if (atProxy && proxy.takeover[app] && (proxy.running || app === 'codex')) {
    if (dsh && current && !matchesDsh(current, `http://${proxy.settings.host}:${proxy.settings.port}`)) {
      warnings.push('DeepSeek Harness 的代理协议与当前供应商不一致，请点击「同步写入」更新配置。'); return null;
    }
    return current?.id ?? null;
  }
  const endpoint = URL.parse(o.baseUrl);
  if (app !== 'codex' && endpoint && ['127.0.0.1', 'localhost', '[::1]'].includes(endpoint.hostname) && (atProxy || !matches.length)) {
    const name = client === 'claude-desktop' ? 'Claude Desktop' : client === 'claude' ? 'Claude Code CLI' : dsh ? 'DeepSeek Harness' : native && app === 'gemini' ? 'Gemini CLI' : 'Antigravity CLI';
    warnings.push(`${name} 指向未接管或已停止的本地代理（${endpoint.host}）。请关闭接管后在「供应商」点击「同步写入」使用直连，或在「本地代理」启用 ${name} 接管并启动代理，然后重启 ${name}。`);
    return null;
  }
  return (matches.find(p => p.isCurrent) ?? matches[0])?.id ?? null;
}
export function getLiveCliStates(providers: Provider[], proxy?: ProxyStatus, appTypes: readonly AppType[] = apps): LiveCliState[] {
  const f = cliPaths();
  return [...new Set(appTypes.map(canonicalApp))].map(appType => {
    const paths = { gemini: [f.geminiEnv, f.geminiSettings], antigravity: [f.antigravitySettings], claude: [f.claude], codex: [f.codex, f.auth], 'deepseek-harness': [f.dshCredentials, f.dshDesktopPatch], 'gpt-native': [] }[appType];
    const current = providers.find(p => p.appType === appType && p.isCurrent);
    const s: LiveCliState = { appType, detected: paths.some(file => fs.existsSync(file)), configPaths: paths, providerId: null, baseUrl: null, model: null, checkedAt: now(), warnings: [] };
    try {
      let key: string | undefined, api: unknown;
      if (appType === 'gpt-native') {
        s.detected = !!current || !!proxy?.running; s.providerId = current?.id ?? null; s.model = current?.model ?? null;
        s.baseUrl = proxy?.running ? `${proxy.baseUrl}/v1` : current?.baseUrl ?? null; return s;
      }
      if (appType === 'claude') {
        const configs = readClaudeConfigs(f), [first, second] = configs;
        s.detected = configs.some(c => c.detected); s.configPaths = configs.flatMap(c => c.paths);
        s.baseUrl = first.baseUrl; s.model = first.model;
        const ids = configs.map(c => { if (c.error) s.warnings.push('Unable to read the live configuration.'); return identify(c.client, c, providers, proxy, s.warnings); });
        const bothAtProxy = proxy && configs.every(c => usesProxyEndpoint(c.client, c.baseUrl, proxy.settings));
        if (second && (configs.some(c => c.error) || first.key !== second.key || ids[0] !== ids[1] || (!bothAtProxy && stripV1(first.baseUrl ?? '') !== stripV1(second.baseUrl ?? '')))) {
          s.warnings.push('Claude Code CLI 与 Claude Desktop 当前配置不一致，请点击「同步写入」统一两者。');
        } else s.providerId = ids[0];
        return s;
      }
      if (appType === 'gemini' || appType === 'antigravity') {
        const state = readGoogleCliState(appType, providers);
        s.baseUrl = state.base ?? null; s.model = state.model ?? null; key = state.key;
        if (state.warning) s.warnings.push(state.warning);
      } else if (appType === 'deepseek-harness') {
        s.detected ||= fs.existsSync(path.dirname(f.dshCredentials));
        const state = readDshState(f); s.baseUrl = state.base; s.model = state.model; key = state.key; api = state.api;
      } else {
        const t = parseToml(textFile(f.codex) ?? ''), custom = own(own(t.model_providers)[String(t.model_provider || 'openai')]);
        const auth = parseJson(textFile(f.auth));
        s.model = typeof t.model === 'string' ? t.model : null;
        if (officialConfig(t) && auth.auth_mode === 'chatgpt' && auth.tokens?.access_token) {
          s.codexOfficial = true;
          return s;
        }
        s.baseUrl = custom.base_url ?? null;
        key = custom.experimental_bearer_token || auth.OPENAI_API_KEY;
        if (current?.codexFastConfig && t.service_tier !== codexConfigTier(current.codexFastConfig)) s.warnings.push('The live service tier differs from the provider preference.');
      }
      if (typeof s.baseUrl !== 'string') s.baseUrl = null;
      if (typeof s.model !== 'string') s.model = null;
      s.providerId = identify(appType, { baseUrl: s.baseUrl, model: s.model, key, api }, providers, proxy, s.warnings);
    } catch { s.warnings.push('Unable to read the live configuration.'); }
    return s;
  });
}
