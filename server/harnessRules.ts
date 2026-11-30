import { conflict } from './common.js';
import { markedRule } from './markedRule.js';
import { subagentBlock } from './subagentRules.js';

export const HARNESS_START = '<!-- PHUKET_SWITCH_HARNESS_START -->';
export const HARNESS_END = '<!-- PHUKET_SWITCH_HARNESS_END -->';
const rule = markedRule(HARNESS_START, HARNESS_END, 'harness');
export const harnessBlock = rule.read;
export function editHarnessBlock(src: string, block: string | null) {
  const next = rule.edit(src, block);
  if (subagentBlock(src) !== subagentBlock(next)) throw conflict('Overlapping harness and subagent rule markers; the file was not changed.');
  return next;
}
