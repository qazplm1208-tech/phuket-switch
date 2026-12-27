//! PhuketAI 账户、目录、密钥、账单、渠道监控和供应商发现。
//! 管理接口只返回展示字段；原始密钥和上游账单只允许在内核内部传递。

mod auth;
mod groups;
mod http;
mod keys;
mod models;
mod payments;
mod providers;
mod usage;
mod views;

#[cfg(test)]
mod tests;

use crate::{Core, Error, Result};
use auth::Session;
use serde_json::{Value, json};

pub use auth::Cloud;
#[cfg(feature = "desktop")]
pub(crate) use groups::classify as example_group;
pub use keys::{group_key, raw_key};
pub use providers::{refresh_models, test_provider};

/// 仅保留分组和模型访问策略都允许的模型。
pub fn allowed_models(group: &Value) -> Vec<String> {
    groups::allowed_models(group)
}

/// 采用与导入供应商、刷新模型时一致的默认模型规则。
pub fn recommended(models: &[String], protocol: &str) -> Option<String> {
    models::recommended(models, protocol)
}

/// 用允许的模型填充 Claude 各系列的建议映射。
pub fn claude_map(models: &[String]) -> Value {
    models::claude_map(models)
}

const MAX_ID: i64 = 9_007_199_254_740_991;

fn malformed() -> Error {
    Error::upstream("上游服务未返回有效数据，请检查网络或代理设置后重试。")
}

fn fields(params: &Value, allowed: &[&str]) -> Result<()> {
    if params.is_null() && allowed.is_empty() {
        return Ok(());
    }
    let Some(map) = params.as_object() else {
        return Err(Error::bad("接口参数必须是对象。"));
    };
    if map.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(Error::bad("请求包含不支持的参数。"));
    }
    Ok(())
}

fn text<'a>(value: &'a Value, limit: usize, label: &str) -> Result<&'a str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|v| {
            !v.is_empty() && v.encode_utf16().count() <= limit && !v.chars().any(char::is_control)
        })
        .ok_or_else(|| Error::bad(format!("{label}为空、过长或包含无效字符。")))
}

fn id_number(value: &Value) -> Result<i64> {
    value
        .as_i64()
        .filter(|id| (1..=MAX_ID).contains(id))
        .ok_or_else(|| Error::bad("编号必须为有效的正整数。"))
}

fn path_id(raw: &str) -> Result<i64> {
    if raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::bad("路径编号必须为有效的正整数。"));
    }
    raw.parse::<i64>()
        .ok()
        .filter(|id| (1..=MAX_ID).contains(id))
        .ok_or_else(|| Error::bad("路径编号必须为有效的正整数。"))
}

fn page(params: &Value, size_field: &str) -> Result<(i64, i64)> {
    let read = |field: &str, default: i64| match params.get(field) {
        None => Ok(default),
        Some(Value::String(s)) => path_id(s),
        Some(v) => id_number(v),
    };
    let size = read(size_field, 20)?;
    if size > 100 {
        return Err(Error::bad("每页条数不能大于 100。"));
    }
    Ok((read("page", 1)?, size))
}

/// 内核专用的已认证调用。路径相对于 /api/v1/，GET 参数按查询字符串编码。
/// 原始结果不能直接作为管理路由返回。后台对账不代替用户确认服务协议。
pub async fn remote(core: &Core, method: &str, route: &str, params: &Value) -> Result<Value> {
    http::validate_route(method, route, params)?;
    Session::required(core)?
        .request(method, route, params, false)
        .await
}

/// 只匹配完整路径。仅创建新密钥和待完成的两步登录返回各自的一次性凭据。
pub async fn handle(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    let p = if params.is_null() {
        &json!({})
    } else {
        &params
    };
    let parts: Vec<_> = path.split('/').collect();
    match (method, parts.as_slice()) {
        ("GET", ["", "api", "phuket", "status"]) => {
            fields(p, &[])?;
            auth::status(core)
        }
        ("POST", ["", "api", "phuket", "login"]) => auth::login(core, p).await,
        ("POST", ["", "api", "phuket", "logout"]) => {
            fields(p, &[])?;
            auth::logout(core)
        }
        ("GET", ["", "api", "phuket", "account"]) => {
            fields(p, &[])?;
            auth::account(core).await
        }
        (_, ["", "api", "phuket", "payment" | "redeem", ..]) => {
            payments::handle(core, method, &parts[3..], p).await
        }
        ("GET", ["", "api", "phuket", "groups"]) => {
            fields(p, &[])?;
            let session = Session::open(core)?;
            let groups = groups::merged(&session).await?;
            Ok(json!({
                "authenticated":session.signed_in,
                "description": if session.signed_in {"公开目录及当前账号可用的分组。"} else {"公开目录，实际权限以账号为准。"},
                "groups":groups
            }))
        }
        (_, ["", "api", "phuket", "keys", ..]) => keys::handle(core, method, &parts[4..], p).await,
        ("GET", ["", "api", "phuket", "usage"]) => usage::load(core, p).await,
        ("GET", ["", "api", "monitors"]) => {
            fields(p, &[])?;
            let raw = Session::open(core)?
                .get("channel-monitors", &Value::Null)
                .await?;
            Ok(views::monitors(&raw))
        }
        ("GET", ["", "api", "monitors", id, "status"]) => {
            fields(p, &[])?;
            let route = format!("channel-monitors/{}/status", path_id(id)?);
            let raw = Session::open(core)?.get(&route, &Value::Null).await?;
            Ok(views::monitor_detail(&raw))
        }
        ("POST", ["", "api", "monitors", "probe-local"]) => providers::probe(core, p).await,
        _ => Err(Error::missing("未找到指定的云端接口。")),
    }
}
