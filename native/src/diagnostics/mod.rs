//! 实验室、连接检测、只读对账和脱敏报告。只有显式的测试请求才发起模型调用。

mod billing;
mod connection;
pub(crate) mod insights;
mod lab;
mod measure;
mod metrics;
mod report;

use crate::{Core, Error, Result};
use chrono::{DateTime, Utc};
use serde_json::Value;
use url::Url;

pub use insights::{conversation_costs, health};
pub(crate) use report::inspection as inspection_report;
pub use report::report;
pub(crate) use report::selection as report_selection;

pub(crate) const INSPECTION_LIMIT: usize = 25;

const MAX_ID: i64 = 9_007_199_254_740_991;

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn s<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or_default()
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|v| v.is_finite())
}

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn official(url: &Url) -> bool {
    matches!(
        url.host_str(),
        Some("ai.pukitcore.com" | "ai.phuketcore.com")
    )
}

fn fields(params: &Value, names: &[&str]) -> Result<()> {
    if params.is_null() && names.is_empty() {
        return Ok(());
    }
    if params
        .as_object()
        .is_none_or(|map| map.keys().any(|k| !names.contains(&k.as_str())))
    {
        return Err(Error::bad("检测参数格式有误或包含不支持的字段。"));
    }
    Ok(())
}

fn text(value: &Value, limit: usize) -> Result<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|v| {
            !v.is_empty() && v.encode_utf16().count() <= limit && !v.contains(['\r', '\n', '\0'])
        })
        .ok_or_else(|| Error::bad("名称或编号为空、过长或含有无效字符。"))
}

pub async fn handle(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    match (method, path) {
        ("GET", "/api/proxy/billing") => {
            fields(&params, &[])?;
            billing::load(core).await
        }
        ("GET", "/api/diagnostics/workbench-models") => connection::models(core, &params).await,
        ("POST", "/api/diagnostics/connection") => connection::check(core, &params).await,
        ("POST", "/api/lab/speed-compare") => lab::run(core, &params, true).await,
        ("POST", "/api/lab/chat-test") => lab::run(core, &params, false).await,
        _ => Err(Error::missing("未找到指定的检测接口。")),
    }
}

#[cfg(test)]
mod report_tests;
#[cfg(test)]
mod tests;
