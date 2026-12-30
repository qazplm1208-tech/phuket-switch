//! 同一套业务入口供桌面和本地集成调用。只在本机监听，桌面特权操作从不经 HTTP 暴露。
mod connection_mode;
pub mod contract;
mod providers;
mod routes;
use crate::{APPS, Core, Error, Result, cloud, configs, proxy};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
#[cfg(feature = "desktop")]
pub(crate) use routes::FillPlan;
pub(crate) use routes::fill_plan;
use serde_json::{Value, json};
use std::collections::HashSet;

fn matches_endpoint(pattern: &str, actual: &str) -> bool {
    if !pattern.contains(':') {
        return pattern == actual;
    }
    let mut parts = actual.split('/');
    for segment in pattern.split('/') {
        let Some(part) = parts.next() else {
            return false;
        };
        if segment.starts_with(':') {
            if part.is_empty()
                || part.len() > 1536
                || matches!(part, "." | "..")
                || part.contains(['\0', '\\'])
            {
                return false;
            }
        } else if segment != part {
            return false;
        }
    }
    parts.next().is_none()
}
fn definition(method: &str, path: &str) -> Option<(u16, bool)> {
    contract::ROUTES.iter().find_map(|(m, r, code, empty)| {
        (*m == method && matches_endpoint(r, path)).then_some((*code, *empty))
    })
}
fn local(headers: &HeaderMap) -> bool {
    if headers.get_all(header::HOST).iter().count() != 1
        || headers.get_all(header::ORIGIN).iter().count() > 1
    {
        return false;
    }
    let Some(host) = headers.get(header::HOST).and_then(|s| s.to_str().ok()) else {
        return false;
    };
    let Ok(authority) = host.parse::<http::uri::Authority>() else {
        return false;
    };
    if host.contains('@')
        || host.ends_with(':')
        || !matches!(
            authority.host().to_ascii_lowercase().as_str(),
            "127.0.0.1" | "localhost" | "[::1]"
        )
        || (authority.port_u16().is_none() && authority.host().len() != host.len())
    {
        return false;
    }
    if matches!(
        headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()),
        Some("cross-site")
    ) {
        return false;
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        let Some(raw) = origin.to_str().ok() else {
            return false;
        };
        let Ok(url) = url::Url::parse(raw) else {
            return false;
        };
        return matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/";
    }
    true
}

pub fn router(core: Core) -> Router {
    Router::new().fallback(endpoint).with_state(core)
}

async fn endpoint(State(core): State<Core>, req: Request) -> Response {
    let mut response = match dispatch(&core, req).await {
        Ok(v) => v,
        Err(e) => e.into_response(),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn dispatch(core: &Core, req: Request) -> Result<Response> {
    if !local(req.headers()) {
        return Err(Error::new(403, "LOOPBACK_ONLY", "仅允许本机请求。"));
    }
    let (parts, body) = req.into_parts();
    let head = parts.method == Method::HEAD;
    let method = if head { "GET" } else { parts.method.as_str() };
    let path = parts.uri.path().trim_end_matches('/');
    let (code, no_body) =
        definition(method, path).ok_or_else(|| Error::missing("没有此管理接口。"))?;
    let input = if method == "GET" {
        let mut query = json!({});
        for (key, value) in
            url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
        {
            if query.get(&*key).is_some() {
                return Err(Error::bad("请求参数重复。"));
            }
            query[&*key] = Value::String(value.into_owned());
        }
        query
    } else {
        let is_json = parts
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|s| s.to_str().ok())
            .and_then(|s| s.split(';').next())
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"));
        let bytes = to_bytes(body, 2 * 1024 * 1024)
            .await
            .map_err(|_| Error::new(413, "BODY_TOO_LARGE", "请求过大，管理数据上限为 2 MiB。"))?;
        if bytes.is_empty() {
            json!({})
        } else {
            if !is_json {
                return Err(Error::new(415, "JSON_REQUIRED", "管理接口仅接受 JSON。"));
            }
            serde_json::from_slice(&bytes)?
        }
    };
    if no_body && !input.as_object().is_some_and(|o| o.is_empty()) {
        return Err(Error::bad("此操作不接受附加参数。"));
    }
    if path == "/api/settings" && input.get("autoInstallSignedUpdates").is_some() {
        return Err(Error::new(
            403,
            "DESKTOP_ONLY",
            "退出时自动安装只能在桌面窗口设置。",
        ));
    }
    let mut result = core.call(method, path, input).await?;
    if path == "/api/settings"
        && let Some(map) = result.as_object_mut()
    {
        map.remove("autoInstallSignedUpdates");
    }
    let status = StatusCode::from_u16(code).map_err(|_| Error::internal("接口状态不正确。"))?;
    if code == 204 || head {
        Ok(status.into_response())
    } else {
        Ok((status, Json(result)).into_response())
    }
}

pub(super) fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
pub(super) fn only(v: &Value, allowed: &[&str]) -> Result<()> {
    if !v
        .as_object()
        .is_some_and(|o| o.keys().all(|s| allowed.contains(&s.as_str())))
    {
        return Err(Error::bad("请求参数不符合此操作的格式。"));
    }
    Ok(())
}
fn text(val: &Value, limit: usize) -> bool {
    val.as_str().is_some_and(|s| {
        !s.trim().is_empty() && s.chars().count() <= limit && !s.chars().any(char::is_control)
    })
}
pub fn model_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@-".contains(&b))
}
// 同名跨协议模型先选目标客户端当前线路，再选其他客户端的当前线路。
// 同一档按供应商列表既有的优先级、创建顺序决定；绝不改写已保存的路由。
pub(crate) fn route_preference(p: &Value) -> u8 {
    if p["isCurrent"] != true {
        return 2;
    }
    match (field(p, "appType"), field(p, "protocol")) {
        ("codex", "openai-responses") | ("claude", "anthropic-messages") => 0,
        _ => 1,
    }
}

pub fn model_names(p: &Value) -> Vec<String> {
    let mut set = HashSet::new();
    std::iter::once(&p["model"])
        .chain(p["availableModels"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && set.insert(*s))
        .map(str::to_string)
        .collect()
}
pub fn not_applied() -> Value {
    json!({"applied":false,"backupId":null,"changedPaths":[]})
}
pub async fn handle(core: &Core, method: &str, path: &str, mut params: Value) -> Result<Value> {
    // 只接桌面日志页，不注册 HTTP 或助手工具。先校验原始对象，不把空值当作空对象。
    if path == "/api/desktop/logs/recovery" {
        if method == "GET" {
            only(&params, &["version"])?;
            let expanded = match params.get("version") {
                None => false,
                Some(v) if v.as_u64() == Some(2) => true,
                Some(v) if v.is_i64() || v.is_u64() => {
                    return Err(Error::new(
                        400,
                        "UNSUPPORTED_RECOVERY_VERSION",
                        "暂存核查不支持此版本。",
                    ));
                }
                Some(_) => return Err(Error::bad("暂存核查版本必须为整数。")),
            };
            let core = core.clone();
            return tokio::task::spawn_blocking(move || {
                if expanded {
                    core.db.pending_log_review_v2(&core)
                } else {
                    core.db.pending_log_review(&core)
                }
            })
            .await?;
        }
        if method != "POST" {
            return Err(Error::missing("接口不存在或方法不匹配。"));
        }
        only(&params, &["action", "revision", "confirm"])?;
        if params["confirm"] != true {
            return Err(Error::new(
                403,
                "CONFIRM_REQUIRED",
                "请在桌面日志页明确确认本次操作。",
            ));
        }
        let action = field(&params, "action");
        let revision = field(&params, "revision");
        if !matches!(action, "restore" | "discard")
            || revision.len() != 64
            || !revision
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::bad("日志核查操作或确认标记格式无效。"));
        }
        // 与日志开关、备份恢复和显式清空一致：先稳定代理设置，再进入数据库事务。
        let _gate = proxy::lifecycle(core).await;
        let core = core.clone();
        return tokio::task::spawn_blocking(move || {
            let mut result = core.db.resolve_pending_logs(
                &core,
                field(&params, "action"),
                field(&params, "revision"),
            )?;
            if result
                .as_object_mut()
                .and_then(|v| v.remove("visibleChanged"))
                == Some(Value::Bool(true))
            {
                proxy::clear_cache_monitor(&core);
            }
            Ok(result)
        })
        .await?;
    }
    // 只接受显式空对象，不接受任意修复命令或外部传入的日志。
    if method == "POST" && path == "/api/desktop/assistant/diagnose" {
        only(&params, &[])?;
        return crate::assistant::desktop_diagnose(core).await;
    }
    // 桌面反馈严格要求对象，特别是清除不能把空值当成用户传入的空对象。
    if let Some(action) = path.strip_prefix("/api/desktop/feedback/") {
        return crate::feedback::handle(core, method, action, params).await;
    }
    if params.is_null() {
        params = json!({});
    }
    if !params.is_object() {
        return Err(Error::bad("参数必须是 JSON 对象。"));
    }
    // 这些方法只给原生窗口使用，不列入管理端口的公开接口。
    if path.starts_with("/api/desktop/accounts/") {
        return crate::accounts::handle(core, method, path, params).await;
    }
    if path.starts_with("/api/desktop/updates/") {
        return crate::updates::handle(core, method, path, params).await;
    }
    if path == "/api/desktop/routes/apply" && method == "POST" {
        return routes::handle(core, method, path, params).await;
    }
    if path == "/api/desktop/connection-mode" {
        return connection_mode::handle(core, method, &params).await;
    }
    if method == "POST"
        && matches!(
            path,
            "/api/desktop/backups/restore" | "/api/desktop/backups/rescue"
        )
    {
        only(&params, &["backupId", "review"])?;
        if path.ends_with("/rescue") {
            return crate::assistant::reviewed_rescue(core, &params).await;
        }
        return configs::handle(core, method, path, params).await;
    }
    if path == "/api/desktop/backups/preview" && method == "GET" {
        let core = core.clone();
        return tokio::task::spawn_blocking(move || {
            let id = field(&params, "id");
            let app = crate::canonical(field(&params, "appType"));
            let backup = core
                .db
                .backups((!id.is_empty()).then_some(id))?
                .into_iter()
                .find(|row| app.is_empty() || crate::canonical(field(row, "appType")) == app)
                .ok_or_else(|| Error::missing("没有可恢复的配置备份，请刷新备份列表。"))?;
            let mut info = configs::restore_preview(&core, field(&backup, "id"))?;
            info["createdAt"] = backup["createdAt"].clone();
            info["reason"] = backup["reason"].clone();
            Ok(info)
        })
        .await?;
    }
    if path == "/api/desktop/logs/snapshot" && method == "GET" {
        only(&params, &["revision"])?;
        let prior = match params.get_mut("revision") {
            None | Some(Value::Null) => None,
            Some(Value::String(s))
                if !s.is_empty() && s.len() <= 160 && s.bytes().all(|b| b.is_ascii_graphic()) =>
            {
                Some(std::mem::take(s))
            }
            _ => return Err(Error::bad("日志修订标记格式无效。")),
        };
        // 仅桌面进程可用。等待 SQLite、比较内容和解码均不占用网络工作线程。
        let db = core.db.clone();
        return tokio::task::spawn_blocking(move || db.log_snapshot(prior.as_deref())).await?;
    }
    if path == "/api/desktop/report/selection" && method == "GET" {
        return tokio::task::spawn_blocking(move || crate::diagnostics::report_selection(&params))
            .await?;
    }
    if path == "/api/desktop/report" && method == "GET" {
        only(&params, &[])?;
        let core = core.clone();
        return tokio::task::spawn_blocking(move || {
            crate::diagnostics::report(&core).map(Value::String)
        })
        .await?;
    }
    if path == "/api/desktop/health" && method == "GET" {
        let db = core.db.clone();
        return tokio::task::spawn_blocking(move || {
            let rows = db.logs(None, 1000)?;
            Ok(crate::diagnostics::health(
                rows["items"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
            ))
        })
        .await?;
    }
    let (_, empty) =
        definition(method, path).ok_or_else(|| Error::missing("接口不存在或方法不匹配。"))?;
    if empty {
        only(&params, &[])?
    }
    let part = path.split('/').nth(2).unwrap_or_default();
    match part {
        "health" => Ok(json!({"ok":true,"app":"phuket-switch","apiVersion":1})),
        "overview" => {
            let providers = core.db.snapshot()?;
            let mut counts = json!({"claude-desktop":0});
            let mut current = vec![];
            for app in APPS {
                counts[app] = json!(providers.iter().filter(|p| p["appType"] == app).count())
            }
            for p in providers.iter().filter(|p| p["isCurrent"] == true) {
                current.push(crate::db::provider_view(p))
            }
            let status = cloud::handle(core, "GET", "/api/phuket/status", json!({})).await?;
            let c = core.clone();
            let live = tokio::task::spawn_blocking(move || configs::live(&c)).await??;
            Ok(
                json!({"currentProviders":current,"providerCounts":counts,"liveCliStates":live,
               "proxy":core.proxy_status()?,"fastMode":core.db.get("fastMode")?,"phuket":status,"updatedAt":crate::now()}),
            )
        }
        "phuket" | "monitors" => cloud::handle(core, method, path, params).await,
        "network" => crate::network::handle(core, method, path, params).await,
        "assistant" => crate::assistant::handle(core, method, path, params).await,
        "lab" | "diagnostics" => crate::diagnostics::handle(core, method, path, params).await,
        "extensions" | "cc-switch" | "image-prompt" | "direct-download" => {
            crate::extensions::handle(core, method, path, params).await
        }
        "providers" | "fast-mode" | "settings" => {
            providers::handle(core, method, path, params).await
        }
        "backups" => configs::handle(core, method, path, params).await,
        "routes" if path.ends_with("-codex-catalog") => {
            configs::handle(core, method, path, params).await
        }
        "routes" => routes::handle(core, method, path, params).await,
        "proxy" => match (method, path) {
            ("POST", "/api/proxy/takeover") => configs::handle(core, method, path, params).await,
            ("GET", "/api/proxy/billing") => {
                crate::diagnostics::handle(core, method, path, params).await
            }
            ("GET", "/api/proxy/logs") => {
                only(&params, &["limit", "cursor"])?;
                let limit = match params.get("limit") {
                    None => 100,
                    Some(v) => v
                        .as_u64()
                        .or_else(|| v.as_str()?.parse().ok())
                        .filter(|v| (1..=crate::db::LOG_CAPACITY as u64).contains(v))
                        .ok_or_else(|| {
                            Error::bad(format!(
                                "日志条数应在 1 到 {} 之间。",
                                crate::db::LOG_CAPACITY
                            ))
                        })?,
                };
                // 与桌面快照一样，等待日志提交和解码整页都不占用转发线程。
                let db = core.db.clone();
                tokio::task::spawn_blocking(move || {
                    db.logs(params["cursor"].as_str(), limit as usize)
                })
                .await?
            }
            ("DELETE", "/api/proxy/logs") => {
                // 清空可能等待外部写锁，不占用处理代理响应的工作线程。
                let _gate = proxy::lifecycle(core).await;
                let core = core.clone();
                tokio::task::spawn_blocking(move || {
                    core.db.clear_history(&core)?;
                    proxy::clear_cache_monitor(&core);
                    Ok(Value::Null)
                })
                .await?
            }
            _ => proxy::handle(core, method, path, params).await,
        },
        _ => Err(Error::missing("没有此管理操作。")),
    }
}

#[cfg(test)]
mod log_observation_tests {
    use super::*;
    use std::time::Duration;
    use tokio::runtime::Builder;

    async fn observe_during_write() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::isolated(dir.path()).unwrap();
        let first = json!({"id":"旧行","statusCode":200,"inference":true,"outcome":"completed","phuketGroupId":9});
        core.db.add_log(&first, Some(7)).unwrap();
        let lock = rusqlite::Connection::open(core.data.join("phuket-switch.db")).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        // 临时库写锁挡住唯一的阻塞线程。网络线程必须能继续处理计时器和无关请求。
        let db = core.db.clone();
        let (started, ready) = tokio::sync::oneshot::channel();
        let writer = tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            db.add_log(
                &json!({"id":"新行","statusCode":502,"inference":true,"phuketGroupId":9}),
                Some(7),
            )
        });
        ready.await.unwrap();
        let mut page = core.call("GET", "/api/proxy/logs", json!({"limit":1}));
        let mut report = core.call("GET", "/api/desktop/report", json!({}));
        let mut health = core.call("GET", "/api/desktop/health", json!({}));
        let mut selected = core.call(
            "GET",
            "/api/desktop/report/selection",
            json!({"scope":"single","matched":1,"items":[first]}),
        );
        for request in [&mut page, &mut report, &mut health, &mut selected] {
            assert!(futures_util::poll!(request).is_pending());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(
            core.call("GET", "/api/health", json!({})).await.unwrap()["ok"],
            true
        );
        assert!(!writer.is_finished());
        lock.execute_batch("ROLLBACK").unwrap();
        writer.await.unwrap().unwrap();
        let page = page.await.unwrap();
        assert_eq!(page["total"], 2);
        assert_eq!(page["items"][0]["id"], "新行");
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert!(!page.to_string().contains("_billingOwner"));
        assert!(report.await.unwrap().as_str().unwrap().contains("共 2 条"));
        let groups = health.await.unwrap();
        assert_eq!(groups[0]["count"], 2);
        assert_eq!(groups[0]["completed"], 1);
        let receipt = selected.await.unwrap();
        let text = receipt["report"].as_str().unwrap();
        assert!(text.contains("200 完成") && !text.contains("502"));
        core.close().await;
    }

    #[test]
    fn observations_yield_on_current_and_multi_thread_runtimes() {
        for mut runtime in [Builder::new_current_thread(), Builder::new_multi_thread()] {
            let rt = runtime
                .worker_threads(2)
                .max_blocking_threads(1)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async { tokio::spawn(observe_during_write()).await.unwrap() });
        }
    }
}
