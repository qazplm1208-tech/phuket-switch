//! 仅供桌面内核调用。此接口不注册到管理端口的 HTTP 路由表。
use super::{field, only, text};
use crate::{Core, Error, Result, canonical, configs};
use serde_json::Value;
use std::collections::HashSet;

pub(super) async fn handle(core: &Core, method: &str, params: &Value) -> Result<Value> {
    match method {
        "GET" => only(params, &["appType", "providerIds"])?,
        "POST" => only(params, &["appType", "mode", "providerIds", "version"])?,
        _ => return Err(Error::missing("没有此连接模式操作。")),
    }
    let app = canonical(field(params, "appType"));
    if !matches!(
        app,
        "codex" | "claude" | "deepseek-harness" | "gemini" | "antigravity"
    ) {
        return Err(Error::bad(
            "请选择可写入配置的客户端。GPT Native 可作为 Codex 聚合成员。",
        ));
    }
    let ids = params
        .get("providerIds")
        .map(|v| {
            let rows = v
                .as_array()
                .ok_or_else(|| Error::bad("聚合成员必须是供应商编号列表。"))?;
            let mut seen = HashSet::new();
            rows.iter()
                .map(|row| {
                    let id = row.as_str().unwrap_or_default();
                    if !text(row, 512) || id.trim() != id || !seen.insert(id) {
                        return Err(Error::bad("聚合成员编号无效或重复，请重新选择。"));
                    }
                    Ok(id.to_owned())
                })
                .collect::<Result<Vec<_>>>()
        })
        .transpose()?;
    if method == "GET" {
        return configs::connection::view(core, app, ids.as_deref());
    }
    let mode = field(params, "mode");
    match mode {
        "aggregate" if ids.as_ref().is_some_and(|v| !v.is_empty()) => {}
        "direct" | "route" if ids.is_none() => {}
        _ => return Err(Error::bad("请选择连接模式，仅聚合模式需要非空成员列表。")),
    }
    let version = field(params, "version");
    if version.is_empty() {
        return Err(Error::bad("请先查看当前线路，再确认切换。"));
    }
    let _guard = core.changes.lock().await;
    configs::connection::change(core, app, mode, ids.as_deref(), version).await
}
