import path from 'node:path';
import { conflict, isRecord, own } from './common.js';
import { cliPaths, commitFiles, managedText, parseJson, type Plan } from './configFiles.js';
import { parseToml, updateTomlFields } from './surgicalToml.js';
import type { SwitchDb } from './db.js';

type Config = Record<string, unknown>;
const managedKeys = ['model_provider', 'model', 'service_tier', 'model_catalog_json', 'model_context_window', 'model_auto_compact_token_limit'] as const;

function officialEndpoint(value: unknown, origin: string, pathname: string) {
  if (value === undefined) return true;
  const u = typeof value === 'string' && URL.parse(value);
  return !!u && u.origin === origin && !u.username && !u.password && !u.search && !u.hash && u.pathname.replace(/\/+$/, '') === pathname;
}
export function officialConfigIssue(doc: Config): string | undefined {
  if (process.env.CODEX_HOME && !process.env.PHUKET_SWITCH_USER_HOME && path.relative(process.env.CODEX_HOME, path.dirname(cliPaths().auth)) !== '')
    return '检测到独立的 CODEX_HOME。此处只管理默认 Codex 目录，未修改任何登录。';
  if (doc.cli_auth_credentials_store && doc.cli_auth_credentials_store !== 'file')
    return 'Codex 使用非文件凭据存储，请在 Codex 内管理账号。不会更改系统凭据策略。';
  if (doc.forced_login_method && doc.forced_login_method !== 'chatgpt')
    return '当前 Codex 登录策略不允许切换到 ChatGPT。';
  if (doc.features && own(doc.features).chatgpt_account_switching === true)
    return '已启用 Codex 原生多账号存储，请在 Codex 内切换账号，避免覆盖原生会话。';
  const profile = own(own(doc.profiles)[String(doc.profile ?? '')]);
  if (profile.model_provider && profile.model_provider !== 'openai')
    return '当前 Codex 配置档指定了独立供应商，请先在 Codex 取消该配置档。';
  for (const cfg of [doc, profile]) {
    if (own(cfg.model_providers).openai !== undefined ||
        !officialEndpoint(cfg.openai_base_url, 'https://api.openai.com', '/v1') ||
        !officialEndpoint(cfg.chatgpt_base_url, 'https://chatgpt.com', '/backend-api'))
      return '检测到自定义 OpenAI 或 ChatGPT 地址，已暂停官方账号操作，防止向非官方端点发送登录信息。';
  }
}
export function officialConfig(doc: Config) {
  return (!doc.model_provider || doc.model_provider === 'openai') && !officialConfigIssue(doc);
}
export function isCodexOfficial() {
  const f = cliPaths();
  try {
    return officialConfig(parseToml(managedText(f.codex) ?? '')) && parseJson(managedText(f.auth)).auth_mode === 'chatgpt';
  } catch { return false; }
}

// 只记住本程序会覆盖的标量，不复制用户的密钥、MCP 配置或会话。
export function previousOfficialDefaults() {
  const doc = parseToml(managedText(cliPaths().codex) ?? '');
  if (!officialConfig(doc) || doc.model_catalog_json === path.basename(cliPaths().catalog)) return null;
  return Object.fromEntries(managedKeys.map(k => {
    const v = doc[k];
    return [k, typeof v === 'number' || typeof v === 'string' ? v : null];
  }));
}

export function useOfficialAccount(db: SwitchDb, previous: string | null, auth: string, config: string | null) {
  const f = cliPaths(), doc = parseToml(config ?? ''), issue = officialConfigIssue(doc);
  if (issue) throw conflict(issue);
  const next = parseJson(auth);
  if (next.auth_mode !== 'chatgpt' || !isRecord(next.tokens) || !next.tokens.access_token) throw conflict('目标账号需要重新登录。');
  if (doc.forced_chatgpt_workspace_id && doc.forced_chatgpt_workspace_id !== next.tokens.account_id)
    throw conflict('目标账号不符合 Codex 的工作区限制。');
  const old = parseJson(previous);
  if (previous && previous !== auth && old.auth_mode !== 'chatgpt' && Object.keys(old).length) {
    const ownedKey = old.OPENAI_API_KEY === 'phuket-switch-local' || db.providers('codex').some(p => p.apiKey === old.OPENAI_API_KEY);
    if (!ownedKey || old.tokens || old.access_token || (old.auth_mode && old.auth_mode !== 'apikey'))
      throw conflict('检测到其他登录方式，请先在 Codex 中处理原登录，避免覆盖现有凭据。');
  }
  const plan: Plan = new Map();
  if (!officialConfig(doc) || doc.model_catalog_json === path.basename(f.catalog)) {
    const managed = doc.model_catalog_json === path.basename(f.catalog);
    const defaults = managed ? db.state('codexOfficialDefaults') : null;
    const fields = defaults ? Object.fromEntries(managedKeys.map(k => [k, defaults[k] ?? null])) :
      { model_provider: null, model: null, ...(managed ? { model_catalog_json: null, service_tier: null, model_context_window: null, model_auto_compact_token_limit: null } : {}) };
    const target = updateTomlFields(config ?? '', [], fields);
    if (!officialConfig(parseToml(target))) throw conflict('无法安全恢复官方路由，请检查 Codex 配置。');
    plan.set(f.codex, target);
  }
  if (previous !== auth) plan.set(f.auth, auth);
  // 复核登录和配置，防止登录或额度查询期间覆盖 Codex 刷新后的凭据。
  if (managedText(f.auth) !== previous || managedText(f.codex) !== config) throw conflict('Codex 配置刚刚发生变化，请刷新后重试。');
  const takeover = db.state('proxyTakeover');
  if (takeover.codex) {
    const originals = db.state('proxyOriginalConfigs');
    delete originals.codex;
    db.setState('proxyOriginalConfigs', originals);
    db.setState('codexResumeProxy', true);
    db.setState('proxyTakeover', { ...takeover, codex: false });
  }
  db.setState('codexOfficialDefaults', null);
  return commitFiles(db, 'codex', '切换到 Codex 官方账号', plan, { skipAuthBackup: true, createBackup: db.state('settings').backupBeforeSwitch });
}
