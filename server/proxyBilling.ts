import type { ProxyBilling, ProxyCharge, ProxyRequestLog } from '../shared/types.js';
import { ApiError, isPhuketApiHost, now, own } from './common.js';
import type { SwitchDb } from './db.js';
import type { PhuketClient } from './phuketClient.js';

type Row = Record<string, unknown>;
type Candidate = ProxyRequestLog & { phuketGroupId: number };
type MatchWindow = Pick<Candidate, 'id' | 'cachedTokens'> & { start: number; end: number };
const pages = 10;
const skew = 1500;
// 账单可能在本机收到结束帧后才入账。只有服务端同时给出耗时且其请求区间与本地重叠，才允许额外延迟。
const postDelay = 5000;
const nonnegative = (value: unknown) => {
  if (typeof value !== 'number' && (typeof value !== 'string' || !/^\d+(?:\.\d+)?(?:e[+-]?\d+)?$/i.test(value))) return;
  const result = Number(value);
  return Number.isFinite(result) && result >= 0 ? result : undefined;
};
function count(value: unknown) {
  const n = nonnegative(value);
  return n != null && Number.isSafeInteger(n) ? n : undefined;
}
function readCharge(row: Row): Omit<ProxyCharge,'logId'> | undefined {
  const actualCost = nonnegative(row.actual_cost);
  if (actualCost == null) return;
  const charge: Omit<ProxyCharge,'logId'> = {actualCost};
  const tier = row.service_tier;
  if (tier === 'standard' || tier === 'default' || tier === 'auto' || tier === 'fast' ||
      tier === 'priority' || tier === 'ultrafast' || tier === 'flex') charge.billedTier = tier;
  const read = nonnegative(row.cache_read_cost) ?? (count(row.cache_read_tokens) === 0 ? 0 : undefined);
  const write = nonnegative(row.cache_creation_cost ?? row.cache_write_cost) ??
    (count(row.cache_creation_tokens ?? row.cache_write_tokens) === 0 ? 0 : undefined);
  const input = nonnegative(row.input_cost), output = nonnegative(row.output_cost);
  if (read == null || write == null) return charge;
  if (read === 0 && write === 0) return {...charge,cacheReadCost:0,cacheWriteCost:0};
  if (input == null || output == null) return charge;
  // 不同版本的明细可能展示倍率前或倍率后金额。合计与实扣不符时不推算缓存花费。
  const sum = read + write + input + output;
  const multiplier = [nonnegative(row.rate_multiplier),1].find(m => m != null && Math.abs(sum*m - actualCost) <= 5e-8);
  if (multiplier != null) {
    charge.cacheReadCost = Number((read * multiplier).toFixed(8));
    charge.cacheWriteCost = Number((write * multiplier).toFixed(8));
  }
  return charge;
}

function key(group: number, model: string, input: number, output: number) {
  return JSON.stringify([group, model, input, output]);
}
function date(ms: number) {
  // 官网查询固定使用 Asia/Shanghai，按同一时区划分日期，避免跨日漏账。
  return new Date(ms+8*3600_000).toISOString().slice(0,10);
}

function billingIndex(logs: Candidate[]) {
  const index = new Map<string, MatchWindow[]>(), seen = new Set<string>();
  const eligible: string[] = [];
  let received = 0, overlap = false;
  let earliest = Infinity, latest = -Infinity;
  for (const log of logs) {
    if (log.attempts === 0 || log.inputTokens == null || log.outputTokens == null) continue;
    // 每条本地记录只解析一次；查询日期范围与候选匹配共用本轮的时间窗口。
    const start = Date.parse(log.createdAt);
    if (!Number.isFinite(start)) continue;
    const end = start + log.latencyMs;
    earliest = Math.min(earliest,start);
    latest = Math.max(latest,end);
    const model = log.effectiveModel || log.model;
    if (!model) continue;
    const id = key(log.phuketGroupId, model, log.inputTokens, log.outputTokens);
    const list = index.get(id) ?? [];
    list.push({id:log.id,cachedTokens:log.cachedTokens,start,end});
    index.set(id, list); eligible.push(log.id);
  }
  // 一条账单对应多轮，或同一轮能对应多条账单，都不得择近猜测，也不能把一笔钱算两次。
  const matches = new Map<string, ProxyCharge>(), ambiguous = new Set<string>();
  function observe(row: Row) {
    const id = row.id;
    if ((typeof id === 'string' && id.length > 0) || typeof id === 'number') {
      if (seen.has(String(id))) { overlap = true; return; }
      seen.add(String(id));
    }
    // 分页与匹配共用去重口径。非目标模型也占用一行；没有编号的记录不能猜测为同一笔。
    received++;
    const group = count(row.group_id ?? own(row.group).id ?? own(row.api_key).group_id);
    const input = count(row.input_tokens), output = count(row.output_tokens);
    const read = count(row.cache_read_tokens ?? 0), write = count(row.cache_creation_tokens ?? row.cache_write_tokens ?? 0);
    const at = typeof row.created_at === 'string' ? Date.parse(row.created_at) : NaN;
    if (!group || !Number.isFinite(at) || typeof row.model !== 'string' ||
        input == null || output == null || read == null || write == null) return;
    const possible = index.get(key(group, row.model, input+read+write, output))?.filter(({start,end,cachedTokens})=>{
      if (cachedTokens != null && cachedTokens !== read) return false;
      if (at < start-skew || at > end+postDelay) return false;
      if (at <= end+skew) return true;
      const duration = count(row.duration_ms);
      return !!duration && at-duration >= start-skew && at-duration <= end;
    });
    if (!possible?.length) return;
    const cost = readCharge(row);
    for (const log of possible) {
      if (possible.length !== 1 || matches.has(log.id) || !cost) ambiguous.add(log.id);
      else matches.set(log.id, {logId:log.id,...cost});
    }
  }
  function finish(partial: boolean): ProxyBilling {
    // 页边界已重叠且未补齐，缺失行可能正是同一请求的第二笔。保留待核对项，不确认金额。
    const items = partial && overlap ? [] : [...matches.values()].filter(v=>!ambiguous.has(v.logId));
    return {items,eligible,ambiguous:[...ambiguous],partial,checkedAt:now()};
  }
  return { observe, finish, earliest, latest, get received() { return received; }, get overlap() { return overlap; } };
}

export function reconcileBilling(logs: Candidate[], ledger: Row[], partial = false): ProxyBilling {
  const index = billingIndex(logs);
  for (const row of ledger) index.observe(row);
  return index.finish(partial);
}

const active = new WeakMap<SwitchDb, {owner:number; task:Promise<ProxyBilling>}>();
export async function loadProxyBilling(db: SwitchDb, client: PhuketClient): Promise<ProxyBilling> {
  const account = db.state('phuketSession')?.account;
  if (!account) throw new ApiError(401,'LOGIN_REQUIRED','请先登录 PhuketAI 账户以核对账单。');
  const running = active.get(db);
  if (running?.owner === account.id) return running.task;
  const task = fetchBills(db, client, account.id);
  active.set(db,{owner:account.id,task});
  try { return await task; }
  finally { if (active.get(db)?.task === task) active.delete(db); }
}
async function fetchBills(db: SwitchDb, client: PhuketClient, owner: number): Promise<ProxyBilling> {
  const access = () => {
    const session = db.state('phuketSession');
    if (!session || session.account.id !== owner) throw new ApiError(409,'ACCOUNT_CHANGED','账号已切换，请刷新账单。');
    return session.token;
  };
  const groups = new Map(db.providers().filter(p=>isPhuketApiHost(p.baseUrl)).map(p=>[p.id,p.phuketGroupId]));
  const logs = db.billingLogs(owner).flatMap(log=>{
    // 旧版记录没有分组快照，只允许仍然指向官网的原供应商参与核对。
    const phuketGroupId = log.phuketGroupId ?? (log.attempts == null && log.providerId ? groups.get(log.providerId) : undefined);
    return phuketGroupId ? [{...log,phuketGroupId}] : [];
  });
  const index = billingIndex(logs);
  if (!Number.isFinite(index.earliest)) return index.finish(false);
  const from = date(index.earliest-skew);
  const to = date(index.latest+postDelay);
  const signal = AbortSignal.timeout(35_000);
  let partial = true, expected: number | undefined;
  for (let page=1; page<=pages; page++) {
    try {
      const {rows,total} = await client.billingPage(access(),from,to,page,signal);
      access();
      const before = index.received;
      for (const row of rows) index.observe(row);
      // 后续页可能不带总数或总数回落，不能据此把缺失的尾页当成已核对。
      const declared = count(total);
      if (declared != null) expected = Math.max(expected ?? 0,declared);
      if (expected != null ? index.received >= expected : rows.length < 100) {
        partial = expected == null && index.overlap;
        break;
      }
      if (index.received === before) break;
    } catch {
      access();
      if (!index.received) throw new ApiError(502,'BILLING_UNAVAILABLE','网站账单暂时无法读取，请检查登录状态后重试。本地用量仍可查看。');
      break;
    }
  }
  access();
  return index.finish(partial);
}
