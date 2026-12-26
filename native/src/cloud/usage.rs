use super::{Session, fields, keys, providers, views};
use crate::{Core, Error, Result};
use chrono::{DateTime, NaiveDate};
use serde_json::{Value, json};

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
    Ok(json!({"source":"dashboard", "keyUsage":null, "dashboard":{
        "stats":stats, "trend":trend, "models":models, "recentLogs":logs,"keyUsageFallback":fallback
    }}))
}

pub(super) async fn load(core: &Core, params: &Value) -> Result<Value> {
    let query = date_query(params)?;
    let session = Session::open(core)?;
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
