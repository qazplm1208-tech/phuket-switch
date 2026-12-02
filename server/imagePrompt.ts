import type { ApplyImagePromptRequest, ApplyImagePromptResult, ImagePromptConfig, ImagePromptStatus, ImagePromptTarget, ImagePromptTargetState, PhuketGroup, PhuketApiKeyView, RemoveImagePromptRequest, SystemApplyResult } from '../shared/types.js';
import { allowedGroupModels, canCreateGroupKey, FALLBACK_PHUKET_GROUPS, PHUKET_GPT_BASE_URL, sortModelsNewestFirst } from '../shared/constants.js';
import type { SwitchDb } from './db.js';
import { maskApiKey } from './db.js';
import { bad, conflict, now } from './common.js';
import { applyProvider, inspectCodexNativeImageConfig } from './configSync.js';
import type { ProxyServer } from './proxyServer.js';
import { cliPaths, commitFiles, managedText, textFile } from './configFiles.js';
import type { PhuketClient } from './phuketClient.js';

export const IMAGE_PROMPT_START = '<!-- PHUKET_SWITCH_IMAGE_GEN_START -->';
export const IMAGE_PROMPT_END = '<!-- PHUKET_SWITCH_IMAGE_GEN_END -->';
const PLACEHOLDER_KEY = '<写入时自动获取生图分组 API 密钥>';
const targetFiles = (target: ImagePromptTarget) => target === 'codex' ? cliPaths().codexPrompt : cliPaths().claudePrompt;
const targets = ['codex', 'claude'] as const satisfies readonly ImagePromptTarget[];

type StoredImagePrompt = ImagePromptConfig & { apiKey: string };

export function hasImagePromptBlock(existing: string | null | undefined) {
  if (typeof existing !== 'string') return false;
  const start = existing.indexOf(IMAGE_PROMPT_START), end = existing.indexOf(IMAGE_PROMPT_END);
  return start >= 0 && end > start;
}

export function mergeImagePromptBlock(existing: string | null | undefined, block: string) {
  const source = existing ?? '', start = source.indexOf(IMAGE_PROMPT_START), end = source.indexOf(IMAGE_PROMPT_END);
  if (start >= 0 && end > start) return source.slice(0, start) + block + source.slice(end + IMAGE_PROMPT_END.length);
  const trimmed = source.trimEnd();
  return trimmed ? `${trimmed}\n\n${block}\n` : `${block}\n`;
}

export function stripImagePromptBlock(existing: string | null | undefined) {
  if (typeof existing !== 'string') return existing ?? '';
  const start = existing.indexOf(IMAGE_PROMPT_START), end = existing.indexOf(IMAGE_PROMPT_END);
  if (start < 0 || end <= start) return existing;
  const before = existing.slice(0, start).replace(/[ \t]*\r?\n[ \t]*$/, '').trimEnd();
  const after = existing.slice(end + IMAGE_PROMPT_END.length).replace(/^[ \t]*\r?\n[ \t]*/, '').trimStart();
  if (before && after) return `${before}\n\n${after}${existing.endsWith('\n') ? '\n' : ''}`;
  if (before) return `${before}\n`;
  if (after) return `${after}${existing.endsWith('\n') ? '\n' : ''}`;
  return '';
}

function renderKey(config: ImagePromptConfig & { apiKey?: string }) {
  return config.apiKey || config.maskedKey || PLACEHOLDER_KEY;
}

export function renderImagePromptBlock(config: ImagePromptConfig & { apiKey?: string }) {
  const baseUrl = config.baseUrl.replace(/\/+$/, ''), models = config.models.length ? config.models : [config.defaultModel];
  const modelList = models.map(model => `\`${model}\``).join('、');
  const key = renderKey(config);
  return `${IMAGE_PROMPT_START}
## PhuketAI 生图适配（${config.groupName}）

你可以通过 PhuketAI 的 OpenAI 兼容 Images API 完成图片生成和编辑。收到生图或图片编辑请求时，不要拒绝，也不要只返回文字说明；请在终端运行脚本调用接口，把结果保存为本地文件，再向用户报告文件路径和实际使用的模型。

### 连接信息
- API Base URL：\`${baseUrl}\`
- 文生图：\`POST ${baseUrl}/images/generations\`
- 图生图 / 参考图编辑：\`POST ${baseUrl}/images/edits\`，使用 \`multipart/form-data\`，字段包括 \`model\`、\`prompt\`、\`image\` 或 \`image[]\`、\`size\`、\`quality\`、\`output_format\`
- 模型查询：\`GET ${baseUrl}/models\`
- 生图专用 API 密钥：\`${key}\`，请求头使用 \`Authorization: Bearer ${key}\`；该密钥只用于生图分组，不要用于普通聊天
- 默认生图模型：\`${config.defaultModel}\`
- 可选生图模型：${modelList}

### 使用规则
- \`size\` 可选 \`auto\`、\`1024x1024\`、\`1536x1024\`、\`1024x1536\`
- \`quality\` 可选 \`auto\`、\`low\`、\`medium\`、\`high\`
- \`output_format\` 可选 \`png\`、\`jpeg\`、\`webp\`；\`n\` 使用 \`1\`（默认值）
- 请求超时时间至少 180 秒
- 优先解码响应 \`data[0].b64_json\`；如果返回 \`data[0].url\`，下载该 URL。直接保存为本地文件，例如 \`generated-image.png\`，不要把原始 Base64 打印到聊天中；完成后报告输出文件路径和使用的模型
- 不要在回复、日志或提交的文件中泄露完整 API 密钥

### Python 3 调用示例
下面的零依赖脚本调用文生图接口，同时兼容 Base64 和 URL 响应：

\`\`\`python
import base64
import json
import urllib.request

api_key = ${JSON.stringify(key)}
base_url = ${JSON.stringify(baseUrl)}
payload = {
    "model": ${JSON.stringify(config.defaultModel)},
    "prompt": "在这里替换为用户的图片描述",
    "size": "1024x1024",
    "quality": "auto",
    "output_format": "png",
    "n": 1,
}
request = urllib.request.Request(
    base_url + "/images/generations",
    data=json.dumps(payload).encode("utf-8"),
    headers={"Authorization": "Bearer " + api_key, "Content-Type": "application/json"},
    method="POST",
)
with urllib.request.urlopen(request, timeout=180) as response:
    result = json.load(response)
item = result["data"][0]
if item.get("b64_json"):
    image_bytes = base64.b64decode(item["b64_json"])
else:
    with urllib.request.urlopen(item["url"], timeout=180) as image_response:
        image_bytes = image_response.read()
with open("generated-image.png", "wb") as image_file:
    image_file.write(image_bytes)
print("generated-image.png")
\`\`\`
${config.customInstructions?.trim() ? `\n### 补充要求\n${config.customInstructions.trim()}\n` : ''}${IMAGE_PROMPT_END}`;
}

function fallbackImageGroup(id?: number): PhuketGroup | null {
  const group = FALLBACK_PHUKET_GROUPS.find(g => g.id === (id ?? 32));
  return group?.adapterCategory === 'image_prompt' ? group : null;
}
function isImageGroup(group: PhuketGroup | null | undefined): group is PhuketGroup { return group?.adapterCategory === 'image_prompt'; }
async function resolveGroup(phuket: PhuketClient, token: string | null, requestedId?: number): Promise<PhuketGroup> {
  let groups: PhuketGroup[] = [];
  try { groups = await phuket.getMergedGroups(token); } catch { /* Offline manual and saved-key mode can use the reference group. */ }
  const group = groups.find(g => g.id === (requestedId ?? 32)) ?? (requestedId === undefined ? groups.find(g => g.adapterCategory === 'image_prompt') : null) ?? fallbackImageGroup(requestedId);
  if (!isImageGroup(group)) throw bad('所选分组不是可用的生图分组。');
  return group;
}
function selectedModels(group: PhuketGroup, stored: StoredImagePrompt, req: ApplyImagePromptRequest) {
  const available = sortModelsNewestFirst(req.models?.length ? req.models : allowedGroupModels(group));
  const models = available.length ? [...new Set(available)] : (stored.models.length ? [...stored.models] : ['gpt-image-2']);
  const requestedDefault = req.defaultModel?.trim();
  const defaultModel = requestedDefault ?? (models.includes(stored.defaultModel) ? stored.defaultModel : models.includes('gpt-image-2') ? 'gpt-image-2' : models[0]);
  if (!models.includes(defaultModel)) models.unshift(defaultModel);
  return { models, defaultModel };
}
function stored(db: SwitchDb) { return db.state('imagePrompt') as StoredImagePrompt; }
function apiKeyForConfig(key: string) { return key ? maskApiKey(key) : ''; }
function readPromptTarget(target: ImagePromptTarget): ImagePromptTargetState {
  const path = targetFiles(target), content = textFile(path);
  return { path, exists: content !== null, injected: hasImagePromptBlock(content) };
}
const livePromptTargets = () => ({ codex: readPromptTarget('codex'), claude: readPromptTarget('claude') });
export function getImagePromptStatus(db: SwitchDb, proxy: ProxyServer, liveTargets = livePromptTargets()): ImagePromptStatus {
  const value = stored(db);
  const { settings, takeover, running, baseUrl } = proxy.getStatus();
  const enabled = Boolean(value.codexNative), hasApiKey = Boolean(value.apiKey);
  const configuredInCodex = inspectCodexNativeImageConfig(settings), proxyTakeover = Boolean(takeover.codex);
  const codexNative = { enabled, configuredInCodex, proxyTakeover, proxyRunning: running, hasApiKey,
    ready: enabled && configuredInCodex && proxyTakeover && running && hasApiKey,
    configPath: cliPaths().codex, proxyBaseUrl: baseUrl ? `${baseUrl}/v1` : null };
  const config: ImagePromptConfig = {
    enabled: enabled || Object.values(liveTargets).some(target => target.injected), codexNative: enabled, groupId: value.groupId, groupName: value.groupName,
    baseUrl: value.baseUrl, defaultModel: value.defaultModel, models: value.models, keyId: value.keyId,
    keyName: value.keyName, maskedKey: apiKeyForConfig(value.apiKey), targets: value.targets,
    ...(value.customInstructions ? { customInstructions: value.customInstructions } : {}), updatedAt: value.updatedAt,
  };
  return { config, codexNative, liveTargets, previewMarkdown: renderImagePromptBlock({ ...config, apiKey: config.maskedKey || PLACEHOLDER_KEY }) };
}

async function keyFromListed(phuket: PhuketClient, token: string, groupId: number, previous: number | null) {
  const found: PhuketApiKeyView[] = [];
  let seen = 0;
  for (let page = 1; page <= 10000; page++) {
    const batch = await phuket.listKeys(token, page, 100);
    seen += batch.items.length;
    found.push(...batch.items.filter(item => item.status === 'active' && item.group_id === groupId));
    if (!batch.items.length || seen >= batch.total || batch.items.length < 100) break;
  }
  const ordered = [...found].sort((a, b) => Number(b.id === previous) - Number(a.id === previous) || String(b.created_at).localeCompare(String(a.created_at)));
  for (const item of ordered) {
    try { return await phuket.getRawKeyById(token, item.id); } catch { /* Masked or expired candidates are skipped. */ }
  }
  return null;
}
async function acquireKey(db: SwitchDb, phuket: PhuketClient, token: string | null, group: PhuketGroup, req: ApplyImagePromptRequest) {
  const current = stored(db), allowed = db.state('phuketSession')?.account.allowed_groups;
  const savedKey = current.groupId === group.id && current.apiKey ? { key: current.apiKey, keyId: current.keyId, keyName: current.keyName } : null;
  if (req.apiKey) return { key: req.apiKey, keyId: null, keyName: '手动填写' };
  if (!token) {
    if (savedKey) return savedKey;
    throw bad('请先登录 PhuketAI 账号以自动获取生图分组密钥，或手动填写生图 API 密钥。');
  }
  const t = token;
  if (req.phuketKeyId !== undefined) {
    const result = await phuket.getRawKeyById(t, req.phuketKeyId);
    if (result.item.status !== 'active' || result.item.group_id !== group.id) throw bad('所选密钥不是当前生图分组的有效密钥。');
    return { key: result.key, keyId: result.item.id, keyName: result.item.name };
  }
  if (req.autoCreatePhuketKey) {
    if (!canCreateGroupKey(group, allowed)) throw bad('当前账户无法为生图分组新建密钥。');
    const result = await phuket.createKey(t, { name: 'phuket-switch-image', group_id: group.id });
    return { key: result.key, keyId: result.item.id, keyName: result.item.name };
  }
  const existing = await keyFromListed(phuket, t, group.id, current.keyId);
  if (existing) return { key: existing.key, keyId: existing.item.id, keyName: existing.item.name };
  if (canCreateGroupKey(group, allowed)) {
    try {
      const result = await phuket.createKey(t, { name: 'phuket-switch-image', group_id: group.id });
      return { key: result.key, keyId: result.item.id, keyName: result.item.name };
    } catch { /* A saved key remains a usable offline fallback. */ }
  }
  if (savedKey) return savedKey;
  throw bad('无法自动获取生图分组密钥，请检查账户权限，或手动填写生图 API 密钥。');
}

function stripPrompt(plan: Map<string, string>, target: ImagePromptTarget) {
  const file = targetFiles(target), content = managedText(file);
  if (hasImagePromptBlock(content)) plan.set(file, stripImagePromptBlock(content));
}
function finishImageApply(db: SwitchDb, proxy: ProxyServer, results: SystemApplyResult[]): ApplyImagePromptResult {
  const live = livePromptTargets(), current = stored(db), flags = { codex: live.codex.injected, claude: live.claude.injected };
  db.setState('imagePrompt', { ...current, enabled: Boolean(current.codexNative || flags.claude || flags.codex), targets: flags });
  const warnings = [...new Set(results.flatMap(r => r.warnings ?? []))];
  return { status: getImagePromptStatus(db, proxy, live), proxy: proxy.getStatus(), system: {
    applied: results.some(r => r.applied), backupId: results.findLast(r => r.backupId)?.backupId ?? null,
    changedPaths: [...new Set(results.flatMap(r => r.changedPaths))], ...(warnings.length ? { warnings } : {}),
  } };
}
export async function applyImagePrompt(db: SwitchDb, phuket: PhuketClient, proxy: ProxyServer, token: string | null, req: ApplyImagePromptRequest): Promise<ApplyImagePromptResult> {
  const current = stored(db), codexNative = req.codexNative ?? Boolean(current.codexNative), reqTargets = req.targets ?? [];
  if (!codexNative && !reqTargets.length) throw bad('请至少启用 Codex 原生生图或选择一个系统提示词目标。');
  if (reqTargets.some(target => !targets.includes(target))) throw bad('系统提示词目标无效。');
  if (req.groupId !== undefined && (!Number.isInteger(req.groupId) || req.groupId <= 0)) throw bad('生图分组无效。');
  const currentCodex = db.current('codex');
  if (codexNative && !currentCodex) throw conflict('请先在「客户端切换 → Codex」选择并激活一个 Codex 对话供应商，再开启 Codex 原生生图接入。');
  const group = await resolveGroup(phuket, token, req.groupId), { models, defaultModel } = selectedModels(group, current, req);
  const key = await acquireKey(db, phuket, token, group, req);
  const config: StoredImagePrompt = {
    enabled: true, codexNative, groupId: group.id, groupName: group.name, baseUrl: PHUKET_GPT_BASE_URL, defaultModel, models,
    keyId: key.keyId, keyName: key.keyName, apiKey: key.key, maskedKey: maskApiKey(key.key), targets: current.targets,
    ...(req.customInstructions?.trim() ? { customInstructions: req.customInstructions.trim() } : {}), updatedAt: now(),
  };
  const plan = new Map<string, string>(), results: SystemApplyResult[] = [];
  if (codexNative && req.cleanupLegacyCodexPrompt !== false && !reqTargets.includes('codex')) stripPrompt(plan, 'codex');
  if (reqTargets.length) {
    const block = renderImagePromptBlock(config);
    for (const target of reqTargets) {
      const file = targetFiles(target);
      plan.set(file, mergeImagePromptBlock(managedText(file), block));
    }
  }
  // Provider sync reads native enablement and the dedicated key from the DB, never from the prompt.
  db.setState('imagePrompt', config);
  try {
    if (codexNative) {
      // Passing the current Fast config also restarts/resyncs an existing takeover without replacing its undo snapshot.
      results.push((await proxy.takeover('codex', true, db.current('codex')?.codexFastConfig ?? db.state('fastMode'))).system);
    } else if (req.codexNative === false && currentCodex && inspectCodexNativeImageConfig(proxy.getStatus().settings)) {
      results.push(applyProvider(db, currentCodex, { proxyRoot: proxy.configRoot('codex') }));
    }
    if (plan.size) results.push(commitFiles(db, plan.has(targetFiles('codex')) ? 'codex' : 'claude',
      reqTargets.length ? 'Apply image generation prompt' : 'Clean up legacy Codex image prompt', plan));
  } catch (e) {
    if (!results.some(r => r.applied)) db.setState('imagePrompt', current);
    throw e;
  }
  return finishImageApply(db, proxy, results);
}

export function removeImagePrompt(db: SwitchDb, proxy: ProxyServer, req: RemoveImagePromptRequest): ApplyImagePromptResult {
  const current = stored(db), plan = new Map<string, string>(), results: SystemApplyResult[] = [];
  for (const target of req.targets ?? []) stripPrompt(plan, target);
  db.setState('imagePrompt', { ...current, codexNative: req.removeCodexNative ? false : current.codexNative, updatedAt: now() });
  try {
    const p = req.removeCodexNative && db.current('codex');
    if (p) results.push(applyProvider(db, p, { proxyRoot: proxy.configRoot('codex') }));
    if (plan.size) results.push(commitFiles(db, plan.has(targetFiles('codex')) ? 'codex' : 'claude', 'Remove image generation prompt', plan));
  } catch (e) {
    if (!results.some(r => r.applied)) db.setState('imagePrompt', current);
    throw e;
  }
  return finishImageApply(db, proxy, results);
}

export function imagePromptFile(target: ImagePromptTarget) { return targetFiles(target); }
