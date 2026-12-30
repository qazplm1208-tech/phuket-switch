//! 实验室和工作台共用的单轮请求。不会读取普通推理请求的正文，也不会跟随重定向。
use super::{
    metrics::{Metrics, Stream, error, upstream_error},
    official, s,
};
use crate::{Core, Error, Result, id, redact};
use regex::Regex;
use reqwest::{
    Method, Request, Response,
    header::{self, HeaderMap, HeaderName, HeaderValue},
};
use serde_json::{Value, json};
use std::{
    io::ErrorKind,
    sync::LazyLock,
    time::{Duration, Instant},
};
use url::Url;

type NetworkResult<T> = std::result::Result<T, reqwest::Error>;

/// 测试用内存传输代替真正的 HTTP 客户端，生产请求严格沿用全局出口选择。
pub(super) trait Sender: Sync {
    fn send(&self, request: Request) -> impl Future<Output = NetworkResult<Response>> + Send;
}

impl Sender for Core {
    async fn send(&self, request: Request) -> NetworkResult<Response> {
        self.http(request.url().as_str())
            .await
            .execute(request)
            .await
    }
}

pub(super) fn base_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| Error::bad("供应商地址无效。"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(Error::bad(
            "请使用无账号、密码和查询参数的 HTTP 或 HTTPS 地址。",
        ));
    }
    Ok(url)
}

pub(super) fn v1_url(base: &str, suffix: &str) -> Result<Url> {
    let mut url = base_url(base)?;
    let path = url.path().trim_end_matches('/');
    let root = if path
        .rsplit('/')
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("v1"))
    {
        &path[..path.len() - 3]
    } else {
        path
    };
    url.set_path(&format!("{root}/v1/{suffix}"));
    Ok(url)
}

pub(super) fn identity(body: &mut Value, url: &Url, cache: bool) {
    if official(url) && url.path().trim_end_matches('/').ends_with("/responses") {
        let key = id();
        if cache {
            body["prompt_cache_key"] = json!(key)
        }
        body["client_metadata"] = json!({"session_id":key,"thread_id":key});
    }
}

pub(super) fn scrub(raw: &str, secrets: &[&str]) -> String {
    static KEY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)sk-[a-z0-9._-]+").expect("密钥脱敏规则"));
    let mut out = raw.to_owned();
    for &secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret, "[已隐藏]");
            if let Some(cookie) = secret.strip_prefix("cookie:").filter(|s| !s.is_empty()) {
                out = out.replace(cookie, "[已隐藏]");
            }
        }
    }
    redact(&KEY.replace_all(&out, "[已隐藏]"))
}

pub(super) fn scrub_value(value: &mut Value, secrets: &[&str]) {
    match value {
        Value::String(v) => *v = scrub(v, secrets),
        Value::Object(map) => map.values_mut().for_each(|v| scrub_value(v, secrets)),
        Value::Array(items) => items.iter_mut().for_each(|v| scrub_value(v, secrets)),
        _ => {}
    }
}

pub(super) struct Post {
    pub url: Url,
    pub model: String,
    pub body: Value,
    pub headers: HeaderMap,
    pub fallback: Option<String>,
}

impl Post {
    pub fn new(url: Url, model: &str, body: Value) -> Self {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        Self {
            url,
            model: model.into(),
            body,
            headers,
            fallback: None,
        }
    }

    pub fn secret(&mut self, name: HeaderName, value: &str) -> Result<()> {
        if value.trim().is_empty() {
            return Err(Error::bad("缺少检测所需的凭据。"));
        }
        let mut v =
            HeaderValue::from_str(value).map_err(|_| Error::bad("检测凭据含有无效字符。"))?;
        v.set_sensitive(true);
        self.headers.insert(name, v);
        Ok(())
    }

    pub fn bearer(&mut self, key: &str) -> Result<()> {
        if key.trim().is_empty() {
            return Err(Error::bad("未配置供应商密钥。"));
        }
        self.secret(header::AUTHORIZATION, &format!("Bearer {key}"))
    }

    fn request(&self) -> Request {
        let mut request = Request::new(Method::POST, self.url.clone());
        *request.headers_mut() = self.headers.clone();
        *request.body_mut() = Some(self.body.to_string().into());
        request
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Job {
    Chat,
    Compare,
    Connection,
}

pub(super) struct Measurement {
    pub stats: Metrics,
    pub status: Option<u16>,
    pub latency: u64,
    pub effective: String,
    pub attempts: u8,
    pub fallback_status: Option<u16>,
}

fn connection_error(reason: Option<&reqwest::Error>) -> Value {
    let mut code = match reason {
        None => "TIMEOUT",
        Some(e) if e.is_timeout() => "TIMEOUT",
        Some(e) if e.is_connect() => "CONNECT_ERROR",
        _ => "NETWORK_ERROR",
    };
    let mut cause = reason.map(|v| v as &dyn std::error::Error);
    while let Some(e) = cause {
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            code = match io.kind() {
                ErrorKind::ConnectionRefused => "ECONNREFUSED",
                ErrorKind::ConnectionReset => "ECONNRESET",
                ErrorKind::ConnectionAborted => "ECONNABORTED",
                ErrorKind::TimedOut => "TIMEOUT",
                ErrorKind::NetworkUnreachable => "ENETUNREACH",
                ErrorKind::HostUnreachable => "EHOSTUNREACH",
                _ if io.raw_os_error() == Some(11001) => "ENOTFOUND",
                _ => code,
            };
        }
        cause = e.source();
    }
    let mut result = error(
        code,
        if code == "TIMEOUT" {
            "检测请求超时。"
        } else {
            "未能完成供应商连接，请检查网络和代理设置。"
        },
    );
    result["networkCode"] = json!(code);
    result
}

async fn payload(mut res: Response, limit: usize) -> NetworkResult<Value> {
    let mut raw = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        if raw.len() + chunk.len() > limit {
            return Ok(Value::Null);
        }
        raw.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&raw)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned())))
}

fn elapsed(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

impl Measurement {
    pub fn ok(&self) -> bool {
        self.attempts > 0 && matches!(self.status, Some(200..=299)) && self.stats.failure.is_none()
    }

    // 只计进入传输层的尝试，含超时；不代表已到达上游，更不代表扣费。
    async fn send(&mut self, transport: &impl Sender, request: Request) -> NetworkResult<Response> {
        self.attempts += 1;
        let response = transport.send(request).await?;
        // 下一次若未取得响应头，最后真实收到的 HTTP 状态仍是本次的状态。
        self.status = Some(response.status().as_u16());
        Ok(response)
    }

    async fn execute(
        &mut self,
        transport: &impl Sender,
        mut post: Post,
        job: Job,
        start: Instant,
    ) -> NetworkResult<()> {
        let mut response = self.send(transport, post.request()).await?;
        // 只在 Fast 混合策略明确返回网关拒绝时切回基础型号；不重试超时、断流或 HTTP 200 内的失败。
        if matches!(response.status().as_u16(), 502 | 503)
            && let Some(base) = post.fallback.take()
            && base != self.effective
            && (response.status().as_u16() == 503
                || crate::proxy::responses_gateway_allows_fallback(&mut response).await)
        {
            self.fallback_status = self.status;
            drop(response);
            post.body["model"] = json!(base);
            self.effective = base;
            response = self.send(transport, post.request()).await?;
        }
        let status = response.status().as_u16();
        let check = job == Job::Connection;
        if !response.status().is_success() {
            let data = if check {
                payload(response, 1024 * 1024).await.unwrap_or_default()
            } else {
                Value::Null
            };
            self.stats.failure = Some(upstream_error(&data, Some(status)));
            return Ok(());
        }
        let streaming = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.to_ascii_lowercase().contains("text/event-stream"));
        if streaming {
            let mut decoder = Stream::default();
            while let Some(chunk) = response.chunk().await? {
                decoder.push(&chunk, &mut self.stats, elapsed(start));
                if self.stats.failure.is_some() {
                    break;
                }
            }
            decoder.finish(&mut self.stats, elapsed(start));
            if self.stats.failure.is_none() && !self.stats.terminal {
                self.stats.failure = Some(error("TRUNCATED", "上游响应未完整结束。"));
            }
        } else {
            let mut parser = self.stats.json();
            while let Some(chunk) = response.chunk().await? {
                parser.push(&chunk);
            }
            self.stats.snapshot(parser.finish(), elapsed(start));
        }
        if check && self.stats.failure.is_none() && self.stats.text.trim().is_empty() {
            self.stats.failure = Some(error("INVALID_RESPONSE", "未收到有效的模型回复。"));
        }
        Ok(())
    }

    pub fn lab_error(&self) -> Option<String> {
        let failure = self.stats.failure.as_ref()?;
        Some(match s(failure, "code") {
            "TIMEOUT" => "请求超时。".into(),
            "UPSTREAM_ERROR" => "上游报告推理失败。".into(),
            _ => s(failure, "message").to_owned(),
        })
    }
}

pub(super) async fn run(
    transport: &impl Sender,
    post: Post,
    job: Job,
    timeout: Duration,
) -> Measurement {
    let limit = match job {
        Job::Chat => 512 * 1024,
        Job::Compare => 256,
        Job::Connection => 8192,
    };
    let mut result = Measurement {
        stats: Metrics::new(limit),
        status: None,
        latency: 0,
        effective: post.model.clone(),
        attempts: 0,
        fallback_status: None,
    };
    let start = Instant::now();
    match tokio::time::timeout(timeout, result.execute(transport, post, job, start)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => result.stats.failure = Some(connection_error(Some(&e))),
        Err(_) => result.stats.failure = Some(connection_error(None)),
    }
    result.latency = elapsed(start);
    result
}
