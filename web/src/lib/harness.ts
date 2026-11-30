import { HARNESS_RESOURCE_ID, MODEL_SLUG } from '@shared/constants';
import { harnessRuntimeTypes, harnessWorkspaceModes, type HarnessConfig, type HarnessConflictResource, type HarnessRuntimeInfo, type SaveHarnessRequest } from '@shared/types';

export const MAX_RESOURCES = 24, MAX_MODEL_NOTES = 60;
export const runtimeState = (r: HarnessRuntimeInfo) => r.supportsNativePeerTools
  ? (r.available ? '就绪 · 原生点对点工具' : '需要 Python 3.10+')
  : (r.available ? '已检测到 CLI · 总线桥接' : '未检测到 CLI');

export const conflictTemplates = [
  { label: '构建打包', resource: 'npm-build', description: '并行构建会覆盖同一产物目录。', matchKeywords: ['npm run build', 'vite build'] },
  { label: '数据库迁移', resource: 'db-migration', description: '同一数据库的结构迁移必须串行执行。', matchKeywords: ['migrate', 'migration'] },
  { label: '本地调试端口', resource: 'dev-port', description: '调试服务器共用本地监听端口。', matchKeywords: ['npm run dev', 'vite dev'] },
  { label: 'Git 提交', resource: 'git-commit', description: '避免多个提交同时修改暂存区。', matchKeywords: ['git add', 'git commit'] },
];

// Retain the editable text (including a trailing comma) without re-tokenizing saved keywords until edited.
interface ListDraft { text: string; items: string[] }
export const editList = (text: string): ListDraft => ({ text, items: text.split(/[,，\r\n]+/).map(s => s.replace(/^ +| +$/g, '')).filter(Boolean) });
export interface ConflictDraft extends Omit<HarnessConflictResource, 'matchKeywords'> { uid: string; matchKeywords: ListDraft }
export interface HarnessDraft extends Omit<HarnessConfig, 'preview' | 'enabled' | 'updatedAt' | 'targets' | 'agents' | 'defaultConflictResources' | 'maxPeerMessagesPerTurn' | 'maxMessagesPerPair' | 'teamInstructions'> {
  maxPeerMessagesPerTurn: string; maxMessagesPerPair: string; teamInstructions: string; defaultConflictResources: ConflictDraft[];
}
export const conflictDraft = (r?: HarnessConflictResource, uid: string = crypto.randomUUID()): ConflictDraft => ({ uid, resource: r?.resource ?? '', description: r?.description ?? '',
  matchKeywords: { text: r?.matchKeywords.join(', ') ?? '', items: r?.matchKeywords ?? [] } });
export function draftFrom(c: HarnessConfig): HarnessDraft {
  return { allowedRuntimes: c.allowedRuntimes, defaultRuntime: c.defaultRuntime, defaultWorkspaceMode: c.defaultWorkspaceMode, defaultMode: c.defaultMode, modelNotes: c.modelNotes,
    dispatchOnlyCoordinator: c.dispatchOnlyCoordinator, autoRecordWorklog: c.autoRecordWorklog, enableConflictBoard: c.enableConflictBoard,
    strictAntiChatter: c.strictAntiChatter, maxPeerMessagesPerTurn: String(c.maxPeerMessagesPerTurn), maxMessagesPerPair: String(c.maxMessagesPerPair), allowAutoWakePeer: c.allowAutoWakePeer,
    defaultWorkspace: c.defaultWorkspace, teamInstructions: c.teamInstructions ?? '', writeRules: c.writeRules,
    defaultConflictResources: c.defaultConflictResources.map(r => conflictDraft(r, r.resource)) };
}
export function saveRequest(d: HarnessDraft): SaveHarnessRequest {
  // A partial PUT preserves legacy agents. This editor never sends the roster, even on apply.
  return { allowedRuntimes: d.allowedRuntimes, defaultRuntime: d.defaultRuntime, defaultWorkspaceMode: d.defaultWorkspaceMode, defaultMode: d.defaultMode,
    modelNotes: Object.fromEntries(Object.entries(d.modelNotes).filter(([, note]) => note.trim())),
    dispatchOnlyCoordinator: d.dispatchOnlyCoordinator, autoRecordWorklog: d.autoRecordWorklog, enableConflictBoard: d.enableConflictBoard,
    defaultConflictResources: d.defaultConflictResources.map(r => ({ resource: r.resource, description: r.description, matchKeywords: r.matchKeywords.items })),
    strictAntiChatter: d.strictAntiChatter, maxPeerMessagesPerTurn: Number(d.maxPeerMessagesPerTurn), maxMessagesPerPair: Number(d.maxMessagesPerPair),
    allowAutoWakePeer: d.allowAutoWakePeer, defaultWorkspace: d.defaultWorkspace, teamInstructions: d.teamInstructions, writeRules: d.writeRules };
}

const validText = (s: string, max: number) => s.length <= max && !/[\x00-\x1f\x7f-\x9f\u2028\u2029]|PHUKET_SWITCH_(?:HARNESS_|[A-Z_]+_(?:START|END))/i.test(s);
const integer = (s: string, min: number, max: number) => !!s.trim() && Number.isInteger(+s) && +s >= min && +s <= max;
export const validNoteKey = (key: string) => validText(key, 256) && MODEL_SLUG.test(key) && !['__proto__', 'prototype', 'constructor'].includes(key) && !/PHUKET_SWITCH_/i.test(key);
export function conflictIssue(r: ConflictDraft, rows: ConflictDraft[]) {
  if (!validText(r.resource, 64) || !HARNESS_RESOURCE_ID.test(r.resource)) return '资源标识须为 2–64 位，以小写字母或数字开头，可含 . _ : -。';
  if (rows.some(other => other.uid !== r.uid && other.resource.toLowerCase() === r.resource.toLowerCase())) return '冲突资源标识不能重复。';
  if (!validText(r.description, 200) || !r.description.trim()) return '请填写冲突原因（1–200 字，不含控制字符或规则标记）。';
  if (r.matchKeywords.items.length > 12 || r.matchKeywords.items.some(s => !validText(s, 80) || s.trim().length < 2)) return '每个资源最多 12 个匹配关键词，每个 2–80 字，不含控制字符或规则标记。';
  return '';
}
export function draftIssue(d: HarnessDraft) {
  if (!d.allowedRuntimes.length || !d.allowedRuntimes.every(id => harnessRuntimeTypes.includes(id))) return '至少保留一个有效的 Harness 运行器。';
  if (!d.allowedRuntimes.includes(d.defaultRuntime)) return '默认子代理运行器必须在允许的运行器中。';
  if (!harnessWorkspaceModes.includes(d.defaultWorkspaceMode) || !['edit', 'readonly'].includes(d.defaultMode)) return '请选择有效的默认工作区模式和执行模式。';
  const notes = Object.entries(d.modelNotes);
  if (notes.length > MAX_MODEL_NOTES) return `模型与分组说明最多 ${MAX_MODEL_NOTES} 项。`;
  for (const [key, note] of notes) {
    if (!validNoteKey(key)) return '模型说明须使用有效的模型或分组标识。';
    if (!validText(note, 200) || /PHUKET_SWITCH_/i.test(note)) return '模型说明最多 200 字，不能含控制字符或 PHUKET_SWITCH_ 标记。';
  }
  if (!integer(d.maxPeerMessagesPerTurn, 1, 12)) return '每轮发言上限须为 1–12 的整数。';
  if (!integer(d.maxMessagesPerPair, 1, 10)) return '每对代理上限须为 1–10 的整数。';
  if (!validText(d.defaultWorkspace, 4096)) return '默认工作区最多 4096 字符，不能含控制字符或规则标记。';
  if (!validText(d.teamInstructions, 8192)) return '团队补充指令最多 8192 字符，不能含换行、控制字符或规则标记。';
  if (d.defaultConflictResources.length > MAX_RESOURCES) return `冲突资源最多 ${MAX_RESOURCES} 项。`;
  for (const [i, r] of d.defaultConflictResources.entries()) { const issue = conflictIssue(r, d.defaultConflictResources); if (issue) return `冲突项 ${i + 1}：${issue}`; }
  return '';
}

// Only render/copy the public projections. Also mask recognizable pasted credentials in free text.
export function safePreview(text: string) {
  return text.replace(/\b(?:sk-[\w-]+|gh[pousr]_\w{12,}|github_pat_\w{12,}|AKIA[A-Z0-9]{16}|xox[baprs]-[\w-]{8,})/gi, '[REDACTED]')
    .replace(/(\b(?:Bearer|Basic)\s+)[\w.+/=~-]+/gi, '$1[REDACTED]')
    .replace(/(\b(?:[\w-]{1,48}[_-])?(?:api[_-]?key|(?:access[_-]?|refresh[_-]?)?token|authorization|password|secret)["']?\s*[:=]\s*|--(?:api-key|token|password|secret)\s+)("(?:\\.|[^"\\])*"|'[^']*'|[^\s,;}'"]+)/gi,
      (_, prefix: string, value: string) => prefix + (value.startsWith('"') ? '"[REDACTED]"' : value.startsWith("'") ? "'[REDACTED]'" : '[REDACTED]'));
}
