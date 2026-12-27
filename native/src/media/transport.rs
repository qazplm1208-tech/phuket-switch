use crate::{Core, Error, Result, id, now};
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use futures_util::stream;
use regex::Regex;
use serde_json::{Value, json};
use std::{
    net::IpAddr,
    sync::LazyLock,
    time::{Duration, Instant},
};
use url::Url;

use super::{files, images};

pub(super) const MIB: usize = 1024 * 1024;
pub(super) const MAX_ERROR: usize = 16 * 1024;
pub(super) const MAX_FILE: usize = 512 * MIB;

pub(super) fn scratch_root() -> std::path::PathBuf {
    #[cfg(test)]
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        return dir.to_path_buf();
    }
    std::env::temp_dir()
}
const ERROR_HEADERS: [&str; 3] = ["retry-after", "request-id", "x-request-id"];
const HIDDEN: &str = "[REDACTED]";

pub(super) fn string<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

pub(super) fn timeout(settings: &Value) -> Duration {
    Duration::from_millis(
        settings["requestTimeoutMs"]
            .as_u64()
            .unwrap_or_default()
            .clamp(300_000, 1_800_000),
    )
}

pub(super) fn cancelled() -> Error {
    Error::new(499, "CANCELLED", "已取消媒体请求。")
}

pub(super) fn timed_out() -> Error {
    Error::new(504, "TIMEOUT", "上游媒体请求超时。")
}

pub(super) fn network_error(e: reqwest::Error) -> Error {
    if e.is_timeout() {
        timed_out()
    } else {
        Error::upstream("无法完成上游媒体请求。")
    }
}

pub(super) fn reject_redirect(status: StatusCode) -> Result<()> {
    if status.is_redirection() {
        return Err(Error::new(
            502,
            "UPSTREAM_REDIRECT",
            "上游服务返回异常跳转，请检查服务地址。",
        ));
    }
    Ok(())
}

pub(super) fn endpoint(config: &Value, settings: &Value, path: &str) -> Result<Url> {
    let raw = string(config, "baseUrl").trim().trim_end_matches('/');
    let invalid = || Error::bad("媒体服务地址无效。");
    let mut base = Url::parse(raw).map_err(|_| invalid())?;
    if !matches!(base.scheme(), "http" | "https")
        || base.host().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
        || raw.contains(['\\', '\r', '\n', '\t', ' '])
    {
        return Err(invalid());
    }
    let host = base
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']'])
        .trim_end_matches('.');
    let local = host == "localhost"
        || host.ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| {
            let ip = ip.to_canonical();
            ip.is_loopback() || ip.is_unspecified()
        });
    if local
        && base
            .port_or_known_default()
            .map(u64::from)
            .is_some_and(|port| port == 15720 || port == settings["port"].as_u64().unwrap_or(15722))
    {
        return Err(Error::conflict("媒体服务地址不能指向本地代理自身。"));
    }
    let mut prefix = base.path().trim_end_matches('/');
    if prefix.to_ascii_lowercase().ends_with("/v1") {
        prefix = &prefix[..prefix.len() - 3];
    }
    base.set_path(&format!("{prefix}{path}"));
    Ok(base)
}

pub(super) fn content_type(headers: &HeaderMap) -> &str {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

pub(super) fn is_multipart(kind: &str) -> bool {
    let mut parts = kind.split(';');
    parts
        .next()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("multipart/form-data"))
        && parts.any(|param| {
            param.split_once('=').is_some_and(|(k, v)| {
                let v = v.trim().trim_matches('"');
                k.trim().eq_ignore_ascii_case("boundary") && !v.trim().is_empty() && v.len() <= 70
            })
        })
}

pub(super) fn too_large() -> Error {
    Error::new(413, "PAYLOAD_TOO_LARGE", "媒体请求超过允许的大小。")
}

pub(super) fn check_length(headers: &HeaderMap, limit: usize) -> Result<()> {
    if let Some(value) = headers.get(header::CONTENT_LENGTH) {
        let bytes = value
            .to_str()
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or_else(|| Error::bad("请求长度无效。"))?;
        if bytes > limit as u64 {
            return Err(too_large());
        }
    }
    Ok(())
}

/// 同时约束声明的长度和逐块读取的实际长度，错误体只截取前 16 KiB。
pub(super) async fn read_limited(
    mut response: reqwest::Response,
    limit: usize,
    truncate: bool,
) -> Result<Vec<u8>> {
    let large = || Error::new(502, "UPSTREAM_TOO_LARGE", "上游返回的媒体数据过大。");
    if !truncate
        && response
            .content_length()
            .is_some_and(|len| len > limit as u64)
    {
        return Err(large());
    }
    let mut result = Vec::with_capacity(
        (response.content_length().unwrap_or_default() as usize)
            .min(limit)
            .min(MIB),
    );
    while let Some(part) = response.chunk().await.map_err(network_error)? {
        let room = limit - result.len();
        if part.len() > room && !truncate {
            return Err(large());
        }
        result.extend_from_slice(&part[..part.len().min(room)]);
        if truncate && result.len() == limit {
            break;
        }
    }
    Ok(result)
}

pub(super) fn safe(text: &str, secrets: &[&str]) -> String {
    static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r#"(?i)\b(?:bearer\s+[^\s,"'\\]+|sk-[a-z0-9_-]+|rt_[a-z0-9_-]{16,}|ccs-[a-z0-9_-]{8,}|AIza[a-z0-9_-]{12,}|eyJ[\w-]+\.[\w-]+\.[\w-]+)"#
    ).unwrap()
    });
    let mut result = text.to_owned();
    for key in secrets.iter().copied().filter(|key| !key.is_empty()) {
        if result.contains(key) {
            result = result.replace(key, HIDDEN);
        }
    }
    crate::redact(&CREDENTIAL.replace_all(&result, HIDDEN))
}

pub(super) fn sensitive_name(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "key",
        "token",
        "authorization",
        "password",
        "passwd",
        "secret",
        "credential",
        "cookie",
        "signature",
    ]
    .iter()
    .any(|part| key.contains(part))
}

fn redact_value(value: &mut Value, secrets: &[&str]) {
    match value {
        Value::Object(fields) => {
            for (key, mut v) in std::mem::take(fields) {
                if sensitive_name(&key) {
                    v = Value::String(HIDDEN.to_owned());
                } else {
                    redact_value(&mut v, secrets);
                }
                fields.insert(safe(&key, secrets), v);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| redact_value(v, secrets)),
        Value::String(s) => *s = safe(s, secrets),
        _ => {}
    }
}

pub(super) fn model_label(s: &str, secrets: &[&str]) -> String {
    if s.len() > 256 || s.to_ascii_lowercase().contains("base64,") || s.contains(['\r', '\n']) {
        return "[省略]".to_owned();
    }
    safe(s, secrets)
}

fn copy_headers(
    source: &HeaderMap,
    dest: &mut HeaderMap,
    names: &[&'static str],
    secrets: &[&str],
) {
    for &name in names {
        if let Some(v) = source.get(name) {
            if let Ok(text) = v.to_str() {
                if safe(text, secrets) != text {
                    continue;
                }
            } else if name != "content-disposition" {
                continue;
            }
            dest.insert(name, v.clone());
        }
    }
}

pub(super) async fn error_response(
    upstream: reqwest::Response,
    secrets: &[&str],
) -> Result<Response> {
    let status = upstream.status();
    let mut headers = HeaderMap::new();
    copy_headers(upstream.headers(), &mut headers, &ERROR_HEADERS, secrets);
    let raw = read_limited(upstream, MAX_ERROR, true).await?;
    if let Ok(mut value) = serde_json::from_slice::<Value>(&raw) {
        redact_value(&mut value, secrets);
        let wire = serde_json::to_vec(&value)?;
        if wire.len() <= MAX_ERROR {
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            return Ok((status, headers, wire).into_response());
        }
    }
    let text = String::from_utf8_lossy(&raw);
    // 不回显截断后无法按字段脱敏的 JSON，也不把上游 HTML 作为网页交付。
    let mut detail = if text.trim_start().starts_with(['{', '[']) {
        format!("上游媒体服务返回错误（HTTP {}）。", status.as_u16())
    } else {
        safe(&text, secrets)
    };
    let mut end = MAX_ERROR.min(detail.len());
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    detail.truncate(end);
    Ok((status, headers, detail).into_response())
}

/// 日志只持有元数据，文件下载完成或客户端取消时才结算。
pub(super) struct Audit {
    core: Core,
    started: Instant,
    enabled: bool,
    pub(super) data: Value,
}

impl Drop for Audit {
    fn drop(&mut self) {
        if self.enabled {
            self.data["outcome"] = json!(match self.data["statusCode"].as_u64() {
                Some(200..=299) => "completed",
                Some(499) => "cancelled",
                _ => "failed",
            });
            self.data["latencyMs"] = json!(self.started.elapsed().as_millis());
            self.core.db.record_response(&self.data, None);
        }
    }
}

pub(super) enum Delivery {
    Complete(Response),
    Stream(reqwest::Response, HeaderMap),
}

impl Delivery {
    pub(super) fn file(upstream: reqwest::Response, secrets: &[&str]) -> Self {
        let mut headers = HeaderMap::new();
        copy_headers(upstream.headers(), &mut headers, &ERROR_HEADERS, secrets);
        copy_headers(
            upstream.headers(),
            &mut headers,
            &["content-type", "content-disposition"],
            secrets,
        );
        if upstream
            .headers()
            .get(header::CONTENT_ENCODING)
            .is_none_or(|v| v == "identity")
            && let Some(len) = upstream.headers().get(header::CONTENT_LENGTH)
        {
            headers.insert(header::CONTENT_LENGTH, len.clone());
        }
        Self::Stream(upstream, headers)
    }
}

pub async fn forward(core: &Core, req: Request) -> Result<Response> {
    let settings = core.db.get("proxySettings")?;
    let mut audit = Audit {
        core: core.clone(),
        enabled: settings["logRequests"] != false,
        started: Instant::now(),
        data: json!({
            "id":id(), "createdAt":now(), "protocol":"openai-responses", "appType":"codex",
            "providerId":null, "model":"", "effectiveModel":"", "statusCode":499,
            "failoverCount":0, "fastFallback":false
        }),
    };
    let action = async {
        let path = req.uri().path().trim_end_matches('/');
        if matches!(path, "/v1/images/generations" | "/v1/images/edits")
            && req.method() == Method::POST
        {
            images::send(core, &settings, req, &mut audit)
                .await
                .map(Delivery::Complete)
        } else {
            // Files 的列表、上传、下载和删除保留独立日志，不参与模型成功率和计费归属。
            audit.data["inference"] = json!(false);
            files::send(core, &settings, req, &mut audit).await
        }
    };
    let result = tokio::select! {
        _ = core.shutdown.cancelled() => Err(cancelled()),
        result = tokio::time::timeout(timeout(&settings), action) => result.unwrap_or_else(|_| Err(timed_out())),
    };
    match result {
        Err(e) => {
            audit.data["statusCode"] = json!(e.status);
            audit.data["error"] = json!(e.code);
            Err(e)
        }
        Ok(Delivery::Complete(response)) => {
            audit.data["statusCode"] = json!(response.status().as_u16());
            Ok(response)
        }
        Ok(Delivery::Stream(upstream, headers)) => {
            let status = upstream.status();
            if reqwest::StatusCode::NO_CONTENT == status || upstream.content_length() == Some(0) {
                audit.data["statusCode"] = json!(status.as_u16());
                return Ok((status, headers, Body::empty()).into_response());
            }
            // 只采用实际透传给下游的长度，压缩解码或分块传输仍以 EOF 为准。
            let remaining = headers
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
            let chunks = stream::try_unfold(
                (upstream, audit, remaining),
                move |(mut upstream, mut log, mut left)| async move {
                    if left == Some(0) {
                        return Ok(None);
                    }
                    let chunk = tokio::select! {
                        _ = log.core.shutdown.cancelled() => Err(cancelled()),
                        r = upstream.chunk() => r.map_err(network_error)
                    };
                    match chunk {
                        Ok(Some(part)) => {
                            // Hyper 发送满足 Content-Length 的最后一个帧后可直接丢弃流，不会再轮询 EOF。
                            if let Some(n) = left {
                                let Some(rest) = n.checked_sub(part.len() as u64) else {
                                    log.data["statusCode"] = json!(502);
                                    log.data["error"] = json!("FILE_LENGTH_MISMATCH");
                                    return Err(Error::upstream("上游文件内容超过声明长度。"));
                                };
                                left = Some(rest);
                                if rest == 0 {
                                    log.data["statusCode"] = json!(status.as_u16());
                                }
                            }
                            Ok::<Option<(Bytes, _)>, Error>(Some((part, (upstream, log, left))))
                        }
                        Ok(None) if left.is_some_and(|n| n != 0) => {
                            log.data["statusCode"] = json!(502);
                            log.data["error"] = json!("FILE_LENGTH_MISMATCH");
                            Err(Error::upstream("上游文件传输提前中断。"))
                        }
                        Ok(None) => {
                            log.data["statusCode"] = json!(upstream.status().as_u16());
                            Ok(None)
                        }
                        Err(e) => {
                            log.data["statusCode"] = json!(e.status);
                            log.data["error"] = json!(e.code);
                            Err(e)
                        }
                    }
                },
            );
            Ok((status, headers, Body::from_stream(chunks)).into_response())
        }
    }
}
