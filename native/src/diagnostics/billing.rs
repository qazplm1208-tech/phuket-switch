//! 只将当前账号的本地请求和官网账单做双向唯一匹配。绝不按最接近的时间猜费用。
use super::{
    MAX_ID,
    insights::{Kind, Outcome, Reading, counter},
    number, official, s, timestamp,
};
use crate::{Core, Error, Result, cloud, now};
use chrono::{DateTime, TimeDelta, Utc};
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, LazyLock, Weak},
    time::Duration,
};
use tokio::time::{Instant, timeout_at};
use url::Url;

const SKEW: i64 = 1_500;
const POST_DELAY: i64 = 5_000;
const PAGES: usize = 10;
const PAGE_SIZE: usize = 100;

const SCALE: f64 = 100_000_000.0;
const MAX_DECIMAL_BYTES: usize = 512;
static DECIMAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?$").expect("账单数字格式")
});

// 分页总数不是对账证据。仍按原有口径决定是否翻页，不能因单据校验收紧而多查一页。
fn page_total(value: &Value) -> Option<u64> {
    if value.as_str().is_some_and(|v| !DECIMAL.is_match(v)) {
        return None;
    }
    number(value)
        .filter(|n| n.fract() == 0.0 && (0.0..=MAX_ID as f64).contains(n))
        .map(|v| v as u64)
}

fn decimal(text: &str) -> bool {
    text.len() <= MAX_DECIMAL_BYTES && DECIMAL.is_match(text)
}

fn nonnegative(value: &Value) -> Option<f64> {
    if value.as_str().is_some_and(|s| !decimal(s)) {
        return None;
    }
    let n = number(value).filter(|&n| n >= 0.0)?;
    if n == 0.0
        && let Some(text) = value.as_str()
    {
        let base = text.split(['e', 'E']).next()?;
        if base.bytes().any(|b| matches!(b, b'1'..=b'9')) {
            return None;
        }
    }
    Some(n)
}

// 从十进制原文移动小数点，不展开指数。计数必须整除；金额只按逐笔展示单位取整。
fn decimal_units(text: &str, cost: bool) -> Option<u64> {
    if !decimal(text) {
        return None;
    }
    let (base, exp) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    let (whole, fraction) = base.split_once('.').unwrap_or((base, ""));
    let point = whole.len() as i64 + i64::from(exp.parse::<i32>().ok()?) + if cost { 8 } else { 0 };
    let mut units = 0_u64;
    for (i, digit) in whole.bytes().chain(fraction.bytes()).enumerate() {
        if (i as i64) < point {
            units = units * 10 + u64::from(digit - b'0');
            if units > MAX_ID as u64 {
                return None;
            }
        } else if cost {
            units += u64::from(i as i64 == point && digit >= b'5');
            break;
        } else if digit != b'0' {
            return None;
        }
    }
    let padding = point - (whole.len() + fraction.len()) as i64;
    if padding > 0 && units != 0 {
        units = units.checked_mul(10_u64.checked_pow(padding as u32)?)?;
    }
    (units <= MAX_ID as u64).then_some(units)
}

fn count(value: &Value) -> Option<u64> {
    match value.as_str() {
        Some(text) => decimal_units(text, false),
        None => counter(value),
    }
}

// 不足半个单位的正实扣不能显示为免费；真实零仍然可核对。
pub(super) fn units(n: f64) -> Option<u64> {
    let scaled = (n * SCALE).round();
    (n == 0.0 || (1.0..=MAX_ID as f64).contains(&scaled)).then_some(scaled as u64)
}

// 只有重新读回同一个定点数时才输出换算值，避免大额二次舍入多一单位。
pub(super) fn points(units: u128) -> Option<f64> {
    let value = units as f64 / SCALE;
    ((value * SCALE).round() as u128 == units).then_some(value)
}

pub(super) fn possible_request(row: &Value) -> bool {
    let entry = Reading::new(row);
    // 取消、断流、失败也可能有唯一实扣。未发送、非模型、明确无效的次数不能抢占单据。
    entry.kind == Kind::Model
        && entry.outcome != Outcome::Unsent
        && (row["attempts"].is_null() || count(&row["attempts"]).is_some_and(|n| n > 0))
}

fn first<'a>(values: &[&'a Value]) -> &'a Value {
    values
        .iter()
        .copied()
        .find(|v| !v.is_null())
        .unwrap_or(&Value::Null)
}

fn cache_parts(row: &Value, paid: u64) -> Option<(f64, f64)> {
    let cost = |v: &Value, tokens: &Value| {
        if v.is_null() && count(tokens) == Some(0) {
            Some(0.0)
        } else {
            nonnegative(v)
        }
    };
    let read = cost(&row["cache_read_cost"], &row["cache_read_tokens"])?;
    let write = cost(
        first(&[&row["cache_creation_cost"], &row["cache_write_cost"]]),
        first(&[&row["cache_creation_tokens"], &row["cache_write_tokens"]]),
    )?;
    if read == 0.0 && write == 0.0 {
        return Some((0.0, 0.0));
    }
    let total = nonnegative(&row["input_cost"])? + nonnegative(&row["output_cost"])? + read + write;
    let mut verified = None;
    // 兼容倍率前与倍率后明细：总价必须在同一展示单位内相等，分别取整后也不能超过实扣。
    for factor in nonnegative(&row["rate_multiplier"])
        .into_iter()
        .chain([1.0])
    {
        if units(total * factor) != Some(paid) {
            continue;
        }
        let scale = |v: f64| {
            let amount = v * factor;
            if v > 0.0 && factor > 0.0 && amount == 0.0 {
                return None;
            }
            let n = units(amount)?;
            // 原值已验证能显示为 n；换算后反而错位时沿用该原值。
            Some((n, points(u128::from(n)).unwrap_or(amount)))
        };
        let (read_units, read_cost) = scale(read)?;
        let (write_units, write_cost) = scale(write)?;
        let parts = (read_cost, write_cost);
        if read_units + write_units > paid || verified.is_some_and(|prev| prev != parts) {
            return None;
        }
        verified = Some(parts);
    }
    verified
}

fn charge(row: &Value) -> Option<Value> {
    let raw = &row["actual_cost"];
    let actual = nonnegative(raw)?;
    let paid = units(actual)?;
    // 账单若给了原文，额外核对转为现有数字接口后，页面会不会读成另一笔金额。
    if let Some(text) = raw.as_str()
        && decimal_units(text, true)? != paid
    {
        return None;
    }
    let mut result = json!({"actualCost":actual});
    if matches!(
        s(row, "service_tier"),
        "standard" | "default" | "auto" | "fast" | "priority" | "ultrafast" | "flex"
    ) {
        result["billedTier"] = row["service_tier"].clone();
    }
    if let Some((read, write)) = cache_parts(row, paid) {
        let cost = |value: f64| if value == 0.0 { json!(0) } else { json!(value) };
        result["cacheReadCost"] = cost(read);
        result["cacheWriteCost"] = cost(write);
    }
    Some(result)
}

struct Candidate<'a> {
    id: &'a str,
    start: i64,
    end: i64,
    cached: Option<u64>,
}

impl Candidate<'_> {
    fn accepts(&self, at: i64, read: u64, duration: Option<u64>) -> bool {
        if self.cached.is_some_and(|v| v != read)
            || at < self.start - SKEW
            || at > self.end + POST_DELAY
        {
            return false;
        }
        if at <= self.end + SKEW {
            return true;
        }
        // 较晚入账时，服务端给出的请求起点必须落在本地请求区间内。
        duration
            .is_some_and(|ms| ms > 0 && (self.start - SKEW..=self.end).contains(&(at - ms as i64)))
    }
}

type MatchKey<'a> = (u64, &'a str, u64, u64);

struct Receipt<'a> {
    log_id: &'a str,
    at: i64,
    read: u64,
    write: u64,
    item: Value,
}

impl Receipt<'_> {
    fn confirm_repeat(&mut self, next: &Self) -> bool {
        // 同一候选已限定分组、模型和总用量。另核对时间及读写拆分，实扣不套用明细求和的容差。
        if self.log_id != next.log_id
            || self.at != next.at
            || self.read != next.read
            || self.write != next.write
            || self.item["actualCost"] != next.item["actualCost"]
        {
            return false;
        }
        // 只保留各页独立核实且一致的分项，后续页不能补回有分歧的字段。
        let fields = self.item.as_object_mut().expect("已核对的账单金额");
        if ["cacheReadCost", "cacheWriteCost"]
            .iter()
            .any(|&key| fields.get(key).and_then(Value::as_f64) != next.item[key].as_f64())
        {
            fields.remove("cacheReadCost");
            fields.remove("cacheWriteCost");
        }
        if fields.get("billedTier") != next.item.get("billedTier") {
            fields.remove("billedTier");
        }
        true
    }
}

#[derive(Default)]
struct Index<'a> {
    candidates: HashMap<MatchKey<'a>, Vec<Candidate<'a>>>,
    eligible: Vec<&'a str>,
    start: Option<i64>,
    end: Option<i64>,
    // 只保留核对结果的位置，不保留原始账单。None 表示首条记录无法唯一确认。
    seen: HashMap<String, Option<usize>>,
    received: usize,
    overlap: bool,
    matched: HashSet<&'a str>,
    items: Vec<Receipt<'a>>,
    uncertain: HashSet<&'a str>,
    ambiguous: Vec<&'a str>,
}

impl<'a> Index<'a> {
    fn new(rows: &'a [Value], legacy: &HashMap<&str, u64>) -> Self {
        let mut index = Self::default();
        let mut log_ids = HashSet::new();
        for row in rows {
            if !possible_request(row) {
                continue;
            }
            // 新版只认日志快照。没有快照的旧记录仅允许仍指向官网的原供应商。
            let group = if row["phuketGroupId"].is_null() && row["attempts"].is_null() {
                let provider = s(row, "providerId");
                if provider.trim().is_empty() {
                    continue;
                }
                legacy.get(provider).copied()
            } else {
                count(&row["phuketGroupId"])
            };
            let (Some(group), Some(input), Some(output), Some(time), Some(latency)) = (
                group.filter(|&x| x > 0),
                count(&row["inputTokens"]),
                count(&row["outputTokens"]),
                timestamp(&row["createdAt"]),
                count(&row["latencyMs"]),
            ) else {
                continue;
            };
            let id = s(row, "id");
            let model = row["effectiveModel"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(s(row, "model"));
            let cached = count(&row["cachedTokens"]);
            if matches!(model.trim(), "" | "—")
                || id.trim().is_empty()
                || (!row["cachedTokens"].is_null() && cached.is_none_or(|n| n > input))
            {
                continue;
            }
            let start = time.timestamp_millis();
            let end = start + latency as i64;
            index.start = Some(index.start.map_or(start, |v| v.min(start)));
            index.end = Some(index.end.map_or(end, |v| v.max(end)));
            // 账单回包按日志编号定位。两个有效候选共用编号时，不按出现顺序指定归属。
            if log_ids.insert(id) {
                index.eligible.push(id);
            } else {
                index.mark_ambiguous(id);
            }
            index
                .candidates
                .entry((group, model, input, output))
                .or_default()
                .push(Candidate {
                    id,
                    start,
                    end,
                    cached,
                });
        }
        index
    }

    fn mark_ambiguous(&mut self, id: &'a str) {
        if self.uncertain.insert(id) {
            self.ambiguous.push(id);
        }
    }

    fn match_receipt(&mut self, row: &Value) -> Option<Receipt<'a>> {
        let group = first(&[
            &row["group_id"],
            &row["group"]["id"],
            &row["api_key"]["group_id"],
        ]);
        let write = first(&[&row["cache_creation_tokens"], &row["cache_write_tokens"]]);
        let optional = |v: &Value| if v.is_null() { Some(0) } else { count(v) };
        let read = optional(&row["cache_read_tokens"])?;
        let write = optional(write)?;
        let at = timestamp(&row["created_at"])?.timestamp_millis();
        let key = (
            count(group)?,
            s(row, "model"),
            count(&row["input_tokens"])? + read + write,
            count(&row["output_tokens"])?,
        );
        let candidates = self.candidates.get(&key)?;
        let duration = count(&row["duration_ms"]);
        let possible: Vec<_> = candidates
            .iter()
            .filter(|log| log.accepts(at, read, duration))
            .map(|log| log.id)
            .collect();
        if let [id] = possible.as_slice()
            && let Some(mut item) = charge(row)
        {
            item["logId"] = json!(id);
            return Some(Receipt {
                log_id: id,
                at,
                read,
                write,
                item,
            });
        }
        for id in possible {
            self.mark_ambiguous(id);
        }
        None
    }

    fn observe(&mut self, row: &Value) {
        let hit = self.match_receipt(row);
        let identity = match &row["id"] {
            Value::String(id) if !id.is_empty() => Some(id.clone()),
            Value::Number(id) => {
                Some(count(&row["id"]).map_or_else(|| id.to_string(), |n| n.to_string()))
            }
            _ => None,
        };
        if let Some(previous) = identity.as_ref().and_then(|id| self.seen.get(id)).copied() {
            self.overlap = true;
            // 同编号每个版本都参与排除，不能由页序决定哪段对话入账。
            if let Some(position) = previous {
                let first = &mut self.items[position];
                if hit.as_ref().is_some_and(|next| first.confirm_repeat(next)) {
                    return;
                }
                let id = first.log_id;
                self.mark_ambiguous(id);
            }
            if let Some(hit) = hit {
                self.mark_ambiguous(hit.log_id);
            }
            return;
        }
        // 非目标模型也占用一行；没有编号的记录不能猜测为同一笔。
        self.received += 1;
        let position = hit.and_then(|hit| {
            if !self.matched.insert(hit.log_id) {
                self.mark_ambiguous(hit.log_id);
                return None;
            }
            self.items.push(hit);
            Some(self.items.len() - 1)
        });
        if let Some(id) = identity {
            self.seen.insert(id, position);
        }
    }

    fn finish(mut self, partial: bool) -> Value {
        // 已发现重复且仍缺行，不能排除缺失账单造成的冲突。保留待核对项，不确认金额。
        if partial && self.overlap {
            self.items.clear();
        }
        let items: Vec<_> = self
            .items
            .into_iter()
            .filter(|hit| !self.uncertain.contains(hit.log_id))
            .map(|hit| hit.item)
            .collect();
        json!({"items":items,"eligible":self.eligible,"ambiguous":self.ambiguous,"partial":partial,"checkedAt":now()})
    }
}

fn date(ms: i64) -> Result<String> {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .and_then(|v| v.checked_add_signed(TimeDelta::hours(8)))
        .map(|v| v.format("%Y-%m-%d").to_string())
        .ok_or_else(|| Error::bad("请求记录时间无效。"))
}

fn owner(core: &Core) -> Result<Option<i64>> {
    let session = core.db.get("phuketSession")?;
    Ok(session["account"]["id"]
        .as_i64()
        .filter(|&id| id > 0 && !s(&session, "token").is_empty()))
}

fn check_owner(core: &Core, expected: i64) -> Result<()> {
    if owner(core)? != Some(expected) {
        return Err(Error::new(
            409,
            "ACCOUNT_CHANGED",
            "账号已切换，请刷新账单。",
        ));
    }
    Ok(())
}

fn page_rows(data: &Value) -> Option<&[Value]> {
    data.as_array()
        .or_else(|| {
            ["logs", "items", "list", "data"]
                .iter()
                .find_map(|&key| data[key].as_array())
        })
        .map(Vec::as_slice)
}

async fn fetch<F, Fut>(core: &Core, account: i64, mut load_page: F) -> Result<Value>
where
    F: FnMut(Value) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    // 账号已在请求入口固定。只把本地取样移到阻塞线程，绝不在后台续发网站请求。
    let local = core.clone();
    let (logs, providers) = tokio::task::spawn_blocking(move || -> Result<_> {
        check_owner(&local, account)?;
        Ok((local.db.billing_logs(account)?, local.db.snapshot()?))
    })
    .await??;
    let mut index = {
        let legacy = providers
            .iter()
            .filter(|p| Url::parse(s(p, "baseUrl")).is_ok_and(|url| official(&url)))
            .filter_map(|p| Some((s(p, "id"), count(&p["phuketGroupId"])?)))
            .collect();
        Index::new(&logs, &legacy)
    };
    drop(providers);
    let (Some(start), Some(end)) = (index.start, index.end) else {
        check_owner(core, account)?;
        return Ok(index.finish(false));
    };
    let (from, to) = (date(start - SKEW)?, date(end + POST_DELAY)?);
    let deadline = Instant::now() + Duration::from_secs(35);
    let mut expected = None;
    let mut partial = true;
    for page in 1..=PAGES {
        check_owner(core, account)?;
        let query = json!({"start_date":from,"end_date":to,"page":page,"page_size":PAGE_SIZE});
        let data = timeout_at(deadline, load_page(query))
            .await
            .ok()
            .and_then(Result::ok);
        check_owner(core, account)?;
        let Some(rows) = data.as_ref().and_then(page_rows) else {
            if index.received == 0 {
                return Err(Error::new(
                    502,
                    "BILLING_UNAVAILABLE",
                    "网站账单暂时无法读取，请检查登录状态后重试。本地用量仍可查看。",
                ));
            }
            break;
        };
        let before = index.received;
        for row in rows {
            index.observe(row);
        }
        // 后续页缺少总数或总数回落时，仍检查本轮已知的最大总数。
        expected = expected.max(data.as_ref().and_then(|v| page_total(&v["total"])));
        if expected.map_or(rows.len() < PAGE_SIZE, |n| index.received as u64 >= n) {
            partial = expected.is_none() && index.overlap;
            break;
        }
        if index.received == before {
            break;
        }
    }
    check_owner(core, account)?;
    Ok(index.finish(partial))
}

type Bill = tokio::sync::OnceCell<Result<Value>>;
type Flights = HashMap<(PathBuf, i64), Weak<Bill>>;

/// 只合并同一数据库、同一账号正在进行的查询。最后一个等待者离开后不缓存账单。
pub(super) async fn load(core: &Core) -> Result<Value> {
    static RUNNING: LazyLock<Mutex<Flights>> = LazyLock::new(Mutex::default);
    let account = owner(core)?
        .ok_or_else(|| Error::new(401, "LOGIN_REQUIRED", "请先登录 PhuketAI 账户以核对账单。"))?;
    let key = (core.data.clone(), account);
    let flight = {
        let mut running = RUNNING.lock();
        running.retain(|_, task| task.strong_count() > 0);
        if let Some(task) = running.get(&key).and_then(Weak::upgrade) {
            task
        } else {
            let task = Arc::new(Bill::new());
            running.insert(key, Arc::downgrade(&task));
            task
        }
    };
    let result = flight
        .get_or_init(|| {
            fetch(core, account, |params| async move {
                cloud::remote(core, "GET", "usage", &params).await
            })
        })
        .await;
    check_owner(core, account)?;
    result.clone()
}

#[cfg(test)]
#[path = "billing_evidence_tests.rs"]
mod evidence_tests;

#[cfg(test)]
mod tests {
    use super::super::{
        conversation_costs,
        tests::{isolated, patch, row},
    };
    use super::*;

    pub(super) fn bill() -> Value {
        json!({"id":1201,"model":"gpt-test","group_id":37,"created_at":"2026-12-19T02:01:05.500Z",
            "service_tier":"priority","input_tokens":75,"cache_creation_tokens":25,"cache_read_tokens":900,"output_tokens":11,
            "input_cost":0.0005,"cache_creation_cost":0.0001,"cache_read_cost":0.0012,"output_cost":0.0002,
            "rate_multiplier":0.5,"actual_cost":0.001,"api_key":{"key":"不能返回的字段"}})
    }

    pub(super) fn reconcile(rows: &[Value], ledger: &[Value]) -> Value {
        let mut index = Index::new(rows, &HashMap::new());
        for receipt in ledger {
            index.observe(receipt);
        }
        index.finish(false)
    }

    #[test]
    fn unique_matching_cache_multiplier_duplicate_pages_and_missing_details() {
        let rows = [
            row("a"),
            patch(
                row("b"),
                json!({"outputTokens":22,"conversationTag":"另一轮"}),
            ),
            patch(row("c"), json!({"attempts":0})),
        ];
        let mut charges = vec![bill(), bill()];
        for (i, change) in [
            json!({"model":"other"}),
            json!({"created_at":"2026-12-19T02:01:07Z"}),
            json!({"group_id":1}),
            json!({"output_tokens":10}),
            json!({"cache_read_tokens":899,"input_tokens":76}),
            json!({"input_tokens":77}),
            json!({"created_at":"无效时间"}),
        ]
        .into_iter()
        .enumerate()
        {
            charges.push(patch(patch(bill(), change), json!({"id":i})));
        }
        charges.push(patch(
            bill(),
            json!({"id":1202,"output_tokens":"22","actual_cost":"0.0007","service_tier":"未知值"}),
        ));
        let result = reconcile(&rows, &charges);
        assert_eq!(result["eligible"], json!(["a", "b"]));
        assert_eq!(
            result["items"],
            json!([
                {"logId":"a","billedTier":"priority","actualCost":0.001,"cacheReadCost":0.0006,"cacheWriteCost":0.00005},
                {"logId":"b","actualCost":0.0007}
            ])
        );
        assert!(!result.to_string().contains("不能返回"));
        let cost = conversation_costs(&rows, &result);
        assert_eq!(cost["actual"], 0.0017);
        assert!(cost["read"].is_null());
        assert_eq!(cost["groups"][0]["tiers"], "Fast");
        assert_eq!(cost["groups"][0]["read"], 0.0006);
        assert_eq!(cost["groups"][1]["actual"], 0.0007);
    }

    #[test]
    fn ambiguous_matches_are_discarded_in_both_directions() {
        for conflict in [
            reconcile(&[row("a")], &[bill(), patch(bill(), json!({"id":1203}))]),
            reconcile(&[row("a"), row("b")], &[bill()]),
            reconcile(&[row("a")], &[patch(bill(), json!({"actual_cost":null}))]),
        ] {
            assert_eq!(conflict["items"], json!([]));
            assert_eq!(conflict["ambiguous"][0], "a");
            let costs = conversation_costs(&[row("a")], &conflict);
            assert!(costs["actual"].is_null());
            assert_eq!(costs["pending"], 1);
            assert_eq!(costs["uncertain"], 1);
        }
        let free = reconcile(
            &[row("a")],
            &[patch(bill(), json!({"actual_cost":0,"rate_multiplier":0}))],
        );
        assert_eq!(free["items"][0]["actualCost"].as_f64(), Some(0.0));
        let delayed = patch(bill(), json!({"created_at":"2026-12-19T02:01:09Z"}));
        for (duration, hits) in [(0, 0), (800, 0), (5000, 1), (45000, 0)] {
            let result = reconcile(
                &[row("a")],
                &[patch(delayed.clone(), json!({"duration_ms":duration}))],
            );
            assert_eq!(result["items"].as_array().unwrap().len(), hits);
        }
    }

    #[test]
    fn changed_receipt_blocks_both_dialogues_but_not_unrelated_charges() {
        let a = patch(
            row("甲"),
            json!({"phuketGroupId":155,"model":"gpt-6.3-astra","effectiveModel":"gpt-6.3-astra",
                "inputTokens":8403,"cachedTokens":8400,"outputTokens":5}),
        );
        let b = patch(
            a.clone(),
            json!({"id":"乙","inputTokens":8404,"cachedTokens":8401,"conversationTag":"乙"}),
        );
        let c = patch(
            a.clone(),
            json!({"id":"丙","outputTokens":8,"conversationTag":"丙"}),
        );
        let rows = [a, b, c];
        let first = json!({"id":1201,"group_id":155,"model":"gpt-6.3-astra",
            "created_at":"2026-12-19T02:01:03Z","input_tokens":3,"cache_read_tokens":8400,
            "output_tokens":5,"rate_multiplier":0.08,"actual_cost":0.00028672});
        let other = patch(
            first.clone(),
            json!({"id":"1201","cache_read_tokens":8401,"actual_cost":0.00028675}),
        );
        let stable = patch(
            first.clone(),
            json!({"id":1203,"output_tokens":8,"actual_cost":0.00035840,"rate_multiplier":0.10}),
        );
        let separate = patch(other.clone(), json!({"id":1202}));
        let valid = reconcile(&rows, &[first.clone(), separate.clone(), stable.clone()]);
        assert_eq!(
            valid["items"],
            json!([{"logId":"甲","actualCost":0.00028672},{"logId":"乙","actualCost":0.00028675},
                {"logId":"丙","actualCost":0.00035840}])
        );
        for mut ledger in [
            vec![first.clone(), other.clone()],
            vec![other.clone(), first.clone()],
            vec![first.clone(), other.clone(), first.clone()],
            vec![other, first, separate],
        ] {
            ledger.push(stable.clone());
            let result = reconcile(&rows, &ledger);
            assert_eq!(
                result["items"],
                json!([{"logId":"丙","actualCost":0.00035840}])
            );
            let ids = result["ambiguous"].as_array().unwrap();
            assert_eq!(ids.len(), 2);
            assert!(ids.contains(&json!("甲")) && ids.contains(&json!("乙")));
            assert_eq!(conversation_costs(&rows, &result)["pending"], 2);
        }
    }

    #[test]
    fn repeated_receipts_retain_only_independently_verified_fields() {
        let rows = [row("甲")];
        let equivalent = patch(
            bill(),
            json!({"id":"1201","input_tokens":"75","actual_cost":"1e-3","rate_multiplier":"0.5",
                "cache_creation_cost":null,"cache_write_cost":"0.0001","created_at":"2026-12-19T10:01:05.500+08:00"}),
        );
        assert_eq!(
            reconcile(&rows, &[bill(), equivalent])["items"],
            reconcile(&rows, &[bill()])["items"]
        );
        for change in [
            json!({"actual_cost":0.00100003}),
            json!({"actual_cost":null}),
            json!({"model":"另一模型"}),
            json!({"input_tokens":null}),
            json!({"input_tokens":74,"cache_creation_tokens":26}),
        ] {
            let changed = patch(bill(), change);
            for ledger in [[bill(), changed.clone()], [changed, bill()]] {
                let result = reconcile(&rows, &ledger);
                assert_eq!(result["items"], json!([]));
                assert_eq!(result["ambiguous"], json!(["甲"]));
            }
        }
        for change in [
            json!({"rate_multiplier":0.1}),
            json!({"rate_multiplier":null}),
            json!({"cache_read_cost":null}),
            json!({"cache_creation_cost":0.0002,"cache_read_cost":0.0011}),
        ] {
            let changed = patch(bill(), change);
            for ledger in [vec![bill(), changed.clone(), bill()], vec![changed, bill()]] {
                let result = reconcile(&rows, &ledger);
                assert_eq!(
                    result["items"],
                    json!([{"logId":"甲","actualCost":0.001,"billedTier":"priority"}])
                );
                assert_eq!(result["ambiguous"], json!([]));
                assert!(conversation_costs(&rows, &result)["read"].is_null());
            }
        }
    }

    #[test]
    fn decimal_syntax_and_legacy_snapshot_rules() {
        for v in [
            json!("-1"),
            json!("1x"),
            json!("+1"),
            json!(" 1"),
            json!("1e999"),
            json!(false),
            json!(null),
        ] {
            assert!(nonnegative(&v).is_none());
        }
        assert_eq!(nonnegative(&json!("1e-7")), Some(0.0000001));
        let rows = [
            patch(row("old"), json!({"phuketGroupId":null})),
            patch(row("new"), json!({"phuketGroupId":null,"attempts":1})),
            patch(
                row("wrong"),
                json!({"phuketGroupId":null,"providerId":"第三方"}),
            ),
        ];
        let mut index = Index::new(&rows, &HashMap::from([("供应商甲", 37)]));
        index.observe(&bill());
        assert_eq!(index.finish(false)["eligible"], json!(["old"]));
    }

    #[test]
    fn owner_change_while_reading_logs_never_starts_a_website_query() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (_dir, core) = isolated();
            core.db.add_log(&row("本地记录"), Some(38)).unwrap();
            // 分别覆盖有匹配候选和空快照。只让取样完成，不再轮询等待结果的调用方。
            for account in [38, 39] {
                let session = json!({"account":{"id":account},"token":"合成"});
                core.db.set("phuketSession", &session).unwrap();
                let (go, gate) = std::sync::mpsc::channel();
                let held =
                    tokio::task::spawn_blocking(move || gate.recv_timeout(Duration::from_secs(3)));
                let mut request = std::pin::pin!(fetch(
                    &core,
                    account,
                    |_| -> std::future::Ready<Result<Value>> {
                        panic!("切换账号后不应访问网站")
                    }
                ));
                assert!(futures_util::poll!(request.as_mut()).is_pending());
                go.send(()).unwrap();
                held.await.unwrap().unwrap();
                // 单个阻塞线程按序执行，排在取样之后的空任务返回即代表旧快照已经就绪。
                tokio::task::spawn_blocking(|| ()).await.unwrap();
                core.db.set("phuketSession", &Value::Null).unwrap();
                assert_eq!(request.await.unwrap_err().code, "ACCOUNT_CHANGED");
            }
        });
    }

    #[tokio::test]
    async fn pages_scoped_to_owner_and_shanghai_date_interval() {
        let (_dir, core) = isolated();
        core.db
            .add_log(
                &patch(
                    row("local"),
                    json!({"createdAt":"2026-12-19T16:00:01.000Z"}),
                ),
                Some(38),
            )
            .unwrap();
        core.db.add_log(&row("other"), Some(40)).unwrap();
        assert_eq!(load(&core).await.unwrap_err().status, 401);
        core.db
            .set(
                "phuketSession",
                &json!({"account":{"id":38},"token":"fixture-session"}),
            )
            .unwrap();
        let mut calls = 0;
        let result=fetch(&core,38,|query|{
            calls+=1;
            assert_eq!(query,json!({"start_date":"2026-12-19","end_date":"2026-12-20","page":calls,"page_size":100}));
            let item=patch(bill(),json!({"id":calls,"model":if calls==1 {"other"}else{"gpt-test"},"created_at":"2026-12-19T16:00:02Z"}));
            std::future::ready(Ok(json!({"items":[item],"total":2})))
        }).await.unwrap();
        assert_eq!(calls, 2);
        assert_eq!(result["items"][0]["logId"], "local");
        assert_eq!(result["eligible"], json!(["local"]));
        assert_eq!(result["partial"], false);
        let err = fetch(&core, 38, |_| {
            core.db
                .set(
                    "phuketSession",
                    &json!({"account":{"id":99},"token":"fixture-other"}),
                )
                .unwrap();
            std::future::ready(Ok(json!({"items":[bill()]})))
        })
        .await
        .unwrap_err();
        assert_eq!(err.status, 409);
        assert_eq!(err.code, "ACCOUNT_CHANGED");
        let empty = fetch(&core, 99, |_| {
            std::future::ready(Err(Error::bad("不应读取账单")))
        })
        .await
        .unwrap();
        assert_eq!(empty["items"], json!([]));
    }

    #[tokio::test]
    async fn overlapping_pages_must_not_hide_a_conflicting_charge() {
        let (_dir, core) = isolated();
        core.db.add_log(&row("local"), Some(38)).unwrap();
        core.db
            .set(
                "phuketSession",
                &json!({"account":{"id":38},"token":"fixture-session"}),
            )
            .unwrap();
        async fn run(core: &Core, pages: Vec<Value>) -> Value {
            let expected = pages.len();
            let mut calls = 0;
            let mut pages = pages.into_iter();
            let result = fetch(core, 38, |query| {
                calls += 1;
                assert_eq!(query["page"], calls);
                std::future::ready(Ok(pages.next().expect("不应额外读取账单")))
            })
            .await
            .unwrap();
            assert_eq!(calls, expected);
            assert_eq!(result["eligible"], json!(["local"]));
            result
        }

        let start = json!({"items":[bill()],"total":3});
        let duplicate = patch(bill(), json!({"id":"1201"}));
        let overlap = json!({"items":[duplicate,{"id":1202}],"total":3});
        let conflict = patch(bill(), json!({"id":1203,"actual_cost":0.006}));
        let restored = run(
            &core,
            vec![
                start.clone(),
                overlap.clone(),
                json!({"items":[conflict],"total":3}),
            ],
        )
        .await;
        assert_eq!(restored["items"], json!([]));
        assert_eq!(restored["ambiguous"], json!(["local"]));
        assert_eq!(restored["partial"], false);

        let unique = run(
            &core,
            vec![
                start.clone(),
                patch(overlap.clone(), json!({"total":2})),
                json!({"items":[{"id":1203}]}),
            ],
        )
        .await;
        assert_eq!(unique["items"][0]["actualCost"], 0.001);
        assert_eq!(unique["partial"], false);

        // 编号已补齐也不能掩盖同一笔实扣跨页发生的变化。
        let changed = patch(duplicate.clone(), json!({"actual_cost":0.006}));
        let inconsistent = run(
            &core,
            vec![
                start.clone(),
                json!({"items":[changed,{"id":1202},{"id":1203}],"total":3}),
            ],
        )
        .await;
        assert_eq!(inconsistent["partial"], false);
        assert_eq!(inconsistent["items"], json!([]));
        assert_eq!(inconsistent["ambiguous"], json!(["local"]));

        let mut full = vec![bill()];
        full.extend((1..PAGE_SIZE).map(|i| json!({"id":i})));
        for pages in [
            vec![start.clone(), overlap, json!({"items":[],"total":3})],
            vec![start, json!({"items":[duplicate],"total":3})],
            vec![json!({"items":full}), json!({"items":[duplicate]})],
        ] {
            let result = run(&core, pages).await;
            assert_eq!(result["partial"], true);
            assert_eq!(result["items"], json!([]));
            assert_eq!(result["ambiguous"], json!([]));
        }
        // 没有编号的账单各自参与匹配，不能把两条相同记录当成同一笔。
        let anonymous = patch(bill(), json!({"id":null}));
        let result = run(
            &core,
            vec![json!({"items":[anonymous,anonymous],"total":2})],
        )
        .await;
        assert_eq!(result["ambiguous"], json!(["local"]));
        assert_eq!(result["partial"], false);
    }

    #[tokio::test]
    async fn first_page_failure_is_safe_later_failure_marks_partial() {
        let (_dir, core) = isolated();
        core.db.add_log(&row("local"), Some(38)).unwrap();
        core.db
            .set(
                "phuketSession",
                &json!({"account":{"id":38},"token":"fixture-session"}),
            )
            .unwrap();
        let err = fetch(&core, 38, |_| {
            std::future::ready(Err(Error::bad("私密错误")))
        })
        .await
        .unwrap_err();
        assert_eq!(err.status, 502);
        assert!(!err.message.contains("私密错误"));
        let result = fetch(&core, 38, |q| {
            std::future::ready(if q["page"] == 1 {
                Ok(json!({"logs":[bill()],"total":2}))
            } else {
                Err(Error::bad("私密错误"))
            })
        })
        .await
        .unwrap();
        assert_eq!(result["partial"], true);
        assert_eq!(result["items"][0]["logId"], "local");
        assert_eq!(core.db.logs(None, 100).unwrap()["total"], 1);
        let mut n = 0;
        let limited = fetch(&core, 38, |_| {
            n += 1;
            // 每页都有新记录才应读到页数上限，重复整页应提前终止。
            let item = if n == 1 { bill() } else { json!({"id":n}) };
            std::future::ready(Ok(json!({"items":[item],"total":100000})))
        })
        .await
        .unwrap();
        assert_eq!(n, 10);
        assert_eq!(limited["partial"], true);
        assert_eq!(limited["items"].as_array().unwrap().len(), 1);
    }
}
