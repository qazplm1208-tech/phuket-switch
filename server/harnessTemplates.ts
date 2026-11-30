import type { HarnessAgentConfig, HarnessConfig, SubagentHarnessId } from '../shared/types.js';
import { HARNESS_END, HARNESS_START } from './harnessRules.js';

const title = 'Multi-Agent Harness (Preview / 预览版) · phuket-harness';
const block = (body: string) => `${HARNESS_START}\n${body}\n${HARNESS_END}`;
const length = (s: string) => s.replace(/\r?\n/g, '\r\n').length;

export function strictAntiChatterPreview(c: HarnessConfig, compact = false) {
  const dispatch = c.dispatchOnlyCoordinator
    ? 'Dispatch-only / 主代理仅派单：只拆分目标、定验收标准，用 harness_spawn_agent / harness_run_agent 派给具名专家。除非用户明确要求主代理直接分析或实现，否则不得深究实现细节或写代码。专家在各自工作区和运行时读码、设计、实现、验证。'
    : 'Dispatch-only off. Delegate scoped work via harness_spawn_agent / harness_run_agent.';
  const logs = c.autoRecordWorklog
    ? 'Worklogs / 每轮实现记录：专家每轮自动记录具体做法，主代理日常派单不查日志。仅在交接文档、总结、发布说明需要时用 harness_read_worklogs(agent_id="<single_id>")，每次只查一个代理；严禁唤醒全队合写。'
    : 'Automatic worklogs off. Inspect existing rounds only on demand, one agent per harness_read_worklogs call.';
  const board = c.enableConflictBoard
    ? 'Conflict board / 防冲突：并行派单前用 harness_set_conflict_catalog 或派单参数 conflict_resources 列全可能冲突的命令和资源。harness_board_status 查看状态。执行前必须 board_list / board_claim：被占用就立即取消本次执行，FIFO 排队，改做其他任务，等 [BOARD TURN READY] 通知；空闲则先发占用公告，仅执行完毕后才 board_release。'
    : 'Conflict board off; do not assume commands are serialized.';
  const peers = c.strictAntiChatter
    ? `STRICT ANTI-CHATTER / 严禁无效提问: read files, search symbols, inspect the bus and run permitted checks first. No greetings, acknowledgements, status pings, obvious questions or routine permission requests. Only a blocking contract_query, factual contract_answer, concrete handoff or hard blocker; cite exact paths and symbols in at most 5 bullet lines. Never reply to a handoff or contract_answer except to correct a factual error. Silence is acknowledgement. Limits: ${c.maxPeerMessagesPerTurn}/turn, ${c.maxMessagesPerPair}/pair (ceilings, not quotas).`
    : 'Strict message budgets off. Send only concrete technical questions, answers, handoffs or blockers.';
  const messages = c.strictAntiChatter && compact
    ? `STRICT ANTI-CHATTER / 严禁无效提问：先读文件、查符号、看总线、运行获准检查。禁寒暄、确认、催进度、显而易见的问题和例行请示。仅发阻塞契约的 contract_query、事实性 contract_answer、具体 handoff 或硬性 blocker；至多五行，引用准确路径和符号。除纠正事实错误外不回复交接或答案，沉默即确认。上限 ${c.maxPeerMessagesPerTurn}/turn、${c.maxMessagesPerPair}/pair，不是配额。`
    : peers;
  return [dispatch, logs, board, `${messages} Auto-wake ${c.allowAutoWakePeer ? 'on' : 'off'}.`].join('\n');
}
const tools = 'harness_list_agents: scope disjoint writes. After spawning, run watch_command in the background and end your turn; do not poll. Without a watcher use harness_wait_agent or harness_agent_status. Check harness_list_bus before harness_send_peer_message.';
function agentRow(a: HarnessAgentConfig, c: HarnessConfig) {
  return `${a.id} | ${a.roleName}: ${a.responsibility} | ${a.harnessType} | ${a.workspace || c.defaultWorkspace || '(task workspace)'} (${a.workspaceMode}, ${a.mode}) | ${a.profileId}/${a.model || '(profile model)'}`;
}
function roster(c: HarnessConfig, budget: number) {
  const enabled = c.agents.filter(a => a.enabled), rows = enabled.map(a => agentRow(a, c));
  const full = ['\nEnabled agents:', ...rows].join('\n');
  if (!rows.length) return '\nNo enabled agents.';
  if (length(full) <= budget) return full;
  // Keep complete rows/IDs; never truncate a path or role in a way that suggests different ownership.
  const more = '\nFull roster: harness_list_agents.';
  let result = '\nAgents:';
  for (const [i, row] of rows.entries()) {
    if (length(`${result}\n${row}${more}`) > budget) {
      for (const a of enabled.slice(i)) {
        if (length(`${result} ${a.id}${more}`) > budget) break;
        result += ' ' + a.id;
      }
      break;
    }
    result += '\n' + row;
  }
  return length(result + more) <= budget ? result + more : '';
}
const notes = (c: HarnessConfig) => c.teamInstructions?.trim() ? `\nTeam instructions: ${c.teamInstructions.trim()}` : '';
export function renderHarnessRules(c: HarnessConfig, id: SubagentHarnessId) {
  const max = id === 'antigravity' ? Infinity : id === 'windsurf' ? 1400 : id === 'cursor' ? 1740 : 1800;
  let body = `# ${title}\n${tools}\n${strictAntiChatterPreview(c, id === 'windsurf' || id === 'cursor')}`;
  body += roster(c, max - length(block(body)));
  const custom = notes(c);
  if (length(block(body + custom)) <= max) body += custom;
  return block(body);
}
export function renderHarnessSkill(c: HarnessConfig) {
  return `---\nname: phuket-harness-preview\ndescription: Coordinate scoped workspace agents and resolve cross-agent contracts.\n---\n\n# ${title}\n\n${tools}\n\nAssign a clear deliverable, workspace, owned paths and verification steps to each agent. Readonly agents inspect only. Never put credentials in briefs or bus messages. Review the diff and command results before reporting completion.\n\n${strictAntiChatterPreview(c)}\n${roster(c, Infinity)}${notes(c)}\n`;
}
