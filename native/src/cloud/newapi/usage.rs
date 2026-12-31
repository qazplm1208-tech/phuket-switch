//! BA81 用量。网站费用指消耗的计价单位，包含订阅，不等于钱包余额变化。
use super::keys;
use crate::cloud::{
    MAX_ID, Session, fields, groups, id_number, malformed, page, usage::normalize_row,
};
use crate::{Error, Result, redact};
use chrono::{DateTime, NaiveDate, NaiveTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const DAY: i64 = 86_400;
// 与旧站查询及 diagnostics::billing 的日期边界一致，不使用运行机器的时区。
const SHANGHAI: i64 = 8 * 3600;

fn midnight(at: i64) -> i64 {
    at - (at + SHANGHAI).rem_euclid(DAY)
}

fn boundary(value: &Value, last: bool) -> Result<i64> {
    let raw = value.as_str().unwrap_or_default();
    if raw.len() == 10
        && let Ok(day) = NaiveDate::parse_from_str(raw, "%Y-%m-%d")
    {
        let start = day.and_time(NaiveTime::MIN).and_utc().timestamp() - SHANGHAI;
        return Ok(if last { start + DAY - 1 } else { start });
    }
    let at = DateTime::parse_from_rfc3339(raw)
        .map_err(|_| Error::bad("请输入有效的日期或带时区的 ISO 日期时间。"))?;
    // 两个端点均包含。日志只有整秒精度，不能把起点之前的整秒带进来。
    Ok(at.timestamp() + i64::from(!last && at.timestamp_subsec_nanos() != 0))
}

#[derive(Clone, Copy)]
struct Window {
    start: i64,
    end: i64,
}

impl Window {
    fn new(from: Option<&Value>, to: Option<&Value>, now: i64) -> Result<Self> {
        let end = to
            .map(|v| boundary(v, true))
            .transpose()?
            .unwrap_or(midnight(now) + DAY - 1);
        let start = from
            .map(|v| boundary(v, false))
            .transpose()?
            .unwrap_or(midnight(end) - 6 * DAY);
        // BA81 把 0 解释为未传时间，不能把单一时点扩成整段查询。
        if start <= 0 || start > end {
            return Err(Error::bad("请选择有效且至少包含一个整秒的正序日期范围。"));
        }
        Ok(Self { start, end })
    }

    fn query(self) -> Value {
        json!({"start_timestamp":self.start,"end_timestamp":self.end})
    }

    fn log_query(self, p: i64, size: i64) -> Value {
        let mut query = self.query();
        query["type"] = json!(2);
        query["p"] = json!(p);
        query["page_size"] = json!(size);
        query
    }

    fn timestamp(self, row: &Value) -> Result<i64> {
        row["created_at"]
            .as_i64()
            .filter(|t| (self.start..=self.end).contains(t))
            .ok_or_else(malformed)
    }

    fn whole_hours(self) -> bool {
        self.start % 3600 == 0 && self.end % 3600 == 3599
    }
}

// BA81 的整数来自 Go 整型字段，不接受字符串、浮点数或失真的大整数。
fn count(value: &Value) -> Option<i64> {
    value.as_i64().filter(|n| (0..=MAX_ID).contains(n))
}

fn model(row: &Value) -> Option<&str> {
    row["model_name"].as_str().filter(|name| {
        !name.trim().is_empty() && groups::valid_model(name) && redact(name) == *name
    })
}

struct Totals {
    requests: Option<i64>,
    tokens: Option<i64>,
    read: Option<i64>,
    write: Option<i64>,
    quota: Option<i64>,
}

impl Totals {
    const EMPTY: Self = Self {
        requests: Some(0),
        tokens: Some(0),
        read: Some(0),
        write: Some(0),
        quota: Some(0),
    };

    fn add(&mut self, row: &Value) {
        // 一项缺报只影响该项；不把部分小计当完整合计。
        for (sum, name) in [
            (&mut self.requests, "count"),
            (&mut self.tokens, "token_used"),
            (&mut self.read, "cache_read_tokens"),
            (&mut self.write, "cache_creation_tokens"),
        ] {
            *sum = sum
                .and_then(|v| v.checked_add(count(&row[name])?))
                .filter(|v| *v <= MAX_ID);
        }
        // 任务退款会产生负的小时增量；先按原始额度净额相加，不能逐行丢弃退款。
        let delta = row["quota"]
            .as_i64()
            .filter(|n| (-MAX_ID..=MAX_ID).contains(n));
        self.quota = self.quota.and_then(|v| v.checked_add(delta?));
    }

    fn view(self, unit: f64) -> Value {
        let mut out = json!({
            "requests":self.requests, "total_tokens":self.tokens,
            "cache_read_tokens":self.read, "cache_creation_tokens":self.write,
            "actual_cost":self.quota.filter(|n| (0..=MAX_ID).contains(n)).map(|n| n as f64 / unit)
        });
        normalize_row(&mut out);
        out
    }
}

struct Scope {
    owner: i64,
    unit: f64,
    window: Window,
    rates_allowed: bool,
}

impl Scope {
    fn open(session: &Session<'_>, window: Window) -> Result<Self> {
        if !session.is_newapi() || !session.signed_in {
            return Err(malformed());
        }
        let (owner, rates_allowed) = session.with_current(|v| {
            let user = &v["account"];
            Ok((id_number(&user["id"])?, literal_name(user)))
        })?;
        Ok(Self {
            owner,
            unit: session.quota_unit()?,
            window,
            rates_allowed,
        })
    }

    fn check_owner(&self, id: &Value) -> Result<()> {
        if id.as_i64() != Some(self.owner) {
            return Err(Error::conflict(
                "用量记录与当前登录账号不一致，请刷新后重试。",
            ));
        }
        Ok(())
    }

    fn confirm(&self, session: &Session<'_>) -> Result<()> {
        // 还要核对实际账号，不能仅凭请求发出时的登录代次放行跨窗口更新后的数据。
        session.with_current(|v| self.check_owner(&v["account"]["id"]))
    }

    fn charts(
        &self,
        data: &Value,
        today: i64,
        stats: &mut Value,
    ) -> Result<(Vec<Value>, Vec<Value>)> {
        let mut days = BTreeMap::new();
        let mut models = BTreeMap::new();
        for row in data.as_array().ok_or_else(malformed)? {
            self.check_owner(&row["user_id"])?;
            let t = self.window.timestamp(row)?;
            if t % 3600 != 0 {
                return Err(malformed());
            }
            days.entry(midnight(t)).or_insert(Totals::EMPTY).add(row);
            if let Some(name) = model(row) {
                models.entry(name).or_insert(Totals::EMPTY).add(row);
            }
        }
        let mut trend = Vec::with_capacity(days.len());
        for (day, sums) in days {
            let mut point = sums.view(self.unit);
            let date = DateTime::<Utc>::from_timestamp(day + SHANGHAI, 0).ok_or_else(malformed)?;
            point["date"] = json!(date.date_naive());
            if day == today && self.window.start <= today && self.window.end >= today + DAY - 1 {
                for (key, target) in [
                    ("requests", "today_requests"),
                    ("total_tokens", "today_tokens"),
                    ("actual_cost", "today_actual_cost"),
                    ("cache_read_tokens", "today_cache_read_tokens"),
                    ("cache_creation_tokens", "today_cache_creation_tokens"),
                ] {
                    stats[target] = point[key].clone();
                }
            }
            trend.push(point);
        }
        let models = models
            .into_iter()
            .map(|(name, sums)| {
                let mut item = sums.view(self.unit);
                item["model"] = json!(name);
                item
            })
            .collect();
        Ok((trend, models))
    }

    fn log_page(&self, data: &Value, p: i64, size: i64) -> Result<Value> {
        let rows = data["items"].as_array().ok_or_else(malformed)?;
        let total = count(&data["total"]).ok_or_else(malformed)?;
        if data["page"] != p || data["page_size"] != size || rows.len() as i64 > size.min(total) {
            return Err(malformed());
        }
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            self.check_owner(&row["user_id"])?;
            if row["type"] != 2 {
                return Err(malformed());
            }
            let at = DateTime::<Utc>::from_timestamp(self.window.timestamp(row)?, 0)
                .ok_or_else(malformed)?;
            let meta = match &row["other"] {
                Value::Null => Value::Null,
                Value::String(s) if s.is_empty() => Value::Null,
                Value::String(s) => serde_json::from_str(s).map_err(|_| malformed())?,
                _ => return Err(malformed()),
            };
            // id 是分页展示序号；group 是组名，且各协议 prompt_tokens 的缓存口径不同。
            // 不提供旧站的 group_id 或单据 id，避免本地对账器将其作为精确匹配证据。
            let mut item = json!({
                "api_key_id":row["token_id"].as_i64().and_then(|id| keys::key_id(id).ok()),
                "model":model(row), "created_at":at.to_rfc3339_opts(SecondsFormat::Secs, true),
                "actual_cost":log_quota(row, &meta).map(|n| n as f64 / self.unit)
            });
            if adjustment(&meta) {
                item["is_task_adjustment"] = json!(true);
            } else {
                let input = count(&row["prompt_tokens"]);
                let output = count(&row["completion_tokens"]);
                // 任务和按次计费日志也有默认的 0/0；与 BA81 网站一样标为未上报。
                if input != Some(0) || output != Some(0) {
                    item["input_tokens"] = json!(input);
                    item["output_tokens"] = json!(output);
                }
                let seconds = count(&row["use_time"]).filter(|s| *s > 0);
                item["duration_ms"] = json!(seconds.and_then(|s| s.checked_mul(1000)));
            }
            normalize_row(&mut item);
            items.push(item);
        }
        Ok(json!({"page":p,"page_size":size,"total":total,"items":items}))
    }

    async fn fetch_logs(&self, session: &Session<'_>, p: i64, size: i64) -> Result<Value> {
        let query = self.window.log_query(p, size);
        let data = session.panel("GET", "log/self", &query).await?;
        self.log_page(&data, p, size)
    }
}

// 新版有明确的补扣标志；旧任务须同时给出任务凭据和增加的实扣，不能靠同秒同名猜。
fn adjustment(meta: &Value) -> bool {
    meta["is_task_adjustment"] == true
        || (meta["is_task"] == true
            && meta["task_id"].as_str().is_some_and(|s| !s.is_empty())
            && count(&meta["pre_consumed_quota"])
                .zip(count(&meta["actual_quota"]))
                .is_some_and(|(pre, actual)| actual > pre))
}

fn log_quota(row: &Value, meta: &Value) -> Option<i64> {
    if meta["settlement"]["pending_reconciliation"] == true {
        return None;
    }
    if meta["billing_source"] == "subscription" && !meta["subscription_consumed"].is_null() {
        count(&meta["subscription_consumed"])
    } else {
        count(&row["quota"])
    }
}

fn literal_name(user: &Value) -> bool {
    user["username"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && !s.contains('%'))
}

fn billing_query(params: &Value, now: i64) -> Result<(Window, i64, i64)> {
    if !params.is_null() {
        fields(params, &["start_date", "end_date", "page", "page_size"])?;
    }
    let (p, size) = page(params, "page_size")?;
    let window = Window::new(params.get("start_date"), params.get("end_date"), now)?;
    Ok((window, p, size))
}

/// 仅供内核的账单分页读取。筛选条件由本地白名单重建，不按名称反查或猜测密钥。
pub(in crate::cloud) async fn logs(session: &Session<'_>, params: &Value) -> Result<Value> {
    let (window, p, size) = billing_query(params, Utc::now().timestamp())?;
    let scope = Scope::open(session, window)?;
    let data = scope.fetch_logs(session, p, size).await?;
    scope.confirm(session)?;
    Ok(data)
}

pub(in crate::cloud) async fn dashboard(session: &Session<'_>, params: &Value) -> Result<Value> {
    fields(params, &["from", "to"])?;
    let now = Utc::now().timestamp();
    let window = Window::new(params.get("from"), params.get("to"), now)?;
    let scope = Scope::open(session, window)?;
    let query = window.query();
    let today = midnight(now);
    // stat 按用户名而非用户编号过滤，空名或通配符不能用于查询。
    let rate_query = json!({"type":2,"start_timestamp":today,"end_timestamp":now});
    // data/self 只按整小时落桶。非整点边界只展示精确到秒的流水，不扩大区间。
    let (data, logs, user, rates) = tokio::join!(
        async {
            if window.whole_hours() {
                session.panel("GET", "data/self", &query).await
            } else {
                Ok(Value::Null)
            }
        },
        scope.fetch_logs(session, 1, 20),
        session.panel("GET", "user/self", &Value::Null),
        async {
            if scope.rates_allowed && (window.start..=window.end).contains(&now) {
                session.panel("GET", "log/self/stat", &rate_query).await
            } else {
                Ok(Value::Null)
            }
        }
    );
    session.check()?;
    let view = dashboard_view(&scope, today, data, logs, user, rates)?;
    scope.confirm(session)?;
    Ok(view)
}

fn dashboard_view(
    scope: &Scope,
    today: i64,
    data: Result<Value>,
    logs: Result<Value>,
    user: Result<Value>,
    rates: Result<Value>,
) -> Result<Value> {
    if let Err(err) = &logs
        && user.is_err()
        && !data.as_ref().is_ok_and(Value::is_array)
    {
        return Err(err.clone());
    }
    let mut stats = json!({});
    if let Ok(user) = user
        && !user.is_null()
    {
        scope.check_owner(&user["id"])?;
        stats["total_requests"] = json!(count(&user["request_count"]));
        stats["total_actual_cost"] =
            json!(count(&user["used_quota"]).map(|n| n as f64 / scope.unit));
        // stat 的消费额不含退款；只取最近一分钟的速率，不拿它作今日实扣。
        if let Ok(rates) = rates
            && rates.is_object()
            && literal_name(&user)
        {
            stats["rpm"] = json!(count(&rates["rpm"]));
            stats["tpm"] = json!(count(&rates["tpm"]));
        }
    }
    let (trend, models) = match data {
        Ok(rows) if !rows.is_null() => scope.charts(&rows, today, &mut stats)?,
        _ => (Vec::new(), Vec::new()),
    };
    normalize_row(&mut stats);
    if stats
        .as_object()
        .is_some_and(|o| o.values().all(Value::is_null))
    {
        stats = Value::Null;
    }
    let mut recent = logs
        .map(|mut v| v["items"].take())
        .unwrap_or_else(|_| json!([]));
    if let Some(rows) = recent.as_array_mut() {
        rows.retain(|row| row["is_task_adjustment"] != true);
    }
    Ok(
        json!({"source":"dashboard","backend":"newapi","keyUsage":null,"dashboard":{
            "stats":stats, "trend":trend, "models":models, "recentLogs":recent, "keyUsageFallback":null
        }}),
    )
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
