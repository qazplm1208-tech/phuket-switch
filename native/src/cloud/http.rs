use super::malformed;
use crate::{BASE_URL, Core, Error, Result, VERSION};
use reqwest::{
    Method, RequestBuilder, Response,
    header::{self, HeaderMap, HeaderValue},
};
use serde_json::Value;
use std::time::Duration;
use url::{Host, Url};

const MAX_JSON: usize = 16 * 1024 * 1024;

pub(super) fn agent() -> String {
    let os = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        name => name,
    };
    format!("PhuketSwitch/{VERSION} ({os}; +{BASE_URL})")
}

fn invalid_url() -> Error {
    Error::bad("请使用不含用户信息、查询参数、片段或相对路径的 HTTP 或 HTTPS 服务地址。")
}

/// 先检查原始字符串，再解析。URL 解析器会修复反斜线、空主机及相对路径，不能据此放行。
pub(super) fn checked_base(raw: &str) -> Result<Url> {
    let (scheme, rest) = raw.split_once("://").ok_or_else(invalid_url)?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if raw.len() > 4096
        || !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
        || authority.is_empty()
        || authority.contains(['@', '%'])
        || authority.ends_with(':')
        || raw.contains(['\\', '?', '#'])
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        || path.starts_with('/')
        || path.contains("//")
    {
        return Err(invalid_url());
    }
    for part in path.split('/') {
        let decoded = percent_encoding::percent_decode_str(part)
            .decode_utf8()
            .map_err(|_| invalid_url())?;
        if matches!(decoded.as_ref(), "." | "..")
            || decoded.contains(['/', '\\', '%', '?', '#'])
            || decoded.chars().any(char::is_control)
        {
            return Err(invalid_url());
        }
    }
    let url = Url::parse(raw).map_err(|_| invalid_url())?;
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port() == Some(0)
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid_url());
    }
    Ok(url)
}

pub(super) fn loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v| v.is_loopback() || v.is_unspecified())
        }
        Some(Host::Domain(domain)) => {
            let name = domain.trim_end_matches('.');
            name == "localhost" || name.ends_with(".localhost")
        }
        None => false,
    }
}

/// 账号和旧的 Cookie 只发往固定服务源。隔离测试由内核指定带端口的本机模拟服务。
pub(super) fn service(core: &Core) -> Result<Url> {
    let base = checked_base(&core.base_url)?;
    let local = matches!(base.host_str(), Some("127.0.0.1" | "[::1]")) && base.port().is_some();
    if base.path() != "/" || (!local && base.origin().ascii_serialization() != BASE_URL) {
        return Err(Error::bad("账户服务地址不是受信任的 PhuketAI 端点。"));
    }
    Ok(base)
}

pub(super) fn check_group_endpoint(core: &Core, raw: &str) -> Result<()> {
    let url = checked_base(raw)?;
    if (url.origin() != service(core)?.origin() && url.origin().ascii_serialization() != BASE_URL)
        || !matches!(
            url.path().trim_end_matches('/'),
            "" | "/v1" | "/v1beta" | "/antigravity" | "/antigravity/v1" | "/antigravity/v1beta"
        )
    {
        return Err(Error::bad("分组密钥只能用于 PhuketAI 官方推理端点。"));
    }
    Ok(())
}

pub(super) fn validate_route(method: &str, route: &str, params: &Value) -> Result<()> {
    if !matches!(method, "GET" | "POST" | "PUT" | "DELETE" | "PATCH")
        || route.len() > 512
        || !route.split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
        || (!params.is_null() && !params.is_object())
    {
        return Err(Error::bad("云端接口路径、请求方法或参数不正确。"));
    }
    if method == "GET"
        && let Some(map) = params.as_object()
    {
        for (key, value) in map {
            let lower = key.to_ascii_lowercase();
            if key.is_empty()
                || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || [
                    "token",
                    "password",
                    "secret",
                    "authorization",
                    "cookie",
                    "credential",
                ]
                .iter()
                .any(|s| lower.contains(s))
                || matches!(lower.as_str(), "api_key" | "apikey" | "key" | "code")
                || (!value.is_string() && !value.is_number() && !value.is_boolean())
            {
                return Err(Error::bad("查询参数格式无效，不能在网址中传递凭据。"));
            }
        }
    }
    Ok(())
}

pub(super) fn secret_header(value: &str) -> Result<HeaderValue> {
    let mut h = HeaderValue::from_str(value).map_err(|_| Error::bad("凭据含有无效字符。"))?;
    h.set_sensitive(true);
    Ok(h)
}

fn network_error(e: reqwest::Error) -> Error {
    if e.is_timeout() {
        return Error::new(
            502,
            "UPSTREAM_TIMEOUT",
            "连接上游服务超时，请检查网络或代理设置。",
        );
    }
    // 错误链可能含代理地址、查询参数等，只提取本地错误类别。
    let mut cause = std::error::Error::source(&e);
    while let Some(err) = cause {
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            use std::io::ErrorKind;
            match io.kind() {
                ErrorKind::ConnectionRefused => {
                    return Error::new(502, "UPSTREAM_REFUSED", "上游或本地代理拒绝连接。");
                }
                ErrorKind::TimedOut => {
                    return Error::new(502, "UPSTREAM_TIMEOUT", "上游连接超时，请检查代理设置。");
                }
                ErrorKind::ConnectionReset
                | ErrorKind::BrokenPipe
                | ErrorKind::ConnectionAborted => {
                    return Error::new(
                        502,
                        "UPSTREAM_RESET",
                        "上游连接被中断，请检查网络或代理设置。",
                    );
                }
                _ => {}
            }
        }
        let reason = err.to_string().to_ascii_lowercase();
        if reason.contains("dns") || reason.contains("lookup address") {
            return Error::new(
                502,
                "UPSTREAM_DNS",
                "无法解析服务域名，请检查 DNS 或代理设置。",
            );
        }
        if reason.contains("certificate") || reason.contains("tls") || reason.contains("证书") {
            return Error::new(
                502,
                "UPSTREAM_TLS",
                "TLS 证书校验失败，请检查系统时间和代理设置。",
            );
        }
        cause = err.source();
    }
    Error::new(
        502,
        "UPSTREAM_NETWORK",
        "网络连接失败，请检查网络或代理设置。",
    )
}

// 不回传上游原始错误、响应头或任意业务错误码，避免回显旧令牌、Cookie 和兑换码。
pub(super) fn response_error(status: u16, data: &Value, headers: &HeaderMap) -> Error {
    let e = if data["error"].is_object() {
        &data["error"]
    } else {
        data
    };
    let diagnostic = [
        "code",
        "reason",
        "message",
        "detail",
        "error_description",
        "error",
    ]
    .into_iter()
    .filter_map(|k| e[k].as_str())
    .collect::<Vec<_>>()
    .join(" ")
    .to_ascii_lowercase()
    .replace(['-', ' '], "_");
    let message = if diagnostic.contains("temp_token")
        && ["expir", "invalid", "过期", "失效"]
            .iter()
            .any(|k| diagnostic.contains(k))
    {
        "两步验证已超时，请返回重新输入邮箱和密码。"
    } else if diagnostic.contains("totp") {
        "动态验证码不正确或已过期，请重新输入。"
    } else if diagnostic.contains("account_locked") || diagnostic.contains("too_many") {
        "尝试次数过多或账号暂时受限，请稍后再试。"
    } else if diagnostic.contains("email_not_verified") {
        "该账号邮箱尚未验证，请先在网页端完成验证。"
    } else if diagnostic.contains("invalid_credentials")
        || diagnostic.contains("invalid_email_or_password")
    {
        "邮箱或密码不正确。"
    } else if diagnostic.contains("account_disabled") || diagnostic.contains("user_is_disabled") {
        "该账号已被停用，请联系管理员。"
    } else if diagnostic.contains("captcha_required") || diagnostic.contains("turnstile_failed") {
        "站点要求人机验证，请在系统浏览器中登录官网，再使用 Token 登录。"
    } else if status == 423 || diagnostic.contains("user_agreement_required") {
        "请先确认平台服务协议后再试。"
    } else if status == 429 {
        "请求过于频繁，请稍后再试。"
    } else if status == 401 {
        "登录凭据无效或会话已过期，请重新登录。"
    } else if matches!(status, 403 | 503) && diagnostic.is_empty() {
        let server = headers
            .get(header::SERVER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let edge = match server
            .split('/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "cloudflare" => "，Cloudflare",
            "nginx" => "，nginx",
            _ => "",
        };
        return status_error(
            status,
            format!(
                "站点或代理未返回登录结果（HTTP {status}{edge}），请在系统浏览器中登录官网，再使用 Token 登录。"
            ),
        );
    } else if (300..400).contains(&status) {
        "已拒绝上游重定向，以免将凭据转交给其他地址。"
    } else {
        return status_error(
            status,
            format!("上游请求失败（HTTP {status}），请检查权限、请求参数及服务状态。"),
        );
    };
    status_error(status, message)
}

fn status_error(status: u16, message: impl Into<String>) -> Error {
    let status = match status {
        400 | 401 | 403 | 404 | 405 | 409 | 422 | 423 | 429 => status,
        _ => 502,
    };
    Error::new(status, "UPSTREAM_ERROR", message)
}

pub(super) async fn send(core: &Core, request: RequestBuilder) -> Result<Response> {
    tokio::select! {
        _ = core.shutdown.cancelled() => Err(Error::conflict("程序正在关闭，已取消请求。")),
        r = request.send() => r.map_err(network_error),
    }
}

pub(super) async fn read(mut response: Response) -> Result<Value> {
    if response.status() == 204 {
        return Ok(Value::Null);
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_JSON as u64)
    {
        return Err(malformed());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if chunk.len() > MAX_JSON - bytes.len() {
            return Err(malformed());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        Error::new(
            502,
            "INVALID_UPSTREAM_JSON",
            "上游服务未返回有效的 JSON 数据。",
        )
    })
}

pub(super) async fn response_json(
    core: &Core,
    request: RequestBuilder,
) -> Result<(Value, HeaderMap)> {
    let response = send(core, request.timeout(Duration::from_secs(25))).await?;
    let status = response.status();
    let headers = response.headers().clone();
    let result = tokio::select! {
        _ = core.shutdown.cancelled() => return Err(Error::conflict("程序正在关闭，已取消请求。")),
        value = read(response) => value,
    };
    if !status.is_success() {
        return Err(response_error(
            status.as_u16(),
            &result.unwrap_or_default(),
            &headers,
        ));
    }
    Ok((result?, headers))
}

pub(super) fn unwrap_data(mut data: Value) -> Value {
    if data.get("data").is_some() {
        data["data"].take()
    } else {
        data
    }
}

pub(super) async fn call(
    core: &Core,
    token: Option<&str>,
    method: &str,
    route: &str,
    params: &Value,
) -> Result<(Value, HeaderMap)> {
    validate_route(method, route, params)?;
    let auth = matches!(route, "auth/login" | "auth/login/2fa" | "auth/refresh");
    let payment = route.starts_with("payment/") || matches!(route, "redeem" | "redeem/history");
    let timezone = !auth
        && !matches!(
            route,
            "auth/me" | "user/agreement" | "user/agreement/accept"
        )
        && (!payment || method == "GET");
    let mut url = service(core)?;
    url.set_path(&format!("/api/v1/{route}"));
    if method == "GET"
        && let Some(map) = params.as_object()
    {
        for (field, value) in map {
            if field != "timezone" {
                let value = value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string());
                url.query_pairs_mut().append_pair(field, &value);
            }
        }
    }
    if timezone {
        url.query_pairs_mut()
            .append_pair("timezone", "Asia/Shanghai");
    }
    let verb = Method::from_bytes(method.as_bytes()).map_err(|_| Error::bad("请求方法不正确。"))?;
    let mut request = core
        .http(url.as_str())
        .await
        .request(verb, url)
        .header(header::USER_AGENT, agent());
    if auth {
        request = request
            .header(header::ACCEPT, "application/json")
            .header(header::ACCEPT_LANGUAGE, "zh-CN");
    } else if let Some(access) = token {
        if access.is_empty() || access.to_ascii_lowercase().starts_with("sk-") {
            return Err(Error::new(
                401,
                "USER_SESSION_REQUIRED",
                "请使用账号登录凭据，不能使用 API 密钥。",
            ));
        }
        request = request.header("x-user-ui-request", "1");
        request = if let Some(cookie) = access.strip_prefix("cookie:") {
            request.header(header::COOKIE, secret_header(cookie)?)
        } else {
            request.header(
                header::AUTHORIZATION,
                secret_header(&format!("Bearer {access}"))?,
            )
        };
    }
    if method != "GET" && !params.is_null() {
        request = request.json(params);
    }
    let (data, headers) = response_json(core, request).await?;
    if auth
        && data.get("code").is_some()
        && data["code"] != 0
        && data["code"] != "0"
        && !(route == "auth/login" && data["data"]["requires_2fa"] == true)
    {
        return Err(response_error(
            if route == "auth/refresh" { 502 } else { 401 },
            &data,
            &headers,
        ));
    }
    if payment && (data["code"] != 0 || data.get("data").is_none()) {
        return Err(Error::upstream(
            "支付或兑换请求未成功，请核对订单状态或兑换信息。",
        ));
    }
    Ok((data, headers))
}
