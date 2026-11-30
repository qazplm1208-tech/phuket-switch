import { HARNESS_RESOURCE_ID, isDescriptiveAgentId, MAX_SUBAGENT_CONTEXT_TOKENS, MIN_SUBAGENT_CONTEXT_TOKENS, MODEL_SLUG } from '@shared/constants';
import type { HarnessAgentConfig, HarnessConfig, HarnessConflictResource, HarnessRuntimeInfo, HarnessWorkspaceMode, SaveHarnessRequest } from '@shared/types';

export const MAX_AGENTS = 16, MAX_RESOURCES = 24;
export const workspaceNames: Record<HarnessWorkspaceMode, string> = { dedicated: '独立目录', worktree: 'Git Worktree', shared: '共享+归属路径' };
export const efforts = ['none', 'low', 'medium', 'high', 'xhigh', 'max'] as const;
export const runtimeState = (r: HarnessRuntimeInfo) => r.supportsNativePeerTools
  ? (r.available ? '就绪 · 原生点对点工具' : '需要 Python 3.10+')
  : (r.available ? '已检测到 CLI · 总线桥接' : '未检测到 CLI');

export const roleTemplates = [
  { id: 'backend-api-dev', roleName: '后端接口工程师', responsibility: '维护服务端接口与数据契约，交付实现及接口变更说明。', ownedPaths: ['server', 'shared'] },
  { id: 'frontend-ui-dev', roleName: '前端界面工程师', responsibility: '实现客户端界面与交互，按接口契约完成联调和可访问性检查。', ownedPaths: ['web/src'] },
  { id: 'qa-security-auditor', roleName: '测试与安全审查员', responsibility: '只读复核变更、测试覆盖与权限边界，交付可验证的审查意见。', ownedPaths: ['tests'], mode: 'readonly', allowShell: false },
] satisfies Partial<HarnessAgentConfig>[];
export const conflictTemplates = [
  { label: '构建打包', resource: 'npm-build', description: '并行构建会覆盖同一产物目录。', matchKeywords: ['npm run build', 'vite build'] },
  { label: '数据库迁移', resource: 'db-migration', description: '同一数据库的结构迁移必须串行执行。', matchKeywords: ['migrate', 'migration'] },
  { label: '本地调试端口', resource: 'dev-port', description: '调试服务器共用本地监听端口。', matchKeywords: ['npm run dev', 'vite dev'] },
  { label: 'Git 提交', resource: 'git-commit', description: '避免多个提交同时修改暂存区。', matchKeywords: ['git add', 'git commit'] },
];

// Keep the typed list as well as its editable text: a trailing separator must survive typing,
// and simply saving another field must not re-tokenize an existing path or CLI argument.
interface ListDraft { text: string; items: string[] }
const fromList = (items: string[], separator = ', '): ListDraft => ({ text: items.join(separator), items });
export const editList = (text: string, args = false): ListDraft => ({ text,
  items: text.split(args ? /[ \r\n]+/ : /[,，\r\n]+/).map(s => s.replace(/^ +| +$/g, '')).filter(Boolean),
});
export interface AgentDraft extends Omit<HarnessAgentConfig, 'model' | 'customPrompt' | 'maxContextTokens' | 'maxSteps' | 'ownedPaths' | 'extraArgs'> {
  uid: string; model: string; customPrompt: string; maxContextTokens: string; maxSteps: string; ownedPaths: ListDraft; extraArgs: ListDraft;
}
export interface ConflictDraft extends Omit<HarnessConflictResource, 'matchKeywords'> { uid: string; matchKeywords: ListDraft }
export interface HarnessDraft extends Omit<HarnessConfig, 'preview' | 'enabled' | 'updatedAt' | 'targets' | 'agents' | 'defaultConflictResources' | 'maxPeerMessagesPerTurn' | 'maxMessagesPerPair' | 'teamInstructions'> {
  maxPeerMessagesPerTurn: string; maxMessagesPerPair: string; teamInstructions: string; agents: AgentDraft[]; defaultConflictResources: ConflictDraft[];
}
function agentDraft(a: HarnessAgentConfig, uid: string): AgentDraft {
  return { ...a, uid, model: a.model ?? '', customPrompt: a.customPrompt ?? '', maxSteps: String(a.maxSteps), maxContextTokens: String(a.maxContextTokens),
    ownedPaths: fromList(a.ownedPaths), extraArgs: fromList(a.extraArgs, '\n') };
}
export function newAgent(agents: AgentDraft[], template?: typeof roleTemplates[number]): AgentDraft {
  let id = template?.id ?? '';
  if (template) for (let i = 2; agents.some(a => a.id === id); i++) id = `${template.id}-${i}`;
  return agentDraft({ roleName: '', responsibility: '', enabled: true, profileId: 'default', reasoningEffort: 'high', maxContextTokens: 272000,
    workspace: '', workspaceMode: 'dedicated', ownedPaths: [], harnessType: 'astra-native', mode: 'edit', allowOutsideWorkspace: false,
    allowShell: true, maxSteps: 0, extraArgs: [], allowPeerMessaging: true, ...template, id }, crypto.randomUUID());
}
export const conflictDraft = (r?: HarnessConflictResource, uid: string = crypto.randomUUID()): ConflictDraft => ({ uid, resource: r?.resource ?? '', description: r?.description ?? '', matchKeywords: fromList(r?.matchKeywords ?? []) });
export function draftFrom(c: HarnessConfig): HarnessDraft {
  return { dispatchOnlyCoordinator: c.dispatchOnlyCoordinator, autoRecordWorklog: c.autoRecordWorklog, enableConflictBoard: c.enableConflictBoard,
    strictAntiChatter: c.strictAntiChatter, maxPeerMessagesPerTurn: String(c.maxPeerMessagesPerTurn), maxMessagesPerPair: String(c.maxMessagesPerPair), allowAutoWakePeer: c.allowAutoWakePeer,
    defaultWorkspace: c.defaultWorkspace, teamInstructions: c.teamInstructions ?? '', writeRules: c.writeRules,
    agents: c.agents.map(a => agentDraft(a, a.id)), defaultConflictResources: c.defaultConflictResources.map(r => conflictDraft(r, r.resource)) };
}
export function saveRequest(d: HarnessDraft): SaveHarnessRequest {
  return { ...d, maxPeerMessagesPerTurn: Number(d.maxPeerMessagesPerTurn), maxMessagesPerPair: Number(d.maxMessagesPerPair),
    agents: d.agents.map(({ uid, ownedPaths, extraArgs, model, maxSteps, maxContextTokens, ...a }) => ({ ...a, ...(model ? { model } : {}),
      maxSteps: Number(maxSteps), maxContextTokens: Number(maxContextTokens), ownedPaths: ownedPaths.items, extraArgs: extraArgs.items })),
    defaultConflictResources: d.defaultConflictResources.map(r => ({ resource: r.resource, description: r.description, matchKeywords: r.matchKeywords.items })) };
}

const validText = (s: string, max: number) => s.length <= max && !/[\x00-\x1f\x7f-\x9f\u2028\u2029]|PHUKET_SWITCH_(?:HARNESS_|[A-Z_]+_(?:START|END))/i.test(s);
const integer = (s: string, min: number, max: number) => !!s.trim() && Number.isInteger(+s) && +s >= min && +s <= max;
export function agentIssue(a: AgentDraft, agents: AgentDraft[]): string {
  if (!isDescriptiveAgentId(a.id)) return '代理标识须描述具体职能（3–48 位小写字母、数字或连字符），不能使用 worker1、test 等泛称。';
  if (agents.some(other => other.uid !== a.uid && other.id.toLowerCase() === a.id.toLowerCase())) return '代理标识不能重复。';
  if (!validText(a.roleName, 60) || a.roleName.trim().length < 2) return '请填写 2–60 字的职能名称，不含换行或规则标记。';
  if (!validText(a.responsibility, 300) || a.responsibility.trim().length < 4) return '请用 4–300 字描述职责边界与产出，不含换行或规则标记。';
  if (!validText(a.profileId, 64) || !/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(a.profileId)) return '请选择有效的模型分组。';
  if (a.model && (!validText(a.model, 256) || !MODEL_SLUG.test(a.model))) return '请填写有效的模型标识，或留空沿用分组默认模型。';
  if (!integer(a.maxContextTokens, MIN_SUBAGENT_CONTEXT_TOKENS, MAX_SUBAGENT_CONTEXT_TOKENS)) return '上下文上限须为 5,712 至 1,000,000 的整数。';
  if (!validText(a.workspace, 4096)) return '工作区路径不得超过 4096 字符，不能含控制字符或规则标记。';
  if (a.ownedPaths.items.length > 30 || a.ownedPaths.items.some(s => !validText(s, 4096) || !s.trim() || /^[\\/]|:/.test(s) || s.split(/[\\/]/).includes('..'))) return '归属路径最多 30 项，每项须为工作区相对路径，不含冒号、.. 路径段或管理标记。';
  if (!integer(a.maxSteps, 0, 200)) return '步数上限须为 0–200 的整数（0 表示不限）。';
  if (a.extraArgs.items.length > 20 || a.extraArgs.items.some(s => !validText(s, 4096))) return '运行器额外参数最多 20 项，每项最多 4096 字符，不含控制字符或规则标记。';
  if (!validText(a.customPrompt, 8192)) return '专属提示词最多 8192 字符，不能含换行、控制字符或规则标记。';
  return '';
}
export function conflictIssue(r: ConflictDraft, rows: ConflictDraft[]) {
  if (!validText(r.resource, 64) || !HARNESS_RESOURCE_ID.test(r.resource)) return '资源标识须为 2–64 位，以小写字母或数字开头，可含 . _ : -。';
  if (rows.some(other => other.uid !== r.uid && other.resource.toLowerCase() === r.resource.toLowerCase())) return '冲突资源标识不能重复。';
  if (!validText(r.description, 200) || !r.description.trim()) return '请填写冲突原因（1–200 字，不含控制字符或规则标记）。';
  if (r.matchKeywords.items.length > 12 || r.matchKeywords.items.some(s => !validText(s, 80) || s.trim().length < 2)) return '每个资源最多 12 个匹配关键词，每个 2–80 字，不含控制字符或规则标记。';
  return '';
}
export function draftIssue(d: HarnessDraft) {
  if (!integer(d.maxPeerMessagesPerTurn, 1, 12)) return '每轮发言上限须为 1–12 的整数。';
  if (!integer(d.maxMessagesPerPair, 1, 10)) return '每对代理上限须为 1–10 的整数。';
  if (!validText(d.defaultWorkspace, 4096)) return '默认工作区最多 4096 字符，不能含控制字符或规则标记。';
  if (!validText(d.teamInstructions, 8192)) return '团队补充指令最多 8192 字符，不能含换行、控制字符或规则标记。';
  if (d.defaultConflictResources.length > MAX_RESOURCES) return `冲突资源最多 ${MAX_RESOURCES} 项。`;
  if (d.agents.length > MAX_AGENTS) return `职能代理最多 ${MAX_AGENTS} 位。`;
  for (const [i, r] of d.defaultConflictResources.entries()) { const issue = conflictIssue(r, d.defaultConflictResources); if (issue) return `冲突项 ${i + 1}：${issue}`; }
  for (const [i, a] of d.agents.entries()) { const issue = agentIssue(a, d.agents); if (issue) return `代理 ${i + 1}：${issue}`; }
  return '';
}

// Only render/copy the public projections. Also mask recognizable pasted credentials in free text.
export function safePreview(text: string) {
  return text.replace(/\b(?:sk-[\w-]+|gh[pousr]_\w{12,}|github_pat_\w{12,}|AKIA[A-Z0-9]{16}|xox[baprs]-[\w-]{8,})/gi, '[REDACTED]')
    .replace(/(\b(?:Bearer|Basic)\s+)[\w.+/=~-]+/gi, '$1[REDACTED]')
    .replace(/(\b(?:[\w-]{1,48}[_-])?(?:api[_-]?key|(?:access[_-]?|refresh[_-]?)?token|authorization|password|secret)["']?\s*[:=]\s*|--(?:api-key|token|password|secret)\s+)("(?:\\.|[^"\\])*"|'[^']*'|[^\s,;}'"]+)/gi,
      (_, prefix: string, value: string) => prefix + (value.startsWith('"') ? '"[REDACTED]"' : value.startsWith("'") ? "'[REDACTED]'" : '[REDACTED]'));
}
