import { randomUUID } from 'node:crypto';
import {
  allowedGroupModels,
  buildSuggestedClaudeMap,
  canCreateGroupKey,
  DEFAULT_ASSISTANT_GROUP_ID,
  DEFAULT_ASSISTANT_GROUP_NAME,
  DEFAULT_ASSISTANT_MODEL,
  defaultBaseUrlForApp,
  effectiveSpeedMode,
  FALLBACK_PHUKET_GROUPS,
  isOnlyAstraGroup,
  isUltraFastGroup,
  MODEL_SLUG,
  PHUKET_GPT_BASE_URL,
  pickRecommendedModel,
  protocolForApp,
  providerModelNames,
  sortModelsNewestFirst,
} from '../shared/constants.js';
import type {
  AppType,
  AssistantChatRequest,
  AssistantChatResponse,
  AssistantConfig,
  AssistantRescueAction,
  AssistantRescueFinding,
  AssistantRescueRequest,
  AssistantRescueResponse,
  AssistantResolvedTarget,
  AssistantStatus,
  AssistantToolStep,
  AssistantWireApi,
  DirectBypassMode,
  GptFastConfig,
  ModelRouteRule,
  PhuketGroup,
  ProtocolType,
  Provider,
  RouteSourceClient,
  SpeedMode,
  UpdateAssistantConfigRequest,
} from '../shared/types.js';
import {
  ApiError,
  bad,
  conflict,
  elapsed,
  httpBase,
  isRecord,
  normalizeV1Base,
  now,
  own,
  redactRecognizable,
  stripV1Beta,
  withPhuketResponsesIdentity,
} from './common.js';
import {
  applyProvider,
  getLiveCliStates,
  refreshCodexCatalogIfAffected,
  restoreBackup,
  syncCodexCatalog,
} from './configSync.js';
import { apps, canonicalApp, maskApiKey, type SwitchDb } from './db.js';
import { isCodexOfficial } from './codexOfficialRoute.js';
import type { DirectBypassManager } from './directBypass.js';
import { fastTier } from './fastMode.js';
import { applyImagePrompt, getImagePromptStatus } from './imagePrompt.js';
import type { PhuketClient } from './phuketClient.js';
import type { ProxyServer } from './proxyServer.js';
import type { StartupNetworkChecker } from './startupNetworkCheck.js';
import { adaptiveFetch } from './upstreamTransport.js';
import * as v from './validation.js';

export interface AssistantRuntime {
  db: SwitchDb;
  proxy: ProxyServer;
  phuket: PhuketClient;
  directBypass: DirectBypassManager;
  startupNetworkCheck: StartupNetworkChecker;
  fetch?: typeof fetch;
}

type StoredAssistantConfig = AssistantConfig & { apiKey: string };
type ConcreteWireApi = Exclude<AssistantWireApi, 'auto'>;

interface ResolvedExecutionTarget extends AssistantResolvedTarget {
  apiKey: string;
}

interface ToolDef {
  name: string;
  label: string;
  description: string;
  parameters: Record<string, unknown>;
}

interface LlmToolCall {
  id: string;
  name: string;
  args: Record<string, unknown>;
}

interface LlmTurnResult {
  text: string;
  reasoningContent?: string;
  toolCalls: LlmToolCall[];
  rawResponsesItems?: unknown[];
  rawAnthropicBlocks?: unknown[];
  rawGeminiParts?: unknown[];
  inputTokens: number | null;
  outputTokens: number | null;
}

const MAX_TOOL_ROUNDS = 8;
const MAX_CHAT_WALL_MS = 180_000;
const PER_CALL_TIMEOUT_MS = 75_000;
const DOMESTIC_COMPLETIONS_RE = /deepseek|kimi|glm|zhipu|moonshot|qwen|minimax|grok/i;

function storedConfig(db: SwitchDb): StoredAssistantConfig {
  const s = db.state('aiAssistant');
  return {
    ...s,
    maskedKey: s.apiKey ? maskApiKey(s.apiKey) : '',
    hasKey: Boolean(s.apiKey),
  };
}

function sanitizeConfig(stored: StoredAssistantConfig): AssistantConfig {
  const { apiKey, ...rest } = stored;
  return {
    ...rest,
    maskedKey: apiKey ? maskApiKey(apiKey) : '',
    hasKey: Boolean(apiKey),
  };
}

export function inferWireApi(
  protocol: ProtocolType,
  wireApi: AssistantWireApi | undefined,
  hint: string,
): ConcreteWireApi {
  if (wireApi && wireApi !== 'auto') return wireApi;
  if (protocol === 'anthropic-messages') return 'anthropic-messages';
  if (protocol === 'gemini-native') return 'gemini-native';
  return DOMESTIC_COMPLETIONS_RE.test(hint) ? 'openai-completions' : 'openai-responses';
}

function collectSecrets(db: SwitchDb, extras: string[] = []): string[] {
  const set = new Set<string>();
  const add = (value?: string | null) => {
    if (typeof value === 'string' && value.trim().length >= 6) set.add(value.trim());
  };
  for (const p of db.providers()) add(p.apiKey);
  const sess = db.state('phuketSession');
  add(sess?.token);
  add(sess?.refreshToken);
  add(db.state('imagePrompt')?.apiKey);
  add(db.state('aiAssistant')?.apiKey);
  for (const item of extras) add(item);
  return [...set];
}

export function scrubAssistantText(text: string, secrets: string[]): string {
  let out = text;
  for (const secret of secrets) {
    if (secret) out = out.replaceAll(secret, '[已隐藏]');
  }
  return redactRecognizable(out).replace(/\bsk-[A-Za-z0-9._-]{6,}/gi, '[已隐藏]');
}

function findDeepSeekProvider(db: SwitchDb): Provider | null {
  const all = db.providers().filter(p => Boolean(p.apiKey?.trim()));
  const candidates = all.filter(
    p =>
      p.phuketGroupId === DEFAULT_ASSISTANT_GROUP_ID ||
      /deepseek/i.test(`${p.phuketPlatform ?? ''} ${p.phuketGroupName ?? ''} ${p.name} ${p.model ?? ''}`),
  );
  if (!candidates.length) return null;
  candidates.sort((a, b) => {
    const score = (p: Provider) =>
      (p.phuketGroupId === DEFAULT_ASSISTANT_GROUP_ID ? 8 : 0) +
      (p.isCurrent ? 4 : 0) +
      (p.lastTestOk !== false ? 2 : 0) +
      (p.appType === 'deepseek-harness' ? 1 : 0);
    return score(b) - score(a) || String(b.updatedAt).localeCompare(String(a.updatedAt));
  });
  return candidates[0];
}

function resolveExecutionTarget(db: SwitchDb): { target: ResolvedExecutionTarget; availableModels: string[] } {
  const cfg = storedConfig(db);
  const session = db.state('phuketSession');
  const signedIn = Boolean(session?.token);
  const providers = db.providers();

  if (cfg.source === 'provider') {
    const p = providers.find(item => item.id === cfg.providerId);
    if (!p) {
      return {
        target: {
          ready: false,
          sourceLabel: '已删除的本地供应商',
          providerId: cfg.providerId,
          providerName: null,
          groupId: null,
          groupName: null,
          protocol: cfg.protocol,
          wireApi: inferWireApi(cfg.protocol, cfg.wireApi, cfg.model),
          baseUrl: cfg.baseUrl,
          model: cfg.model || DEFAULT_ASSISTANT_MODEL,
          maskedKey: '',
          apiKey: '',
          canAutoBindPhuketKey: false,
          warning: '所选本地供应商已不存在，请在上方重新选择模型来源或切回 DeepSeek 默认分组。',
        },
        availableModels: [],
      };
    }
    const models = providerModelNames(p);
    const model = cfg.model?.trim() || p.model || pickRecommendedModel(models, p.protocol) || DEFAULT_ASSISTANT_MODEL;
    const hint = `${p.phuketPlatform ?? ''} ${p.phuketGroupName ?? ''} ${p.name} ${model}`;
    return {
      target: {
        ready: Boolean(p.apiKey?.trim()),
        sourceLabel: `${p.name}（本地供应商）`,
        providerId: p.id,
        providerName: p.name,
        groupId: p.phuketGroupId ?? null,
        groupName: p.phuketGroupName ?? null,
        protocol: p.protocol,
        wireApi: inferWireApi(p.protocol, cfg.wireApi, hint),
        baseUrl: p.baseUrl,
        model,
        maskedKey: maskApiKey(p.apiKey),
        apiKey: p.apiKey,
        canAutoBindPhuketKey: false,
        warning: p.apiKey?.trim() ? null : '所选供应商缺少 API 密钥。',
      },
      availableModels: sortModelsNewestFirst([model, ...models]),
    };
  }

  if (cfg.source === 'phuket-group') {
    const groupId = cfg.groupId ?? DEFAULT_ASSISTANT_GROUP_ID;
    const matchedProvider = providers.find(p => p.phuketGroupId === groupId && p.apiKey?.trim());
    const apiKey = cfg.apiKey?.trim() || matchedProvider?.apiKey?.trim() || '';
    const baseUrl = cfg.baseUrl || matchedProvider?.baseUrl || PHUKET_GPT_BASE_URL;
    const protocol = cfg.protocol || matchedProvider?.protocol || 'openai-responses';
    const groupName = cfg.groupName || matchedProvider?.phuketGroupName || `分组 #${groupId}`;
    const models = matchedProvider ? providerModelNames(matchedProvider) : [];
    const model = cfg.model?.trim() || matchedProvider?.model || pickRecommendedModel(models, protocol) || DEFAULT_ASSISTANT_MODEL;
    const hint = `${matchedProvider?.phuketPlatform ?? ''} ${groupName} ${model}`;
    return {
      target: {
        ready: Boolean(apiKey),
        sourceLabel: `${groupName}（PhuketAI 分组）`,
        providerId: matchedProvider?.id ?? null,
        providerName: matchedProvider?.name ?? null,
        groupId,
        groupName,
        protocol,
        wireApi: inferWireApi(protocol, cfg.wireApi, hint),
        baseUrl,
        model,
        maskedKey: apiKey ? maskApiKey(apiKey) : '',
        apiKey,
        canAutoBindPhuketKey: !apiKey && signedIn,
        warning: apiKey
          ? null
          : signedIn
            ? `尚未绑定「${groupName}」密钥；发消息时会自动复用或新建该分组密钥。`
            : `尚未绑定「${groupName}」密钥，请先登录 PhuketAI 或手动填写密钥。`,
      },
      availableModels: sortModelsNewestFirst([model, ...models]),
    };
  }

  if (cfg.source === 'custom') {
    const apiKey = cfg.apiKey?.trim() || '';
    const model = cfg.model?.trim() || '';
    const baseUrl = cfg.baseUrl?.trim() || '';
    const ready = Boolean(apiKey && model && baseUrl);
    return {
      target: {
        ready,
        sourceLabel: '自定义接口',
        providerId: null,
        providerName: null,
        groupId: null,
        groupName: null,
        protocol: cfg.protocol,
        wireApi: inferWireApi(cfg.protocol, cfg.wireApi, `${baseUrl} ${model}`),
        baseUrl,
        model,
        maskedKey: apiKey ? maskApiKey(apiKey) : '',
        apiKey,
        canAutoBindPhuketKey: false,
        warning: ready ? null : '请补全自定义接口地址、模型名和 API 密钥。',
      },
      availableModels: model ? [model] : [],
    };
  }

  // Default: 'auto-deepseek' (Deepseek-1017 / gid=127)
  const dsProvider = findDeepSeekProvider(db);
  if (dsProvider) {
    const models = providerModelNames(dsProvider);
    const preferredModel =
      cfg.model?.trim() && (!models.length || models.includes(cfg.model.trim()) || /deepseek/i.test(cfg.model))
        ? cfg.model.trim()
        : dsProvider.model || models[0] || DEFAULT_ASSISTANT_MODEL;
    const hint = `${dsProvider.phuketPlatform ?? ''} ${dsProvider.phuketGroupName ?? ''} ${dsProvider.name} ${preferredModel}`;
    return {
      target: {
        ready: true,
        sourceLabel: `${dsProvider.phuketGroupName || dsProvider.name}（默认 DeepSeek）`,
        providerId: dsProvider.id,
        providerName: dsProvider.name,
        groupId: dsProvider.phuketGroupId ?? DEFAULT_ASSISTANT_GROUP_ID,
        groupName: dsProvider.phuketGroupName ?? DEFAULT_ASSISTANT_GROUP_NAME,
        protocol: dsProvider.protocol,
        wireApi: inferWireApi(dsProvider.protocol, cfg.wireApi, hint),
        baseUrl: dsProvider.baseUrl,
        model: preferredModel,
        maskedKey: maskApiKey(dsProvider.apiKey),
        apiKey: dsProvider.apiKey,
        canAutoBindPhuketKey: false,
        warning: null,
      },
      availableModels: sortModelsNewestFirst([preferredModel, DEFAULT_ASSISTANT_MODEL, ...models]),
    };
  }

  if (cfg.apiKey?.trim()) {
    const model = cfg.model?.trim() || DEFAULT_ASSISTANT_MODEL;
    return {
      target: {
        ready: true,
        sourceLabel: `${cfg.groupName || DEFAULT_ASSISTANT_GROUP_NAME}（默认 DeepSeek）`,
        providerId: null,
        providerName: null,
        groupId: cfg.groupId ?? DEFAULT_ASSISTANT_GROUP_ID,
        groupName: cfg.groupName || DEFAULT_ASSISTANT_GROUP_NAME,
        protocol: cfg.protocol || 'openai-responses',
        wireApi: inferWireApi(cfg.protocol || 'openai-responses', cfg.wireApi, `deepseek ${model}`),
        baseUrl: cfg.baseUrl || PHUKET_GPT_BASE_URL,
        model,
        maskedKey: maskApiKey(cfg.apiKey),
        apiKey: cfg.apiKey,
        canAutoBindPhuketKey: false,
        warning: null,
      },
      availableModels: sortModelsNewestFirst([model, DEFAULT_ASSISTANT_MODEL]),
    };
  }

  const model = cfg.model?.trim() || DEFAULT_ASSISTANT_MODEL;
  return {
    target: {
      ready: false,
      sourceLabel: `${DEFAULT_ASSISTANT_GROUP_NAME}（默认 DeepSeek）`,
      providerId: null,
      providerName: null,
      groupId: DEFAULT_ASSISTANT_GROUP_ID,
      groupName: DEFAULT_ASSISTANT_GROUP_NAME,
      protocol: 'openai-responses',
      wireApi: inferWireApi('openai-responses', cfg.wireApi, `deepseek ${model}`),
      baseUrl: PHUKET_GPT_BASE_URL,
      model,
      maskedKey: '',
      apiKey: '',
      canAutoBindPhuketKey: signedIn,
      warning: signedIn
        ? '尚未绑定 DeepSeek 分组密钥；发消息时将自动复用或新建 Deepseek-1017 密钥，也可随时切换其他模型。'
        : '未检测到 DeepSeek 密钥。可登录 PhuketAI 自动绑定，或在上方切换已有本地供应商 / 自定义模型；无法连网时可直接使用离线救急工具箱。',
    },
    availableModels: [model, ...(model === DEFAULT_ASSISTANT_MODEL ? [] : [DEFAULT_ASSISTANT_MODEL])],
  };
}

export function getAssistantStatus(db: SwitchDb): AssistantStatus {
  const cfg = storedConfig(db);
  const { target, availableModels } = resolveExecutionTarget(db);
  const { apiKey: _unused, ...resolved } = target;
  return { config: sanitizeConfig(cfg), resolved, availableModels };
}

async function resolveGroupMetadata(
  phuket: PhuketClient,
  token: string | null,
  groupId: number,
): Promise<PhuketGroup | null> {
  try {
    const groups = await phuket.getMergedGroups(token);
    const exact = groups.find(g => g.id === groupId);
    if (exact) return exact;
    if (groupId === DEFAULT_ASSISTANT_GROUP_ID) {
      return groups.find(g => /deepseek/i.test(`${g.platform} ${g.name}`) && g.protocol) ?? null;
    }
  } catch {
    // Fall back to reference catalog offline.
  }
  return FALLBACK_PHUKET_GROUPS.find(g => g.id === groupId) ?? null;
}

async function acquirePhuketGroupKey(
  db: SwitchDb,
  phuket: PhuketClient,
  token: string | null,
  group: PhuketGroup,
  options: {
    apiKey?: string;
    phuketKeyId?: number;
    autoCreatePhuketKey?: boolean;
    keyName?: string;
    reuseProviderKey?: boolean;
    previousKeyId?: number | null;
  } = {},
): Promise<{ key: string; keyId: number | null; keyName: string }> {
  if (options.apiKey) return { key: options.apiKey, keyId: null, keyName: '手动填写' };
  if (options.reuseProviderKey !== false && options.phuketKeyId === undefined && !options.autoCreatePhuketKey) {
    const local = db.providers().find(p => p.phuketGroupId === group.id && p.apiKey?.trim());
    if (local) return { key: local.apiKey, keyId: null, keyName: `复用本地供应商「${local.name}」` };
  }
  if (!token) {
    throw new ApiError(401, 'LOGIN_REQUIRED', `请先登录 PhuketAI 账号以获取「${group.name}」密钥，或手动填写密钥。`);
  }
  if (options.phuketKeyId !== undefined) {
    const got = await phuket.getRawKeyById(token, options.phuketKeyId);
    if (got.item.status !== 'active' || got.item.group_id !== group.id) {
      throw bad(`所选密钥不是「${group.name}」的有效可用密钥。`);
    }
    return { key: got.key, keyId: got.item.id, keyName: got.item.name };
  }
  if (!options.autoCreatePhuketKey) {
    const seen = new Set<number>();
    const candidates: { id: number; createdAt: string }[] = [];
    for (let page = 1; page <= 20; page++) {
      const batch = await phuket.listKeys(token, page, 100);
      const before = seen.size;
      for (const item of batch.items) {
        if (seen.has(item.id)) continue;
        seen.add(item.id);
        if (item.group_id === group.id && item.status === 'active') {
          candidates.push({ id: item.id, createdAt: String(item.created_at ?? '') });
        }
      }
      if (seen.size === before || seen.size >= batch.total || batch.items.length < 100) break;
    }
    candidates.sort(
      (a, b) =>
        Number(b.id === options.previousKeyId) - Number(a.id === options.previousKeyId) ||
        b.createdAt.localeCompare(a.createdAt),
    );
    for (const c of candidates) {
      try {
        const got = await phuket.getRawKeyById(token, c.id);
        if (got.item.status === 'active' && got.key) {
          return { key: got.key, keyId: got.item.id, keyName: got.item.name };
        }
      } catch (err) {
        if (!(err instanceof ApiError) || ![400, 404, 409].includes(err.status)) throw err;
      }
    }
  }
  const allowed = db.state('phuketSession')?.account.allowed_groups;
  if (!canCreateGroupKey(group, allowed)) {
    throw bad(`当前账号无法为「${group.name}」新建密钥，请切换其他可用分组或手动填写密钥。`);
  }
  const created = await phuket.createKey(token, {
    name: options.keyName || `phuket-switch-${group.id}`,
    group_id: group.id,
  });
  return { key: created.key, keyId: created.item.id, keyName: created.item.name };
}

export async function updateAssistantConfig(
  runtime: AssistantRuntime,
  req: UpdateAssistantConfigRequest,
): Promise<AssistantStatus> {
  const { db, phuket } = runtime;
  const current = storedConfig(db);
  const token = db.state('phuketSession')?.token ?? null;
  const wireApi = req.wireApi ?? 'auto';

  if (req.source === 'provider') {
    const provider = db.provider(req.providerId!);
    const models = providerModelNames(provider);
    const model = req.model?.trim() || provider.model || pickRecommendedModel(models, provider.protocol) || DEFAULT_ASSISTANT_MODEL;
    const next: StoredAssistantConfig = {
      source: 'provider',
      providerId: provider.id,
      groupId: provider.phuketGroupId ?? null,
      groupName: provider.phuketGroupName ?? provider.name,
      protocol: provider.protocol,
      wireApi,
      baseUrl: provider.baseUrl,
      model,
      keyId: null,
      keyName: `本地供应商「${provider.name}」`,
      apiKey: '',
      maskedKey: maskApiKey(provider.apiKey),
      hasKey: Boolean(provider.apiKey),
      updatedAt: now(),
    };
    db.setState('aiAssistant', next);
    return getAssistantStatus(db);
  }

  if (req.source === 'custom') {
    const baseUrl = req.baseUrl!.trim();
    const protocol = req.protocol ?? current.protocol ?? 'openai-responses';
    const model = req.model?.trim() || current.model || DEFAULT_ASSISTANT_MODEL;
    const sameOrigin = URL.parse(baseUrl)?.origin && URL.parse(baseUrl)?.origin === URL.parse(current.baseUrl)?.origin;
    const apiKey = req.apiKey ?? (current.source === 'custom' && sameOrigin ? current.apiKey : '');
    if (!apiKey) throw bad('自定义接口需要填写 API 密钥（同域名修改时可留空保留原密钥）。');
    const next: StoredAssistantConfig = {
      source: 'custom',
      providerId: null,
      groupId: null,
      groupName: '自定义接口',
      protocol,
      wireApi,
      baseUrl,
      model,
      keyId: null,
      keyName: '手动填写',
      apiKey,
      maskedKey: maskApiKey(apiKey),
      hasKey: true,
      updatedAt: now(),
    };
    db.setState('aiAssistant', next);
    return getAssistantStatus(db);
  }

  // 'auto-deepseek' or 'phuket-group'
  const groupId = req.source === 'auto-deepseek' ? (req.groupId ?? DEFAULT_ASSISTANT_GROUP_ID) : req.groupId!;
  const group = await resolveGroupMetadata(phuket, token, groupId);
  if (!group || !group.protocol) {
    if (req.source === 'phuket-group') throw bad('所选 PhuketAI 分组不可用于对话推理。');
  }
  const effectiveGroup: PhuketGroup = group ?? {
    id: DEFAULT_ASSISTANT_GROUP_ID,
    name: DEFAULT_ASSISTANT_GROUP_NAME,
    platform: 'deepseek',
    description: '',
    status: 'active',
    is_exclusive: false,
    rate_multiplier: 0.6,
    models: [],
    adapterCategory: 'domestic',
    protocol: 'openai-responses',
    supportedAppTypes: ['deepseek-harness', 'codex', 'gpt-native'],
  };
  const protocol = effectiveGroup.protocol ?? 'openai-responses';
  const appHint = effectiveGroup.supportedAppTypes[0] ?? 'codex';
  const baseUrl = defaultBaseUrlForApp(appHint, effectiveGroup);
  const models = allowedGroupModels(effectiveGroup);
  const defaultModel =
    req.source === 'auto-deepseek'
      ? models.find(m => /deepseek/i.test(m)) || DEFAULT_ASSISTANT_MODEL
      : pickRecommendedModel(models, protocol) || models[0] || DEFAULT_ASSISTANT_MODEL;
  const model = req.model?.trim() || defaultModel;

  let apiKey = current.groupId === effectiveGroup.id ? current.apiKey : '';
  let keyId = current.groupId === effectiveGroup.id ? current.keyId : null;
  let keyName = current.groupId === effectiveGroup.id ? current.keyName : '';

  const explicitKeyAction = req.apiKey !== undefined || req.phuketKeyId !== undefined || req.autoCreatePhuketKey === true;
  if (explicitKeyAction || (req.source === 'phuket-group' && !apiKey)) {
    const acquired = await acquirePhuketGroupKey(db, phuket, token, effectiveGroup, {
      apiKey: req.apiKey,
      phuketKeyId: req.phuketKeyId,
      autoCreatePhuketKey: req.autoCreatePhuketKey,
      keyName: `phuket-switch-assistant-${effectiveGroup.id}`,
      reuseProviderKey: !explicitKeyAction,
      previousKeyId: current.keyId,
    });
    apiKey = acquired.key;
    keyId = acquired.keyId;
    keyName = acquired.keyName;
  }

  const next: StoredAssistantConfig = {
    source: req.source,
    providerId: null,
    groupId: effectiveGroup.id,
    groupName: effectiveGroup.name,
    protocol,
    wireApi,
    baseUrl,
    model,
    keyId,
    keyName,
    apiKey,
    maskedKey: apiKey ? maskApiKey(apiKey) : '',
    hasKey: Boolean(apiKey),
    updatedAt: now(),
  };
  db.setState('aiAssistant', next);
  return getAssistantStatus(db);
}

// ── Built-in Safe Toolset for Phuket Switch ──────────────────────────────────

const TOOL_DEFS: ToolDef[] = [
  {
    name: 'inspect_workspace_state',
    label: '检查当前工作台配置',
    description:
      'Inspect current active providers for all clients, live CLI disk states, local proxy status/takeover/settings, Codex speed/context settings, direct bypass status, startup network check, PhuketAI account login/balance, cross-protocol routes count, image generation status, and backup count.',
    parameters: { type: 'object', properties: {}, additionalProperties: false },
  },
  {
    name: 'list_providers',
    label: '查看本地供应商列表',
    description: 'List saved local providers (secrets redacted), optionally filtered by appType.',
    parameters: {
      type: 'object',
      properties: {
        appType: {
          type: 'string',
          enum: ['claude', 'codex', 'gpt-native', 'gemini', 'antigravity', 'deepseek-harness'],
        },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'list_phuket_groups',
    label: '查询 PhuketAI 可用分组',
    description:
      'List available PhuketAI groups with IDs, names, rate multipliers, sale offers, supported clients, protocols, and models.',
    parameters: {
      type: 'object',
      properties: {
        client: {
          type: 'string',
          enum: ['all', 'claude', 'codex', 'gpt-native', 'gemini', 'antigravity', 'deepseek-harness'],
          description: 'Optional client filter.',
        },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'inspect_recent_errors',
    label: '分析近期代理错误日志',
    description:
      'Inspect recent local proxy request logs (highlighting failures, timeouts, 4xx/5xx errors, failovers), proxy lastError, live CLI warnings, and startup network check results.',
    parameters: {
      type: 'object',
      properties: {
        limit: { type: 'integer', minimum: 5, maximum: 60 },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'list_backups',
    label: '查看配置备份列表',
    description: 'List recent local CLI config backups that can be restored.',
    parameters: {
      type: 'object',
      properties: {
        appType: {
          type: 'string',
          enum: ['claude', 'codex', 'gpt-native', 'gemini', 'antigravity', 'deepseek-harness'],
        },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'test_provider_connection',
    label: '测试供应商连通性',
    description: 'Test a saved local provider by querying its /models endpoint and measuring latency.',
    parameters: {
      type: 'object',
      properties: {
        providerId: { type: 'string', description: 'Saved provider ID.' },
      },
      required: ['providerId'],
      additionalProperties: false,
    },
  },
  {
    name: 'configure_client_provider',
    label: '配置并切换客户端供应商',
    description:
      'Configure and optionally activate a provider for a client (claude, codex, gpt-native, gemini, antigravity, deepseek-harness). Provide either existing providerId, or phuketGroupId (automatically reuses/creates an active PhuketAI group key and upserts the provider), or custom name+baseUrl+apiKey.',
    parameters: {
      type: 'object',
      properties: {
        appType: {
          type: 'string',
          enum: ['claude', 'codex', 'gpt-native', 'gemini', 'antigravity', 'deepseek-harness'],
        },
        providerId: { type: 'string', description: 'Switch to an existing saved provider ID.' },
        phuketGroupId: { type: 'integer', description: 'PhuketAI group ID to create/update and activate.' },
        name: { type: 'string', description: 'Optional display name for created/updated provider.' },
        model: { type: 'string', description: 'Optional default model slug to set.' },
        baseUrl: { type: 'string', description: 'Custom endpoint URL (only when creating a custom provider).' },
        apiKey: { type: 'string', description: 'Manual API key (only if explicitly provided by user).' },
        inFailoverQueue: { type: 'boolean', description: 'Whether to include in failover queue.' },
        activate: { type: 'boolean', description: 'Activate and sync to CLI files (default true).' },
      },
      required: ['appType'],
      additionalProperties: false,
    },
  },
  {
    name: 'configure_codex_options',
    label: '调整 Codex 速度、上下文与专属分组',
    description:
      'Configure Codex speed mode (standard/fast/ultrafast), context window (codexContextWindow, 32000-2000000 or null for default), auto-compact token limit (codexAutoCompactTokenLimit, 16000-2000000 or null), catalogSpeedVariants, Only astra dedicated routing (setupOnlyAstra / routeAstraToOnlyAstra), or UltraFast dedicated setup (setupUltraFast), and apply to Codex.',
    parameters: {
      type: 'object',
      properties: {
        speedMode: { type: 'string', enum: ['standard', 'fast', 'ultrafast'] },
        codexContextWindow: { type: ['integer', 'null'], description: 'Context window tokens (32000..2000000) or null for default.' },
        codexAutoCompactTokenLimit: { type: ['integer', 'null'], description: 'Auto-compact limit tokens (16000..2000000) or null for default.' },
        catalogSpeedVariants: { type: 'boolean' },
        routeAstraToOnlyAstra: { type: 'boolean' },
        respectClientServiceTier: { type: 'boolean' },
        setupOnlyAstra: { type: 'boolean', description: 'Automatically configure and bind Only astra (gid 155) + enable Codex proxy takeover.' },
        setupUltraFast: { type: 'boolean', description: 'Automatically configure and bind Pro500 ultrafast (gid 153) + Codex speed menu.' },
        applyToCodex: { type: 'boolean', description: 'Sync immediately to Codex config (default true).' },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'configure_proxy',
    label: '控制本地代理与客户端接管',
    description:
      'Start, stop, or restart the local loopback proxy, enable/disable takeover for specific clients, and update proxy settings (failoverEnabled, autoRetryCount, requestTimeoutMs, openaiWebSocket, mediaBridgeEnabled, videoBridgeMode).',
    parameters: {
      type: 'object',
      properties: {
        lifecycle: { type: 'string', enum: ['start', 'stop', 'restart'] },
        takeover: {
          type: 'object',
          properties: {
            claude: { type: 'boolean' },
            codex: { type: 'boolean' },
            gemini: { type: 'boolean' },
            antigravity: { type: 'boolean' },
            'deepseek-harness': { type: 'boolean' },
          },
          additionalProperties: false,
        },
        failoverEnabled: { type: 'boolean' },
        autoRetryCount: { type: 'integer', minimum: 0, maximum: 5 },
        requestTimeoutMs: { type: 'integer', minimum: 10000, maximum: 1800000 },
        openaiWebSocket: { type: 'boolean' },
        mediaBridgeEnabled: { type: 'boolean' },
        videoBridgeMode: { type: 'string', enum: ['client', 'server'] },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'configure_direct_bypass',
    label: '配置网络直连（绕过代理）',
    description:
      'Enable or disable Direct Bypass, choose mode (physical-nic or skip-proxy), optionally set interfaceName or DNS servers (IPv4/IPv6 list, e.g. ["223.5.5.5", "119.29.29.29"]).',
    parameters: {
      type: 'object',
      properties: {
        enabled: { type: 'boolean' },
        mode: { type: 'string', enum: ['physical-nic', 'skip-proxy'] },
        interfaceName: { type: 'string' },
        dnsServers: { type: 'array', items: { type: 'string' }, maxItems: 4 },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'configure_cross_protocol_routes',
    label: '配置跨协议模型路由',
    description:
      'Auto-populate cross-protocol routes (e.g. let Codex call Claude models or Claude call GPT models) and optionally sync routed models into Codex catalog, OR upsert a single explicit model route.',
    parameters: {
      type: 'object',
      properties: {
        autoPopulate: { type: 'string', enum: ['all', 'claude', 'codex'] },
        syncCodexCatalog: { type: 'boolean' },
        upsertRule: {
          type: 'object',
          properties: {
            enabled: { type: 'boolean' },
            sourceClient: { type: 'string', enum: ['claude', 'codex', 'deepseek-harness'] },
            sourceModel: { type: 'string' },
            targetProviderId: { type: 'string' },
            targetModel: { type: 'string' },
            note: { type: 'string' },
          },
          required: ['sourceClient', 'sourceModel', 'targetProviderId', 'targetModel'],
          additionalProperties: false,
        },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'configure_codex_image_gen',
    label: '配置生图接入（Codex 原生 / 提示词）',
    description:
      'Enable Codex native image generation (automatically binds PhuketAI image group gid=32 and enables Codex proxy takeover) and/or inject image prompt for claude/codex.',
    parameters: {
      type: 'object',
      properties: {
        codexNative: { type: 'boolean' },
        targets: { type: 'array', items: { type: 'string', enum: ['codex', 'claude'] } },
        defaultModel: { type: 'string' },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'refresh_provider_models',
    label: '刷新供应商模型列表',
    description: 'Refresh available model lists from upstream /models and PhuketAI group catalog.',
    parameters: {
      type: 'object',
      properties: {
        providerId: { type: 'string' },
      },
      additionalProperties: false,
    },
  },
  {
    name: 'run_network_diagnosis',
    label: '运行双路网络检测与 DNS 检查',
    description:
      '只读比较服务的直连和现有代理，检查 DNS 与连接耗时，不清理系统缓存，不更改线路。',
    parameters: { type: 'object', properties: {}, additionalProperties: false },
  },
  {
    name: 'repair_proxy_or_takeover',
    label: '修复本地代理与接管异常',
    description:
      'Emergency repair: either start/restart a stopped proxy when takeover is enabled (strategy="restart_proxy") or cleanly disable broken proxy takeover so clients return to direct upstream (strategy="disable_takeover").',
    parameters: {
      type: 'object',
      properties: {
        strategy: { type: 'string', enum: ['restart_proxy', 'disable_takeover'] },
        appType: {
          type: 'string',
          enum: ['claude', 'codex', 'gpt-native', 'gemini', 'antigravity', 'deepseek-harness'],
          description: 'Optional client to target when disabling takeover; omit to target all clients currently under takeover.',
        },
      },
      required: ['strategy'],
      additionalProperties: false,
    },
  },
  {
    name: 'failover_to_healthy_provider',
    label: '自动探测并切换到健康供应商',
    description:
      'Probe saved providers for a given client appType, find the first reachable/healthy provider (preferring non-broken alternatives), and switch to it.',
    parameters: {
      type: 'object',
      properties: {
        appType: {
          type: 'string',
          enum: ['claude', 'codex', 'gpt-native', 'gemini', 'antigravity', 'deepseek-harness'],
        },
        preferDifferentFromCurrent: { type: 'boolean' },
      },
      required: ['appType'],
      additionalProperties: false,
    },
  },
  {
    name: 'restore_config_backup',
    label: '恢复本地配置备份',
    description: 'Restore a previous local CLI configuration backup by backupId or latest backup for an appType.',
    parameters: {
      type: 'object',
      properties: {
        backupId: { type: 'string' },
        latestForApp: {
          type: 'string',
          enum: ['claude', 'codex', 'gpt-native', 'gemini', 'antigravity', 'deepseek-harness'],
        },
      },
      additionalProperties: false,
    },
  },
];

const TOOL_LABEL = new Map(TOOL_DEFS.map(t => [t.name, t.label]));

function normalizeFast(cfg: GptFastConfig): GptFastConfig {
  const speedMode = effectiveSpeedMode(cfg);
  return { ...cfg, speedMode, enabled: speedMode !== 'standard', serviceTier: fastTier(cfg, speedMode) };
}

async function setupDedicatedCodexGroup(
  runtime: AssistantRuntime,
  kind: 'astra' | 'ultrafast',
  enableTakeover = true,
) {
  const { db, phuket, proxy } = runtime;
  const spec =
    kind === 'astra'
      ? { id: 155, label: 'Only astra', match: isOnlyAstraGroup, binding: 'astraOnlyProviderId' as const, keyName: 'phuket-switch-only-astra' }
      : { id: 153, label: 'UltraFast', match: isUltraFastGroup, binding: 'ultraFastProviderId' as const, keyName: 'phuket-switch-ultrafast' };
  const token = db.state('phuketSession')?.token ?? null;
  let provider = db.providers('codex').find(p => p.protocol === 'openai-responses' && spec.match(p) && p.apiKey?.trim());
  if (!provider) {
    const groups = (await phuket.getMergedGroups(token)).filter(g => g.protocol === 'openai-responses' && spec.match(g));
    const group = groups.find(g => g.id === spec.id) ?? groups[0];
    if (!group) throw bad(`未找到 ${spec.label} 专属分组。`);
    const acquired = await acquirePhuketGroupKey(db, phuket, token, group, { keyName: spec.keyName });
    const models = allowedGroupModels(group);
    const fields = {
      protocol: 'openai-responses' as const,
      baseUrl: PHUKET_GPT_BASE_URL,
      apiKey: acquired.key,
      phuketGroupId: group.id,
      phuketGroupName: group.name,
      phuketPlatform: group.platform,
      rateMultiplier: group.rate_multiplier,
      availableModels: models,
      model: pickRecommendedModel(models, 'openai-responses'),
    };
    const existing = db.providers('codex').find(p => p.phuketGroupId === group.id);
    provider = existing ? db.updateProvider(existing.id, fields) : db.createProvider({ ...fields, name: group.name, appType: 'codex' });
  }
  const fastMode = normalizeFast({
    ...db.state('fastMode'),
    [spec.binding]: provider.id,
    ...(kind === 'astra' ? { routeAstraToOnlyAstra: true } : { catalogSpeedVariants: true }),
  });
  db.setState('fastMode', fastMode);
  db.setState('settings', { ...db.state('settings'), defaultGptFastConfig: fastMode });
  if (!db.current('codex')) db.setCurrentProvider('codex', provider.id);
  const current = db.current('codex');
  if (current?.codexFastConfig) {
    db.updateProvider(current.id, {
      codexFastConfig: {
        ...current.codexFastConfig,
        [spec.binding]: provider.id,
        ...(kind === 'astra' ? { routeAstraToOnlyAstra: true } : { catalogSpeedVariants: true }),
      },
    });
  }
  const takeoverRes = enableTakeover ? await proxy.takeover('codex', true, db.current('codex')?.codexFastConfig ?? fastMode) : null;
  return { providerId: provider.id, providerName: provider.name, fastMode, proxyRunning: takeoverRes?.proxy.running ?? proxy.getStatus().running };
}

async function executeTool(
  runtime: AssistantRuntime,
  name: string,
  rawArgs: Record<string, unknown>,
  secrets: string[],
): Promise<{ output: unknown; summary: string; mutated: boolean; topics: string[] }> {
  const { db, proxy, phuket, directBypass, startupNetworkCheck } = runtime;
  const args = own(rawArgs);

  switch (name) {
    case 'inspect_workspace_state': {
      const all = db.providers();
      const proxyStatus = proxy.getStatus();
      const fastMode = db.state('fastMode');
      const bypass = await directBypass.getStatus({ refreshAdapters: false });
      const netCheck = startupNetworkCheck.getResult();
      const session = db.state('phuketSession');
      const routes = db.state('modelRoutes');
      const img = getImagePromptStatus(db, proxy);
      const backups = db.backups();
      const currentSummary = apps
        .filter(a => a !== 'claude-desktop')
        .map(appType => {
          const cur = all.find(p => p.appType === appType && p.isCurrent);
          return {
            appType,
            providerCount: all.filter(p => p.appType === appType).length,
            current: cur
              ? {
                  id: cur.id,
                  name: cur.name,
                  protocol: cur.protocol,
                  phuketGroupId: cur.phuketGroupId ?? null,
                  phuketGroupName: cur.phuketGroupName ?? null,
                  model: cur.model ?? null,
                  lastTestOk: cur.lastTestOk ?? null,
                  lastLatencyMs: cur.lastLatencyMs ?? null,
                }
              : null,
          };
        });
      const liveStates = getLiveCliStates(all, proxyStatus).map(s => ({
        appType: s.appType,
        detected: s.detected,
        providerId: s.providerId,
        baseUrl: s.baseUrl,
        model: s.model,
        warnings: s.warnings,
      }));
      return {
        output: {
          authenticated: Boolean(session?.token),
          account: session?.account
            ? {
                username: session.account.username || session.account.email,
                balance: session.account.balance,
                status: session.account.status,
              }
            : null,
          clients: currentSummary,
          liveCliStates: liveStates,
          proxy: proxyStatus,
          fastMode: {
            speedMode: effectiveSpeedMode(fastMode),
            serviceTier: fastMode.serviceTier,
            catalogSpeedVariants: fastMode.catalogSpeedVariants ?? true,
            routeAstraToOnlyAstra: Boolean(fastMode.routeAstraToOnlyAstra),
            astraOnlyProviderId: fastMode.astraOnlyProviderId ?? null,
            ultraFastProviderId: fastMode.ultraFastProviderId ?? null,
            codexContextWindow: fastMode.codexContextWindow ?? null,
            codexAutoCompactTokenLimit: fastMode.codexAutoCompactTokenLimit ?? null,
          },
          directBypass: {
            enabled: bypass.config.enabled,
            mode: bypass.config.mode,
            interfaceName: bypass.config.interfaceName,
            dnsServers: bypass.config.dnsServers,
            bridgeRunning: bypass.bridgeRunning,
            selectedAdapter: bypass.selected?.name ?? null,
            error: bypass.error,
          },
          startupNetworkCheck: {
            status: netCheck.status,
            directOk: netCheck.direct?.ok ?? null,
            directLatencyMs: netCheck.direct?.latencyMs ?? null,
            directError: netCheck.direct?.error ?? null,
            proxyConfigured: netCheck.proxy?.configured ?? null,
            proxyOk: netCheck.proxy?.ok ?? null,
            proxyLatencyMs: netCheck.proxy?.latencyMs ?? null,
            proxyError: netCheck.proxy?.error ?? null,
            recommendation: netCheck.recommendation,
          },
          routesCount: routes.length,
          enabledRoutesCount: routes.filter(r => r.enabled).length,
          imageGen: { codexNativeReady: img.codexNative.ready, codexNativeEnabled: img.codexNative.enabled, defaultModel: img.config.defaultModel },
          backupsCount: backups.length,
        },
        summary: `已读取 ${all.length} 个供应商、本地代理（${proxyStatus.running ? '运行中' : '未启动'}）与网络直连状态`,
        mutated: false,
        topics: [],
      };
    }

    case 'list_providers': {
      const appType = typeof args.appType === 'string' ? v.appType.parse(args.appType) : undefined;
      const list = db.providers(appType).map(p => ({
        id: p.id,
        appType: p.appType,
        name: p.name,
        protocol: p.protocol,
        baseUrl: p.baseUrl,
        phuketGroupId: p.phuketGroupId ?? null,
        phuketGroupName: p.phuketGroupName ?? null,
        rateMultiplier: p.rateMultiplier ?? null,
        model: p.model ?? null,
        availableModels: (p.availableModels ?? []).slice(0, 20),
        isCurrent: p.isCurrent,
        inFailoverQueue: p.inFailoverQueue,
        lastTestOk: p.lastTestOk ?? null,
        lastLatencyMs: p.lastLatencyMs ?? null,
      }));
      return {
        output: { count: list.length, providers: list },
        summary: `找到 ${list.length} 个已保存供应商`,
        mutated: false,
        topics: [],
      };
    }

    case 'list_phuket_groups': {
      const token = db.state('phuketSession')?.token ?? null;
      const allowed = db.state('phuketSession')?.account.allowed_groups;
      let groups: PhuketGroup[];
      let live = true;
      try {
        groups = await phuket.getMergedGroups(token);
      } catch {
        groups = FALLBACK_PHUKET_GROUPS;
        live = false;
      }
      const client = typeof args.client === 'string' && args.client !== 'all' ? v.appType.parse(args.client) : null;
      const filtered = groups
        .filter(g => g.protocol && (!client || g.supportedAppTypes.includes(client)))
        .map(g => ({
          id: g.id,
          name: g.name,
          platform: g.platform,
          protocol: g.protocol,
          adapterCategory: g.adapterCategory,
          supportedAppTypes: g.supportedAppTypes,
          status: g.status,
          rateMultiplier: g.rate_multiplier,
          saleRate: g.pricing_offer?.enabled ? g.pricing_offer.sale_rate : null,
          canCreateKey: canCreateGroupKey(g, allowed),
          models: allowedGroupModels(g).slice(0, 15),
        }));
      return {
        output: { liveCatalog: live, count: filtered.length, groups: filtered },
        summary: `已查询 ${filtered.length} 个${live ? '在线' : '离线参考'}分组`,
        mutated: false,
        topics: [],
      };
    }

    case 'inspect_recent_errors': {
      const limit = typeof args.limit === 'number' ? Math.max(5, Math.min(60, Math.trunc(args.limit))) : 25;
      const { items, total } = db.logs(undefined, limit);
      const errors = items.filter(l => l.statusCode >= 400 || Boolean(l.error));
      const proxyStatus = proxy.getStatus();
      const liveStates = getLiveCliStates(db.providers(), proxyStatus).filter(s => s.warnings.length > 0);
      return {
        output: {
          totalLogs: total,
          inspected: items.length,
          errorCount: errors.length,
          proxyRunning: proxyStatus.running,
          proxyLastError: proxyStatus.lastError ?? null,
          takeover: proxyStatus.takeover,
          recentErrors: errors.slice(0, 12).map(l => ({
            createdAt: l.createdAt,
            appType: l.appType,
            providerName: l.providerName ?? null,
            model: l.effectiveModel || l.model,
            statusCode: l.statusCode,
            latencyMs: l.latencyMs,
            retryCount: l.retryCount ?? 0,
            failoverCount: l.failoverCount,
            error: l.error ? scrubAssistantText(l.error, secrets) : null,
          })),
          cliWarnings: liveStates.map(s => ({ appType: s.appType, warnings: s.warnings })),
          startupNetworkCheck: startupNetworkCheck.getResult().report,
        },
        summary: `检查近 ${items.length} 条代理日志，发现 ${errors.length} 条异常`,
        mutated: false,
        topics: [],
      };
    }

    case 'list_backups': {
      const appType = typeof args.appType === 'string' ? v.appType.parse(args.appType) : undefined;
      const list = db
        .backups()
        .filter(b => !appType || b.appType === appType)
        .slice(0, 15);
      return {
        output: { count: list.length, backups: list },
        summary: `找到 ${list.length} 条本地配置备份`,
        mutated: false,
        topics: [],
      };
    }

    case 'test_provider_connection': {
      const id = String(args.providerId ?? '').trim();
      if (!id) throw bad('缺少 providerId。');
      const p = db.provider(id);
      const res = await phuket.testProvider(p);
      return {
        output: {
          providerId: p.id,
          providerName: p.name,
          ok: res.ok,
          latencyMs: res.latencyMs,
          modelsCount: res.modelsCount,
          error: res.error ?? null,
        },
        summary: `${p.name} 测通${res.ok ? `成功（${res.latencyMs} ms，${res.modelsCount} 个模型）` : `失败：${res.error || '不可达'}`}`,
        mutated: false,
        topics: ['providers'],
      };
    }

    case 'configure_client_provider': {
      const appType = v.appType.parse(args.appType);
      const activate = args.activate !== false;
      const modelOverride = typeof args.model === 'string' && args.model.trim() ? args.model.trim() : undefined;
      const inFailoverQueue = typeof args.inFailoverQueue === 'boolean' ? args.inFailoverQueue : undefined;
      let provider: Provider;
      let actionDesc = '';

      if (typeof args.providerId === 'string' && args.providerId.trim()) {
        provider = db.provider(args.providerId.trim());
        if (provider.appType !== appType) throw conflict(`供应商「${provider.name}」属于 ${provider.appType}，不能直接用于 ${appType}。`);
        if (modelOverride || inFailoverQueue !== undefined || typeof args.name === 'string') {
          provider = db.updateProvider(provider.id, {
            ...(modelOverride ? { model: modelOverride } : {}),
            ...(inFailoverQueue !== undefined ? { inFailoverQueue } : {}),
            ...(typeof args.name === 'string' && args.name.trim() ? { name: args.name.trim() } : {}),
          });
        }
        actionDesc = `选择已有供应商「${provider.name}」`;
      } else if (typeof args.phuketGroupId === 'number' && Number.isInteger(args.phuketGroupId)) {
        const token = db.state('phuketSession')?.token ?? null;
        const group = await resolveGroupMetadata(phuket, token, args.phuketGroupId);
        if (!group || !group.protocol || !group.supportedAppTypes.includes(appType)) {
          throw bad(`分组 #${args.phuketGroupId} 不可用或不支持 ${appType} 客户端。`);
        }
        const existing = db.providers(appType).find(p => p.phuketGroupId === group.id);
        const models = allowedGroupModels(group);
        const protocol = appType === 'deepseek-harness' ? group.protocol : protocolForApp(appType);
        const chosenModel = modelOverride || existing?.model || pickRecommendedModel(models, protocol);
        if (existing && existing.apiKey?.trim() && typeof args.apiKey !== 'string') {
          provider = db.updateProvider(existing.id, {
            ...(modelOverride ? { model: modelOverride } : {}),
            ...(models.length ? { availableModels: models } : {}),
            ...(inFailoverQueue !== undefined ? { inFailoverQueue } : {}),
            ...(typeof args.name === 'string' && args.name.trim() ? { name: args.name.trim() } : {}),
          });
          actionDesc = `更新分组供应商「${provider.name}」`;
        } else {
          const acquired = await acquirePhuketGroupKey(db, phuket, token, group, {
            apiKey: typeof args.apiKey === 'string' ? args.apiKey.trim() : undefined,
            keyName: `phuket-switch-${appType}-${group.id}`,
          });
          const fields = {
            name: (typeof args.name === 'string' && args.name.trim()) || group.name,
            protocol,
            baseUrl: defaultBaseUrlForApp(appType, group),
            apiKey: acquired.key,
            phuketGroupId: group.id,
            phuketGroupName: group.name,
            phuketPlatform: group.platform,
            rateMultiplier: group.rate_multiplier,
            model: chosenModel,
            availableModels: models,
            ...(protocol === 'anthropic-messages' ? { claudeModelMap: buildSuggestedClaudeMap(models) } : {}),
            ...(inFailoverQueue !== undefined ? { inFailoverQueue } : {}),
          };
          provider = existing ? db.updateProvider(existing.id, fields) : db.createProvider({ ...fields, appType });
          actionDesc = `${existing ? '更新' : '新建'}「${provider.name}」（${acquired.keyName}）`;
        }
      } else if (typeof args.baseUrl === 'string' && typeof args.apiKey === 'string') {
        const baseUrl = args.baseUrl.trim();
        const apiKey = args.apiKey.trim();
        if (!httpBase(baseUrl)) throw bad('请输入有效的 HTTP/HTTPS 端点地址。');
        const protocol = protocolForApp(appType);
        provider = db.createProvider({
          appType,
          name: (typeof args.name === 'string' && args.name.trim()) || `${appType} 自定义供应商`,
          protocol,
          baseUrl,
          apiKey,
          ...(modelOverride ? { model: modelOverride } : {}),
          ...(inFailoverQueue !== undefined ? { inFailoverQueue } : {}),
        });
        actionDesc = `新建自定义供应商「${provider.name}」`;
      } else {
        throw bad('请提供 providerId、phuketGroupId 或自定义 baseUrl + apiKey。');
      }

      let system = null;
      if (activate) {
        system = applyProvider(db, provider, { proxyRoot: proxy.configRoot(appType) });
        provider = db.setCurrentProvider(appType, provider.id);
      }
      return {
        output: {
          provider: {
            id: provider.id,
            appType: provider.appType,
            name: provider.name,
            protocol: provider.protocol,
            baseUrl: provider.baseUrl,
            model: provider.model ?? null,
            isCurrent: provider.isCurrent,
          },
          activated: activate,
          system,
        },
        summary: `${actionDesc}${activate ? `，已激活并同步 ${appType} 配置` : ''}`,
        mutated: true,
        topics: ['providers', 'overview'],
      };
    }

    case 'configure_codex_options': {
      const notes: string[] = [];
      if (args.setupOnlyAstra === true) {
        const res = await setupDedicatedCodexGroup(runtime, 'astra', true);
        notes.push(`已绑定 Only astra（${res.providerName}）并开启 Codex 代理接管`);
      }
      if (args.setupUltraFast === true) {
        const res = await setupDedicatedCodexGroup(runtime, 'ultrafast', true);
        notes.push(`已绑定 UltraFast（${res.providerName}）`);
      }
      const prev = db.state('fastMode');
      const speedMode = (typeof args.speedMode === 'string' ? args.speedMode : effectiveSpeedMode(prev)) as SpeedMode;
      const candidate: GptFastConfig = normalizeFast({
        ...prev,
        speedMode,
        ...(args.catalogSpeedVariants !== undefined ? { catalogSpeedVariants: Boolean(args.catalogSpeedVariants) } : {}),
        ...(args.routeAstraToOnlyAstra !== undefined ? { routeAstraToOnlyAstra: Boolean(args.routeAstraToOnlyAstra) } : {}),
        ...(args.respectClientServiceTier !== undefined ? { respectClientServiceTier: Boolean(args.respectClientServiceTier) } : {}),
        ...(args.codexContextWindow !== undefined ? { codexContextWindow: args.codexContextWindow as number | null } : {}),
        ...(args.codexAutoCompactTokenLimit !== undefined ? { codexAutoCompactTokenLimit: args.codexAutoCompactTokenLimit as number | null } : {}),
      });
      const validated = v.fast.parse(candidate);
      const current = db.current('codex');
      const applyNow = args.applyToCodex !== false && Boolean(current) && !isCodexOfficial();
      const proxyRoot = proxy.configRoot('codex');
      const system = current && applyNow ? applyProvider(db, current, { fast: validated, proxyRoot }) : null;
      db.transaction(() => {
        if (current?.codexFastConfig) {
          db.updateProvider(current.id, {
            codexFastConfig: {
              ...current.codexFastConfig,
              ...(args.speedMode !== undefined ? { speedMode: validated.speedMode, enabled: validated.enabled, serviceTier: validated.serviceTier } : {}),
              ...(args.codexContextWindow !== undefined ? { codexContextWindow: validated.codexContextWindow } : {}),
              ...(args.codexAutoCompactTokenLimit !== undefined ? { codexAutoCompactTokenLimit: validated.codexAutoCompactTokenLimit } : {}),
              ...(args.routeAstraToOnlyAstra !== undefined ? { routeAstraToOnlyAstra: validated.routeAstraToOnlyAstra } : {}),
              ...(args.catalogSpeedVariants !== undefined ? { catalogSpeedVariants: validated.catalogSpeedVariants } : {}),
            },
          });
        }
        db.setState('fastMode', validated);
        db.setState('settings', { ...db.state('settings'), defaultGptFastConfig: validated });
      });
      if (args.speedMode) notes.push(`速度模式=${speedMode}`);
      if (args.codexContextWindow !== undefined) {
        notes.push(`上下文=${validated.codexContextWindow ? `${Math.round(validated.codexContextWindow / 1000)}K` : '默认'}`);
      }
      if (args.codexAutoCompactTokenLimit !== undefined) {
        notes.push(`自动压缩=${validated.codexAutoCompactTokenLimit ? `${Math.round(validated.codexAutoCompactTokenLimit / 1000)}K` : '默认'}`);
      }
      return {
        output: { fastMode: validated, appliedToCodex: applyNow, system },
        summary: notes.length ? `已更新 Codex 设置（${notes.join('，')}）` : '已更新 Codex 全局速度与上下文设置',
        mutated: true,
        topics: ['fast', 'overview', 'providers', 'proxy'],
      };
    }

    case 'configure_proxy': {
      const notes: string[] = [];
      const currentSettings = db.state('proxySettings');
      const patchSettings = {
        ...currentSettings,
        ...(typeof args.failoverEnabled === 'boolean' ? { failoverEnabled: args.failoverEnabled } : {}),
        ...(typeof args.autoRetryCount === 'number' ? { autoRetryCount: args.autoRetryCount } : {}),
        ...(typeof args.requestTimeoutMs === 'number' ? { requestTimeoutMs: args.requestTimeoutMs } : {}),
        ...(typeof args.openaiWebSocket === 'boolean' ? { openaiWebSocket: args.openaiWebSocket } : {}),
        ...(typeof args.mediaBridgeEnabled === 'boolean' ? { mediaBridgeEnabled: args.mediaBridgeEnabled } : {}),
        ...(args.videoBridgeMode === 'client' || args.videoBridgeMode === 'server' ? { videoBridgeMode: args.videoBridgeMode } : {}),
      };
      const settingsChanged = JSON.stringify(patchSettings) !== JSON.stringify(currentSettings);
      if (settingsChanged) {
        await proxy.updateSettings(v.proxySettings.parse(patchSettings));
        notes.push('已更新代理参数');
      }
      if (args.lifecycle === 'restart') {
        await proxy.stop();
        await proxy.start();
        notes.push('已重启本地代理');
      } else if (args.lifecycle === 'start') {
        await proxy.start();
        notes.push('已启动本地代理');
      } else if (args.lifecycle === 'stop') {
        await proxy.stop();
        notes.push('已停止本地代理');
      }
      const takeoverObj = isRecord(args.takeover) ? args.takeover : null;
      if (takeoverObj) {
        for (const [k, val] of Object.entries(takeoverObj)) {
          if (typeof val !== 'boolean') continue;
          const targetApp = v.appType.parse(k);
          await proxy.takeover(targetApp, val);
          notes.push(`${val ? '开启' : '关闭'} ${targetApp} 接管`);
        }
      }
      const status = proxy.getStatus();
      return {
        output: { status },
        summary: notes.length ? notes.join('，') : `本地代理当前${status.running ? '运行中' : '未启动'}`,
        mutated: notes.length > 0,
        topics: ['proxy', 'overview'],
      };
    }

    case 'configure_direct_bypass': {
      const patch = v.updateDirectBypass.parse({
        ...(typeof args.enabled === 'boolean' ? { enabled: args.enabled } : {}),
        ...(args.mode === 'physical-nic' || args.mode === 'skip-proxy' ? { mode: args.mode as DirectBypassMode } : {}),
        ...(typeof args.interfaceName === 'string' ? { interfaceName: args.interfaceName } : {}),
        ...(Array.isArray(args.dnsServers) ? { dnsServers: args.dnsServers.map(String) } : {}),
      });
      const status = await directBypass.updateConfig(patch);
      return {
        output: {
          enabled: status.config.enabled,
          mode: status.config.mode,
          interfaceName: status.config.interfaceName,
          dnsServers: status.config.dnsServers,
          bridgeRunning: status.bridgeRunning,
          selectedAdapter: status.selected?.name ?? null,
          error: status.error,
        },
        summary: `网络直连已${status.config.enabled ? `开启（${status.config.mode === 'physical-nic' ? '物理网卡直连' : '跳过代理直连'}）` : '关闭'}`,
        mutated: true,
        topics: ['directBypass', 'overview'],
      };
    }

    case 'configure_cross_protocol_routes': {
      const notes: string[] = [];
      let addedCount = 0;
      if (typeof args.autoPopulate === 'string') {
        const sourceClient = args.autoPopulate as 'all' | 'claude' | 'codex';
        const result = db.transaction(() => {
          const rules = [...db.state('modelRoutes')];
          const initial = rules.length;
          const covered = new Set(rules.map(r => `${r.sourceClient}:${r.sourceModel}`));
          for (const p of db.providers()) {
            if (p.protocol === 'gemini-native') continue;
            const client: RouteSourceClient = p.protocol === 'anthropic-messages' ? 'codex' : 'claude';
            if (sourceClient !== 'all' && sourceClient !== client) continue;
            for (const model of providerModelNames(p)) {
              const key = `${client}:${model}`;
              if (!MODEL_SLUG.test(model) || covered.has(key)) continue;
              rules.push({ id: randomUUID(), enabled: true, sourceClient: client, sourceModel: model, targetProviderId: p.id, targetModel: model });
              covered.add(key);
            }
          }
          db.setState('modelRoutes', rules);
          return rules.length - initial;
        });
        addedCount = result;
        notes.push(`自动补充 ${addedCount} 条跨协议路由`);
      }
      if (isRecord(args.upsertRule)) {
        const r = args.upsertRule;
        const sourceClient = String(r.sourceClient) as RouteSourceClient;
        const sourceModel = String(r.sourceModel).trim();
        const targetProviderId = String(r.targetProviderId).trim();
        const targetModel = String(r.targetModel).trim();
        const targetProvider = db.provider(targetProviderId);
        if (sourceClient !== 'deepseek-harness' && targetProvider.protocol === 'gemini-native') {
          throw bad('Gemini 原生供应商不支持跨协议翻译，请选择 Claude 或 GPT 供应商。');
        }
        const rules: ModelRouteRule[] = [...db.state('modelRoutes')];
        const idx = rules.findIndex(item => item.sourceClient === sourceClient && item.sourceModel === sourceModel);
        const nextRule: ModelRouteRule = {
          id: idx >= 0 ? rules[idx].id : randomUUID(),
          enabled: r.enabled !== false,
          sourceClient,
          sourceModel,
          targetProviderId,
          targetModel,
          ...(typeof r.note === 'string' ? { note: r.note } : {}),
        };
        if (idx >= 0) rules[idx] = nextRule;
        else rules.push(nextRule);
        db.setState('modelRoutes', rules);
        notes.push(`已保存路由 ${sourceClient}:${sourceModel} → ${targetProvider.name}/${targetModel}`);
      }
      let catalogSynced = false;
      if (args.syncCodexCatalog === true) {
        if (!db.state('proxyTakeover').codex && db.current('codex')) {
          await proxy.takeover('codex', true);
          notes.push('已自动开启 Codex 代理接管');
        }
        if (db.current('codex') && db.state('proxyTakeover').codex) {
          syncCodexCatalog(db);
          catalogSynced = true;
          notes.push('已同步跨协议模型到 Codex 目录');
        }
      }
      const allRules = db.state('modelRoutes');
      return {
        output: { totalRules: allRules.length, addedCount, catalogSynced },
        summary: notes.length ? notes.join('，') : `当前共有 ${allRules.length} 条跨协议路由`,
        mutated: notes.length > 0,
        topics: ['routes', 'proxy', 'overview'],
      };
    }

    case 'configure_codex_image_gen': {
      const token = db.state('phuketSession')?.token ?? null;
      const codexNative = args.codexNative !== false;
      const targets = Array.isArray(args.targets)
        ? (args.targets.filter(t => t === 'codex' || t === 'claude') as ('codex' | 'claude')[])
        : [];
      const res = await applyImagePrompt(db, phuket, proxy, token, {
        codexNative,
        targets,
        ...(typeof args.defaultModel === 'string' && args.defaultModel.trim() ? { defaultModel: args.defaultModel.trim() } : {}),
      });
      return {
        output: {
          codexNativeReady: res.status.codexNative.ready,
          defaultModel: res.status.config.defaultModel,
          changedPaths: res.system.changedPaths,
        },
        summary: `已配置生图接入（默认模型 ${res.status.config.defaultModel}${res.status.codexNative.ready ? '，Codex 原生生图就绪' : ''}）`,
        mutated: true,
        topics: ['imagePrompt', 'proxy', 'overview'],
      };
    }

    case 'refresh_provider_models': {
      const providerId = typeof args.providerId === 'string' && args.providerId.trim() ? args.providerId.trim() : undefined;
      const res = await phuket.refreshProviderModels(providerId ? { providerId } : {});
      if (res.updatedIds.size) {
        try { refreshCodexCatalogIfAffected(db, res.updatedIds); } catch { /* ignore catalog I/O errors */ }
      }
      return {
        output: { updatedCount: res.updatedIds.size, addedModels: res.addedModels, errors: res.errors },
        summary: `已刷新模型列表（更新 ${res.updatedIds.size} 个供应商，新增 ${res.addedModels.length} 个模型）`,
        mutated: res.updatedIds.size > 0,
        topics: ['providers', 'overview'],
      };
    }

    case 'run_network_diagnosis': {
      const result = await startupNetworkCheck.run({});
      return {
        output: { report: result.report },
        summary: result.recommendation?.title || '已完成直连与代理双路网络检测',
        mutated: false,
        topics: ['startupNetwork'],
      };
    }

    case 'repair_proxy_or_takeover': {
      const strategy = args.strategy === 'disable_takeover' ? 'disable_takeover' : 'restart_proxy';
      if (strategy === 'restart_proxy') {
        await proxy.stop();
        const status = await proxy.start();
        return {
          output: { strategy, status },
          summary: `已重启本地代理（${status.baseUrl || `127.0.0.1:${status.settings.port}`}）`,
          mutated: true,
          topics: ['proxy', 'overview'],
        };
      }
      const targetApps: AppType[] =
        typeof args.appType === 'string'
          ? [v.appType.parse(args.appType)]
          : (Object.entries(db.state('proxyTakeover'))
              .filter(([, enabled]) => enabled)
              .map(([k]) => canonicalApp(k as AppType)) as AppType[]);
      const unique = [...new Set(targetApps)];
      const disabled: AppType[] = [];
      for (const app of unique) {
        await proxy.takeover(app, false);
        disabled.push(app);
      }
      return {
        output: { strategy, disabled, status: proxy.getStatus() },
        summary: disabled.length ? `已解除 ${disabled.join('、')} 的代理接管并恢复直连配置` : '当前没有开启中的代理接管',
        mutated: disabled.length > 0,
        topics: ['proxy', 'overview'],
      };
    }

    case 'failover_to_healthy_provider': {
      const appType = v.appType.parse(args.appType);
      const preferDifferent = args.preferDifferentFromCurrent !== false;
      const all = db.providers(appType);
      if (!all.length) throw conflict(`${appType} 尚未配置任何供应商。`);
      const ordered = [...all].sort((a, b) => {
        if (preferDifferent && a.isCurrent !== b.isCurrent) return a.isCurrent ? 1 : -1;
        return Number(b.inFailoverQueue) - Number(a.inFailoverQueue) || a.priority - b.priority;
      });
      const tested: { id: string; name: string; ok: boolean; latencyMs: number; error?: string }[] = [];
      for (const p of ordered.slice(0, 6)) {
        const res = await phuket.testProvider(p);
        tested.push({ id: p.id, name: p.name, ok: res.ok, latencyMs: res.latencyMs, ...(res.error ? { error: res.error } : {}) });
        if (res.ok) {
          const system = applyProvider(db, p, { proxyRoot: proxy.configRoot(appType) });
          db.setCurrentProvider(appType, p.id);
          return {
            output: { switchedTo: { id: p.id, name: p.name, latencyMs: res.latencyMs }, tested, system },
            summary: `已探测并切换到健康供应商「${p.name}」（${res.latencyMs} ms）`,
            mutated: true,
            topics: ['providers', 'overview'],
          };
        }
      }
      return {
        output: { switchedTo: null, tested },
        summary: `已测试 ${tested.length} 个 ${appType} 供应商，目前均不可达`,
        mutated: false,
        topics: ['providers'],
      };
    }

    case 'restore_config_backup': {
      let id = typeof args.backupId === 'string' && args.backupId.trim() ? args.backupId.trim() : '';
      if (!id) {
        const appFilter = typeof args.latestForApp === 'string' ? v.appType.parse(args.latestForApp) : undefined;
        const latest = db.backups().find(b => !appFilter || b.appType === appFilter);
        if (!latest) throw conflict('没有找到可恢复的配置备份。');
        id = latest.id;
      }
      const system = restoreBackup(db, id);
      return {
        output: { backupId: id, system },
        summary: `已恢复配置备份（写入 ${system.changedPaths.length} 个文件）`,
        mutated: true,
        topics: ['backups', 'overview'],
      };
    }

    default:
      throw bad(`未知工具：${name}`);
  }
}

// ── Multi-Protocol LLM Wire Layer ────────────────────────────────────────────

function buildSystemPrompt(mode: 'auto' | 'configure' | 'rescue'): string {
  const modeHint =
    mode === 'rescue'
      ? '当前处于【故障救急模式】：请优先排查报错日志、代理接管异常、网络直连/系统代理状态与可用供应商，直接执行安全修复并确认恢复结果。'
      : mode === 'configure'
        ? '当前处于【自动配置模式】：请理解用户的大白话需求，先检查现有配置，直接调用工具完成配置与同步，无需让用户自己去点界面。'
        : '请根据用户的话自动判断是配置需求还是故障救急需求：需要查就先查，能直接配好或修好就直接调用工具完成。';
  return [
    '你是 Phuket Switch 内置的「AI 自动配置与救急助手」（轻量内置 Harness）。',
    '你的职责是听懂用户的日常大白话，调用内置工具自动完成客户端配置、模型/分组切换、代理接管、Codex 上下文/速度设置、跨协议路由、生图接入、网络直连以及故障救急。',
    modeHint,
    '核心工作准则：',
    '1. 修改前先调用 inspect_workspace_state / list_providers / list_phuket_groups / inspect_recent_errors 掌握真实状态，绝不凭空编造 providerId、groupId 或模型名。',
    '2. 凡是能通过工具自动完成的配置或修复，请直接执行，不要只输出教程让用户手动点。所有变更均由用户确认后执行，以工具返回为准。',
    '3. 当用户说「连不上 / 报错 / 504 / 不能用 / 救急」时，请按顺序排查：近期错误日志 -> 本地代理与接管状态 -> 双路网络检测与 DNS 检查 -> 供应商连通性，然后自动修复（例如开启/关闭直连、重启代理、解除故障接管、切换到健康供应商或恢复备份）。',
    '4. 常见需求速查：',
    '   - 便宜好用的 GPT Astra：可推荐 Only astra（gid=155）配合代理接管；高速可用 UltraFast（gid=153）或 Fast 模式；',
    '   - Codex 上下文设置：使用 configure_codex_options 的 codexContextWindow 与 codexAutoCompactTokenLimit（自动压缩阈值必须小于上下文窗口）；',
    '   - 跨协议使用（例如在 Codex 用 Claude 模型或在 Claude Code 用 GPT）：使用 configure_cross_protocol_routes（autoPopulate + syncCodexCatalog）；',
    '   - 国内网络代理不稳定或直连更快：先跑 run_network_diagnosis，再按建议调用 configure_direct_bypass。',
    '5. 严禁输出任何原始 API 密钥或登录 Token。回复保持简洁、有条理、通俗易懂，最后清晰列出「做了什么改动」以及「是否需要重启对应 CLI 生效」。',
  ].join('\n');
}

async function readTextBounded(res: Response, maxBytes = 2 * 1024 * 1024): Promise<string> {
  const reader = res.body?.getReader();
  if (!reader) return '';
  const chunks: Uint8Array[] = [];
  let size = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      size += value.length;
      if (size > maxBytes) {
        await reader.cancel();
        break;
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  return Buffer.concat(chunks, Math.min(size, maxBytes)).toString('utf8');
}

function parseToolArgs(raw: unknown): Record<string, unknown> {
  if (isRecord(raw)) return raw;
  if (typeof raw !== 'string' || !raw.trim()) return {};
  try {
    const parsed = JSON.parse(raw);
    return isRecord(parsed) ? parsed : {};
  } catch {
    return {};
  }
}

function extractUpstreamErrorMessage(rawText: string, status: number): string {
  try {
    const parsed = own(JSON.parse(rawText));
    const err = own(parsed.error ?? parsed.response?.error);
    const msg = err.message ?? parsed.message ?? parsed.detail;
    if (typeof msg === 'string' && msg.trim()) return msg.trim();
  } catch {
    // Plain text error body.
  }
  const trimmed = rawText.trim();
  return trimmed ? trimmed.slice(0, 300) : `上游接口返回 HTTP ${status}`;
}

class AssistantUpstreamError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
  ) {
    super(message);
  }
}

function classifyUpstreamFailure(status: number, rawMessage: string): AssistantUpstreamError {
  const lower = rawMessage.toLowerCase();
  if (status === 402 || (status === 403 && /balance|insufficient|credit|quota|余额/i.test(lower))) {
    return new AssistantUpstreamError(status, 'INSUFFICIENT_BALANCE', `当前模型账户余额或额度不足（HTTP ${status}）：${rawMessage}`);
  }
  if (status === 401 || status === 403) {
    return new AssistantUpstreamError(status, 'AUTH_ERROR', `模型鉴权失败（HTTP ${status}），请检查 API 密钥或分组权限：${rawMessage}`);
  }
  if (status === 429) {
    return new AssistantUpstreamError(status, 'RATE_LIMITED', `模型请求触发限流（HTTP 429），请稍后重试或切换其他模型：${rawMessage}`);
  }
  return new AssistantUpstreamError(status, `UPSTREAM_HTTP_${status}`, `模型服务返回 HTTP ${status}：${rawMessage}`);
}

function parseResponsesSse(sseText: string): Record<string, unknown> {
  let completed: Record<string, unknown> | null = null;
  const outputItems: unknown[] = [];
  const deltas: string[] = [];
  for (const frame of sseText.split(/\r?\n\r?\n/)) {
    const dataLines = frame
      .split(/\r?\n/)
      .filter(line => line.startsWith('data:'))
      .map(line => line.slice(5).trim());
    if (!dataLines.length) continue;
    const raw = dataLines.join('\n');
    if (raw === '[DONE]') continue;
    let payload: unknown;
    try { payload = JSON.parse(raw); } catch { continue; }
    const v = own(payload);
    if (v.type === 'error' || v.type === 'response.failed') {
      const err = own(v.error ?? own(v.response).error);
      const msg = typeof err.message === 'string' ? err.message : '上游 Responses 流返回失败。';
      throw new AssistantUpstreamError(502, 'UPSTREAM_STREAM_ERROR', msg);
    }
    if (v.type === 'response.completed' && isRecord(v.response)) {
      completed = v.response;
    } else if (v.type === 'response.output_item.done' && isRecord(v.item)) {
      outputItems.push(v.item);
    } else if (v.type === 'response.output_text.delta' && typeof v.delta === 'string') {
      deltas.push(v.delta);
    }
  }
  if (completed) return completed;
  return {
    output: outputItems.length ? outputItems : [{ type: 'message', role: 'assistant', content: [{ type: 'output_text', text: deltas.join('') }] }],
  };
}

function parseChatCompletionsSse(sseText: string): Record<string, unknown> {
  let content = '';
  let reasoning = '';
  const calls = new Map<number, { id: string; type: 'function'; function: { name: string; arguments: string } }>();
  let usage: Record<string, unknown> | undefined;
  for (const frame of sseText.split(/\r?\n\r?\n/)) {
    const dataLines = frame
      .split(/\r?\n/)
      .filter(line => line.startsWith('data:'))
      .map(line => line.slice(5).trim());
    if (!dataLines.length) continue;
    const raw = dataLines.join('\n');
    if (raw === '[DONE]') continue;
    let payload: unknown;
    try { payload = JSON.parse(raw); } catch { continue; }
    const obj = own(payload);
    if (isRecord(obj.usage)) usage = obj.usage;
    const choice = Array.isArray(obj.choices) ? own(obj.choices[0]) : {};
    const delta = own(choice.delta);
    if (typeof delta.content === 'string') content += delta.content;
    if (typeof delta.reasoning_content === 'string') reasoning += delta.reasoning_content;
    if (Array.isArray(delta.tool_calls)) {
      for (const tc of delta.tool_calls) {
        const t = own(tc);
        const idx = typeof t.index === 'number' ? t.index : calls.size;
        const cur = calls.get(idx) ?? { id: `call_${idx}`, type: 'function' as const, function: { name: '', arguments: '' } };
        if (typeof t.id === 'string' && t.id) cur.id = t.id;
        const fn = own(t.function);
        if (typeof fn.name === 'string') cur.function.name += fn.name;
        if (typeof fn.arguments === 'string') cur.function.arguments += fn.arguments;
        calls.set(idx, cur);
      }
    }
  }
  return {
    choices: [
      {
        message: {
          role: 'assistant',
          content,
          ...(reasoning ? { reasoning_content: reasoning } : {}),
          ...(calls.size ? { tool_calls: [...calls.entries()].sort((a, b) => a[0] - b[0]).map(([, v]) => v) } : {}),
        },
      },
    ],
    ...(usage ? { usage } : {}),
  };
}

async function assistantFetch(
  endpoint: string,
  init: RequestInit & { signal: AbortSignal },
  injectedFetch?: typeof fetch,
): Promise<Response> {
  return adaptiveFetch(endpoint, init, injectedFetch ?? fetch, injectedFetch ? async () => undefined : undefined);
}

async function callCompletionsTurn(
  target: ResolvedExecutionTarget,
  messages: Record<string, unknown>[],
  injectedFetch: typeof fetch | undefined,
  signal: AbortSignal,
): Promise<LlmTurnResult> {
  const endpoint = `${normalizeV1Base(target.baseUrl)}/chat/completions`;
  const headers: Record<string, string> = {
    'content-type': 'application/json',
    Authorization: `Bearer ${target.apiKey}`,
  };
  const body = {
    model: target.model,
    messages,
    tools: TOOL_DEFS.map(t => ({
      type: 'function',
      function: { name: t.name, description: t.description, parameters: t.parameters },
    })),
    tool_choice: 'auto',
    temperature: 0.2,
    stream: false,
  };
  const res = await assistantFetch(endpoint, { method: 'POST', headers, body: JSON.stringify(body), signal, redirect: 'error' }, injectedFetch);
  const rawText = await readTextBounded(res);
  if (!res.ok) throw classifyUpstreamFailure(res.status, extractUpstreamErrorMessage(rawText, res.status));
  const payload = /text\/event-stream/i.test(res.headers.get('content-type') ?? '')
    ? parseChatCompletionsSse(rawText)
    : own(JSON.parse(rawText));
  const choice = Array.isArray(payload.choices) ? own(payload.choices[0]) : {};
  const msg = own(choice.message);
  const text =
    typeof msg.content === 'string'
      ? msg.content
      : Array.isArray(msg.content)
        ? msg.content.map((p: any) => (typeof p?.text === 'string' ? p.text : '')).join('')
        : '';
  const reasoningContent = typeof msg.reasoning_content === 'string' ? msg.reasoning_content : undefined;
  const toolCalls: LlmToolCall[] = Array.isArray(msg.tool_calls)
    ? msg.tool_calls
        .map((tc: any, i: number) => ({
          id: typeof tc?.id === 'string' && tc.id ? tc.id : `call_${i}_${randomUUID().slice(0, 8)}`,
          name: typeof tc?.function?.name === 'string' ? tc.function.name : '',
          args: parseToolArgs(tc?.function?.arguments),
        }))
        .filter((tc: LlmToolCall) => Boolean(tc.name))
    : [];
  const usage = own(payload.usage);
  return {
    text,
    ...(reasoningContent !== undefined ? { reasoningContent } : {}),
    toolCalls,
    inputTokens: typeof usage.prompt_tokens === 'number' ? usage.prompt_tokens : null,
    outputTokens: typeof usage.completion_tokens === 'number' ? usage.completion_tokens : null,
  };
}

async function callResponsesTurn(
  target: ResolvedExecutionTarget,
  instructions: string,
  input: unknown[],
  injectedFetch: typeof fetch | undefined,
  signal: AbortSignal,
): Promise<LlmTurnResult> {
  const endpoint = `${normalizeV1Base(target.baseUrl)}/responses`;
  const headers: Record<string, string> = {
    'content-type': 'application/json',
    Authorization: `Bearer ${target.apiKey}`,
  };
  const body = withPhuketResponsesIdentity(
    {
      model: target.model,
      instructions,
      input,
      tools: TOOL_DEFS.map(t => ({
        type: 'function',
        name: t.name,
        description: t.description,
        parameters: t.parameters,
      })),
      tool_choice: 'auto',
      store: false,
      stream: true,
    },
    endpoint,
  );
  const res = await assistantFetch(endpoint, { method: 'POST', headers, body: JSON.stringify(body), signal, redirect: 'error' }, injectedFetch);
  const rawText = await readTextBounded(res);
  if (!res.ok) throw classifyUpstreamFailure(res.status, extractUpstreamErrorMessage(rawText, res.status));
  const payload = /text\/event-stream/i.test(res.headers.get('content-type') ?? '')
    ? parseResponsesSse(rawText)
    : own(JSON.parse(rawText));
  const output = Array.isArray(payload.output) ? payload.output : [];
  const textParts: string[] = [];
  const toolCalls: LlmToolCall[] = [];
  const rawResponsesItems: unknown[] = [];
  for (const item of output) {
    const it = own(item);
    if (it.type === 'function_call' && typeof it.name === 'string') {
      const callId = typeof it.call_id === 'string' && it.call_id ? it.call_id : `call_${randomUUID().slice(0, 8)}`;
      const argsStr = typeof it.arguments === 'string' ? it.arguments : JSON.stringify(it.arguments ?? {});
      toolCalls.push({ id: callId, name: it.name, args: parseToolArgs(argsStr) });
      rawResponsesItems.push({ type: 'function_call', call_id: callId, name: it.name, arguments: argsStr });
    } else if (it.type === 'message' && Array.isArray(it.content)) {
      const itemTexts: string[] = [];
      for (const c of it.content) {
        const part = own(c);
        if ((part.type === 'output_text' || part.type === 'text') && typeof part.text === 'string') {
          itemTexts.push(part.text);
          textParts.push(part.text);
        }
      }
      rawResponsesItems.push({ role: 'assistant', content: itemTexts.join('') });
    }
  }
  const usage = own(payload.usage);
  return {
    text: textParts.join(''),
    toolCalls,
    rawResponsesItems,
    inputTokens: typeof usage.input_tokens === 'number' ? usage.input_tokens : null,
    outputTokens: typeof usage.output_tokens === 'number' ? usage.output_tokens : null,
  };
}

async function callAnthropicTurn(
  target: ResolvedExecutionTarget,
  system: string,
  messages: Record<string, unknown>[],
  injectedFetch: typeof fetch | undefined,
  signal: AbortSignal,
): Promise<LlmTurnResult> {
  const endpoint = `${normalizeV1Base(target.baseUrl)}/messages`;
  const headers: Record<string, string> = {
    'content-type': 'application/json',
    'x-api-key': target.apiKey,
    Authorization: `Bearer ${target.apiKey}`,
    'anthropic-version': '2023-06-01',
    'user-agent': 'claude-cli/2.1.0',
  };
  const body = {
    model: target.model,
    system,
    max_tokens: 4096,
    messages,
    tools: TOOL_DEFS.map(t => ({
      name: t.name,
      description: t.description,
      input_schema: t.parameters,
    })),
  };
  const res = await assistantFetch(endpoint, { method: 'POST', headers, body: JSON.stringify(body), signal, redirect: 'error' }, injectedFetch);
  const rawText = await readTextBounded(res);
  if (!res.ok) throw classifyUpstreamFailure(res.status, extractUpstreamErrorMessage(rawText, res.status));
  const payload = own(JSON.parse(rawText));
  const content = Array.isArray(payload.content) ? payload.content : [];
  const texts: string[] = [];
  const toolCalls: LlmToolCall[] = [];
  for (const block of content) {
    const b = own(block);
    if (b.type === 'text' && typeof b.text === 'string') texts.push(b.text);
    if (b.type === 'tool_use' && typeof b.name === 'string') {
      toolCalls.push({
        id: typeof b.id === 'string' && b.id ? b.id : `toolu_${randomUUID().slice(0, 8)}`,
        name: b.name,
        args: parseToolArgs(b.input),
      });
    }
  }
  const usage = own(payload.usage);
  return {
    text: texts.join('\n'),
    toolCalls,
    rawAnthropicBlocks: content,
    inputTokens: typeof usage.input_tokens === 'number' ? usage.input_tokens : null,
    outputTokens: typeof usage.output_tokens === 'number' ? usage.output_tokens : null,
  };
}

function sanitizeGeminiSchema(schema: unknown): unknown {
  if (Array.isArray(schema)) return schema.map(sanitizeGeminiSchema);
  if (!isRecord(schema)) return schema;
  const out: Record<string, unknown> = {};
  for (const [k, val] of Object.entries(schema)) {
    if (k === 'additionalProperties') continue;
    if (k === 'type' && Array.isArray(val)) {
      const nonNull = val.find(x => x !== 'null') ?? 'string';
      out.type = nonNull;
      if (val.includes('null')) out.nullable = true;
      continue;
    }
    out[k] = sanitizeGeminiSchema(val);
  }
  return out;
}

async function callGeminiTurn(
  target: ResolvedExecutionTarget,
  system: string,
  contents: Record<string, unknown>[],
  injectedFetch: typeof fetch | undefined,
  signal: AbortSignal,
): Promise<LlmTurnResult> {
  const endpoint = `${stripV1Beta(target.baseUrl)}/v1beta/models/${encodeURIComponent(target.model)}:generateContent`;
  const headers: Record<string, string> = {
    'content-type': 'application/json',
    'x-goog-api-key': target.apiKey,
    Authorization: `Bearer ${target.apiKey}`,
  };
  const body = {
    systemInstruction: { parts: [{ text: system }] },
    contents,
    tools: [
      {
        functionDeclarations: TOOL_DEFS.map(t => ({
          name: t.name,
          description: t.description,
          parameters: sanitizeGeminiSchema(t.parameters),
        })),
      },
    ],
    generationConfig: { temperature: 0.2, maxOutputTokens: 4096 },
  };
  const res = await assistantFetch(endpoint, { method: 'POST', headers, body: JSON.stringify(body), signal, redirect: 'error' }, injectedFetch);
  const rawText = await readTextBounded(res);
  if (!res.ok) throw classifyUpstreamFailure(res.status, extractUpstreamErrorMessage(rawText, res.status));
  const payload = own(JSON.parse(rawText));
  const candidate = Array.isArray(payload.candidates) ? own(payload.candidates[0]) : {};
  const parts = Array.isArray(own(candidate.content).parts) ? (own(candidate.content).parts as unknown[]) : [];
  const texts: string[] = [];
  const toolCalls: LlmToolCall[] = [];
  for (const part of parts) {
    const p = own(part);
    if (typeof p.text === 'string') texts.push(p.text);
    if (isRecord(p.functionCall) && typeof p.functionCall.name === 'string') {
      toolCalls.push({
        id: `gem_${randomUUID().slice(0, 8)}`,
        name: p.functionCall.name,
        args: parseToolArgs(p.functionCall.args),
      });
    }
  }
  const usage = own(payload.usageMetadata);
  return {
    text: texts.join('\n'),
    toolCalls,
    rawGeminiParts: parts,
    inputTokens: typeof usage.promptTokenCount === 'number' ? usage.promptTokenCount : null,
    outputTokens: typeof usage.candidatesTokenCount === 'number' ? usage.candidatesTokenCount : null,
  };
}

// ── Main Chat Agentic Harness Entrypoint ─────────────────────────────────────

// 仅可直接调用只读工具。变更由后端保存原始参数，前端只提交一次性确认编号。
const readOnlyTools = new Set([
  'inspect_workspace_state', 'list_providers', 'list_phuket_groups', 'inspect_recent_errors',
  'list_backups', 'test_provider_connection', 'run_network_diagnosis',
]);
type ChatFlow = AsyncGenerator<AssistantChatResponse, AssistantChatResponse, boolean>;
type PendingChange = { flow: ChatFlow; timer: NodeJS.Timeout };
const pendingChanges = new WeakMap<SwitchDb, Map<string, PendingChange>>();

function describeChange(tc: LlmToolCall, secrets: string[]) {
  const detail = JSON.stringify(tc.args, (key, value) => {
    if (/key|authorization|password|credential|cookie|^token$/i.test(key) && !/^(?:phuketKeyId|autoCreatePhuketKey)$/i.test(key)) return '[已隐藏]';
    if (/url/i.test(key) && typeof value === 'string') {
      try { return new URL(value).origin; } catch { return '[地址无效]'; }
    }
    return value;
  });
  const hint = tc.name === 'configure_client_provider' || tc.name === 'configure_codex_image_gen' ||
    tc.name === 'configure_codex_options' ? '（可能绑定或新建密钥并写入客户端）' : '';
  return scrubAssistantText((TOOL_LABEL.get(tc.name) ?? tc.name) + hint + ' ' + detail, secrets);
}

async function advanceChat(runtime: AssistantRuntime, flow: ChatFlow, decision?: boolean) {
  const result = decision === undefined ? await flow.next() : await flow.next(decision);
  if (result.done) return result.value;
  const pending = pendingChanges.get(runtime.db) ?? new Map<string, PendingChange>();
  const id = result.value.approval!.id;
  if (pending.size >= 8) throw conflict('待确认的请求过多，请先处理已有的配置预览。');
  const timer = setTimeout(() => pending.delete(id), 120_000).unref();
  pending.set(id, { flow, timer });
  pendingChanges.set(runtime.db, pending);
  return result.value;
}

export function runAssistantChat(runtime: AssistantRuntime, req: AssistantChatRequest) {
  return advanceChat(runtime, chatFlow(runtime, req));
}

export function decideAssistantAction(runtime: AssistantRuntime, req: { id: string; approved: boolean }) {
  const pending = pendingChanges.get(runtime.db);
  const action = pending?.get(req.id);
  if (!pending || !action) throw conflict('这次操作已取消、已确认或已过期，请重新发起。');
  pending.delete(req.id);
  clearTimeout(action.timer);
  return advanceChat(runtime, action.flow, req.approved);
}

async function* chatFlow(runtime: AssistantRuntime, req: AssistantChatRequest): ChatFlow {
  const { db, phuket } = runtime;
  const send = runtime.fetch;
  const mode = req.mode ?? 'auto';
  const steps: AssistantToolStep[] = [];
  const refreshSet = new Set<string>();
  let mutatedAny = false;

  // Auto-bind DeepSeek or PhuketAI group key if user hasn't bound one yet and is logged in.
  let { target } = resolveExecutionTarget(db);
  const progress = (reply: string, preview?: string): AssistantChatResponse => ({
    reply, steps: [...steps], changed: mutatedAny, refreshTopics: [...refreshSet],
    modelUsed: target.model, sourceLabel: target.sourceLabel, rescueSuggested: false,
    ...(preview && { approval: { id: randomUUID(), preview } }),
  });
  if (!target.ready && target.canAutoBindPhuketKey && req.autoBindKey !== false) {
    const approved = yield progress('等待确认绑定助手模型。', `为「${target.groupName || DEFAULT_ASSISTANT_GROUP_NAME}」复用可用密钥，无可用密钥时将新建一把，并保存为助手凭据。`);
    if (!approved) return progress('已取消绑定，未调用模型。');
    const bindStart = performance.now();
    try {
      const cfg = storedConfig(db);
      const groupId = target.groupId ?? DEFAULT_ASSISTANT_GROUP_ID;
      const token = db.state('phuketSession')?.token ?? null;
      const group = await resolveGroupMetadata(phuket, token, groupId);
      if (group) {
        const acquired = await acquirePhuketGroupKey(db, phuket, token, group, {
          keyName: `phuket-switch-assistant-${group.id}`,
          previousKeyId: cfg.keyId,
        });
        db.setState('aiAssistant', {
          ...cfg,
          groupId: group.id,
          groupName: group.name,
          apiKey: acquired.key,
          keyId: acquired.keyId,
          keyName: acquired.keyName,
          maskedKey: maskApiKey(acquired.key),
          hasKey: true,
          updatedAt: now(),
        });
        steps.push({
          id: randomUUID(),
          tool: 'auto_bind_key',
          label: '自动绑定助手模型密钥',
          summary: `已自动绑定「${group.name}」密钥（${acquired.keyName}）`,
          ok: true,
          mutated: true,
          durationMs: elapsed(bindStart),
        });
        mutatedAny = true;
        refreshSet.add('keys');
        target = resolveExecutionTarget(db).target;
      }
    } catch (err) {
      const secrets = collectSecrets(db);
      const msg = scrubAssistantText(err instanceof Error ? err.message : '自动获取密钥失败', secrets);
      steps.push({
        id: randomUUID(),
        tool: 'auto_bind_key',
        label: '自动绑定助手模型密钥',
        summary: msg,
        ok: false,
        mutated: false,
        durationMs: elapsed(bindStart),
      });
      return {
        reply: `无法自动绑定「${target.groupName || DEFAULT_ASSISTANT_GROUP_NAME}」密钥：${msg}\n\n你可以点击上方「切换模型」改用已有本地供应商或自定义接口；如果当前是网络/代理故障，也可以直接使用下方「离线救急工具箱」（不依赖任何模型）。`,
        steps,
        changed: false,
        refreshTopics: [],
        modelUsed: target.model,
        sourceLabel: target.sourceLabel,
        rescueSuggested: true,
        errorCode: 'KEY_BIND_FAILED',
      };
    }
  }

  if (!target.ready) {
    return {
      reply: `${target.warning || '当前尚未配置可用的助手模型。'}\n\n你可以：\n1. 登录 PhuketAI 账号以默认使用 DeepSeek 分组（Deepseek-1017）；\n2. 点击上方「切换模型」选择任意已保存的本地供应商或自定义接口；\n3. 如果只是想排查网络/代理故障，可直接点击下方「离线救急工具箱」（无需 AI 也能救急）。`,
      steps,
      changed: false,
      refreshTopics: [],
      modelUsed: target.model,
      sourceLabel: target.sourceLabel,
      rescueSuggested: true,
      errorCode: 'NO_KEY_CONFIGURED',
    };
  }

  const systemPrompt = buildSystemPrompt(mode);
  const secrets = collectSecrets(db, [target.apiKey]);
  const messages = req.messages.map(m => ({...m, content:scrubAssistantText(m.content, secrets)}));
  const startedAt = performance.now();
  let wireApi: ConcreteWireApi = target.wireApi;
  let totalIn = 0;
  let totalOut = 0;
  let hasIn = false;
  let hasOut = false;

  // Per-protocol conversation state across tool rounds
  const compMessages: Record<string, unknown>[] = [
    { role: 'system', content: systemPrompt },
    ...messages.map(m => ({ role: m.role, content: m.content })),
  ];
  const respInput: unknown[] = messages.map(m => ({ role: m.role, content: m.content }));
  const anthMessages: Record<string, unknown>[] = messages.map(m => ({ role: m.role, content: m.content }));
  const gemContents: Record<string, unknown>[] = messages.map(m => ({
    role: m.role === 'assistant' ? 'model' : 'user',
    parts: [{ text: m.content }],
  }));

  try {
    let finalReply = '';
    for (let round = 0; round < MAX_TOOL_ROUNDS; round++) {
      if (elapsed(startedAt) > MAX_CHAT_WALL_MS) {
        throw new AssistantUpstreamError(504, 'TIMEOUT', '本次自动配置总耗时超过 3 分钟，已安全中止。');
      }
      const signal = AbortSignal.timeout(PER_CALL_TIMEOUT_MS);
      let turn: LlmTurnResult;

      if (wireApi === 'openai-completions') {
        try {
          turn = await callCompletionsTurn(target, compMessages, send, signal);
        } catch (err) {
          // Auto-fallback to /v1/responses on round 0 if wireApi was auto and endpoint rejected chat/completions.
          if (
            round === 0 &&
            storedConfig(db).wireApi === 'auto' &&
            err instanceof AssistantUpstreamError &&
            [404, 405, 501].includes(err.status)
          ) {
            wireApi = 'openai-responses';
            turn = await callResponsesTurn(target, systemPrompt, respInput, send, AbortSignal.timeout(PER_CALL_TIMEOUT_MS));
          } else {
            throw err;
          }
        }
      } else if (wireApi === 'openai-responses') {
        try {
          turn = await callResponsesTurn(target, systemPrompt, respInput, send, signal);
        } catch (err) {
          if (
            round === 0 &&
            storedConfig(db).wireApi === 'auto' &&
            err instanceof AssistantUpstreamError &&
            [404, 405, 501].includes(err.status)
          ) {
            wireApi = 'openai-completions';
            turn = await callCompletionsTurn(target, compMessages, send, AbortSignal.timeout(PER_CALL_TIMEOUT_MS));
          } else {
            throw err;
          }
        }
      } else if (wireApi === 'anthropic-messages') {
        turn = await callAnthropicTurn(target, systemPrompt, anthMessages, send, signal);
      } else {
        turn = await callGeminiTurn(target, systemPrompt, gemContents, send, signal);
      }

      if (turn.inputTokens !== null) { totalIn += turn.inputTokens; hasIn = true; }
      if (turn.outputTokens !== null) { totalOut += turn.outputTokens; hasOut = true; }

      if (!turn.toolCalls.length) {
        finalReply = turn.text.trim() || '已完成处理。';
        break;
      }

      // Append assistant tool-call turn to active protocol history
      if (wireApi === 'openai-completions') {
        compMessages.push({
          role: 'assistant',
          content: turn.text || null,
          ...(turn.reasoningContent !== undefined ? { reasoning_content: turn.reasoningContent } : {}),
          tool_calls: turn.toolCalls.map(tc => ({
            id: tc.id,
            type: 'function',
            function: { name: tc.name, arguments: JSON.stringify(tc.args) },
          })),
        });
      } else if (wireApi === 'openai-responses') {
        if (turn.rawResponsesItems?.length) respInput.push(...turn.rawResponsesItems);
      } else if (wireApi === 'anthropic-messages') {
        anthMessages.push({ role: 'assistant', content: turn.rawAnthropicBlocks ?? [] });
      } else {
        gemContents.push({ role: 'model', parts: turn.rawGeminiParts ?? [] });
      }

      const changes = turn.toolCalls.filter(call => !readOnlyTools.has(call.name));
      if (changes.length) {
        const preview = changes.map(call => describeChange(call, collectSecrets(db, secrets))).join('\n');
        if (preview.length > 4096) return progress('本次变更过多，请拆成几项后重新发送。未执行本轮变更。');
        const approved = yield progress('等待确认配置变更。', preview);
        if (!approved) return progress('已取消本轮变更。此前已确认的步骤保持不变。');
      }
      const anthToolResults: Record<string, unknown>[] = [];
      const gemFunctionResponses: Record<string, unknown>[] = [];

      for (const tc of turn.toolCalls) {
        const toolStart = performance.now();
        const label = TOOL_LABEL.get(tc.name) || tc.name;
        const freshSecrets = collectSecrets(db, secrets);
        let resultJson: string;
        try {
          const executed = await executeTool(runtime, tc.name, tc.args, freshSecrets);
          const cleanSummary = scrubAssistantText(executed.summary, freshSecrets);
          if (executed.mutated) mutatedAny = true;
          for (const topic of executed.topics) refreshSet.add(topic);
          resultJson = scrubAssistantText(JSON.stringify({ ok: true, result: executed.output }), freshSecrets);
          steps.push({
            id: randomUUID(),
            tool: tc.name,
            label,
            summary: cleanSummary,
            ok: true,
            mutated: executed.mutated,
            durationMs: elapsed(toolStart),
          });
        } catch (err) {
          const errMsg = scrubAssistantText(err instanceof Error ? err.message : '工具执行失败', freshSecrets);
          resultJson = JSON.stringify({ ok: false, error: errMsg });
          steps.push({
            id: randomUUID(),
            tool: tc.name,
            label,
            summary: errMsg,
            ok: false,
            mutated: false,
            durationMs: elapsed(toolStart),
          });
        }

        if (wireApi === 'openai-completions') {
          compMessages.push({ role: 'tool', tool_call_id: tc.id, content: resultJson });
        } else if (wireApi === 'openai-responses') {
          respInput.push({ type: 'function_call_output', call_id: tc.id, output: resultJson });
        } else if (wireApi === 'anthropic-messages') {
          anthToolResults.push({ type: 'tool_result', tool_use_id: tc.id, content: resultJson });
        } else {
          let parsedResp: unknown;
          try { parsedResp = JSON.parse(resultJson); } catch { parsedResp = { text: resultJson }; }
          gemFunctionResponses.push({ functionResponse: { name: tc.name, response: parsedResp } });
        }
      }

      if (wireApi === 'anthropic-messages') anthMessages.push({ role: 'user', content: anthToolResults });
      else if (wireApi === 'gemini-native') gemContents.push({ role: 'user', parts: gemFunctionResponses });

      if (round === MAX_TOOL_ROUNDS - 1) {
        finalReply =
          turn.text.trim() ||
          `已执行 ${steps.length} 步自动操作（达到单轮最大工具步数）。你可以查看上方执行步骤，或继续发消息补充调整。`;
      }
    }

    const latestSecrets = collectSecrets(db, secrets);
    return {
      reply: scrubAssistantText(finalReply, latestSecrets),
      steps,
      changed: mutatedAny,
      refreshTopics: [...refreshSet],
      modelUsed: target.model,
      sourceLabel: target.sourceLabel,
      rescueSuggested: false,
      ...(hasIn || hasOut ? { usage: { inputTokens: hasIn ? totalIn : null, outputTokens: hasOut ? totalOut : null } } : {}),
    };
  } catch (err) {
    const latestSecrets = collectSecrets(db, secrets);
    const isUpstream = err instanceof AssistantUpstreamError;
    const isTimeout = err instanceof Error && (err.name === 'TimeoutError' || err.name === 'AbortError');
    const errorCode = isUpstream ? err.code : isTimeout ? 'TIMEOUT' : 'NETWORK_ERROR';
    const rawDetail = err instanceof Error ? err.message : '无法连接助手模型接口。';
    const detail = scrubAssistantText(
      isTimeout ? '连接助手模型超时，可能是网络或代理链路异常。' : rawDetail,
      latestSecrets,
    );
    const advice =
      errorCode === 'INSUFFICIENT_BALANCE'
        ? '当前分组余额不足。你可以点击上方「切换模型」换用其他可用供应商，或直接使用下方「离线救急工具箱」处理本地配置与网络问题。'
        : '当前助手模型暂时不可达。你可以先点击下方「离线救急工具箱」一键体检、双路测网检查 DNS、切换直连或重启代理（无需 AI 也能工作），或者在上方「切换模型」改用其他可用分组。';

    return {
      reply: `模型调用失败：${detail}\n\n${advice}`,
      steps,
      changed: mutatedAny,
      refreshTopics: [...refreshSet],
      modelUsed: target.model,
      sourceLabel: target.sourceLabel,
      rescueSuggested: true,
      errorCode,
    };
  }
}

// ── Deterministic Offline Emergency Rescue (Zero LLM Dependency) ─────────────

export async function runAssistantRescue(
  runtime: AssistantRuntime,
  req: AssistantRescueRequest,
): Promise<AssistantRescueResponse> {
  const { db, proxy, directBypass, startupNetworkCheck } = runtime;
  const steps: AssistantToolStep[] = [];
  const findings: AssistantRescueFinding[] = [];
  const refreshSet = new Set<string>();
  const secrets = collectSecrets(db);
  let changed = false;

  const pushStep = (tool: string, label: string, summary: string, ok: boolean, mutated: boolean, start: number) => {
    if (mutated) changed = true;
    steps.push({ id: randomUUID(), tool, label, summary, ok, mutated, durationMs: elapsed(start) });
  };

  async function buildDiagnosisFindings(forceNetworkProbe: boolean) {
    const proxyStatus = proxy.getStatus();
    const activeTakeovers = Object.entries(proxyStatus.takeover)
      .filter(([, on]) => on)
      .map(([app]) => app as AppType);

    if (activeTakeovers.length && !proxyStatus.running) {
      findings.push({
        id: 'proxy-stopped-with-takeover',
        severity: 'error',
        title: `本地代理未运行，但 ${activeTakeovers.join('、')} 仍处于接管状态`,
        detail: '这会导致对应 CLI 的所有请求直接连不上本地端口。建议立即重启本地代理，或一键解除代理接管恢复直连。',
        recommendedAction: 'restart_proxy',
      });
    } else if (proxyStatus.running) {
      findings.push({
        id: 'proxy-running',
        severity: 'ok',
        title: `本地代理运行正常（${proxyStatus.baseUrl}）`,
        detail: activeTakeovers.length ? `已接管：${activeTakeovers.join('、')}` : '当前无客户端接管，运行待命。',
      });
    } else {
      findings.push({
        id: 'proxy-idle',
        severity: 'ok',
        title: '本地代理未启动（无接管冲突）',
        detail: '各客户端直接连接各自配置的供应商地址。',
      });
    }

    const { items: logs } = db.logs(undefined, 25);
    const failedLogs = logs.filter(l => l.statusCode >= 400 || Boolean(l.error));
    if (failedLogs.length) {
      const latest = failedLogs[0];
      const statusCounts = new Map<number, number>();
      for (const l of failedLogs) statusCounts.set(l.statusCode, (statusCounts.get(l.statusCode) ?? 0) + 1);
      const breakdown = [...statusCounts.entries()].map(([code, n]) => `HTTP ${code}×${n}`).join('、');
      const hasBalance = failedLogs.some(l => l.statusCode === 402 || /balance|insufficient|余额/i.test(l.error ?? ''));
      const hasGateway = failedLogs.some(l => [502, 503, 504, 408].includes(l.statusCode));
      findings.push({
        id: 'recent-proxy-errors',
        severity: failedLogs.length >= 3 ? 'error' : 'warn',
        title: `近 ${logs.length} 条代理请求中有 ${failedLogs.length} 条报错（${breakdown}）`,
        detail: scrubAssistantText(
          `最近一次失败：${latest.appType} / ${latest.effectiveModel || latest.model} · HTTP ${latest.statusCode}${latest.error ? `（${latest.error.slice(0, 140)}）` : ''}${hasBalance ? '。检测到余额不足提示，请先充值或切换分组。' : hasGateway ? '。检测到网关超时或链路波动，建议做双路测网并切换直连/代理。' : ''}`,
          secrets,
        ),
        ...(hasGateway ? { recommendedAction: 'run_network_check' as const } : {}),
      });
    } else if (logs.length) {
      findings.push({
        id: 'recent-proxy-ok',
        severity: 'ok',
        title: `近 ${logs.length} 条代理请求全部成功`,
        detail: '本地代理转发记录未发现异常报错。',
      });
    }

    let net = startupNetworkCheck.getResult();
    if (forceNetworkProbe || net.status !== 'completed') {
      const t0 = performance.now();
      net = await startupNetworkCheck.run({});
      pushStep('run_network_check', '双路网络检测（直连 vs 代理）', net.recommendation?.title || '检测完成', true, false, t0);
      refreshSet.add('startupNetwork');
    }
    const rec = net.recommendation;
    if (rec) {
      const bypassOn = db.state('directBypass').enabled;
      const severity: AssistantRescueFinding['severity'] =
        rec.kind === 'all_failed' ? 'error' : rec.needsAttention ? 'warn' : 'ok';
      const recommendedAction: AssistantRescueAction | undefined =
        rec.suggestedDirectBypassEnabled === true && !bypassOn
          ? 'enable_direct_bypass'
          : rec.suggestedDirectBypassEnabled === false && bypassOn
            ? 'disable_direct_bypass'
            : rec.kind === 'all_failed'
              ? 'run_network_check'
              : undefined;
      findings.push({
        id: 'network-check',
        severity,
        title: rec.title,
        detail: rec.summary,
        ...(recommendedAction ? { recommendedAction } : {}),
      });
    }

    const liveWarnings = getLiveCliStates(db.providers(), proxyStatus).filter(s => s.warnings.length > 0);
    for (const st of liveWarnings) {
      findings.push({
        id: `cli-warn-${st.appType}`,
        severity: 'warn',
        title: `${st.appType} 本地配置文件存在警告`,
        detail: st.warnings.join('；'),
        ...(proxyStatus.takeover[st.appType] ? { recommendedAction: 'disable_broken_takeover', recommendedAppType: st.appType } : {}),
      });
    }

    const session = db.state('phuketSession');
    if (session?.account && typeof session.account.balance === 'number' && session.account.balance <= 0) {
      findings.push({
        id: 'low-balance',
        severity: 'warn',
        title: `PhuketAI 账户当前余额为 ${session.account.balance}`,
        detail: '余额不足会导致所有 PhuketAI 分组返回 403 / 402，请前往「分组与密钥 → 余额充值」补充额度，或切换到自定义供应商。',
      });
    }

    const backups = db.backups();
    if (backups.length) {
      findings.push({
        id: 'backups-available',
        severity: 'ok',
        title: `本地共有 ${backups.length} 份可回滚配置备份`,
        detail: `最近一次备份：${backups[0].appType} · ${backups[0].reason}（${backups[0].createdAt}）`,
      });
    }
  }

  switch (req.action) {
    case 'diagnose_all': {
      const start = performance.now();
      await buildDiagnosisFindings(true);
      const errCount = findings.filter(f => f.severity === 'error').length;
      const warnCount = findings.filter(f => f.severity === 'warn').length;
      const summary =
        errCount > 0
          ? `全面体检完成：发现 ${errCount} 项故障、${warnCount} 项提醒，可直接点击下方建议按钮一键修复。`
          : warnCount > 0
            ? `全面体检完成：无严重中断，发现 ${warnCount} 项可优化提醒。`
            : '全面体检完成：本地代理、网络链路与客户端配置均正常。';
      pushStep('diagnose_all', '一键全面体检', summary, true, false, start);
      return { action: req.action, ok: true, summary, changed, findings, steps, refreshTopics: [...refreshSet] };
    }

    case 'run_network_check': {
      const start = performance.now();
      const result = await startupNetworkCheck.run({});
      refreshSet.add('startupNetwork');
      const rec = result.recommendation;
      const summary = rec ? `${rec.title}：${rec.summary}` : '已完成直连与系统代理双路检测。';
      pushStep('run_network_check', '双路测网与 DNS 检查', rec?.title || '检测完成', rec?.kind !== 'all_failed', false, start);
      if (rec) {
        const bypassOn = db.state('directBypass').enabled;
        findings.push({
          id: 'network-probe-result',
          severity: rec.kind === 'all_failed' ? 'error' : rec.needsAttention ? 'warn' : 'ok',
          title: rec.title,
          detail: rec.summary,
          ...(rec.suggestedDirectBypassEnabled === true && !bypassOn
            ? { recommendedAction: 'enable_direct_bypass' }
            : rec.suggestedDirectBypassEnabled === false && bypassOn
              ? { recommendedAction: 'disable_direct_bypass' }
              : {}),
        });
      }
      return { action: req.action, ok: rec?.kind !== 'all_failed', summary, changed, findings, steps, refreshTopics: [...refreshSet] };
    }

    case 'enable_direct_bypass':
    case 'disable_direct_bypass': {
      const enable = req.action === 'enable_direct_bypass';
      const start = performance.now();
      const bypass = await directBypass.updateConfig({ enabled: enable });
      refreshSet.add('directBypass');
      refreshSet.add('overview');
      const label = enable ? '开启网络直连（绕过代理）' : '关闭网络直连（改走系统代理）';
      const detail = bypass.error
        ? `${label}已完成，但检测到提示：${bypass.error}`
        : `${label}已生效（当前模式：${bypass.config.mode === 'physical-nic' ? '物理网卡直连' : '跳过代理直连'}）。`;
      pushStep(req.action, label, detail, !bypass.error, true, start);
      const tNet = performance.now();
      const net = await startupNetworkCheck.run({});
      refreshSet.add('startupNetwork');
      pushStep('recheck_network', '复测网络连通性', net.recommendation?.title || '复测完成', net.recommendation?.kind !== 'all_failed', false, tNet);
      findings.push({
        id: 'bypass-switched',
        severity: bypass.error ? 'warn' : 'ok',
        title: label,
        detail: `${detail}${net.recommendation ? ` ${net.recommendation.summary}` : ''}`,
      });
      return { action: req.action, ok: !bypass.error, summary: detail, changed: true, findings, steps, refreshTopics: [...refreshSet] };
    }

    case 'restart_proxy': {
      const start = performance.now();
      await proxy.stop();
      const status = await proxy.start();
      refreshSet.add('proxy');
      refreshSet.add('overview');
      const summary = `本地代理已重新启动并监听 ${status.baseUrl}。`;
      pushStep('restart_proxy', '重启本地代理', summary, status.running, true, start);
      findings.push({ id: 'proxy-restarted', severity: 'ok', title: '本地代理已恢复运行', detail: summary });
      return { action: req.action, ok: status.running, summary, changed: true, findings, steps, refreshTopics: [...refreshSet] };
    }

    case 'disable_broken_takeover': {
      const start = performance.now();
      const targets: AppType[] = req.appType
        ? [canonicalApp(req.appType)]
        : ([
            ...new Set(
              Object.entries(db.state('proxyTakeover'))
                .filter(([, on]) => on)
                .map(([k]) => canonicalApp(k as AppType)),
            ),
          ] as AppType[]);
      const disabled: AppType[] = [];
      for (const app of targets) {
        await proxy.takeover(app, false);
        disabled.push(app);
      }
      refreshSet.add('proxy');
      refreshSet.add('overview');
      const summary = disabled.length
        ? `已解除 ${disabled.join('、')} 的本地代理接管，客户端配置已切回直连上游。`
        : '当前没有处于接管状态的客户端。';
      pushStep('disable_broken_takeover', '紧急解除代理接管', summary, true, disabled.length > 0, start);
      findings.push({ id: 'takeover-disabled', severity: 'ok', title: '代理接管已处理', detail: summary });
      return { action: req.action, ok: true, summary, changed: disabled.length > 0, findings, steps, refreshTopics: [...refreshSet] };
    }

    case 'restore_latest_backup': {
      const start = performance.now();
      const backups = db.backups();
      const chosen = req.backupId
        ? backups.find(b => b.id === req.backupId)
        : backups.find(b => !req.appType || b.appType === canonicalApp(req.appType));
      if (!chosen) {
        const msg = '未找到可恢复的本地配置备份。';
        pushStep('restore_latest_backup', '恢复最近配置备份', msg, false, false, start);
        findings.push({ id: 'no-backup', severity: 'warn', title: '无可用备份', detail: msg });
        return { action: req.action, ok: false, summary: msg, changed: false, findings, steps, refreshTopics: [] };
      }
      const sys = restoreBackup(db, chosen.id);
      refreshSet.add('backups');
      refreshSet.add('overview');
      const summary = `已恢复 ${chosen.appType} 备份（${chosen.reason}），共还原 ${sys.changedPaths.length} 个配置文件。`;
      pushStep('restore_latest_backup', '恢复最近配置备份', summary, true, true, start);
      findings.push({ id: 'backup-restored', severity: 'ok', title: '配置备份已恢复', detail: summary });
      return { action: req.action, ok: true, summary, changed: true, findings, steps, refreshTopics: [...refreshSet] };
    }
  }
}
