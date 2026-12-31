use super::{
    Session, fields, groups, http, id_number, malformed, models,
    newapi::{catalog, keys as panel_keys},
    page, path_id, text, views,
};
use crate::{APPS, Core, Error, Result, canonical, db::provider_view, mask, protocol_for};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::HashSet;

fn check_legacy_group(id: i64) -> Result<()> {
    if catalog::is_group_id(id) {
        return Err(Error::conflict("不能将新站的分组编号用于旧站。"));
    }
    Ok(())
}

pub(super) fn valid_secret(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 16384
        && key.bytes().all(|b| b.is_ascii_graphic())
        && !key.contains("**")
        && !key.contains("...")
}

async fn batch(session: &Session<'_>, page: i64, size: i64) -> Result<(Vec<Value>, i64)> {
    let data = session
        .get(
            "keys",
            &json!({
                "page":page, "page_size":size, "sort_by":"created_at", "sort_order":"desc"
            }),
        )
        .await?;
    let items: Vec<_> = views::rows(&data, "keys").into_iter().cloned().collect();
    for id in items.iter().filter_map(|v| views::integer(&v["id"])) {
        panel_keys::check_legacy_id(id)?;
    }
    let total = views::integer(&data["total"]).unwrap_or(items.len() as i64);
    Ok((items, total))
}

async fn costs(session: &Session<'_>, items: &[Value]) -> Result<Vec<Value>> {
    let ids: Vec<_> = items
        .iter()
        .filter_map(|row| views::integer(&row["id"]))
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let data = session
        .request(
            "POST",
            "usage/dashboard/api-keys-usage",
            &json!({"api_key_ids":ids}),
            true,
        )
        .await?;
    Ok(views::key_costs(&data))
}

pub(super) async fn fallback_usage(session: &Session<'_>) -> Result<Vec<Value>> {
    if session.is_newapi() {
        // New API 的已用额度不是旧版仪表盘中的实际扣费。
        return Ok(Vec::new());
    }
    let (items, _) = batch(session, 1, 100).await?;
    costs(session, &items).await
}

async fn list(session: &Session<'_>, page: i64, size: i64) -> Result<Value> {
    if session.is_newapi() {
        return panel_keys::list(session, page, size).await;
    }
    let (items, total) = batch(session, page, size).await?;
    let costs = costs(session, &items).await.unwrap_or_default();
    session.check()?;
    let projected: Vec<_> = items
        .iter()
        .map(|item| {
            let cost = costs
                .iter()
                .find(|c| views::integer(&c["api_key_id"]) == views::integer(&item["id"]));
            views::key_view(item, cost)
        })
        .collect();
    Ok(json!({"items":projected,"page":page,"pageSize":size,"total":total}))
}

fn ensure_owner(session: &Session<'_>, row: &Value) -> Result<()> {
    session.with_current(|value| {
        if let (Some(account), Some(owner)) = (
            views::integer(&value["account"]["id"]),
            views::integer(&row["user_id"]),
        ) && account > 0
            && owner > 0
            && account != owner
        {
            return Err(Error::conflict("密钥不属于当前登录账号。"));
        }
        Ok(())
    })
}

fn active(item: &Value) -> bool {
    item["status"] == "active"
        && item["expires_at"].as_str().is_none_or(|value| {
            DateTime::parse_from_rfc3339(value).is_ok_and(|date| date > Utc::now())
        })
}

fn belongs(item: &Value, group_id: i64) -> bool {
    views::integer(&item["group_id"]) == Some(group_id)
        && (item["group"]["id"].is_null() || views::integer(&item["group"]["id"]) == Some(group_id))
}

enum Selection {
    Id(i64),
    ActiveGroup(i64),
}

async fn find(session: &Session<'_>, selection: Selection) -> Result<Value> {
    if let Selection::Id(id) = selection {
        panel_keys::check_legacy_id(id)?;
    }
    let mut seen = HashSet::new();
    // 忽略服务端重复返回的页面，且不为取原始密钥加载费用信息。
    for page in 1..=10_000 {
        let (items, total) = batch(session, page, 100).await?;
        let count = seen.len();
        for item in &items {
            let Some(id) = views::integer(&item["id"]).filter(|id| *id > 0) else {
                continue;
            };
            if !seen.insert(id) {
                continue;
            }
            let matches = match selection {
                Selection::Id(wanted) => id == wanted,
                Selection::ActiveGroup(group) => active(item) && belongs(item, group),
            };
            if !matches {
                continue;
            }
            if let Some(group) = views::integer(&item["group_id"]) {
                check_legacy_group(group)?;
            }
            let Some(key) = item["key"].as_str().filter(|s| valid_secret(s)) else {
                if matches!(selection, Selection::ActiveGroup(_)) {
                    continue;
                }
                return Err(Error::conflict("上游仅返回掩码或未提供可导入的密钥。"));
            };
            ensure_owner(session, item)?;
            return Ok(json!({"item":views::key_view(item,None),"key":key}));
        }
        if seen.len() == count || seen.len() as i64 >= total {
            break;
        }
    }
    Err(match selection {
        Selection::Id(_) => Error::missing("未找到指定的 PhuketAI 密钥。"),
        Selection::ActiveGroup(_) => {
            Error::missing("此分组没有可复用的有效密钥，请手动填写或明确选择新建。")
        }
    })
}

/// 仅供诊断和授权导入使用。调用方需按业务检查状态，禁止将返回值直接交给界面。
pub async fn raw_key(core: &Core, id: i64) -> Result<Value> {
    id_number(&json!(id))?;
    let session = Session::required(core)?;
    if session.is_newapi() {
        return panel_keys::checked(&session, id)
            .await?
            .open(&session)
            .await;
    }
    find(&session, Selection::Id(id)).await
}

fn key_params(p: &Value, creating: bool) -> Result<Value> {
    fields(
        p,
        if creating {
            &["name", "group_id", "quota", "expires_at"]
        } else {
            &["name", "group_id", "quota", "expires_at", "status"]
        },
    )?;
    let mut body = p.clone();
    if creating || p.get("name").is_some() {
        body["name"] = json!(text(&p["name"], 512, "密钥名称")?);
    }
    if creating || p.get("group_id").is_some() {
        id_number(&p["group_id"])?;
    }
    if p.get("quota").is_some() && p["quota"].as_f64().is_none_or(|v| v < 0.0) {
        return Err(Error::bad("密钥额度必须为非负数。"));
    }
    if !p["expires_at"].is_null()
        && !p["expires_at"]
            .as_str()
            .is_some_and(|s| DateTime::parse_from_rfc3339(s).is_ok())
    {
        return Err(Error::bad(
            "到期时间需要带时区的 ISO 日期时间，或使用空值取消到期限制。",
        ));
    }
    if p.get("status").is_some() && !matches!(p["status"].as_str(), Some("active" | "inactive")) {
        return Err(Error::bad("请选择启用或停用密钥。"));
    }
    Ok(body)
}

async fn issue(session: &Session<'_>, body: &Value) -> Result<Value> {
    if session.is_newapi() {
        return panel_keys::issue(session, body).await;
    }
    let group_id = id_number(&body["group_id"])?;
    check_legacy_group(group_id)?;
    let data = session.request("POST", "keys", body, true).await?;
    let mut row = data
        .get("item")
        .filter(|v| v.is_object())
        .unwrap_or(&data)
        .clone();
    let secret = row["key"]
        .as_str()
        .or_else(|| data["key"].as_str())
        .filter(|k| valid_secret(k))
        .ok_or_else(malformed)?;
    if !belongs(&row, group_id) || views::integer(&row["id"]).is_none_or(|id| id <= 0) {
        return Err(Error::upstream(
            "新建密钥的编号或分组与请求不符，请刷新密钥列表核对。",
        ));
    }
    ensure_owner(session, &row)?;
    panel_keys::check_legacy_id(views::integer(&row["id"]).ok_or_else(malformed)?)?;
    let secret = secret.to_owned();
    if row["key"].is_null() {
        row["key"] = json!(secret);
    }
    Ok(json!({"item":views::key_view(&row,None),"key":secret}))
}

fn app_type(p: &Value) -> Result<Option<&str>> {
    let Some(raw) = p.get("appType") else {
        return Ok(None);
    };
    let app = canonical(raw.as_str().unwrap_or_default());
    if !APPS.contains(&app) {
        return Err(Error::bad("不支持此客户端。"));
    }
    Ok(Some(app))
}

pub(super) fn validate_target(
    group: &Value,
    app: Option<&str>,
    protocol: Option<&str>,
) -> Result<()> {
    if let Some(app) = app {
        if !groups::supports(group, app)
            || (app != "deepseek-harness" && protocol.is_some_and(|s| s != protocol_for(app)))
        {
            return Err(Error::bad("当前分组或协议不支持所选客户端。"));
        }
    } else if let Some(protocol) = protocol
        && group["protocol"] != protocol
        && !group["supportedAppTypes"].as_array().is_some_and(|apps| {
            apps.iter()
                .filter_map(Value::as_str)
                .any(|a| a != "deepseek-harness" && protocol_for(a) == protocol)
        })
    {
        return Err(Error::bad("当前分组不支持所选协议。"));
    }
    if group["operating_access"]["allowed"] == false
        || matches!(
            group["status"].as_str(),
            Some("inactive" | "disabled" | "suspended")
        )
    {
        return Err(Error::bad("该分组已停用或当前账号无权使用。"));
    }
    Ok(())
}

/// 仅供其他内核模块解析分组密钥。缺省只复用同组的有效密钥，不隐式发放凭据。
pub async fn group_key(core: &Core, group_id: i64, params: &Value) -> Result<Value> {
    id_number(&json!(group_id))?;
    if !params.is_object() {
        return Err(Error::bad("密钥来源参数格式不正确。"));
    }
    for name in ["groupId", "phuketGroupId", "group_id"] {
        if let Some(v) = params.get(name)
            && id_number(v)? != group_id
        {
            return Err(Error::bad("所选密钥不属于当前 PhuketAI 分组。"));
        }
    }
    for name in ["baseUrl", "endpoint", "base_url"] {
        if let Some(raw) = params.get(name) {
            http::check_group_endpoint(core, raw.as_str().unwrap_or_default())?;
        }
    }
    let app = app_type(params)?;
    let protocol = params
        .get("protocol")
        .map(|v| v.as_str().unwrap_or_default());
    if protocol.is_some_and(|s| {
        !matches!(
            s,
            "openai-responses" | "anthropic-messages" | "gemini-native"
        )
    }) {
        return Err(Error::bad("分组协议无效。"));
    }
    let manual = params.get("apiKey");
    let selected = params.get("phuketKeyId");
    let create = match params.get("autoCreatePhuketKey") {
        Some(Value::Bool(b)) => *b,
        None => false,
        _ => return Err(Error::bad("自动新建密钥必须明确指定布尔值。")),
    };
    if usize::from(manual.is_some()) + usize::from(selected.is_some()) + usize::from(create) > 1 {
        return Err(Error::bad("不能同时指定多个密钥来源。"));
    }
    if let Some(raw) = manual {
        let key = raw
            .as_str()
            .filter(|k| valid_secret(k))
            .ok_or_else(|| Error::bad("请输入未遮盖的有效 API 密钥。"))?;
        // 用户手填密钥没有可验证的云端编号，不伪造账号或密钥编号。
        return Ok(
            json!({"key":key,"item":{"group_id":group_id,"key_display":mask(key),"status":"active","name":"手动填写"}}),
        );
    }
    let id = selected.map(id_number).transpose()?;
    let name = if create {
        params
            .get("name")
            .map(|v| text(v, 512, "密钥名称"))
            .transpose()?
    } else {
        None
    };
    let session = Session::required(core)?;
    if session.is_newapi() {
        let new_name = create.then(|| {
            name.map(str::to_owned)
                .unwrap_or_else(|| format!("phuket-switch-{group_id}"))
        });
        return panel_keys::resolve(
            &session,
            group_id,
            id,
            new_name.as_deref(),
            params,
            app,
            protocol,
        )
        .await
        .map_err(|e| {
            // 旧版生图和助手调用方将 404 解释为可自动新建，不能沿用到新站。
            if e.status == 404 {
                Error::conflict("未能核实分组密钥，请刷新列表后手动选择或明确新建。")
            } else {
                e
            }
        });
    }
    check_legacy_group(group_id)?;
    if let Some(key) = id {
        panel_keys::check_legacy_id(key)?;
    }
    if create || app.is_some() || protocol.is_some() {
        let group = groups::merged(&session)
            .await?
            .into_iter()
            .find(|g| g["id"] == group_id)
            .ok_or_else(|| Error::bad("未找到所选 PhuketAI 分组。"))?;
        validate_target(&group, app, protocol)?;
        if create {
            let allowed =
                session.with_current(|s| Ok(groups::can_create(&group, &s["account"])))?;
            if !allowed {
                return Err(Error::bad("当前账号无法为此分组新建密钥。"));
            }
            let name = name
                .map(str::to_owned)
                .unwrap_or_else(|| format!("phuket-switch-{group_id}"));
            let result = issue(&session, &json!({"name":name,"group_id":group_id})).await?;
            if !active(&result["item"]) {
                return Err(Error::conflict("新建的分组密钥不可用，请刷新列表核对。"));
            }
            return Ok(result);
        }
    }
    let selection = id
        .map(Selection::Id)
        .unwrap_or(Selection::ActiveGroup(group_id));
    let result = find(&session, selection).await?;
    if !active(&result["item"]) {
        return Err(Error::bad("所选密钥已停用或失效，请选择可用密钥。"));
    }
    if !belongs(&result["item"], group_id) {
        return Err(Error::bad("所选密钥不属于当前 PhuketAI 分组。"));
    }
    Ok(result)
}

async fn import(core: &Core, id: i64, p: &Value) -> Result<Value> {
    fields(p, &["appType", "name", "model"])?;
    let app = app_type(p)?;
    let name = p
        .get("name")
        .map(|v| text(v, 512, "供应商名称"))
        .transpose()?;
    let model = p
        .get("model")
        .map(|v| text(v, 256, "模型名称"))
        .transpose()?;
    let session = Session::required(core)?;
    let checked = if session.is_newapi() {
        // 在核实分组、协议、模型和目标地址前，不申请查看原始令牌。
        Some(panel_keys::checked(&session, id).await?)
    } else {
        None
    };
    let result = if let Some(checked) = &checked {
        json!({"item":checked.item})
    } else {
        find(&session, Selection::Id(id)).await?
    };
    let item = &result["item"];
    if !item["status"].is_null() && !active(item) {
        return Err(Error::bad("该密钥已停用或失效。"));
    }
    let group_id = views::integer(&item["group_id"])
        .filter(|id| *id > 0)
        .ok_or_else(|| Error::conflict("该密钥没有关联分组。"))?;
    if !belongs(item, group_id) {
        return Err(Error::conflict("密钥分组信息不一致。"));
    }
    let group = if session.is_newapi() {
        Some(catalog::group(&session, group_id).await?)
    } else {
        check_legacy_group(group_id)?;
        groups::merged(&session)
            .await?
            .into_iter()
            .find(|g| g["id"] == group_id)
            .or_else(|| {
                (item["group"]["id"] == group_id).then(|| groups::classify(item["group"].clone()))
            })
    }
    .filter(|g| g["protocol"].is_string())
    .ok_or_else(|| Error::conflict("该密钥没有可用于推理的受支持分组。"))?;
    let app = app
        .or_else(|| group["supportedAppTypes"][0].as_str())
        .ok_or_else(malformed)?;
    validate_target(&group, Some(app), None)?;
    let protocol = if app == "deepseek-harness" {
        group["protocol"].as_str().ok_or_else(malformed)?
    } else {
        protocol_for(app)
    };
    let names = if session.is_newapi() {
        panel_keys::models_for(&group, item, model)?
    } else {
        groups::allowed_models(&group)
    };
    let fallback = [&item["name"], &group["name"]]
        .into_iter()
        .find_map(|v| text(v, 512, "供应商名称").ok());
    let name = name.or(fallback).ok_or_else(malformed)?;
    let endpoint = groups::endpoint(core, &group, protocol);
    http::check_group_endpoint(core, &endpoint)?;
    let mut provider = json!({
        "name":name, "appType":app,"protocol":protocol,"baseUrl":endpoint,"apiKey":result["key"],
        "phuketGroupId":group_id,"phuketGroupName":group["name"],"phuketPlatform":group["platform"],
        "rateMultiplier":group["rate_multiplier"],"availableModels":names
    });
    if let Some(selected) = model
        .map(str::to_owned)
        .or_else(|| models::recommended(&names, protocol))
    {
        provider["model"] = json!(selected);
    }
    if protocol == "anthropic-messages" {
        provider["claudeModelMap"] = models::claude_map(&names);
    }
    if let Some(checked) = checked {
        let mut opened = checked.open(&session).await?;
        let key = opened["key"].as_str().ok_or_else(malformed)?;
        views::hide_echo(&mut provider, key);
        views::hide_echo(&mut provider, key.trim_start_matches("sk-"));
        provider["apiKey"] = opened["key"].take();
    }
    session.with_current(|_| Ok(provider_view(&core.db.create_provider(&provider)?)))
}

pub(super) async fn handle(core: &Core, method: &str, path: &[&str], p: &Value) -> Result<Value> {
    match (method, path) {
        ("GET", []) => {
            fields(p, &["page", "pageSize"])?;
            let (page, size) = page(p, "pageSize")?;
            list(&Session::required(core)?, page, size).await
        }
        ("POST", []) => {
            let body = key_params(p, true)?;
            issue(&Session::required(core)?, &body).await
        }
        ("PUT", [id]) => {
            let id = path_id(id)?;
            let body = key_params(p, false)?;
            let session = Session::required(core)?;
            if session.is_newapi() {
                return panel_keys::update(&session, id, &body).await;
            }
            panel_keys::check_legacy_id(id)?;
            if let Some(group) = body["group_id"].as_i64() {
                check_legacy_group(group)?;
            }
            let raw = session
                .request("PUT", &format!("keys/{id}"), &body, true)
                .await?;
            if views::integer(&raw["id"]) != Some(id) {
                return Err(malformed());
            }
            Ok(views::key_view(&raw, None))
        }
        ("DELETE", [id]) => {
            fields(p, &[])?;
            let id = path_id(id)?;
            let session = Session::required(core)?;
            if session.is_newapi() {
                return panel_keys::delete(&session, id).await;
            }
            panel_keys::check_legacy_id(id)?;
            session
                .request("DELETE", &format!("keys/{id}"), &Value::Null, true)
                .await?;
            Ok(Value::Null)
        }
        ("POST", [id, "import-provider"]) => import(core, path_id(id)?, p).await,
        _ => Err(Error::missing("未找到指定的密钥接口。")),
    }
}
