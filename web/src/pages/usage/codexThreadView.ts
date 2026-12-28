import type { CodexThreadPage } from '@shared/types';

export type ThreadRow = CodexThreadPage['items'][number];
const fullId = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const linkStart = /^codex:\/\/threads\//i;

// 只取本机查询所需的对话编号，不打开链接，也不传递附加参数。
export function threadSearch(raw: string): { query: string; error?: string } {
  const value = raw.trim();
  const linked = linkStart.test(value);
  const id = linked ? value.replace(linkStart, '').split(/[?#]/, 1)[0].replace(/\/$/, '') : value;
  if (fullId.test(id) && !/^0+(-0+)+$/.test(id)) return { query: id.toLowerCase() };
  if (/^codex:/i.test(value) || value.includes('://') || fullId.test(value)) {
    return { query: '', error: '链接或 ID 格式不对。请从 Codex 复制完整的 codex://threads/… 对话链接。' };
  }
  if (/^[a-f0-9]{8}$/i.test(value)) {
    return { query: '', error: '短 ID 只能用于核对。请粘贴完整对话链接、完整 ID 或输入标题。' };
  }
  if (value.length > 200 || [...value].length > 100 || /\p{Cc}/u.test(value)) {
    return { query: '', error: '请输入不超过 100 字的单行标题，或粘贴完整对话链接。' };
  }
  return { query: value };
}

export function threadTitle(row: ThreadRow) {
  const title = row.title.trim();
  return !title || title === '未命名对话 · ' + row.shortId ? '未命名对话' : title;
}

const time = new Intl.DateTimeFormat('zh-CN', { year: 'numeric', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false });
export function threadIdentity(row: ThreadRow) {
  const stamp = new Date(row.updatedAt * 1000);
  return '短 ID ' + row.shortId + ' · ' + (Number.isFinite(stamp.getTime()) ? time.format(stamp) : '时间未知');
}

export function checkedRoute(page: CodexThreadPage, query: string) {
  if (fullId.test(query) && page.items.length &&
    (page.items.length !== 1 || page.next || page.items[0].shortId !== query.slice(0, 8))) {
    throw new Error('链接没有唯一匹配的对话，请重新复制完整链接并刷新。');
  }
  if (page.target === 'openai') return '来源：API 供应商 → 目标：官方订阅';
  if (page.target === 'custom') return '来源：官方订阅 → 目标：当前 API 供应商';
  throw new Error('未能确认目标线路，请刷新列表。');
}

export function rowBlocked(row: ThreadRow, rows: ThreadRow[]) {
  if (row.busy) return '对话正在进行，结束后请刷新。';
  if (rows.some(other => other.ticket !== row.ticket && other.shortId === row.shortId &&
      other.updatedAt === row.updatedAt && threadTitle(other) === threadTitle(row))) {
    return '同名且短 ID 和时间相同，请粘贴完整对话链接核对。';
  }
  return '';
}
