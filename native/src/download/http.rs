//! HTTP 元数据探测与逐跳重定向。所有请求在同一出口执行，跨源后仅保留公开的协商头和字节范围。
use super::{args::Options, files::filename};
use crate::{Error, Result, redact};
use percent_encoding::percent_decode_str;
use reqwest::{
    Client, Method, Response,
    header::{self, HeaderMap, HeaderValue},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::time::timeout;
use url::Url;

pub(super) fn url(raw: &str) -> Result<Url> {
    let invalid = || Error::bad("只接受不含登录信息的有效 HTTP 或 HTTPS 网址。");
    if raw.len() > 16384
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid());
    }
    let (_, rest) = raw.split_once("://").ok_or_else(invalid)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(invalid());
    }
    let mut parsed = Url::parse(raw).map_err(|_| invalid())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port() == Some(0)
    {
        return Err(invalid());
    }
    parsed.set_fragment(None);
    Ok(parsed)
}

fn bad_range() -> Error {
    Error::upstream("服务器返回的文件范围或长度无效。")
}

fn decimal(value: &str) -> Result<u64> {
    if value.is_empty() || value.len() > 19 || !value.bytes().all(|n| n.is_ascii_digit()) {
        return Err(bad_range());
    }
    value
        .parse::<u64>()
        .ok()
        .filter(|&n| n <= i64::MAX as u64)
        .ok_or_else(bad_range)
}

fn get(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

pub(super) fn length(headers: &HeaderMap) -> Result<Option<u64>> {
    headers
        .get(header::CONTENT_LENGTH)
        .map(|v| decimal(v.to_str().map_err(|_| bad_range())?))
        .transpose()
}

pub(super) fn range(headers: &HeaderMap) -> Result<(u64, u64, u64)> {
    let raw = get(headers, header::CONTENT_RANGE).ok_or_else(bad_range)?;
    let (unit, body) = raw.split_once(' ').ok_or_else(bad_range)?;
    let (bounds, total) = body.split_once('/').ok_or_else(bad_range)?;
    let (a, b) = bounds.split_once('-').ok_or_else(bad_range)?;
    let (a, b, total) = (decimal(a)?, decimal(b)?, decimal(total)?);
    if !unit.eq_ignore_ascii_case("bytes")
        || a > b
        || b >= total
        || length(headers)?.is_some_and(|n| n != b - a + 1)
    {
        return Err(bad_range());
    }
    Ok((a, b, total))
}

fn disposition(raw: &str) -> Option<String> {
    if raw.len() > 8192 {
        return None;
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut ordinary = None;
    for part in raw
        .split(|c| {
            if escaped {
                escaped = false;
                return false;
            }
            if c == '\\' && quoted {
                escaped = true;
            }
            if c == '"' {
                quoted = !quoted;
            }
            c == ';' && !quoted
        })
        .skip(1)
    {
        let Some((key, v)) = part.split_once('=') else {
            continue;
        };
        let value = v.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        if key.trim().eq_ignore_ascii_case("filename*") {
            let mut fields = value.splitn(3, '\'');
            let codec = fields.next().unwrap_or_default();
            let _ = fields.next();
            if let Some(encoded) = fields.next().filter(|v| !v.is_empty()) {
                let decoded = percent_decode_str(encoded);
                if codec.eq_ignore_ascii_case("iso-8859-1") {
                    return Some(decoded.map(char::from).collect());
                }
                if let Ok(v) = decoded.decode_utf8() {
                    return Some(v.into_owned());
                }
            }
        } else if key.trim().eq_ignore_ascii_case("filename")
            && ordinary.is_none()
            && !value.is_empty()
        {
            ordinary = Some(value.to_owned());
        }
    }
    ordinary
}

fn filename_for(headers: &HeaderMap, url: &Url) -> String {
    let name = get(headers, header::CONTENT_DISPOSITION)
        .and_then(disposition)
        .unwrap_or_else(|| {
            percent_decode_str(url.path().rsplit('/').next().unwrap_or_default())
                .decode_utf8_lossy()
                .into_owned()
        });
    filename(&name)
}

#[derive(Clone)]
pub(super) struct Info {
    pub url: Url,
    pub final_url: Url,
    pub total: Option<u64>,
    pub ranges: bool,
    pub filename: String,
    etag: Option<String>,
    modified: Option<String>,
    content_type: Option<String>,
    identity: Value,
}

impl Info {
    pub fn validator(&self) -> Option<&str> {
        if let Some(tag) = self.etag.as_deref()
            && tag.len() >= 2
            && tag.starts_with('"')
            && tag.ends_with('"')
            && tag[1..tag.len() - 1]
                .bytes()
                .all(|b| b == 0x21 || (0x23..=0x7e).contains(&b) || b >= 0x80)
        {
            return Some(tag);
        }
        self.modified
            .as_deref()
            .filter(|v| httpdate::parse_http_date(v).is_ok())
    }

    pub fn identity(&self) -> &Value {
        &self.identity
    }

    pub fn summary(&self, route: &Value) -> Value {
        let mut result = self.identity.clone();
        if let Some(map) = result.as_object_mut() {
            map.remove("sourceHash");
        }
        result["ok"] = json!(true);
        result["route"] = route.clone();
        result["acceptRanges"] = json!(self.ranges);
        result["contentType"] = json!(self.content_type);
        result["filename"] = json!(self.filename);
        result
    }

    pub fn same(&self, headers: &HeaderMap, final_url: &Url) -> Result<()> {
        if final_url != &self.final_url
            || [
                (&self.etag, header::ETAG),
                (&self.modified, header::LAST_MODIFIED),
            ]
            .into_iter()
            .any(|(old, name)| {
                old.as_deref()
                    .zip(get(headers, name))
                    .is_some_and(|(a, b)| a != b)
            })
        {
            return Err(Error::upstream(
                "下载过程中远端文件发生变化，请重新探测后重试。",
            ));
        }
        if headers
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
        {
            return Err(Error::upstream("服务器未返回原始文件字节，不能安全续传。"));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Http {
    pub client: Client,
    pub headers: HeaderMap,
    pub route: Value,
    pub timeout: Duration,
}

impl Http {
    pub async fn new(opts: &Options) -> Result<Self> {
        let task = &opts.task;
        let (client, route) = if task.mode == "physical-nic" {
            let selected = crate::network::physical_route(&task.interface, &task.dns).await?;
            let index = selected["index"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| task.interface.clone());
            let client = crate::network::physical_client(&index, &task.dns).await?;
            (client, selected)
        } else {
            let client = super::system_client(&task.dns, task.timeout)?;
            let route = json!({"index":null,"name":"System","description":"系统路由（不用应用代理，未绑定物理网卡）",
                "ipv4":null,"ipv6":null,"gateway":null,"dnsServers":task.dns,"metric":null,"systemRoute":true});
            (client, route)
        };
        Ok(Self {
            client,
            headers: opts.headers.clone(),
            route,
            timeout: task.timeout,
        })
    }

    pub async fn open(
        &self,
        initial: &Url,
        method: Method,
        range: Option<&str>,
        validator: Option<&str>,
    ) -> Result<(Response, Url)> {
        let mut current = initial.clone();
        let mut headers = self.headers.clone();
        if let Some(range) = range {
            headers.insert(
                header::RANGE,
                HeaderValue::from_str(range).map_err(|_| bad_range())?,
            );
            if let Some(validator) = validator {
                headers.insert(
                    header::IF_RANGE,
                    HeaderValue::from_str(validator).map_err(|_| bad_range())?,
                );
            }
        }
        for hop in 0..=10 {
            let request = self
                .client
                .request(method.clone(), current.clone())
                .headers(headers.clone());
            let response = timeout(self.timeout, request.send())
                .await
                .map_err(|_| Error::new(504, "DOWNLOAD_NETWORK", "等待下载服务器响应超时。"))?
                .map_err(|_| {
                    Error::new(502, "DOWNLOAD_NETWORK", "无法连接下载服务器或读取响应。")
                })?;
            if response.url() != &current {
                return Err(Error::upstream("下载连接发生了未验证的自动跳转。"));
            }
            if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                return Ok((response, current));
            }
            if hop == 10 {
                return Err(Error::upstream("下载地址跳转超过十次。"));
            }
            let location = get(response.headers(), header::LOCATION)
                .filter(|v| {
                    !v.is_empty() && !v.contains('\\') && !v.chars().any(char::is_whitespace)
                })
                .ok_or_else(|| Error::upstream("服务器未返回有效的跳转地址。"))?;
            let next = current
                .join(location)
                .map_err(|_| Error::upstream("服务器返回的跳转地址无效。"))?;
            let next = url(next.as_str())?;
            if current.origin() != next.origin() {
                let mut safe = HeaderMap::new();
                for name in [
                    header::USER_AGENT,
                    header::ACCEPT,
                    header::ACCEPT_LANGUAGE,
                    header::RANGE,
                    header::IF_RANGE,
                    header::ACCEPT_ENCODING,
                ] {
                    if let Some(value) = headers.get(&name) {
                        safe.insert(name, value.clone());
                    }
                }
                headers = safe;
            }
            current = next;
        }
        Err(Error::upstream("下载地址跳转过多。"))
    }

    fn clean(&self, value: &str) -> String {
        let mut text = value.to_owned();
        for (name, v) in &self.headers {
            if matches!(
                name.as_str(),
                "user-agent" | "accept" | "accept-encoding" | "accept-language"
            ) {
                continue;
            }
            if let Ok(raw) = v.to_str()
                && !raw.is_empty()
            {
                text = text.replace(raw, "[已隐藏]");
                if let Some((_, secret)) = raw.split_once(' ')
                    && !secret.is_empty()
                {
                    text = text.replace(secret, "[已隐藏]");
                }
            }
        }
        redact(&text)
    }

    pub fn info(
        &self,
        initial: &Url,
        final_url: Url,
        headers: &HeaderMap,
        total: Option<u64>,
        ranges: bool,
    ) -> Info {
        let etag = get(headers, header::ETAG).map(str::to_owned);
        let modified = get(headers, header::LAST_MODIFIED).map(str::to_owned);
        let content_type =
            get(headers, header::CONTENT_TYPE).map(|v| self.clean(v).chars().take(4096).collect());
        let public_url = |url: &Url| {
            let mut visible = url.clone();
            visible.set_query(None);
            self.clean(visible.as_str())
        };
        let mut identity = json!({"url":public_url(initial),"finalUrl":public_url(&final_url),"totalSize":total,
            "etag":etag.as_deref().map(|s|self.clean(s)),"lastModified":modified.as_deref().map(|s|self.clean(s))});
        // 不把签名查询串或认证头写进断点。保留不可逆的来源校验，避免将不同签名地址的片段拼接。
        if identity["url"] != initial.as_str()
            || identity["finalUrl"] != final_url.as_str()
            || identity["etag"].as_str() != etag.as_deref()
            || identity["lastModified"].as_str() != modified.as_deref()
        {
            let digest = Sha256::new()
                .chain_update(initial.as_str())
                .chain_update([0])
                .chain_update(final_url.as_str())
                .chain_update([0])
                .chain_update(etag.as_deref().unwrap_or_default())
                .chain_update([0])
                .chain_update(modified.as_deref().unwrap_or_default())
                .finalize();
            identity["sourceHash"] = json!(hex::encode(digest));
        }
        Info {
            url: initial.clone(),
            final_url: final_url.clone(),
            total,
            ranges,
            etag,
            modified,
            content_type,
            filename: filename(&self.clean(&filename_for(headers, &final_url))),
            identity,
        }
    }

    pub async fn probe(&self, initial: &Url) -> Result<Info> {
        for method in [Method::HEAD, Method::GET] {
            let partial = method == Method::GET;
            let (response, final_url) = self
                .open(initial, method, partial.then_some("bytes=0-0"), None)
                .await?;
            let headers = response.headers();
            let mut ranges = get(headers, header::ACCEPT_RANGES)
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("bytes"));
            let total = match response.status().as_u16() {
                405 | 501 if !partial => continue,
                206 => {
                    let (a, b, n) = range(headers)?;
                    if partial && (a != 0 || b != 0) {
                        return Err(bad_range());
                    }
                    ranges = true;
                    Some(n)
                }
                416 if get(headers, header::CONTENT_RANGE) == Some("bytes */0") => Some(0),
                200 => length(headers)?,
                status => return Err(status_error(status)),
            };
            return Ok(self.info(initial, final_url, headers, total, ranges));
        }
        Err(Error::upstream("无法获取文件元数据。"))
    }
}

pub(super) fn status_error(status: u16) -> Error {
    Error::new(
        if (400..600).contains(&status) {
            status
        } else {
            502
        },
        "DOWNLOAD_HTTP",
        format!("下载服务器返回 HTTP {status}。"),
    )
}
