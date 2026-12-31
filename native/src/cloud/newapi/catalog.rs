//! BA81 按组名授权。广场编号只用于本机选择，写操作前必须在本次账号目录中反查。
use crate::cloud::{Session, groups, malformed};
use crate::{Error, Result, redact};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};

#[cfg(test)]
mod tests;

// 避开原站的普通整数编号，且最多十位，避免被快捷查找识别成长串隐私数字。
const FIRST_ID: i64 = 5_000_000_000;

pub(crate) fn is_group_id(id: i64) -> bool {
    (FIRST_ID..=FIRST_ID + i64::from(u32::MAX)).contains(&id)
}

pub(crate) fn group_id(name: &str) -> Result<i64> {
    // 空组的令牌继承账号组名。此处没有账号上下文，不能擅自替换为 default。
    if name.is_empty()
        || name != name.trim()
        || name.chars().count() > 64
        || name.chars().any(char::is_control)
        || name.contains("://")
        || redact(name) != name
    {
        return Err(Error::bad("无法确认新站分组名称，请刷新分组目录。"));
    }
    let digest = Sha256::digest(name.as_bytes());
    let prefix = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    Ok(FIRST_ID + i64::from(prefix))
}

struct Group {
    id: i64,
    name: String,
    description: String,
    ratio: Option<f64>,
    // 无列表表示匿名展示；有列表但为空是服务端明确返回的空目录。
    models: Option<BTreeSet<String>>,
}

fn amount(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite() && *n >= 0.)
}

fn directory(data: &Value) -> Result<Vec<Group>> {
    let mut seen = HashSet::new();
    let mut groups = Vec::new();
    for (name, row) in data.as_object().ok_or_else(malformed)? {
        // 空查询会返回所有可用组的并集；all 是广场通配符，不是选择项。
        if name.is_empty() || name == "all" {
            continue;
        }
        let id = group_id(name)?;
        if !row.is_object() {
            return Err(malformed());
        }
        if !seen.insert(id) {
            return Err(Error::conflict("新站分组编号冲突，已停止选择分组。"));
        }
        groups.push(Group {
            id,
            name: name.clone(),
            description: redact(row["desc"].as_str().unwrap_or_default()),
            ratio: amount(&row["ratio"]),
            models: None,
        });
    }
    groups.sort_by(|a, b| {
        (a.name != "default", a.name == "auto", &a.name).cmp(&(
            b.name != "default",
            b.name == "auto",
            &b.name,
        ))
    });
    Ok(groups)
}

async fn authorized(session: &Session<'_>) -> Result<Vec<Group>> {
    if !session.signed_in || !session.is_newapi() {
        return Err(Error::conflict("分组与当前登录站点不符，请重新选择。"));
    }
    let data = session
        .panel("GET", "user/self/groups", &Value::Null)
        .await?;
    let groups = directory(&data)?;
    session.check()?;
    Ok(groups)
}

fn select(groups: Vec<Group>, id: i64) -> Result<Group> {
    groups
        .into_iter()
        .find(|g| g.id == id)
        .ok_or_else(|| Error::conflict("当前账号无权使用所选分组，请刷新目录。"))
}

async fn selected(session: &Session<'_>, id: i64) -> Result<Group> {
    if !is_group_id(id) {
        return Err(Error::conflict("分组编号与当前站点不符，请重新选择。"));
    }
    select(authorized(session).await?, id)
}

pub(crate) async fn group_name(session: &Session<'_>, id: i64) -> Result<String> {
    Ok(selected(session, id).await?.name)
}

pub(in crate::cloud) fn valid_model(name: &str) -> bool {
    groups::valid_model(name)
        && name.trim() == name
        && !name.contains("://")
        && !crate::aggregation::is_alias(name)
        && redact(name) == name
}

fn account_models(data: &Value) -> Result<BTreeSet<String>> {
    let rows = data.as_array().ok_or_else(malformed)?;
    let mut names = BTreeSet::new();
    for row in rows {
        let name = row.as_str().ok_or_else(malformed)?;
        if valid_model(name) {
            names.insert(name.to_owned());
        }
    }
    Ok(names)
}

async fn load_models(session: &Session<'_>, groups: Vec<Group>) -> Result<Vec<Group>> {
    if !session.signed_in {
        return Ok(groups);
    }
    // 只查询授权表中的非空名称。auto 也由服务端按当前账号计算，不拼接全部分组。
    stream::iter(groups)
        .map(|mut group| async move {
            let params = json!({"group":group.name});
            let data = session.panel("GET", "user/models", &params).await?;
            group.models = Some(account_models(&data)?);
            Ok(group)
        })
        .buffered(4)
        .try_collect()
        .await
}

struct Plaza<'a> {
    full: &'a Value,
    rows: BTreeMap<&'a str, &'a Value>,
    auto: HashSet<&'a str>,
}

impl<'a> Plaza<'a> {
    fn new(full: &'a Value, groups: &[Group]) -> Self {
        let mut rows = BTreeMap::new();
        for row in full["data"].as_array().into_iter().flatten() {
            if let Some(name) = row["model_name"].as_str().filter(|s| valid_model(s)) {
                // BA81 每个模型只应有一条记录，冲突时不能任选某一条价格或协议。
                rows.entry(name)
                    .and_modify(|v| *v = &Value::Null)
                    .or_insert(row);
            }
        }
        // 单组导入时，登录态只加载了 auto 本身，实际可用模型仍以账号接口为准。
        let signed_in = groups.first().is_some_and(|g| g.models.is_some());
        let auto = full["auto_groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|&name| {
                !matches!(name, "" | "auto" | "all")
                    && (signed_in || groups.iter().any(|g| g.name == name))
            })
            .collect();
        Self { full, rows, auto }
    }

    fn enabled(&self, row: &Value, group: &str) -> bool {
        let visible = |name: &str| {
            self.full["usable_group"]
                .as_object()
                .is_none_or(|map| map.contains_key(name))
        };
        let allows = |name: &str| {
            visible(name)
                && row["enable_groups"]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|g| g == name || g == "all"))
        };
        if group == "auto" {
            self.auto.iter().any(|name| allows(name))
        } else {
            allows(group)
        }
    }
}

/// 只返回当前分组的普通单价。表达式、插件变体和动态选组都没有可直接套用的单价。
fn unit_prices(row: &Value, ratio: Option<f64>, unit: Option<f64>) -> Option<Value> {
    let ratio = ratio?;
    if (!row["billing_mode"].is_null()
        && !matches!(row["billing_mode"].as_str(), Some("" | "ratio")))
        || !row["billing_expr"].is_null()
        || !row["billing_plugin_variants"].is_null()
    {
        return None;
    }
    let scale = |a: f64, b: f64| {
        let n = a * b;
        (n.is_finite() && (n > 0. || a == 0. || b == 0.)).then_some(n)
    };
    match row["quota_type"].as_i64()? {
        0 => {
            let unit = unit.filter(|u| u.is_finite() && *u > 0.)?;
            let raw = scale(amount(&row["model_ratio"])?, ratio)?;
            let input = raw / unit;
            if !input.is_finite() || (raw > 0. && input == 0.) {
                return None;
            }
            let mut price = json!({"currency":"USD","billing_mode":"token","input_price":input});
            for (source, target) in [
                ("completion_ratio", "output_price"),
                ("cache_ratio", "cache_read_price"),
                ("create_cache_ratio", "cache_write_price"),
            ] {
                if let Some(n) = amount(&row[source]).and_then(|r| scale(input, r)) {
                    price[target] = json!(n);
                }
            }
            Some(price)
        }
        1 => {
            let per = scale(amount(&row["model_price"])?, ratio)?;
            Some(json!({"currency":"USD","billing_mode":"per_request","per_request_price":per}))
        }
        _ => None,
    }
}

// 一个供应商只有一套协议和一个模型列表。混合分组优先文本，其他协议仍可在广场查看，
// 不把图像、视频、向量或仅支持另一种协议的模型交给默认模型选择器。
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Kind {
    Responses,
    Claude,
    Gemini,
    Chat,
    Image,
    Video,
    Other,
}

impl Kind {
    fn routes(row: &Value, endpoints: &Value) -> Vec<Self> {
        let mut routes = Vec::new();
        for kind in row["supported_endpoint_types"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            // 自定义端点只匹配客户端原生支持的 POST 路径，绝不把上游的地址写入供应商。
            let route = match endpoints.get(kind) {
                Some(info) if info["method"] == "POST" => match info["path"].as_str() {
                    Some("/v1/responses") => Self::Responses,
                    Some("/v1/messages") => Self::Claude,
                    Some("/v1beta/models/{model}:generateContent") => Self::Gemini,
                    Some("/v1/chat/completions") => Self::Chat,
                    Some("/v1/images/generations") => Self::Image,
                    Some("/v1/videos") => Self::Video,
                    _ => continue,
                },
                Some(_) => continue,
                None => match kind {
                    "openai-response" => Self::Responses,
                    "anthropic" => Self::Claude,
                    "gemini" => Self::Gemini,
                    "openai" => Self::Chat,
                    "image-generation" => Self::Image,
                    "openai-video" => Self::Video,
                    _ => continue,
                },
            };
            // BA81 会为部分生图模型同时列出普通聊天端点。
            if matches!(route, Self::Image | Self::Video) {
                return vec![route];
            }
            if !routes.contains(&route) {
                routes.push(route);
            }
        }
        routes
    }

    fn platform(self) -> &'static str {
        match self {
            Self::Claude => "anthropic",
            Self::Gemini => "gemini",
            Self::Other => "newapi",
            _ => "openai",
        }
    }

    fn endpoint(self) -> Option<&'static str> {
        match self {
            Self::Responses => Some("openai-response"),
            Self::Claude => Some("anthropic"),
            Self::Gemini => Some("gemini"),
            Self::Chat => Some("openai"),
            Self::Image => Some("image-generation"),
            Self::Video => Some("openai-video"),
            Self::Other => None,
        }
    }

    fn apply(self, group: &mut Value, shared: &[Self]) {
        let (category, protocol, apps) = match self {
            Self::Responses => (
                "gpt",
                Some("openai-responses"),
                json!(["codex", "deepseek-harness", "gpt-native"]),
            ),
            Self::Claude => (
                "claude",
                Some("anthropic-messages"),
                json!(["claude", "deepseek-harness"]),
            ),
            Self::Gemini => (
                "gemini",
                Some("gemini-native"),
                json!(["gemini", "antigravity", "deepseek-harness"]),
            ),
            // 本机代理共用 OpenAI 的 /v1 根地址，不能把仅支持聊天的模型推荐给 Codex。
            Self::Chat => ("gpt", Some("openai-responses"), json!(["gpt-native"])),
            Self::Image => ("image_prompt", None, json!([])),
            Self::Video => ("media_coming_soon", None, json!([])),
            // 空组也可管理密钥。沿用工作台的 /v1 入口，但不填充任何参考模型。
            Self::Other => (
                "newapi",
                Some("openai-responses"),
                json!(["codex", "deepseek-harness", "gpt-native"]),
            ),
        };
        group["platform"] = json!(self.platform());
        group["adapterCategory"] = json!(category);
        group["protocol"] = json!(protocol);
        group["supportedAppTypes"] = apps;
        // 同个分组的所有客户端会共用一份模型列表，仅开放这些模型共同声明的额外协议。
        if let Some(apps) = group["supportedAppTypes"].as_array_mut() {
            if self == Self::Responses && shared.contains(&Self::Claude) {
                apps.push(json!("claude"));
            }
            if matches!(self, Self::Responses | Self::Claude) && shared.contains(&Self::Gemini) {
                apps.extend([json!("gemini"), json!("antigravity")]);
            }
        }
    }
}

impl Plaza<'_> {
    fn project(&self, group: Group, unit: Option<f64>) -> Value {
        let signed_in = group.models.is_some();
        let name = &group.name;
        let ratio = if name == "auto" {
            None
        } else {
            group
                .ratio
                .or_else(|| amount(&self.full["group_ratio"][name]))
        };
        let names = group.models.unwrap_or_else(|| {
            self.rows
                .iter()
                .filter(|(_, row)| self.enabled(row, name))
                .map(|(&name, _)| name.to_owned())
                .collect()
        });
        let mut primary = Kind::Other;
        let mut models = Vec::with_capacity(names.len());
        for model in names {
            let row = self
                .rows
                .get(model.as_str())
                .copied()
                .filter(|row| self.enabled(row, name))
                .unwrap_or(&Value::Null);
            let routes = Kind::routes(row, &self.full["supported_endpoint"]);
            let kind = routes.iter().copied().min().unwrap_or(Kind::Other);
            primary = primary.min(kind);
            // 旧广场的 pricing 固定标为人民币，不能将 BA81 的美元单价直接塞入该字段。
            let view = json!({"name":model,"platform":kind.platform(),"endpoint_type":kind.endpoint(),
                "pricing":null,"official_pricing":null,"newapi_pricing":unit_prices(row, ratio, unit)});
            models.push((routes, view));
        }
        let mut shared = vec![Kind::Claude, Kind::Gemini];
        let models: Vec<_> = models
            .into_iter()
            .map(|(routes, mut row)| {
                let compatible = routes.contains(&primary) && primary != Kind::Video;
                if compatible {
                    shared.retain(|route| routes.contains(route));
                }
                let allowed = signed_in && compatible;
                row["operating_access"] = json!({"allowed":allowed});
                row
            })
            .collect();
        let unsupported = primary == Kind::Other && !models.is_empty();
        let mut out = json!({
            "id":group.id,"name":name,"description":group.description,
            "status":if signed_in {"active"} else {"public"},
            "is_exclusive":false,"rate_multiplier":ratio,"models":models,
            "operating_access":{"allowed":signed_in && !unsupported}
        });
        if unsupported {
            out["operating_access"]["reason"] = json!("目录未提供可核实的兼容协议。");
        }
        primary.apply(&mut out, &shared);
        out
    }
}

async fn project(session: &Session<'_>, groups: Vec<Group>) -> Result<Vec<Value>> {
    if groups.is_empty() {
        session.check()?;
        return Ok(Vec::new());
    }
    let unit = if session.signed_in {
        Some(session.quota_unit()?)
    } else {
        None
    };
    let (models, pricing) = tokio::join!(
        load_models(session, groups),
        session.panel_full("GET", "pricing", &Value::Null)
    );
    let groups = models?;
    // 站长可能关闭广场或要求登录。价格不可读不改变账号授权，也不能回退到旧站目录。
    let full = match pricing {
        Ok(full) => full,
        Err(e) if matches!(e.status, 403 | 404) || !session.signed_in && e.status == 401 => {
            Value::Null
        }
        Err(e) => return Err(e),
    };
    let plaza = Plaza::new(&full, &groups);
    let result = groups.into_iter().map(|g| plaza.project(g, unit)).collect();
    session.check()?;
    Ok(result)
}

/// 导入或验证单把密钥只加载目标组的模型，不查询其他组的模型。
pub(crate) async fn group(session: &Session<'_>, id: i64) -> Result<Value> {
    let group = selected(session, id).await?;
    project(session, vec![group])
        .await?
        .pop()
        .ok_or_else(malformed)
}

pub(crate) async fn merged(session: &Session<'_>) -> Result<Vec<Value>> {
    let groups = if session.signed_in {
        authorized(session).await?
    } else {
        let data = session.panel("GET", "user/groups", &Value::Null).await?;
        directory(&data)?
    };
    project(session, groups).await
}
