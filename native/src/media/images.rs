use crate::{Core, Error, Result};
use axum::{
    Json,
    body::to_bytes,
    extract::Request,
    http::header,
    response::{IntoResponse, Response},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use url::Url;

use super::transport::*;

const MAX_IMAGE: usize = 32 * MIB;
const MAX_RESULT: usize = 64 * MIB;
const MAX_REQUEST: usize = 64 * MIB;

fn image_error(message: impl Into<String>) -> Error {
    Error::new(502, "IMAGE_UPSTREAM_ERROR", message)
}

fn denied() -> Error {
    Error::new(
        502,
        "IMAGE_ASSET_DENIED",
        "生图服务返回了不允许下载的图片地址。",
    )
}

fn inline_image(item: &Value, index: usize) -> Option<Part> {
    let url = item["image_url"].as_str();
    let raw = url.or_else(|| item["b64_json"].as_str())?;
    let (mime, payload) = if let Some((info, data)) = raw.split_once(',') {
        let info = info.to_ascii_lowercase();
        let kind = info.strip_prefix("data:image/")?.strip_suffix(";base64")?;
        if kind.is_empty()
            || kind.len() > 64
            || !kind
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".+-_".contains(&c))
        {
            return None;
        }
        (format!("image/{kind}"), data)
    } else if url.is_none() {
        ("image/png".to_string(), raw)
    } else {
        return None;
    };
    let ext = if mime == "image/jpeg" {
        "jpg"
    } else {
        mime[6..].split('+').next()?
    };
    let payload: Vec<u8> = payload
        .bytes()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let image = STANDARD
        .decode(&payload)
        .or_else(|_| STANDARD_NO_PAD.decode(&payload))
        .ok()?;
    if image.is_empty() || image.len() > MAX_IMAGE {
        return None;
    }
    Part::bytes(image)
        .file_name(format!("image-{index}.{ext}"))
        .mime_str(&mime)
        .ok()
}

fn edit_form(body: &Value) -> Option<Form> {
    let items = body["images"].as_array()?;
    // 有无法转成表单的引用或蒙版时原样返回上游错误，不能丢图重发。
    if items.is_empty() || !body["mask"].is_null() || !body["image"].is_null() {
        return None;
    }
    let field = if items.len() == 1 { "image" } else { "image[]" };
    let mut form = Form::new();
    for (index, item) in items.iter().enumerate() {
        form = form.part(field, inline_image(item, index)?);
    }
    for k in [
        "model",
        "prompt",
        "size",
        "quality",
        "background",
        "output_format",
        "n",
        "input_fidelity",
    ] {
        match &body[k] {
            Value::Number(n) => form = form.text(k, n.to_string()),
            Value::String(s) => form = form.text(k, s.clone()),
            _ => {}
        }
    }
    Some(form)
}

pub(super) fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !matches!(
            v4.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 168, ..]
                | [192, 88, 99, _]
                | [198, 18..=19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        IpAddr::V6(v6) => {
            let [first, second, ..] = v6.segments();
            (0x2000..=0x3fff).contains(&first)
                && first != 0x2002
                && !(first == 0x2001 && (second < 0x200 || second == 0xdb8))
                && !(first == 0x3fff && second <= 0xfff)
        }
    }
}

fn valid_asset(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.port() != Some(0)
        && url.username().is_empty()
        && url.password().is_none()
}

/// 同源下载沿用用户选路。跨域下载必须实际拨到已核验的公网地址，不能只检查一次 DNS 后再解析。
async fn asset_client(core: &Core, url: &Url, provider: &Url) -> Result<reqwest::Client> {
    if url.origin() == provider.origin() {
        return Ok(core.http(url.as_str()).await);
    }
    let name = url.host_str().ok_or_else(denied)?.trim_matches(['[', ']']);
    let host = name.trim_end_matches('.');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return if public_ip(ip) {
            Ok(core.http(url.as_str()).await)
        } else {
            Err(denied())
        };
    }
    if !host.contains('.')
        || [
            ".localhost",
            ".local",
            ".lan",
            ".internal",
            ".home",
            ".home.arpa",
            ".localdomain",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
    {
        return Err(denied());
    }
    // 无法让远端代理绑定指定 IP 时拒绝这一次跨域下载，不擅自绕过强制代理。
    if core.db.get("networkRouting")?["mode"] == "proxy"
        || [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
    {
        return Err(Error::new(
            502,
            "IMAGE_ASSET_DENIED",
            "当前代理无法校验跨域图片的实际连接地址，请让生图服务返回内联图片。",
        ));
    }
    let port = url.port_or_known_default().ok_or_else(denied)?;
    let mut addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| denied())?
        .collect();
    if addrs.is_empty() || !addrs.iter().all(|addr| public_ip(addr.ip())) {
        return Err(denied());
    }
    addrs.sort_by_key(SocketAddr::is_ipv6);
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .resolve_to_addrs(name, &addrs)
        .build()
        .map_err(network_error)
}

async fn download(core: &Core, provider: &Url, source: &str, limit: usize) -> Result<Vec<u8>> {
    let mut url = Url::parse(source).map_err(|_| denied())?;
    if !valid_asset(&url) {
        return Err(denied());
    }
    let client = asset_client(core, &url, provider).await?;
    for hops in 0..=5 {
        // 下载链接不继承图片请求的 Authorization、Cookie 或任何本地客户端标识。
        let response = client
            .get(url.clone())
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            let next = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| url.join(v).ok())
                .ok_or_else(denied)?;
            if hops == 5 || !valid_asset(&next) || url.origin() != next.origin() {
                return Err(denied());
            }
            url = next;
            continue;
        }
        if !status.is_success() {
            return Err(image_error(format!(
                "图片下载失败（HTTP {}）。",
                status.as_u16()
            )));
        }
        return read_limited(response, limit.min(MAX_IMAGE), false).await;
    }
    Err(denied())
}

async fn normalize(core: &Core, upstream: reqwest::Response, provider: &Url) -> Result<Value> {
    let bytes = read_limited(upstream, MAX_RESULT, false).await?;
    let mut result: Value = serde_json::from_slice(&bytes)
        .map_err(|_| image_error("生图服务未返回有效的图片数据。"))?;
    drop(bytes);
    if !result["data"].is_array() {
        return Err(image_error("生图服务未返回有效的图片数据。"));
    }
    result["created"] = json!(
        result["created"]
            .as_f64()
            .map(|n| n as i64)
            .unwrap_or_else(|| chrono::Utc::now().timestamp())
    );
    let mut remaining = MAX_RESULT;
    for item in result["data"].as_array_mut().unwrap() {
        if !item.is_object() {
            return Err(image_error("生图服务返回了无效的图片条目。"));
        }
        if string(item, "b64_json").is_empty() {
            let url = item["url"]
                .as_str()
                .ok_or_else(|| image_error("生图服务未返回可用的图片内容。"))?;
            let bytes = download(core, provider, url, (remaining / 4) * 3).await?;
            if bytes.is_empty() {
                return Err(image_error("下载的图片为空。"));
            }
            item["b64_json"] = Value::String(STANDARD.encode(bytes));
        }
        remaining = remaining
            .checked_sub(string(item, "b64_json").len())
            .ok_or_else(|| image_error("图片响应过大。"))?;
        item.as_object_mut().unwrap().remove("url");
    }
    Ok(result)
}

pub(super) async fn send(
    core: &Core,
    settings: &Value,
    req: Request,
    audit: &mut Audit,
) -> Result<Response> {
    let image = core.db.get("imagePrompt")?;
    let key = string(&image, "apiKey");
    let group = string(&image, "groupName");
    let group = if group.is_empty() {
        "生图-image"
    } else {
        group
    };
    audit.data["providerName"] = json!(safe(&format!("{group} · 生图"), &[key]));
    if key.trim().is_empty() {
        return Err(Error::new(
            503,
            "IMAGE_PROVIDER_MISSING",
            "尚未配置生图分组专用 API 密钥，请在「扩展与设置 → 生图适配」完成配置。",
        ));
    }
    let (head, data) = req.into_parts();
    let path = head.uri.path().trim_end_matches('/');
    let url = endpoint(&image, settings, path)?;
    check_length(&head.headers, MAX_REQUEST)?;
    let kind = content_type(&head.headers);
    let native = ["x-codex-image-turn-id", "x-openai-actor-authorization"]
        .iter()
        .any(|&name| head.headers.get(name).is_some_and(|v| !v.is_empty()));
    let client = core.http(url.as_str()).await;
    let post = || {
        client
            .post(url.clone())
            .bearer_auth(key)
            .header(header::ACCEPT, "application/json")
            .timeout(timeout(settings))
    };
    let raw = to_bytes(data, MAX_REQUEST).await.map_err(|_| too_large())?;
    let upstream = if is_multipart(kind) {
        if raw.is_empty() {
            return Err(Error::bad("生图表单不能为空。"));
        }
        post()
            .header(header::CONTENT_TYPE, kind)
            .body(raw)
            .send()
            .await
            .map_err(network_error)?
    } else {
        let invalid = || Error::bad("请使用 JSON 对象或 multipart/form-data 提交生图请求。");
        if !kind
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("application/json")
        {
            return Err(invalid());
        }
        let mut body: Value = serde_json::from_slice(&raw).map_err(|_| invalid())?;
        drop(raw);
        if !body.is_object() {
            return Err(invalid());
        }
        let requested = string(&body, "model").trim();
        let configured = string(&image, "defaultModel").trim();
        let effective = if native || requested.is_empty() || requested == "imagegen_premium" {
            if !configured.is_empty() {
                configured
            } else if !requested.is_empty() {
                requested
            } else {
                "gpt-image-2"
            }
        } else {
            requested
        };
        audit.data["model"] = json!(model_label(
            if requested.is_empty() {
                effective
            } else {
                requested
            },
            &[key]
        ));
        audit.data["effectiveModel"] = json!(model_label(effective, &[key]));
        body["model"] = json!(effective);
        let initial = post().json(&body).send().await.map_err(network_error)?;
        if path == "/v1/images/edits"
            && matches!(initial.status().as_u16(), 400 | 415 | 422)
            && let Some(form) = edit_form(&body)
        {
            drop(initial);
            drop(body);
            post().multipart(form).send().await.map_err(network_error)?
        } else {
            initial
        }
    };
    let status = upstream.status();
    reject_redirect(status)?;
    if !status.is_success() {
        return error_response(upstream, &[key]).await;
    }
    let data = normalize(core, upstream, &url).await?;
    Ok((status, Json(data)).into_response())
}
