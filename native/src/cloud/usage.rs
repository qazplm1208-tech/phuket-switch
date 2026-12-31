use super::{MAX_ID, Session, fields, keys, providers, views};
use crate::{Core, Error, Result};
use chrono::{DateTime, NaiveDate};
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

fn time(v: &Value) -> Result<i64> {
    let date = v.as_str().unwrap_or_default();
    if date.len() == 10
        && let Ok(day) = NaiveDate::parse_from_str(date, "%Y-%m-%d")
    {
        return Ok(day
            .and_time(chrono::NaiveTime::MIN)
            .and_utc()
            .timestamp_millis());
    }
    DateTime::parse_from_rfc3339(date)
        .map(|dt| dt.timestamp_millis())
        .map_err(|_| Error::bad("请输入有效的日期或带时区的 ISO 日期时间。"))
}

fn date_query(p: &Value) -> Result<Value> {
    fields(p, &["from", "to"])?;
    let start = p.get("from").map(time).transpose()?;
    let end = p.get("to").map(time).transpose()?;
    if let (Some(a), Some(b)) = (start, end)
        && a > b
    {
        return Err(Error::bad("开始日期不能晚于结束日期。"));
    }
    let mut q = json!({});
    if start.is_some() {
        q["start_date"] = p["from"].clone();
    }
    if end.is_some() {
        q["end_date"] = p["to"].clone();
    }
    Ok(q)
}

enum Reading {
    Cost,
    Count,
    RateOrTime,
}

// 只约束网站用量面板。余额允许负数，其他接口的文本和标识也不在这里转换。
fn reading(value: &Value, kind: Reading) -> Option<Value> {
    static DECIMAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?$").expect("网站用量数字格式")
    });
    let n = views::number(value).filter(|n| (0.0..=MAX_ID as f64).contains(n))?;
    if let Some(text) = value.as_str() {
        if !DECIMAL.is_match(text) {
            return None;
        }
        let (base, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
        if n == 0.0 {
            // 正数下溢不能视为明确上报了零。
            if base.bytes().any(|b| matches!(b, b'1'..=b'9')) {
                return None;
            }
        } else if matches!(kind, Reading::Count) {
            // 浮点舍入可能把极接近整数的小数变成整数，须从原文核实小数位能否全部消去。
            let fraction = base.split_once('.').map_or(0, |(_, f)| f.len());
            let zeros = base
                .bytes()
                .rev()
                .filter(u8::is_ascii_digit)
                .take_while(|&b| b == b'0')
                .count();
            if exponent.parse::<i64>().ok()? < fraction as i64 - zeros as i64 {
                return None;
            }
        }
    }
    // 费用与既有逐笔亿分之一点的安全范围一致；这里只判范围，不将微小正值舍入成零。
    if matches!(kind, Reading::Cost) && (n * 100_000_000.).round() > MAX_ID as f64 {
        return None;
    }
    if n.fract() == 0.0 {
        Some(Value::from(n as u64))
    } else if matches!(kind, Reading::Count) {
        None
    } else {
        Some(Value::from(n))
    }
}

pub(super) fn normalize_row(row: &mut Value) {
    let Some(fields) = row.as_object_mut() else {
        return;
    };
    for (name, value) in fields {
        let kind = match name.as_str() {
            "cost" | "actual_cost" | "today_actual_cost" | "total_actual_cost" | "today_cost"
            | "total_cost" => Reading::Cost,
            "requests" | "today_requests" | "total_requests" | "total_api_keys"
            | "active_api_keys" => Reading::Count,
            key if key.ends_with("_tokens") => Reading::Count,
            "average_duration_ms" | "duration_ms" | "rpm" | "tpm" => Reading::RateOrTime,
            _ => continue,
        };
        *value = reading(value, kind).unwrap_or(Value::Null);
    }
}

async fn dashboard(session: &Session<'_>, q: &Value) -> Result<Value> {
    let mut log_query = q.clone();
    log_query["page"] = json!(1);
    log_query["page_size"] = json!(20);
    // 各图表独立降级。费用只能作费用展示，不从金额推算词元或请求数。
    let (stats, trend, models, logs) = tokio::join!(
        session.get("usage/dashboard/stats", q),
        session.get("usage/dashboard/trend", q),
        session.get("usage/dashboard/models", q),
        session.get("usage", &log_query)
    );
    session.check()?;
    let stats = stats.ok().filter(Value::is_object).map(|data| views::pick(&data,
        "total_api_keys active_api_keys total_requests today_requests total_tokens today_tokens total_input_tokens today_input_tokens total_output_tokens today_output_tokens total_cache_creation_tokens today_cache_creation_tokens total_cache_read_tokens today_cache_read_tokens total_cost today_cost total_actual_cost today_actual_cost average_duration_ms rpm tpm"));
    let fallback = if stats.is_none() {
        keys::fallback_usage(session).await.ok()
    } else {
        None
    };
    session.check()?;
    let trend = views::project_rows(
        &trend.unwrap_or_default(),
        "trend trends points",
        "requests input_tokens output_tokens cache_creation_tokens cache_read_tokens total_tokens cost actual_cost date",
    );
    let models = views::project_rows(
        &models.unwrap_or_default(),
        "models model_stats",
        "requests input_tokens output_tokens cache_creation_tokens cache_read_tokens total_tokens cost actual_cost model",
    );
    let logs = views::project_rows(
        &logs.unwrap_or_default(),
        "logs",
        "id api_key_id model input_tokens output_tokens actual_cost duration_ms created_at",
    );
    // 只整理已获准返回的字段。缺项不补零、不补查，也不从标价反推实扣。
    let mut result = json!({"source":"dashboard", "keyUsage":null, "dashboard":{
        "stats":stats, "trend":trend, "models":models, "recentLogs":logs,"keyUsageFallback":fallback
    }});
    let data = &mut result["dashboard"];
    normalize_row(&mut data["stats"]);
    for name in ["trend", "models", "recentLogs", "keyUsageFallback"] {
        if let Some(rows) = data[name].as_array_mut() {
            rows.iter_mut().for_each(normalize_row);
        }
    }
    Ok(result)
}

pub(super) async fn load(core: &Core, params: &Value) -> Result<Value> {
    let session = Session::open(core)?;
    if session.signed_in && session.is_newapi() {
        return super::newapi::usage::dashboard(&session, params).await;
    }
    let query = date_query(params)?;
    if session.signed_in {
        return dashboard(&session, &query).await;
    }
    let all = core.db.snapshot()?;
    let current = [
        "codex",
        "claude",
        "gpt-native",
        "deepseek-harness",
        "gemini",
        "antigravity",
    ]
    .iter()
    .find_map(|app| {
        all.iter()
            .find(|p| p["appType"] == *app && p["isCurrent"] == true)
    });
    if let Some(provider) = current.filter(|p| p["apiKey"].as_str().is_some_and(|s| !s.is_empty()))
    {
        let usage = providers::usage(core, provider).await?;
        session.check()?;
        return Ok(
            json!({"source":"key","dashboard":null,"keyUsage":usage,"providerId":provider["id"]}),
        );
    }
    Ok(json!({"source":"none","dashboard":null,"keyUsage":null}))
}
