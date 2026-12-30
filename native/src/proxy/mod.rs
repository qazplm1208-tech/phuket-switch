//! 仅绑定本机回环的推理代理。每个 HTTP 请求或 WS 轮次独立选路，不按正文或编号去重。
mod cache;
mod forward;
mod history;
pub(crate) mod metrics;
mod profile;
mod response_model;
mod retry;
mod routing;
pub(crate) mod speed;
#[cfg(test)]
mod tests;
mod transport;
mod ws;
mod ws_stream;

use crate::{Core, Error, Result, now};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use url::Url;

const MAX_BODY: usize = 128 * 1024 * 1024;
pub(crate) const OPENAI: &str = "openai-responses";
pub(crate) const CLAUDE: &str = "anthropic-messages";
pub(crate) const GOOGLE: &str = "gemini-native";
pub(crate) const DSH: &str = "deepseek-harness";

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}
fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn remove(value: &mut Value, name: &str) -> Option<Value> {
    value.as_object_mut()?.remove(name)
}
fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
}
/// 仅用于 Fast 混合回退。只返回本次 Responses 网关拒绝是否允许降级，不向调用方暴露错误正文。
pub(crate) async fn responses_gateway_allows_fallback(response: &mut reqwest::Response) -> bool {
    use transport::MAX_DIAGNOSTIC;
    if response.status() != StatusCode::BAD_GATEWAY
        || response
            .content_length()
            .is_some_and(|n| n > MAX_DIAGNOSTIC as u64)
    {
        return false;
    }
    let mut types = response.headers().get_all(header::CONTENT_TYPE).iter();
    let content_type = match types.next() {
        Some(value) => match value.to_str() {
            Ok(value) => value.trim().to_ascii_lowercase(),
            Err(_) => return false,
        },
        None => String::new(),
    };
    let mime = content_type.split(';').next().unwrap_or_default().trim();
    if types.next().is_some()
        || !(matches!(
            mime,
            "" | "application/json" | "text/json" | "text/plain" | "text/event-stream"
        ) || mime.ends_with("+json"))
    {
        return false;
    }
    // 与代理错误预读同限；所有分块共用一个截止点，不能只凭已读到的前缀再发。
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
    let mut raw = Vec::new();
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, response.chunk()).await {
            Ok(Ok(Some(part))) if part.len() <= MAX_DIAGNOSTIC - raw.len() => {
                raw.extend_from_slice(&part);
            }
            Ok(Ok(None)) if tokio::time::Instant::now() < deadline => {
                return retry::Evidence::responses_error(502, &content_type, &raw)
                    .block
                    .is_none();
            }
            _ => return false,
        }
    }
    false
}

fn put_header(headers: &mut HeaderMap, name: &'static str, val: &str) {
    if !val.is_empty()
        && val.len() <= 8192
        && let Ok(v) = HeaderValue::from_str(val)
    {
        headers.insert(name, v);
    }
}
fn timeout_error() -> Error {
    Error::new(504, "TIMEOUT", "等待上游响应超时。")
}
fn cancelled() -> Error {
    Error::new(499, "CANCELLED", "客户端已取消请求。")
}

#[derive(Default, Clone)]
pub struct Proxy(Arc<Inner>);

#[derive(Default)]
struct Inner {
    lifecycle: tokio::sync::Mutex<()>,
    listener: Mutex<Option<Listener>>,
    last_error: Mutex<Option<String>>,
    counter: AtomicU64,
    ws_cancel: Mutex<CancellationToken>,
    backup_cooldown: TimedKeys,
    ws_cooldown: TimedKeys,
    cache: cache::Store,
    response_bindings: Mutex<history::Bindings>,
    catalogs: crate::aggregation::CatalogCache,
}
struct Listener {
    started: String,
    port: u16,
    stop: CancellationToken,
    task: JoinHandle<()>,
}
#[derive(Default)]
struct TimedKeys(Mutex<HashMap<String, Instant>>);
impl TimedKeys {
    fn active(&self, key: &str) -> bool {
        self.0
            .lock()
            .get(key)
            .is_some_and(|time| *time > Instant::now())
    }
    fn pause(&self, key: String, seconds: u64, limit: usize) {
        let mut map = self.0.lock();
        let now = Instant::now();
        if map.len() >= limit {
            map.retain(|_, time| *time > now);
            if map.len() >= limit
                && let Some(first) = map.iter().min_by_key(|(_, t)| **t).map(|(k, _)| k.clone())
            {
                map.remove(&first);
            }
        }
        map.insert(key, now + Duration::from_secs(seconds));
    }
}

pub fn clear_cache_monitor(core: &Core) {
    core.proxy.0.cache.clear();
}

pub fn status(core: &Core) -> Result<Value> {
    let p = &core.proxy.0;
    let settings = core.db.get("proxySettings")?;
    let takeover = core.db.get("proxyTakeover")?;
    let listener = p.listener.lock();
    let active = listener
        .as_ref()
        .filter(|l| !l.task.is_finished() && !l.stop.is_cancelled());
    let mut result = json!({
        "running":active.is_some(),"settings":settings, "takeover":takeover,
        "baseUrl":active.map(|l| format!("http://127.0.0.1:{}", l.port)),
        "startedAt":active.map(|l| &l.started),
        "requestCount":p.counter.load(Ordering::Relaxed)
    });
    if let Some(message) = p.last_error.lock().as_ref() {
        result["lastError"] = json!(message);
    }
    Ok(result)
}

fn port(settings: &Value) -> Result<u16> {
    settings["port"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| Error::bad("本地代理端口必须在 1～65535 之间。"))
}

async fn bind(core: &Core, cfg: &Value) -> Result<TcpListener> {
    if cfg["host"] != "127.0.0.1" {
        return Err(Error::bad("代理只允许监听本机回环地址。"));
    }
    if core.shutdown.is_cancelled() {
        return Err(Error::conflict("程序正在退出。"));
    }
    let target = port(cfg)?;
    TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, target))
        .await
        .map_err(|error| {
            let reason = if error.kind() == std::io::ErrorKind::AddrInUse {
                "端口已被占用"
            } else {
                "无法绑定，请检查占用或权限"
            };
            Error::new(
                409,
                "PROXY_PORT_UNAVAILABLE",
                format!("本地代理端口 :{target} {reason}。"),
            )
        })
}
#[derive(Clone)]
struct Service {
    core: Core,
    stop: CancellationToken,
}
fn listen(core: &Core, tcp: TcpListener, port: u16) {
    let p = &core.proxy.0;
    let stop = core.shutdown.child_token();
    let service = Service {
        core: core.clone(),
        stop: stop.clone(),
    };
    let app = Router::new().fallback(dispatch).with_state(service.clone());
    let task = tokio::spawn(async move {
        if axum::serve(tcp, app)
            .with_graceful_shutdown(service.stop.clone().cancelled_owned())
            .await
            .is_err()
        {
            *service.core.proxy.0.last_error.lock() = Some("本地代理监听异常。".to_owned());
        }
        service.stop.cancel();
    });
    *p.last_error.lock() = None;
    p.counter.store(0, Ordering::Relaxed);
    *p.listener.lock() = Some(Listener {
        started: now(),
        port,
        stop,
        task,
    });
}
fn close_ws(core: &Core) {
    std::mem::take(&mut *core.proxy.0.ws_cancel.lock()).cancel();
}
async fn close(core: &Core) {
    let listener = core.proxy.0.listener.lock().take();
    close_ws(core);
    if let Some(mut listener) = listener {
        listener.stop.cancel();
        if tokio::time::timeout(Duration::from_secs(3), &mut listener.task)
            .await
            .is_err()
        {
            listener.task.abort();
            let _ = listener.task.await;
        }
    }
}
// 还原快照期间保持本实例监听状态稳定，外部更换端口及启停操作等待文件提交完成。
pub(crate) async fn lifecycle(core: &Core) -> tokio::sync::MutexGuard<'_, ()> {
    core.proxy.0.lifecycle.lock().await
}
pub async fn start(core: &Core) -> Result<Value> {
    with_listener(core, true, |state| Ok(state.clone())).await
}

// 将绑定、配置提交和失败回退串在同一把锁下；不能关闭原本就在使用的监听。
pub(crate) async fn with_listener<T>(
    core: &Core,
    ensure: bool,
    action: impl FnOnce(&Value) -> Result<T>,
) -> Result<T> {
    let _gate = core.proxy.0.lifecycle.lock().await;
    let current = status(core)?;
    if !ensure || current["running"] == true {
        return action(&current);
    }
    let cfg = &current["settings"];
    let tcp = bind(core, cfg).await.inspect_err(|e| {
        *core.proxy.0.last_error.lock() = Some(e.message.clone());
    })?;
    listen(core, tcp, port(cfg)?);
    let result = status(core).and_then(|state| action(&state));
    if result.is_err() {
        close(core).await;
    }
    result
}
pub async fn stop(core: &Core) -> Result<Value> {
    let _gate = core.proxy.0.lifecycle.lock().await;
    close(core).await;
    clear_cache_monitor(core);
    status(core)
}

fn settings(mut cfg: Value) -> Result<Value> {
    let fields = [
        "host",
        "port",
        "failoverEnabled",
        "autoRetryCount",
        "requestTimeoutMs",
        "logRequests",
        "openaiWebSocket",
        "mediaBridgeEnabled",
        "mediaAllowedRoots",
        "videoBridgeMode",
    ];
    if cfg
        .as_object()
        .is_none_or(|o| o.keys().any(|k| !fields.contains(&k.as_str())))
        || cfg["host"] != "127.0.0.1"
    {
        return Err(Error::bad("本地代理设置无效，仅允许监听 127.0.0.1。"));
    }
    port(&cfg)?;
    for (name, default) in [
        ("autoRetryCount", json!(2)),
        ("openaiWebSocket", json!(false)),
        ("mediaBridgeEnabled", json!(true)),
        ("mediaAllowedRoots", json!([])),
        ("videoBridgeMode", json!("client")),
    ] {
        if cfg.get(name).is_none() {
            cfg[name] = default;
        }
    }
    if [
        "failoverEnabled",
        "logRequests",
        "openaiWebSocket",
        "mediaBridgeEnabled",
    ]
    .iter()
    .any(|k| !cfg[*k].is_boolean())
        || !matches!(cfg["autoRetryCount"].as_u64(), Some(0..=5))
        || !matches!(cfg["requestTimeoutMs"].as_u64(), Some(1..=1_800_000))
        || !matches!(s(&cfg, "videoBridgeMode"), "client" | "server")
    {
        return Err(Error::bad("请检查代理开关、重试次数、请求超时和视频模式。"));
    }
    let err = || Error::bad("最多允许 32 个本地子目录，不允许整盘或网络路径。");
    let roots = cfg["mediaAllowedRoots"].as_array_mut().ok_or_else(err)?;
    if roots.len() > 32 {
        return Err(err());
    }
    for root in roots {
        let val = root.as_str().ok_or_else(err)?.trim();
        let path = Path::new(val);
        if val.is_empty()
            || val.len() > 4096
            || val.contains(['\r', '\n', '\0'])
            || val.replace('\\', "/").starts_with("//")
            || !path.is_absolute()
            || path.parent().is_none()
            || path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(err());
        }
        *root = json!(val);
    }
    Ok(cfg)
}

async fn update(core: &Core, params: Value) -> Result<Value> {
    let cfg = settings(params)?;
    let _gate = core.proxy.0.lifecycle.lock().await;
    let current = status(core)?;
    let old = &current["settings"];
    let rebind = old["port"] != cfg["port"];
    if rebind
        && current["takeover"]
            .as_object()
            .is_some_and(|map| map.values().any(|v| v == true))
    {
        return Err(Error::conflict("修改代理端口前请先关闭接管。"));
    }
    // 先占用新端口再切换；绑定或保存失败均保留原服务和原有设置。
    let new = if rebind && current["running"] == true {
        Some(bind(core, &cfg).await.map_err(|e| {
            // 换端口失败属于这次修改，不能把正常工作的旧监听标记为异常。
            Error::new(
                e.status,
                "PROXY_REBIND_FAILED",
                format!("{}未切换，原代理仍在 :{} 运行。", e.message, old["port"]),
            )
        })?)
    } else {
        None
    };
    let ws_change = (old["openaiWebSocket"] == true) != (cfg["openaiWebSocket"] == true);
    core.db.set("proxySettings", &cfg)?;
    // 与旧版一致：切换传输方式时更新已启用的 Codex 配置，不能覆盖官方登录路由。
    let sync = (|| -> Result<()> {
        if ws_change
            && !crate::configs::is_official(core)
            && let Some(provider) = core.db.current("codex")?
        {
            crate::configs::apply(
                core,
                &provider,
                &json!({"proxyRoot":core.proxy_root("codex")}),
            )?;
        }
        if rebind {
            crate::configs::migrate_image_prompts(core)?;
        }
        Ok(())
    })();
    if let Err(e) = sync {
        core.db.set("proxySettings", old)?;
        return Err(e);
    }
    if let Some(tcp) = new {
        close(core).await;
        listen(core, tcp, port(&cfg)?);
    } else if rebind {
        *core.proxy.0.last_error.lock() = None;
    }
    if old["logRequests"] != cfg["logRequests"] {
        clear_cache_monitor(core);
    }
    if ws_change {
        core.proxy.0.ws_cooldown.0.lock().clear();
        if cfg["openaiWebSocket"] != true {
            close_ws(core);
        }
    }
    status(core)
}

pub async fn handle(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    match (method, path) {
        ("GET", "/api/proxy/status") => status(core),
        ("POST", "/api/proxy/start") => start(core).await,
        ("POST", "/api/proxy/stop") => stop(core).await,
        ("PUT", "/api/proxy/settings") => update(core, params).await,
        ("GET", "/api/proxy/native-cache") => profile::profiles(core),
        ("PUT", "/api/proxy/native-cache") => profile::set(core, params),
        ("POST", "/api/proxy/native-cache/check") => profile::check(core, params).await,
        _ => Err(Error::missing("未找到该代理管理接口。")),
    }
}

fn local_host(host: &str) -> bool {
    let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    !host.contains('@')
        && !host.ends_with(':')
        && matches!(
            authority.host().to_ascii_lowercase().as_str(),
            "localhost" | "127.0.0.1" | "[::1]"
        )
        && (authority.host().len() == host.len() || authority.port_u16().is_some())
}
fn is_local(headers: &HeaderMap) -> bool {
    if !local_host(header_text(headers, "host"))
        || header_text(headers, "sec-fetch-site").eq_ignore_ascii_case("cross-site")
        || headers.get_all(header::ORIGIN).iter().count() > 1
    {
        return false;
    }
    !headers.contains_key(header::ORIGIN)
        || Url::parse(header_text(headers, "origin")).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.username().is_empty()
                && u.password().is_none()
                && u.host_str().is_some_and(local_host)
        })
}
fn error_response(error: Error, google: bool, anthropic: bool) -> Response {
    let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let msg = crate::redact(&error.message);
    let body = if google {
        let code = match error.status {
            400 => "INVALID_ARGUMENT",
            401 => "UNAUTHENTICATED",
            403 => "PERMISSION_DENIED",
            404 => "NOT_FOUND",
            413 | 429 => "RESOURCE_EXHAUSTED",
            499 => "CANCELLED",
            502 => "UNAVAILABLE",
            503 => "UNAVAILABLE",
            504 => "DEADLINE_EXCEEDED",
            _ => "INTERNAL",
        };
        json!({"error":{"code":error.status,"message":msg,"status":code}})
    } else if anthropic {
        json!({"type":"error","error":{"type":if error.status==400 {"invalid_request_error"} else {"api_error"},"message":msg}})
    } else {
        json!({"error":{"code":error.code,"message":msg}})
    };
    (status, Json(body)).into_response()
}
async fn dispatch(State(service): State<Service>, req: Request) -> Response {
    let path = req.uri().path();
    let anthropic = path.starts_with("/claude-desktop/")
        || path.starts_with("/claude/")
        || path.contains("/v1/messages");
    let google = path.contains("/v1beta/");
    let mut response = tokio::select! {
        _=service.stop.cancelled()=>error_response(cancelled(),google,anthropic),
        result=route(&service,req)=>result.unwrap_or_else(|e|error_response(e,google,anthropic)),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
async fn route(service: &Service, req: Request) -> Result<Response> {
    if !is_local(req.headers()) || req.uri().authority().is_some() {
        return Err(Error::new(403, "LOOPBACK_ONLY", "仅允许本机客户端访问。"));
    }
    let core = &service.core;
    let path = req.uri().path().trim_end_matches('/');
    let method = req.method();
    let route = path.strip_prefix("/deepseek-harness").unwrap_or(path);
    let claude = path
        .strip_prefix("/claude-desktop")
        .or_else(|| path.strip_prefix("/claude"))
        .filter(|suffix| suffix.starts_with('/'));
    let read = method == Method::GET || method == Method::HEAD;
    if req.headers().contains_key(header::UPGRADE) {
        if route != "/v1/responses" {
            return Err(Error::missing("未知的 WebSocket 接口。"));
        }
        return ws::upgrade(service, req).await;
    }
    let files = route.strip_prefix("/v1/files").is_some_and(|rest| {
        if rest.is_empty() {
            return read || method == Method::POST;
        }
        let Some(item) = rest.strip_prefix('/') else {
            return false;
        };
        let id = item.strip_suffix("/content").unwrap_or(item);
        !id.is_empty() && !id.contains('/') && (read || (id == item && method == Method::DELETE))
    });
    if files
        || (method == Method::POST && matches!(path, "/v1/images/generations" | "/v1/images/edits"))
    {
        core.proxy.0.counter.fetch_add(1, Ordering::Relaxed);
        return crate::media::forward(core, req).await;
    }
    let route = claude.unwrap_or(route);
    let google = claude.is_none()
        && route
            .strip_prefix("/gemini")
            .or_else(|| route.strip_prefix("/antigravity"))
            .unwrap_or(route)
            .starts_with("/v1beta/");
    if google && method != Method::GET && method != Method::POST {
        return Err(Error::new(
            405,
            "METHOD_NOT_ALLOWED",
            "此接口仅支持 GET 和 POST。",
        ));
    }
    if google
        || (read && route == "/v1/models")
        || (method == Method::POST
            && (matches!(route, "/v1/messages" | "/v1/messages/count_tokens")
                || (claude.is_none() && matches!(route, "/v1/responses" | "/v1/chat/completions"))
                || path == "/v1/responses/compact"))
    {
        return forward::http(service, req).await;
    }
    Err(Error::missing("未知的本地推理接口。"))
}
