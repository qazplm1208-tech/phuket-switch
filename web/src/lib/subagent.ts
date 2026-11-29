import { allowedGroupModels, defaultBaseUrlForApp, MAX_SUBAGENT_CONTEXT_TOKENS, MIN_SUBAGENT_CONTEXT_TOKENS, MODEL_SLUG, PHUKET_BASE_URL, PHUKET_GPT_BASE_URL, providerModelNames, pickRecommendedModel } from '@shared/constants';
import { parseSubagentBase, subagentApiRoot } from '@shared/subagentEndpoint';
import type { ApplySubagentRequest, PhuketApiKeyView, PhuketGroup, ProviderView, SubagentConfig, SubagentHarnessId, SubagentProfile, SubagentProfileInput, SubagentProtocol, SubagentStatus, SubagentTestRequest } from '@shared/types';

export const protocols: Record<SubagentProtocol, readonly [string, string]> = {
  'openai-responses': ['OpenAI Responses', '/v1/responses'], 'openai-chat': ['OpenAI Chat', '/v1/chat/completions'],
  'anthropic-messages': ['Anthropic Messages', '/v1/messages'], 'gemini-native': ['Gemini 原生', '/v1beta/models'],
};
export const endpointPresets = (localProxyUrl: string): ReadonlyArray<{ label: string; baseUrl: string; protocol?: SubagentProtocol }> => [
  { label: 'PhuketAI', baseUrl: PHUKET_GPT_BASE_URL },
  { label: 'OpenAI', baseUrl: 'https://api.openai.com/v1', protocol: 'openai-responses' },
  { label: 'DeepSeek', baseUrl: 'https://api.deepseek.com/v1', protocol: 'openai-chat' },
  { label: 'OpenRouter', baseUrl: 'https://openrouter.ai/api/v1', protocol: 'openai-chat' },
  { label: 'Anthropic', baseUrl: 'https://api.anthropic.com', protocol: 'anthropic-messages' },
  { label: 'Gemini', baseUrl: 'https://generativelanguage.googleapis.com', protocol: 'gemini-native' },
  { label: '本地代理', baseUrl: localProxyUrl },
];
export const fallbacks: Record<SubagentProtocol, string[]> = {
  'openai-responses': ['gpt-6.2-astra', 'gpt-6.2-sol'], 'openai-chat': ['deepseek-reasoner', 'deepseek-chat', 'gpt-6.2-sol'],
  'anthropic-messages': ['claude-opus-4-6', 'claude-sonnet-4-6'], 'gemini-native': ['gemini-2.5-pro', 'gemini-2.5-flash'],
};
export const sourceNames = { provider: '已有供应商', 'phuket-group': 'PhuketAI 分组', manual: '手动密钥', 'user-env': '用户环境变量' };
export const harnessName = (id: SubagentHarnessId, name: string) => {
  switch (id) {
    case 'claude-code': return 'Claude（CLI / 桌面端）';
    case 'deepseek-harness': return 'DeepSeek Harness';
    case 'antigravity': return 'Antigravity（反重力）';
    default: return name;
  }
};
export const MAX_PROFILES = 20;
export const MAX_PROFILE_MODELS = 100;
export type KeyChoice = 'auto' | 'create' | `key:${number}`;
export type ProfileSecrets = Record<string, string>;
export interface ProfileDraft extends Pick<SubagentProfile, 'id' | 'name' | 'enabled' | 'protocol' | 'baseUrl' | 'model' | 'reasoningEffort'> {
  uid: string; source: SubagentProfile['keySource']; providerId: string; groupId: string; keyChoice: KeyChoice;
  manual: 'saved' | 'new'; modelsText: string; context: string; notes: string; maskedKey: string;
  isSaved: boolean; savedId: string; savedOrigin: string; providerOrigin: string;
}
export interface Draft extends Pick<SubagentConfig, 'protocol' | 'baseUrl' | 'model' | 'reasoningEffort' | 'defaultMode' | 'enableChunkCompaction' | 'allowModelOverride' | 'writeRules' | 'keyStorage'> {
  profiles: ProfileDraft[]; compactTriggerPct: string; compactKeepRecentGroups: string;
  source: ProfileDraft['source']; providerId: string; groupId: string; keyChoice: KeyChoice;
  manual: 'saved' | 'env' | 'new'; context: string; pythonPath: string; customInstructions: string; targets: SubagentHarnessId[];
}
function savedDraft(p: SubagentProfile): ProfileDraft {
  const savedOrigin = origin(p.baseUrl);
  return { uid: `saved:${p.id.toLowerCase()}`, id: p.id, name: p.name, enabled: p.enabled, source: p.keySource,
    providerId: p.providerId ?? '', groupId: p.groupId == null ? '' : String(p.groupId), keyChoice: p.keyId == null ? 'auto' : `key:${p.keyId}`,
    manual: p.maskedKey ? 'saved' : 'new', protocol: p.protocol, baseUrl: p.baseUrl, model: p.model, modelsText: p.models.join(', '),
    reasoningEffort: p.reasoningEffort, context: String(p.maxContextTokens), notes: p.notes ?? '', maskedKey: maskOnly(p.maskedKey),
    isSaved: true, savedId: p.id, savedOrigin, providerOrigin: p.keySource === 'provider' ? savedOrigin : '' };
}
export function draftFrom({ config: c, userEnvHasKey, harnesses }: SubagentStatus): Draft {
  return { profiles: (c.profiles ?? []).map(savedDraft), source: c.keySource === 'user-env' ? 'manual' : c.keySource, providerId: c.providerId ?? '', groupId: c.groupId == null ? '' : String(c.groupId),
    keyChoice: c.keyId == null ? 'auto' : `key:${c.keyId}`, manual: c.keySource === 'user-env' && userEnvHasKey ? 'env' : c.maskedKey ? 'saved' : userEnvHasKey && c.keyStorage === 'user-env' ? 'env' : 'new',
    protocol: c.protocol, baseUrl: c.baseUrl, model: c.model, reasoningEffort: c.reasoningEffort, defaultMode: c.defaultMode, context: String(c.maxContextTokens),
    enableChunkCompaction: c.enableChunkCompaction, compactTriggerPct: String(c.compactTriggerPct), compactKeepRecentGroups: String(c.compactKeepRecentGroups),
    allowModelOverride: c.allowModelOverride, writeRules: c.writeRules, keyStorage: c.keyStorage, pythonPath: c.pythonPath ?? '', customInstructions: c.customInstructions ?? '',
    targets: harnesses.filter(h => c.targets[h.id] || h.installed).map(h => h.id) };
}
export function providerDefaults(p: ProviderView) {
  return { providerId: p.id, protocol: p.protocol, baseUrl: p.baseUrl, ...(p.model ? { model: p.model } : {}) };
}
export function groupDefaults(g: PhuketGroup): Partial<Pick<Draft, 'groupId' | 'keyChoice' | 'protocol' | 'baseUrl' | 'model'>> {
  if (!g.protocol || !g.supportedAppTypes.length) return {};
  return { groupId: String(g.id), keyChoice: 'auto', protocol: g.protocol, baseUrl: defaultBaseUrlForApp(g.supportedAppTypes[0], g),
    model: pickRecommendedModel(allowedGroupModels(g), g.protocol) ?? fallbacks[g.protocol][0] };
}
export function makeProfileId(seed: string, existingIds: string[]) {
  const taken = new Set(['default', ...existingIds.map(id => id.toLowerCase())]);
  const stem = seed.normalize('NFKD').toLowerCase().replace(/[\u0300-\u036f]/g, '').trim()
    .replace(/^\d+(?:\.\d+)?\s*[x×]?\s+(?=[a-z])/, '').replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');
  const base = (stem || 'profile').slice(0, 64).replace(/-$/, '');
  if (stem && !taken.has(base)) return base;
  for (let i = stem ? 2 : 1; ; i++) {
    const suffix = `-${i}`, id = base.slice(0, 64 - suffix.length).replace(/-$/, '') + suffix;
    if (!taken.has(id)) return id;
  }
}
export function newProfile(d: Draft, name = ''): ProfileDraft {
  return { uid: `new:${crypto.randomUUID()}`, id: makeProfileId(name, d.profiles.map(p => p.id)), name: name.slice(0, 80), enabled: true,
    source: 'manual', providerId: '', groupId: '', keyChoice: 'auto', manual: 'new', protocol: d.protocol, baseUrl: '', model: '', modelsText: '',
    reasoningEffort: d.reasoningEffort, context: d.context, notes: '', maskedKey: '', isSaved: false, savedId: '', savedOrigin: '', providerOrigin: '' };
}
export function profileProviderDefaults(p: ProviderView): Partial<ProfileDraft> {
  const models = providerModelNames(p).filter(m => MODEL_SLUG.test(m));
  const model = p.model && MODEL_SLUG.test(p.model) ? p.model : pickRecommendedModel(models, p.protocol) ?? fallbacks[p.protocol][0];
  return { ...providerDefaults(p), source: 'provider', providerOrigin: origin(p.baseUrl), groupId: '', keyChoice: 'auto', model, modelsText: models.join(', ') };
}
export function profileGroupDefaults(g: PhuketGroup): Partial<ProfileDraft> {
  return { ...groupDefaults(g), source: 'phuket-group', providerId: '', providerOrigin: '', modelsText: allowedGroupModels(g).filter(m => MODEL_SLUG.test(m)).join(', ') };
}
export function activeGroupKeys(keys: PhuketApiKeyView[], groupId: string) {
  return keys.filter(k => k.status === 'active' && String(k.group_id ?? k.group?.id) === groupId);
}
export function profileModels(p: ProfileDraft) {
  return [...new Set([p.model, ...p.modelsText.split(/[,，\r\n]/)].map(m => m.trim()).filter(Boolean))];
}
// The backend looks up a retained credential by profile ID, not by row position.
export function savedProfile(p: ProfileDraft, status: SubagentStatus) {
  if (!p.isSaved || p.id.toLowerCase() !== p.savedId.toLowerCase()) return undefined;
  return status.config.profiles.find(s => s.id.toLowerCase() === p.savedId.toLowerCase());
}
export function profileKeyPrompt(p: ProfileDraft, status: SubagentStatus, provider?: ProviderView) {
  if (p.source === 'manual' && p.manual === 'new') return '';
  const dest = origin(p.baseUrl.trim());
  let bound: string[];
  if (p.source === 'provider') bound = [p.providerOrigin, provider ? origin(provider.baseUrl) : ''];
  else if (p.source === 'phuket-group') bound = [origin(PHUKET_BASE_URL)];
  else {
    const saved = savedProfile(p, status);
    if (!saved?.maskedKey) return '沿用密钥需要保留原分组标识；请为此标识填写新的 API 密钥。';
    bound = [p.savedOrigin, origin(saved.baseUrl)];
  }
  return dest && bound.some(o => o && o !== dest) ? '已切换 API 地址来源，请填写新地址的密钥；原密钥不会发往新地址。' : '';
}
export function profileSecretScope(p: ProfileDraft) {
  return JSON.stringify([p.source, p.providerId, p.groupId, p.keyChoice, p.manual, origin(p.baseUrl.trim()), p.source === 'manual' && p.manual === 'saved' ? p.id.toLowerCase() : '']);
}
export function origin(value: string) {
  return parseSubagentBase(value)?.origin ?? '';
}
export function resolvedEndpointPreview(baseUrl: string, protocol: SubagentProtocol, model: string) {
  const base = parseSubagentBase(baseUrl.trim());
  if (!base) return '';
  const root = subagentApiRoot(base, protocol);
  if (protocol === 'gemini-native') {
    if (!MODEL_SLUG.test(model.trim())) return '';
    return `${root}/models/${encodeURIComponent(model.trim()).replace(/%3A/g, ':')}:generateContent`;
  }
  return root + { 'openai-responses': '/responses', 'openai-chat': '/chat/completions', 'anthropic-messages': '/messages' }[protocol];
}
export function boundOrigin(d: Draft, status: SubagentStatus, provider?: ProviderView) {
  if (d.source === 'provider') return provider ? origin(provider.baseUrl) : '';
  if (d.source === 'phuket-group') return origin(PHUKET_BASE_URL);
  return d.manual === 'new' ? '' : origin(status.config.baseUrl);
}
export function needsOriginKey(d: Draft, status: SubagentStatus, provider?: ProviderView) {
  const bound = boundOrigin(d, status, provider), destination = origin(d.baseUrl.trim());
  return !!bound && !!destination && destination !== bound;
}
export function endpointIssue(d: Pick<Draft, 'model' | 'baseUrl'>) {
  if (!MODEL_SLUG.test(d.model.trim())) return '请输入有效的模型标识，可包含字母、数字和 . _ : / @ -。';
  if (d.baseUrl.trim().length > 4096 || !origin(d.baseUrl.trim())) return '请输入 HTTP 或 HTTPS 基础地址，不要包含账号、密码、查询参数或片段。';
  return '';
}
const validKeyText = (value: string) => /^[\x21-\x7e]{1,16384}$/.test(value.trim());
function groupKeyIssue(choice: KeyChoice, logged: boolean, group: PhuketGroup | undefined, keys: PhuketApiKeyView[]) {
  if (!logged) return '请先登录 PhuketAI，再选择分组密钥。';
  if (!group?.protocol || !group.supportedAppTypes.length) return '请选择支持推理的分组。';
  if (choice !== 'auto' && choice !== 'create' && !keys.some(k => choice === `key:${k.id}`)) return '所选密钥不在此分组的可用列表中，请重新选择。';
  return '';
}
export function sourceIssue(d: Draft, s: SubagentStatus, key: string, logged: boolean, p?: ProviderView, g?: PhuketGroup, keys: PhuketApiKeyView[] = []) {
  const validKey = validKeyText(key);
  if (needsOriginKey(d, s, p)) return validKey ? '' : '已切换为其他 API 地址，请填写该地址对应的 API 密钥。';
  if (d.source === 'provider') { if (!p) return '请选择已有供应商。'; }
  else if (d.source === 'phuket-group') return groupKeyIssue(d.keyChoice, logged, g, keys);
  else if (d.manual === 'new') {
    if (!validKey) return '请输入有效的 API 密钥，或切换凭据来源。';
  } else if (d.manual === 'saved') { if (!s.config.maskedKey) return '尚未保存密钥。'; }
  else if (!s.userEnvHasKey || d.keyStorage !== 'user-env') return '请配置用户环境变量 ASTRA_API_KEY，或改用手动密钥。';
  return '';
}
function inRange(raw: string, min: number, max: number) {
  return raw.trim() !== '' && Number.isInteger(+raw) && +raw >= min && +raw <= max;
}
export function profilesIssue(d: Draft, status: SubagentStatus, profileSecrets: ProfileSecrets, logged: boolean, providers: ProviderView[], groups: PhuketGroup[], allKeys: PhuketApiKeyView[]) {
  if (d.profiles.length > MAX_PROFILES) return `最多可添加 ${MAX_PROFILES} 个扩展分组。`;
  const ids = new Set<string>(), invalidText = /[\x00-\x1f\x7f-\x9f]|PHUKET_SWITCH_SUBAGENT_/i;
  for (const [index, p] of d.profiles.entries()) {
    const prefix = `扩展分组 ${index + 1}：`, id = p.id.toLowerCase();
    if (!/^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(p.id) || id === 'default') return prefix + '请输入有效的分组标识（1–64 位，不能为 default）。';
    if (ids.has(id)) return prefix + '分组标识不能重复（不区分大小写）。';
    ids.add(id);
    if (!p.name.trim() || p.name.length > 80 || invalidText.test(p.name)) return prefix + '显示名称须为 1–80 个字符，不能包含控制字符或配置标记。';
    const endpoint = endpointIssue(p), models = profileModels(p);
    if (endpoint) return prefix + endpoint;
    if (models.length > MAX_PROFILE_MODELS || models.some(m => !MODEL_SLUG.test(m))) return prefix + `可选模型目录最多包含 ${MAX_PROFILE_MODELS} 个有效模型标识（含默认模型）。`;
    if (!inRange(p.context, MIN_SUBAGENT_CONTEXT_TOKENS, MAX_SUBAGENT_CONTEXT_TOKENS)) return prefix + '上下文上限须为 5,712 至 1,000,000 之间的整数。';
    if (p.notes.length > 200 || invalidText.test(p.notes)) return prefix + '用途说明最多 200 个字符，不能包含控制字符或配置标记。';
    const provider = providers.find(v => v.id === p.providerId), prompt = profileKeyPrompt(p, status, provider);
    if (prompt || (p.source === 'manual' && p.manual === 'new')) {
      if (!validKeyText(profileSecrets[p.uid] ?? '')) return prefix + (prompt || '请输入有效的 API 密钥。');
    } else if (p.source === 'provider' && !provider) return prefix + '请选择已有供应商。';
    else if (p.source === 'phuket-group') {
      const issue = groupKeyIssue(p.keyChoice, logged, groups.find(g => String(g.id) === p.groupId), activeGroupKeys(allKeys, p.groupId));
      if (issue) return prefix + issue;
    }
  }
  return '';
}
export function compactionIssue(d: Draft) {
  if (!inRange(d.context, MIN_SUBAGENT_CONTEXT_TOKENS, MAX_SUBAGENT_CONTEXT_TOKENS)) return '上下文上限须为 5,712 至 1,000,000 之间的整数。';
  if (!inRange(d.compactTriggerPct, 40, 95)) return '自动兜底触发阈值须为 40 至 95 之间的整数。';
  if (!inRange(d.compactKeepRecentGroups, 0, 20)) return '分块保留最近交互组须为 0 至 20 之间的整数。';
  return '';
}
export function triggerTokenHint(d: Draft) {
  if (!inRange(d.context, MIN_SUBAGENT_CONTEXT_TOKENS, MAX_SUBAGENT_CONTEXT_TOKENS) || !inRange(d.compactTriggerPct, 40, 95)) return '阈值范围：40% 至 95%。';
  const requested = Math.round(+d.context * +d.compactTriggerPct / 100);
  return requested < 5584 ? '受运行时下限限制，达到 5,584 词元时自动兜底压缩。'
    : `达到 ${d.compactTriggerPct}%（约 ${requested.toLocaleString('zh-CN')} 词元）时自动兜底压缩。`;
}
function usesManualKey(d: Draft, status: SubagentStatus, provider?: ProviderView) {
  return (d.source === 'manual' && d.manual === 'new') || needsOriginKey(d, status, provider);
}
function groupSelection(d: Pick<Draft, 'groupId' | 'keyChoice'>) {
  return { groupId: Number(d.groupId), ...(d.keyChoice === 'create' ? { autoCreatePhuketKey: true } : d.keyChoice.startsWith('key:') ? { phuketKeyId: Number(d.keyChoice.slice(4)) } : {}) };
}
function profileRequest(p: ProfileDraft, status: SubagentStatus, secrets: ProfileSecrets, provider?: ProviderView): SubagentProfileInput {
  const fresh = (p.source === 'manual' && p.manual === 'new') || !!profileKeyPrompt(p, status, provider);
  const source = fresh ? { apiKey: (secrets[p.uid] ?? '').trim() } : p.source === 'provider' ? { providerId: p.providerId }
    : p.source === 'phuket-group' ? groupSelection(p) : { keepExistingKey: true };
  return { ...source, id: p.id, name: p.name.trim(), enabled: p.enabled, protocol: p.protocol, baseUrl: p.baseUrl.trim(), model: p.model.trim(),
    models: profileModels(p), reasoningEffort: p.reasoningEffort, maxContextTokens: Number(p.context), ...(p.notes.trim() ? { notes: p.notes.trim() } : {}) };
}
export function buildRequest(d: Draft, key: string, status: SubagentStatus, provider?: ProviderView, profileSecrets: ProfileSecrets = {}, providers: ProviderView[] = []): ApplySubagentRequest {
  const source = usesManualKey(d, status, provider) ? { apiKey: key.trim() } : d.source === 'provider' ? { providerId: d.providerId }
    : d.source === 'phuket-group' ? groupSelection(d) : { keepExistingKey: d.manual === 'saved' };
  return { ...source, profiles: d.profiles.map(p => profileRequest(p, status, profileSecrets, providers.find(v => v.id === p.providerId))),
    protocol: d.protocol, baseUrl: d.baseUrl.trim(), model: d.model.trim(), reasoningEffort: d.reasoningEffort, defaultMode: d.defaultMode,
    enableChunkCompaction: d.enableChunkCompaction, compactTriggerPct: Number(d.compactTriggerPct), compactKeepRecentGroups: Number(d.compactKeepRecentGroups),
    maxContextTokens: Number(d.context), allowModelOverride: d.allowModelOverride, keyStorage: d.keyStorage, writeRules: d.writeRules,
    pythonPath: d.pythonPath.trim(), customInstructions: d.customInstructions.trim(), targets: [...d.targets] };
}
export function probeIssue(d: Draft, status: SubagentStatus, sourceError: string, provider?: ProviderView) {
  if (sourceError || needsOriginKey(d, status, provider)) return sourceError;
  const c = status.config;
  if (d.source === 'phuket-group' && !(c.keySource === 'phuket-group' && c.groupId === Number(d.groupId) && c.maskedKey && d.keyChoice !== 'create' && (d.keyChoice === 'auto' || d.keyChoice === `key:${c.keyId}`))) return '部署所选分组密钥后可探测上游。';
  if (d.source === 'manual' && d.manual === 'env' && (c.keyStorage !== 'user-env' || (c.maskedKey && c.keySource !== 'user-env') || origin(c.baseUrl) !== origin(d.baseUrl.trim()))) return '部署环境变量配置后可探测上游。';
  return '';
}
export function testRequest(d: Draft, key: string, testUpstream: boolean, status: SubagentStatus, provider?: ProviderView): SubagentTestRequest {
  const manualKey = usesManualKey(d, status, provider);
  return { pythonPath: d.pythonPath.trim(), model: d.model.trim(), protocol: d.protocol, baseUrl: d.baseUrl.trim(), testUpstream,
    ...(!manualKey && d.source === 'provider' && d.providerId ? { providerId: d.providerId } : {}),
    ...(testUpstream && manualKey ? { apiKey: key.trim() } : {}) };
}
export const maskOnly = (s?: string) => !s ? '' : /\*{2,}|•{2,}|\.{3}|…|\[REDACTED\]/i.test(s) ? s : '••••';
export function safePreview(text: string, secret: string, extraSecrets: string[] = []) {
  // Render and copy the same redacted text. Never serialize a write request as a preview.
  text = text.replace(/("(?:ASTRA_API_KEY|api_?key)"\s*:\s*)"(?:\\.|[^"\\])*"/gi, '$1"[REDACTED]"')
    .replace(/^([ \t]*ASTRA_API_KEY[ \t]*[=:][ \t]*).*$/gim, '$1"[REDACTED]"');
  const literals = [secret, ...extraSecrets].map(s => s.trim()).filter(Boolean).flatMap(s => [s, JSON.stringify(s).slice(1, -1)]);
  for (const literal of [...new Set(literals)].sort((a, b) => b.length - a.length)) text = text.replaceAll(literal, '[REDACTED]');
  return text;
}
export function warningText(w: string) {
  if (/profiles\.json/i.test(w)) return '启用的扩展分组密钥将写入私有 profiles.json（0o600）；默认分组使用用户环境变量时也一样。预览已脱敏，请保护文件和备份。';
  if (w.includes('not written to MCP files')) return '默认分组密钥仅存入 Windows 用户环境变量；写入后请重新启动客户端。';
  if (/contain (?:an|the default) API key/i.test(w)) return '实际客户端配置将包含默认分组的 API 密钥。预览已脱敏，请妥善保管文件和备份。';
  if (w.includes('Python 3.10')) return '部署前需要安装 Python 3.10 或更高版本。';
  return '请检查配置文件和运行环境后再写入。';
}
