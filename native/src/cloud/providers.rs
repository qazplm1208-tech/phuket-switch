use super::{Session, fields, groups, http, keys, models, newapi, text, views};
use crate::{Core, Error, Result, db::provider_view, now};
use futures_util::future::join_all;
use reqwest::{RequestBuilder, header};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(8);

enum Endpoint {
    Models,
    Gemini,
    Usage,
    TokenUsage,
}

fn panel_group(provider: &Value) -> bool {
    provider["phuketGroupId"]
        .as_i64()
        .is_some_and(newapi::catalog::is_group_id)
}

fn same_target(before: &Value, after: &Value) -> bool {
    [
        "id",
        "appType",
        "protocol",
        "baseUrl",
        "apiKey",
        "phuketGroupId",
    ]
    .into_iter()
    .all(|k| before[k] == after[k])
}

async fn request(core: &Core, p: &Value, endpoint: Endpoint) -> Result<RequestBuilder> {
    let base = p["baseUrl"]
        .as_str()
        .ok_or_else(|| Error::bad("缺少供应商地址。"))?;
    let mut url = http::checked_base(base)?;
    let key = p["apiKey"]
        .as_str()
        .filter(|s| keys::valid_secret(s))
        .ok_or_else(|| Error::bad("供应商密钥为空或不可用。"))?;
    let protocol = p["protocol"].as_str().unwrap_or_default();
    if !matches!(
        protocol,
        "gemini-native" | "anthropic-messages" | "openai-responses"
    ) {
        return Err(Error::bad("供应商协议不受支持。"));
    }
    if http::loopback(&url) {
        let proxy = core.db.get("proxySettings")?["port"]
            .as_u64()
            .unwrap_or(15722);
        let port = u64::from(url.port_or_known_default().unwrap_or(0));
        if port == proxy || port == 15720 {
            return Err(Error::bad("供应商地址不能指向本机管理接口或代理自身。"));
        }
    }
    if let Some(id) = p["id"].as_str()
        && !same_target(p, &core.db.provider(id)?)
    {
        return Err(Error::conflict("供应商地址或凭据已改变，请重新检测。"));
    }
    let path = url.path().trim_end_matches('/');
    let version = if protocol == "gemini-native" {
        "/v1beta"
    } else {
        "/v1"
    };
    let root = if path.to_ascii_lowercase().ends_with(version) {
        &path[..path.len() - version.len()]
    } else {
        path
    };
    let route = match endpoint {
        Endpoint::Models => format!("{root}/v1/models"),
        Endpoint::Gemini => format!("{root}/v1beta/models"),
        Endpoint::Usage => "/v1/usage".to_owned(),
        Endpoint::TokenUsage => {
            http::check_group_endpoint(core, base)?;
            if url.origin() != http::service(core)?.origin() {
                return Err(Error::bad("只能查询当前站点的密钥用量。"));
            }
            "/api/usage/token/".to_owned()
        }
    };
    url.set_path(&route);
    let mut req = core.http(url.as_str()).await.get(url.clone()).header(
        header::AUTHORIZATION,
        http::secret_header(&format!("Bearer {key}"))?,
    );
    if url.origin().ascii_serialization() == crate::BASE_URL {
        req = req.header(header::USER_AGENT, http::agent());
    }
    if matches!(endpoint, Endpoint::TokenUsage) {
        return Ok(req);
    }
    match protocol {
        "gemini-native" => req = req.header("x-goog-api-key", http::secret_header(key)?),
        "anthropic-messages" => req = req.header("x-api-key", http::secret_header(key)?),
        _ => {}
    }
    Ok(req)
}

async fn get(core: &Core, provider: &Value, endpoint: Endpoint) -> Result<Value> {
    let req = request(core, provider, endpoint).await?;
    let (raw, _) = http::response_json(core, req).await?;
    if raw["error"].is_object() || raw["error"].is_string() {
        return Err(Error::upstream("供应商接口未返回有效结果。"));
    }
    Ok(http::unwrap_data(raw))
}

pub(super) async fn usage(core: &Core, provider: &Value) -> Result<Value> {
    if panel_group(provider) {
        let req = request(core, provider, Endpoint::TokenUsage).await?;
        let session = Session::open(core)?;
        let unit = session.panel_unit().await?;
        let (raw, _) = http::response_json(core, req).await?;
        session.check()?;
        let data = &raw["data"];
        if raw["code"] != true || raw["success"] == false || data["object"] != "token_usage" {
            return Err(Error::upstream("站点没有返回有效的密钥用量。"));
        }
        // 有权限时才有账号余额；令牌的剩余额度和不限额都不是钱包余额。
        let amount = |value: &Value| views::integer(value).map(|n| n as f64 / unit);
        let mut view = views::snapshot(&json!({
            "balance":amount(&data["user_quota"]["total_available"]),
            "totalActualCost":amount(&data["total_used"])
        }))?;
        view["remaining"] = if data["unlimited_quota"] == false {
            json!(amount(&data["total_available"]))
        } else {
            Value::Null
        };
        return Ok(view);
    }
    let data = get(core, provider, Endpoint::Usage).await?;
    let mut view = views::snapshot(&data)?;
    if let Some(key) = provider["apiKey"].as_str() {
        views::hide_echo(&mut view, key);
    }
    Ok(view)
}

async fn discover(core: &Core, p: &Value) -> Result<Vec<String>> {
    let gemini = p["protocol"] == "gemini-native";
    let data = if gemini {
        match get(core, p, Endpoint::Gemini).await {
            Err(e) if matches!(e.status, 404 | 405) => get(core, p, Endpoint::Models).await?,
            result => result?,
        }
    } else {
        get(core, p, Endpoint::Models).await?
    };
    if !data.is_array()
        && !["models", "items", "list", "data"]
            .iter()
            .any(|k| data[*k].is_array())
    {
        return Err(Error::upstream("供应商没有返回模型列表。"));
    }
    let key = p["apiKey"].as_str().unwrap_or_default();
    Ok(views::rows(&data, "models")
        .into_iter()
        .filter_map(|row| row["id"].as_str().or_else(|| row["name"].as_str()))
        .map(str::trim)
        .map(|v| {
            if gemini {
                v.strip_prefix("models/").unwrap_or(v)
            } else {
                v
            }
        })
        .filter(|m| groups::valid_model(m) && *m != key && (key.len() < 8 || !m.contains(key)))
        .filter(|m| {
            !panel_group(p)
                || (newapi::catalog::valid_model(m)
                    && !key
                        .strip_prefix("sk-")
                        .is_some_and(|raw| raw.len() >= 8 && m.contains(raw)))
        })
        .take(4096)
        .map(str::to_owned)
        .collect())
}

fn selected(p: &Value) -> String {
    if let Some(model) = p["model"].as_str().filter(|s| !s.is_empty()) {
        return model.to_owned();
    }
    let names: Vec<String> = p["availableModels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if p["protocol"] == "gemini-native" {
        return models::recommended(&names, "gemini-native")
            .unwrap_or_else(|| "gemini-2.5-pro".to_owned());
    }
    p["claudeModelMap"]["defaultModel"]
        .as_str()
        .or_else(|| names.first().map(String::as_str))
        .unwrap_or(if p["protocol"] == "anthropic-messages" {
            "claude-sonnet-5-5"
        } else {
            "gpt-6.2-astra"
        })
        .to_owned()
}

/// 本地探测只读取一次模型目录的响应头，不发推理、不因 404 切换协议或重试。
pub(super) async fn probe(core: &Core, p: &Value) -> Result<Value> {
    fields(p, &["providerId", "model"])?;
    let id = text(&p["providerId"], 512, "供应商编号")?;
    let model = p
        .get("model")
        .map(|m| text(m, 256, "模型名称"))
        .transpose()?;
    let provider = core.db.provider(id)?;
    let model = model
        .map(str::to_owned)
        .unwrap_or_else(|| selected(&provider));
    let tested = now();
    let timeout = core.db.get("proxySettings")?["requestTimeoutMs"]
        .as_u64()
        .unwrap_or(10_000)
        .clamp(1, 10_000);
    let endpoint = if provider["protocol"] == "gemini-native" {
        Endpoint::Gemini
    } else {
        Endpoint::Models
    };
    let request = request(core, &provider, endpoint)
        .await?
        .timeout(Duration::from_millis(timeout));
    let start = Instant::now();
    let status = http::send(core, request)
        .await
        .ok()
        .map(|r| r.status().as_u16());
    let ok = status.is_some_and(|s| (200..300).contains(&s));
    let mut out = json!({"providerId":id,"model":model,"protocol":provider["protocol"],"testedAt":tested,
        "ok":ok,"latencyMs":start.elapsed().as_millis() as u64,"statusCode":status});
    if !ok {
        out["error"] = json!(
            status
                .map(|code| format!("上游返回 HTTP {code}。"))
                .unwrap_or_else(|| "连接失败或超时。".to_owned())
        );
    }
    Ok(out)
}

/// 模型发现和用量查询并发执行；供应商不实现 /usage 不影响连接测试结果。
pub async fn test_provider(core: &Core, provider: &Value) -> Result<Value> {
    let id = text(&provider["id"], 512, "供应商编号")?;
    if !same_target(provider, &core.db.provider(id)?) {
        return Err(Error::conflict("供应商已更新，请重新检测。"));
    }
    let start = Instant::now();
    let (models, usage) = tokio::join!(discover(core, provider), usage(core, provider));
    let latency = start.elapsed().as_millis() as u64;
    let tested = now();
    let ok = models.is_ok();
    let models = models.unwrap_or_default();
    let mut patch = json!({"lastLatencyMs":latency,"lastTestedAt":tested,"lastTestOk":ok});
    if ok {
        patch["availableModels"] = json!(models);
    }
    if !same_target(provider, &core.db.provider(id)?) {
        return Err(Error::conflict("供应商已更新，已丢弃旧检测结果。"));
    }
    core.db.update_provider(id, &patch)?;
    let mut out = json!({"providerId":id,"ok":ok,"latencyMs":latency,"modelsOk":ok,
        "modelsCount":models.len(),"models":models,"usageOk":usage.is_ok(),"usage":usage.ok(),"testedAt":tested});
    if !ok {
        out["error"] = json!("获取模型列表失败。");
    }
    Ok(out)
}

async fn group_models(core: &Core, targets: &[&Value]) -> HashMap<i64, Vec<String>> {
    if !targets
        .iter()
        .any(|p| p["phuketGroupId"].is_number() && !panel_group(p))
    {
        return HashMap::new();
    }
    let Ok(session) = Session::open(core) else {
        return HashMap::new();
    };
    let Ok(Ok(groups)) = tokio::time::timeout(DISCOVERY_TIMEOUT, groups::merged(&session)).await
    else {
        return HashMap::new();
    };
    groups
        .into_iter()
        .filter_map(|g| Some((g["id"].as_i64()?, groups::allowed_models(&g))))
        .collect()
}

fn update_catalog(
    core: &Core,
    initial: &Value,
    mut discovered: Vec<String>,
    added: &mut Vec<String>,
) -> Result<bool> {
    discovered.retain(|s| !s.ends_with("--fast") && !s.ends_with("--ultrafast"));
    if discovered.is_empty() && !panel_group(initial) {
        return Ok(false);
    }
    let id = initial["id"].as_str().unwrap_or_default();
    let current = match core.db.provider(id) {
        Ok(p) => p,
        Err(e) if e.status == 404 => return Ok(false),
        Err(e) => return Err(e),
    };
    // 发现期间可能编辑过供应商。保留用户新选中的模型，不写入其他端点的结果。
    if !same_target(initial, &current) {
        return Ok(false);
    }
    let selected = current["model"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(name) = selected
        && !panel_group(initial)
    {
        discovered.push(name.to_owned());
    }
    let names = models::sorted(discovered);
    let mut patch = json!({});
    let list = json!(names);
    if current["availableModels"] != list {
        patch["availableModels"] = list;
    }
    if selected.is_none()
        && let Some(model) =
            models::recommended(&names, current["protocol"].as_str().unwrap_or_default())
    {
        patch["model"] = json!(model);
    }
    if patch.as_object().is_none_or(|p| p.is_empty()) {
        return Ok(false);
    }
    core.db.update_provider(id, &patch)?;
    let known: std::collections::HashSet<_> = current["availableModels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .chain(selected)
        .collect();
    added.extend(
        names
            .into_iter()
            .filter(|name| !known.contains(name.as_str())),
    );
    Ok(true)
}

/// 全量刷新最多同时探测四个供应商，最多读取一次分组目录。
pub async fn refresh_models(core: &Core, params: &Value) -> Result<Value> {
    fields(params, &["providerId"])?;
    let providers = core.db.snapshot()?;
    let targets = if let Some(value) = params.get("providerId") {
        let id = text(value, 512, "供应商编号")?;
        vec![
            providers
                .iter()
                .find(|p| p["id"] == id)
                .ok_or_else(|| Error::missing("供应商不存在。"))?,
        ]
    } else {
        providers
            .iter()
            .filter(|p| {
                p["baseUrl"]
                    .as_str()
                    .is_some_and(|v| http::checked_base(v).is_ok())
                    && p["apiKey"].as_str().is_some_and(|k| !k.trim().is_empty())
            })
            .collect()
    };
    let by_id = group_models(core, &targets).await;
    let mut updated = 0usize;
    let mut added = Vec::new();
    let mut errors = Vec::new();
    // 先构造每个批次的具体请求，再统一等待，避免借用快照的异步映射闭包跨越管理路由的生命周期。
    for batch in targets.chunks(4) {
        let mut pending = Vec::with_capacity(batch.len());
        for &provider in batch {
            pending.push(tokio::time::timeout(
                DISCOVERY_TIMEOUT,
                discover(core, provider),
            ));
        }
        let outcomes = join_all(pending).await;
        for (provider, outcome) in batch.iter().copied().zip(outcomes) {
            let discovered = outcome.ok().and_then(Result::ok);
            // 新站的模型端点按令牌和有效分组过滤，不能再并入整个账号目录或旧的手选项。
            let group = provider["phuketGroupId"]
                .as_i64()
                .filter(|id| !newapi::catalog::is_group_id(*id))
                .and_then(|id| by_id.get(&id));
            if discovered.is_none() && group.is_none_or(Vec::is_empty) {
                errors.push(json!({"providerId":provider["id"],"name":provider["name"]}));
                continue;
            }
            let mut names = discovered.unwrap_or_default();
            names.extend(group.into_iter().flatten().cloned());
            if update_catalog(core, provider, names, &mut added)? {
                updated += 1;
            }
        }
    }
    let views: Vec<_> = core.db.snapshot()?.iter().map(provider_view).collect();
    Ok(
        json!({"updatedCount":updated,"addedModels":models::sorted(added),
        "providers":views,"errors":errors}),
    )
}
