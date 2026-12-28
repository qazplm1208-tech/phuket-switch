import type { ProxyBilling, ProxyCharge, ProxyRequestLog } from '@shared/types';

type Log = ProxyRequestLog;
export const unassigned = '__unassigned__';
export const allFilters = { tag: '', provider: '', model: '', wire: '' };
export type LocalFilters = typeof allFilters;
const text = (value: unknown) => typeof value === 'string' ? value.trim() : '';
export const modelOf = (row: Log) => text(row.effectiveModel) || text(row.model) || '—';
export const modelRequest = (row: Log) => row.inference !== false && !('fileAction' in row && row.fileAction != null)
  && !text(row.model).startsWith('files:');

// 旧记录可能同时带匿名诊断和一个由共享缓存键产生的标记，不能把它当成用户会话。
export function conversation(row: Log) {
  const tag = text(row.conversationTag);
  return !tag || row.nativeCache?.continuity === 'anonymous' || row.nativeCache?.diagnostic === 'anonymous'
    ? '' : tag;
}
export function inScope(row: Log, filter: LocalFilters) {
  return modelRequest(row) && (!filter.tag || (conversation(row) || unassigned) === filter.tag)
    && (!filter.provider || row.providerId === filter.provider)
    && (!filter.model || modelOf(row) === filter.model)
    && (!filter.wire || row.upstreamTransport === filter.wire);
}

export function counter(n: unknown): number | undefined {
  return typeof n === 'number' && Number.isSafeInteger(n) && n >= 0 ? n : undefined;
}
export function outcome(row: Log) {
  if (row.outcome === 'not_sent' || row.attempts === 0) return 'not_sent';
  if (row.outcome === 'cancelled' || row.statusCode === 499) return 'cancelled';
  if (row.streamInterrupted || row.outcome === 'truncated') return 'truncated';
  if (row.outcome === 'incomplete') return 'incomplete';
  const ok = Number.isInteger(row.statusCode) && row.statusCode >= 200 && row.statusCode < 300
    && (row.error == null || row.error === '') && (row.outcome == null || row.outcome === 'completed')
    && (row.attempts == null || counter(row.attempts) !== undefined);
  return ok ? 'completed' : 'failed';
}

export function totalTokens(row: Log) {
  const input = counter(row.inputTokens), output = counter(row.outputTokens), total = counter(row.totalTokens);
  const components = (input ?? 0) + (output ?? 0);
  if (total != null && total >= components) return total;
  return input != null && output != null ? counter(components) : undefined;
}

// 两个计数必须在同一条成功记录中配对，不使用日志里可能过期的百分比反推。
export function cachePair(row: Log) {
  const input = counter(row.inputTokens), read = counter(row.cachedTokens);
  if (!modelRequest(row) || outcome(row) !== 'completed' || !input || read == null || read > input) return;
  return { row, input, read };
}

// 万分位整数四舍五入，避免直接对浮点百分比取整；明确区分“没有读数”和“读取为零”。
export function cachePercent(read: number | bigint, input: number | bigint) {
  const n = BigInt(read), d = BigInt(input);
  if (d <= 0n || n < 0n || n > d) return '—';
  const hundredths = (n * 10_000n + d / 2n) / d;
  if (n > 0n && !hundredths) return '<0.01%';
  return String(Number(hundredths) / 100) + '%';
}
const format = new Intl.NumberFormat('zh-CN');
export const tokenCount = (n: bigint | number | undefined) => n == null ? '—' : format.format(n);
const add = (sum: bigint | undefined, n?: number) => n == null ? sum : (sum ?? 0n) + BigInt(n);

export function summarize(rows: Log[]) {
  const pairs: NonNullable<ReturnType<typeof cachePair>>[] = [];
  let input: bigint | undefined, output: bigint | undefined, total: bigint | undefined;
  let pairedInput = 0n, pairedRead = 0n;
  let successes = 0, failed = 0, cancelled = 0, unsent = 0, latency = 0, samples = 0, first = 0, firsts = 0;
  for (const row of rows) {
    if (!modelRequest(row)) continue;
    const status = outcome(row);
    if (status === 'not_sent') { unsent++; continue; }
    if (status === 'cancelled') { cancelled++; continue; }
    const elapsed = counter(row.latencyMs);
    if (elapsed != null) { latency += elapsed; samples++; }
    if (status !== 'completed') { failed++; continue; }
    successes++;
    const ttft = counter(row.firstTokenMs);
    if (ttft != null) { first += ttft; firsts++; }
    input = add(input, counter(row.inputTokens));
    output = add(output, counter(row.outputTokens));
    total = add(total, totalTokens(row));
    const pair = cachePair(row);
    if (pair) {
      pairedInput += BigInt(pair.input);
      pairedRead += BigInt(pair.read);
      pairs.push(pair);
    }
  }
  // 日志按写入顺序从新到旧。趋势仅截取最近 20 个有效配对，汇总不截断。
  const latest = pairs[0];
  return {
    input, output, total, pairedInput, pairedRead, successes, failed, cancelled, unsent,
    requests: successes + failed, coverage: pairs.length,
    weighted: cachePercent(pairedRead, pairedInput),
    latest, latestRate: latest ? cachePercent(latest.read, latest.input) : '—',
    trend: pairs.slice(0, 20).reverse(),
    latency: samples ? latency / samples : null, firstToken: firsts ? first / firsts : null,
  };
}

// 逐笔转为亿分之一点再累计。金额只来自账单，不能按命中率或模型价格估算。
const scale = 100_000_000n;
function units(value: unknown) {
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) return;
  const n = Math.round(value * Number(scale));
  if (Number.isSafeInteger(n)) return BigInt(n);
}
export function amount(value?: bigint) {
  if (value == null) return '—';
  const decimal = String(value % scale).padStart(8, '0').replace(/0+$/, '').padEnd(2, '0');
  return (value / scale).toLocaleString('zh-CN') + '.' + decimal;
}

type Charge = { actual: bigint; read?: bigint; write?: bigint; tier?: ProxyCharge['billedTier'] };
type Entry = 'pending' | 'ambiguous' | Charge;
function readCharge(item: ProxyCharge): Entry {
  const actual = units(item.actualCost);
  if (actual == null) return 'pending';
  const read = units(item.cacheReadCost), write = units(item.cacheWriteCost);
  const charge: Charge = { actual, tier: item.billedTier };
  if (read != null && write != null && read + write <= actual) Object.assign(charge, { read, write });
  return charge;
}
function empty() {
  return {
    matched: 0, pending: 0, ambiguous: 0, other: 0, otherCost: 0n,
    actual: undefined as bigint | undefined, read: undefined as bigint | undefined, write: undefined as bigint | undefined,
    tiers: new Set<ProxyCharge['billedTier']>(),
  };
}
type Summary = ReturnType<typeof empty>;
function record(summary: Summary, entry: Entry, success: boolean) {
  if (typeof entry === 'string') {
    summary.pending++;
    if (entry === 'ambiguous') summary.ambiguous++;
    return;
  }
  summary.actual = (summary.actual ?? 0n) + entry.actual;
  if (!success) { summary.other++; summary.otherCost += entry.actual; }
  if ((!summary.matched || summary.read != null) && entry.read != null && entry.write != null) {
    summary.read = (summary.read ?? 0n) + entry.read;
    summary.write = (summary.write ?? 0n) + entry.write;
  } else {
    summary.read = summary.write = undefined;
  }
  summary.matched++;
  summary.tiers.add(entry.tier);
}

export function localBilling(rows: ProxyRequestLog[], bills?: ProxyBilling | null) {
  const summary = empty();
  const groups = new Map<string, Summary & { tag: string; time: string }>();
  const charges = new Map<string, Entry>();
  if (bills) {
    const eligible = new Set(bills.eligible);
    const index = new Map<string, Entry>();
    for (const item of bills.items) {
      index.set(item.logId, index.has(item.logId) ? 'ambiguous' : readCharge(item));
    }
    for (const id of bills.ambiguous) index.set(id, 'ambiguous');
    for (const row of rows) {
      const status = outcome(row);
      if (!modelRequest(row) || status === 'not_sent' || !row.id || !eligible.has(row.id) || charges.has(row.id)) continue;
      const entry = index.get(row.id) ?? 'pending';
      charges.set(row.id, entry);
      const tag = conversation(row);
      const group = groups.get(tag) ?? { ...empty(), tag, time: row.createdAt };
      record(summary, entry, status === 'completed');
      record(group, entry, status === 'completed');
      groups.set(tag, group);
    }
  }
  return { ...summary, charges, groups: [...groups.values()] };
}
