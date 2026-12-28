use axum::{
    body::Body,
    extract::Request,
    http::{Method, header},
};
use bytes::{Bytes, BytesMut};
use futures_util::StreamExt;
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;
use tempfile::NamedTempFile;
use tokio::{fs::File, io::AsyncWriteExt};
use tokio_util::io::ReaderStream;

use super::transport::*;
use crate::{Core, Error, Result};

static ONLY_ASTRA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s_-])only[-_\s]?astra(?:$|[\s_-])|仅\s*astra").unwrap()
});
static ULTRA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)ultra[-_\s]?fast").unwrap());
static ASTRA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:^|[-_/:])astra(?:[-_]|$)").unwrap());

pub(super) fn is_astra(model: &str) -> bool {
    ASTRA.is_match(model.trim())
}

pub(super) fn only_astra(p: &Value) -> bool {
    p["phuketGroupId"] == 155
        || p["id"] == 155
        || ONLY_ASTRA.is_match(&format!(
            "{} {}",
            string(p, "name"),
            string(p, "phuketGroupName")
        ))
}

fn ultra(p: &Value) -> bool {
    [153, 154]
        .iter()
        .any(|&id| p["phuketGroupId"] == id || p["id"] == id)
        || ULTRA.is_match(&format!(
            "{} {}",
            string(p, "name"),
            string(p, "phuketGroupName")
        ))
}

fn normal_app(p: &Value) -> bool {
    matches!(string(p, "appType"), "codex" | "gpt-native")
}

fn responses(p: &Value) -> bool {
    p["protocol"] == "openai-responses"
}

pub(super) fn providers<'a>(
    all: &'a [Value],
    global: &Value,
    failover: bool,
    dsh: bool,
    model: &str,
) -> Vec<&'a Value> {
    let current = |app: &str| {
        all.iter()
            .find(|p| p["appType"] == app && p["isCurrent"] == true)
    };
    if dsh {
        let Some(primary) = current("deepseek-harness").filter(|p| responses(p)) else {
            return vec![];
        };
        let mut list = vec![primary];
        if failover {
            // 深度求索客户端仅允许相同协议，优先本客户端的备用供应商。
            for local in [true, false] {
                list.extend(all.iter().filter(|p| {
                    responses(p)
                        && p["id"] != primary["id"]
                        && p["inFailoverQueue"] == true
                        && (p["appType"] == "deepseek-harness") == local
                }));
            }
        }
        return list;
    }

    let codex = current("codex");
    let primary = codex.or_else(|| current("gpt-native"));
    let fast = codex
        .map(|p| &p["codexFastConfig"])
        .filter(|cfg| cfg.is_object())
        .unwrap_or(global);
    let dedicated = if fast["routeAstraToOnlyAstra"] == true && is_astra(model) {
        all.iter()
            .find(|p| {
                responses(p)
                    && fast["astraOnlyProviderId"].is_string()
                    && p["id"] == fast["astraOnlyProviderId"]
            })
            .or_else(|| codex.filter(|p| responses(p) && only_astra(p)))
            .or_else(|| {
                all.iter()
                    .find(|p| normal_app(p) && responses(p) && only_astra(p))
            })
    } else {
        None
    };
    let normal: Vec<_> = all
        .iter()
        .filter(|p| {
            responses(p)
                && normal_app(p)
                && (primary.is_some_and(|c| c["id"] == p["id"])
                    || (p["id"] != fast["ultraFastProviderId"]
                        && p["id"] != fast["astraOnlyProviderId"]
                        && !ultra(p)
                        && !only_astra(p)))
        })
        .collect();
    let native = normal.iter().copied().filter(|p| {
        !model.is_empty()
            && p["appType"] == "gpt-native"
            && (p["model"] == model
                || p["availableModels"]
                    .as_array()
                    .is_some_and(|ms| ms.iter().any(|m| m == model)))
    });
    let first = native
        .clone()
        .find(|p| p["isCurrent"] == true)
        .or_else(|| native.into_iter().next())
        .or_else(|| {
            normal
                .iter()
                .copied()
                .find(|p| p["appType"] == "codex" && p["isCurrent"] == true)
        })
        .or_else(|| normal.iter().copied().find(|p| p["isCurrent"] == true));
    let mut list = Vec::new();
    if let Some(p) = dedicated {
        list.push(p);
    }
    if let Some(p) = first
        && (list.is_empty() || (failover && list[0]["id"] != p["id"]))
    {
        list.push(p);
    }
    if failover {
        for p in normal {
            if p["inFailoverQueue"] == true && !list.iter().any(|item| item["id"] == p["id"]) {
                list.push(p);
            }
        }
    }
    list
}

pub(super) fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id != "."
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

struct Route {
    dsh: bool,
    path: String,
    action: &'static str,
}

fn route(method: &Method, raw: &str) -> Result<Route> {
    let raw = raw.trim_end_matches('/');
    let dsh = raw.starts_with("/deepseek-harness/");
    let path = if dsh {
        &raw["/deepseek-harness".len()..]
    } else {
        raw
    };
    let missing = || Error::missing("不支持的媒体接口或请求方法。");
    let read = method == Method::GET || method == Method::HEAD;
    if path == "/v1/files" {
        let action = if method == Method::POST {
            "upload"
        } else if read {
            "list"
        } else {
            return Err(missing());
        };
        return Ok(Route {
            dsh,
            path: path.to_owned(),
            action,
        });
    }
    let rest = path.strip_prefix("/v1/files/").ok_or_else(missing)?;
    let content = rest.ends_with("/content");
    let raw_id = rest.strip_suffix("/content").unwrap_or(rest);
    let id = percent_decode_str(raw_id)
        .decode_utf8()
        .map_err(|_| Error::bad("文件编号无效。"))?;
    if !valid_id(&id) {
        return Err(Error::bad("文件编号无效。"));
    }
    let action = if read {
        if content { "content" } else { "get" }
    } else if method == Method::DELETE && !content {
        "delete"
    } else {
        return Err(missing());
    };
    let path = format!("/v1/files/{id}{}", if content { "/content" } else { "" });
    Ok(Route { dsh, path, action })
}

/// 小文件零复制重用；大请求通过受限临时文件重放，避免为每个备用供应商分配 512 MiB。
enum Upload {
    Memory(Bytes),
    Disk(NamedTempFile, usize),
}

impl Upload {
    async fn read(body: Body) -> Result<Self> {
        let mut stream = body.into_data_stream();
        let mut memory = BytesMut::new();
        let mut disk: Option<(NamedTempFile, File)> = None;
        let mut total = 0;
        while let Some(next) = stream.next().await {
            let chunk = next.map_err(|_| Error::bad("无法完整读取文件上传请求。"))?;
            if chunk.len() > MAX_FILE - total {
                return Err(too_large());
            }
            total += chunk.len();
            if total > MIB && disk.is_none() {
                let temp = NamedTempFile::new_in(scratch_root())?;
                let mut file = File::from_std(temp.reopen()?);
                file.write_all(&memory).await?;
                memory = BytesMut::new();
                disk = Some((temp, file));
            }
            if let Some((_, file)) = disk.as_mut() {
                file.write_all(&chunk).await?;
            } else {
                memory.extend_from_slice(&chunk);
            }
        }
        if total == 0 {
            return Err(Error::bad("上传内容不能为空。"));
        }
        if let Some((temp, mut file)) = disk {
            file.flush().await?;
            return Ok(Self::Disk(temp, total));
        }
        Ok(Self::Memory(memory.freeze()))
    }

    fn request(&self, builder: reqwest::RequestBuilder) -> Result<reqwest::RequestBuilder> {
        Ok(match self {
            Self::Memory(bytes) => builder.body(bytes.clone()),
            Self::Disk(temp, len) => {
                let reader = ReaderStream::with_capacity(File::from_std(temp.reopen()?), 64 * 1024);
                builder
                    .header(header::CONTENT_LENGTH, *len)
                    .body(reqwest::Body::wrap_stream(reader))
            }
        })
    }
}

pub(super) async fn send(
    core: &Core,
    settings: &Value,
    req: Request,
    audit: &mut Audit,
) -> Result<Delivery> {
    let (head, body) = req.into_parts();
    let route = route(&head.method, head.uri.path())?;
    let mut query_model = None;
    let mut ambiguous = false;
    let search = {
        let mut search = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in url::form_urlencoded::parse(head.uri.query().unwrap_or_default().as_bytes()) {
            if k.eq_ignore_ascii_case("model") {
                if query_model
                    .as_deref()
                    .is_some_and(|first| first != v.trim())
                {
                    ambiguous = true;
                }
                query_model.get_or_insert_with(|| v.trim().to_owned());
            } else if !sensitive_name(&k) {
                search.append_pair(&k, &v);
            }
        }
        search.finish()
    };
    let mut headers = head.headers.get_all("x-phuket-model").iter();
    let header_model = headers
        .next()
        .map(|h| h.to_str().map(str::trim))
        .transpose()
        .map_err(|_| Error::bad("文件请求的模型名称无效。"))?
        .filter(|h| !h.is_empty());
    let hint = header_model.or(query_model.as_deref()).unwrap_or_default();
    let all = core.db.snapshot()?;
    // 别名只在本地解析。上传前就核对归属，避免无效线路先接收大文件或切到其他账号。
    let pinned = crate::aggregation::file_target(core, &all, route.dsh, hint)?;
    if headers.next().is_some()
        || ambiguous
        || ((pinned.is_some()
            || query_model
                .as_deref()
                .is_some_and(crate::aggregation::is_alias))
            && header_model
                .zip(query_model.as_deref())
                .is_some_and(|(a, b)| a != b))
    {
        return Err(Error::bad("文件请求包含冲突的模型名称，请只指定一个模型。"));
    }
    let secrets: Vec<_> = all.iter().map(|p| string(p, "apiKey")).collect();
    let model = if hint.is_empty() {
        format!("files:{}", route.action)
    } else {
        model_label(hint, &secrets)
    };
    audit.data["transport"] = json!("http");
    audit.data["fileAction"] = json!(route.action);
    audit.data["appType"] = json!(if route.dsh {
        "deepseek-harness"
    } else {
        "codex"
    });
    audit.data["model"] = json!(model);
    let list = if let Some((provider, upstream)) = pinned {
        audit.data["effectiveModel"] = if upstream.is_empty() {
            json!(model)
        } else {
            json!(model_label(&upstream, &secrets))
        };
        vec![provider]
    } else {
        audit.data["effectiveModel"] = json!(model);
        providers(
            &all,
            &core.db.get("fastMode")?,
            settings["failoverEnabled"] != false,
            route.dsh,
            hint,
        )
    };
    let content_type = content_type(&head.headers);
    let upload = if head.method == Method::POST {
        if !is_multipart(content_type) {
            return Err(Error::bad(
                "文件上传需要带有边界的 multipart/form-data 请求。",
            ));
        }
        check_length(&head.headers, MAX_FILE)?;
        Some(Upload::read(body).await?)
    } else {
        None
    };
    if list.is_empty() {
        return Err(Error::new(
            503,
            "NO_PROVIDER",
            "没有适用于文件接口的 OpenAI Responses 供应商。",
        ));
    }
    for (n, p) in list.iter().enumerate() {
        let mut url = endpoint(p, settings, &route.path)?;
        if !search.is_empty() {
            url.set_query(Some(&search));
        }
        audit.data["providerId"] = p["id"].clone();
        audit.data["providerName"] = json!(safe(string(p, "name"), &secrets));
        if !route.dsh {
            audit.data["appType"] = p["appType"].clone();
        }
        audit.data["failoverCount"] = json!(n);
        let mut request = core
            .http(url.as_str())
            .await
            .request(head.method.clone(), url)
            .bearer_auth(string(p, "apiKey"))
            .header(header::ACCEPT_ENCODING, "identity")
            .timeout(timeout(settings));
        if let Some(file) = &upload {
            request = file.request(request.header(header::CONTENT_TYPE, content_type))?;
        }
        if let Some(accept) = head.headers.get(header::ACCEPT) {
            request = request.header(header::ACCEPT, accept.clone());
        }
        let more = n + 1 < list.len();
        audit.data["attempts"] = json!(n + 1);
        audit.data["upstreamTransport"] = json!("http");
        let upstream = match request.send().await {
            Ok(response) => response,
            Err(e)
                if more
                    && (head.method == Method::GET
                        || head.method == Method::HEAD
                        || e.is_connect()) =>
            {
                continue;
            }
            Err(e) => return Err(network_error(e)),
        };
        let status = upstream.status();
        reject_redirect(status)?;
        if more && matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504 | 529) {
            continue;
        }
        if !status.is_success() {
            return error_response(upstream, &secrets)
                .await
                .map(Delivery::Complete);
        }
        if head.method == Method::DELETE
            && let Some(id) = route.path.rsplit('/').next()
        {
            super::bridge::invalidate(id);
        }
        if head.method == Method::HEAD {
            let Delivery::Stream(_, headers) = Delivery::file(upstream, &secrets) else {
                unreachable!()
            };
            use axum::response::IntoResponse;
            return Ok(Delivery::Complete(
                (status, headers, Body::empty()).into_response(),
            ));
        }
        return Ok(Delivery::file(upstream, &secrets));
    }
    Err(Error::upstream("所有文件服务均不可用。"))
}
