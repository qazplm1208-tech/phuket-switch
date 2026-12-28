//! 本机聚合目录。只公开可展示字段，转发时始终回到本轮的供应商快照。
use crate::{
    Core, Error, Result, canonical,
    proxy::{CLAUDE, DSH, GOOGLE, OPENAI, speed},
};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Weak},
};
use url::Url;

#[derive(Clone, Debug, Default)]
pub(crate) struct Catalog {
    pub providers: Vec<Value>,
    pub provider_ids: Vec<String>,
    pub models: Vec<Value>,
    rows: HashMap<String, usize>,
}

fn text<'a>(p: &'a Value, key: &str) -> &'a str {
    p[key].as_str().unwrap_or_default()
}

// 标记只用于拒绝过期别名，不能从名称反解供应商或绕过当前目录校验。
const PREFIX: &str = "pks-ag-";
pub(crate) fn is_alias(model: &str) -> bool {
    model.split('/').any(|part| {
        part.trim()
            .get(..PREFIX.len())
            .is_some_and(|v| v.eq_ignore_ascii_case(PREFIX))
    })
}

fn visible(value: &str, secrets: &[&str]) -> bool {
    !value.is_empty()
        && !value.chars().any(char::is_control)
        && !value.contains("://")
        && !secrets
            .iter()
            .any(|&key| value == key || key.len() >= 8 && value.contains(key))
        && crate::redact(value) == value
}

// Responses 和 Messages 的 vendor/model 只还原到 JSON，绝不用作 URL。
// Gemini 只能有一个路径段。媒体、嵌入和本地速度后缀均不可作为文本模型。
fn usable(name: &str, google: bool, secrets: &[&str]) -> bool {
    static OTHER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)image|video|audio|(?:^|[._-])(?:sora\d*|veo\d*|dall-?e\d*|flux\d*|midjourney|kling|whisper|tts|stt|asr|transcribe|realtime|live|music|speech|embed(?:ding)?s?\d*|rerank(?:er)?|moderation|ocr)(?:$|[._-])|^(?:auto|default)$|--(?:ultrafast|fast)$").unwrap()
    });
    crate::api::model_slug(name)
        && !name.contains([':', '@'])
        && (!name.contains('/')
            || !google
                && name.split_once('/').is_some_and(|(vendor, model)| {
                    !vendor.ends_with('.') && !model.contains('/') && crate::api::model_slug(model)
                }))
        && !name.contains("..")
        && !is_alias(name)
        && !OTHER.is_match(name.rsplit('/').next().unwrap_or(name))
        && visible(name, secrets)
}

fn compatible(app: &str, current: &Value, p: &Value) -> bool {
    let source = canonical(text(p, "appType"));
    let protocol = text(p, "protocol");
    if !crate::APPS.contains(&source)
        || !matches!(protocol, OPENAI | CLAUDE | GOOGLE)
        || (source != DSH && protocol != crate::protocol_for(source))
    {
        return false;
    }
    match app {
        "codex" | "claude" => {
            matches!(protocol, OPENAI | CLAUDE)
                && !(source == DSH && protocol == OPENAI && crate::configs::domestic(p))
        }
        "gemini" | "antigravity" => protocol == GOOGLE,
        DSH => {
            current["protocol"] == protocol
                && (protocol != OPENAI
                    || crate::configs::domestic(current) == crate::configs::domestic(p))
        }
        _ => false,
    }
}

fn configured(p: &Value) -> bool {
    let key = text(p, "apiKey");
    let base = text(p, "baseUrl");
    let group = format!(
        "{} {}",
        text(p, "phuketPlatform"),
        text(p, "phuketGroupName")
    )
    .to_ascii_lowercase();
    p["enabled"] != false
        && p["disabled"] != true
        && !matches!(p["phuketGroupId"].as_u64(), Some(32 | 129))
        && !["生图", "视频", "image", "video"]
            .iter()
            .any(|word| group.contains(word))
        && !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_graphic())
        && !key.contains("...")
        && !key.contains("**")
        && !base.contains('\\')
        && !base.chars().any(|c| c.is_control() || c.is_whitespace())
        && Url::parse(base).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
}

// 不用显示名、顺序、当前状态或凭据作为别名的一部分。改名、轮换密钥不改变
// 选择；改地址、组号、协议或新增截断后同名的长模型不会把旧选择重绑。
fn provider_tag(app: &str, p: &Value) -> [u8; 32] {
    let mut hash = Sha256::new();
    let _ = serde_json::to_writer(
        &mut hash,
        &(
            app,
            &p["id"],
            &p["appType"],
            &p["protocol"],
            &p["phuketGroupId"],
            text(p, "baseUrl").trim_end_matches('/'),
        ),
    );
    hash.finalize().into()
}

fn alias(app: &str, tag: &[u8; 32], short: &str, model: &str) -> String {
    let hash = Sha256::new()
        .chain_update(tag)
        .chain_update(model)
        .finalize();
    // Claude Code 按 ID 筛选模型；标识表明这是 Claude 网关，不冒充供应商模型。
    let gateway = if app == "claude" { "claude-" } else { "" };
    let slug = model[..model.len().min(30 - gateway.len())]
        .to_ascii_lowercase()
        .replace(['_', '.', '/'], "-");
    format!(
        "{PREFIX}{gateway}{short}-{slug}-{}",
        hex::encode(&hash[..8])
    )
}

impl Catalog {
    // 必须整串精确命中，不能按后缀猜测模型、按显示名或优先级猜测供应商。
    pub(crate) fn resolve(&self, all: &[Value], model: &str) -> Result<(usize, String)> {
        let row = self
            .rows
            .get(model)
            .and_then(|i| self.models.get(*i))
            .ok_or_else(|| Error::bad("模型不在当前聚合目录中，请刷新后重新选择。"))?;
        let index = all
            .iter()
            .position(|p| p["id"] == row["providerId"])
            .ok_or_else(|| Error::conflict("聚合供应商已变更，请刷新后重试。"))?;
        Ok((index, text(row, "model").to_owned()))
    }
}

pub(crate) fn file_target<'a>(
    core: &Core,
    all: &'a [Value],
    dsh: bool,
    hint: &str,
) -> Result<Option<(&'a Value, String)>> {
    let app = if dsh { DSH } else { "codex" };
    let current = all
        .iter()
        .find(|p| p["appType"] == app && p["isCurrent"] == true)
        .unwrap_or(&Value::Null);
    let Some(group) = active(core, app, all, current)? else {
        if is_alias(hint) {
            return Err(Error::bad("文件请求的聚合模型已失效，请重新选择。"));
        }
        return Ok(None);
    };
    let (p, model) = if hint.is_empty() {
        (current, String::new())
    } else {
        let (index, model) = group.resolve(all, hint)?;
        (&all[index], model)
    };
    if p["protocol"] != OPENAI {
        return Err(Error::bad("文件接口仅支持 OpenAI 供应商。"));
    }
    Ok(Some((p, model)))
}

pub(crate) fn catalog(
    app: &str,
    all: &[Value],
    current: &Value,
    ids: Option<&[String]>,
) -> Result<Catalog> {
    let app = canonical(app);
    if !matches!(app, "codex" | "claude" | "gemini" | "antigravity" | DSH) {
        return Err(Error::bad("该客户端不能设置聚合模式。"));
    }
    let primary = text(current, "id");
    let requested = ids.map(|values| values.iter().map(String::as_str).collect::<HashSet<_>>());
    if let (Some(ids), Some(set)) = (ids, &requested)
        && (set.len() != ids.len() || primary.is_empty() || !set.contains(primary))
    {
        return Err(Error::bad("聚合成员不能重复，且必须包含当前供应商。"));
    }
    let secrets: Vec<_> = all
        .iter()
        .map(|p| text(p, "apiKey"))
        .filter(|s| !s.is_empty())
        .collect();
    let mut out = Catalog::default();
    let mut known = HashSet::new();
    let mut order: Vec<_> = all.iter().collect();
    order.sort_by_key(|p| (p["id"] != primary, canonical(text(p, "appType")) != app));
    // 按全部可选来源判断是否同名，而非只看已勾选成员。取消勾选、搜索或切换主线
    // 时短编号保持不变；编号不含凭据，只作目视核对，不用于反查或转发。
    let mut choices = Vec::new();
    let mut label_counts = HashMap::new();
    for p in order {
        let id = text(p, "id");
        if id.is_empty() || !known.insert(id) {
            return Err(Error::conflict("供应商编号缺失或重复，请检查配置。"));
        }
        let main = id == primary;
        let same = canonical(text(p, "appType")) == app;
        if (main && !same)
            || !compatible(app, current, p)
            || !configured(p)
            || !visible(id, &secrets)
        {
            continue;
        }
        let fast = &current["codexFastConfig"];
        let only = speed::only_astra(p) || fast["astraOnlyProviderId"] == id;
        let ultra = speed::ultra(p) || fast["ultraFastProviderId"] == id;
        if (only || ultra) && (only && ultra || app != "codex" || p["protocol"] != OPENAI) {
            continue;
        }
        let mut seen = HashSet::new();
        let mut names = Vec::new();
        let maps = ["defaultModel", "opus", "sonnet", "haiku"]
            .into_iter()
            .filter(|_| p["protocol"] == CLAUDE)
            .map(|k| &p["claudeModelMap"][k]);
        let available = p["availableModels"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        for name in std::iter::once(&p["model"])
            .chain(available)
            .chain(maps)
            .filter_map(Value::as_str)
        {
            let name = if p["protocol"] == GOOGLE {
                name.strip_prefix("models/").unwrap_or(name)
            } else {
                name
            };
            if seen.insert(name)
                && usable(name, p["protocol"] == GOOGLE, &secrets)
                && (!only || speed::astra(name))
                && (!ultra
                    || speed::variant(name)
                        && (available.is_empty() || available.iter().any(|v| v == name)))
            {
                names.push(name);
            }
        }
        if names.is_empty() {
            continue;
        }
        let label = text(p, "name").trim();
        let label = if visible(label, &secrets) {
            label
        } else {
            "自定义供应商"
        };
        let normalized = label.to_lowercase();
        *label_counts.entry(normalized.clone()).or_insert(0usize) += 1;
        let select = requested
            .as_ref()
            .map_or(main || same && !only && !ultra, |set| set.contains(id));
        choices.push((p, label, normalized, names, select));
    }
    let mut displayed = HashSet::new();
    for (p, label, normalized, names, select) in choices {
        let id = text(p, "id");
        let main = id == primary;
        let tag = provider_tag(app, p);
        let short = hex::encode(&tag[..4]);
        let (source_tag, caption) = if label_counts[&normalized] > 1 {
            (short.as_str(), format!("{label} [{short}]"))
        } else {
            ("", label.to_owned())
        };
        if !displayed.insert(caption.to_lowercase()) {
            return Err(Error::conflict(
                "聚合来源的显示标识冲突，请修改其中一个供应商名称。",
            ));
        }
        out.providers.push(
            json!({"id":id,"name":label,"sourceTag":source_tag,"appType":p["appType"],
            "protocol":p["protocol"],"modelCount":names.len()}),
        );
        if !select || (!main && out.provider_ids.is_empty()) {
            continue;
        }
        out.provider_ids.push(id.to_owned());
        for model in names {
            let native_name = app != "claude" || {
                let name = model.to_ascii_lowercase();
                name.contains("claude") || name.contains("anthropic")
            };
            let local = if main && native_name && !model.contains('/') {
                model.to_owned()
            } else {
                alias(app, &tag, &short, model)
            };
            if main && local != model {
                out.rows.insert(model.to_owned(), out.models.len());
            }
            if out.rows.insert(local.clone(), out.models.len()).is_some() {
                return Err(Error::conflict(
                    "聚合目录存在同名标识，请调整供应商后重试。",
                ));
            }
            out.models.push(
                json!({"id":local,"model":model,"providerId":id, "sourceTag":source_tag,
                "providerName":label,"displayName":format!("{model} · {caption}")}),
            );
        }
    }
    if ids.is_some_and(|ids| ids.len() != out.provider_ids.len()) {
        return Err(Error::bad(
            "所选聚合成员已失效、没有文本模型或协议不兼容，请重新选择。",
        ));
    }
    Ok(out)
}

pub(crate) fn active(
    core: &Core,
    app: &str,
    all: &[Value],
    current: &Value,
) -> Result<Option<Catalog>> {
    selected(core, app)?
        .map(|ids| catalog(app, all, current, Some(&ids)))
        .transpose()
}

fn selected(core: &Core, app: &str) -> Result<Option<Vec<String>>> {
    let app = canonical(app);
    if core.db.get("proxyTakeover")?[app] != true {
        return Ok(None);
    }
    let groups = core.db.get("connectionAggregates")?;
    let Some(group) = groups.get(app) else {
        return Ok(None);
    };
    let ids: Vec<String> = serde_json::from_value(group.clone())
        .map_err(|_| Error::bad("聚合成员配置无效，请重新选择。"))?;
    Ok((!ids.is_empty()).then_some(ids))
}

// 对同一客户端只保留最后一次目录，不延长含凭据快照的生命周期。
// 更换主供应商、修改模型或轮换密钥会换掉数据库快照；勾选变化另按成员校验。
struct Entry {
    snapshot: Weak<Vec<Value>>,
    ids: Vec<String>,
    catalog: Arc<Catalog>,
}

#[derive(Default)]
pub(crate) struct CatalogCache(parking_lot::Mutex<HashMap<&'static str, Entry>>);

impl CatalogCache {
    pub(crate) fn get(
        &self,
        core: &Core,
        app: &'static str,
        all: &Arc<Vec<Value>>,
        current: &Value,
    ) -> Result<Option<Arc<Catalog>>> {
        let app = canonical(app);
        let Some(ids) = selected(core, app)? else {
            self.0.lock().remove(app);
            return Ok(None);
        };
        let snapshot = Arc::downgrade(all);
        if let Some(entry) = self.0.lock().get(app)
            && entry.snapshot.ptr_eq(&snapshot)
            && entry.ids == ids
        {
            return Ok(Some(entry.catalog.clone()));
        }
        // 可能有数千项，构造时不占用其他客户端的锁。
        let catalog = Arc::new(catalog(app, all, current, Some(&ids))?);
        self.0.lock().insert(
            app,
            Entry {
                snapshot,
                ids,
                catalog: catalog.clone(),
            },
        );
        Ok(Some(catalog))
    }
}

#[cfg(test)]
mod tests;
