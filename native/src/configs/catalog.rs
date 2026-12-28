use super::{
    distinct,
    files::{CATALOG, Paths, Plan, Policy, parse_json},
    names, no_change, str_field, strings, toml,
};
use crate::{
    Core, Error, Result,
    aggregation::{self, is_alias},
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const FALLBACK: [&str; 4] = [
    "gpt-6.3-astra",
    "gpt-6.2-astra",
    "gpt-6.2-sol",
    "gpt-6.1-terra",
];
const MISSING_ULTRA: &str =
    "未配置 UltraFast 专属供应商（Pro500 ultrafast），请先在 Phuket Switch 绑定 UltraFast 分组。";

pub(super) fn tier(fast: &Value) -> &'static str {
    match str_field(fast, "speedMode") {
        "fast" => "fast",
        "ultrafast" => "ultrafast",
        "standard" => "default",
        _ if fast["enabled"] != true => "default",
        _ if fast["serviceTier"] == "ultrafast" => "ultrafast",
        _ => "fast",
    }
}

pub(super) fn fast_for(core: &Core, p: &Value, fast: &Value) -> Result<Value> {
    let config = if fast.is_object() {
        fast.clone()
    } else if p["codexFastConfig"].is_object() {
        p["codexFastConfig"].clone()
    } else {
        core.db.get("fastMode")?
    };
    for (key, minimum) in [
        ("codexContextWindow", 32_000),
        ("codexAutoCompactTokenLimit", 16_000),
    ] {
        if !config[key].is_null()
            && !config[key]
                .as_u64()
                .is_some_and(|v| (minimum..=2_000_000).contains(&v))
        {
            return Err(Error::bad("Codex 上下文窗口或自动压缩阈值超出允许范围。"));
        }
    }
    if let (Some(ctx), Some(compact)) = (
        config["codexContextWindow"].as_u64(),
        config["codexAutoCompactTokenLimit"].as_u64(),
    ) && compact >= ctx
    {
        return Err(Error::bad("自动压缩阈值必须小于上下文窗口大小。"));
    }
    Ok(config)
}

fn virtual_base(model: &str) -> &str {
    model
        .strip_suffix("--ultrafast")
        .or_else(|| model.strip_suffix("--fast"))
        .unwrap_or(model)
}
fn native(model: &str) -> bool {
    virtual_base(model) == model && !is_alias(model)
}
fn speed_candidate(name: &str) -> bool {
    super::matches_re!(r"(?i)^gpt-[0-9]", name)
        && !super::matches_re!(
            r"(?i)gpt-image-|codex-auto-review|chat-latest|gpt-reserve|-fast$|--ultrafast$|^gpt-(?:5\.6|6)$",
            name
        )
}
fn astra(name: &str) -> bool {
    super::matches_re!(
        r"(?i)(?:^|[-_/:])astra(?:[-_]|$)",
        virtual_base(name.trim())
    )
}
fn extended(name: &str) -> bool {
    !super::matches_re!(r"(?i)image", name)
        && (astra(name) || super::matches_re!(r"(?i)^gpt-(?:[6-9]|\d{2,})(?:\.\d+)?(?:-|$)", name))
}

fn group(p: &Value, ultra: bool) -> bool {
    let id = p["phuketGroupId"].as_u64().or_else(|| p["id"].as_u64());
    let title = format!(
        "{} {}",
        str_field(p, "name"),
        str_field(p, "phuketGroupName")
    );
    if ultra {
        matches!(id, Some(153 | 154)) || super::matches_re!(r"(?i)ultra[-_\s]?fast", &title)
    } else {
        id == Some(155)
            || super::matches_re!(
                r"(?i)(?:^|[\s_-])only[-_\s]?astra(?:$|[\s_-])|仅\s*astra",
                &title
            )
    }
}

fn dedicated<'a>(all: &'a [Value], p: &'a Value, fast: &Value, ultra: bool) -> Option<&'a Value> {
    if !ultra && fast["routeAstraToOnlyAstra"] != true {
        return None;
    }
    let id = str_field(
        fast,
        if ultra {
            "ultraFastProviderId"
        } else {
            "astraOnlyProviderId"
        },
    );
    let candidates = || all.iter().filter(|p| p["protocol"] == "openai-responses");
    if !id.is_empty()
        && let Some(bound) = candidates().find(|p| p["id"] == id)
    {
        return Some(bound);
    }
    if p["protocol"] == "openai-responses" && group(p, ultra) {
        return Some(p);
    }
    candidates()
        .find(|p| matches!(str_field(p, "appType"), "codex" | "gpt-native") && group(p, ultra))
}

pub(super) struct Selection<'a> {
    pub target: &'a Value,
    pub fast: &'a Value,
    pub proxy: bool,
    ultra: Option<&'a Value>,
    only_astra: Option<&'a Value>,
}

impl<'a> Selection<'a> {
    pub fn new(
        all: &'a [Value],
        current: &'a Value,
        fast: &'a Value,
        proxy: bool,
        require_ultra: bool,
    ) -> Result<Self> {
        let ultra = dedicated(all, current, fast, true);
        let only_astra = dedicated(all, current, fast, false);
        let target = if !proxy && tier(fast) == "ultrafast" {
            if require_ultra && ultra.is_none() && !group(current, true) {
                return Err(Error::conflict(MISSING_ULTRA));
            }
            ultra.unwrap_or(current)
        } else {
            current
        };
        Ok(Self {
            target,
            fast,
            proxy,
            ultra,
            only_astra,
        })
    }

    fn mapped(&self, name: &str) -> Option<&'a str> {
        (tier(self.fast) == "fast" && self.fast["strategy"] != "tier_only")
            .then(|| self.fast["fastModelMap"][name].as_str())
            .flatten()
            .filter(|s| !s.is_empty() && !is_alias(s))
    }

    fn variants(&self) -> bool {
        self.proxy && self.fast["catalogSpeedVariants"] != false
    }

    pub fn model(&self, p: &Value, observed: &str) -> String {
        let current = str_field(p, "model");
        let preferred = if self.target["id"] == p["id"]
            || strings(&self.target["availableModels"]).any(|s| s == current)
        {
            current
        } else {
            str_field(self.target, "model")
        };
        let base = if !preferred.is_empty() {
            preferred
        } else if observed.is_empty() || is_alias(observed) {
            strings(&self.target["availableModels"])
                .find(|s| native(s) && !s.is_empty())
                .unwrap_or(FALLBACK[0])
        } else {
            self.fast["fastModelMap"]
                .as_object()
                .and_then(|m| m.iter().find(|(_, v)| *v == observed))
                .map_or(observed, |(k, _)| k.as_str())
        };
        let selected = self.mapped(base).unwrap_or(base);
        if self.variants() {
            selected
        } else {
            virtual_base(selected)
        }
        .to_owned()
    }
}

pub(crate) fn sorted<'a>(models: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    use std::cmp::Reverse;
    let mut list = distinct(models);
    list.sort_by_cached_key(|name| {
        let (slug, date) = name
            .rsplit_once('-')
            .filter(|(_, d)| d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()))
            .unwrap_or((name, ""));
        let versions: Vec<u64> = slug
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().unwrap_or(u64::MAX))
            .collect();
        let variant = if super::matches_re!(r"(?i)-astra(?:-|$)", slug) {
            2
        } else if super::matches_re!(r"(?i)-terra(?:-|$)", slug) {
            1
        } else {
            0
        };
        (
            Reverse((versions, variant, date)),
            name.to_ascii_lowercase(),
        )
    });
    list
}

fn route_slugs(routes: &Value) -> Vec<&str> {
    distinct(
        routes
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["enabled"] == true && r["sourceClient"] == "codex")
            .filter_map(|r| r["sourceModel"].as_str())
            .filter(|m| *m != "*" && native(m)),
    )
}

fn levels(name: &str, source: &Value) -> Value {
    let old = source.as_array().filter(|v| {
        v.iter()
            .all(|e| e["effort"].is_string() && e["description"].is_string())
    });
    if !extended(name) {
        return old.map_or_else(||json!([{"effort":"low","description":"low"},{"effort":"medium","description":"medium"},{"effort":"high","description":"high"}]), |v| Value::Array(v.clone()));
    }
    let supported = [
        ("low", "Fast responses with lighter reasoning"),
        (
            "medium",
            "Balances speed and reasoning depth for everyday tasks",
        ),
        ("high", "Greater reasoning depth for complex problems"),
        ("xhigh", "Extra high reasoning depth for complex problems"),
        ("max", "Maximum reasoning depth for the hardest problems"),
        ("ultra", "Ultra reasoning depth"),
        (
            "persistent",
            "Persistent extended reasoning depth for the most demanding tasks",
        ),
    ];
    let old = old.map(Vec::as_slice).unwrap_or_default();
    let mut result: Vec<Value> = supported
        .iter()
        .map(|(effort, description)| {
            old.iter()
                .find(|e| e["effort"] == *effort)
                .cloned()
                .unwrap_or_else(|| json!({"effort":effort,"description":description}))
        })
        .collect();
    result.extend(
        old.iter()
            .filter(|e| !supported.iter().any(|(k, _)| e["effort"] == *k))
            .cloned(),
    );
    Value::Array(result)
}

fn model_entry(
    slug: &str,
    priority: usize,
    existing: Option<&Value>,
    routed: bool,
    fast: &Value,
) -> Value {
    let source = existing.unwrap_or(&Value::Null);
    let default_ctx = if routed && existing.is_none() {
        200_000
    } else if super::matches_re!(r"(?i)^gpt-6\.3(?:-|$)", slug) {
        1_050_000
    } else {
        272_000
    };
    let mut ctx = source["context_window"].as_u64().unwrap_or(default_ctx);
    let mut max = source["max_context_window"].as_u64().unwrap_or(ctx);
    let mut compact = source["auto_compact_token_limit"]
        .as_u64()
        .filter(|v| *v > 0);
    if routed {
        ctx = ctx.max(200_000);
        max = max.max(ctx);
    }
    if !super::matches_re!(r"(?i)image", slug) {
        let compact_override = fast["codexAutoCompactTokenLimit"].as_u64();
        if let Some(size) = fast["codexContextWindow"].as_u64() {
            ctx = size;
            max = max.max(size);
            compact = compact_override
                .or_else(|| compact.map(|c| if c >= ctx { ctx * 9 / 10 } else { c }));
        } else if let Some(v) = compact_override {
            compact = Some(v.min(ctx.saturating_sub(1).max(16_000)));
        }
    }
    let mut entry = json!({
        "slug":slug,"display_name":slug,"description":slug,"priority":priority,"visibility":"list",
        "supported_in_api":true,"shell_type":"shell_command","default_reasoning_level":"high",
        "supported_reasoning_levels":levels(slug,&source["supported_reasoning_levels"]),
        "base_instructions":"You are Codex, a coding agent. You and the user share the same workspace and collaborate to achieve the user's goals.",
        "supports_reasoning_summaries":true,"default_reasoning_summary":"none","support_verbosity":false,
        "truncation_policy":{"mode":"bytes","limit":10000},"supports_parallel_tool_calls":false,
        "experimental_supported_tools":[],"input_modalities":["text","image"],"context_window":ctx,
        "max_context_window":max,"effective_context_window_percent":95,"supports_image_detail_original":false,
        "supports_search_tool":false,"additional_speed_tiers":[],"service_tiers":[],"default_service_tier":null,
        "availability_nux":null,"upgrade":null
    });
    // 只继承符合 Codex ModelInfo 类型的元数据，清除旧目录扩展和过期路由标记。
    for (key, value) in entry.as_object_mut().unwrap() {
        let Some(prev) = source.get(key) else {
            continue;
        };
        let keep = match key.as_str() {
            "slug"
            | "priority"
            | "context_window"
            | "max_context_window"
            | "supported_reasoning_levels" => false,
            "experimental_supported_tools" | "input_modalities" | "additional_speed_tiers" => prev
                .as_array()
                .is_some_and(|v| v.iter().all(Value::is_string)),
            "service_tiers" => prev
                .as_array()
                .is_some_and(|v| v.iter().all(Value::is_object)),
            "truncation_policy" => prev["mode"].is_string() && prev["limit"].is_number(),
            "availability_nux" | "upgrade" | "default_service_tier" => true,
            _ => std::mem::discriminant(value) == std::mem::discriminant(prev),
        };
        if keep {
            *value = prev.clone();
        }
    }
    if let Some(n) = compact {
        entry["auto_compact_token_limit"] = json!(n);
    }
    let mut modalities = distinct(strings(&entry["input_modalities"]).filter(|s| *s != "video"));
    if extended(slug) && !modalities.contains(&"audio") {
        modalities.push("audio");
    }
    entry["input_modalities"] = json!(modalities);
    if routed {
        entry["visibility"] = json!("list");
        entry["supported_in_api"] = json!(true);
    } else if super::matches_re!(r"(?i)^(?:gpt-|codex(?:-|$)|o[1-9](?:-|$))", slug)
        && !super::matches_re!(r"(?i)^gpt-image-", slug)
    {
        entry["additional_speed_tiers"] = json!(["fast", "ultrafast"]);
        entry["service_tiers"] = json!([
            {"id":"priority","name":"Fast","description":"普通分组 Fast 加速（service_tier=priority）"},
            {"id":"ultrafast","name":"Ultrafast","description":"UltraFast 极速（自动路由至 Pro500 ultrafast 分组）"}
        ]);
        entry["default_service_tier"] = Value::Null;
    }
    entry
}

fn speed_entry(base: &Value, priority: usize, ultra: bool) -> Value {
    let mut entry = base.clone();
    let model = str_field(base, "slug");
    let (mode, display, description) = if ultra {
        (
            "ultrafast",
            "⚡⚡ UltraFast",
            "Pro500 ultrafast 专属极速通道（免登录直选）",
        )
    } else {
        ("fast", "⚡ Fast", "普通分组 Fast 加速（免登录直选）")
    };
    entry["priority"] = json!(priority);
    entry["slug"] = json!(format!("{model}--{mode}"));
    entry["visibility"] = json!("list");
    entry["supported_in_api"] = json!(true);
    entry["display_name"] = json!(format!("{model} {display}"));
    entry["description"] = json!(description);
    entry
}

const GROUP_LABEL: &str = "Phuket Switch 聚合 · ";

// 主线路保留普通 slug。只清理 Switch 写入的来源标注，不按分隔符猜测用户自定义的名称。
fn clear_group_label(entry: &mut Value) -> bool {
    let Some(label) = str_field(entry, "description").strip_prefix(GROUP_LABEL) else {
        return false;
    };
    if entry["display_name"] == label {
        entry["display_name"] = entry["slug"].clone();
    }
    entry["description"] = entry["slug"].clone();
    true
}

/// 聚合与普通路由的模型来源互斥。能力按真实模型推导，提交给 Codex 的 slug 才是本地 ID。
pub(super) fn build_aggregate(
    core: &Core,
    plan: &mut Plan,
    rows: &[Value],
    fast: &Value,
) -> Result<()> {
    let file = Paths::new(core).catalog;
    let mut doc = match plan.read(core, &file)? {
        Some(raw) => parse_json(Some(raw))?,
        None => json!({"version":4, "models":[]}),
    };
    let existing = doc["models"]
        .as_array()
        .ok_or_else(|| Error::conflict("原模型目录没有 models 数组，未覆盖。"))?;
    let meta: HashMap<_, _> = existing
        .iter()
        .map(|item| (str_field(item, "slug"), item))
        .collect();
    let mut models = Vec::with_capacity(rows.len());
    for row in rows {
        let id = str_field(row, "id");
        let mut entry = model_entry(
            str_field(row, "model"),
            models.len() + 1,
            meta.get(id).copied(),
            false,
            fast,
        );
        entry["slug"] = row["id"].clone();
        entry["visibility"] = json!("list");
        entry["supported_in_api"] = json!(true);
        // 聚合模型的目标唯一，不展示必须改走其他供应商的速度档位。
        if let Some(tiers) = entry["additional_speed_tiers"].as_array_mut() {
            tiers.retain(|v| v != "ultrafast");
        }
        if let Some(tiers) = entry["service_tiers"].as_array_mut() {
            tiers.retain(|v| v["id"] != "ultrafast");
        }
        if entry["default_service_tier"] == "ultrafast" {
            entry["default_service_tier"] = Value::Null;
        }
        entry["display_name"] = row["displayName"].clone();
        entry["description"] = json!(format!("{GROUP_LABEL}{}", str_field(row, "displayName")));
        models.push(entry);
    }
    doc["models"] = Value::Array(models);
    plan.put_json(core, &file, &doc)
}

/// 切回官方时只清理 Switch 保留的别名，不修改用户原有的其他目录文件。
pub(super) fn remove_aliases(core: &Core, plan: &mut Plan) -> Result<()> {
    let file = Paths::new(core).catalog;
    let Some(raw) = plan.read(core, &file)? else {
        return Ok(());
    };
    let mut doc = parse_json(Some(raw))?;
    if let Some(entries) = doc["models"].as_array_mut() {
        let before = entries.len();
        entries.retain(|row| !is_alias(str_field(row, "slug")));
        let mut changed = entries.len() != before;
        for entry in entries {
            changed |= clear_group_label(entry);
        }
        if changed {
            plan.put_json(core, &file, &doc)?;
        }
    }
    Ok(())
}

pub(super) fn build(
    core: &Core,
    plan: &mut Plan,
    selection: &Selection<'_>,
    include_routes: bool,
    track_routes: bool,
    proposed: Option<&Value>,
) -> Result<()> {
    let file = Paths::new(core).catalog;
    let mut docs = Vec::new();
    for path in [
        file.clone(),
        file.with_file_name("cc-switch-model-catalog.json"),
        file.with_file_name("model-catalog-6.1-sol.json"),
    ] {
        let Some(text) = plan.read(core, &path)? else {
            continue;
        };
        let mut doc = parse_json(Some(text))?;
        if !doc["models"].is_array() {
            return Err(Error::conflict("原模型目录没有 models 数组，未覆盖。"));
        }
        if path == file {
            for entry in doc["models"].as_array_mut().unwrap() {
                clear_group_label(entry);
            }
        }
        docs.push(doc);
    }
    let routes = match proposed {
        Some(v) => v.clone(),
        None => core.db.get("modelRoutes")?,
    };
    let previous = core.db.get("codexCatalogRouteSlugs")?;
    let routed = route_slugs(&routes);
    let routed_set: HashSet<_> = routed.iter().copied().collect();
    let known: HashSet<_> = strings(&previous)
        .chain(
            routes
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| r["sourceClient"] == "codex")
                .filter_map(|r| r["sourceModel"].as_str()),
        )
        .collect();
    let mut meta = HashMap::new();
    let mut ordered = Vec::new();
    for doc in &docs {
        for m in doc["models"].as_array().unwrap() {
            let slug = str_field(m, "slug");
            if !slug.is_empty() && !meta.contains_key(slug) {
                meta.insert(slug, m);
                if !known.contains(slug) && m["phuket_switch_route"] != true {
                    ordered.push(slug);
                }
            }
        }
    }
    let p = selection.target;
    let mut bases = distinct(
        std::iter::once(str_field(p, "model"))
            .chain(sorted(strings(&p["availableModels"])))
            .filter(|m| native(m)),
    );
    if bases.is_empty() {
        bases.extend(ordered);
        bases.extend(FALLBACK);
    }
    if selection.proxy
        && let Some(only) = selection.only_astra
    {
        bases.extend(sorted(names(only).into_iter().filter(|n| astra(n))));
    }
    let mut bases = distinct(bases.into_iter().filter(|m| native(m)));
    let extra: Vec<_> = bases
        .iter()
        .filter_map(|base| selection.mapped(base))
        .filter(|m| native(m))
        .collect();
    bases.extend(extra);
    bases = if selection.variants() {
        sorted(bases)
    } else {
        distinct(bases)
    };
    let ultra_models = selection
        .ultra
        .map(|u| {
            let available = sorted(strings(&u["availableModels"]));
            if available.is_empty() {
                names(u)
            } else {
                available
            }
        })
        .unwrap_or_default();
    let ultra_set: HashSet<_> = ultra_models.iter().copied().collect();
    let mut models = Vec::new();
    let include = |name: &str| !include_routes || !routed_set.contains(name);
    for &name in &bases {
        if !include(name) {
            continue;
        }
        let entry = model_entry(
            name,
            models.len() + 1,
            meta.get(name).copied(),
            false,
            selection.fast,
        );
        models.push(entry);
        if selection.variants() && speed_candidate(name) {
            let i = models.len() - 1;
            models.push(speed_entry(&models[i], models.len() + 1, false));
            if selection.ultra.is_some() && (ultra_set.is_empty() || ultra_set.contains(name)) {
                models.push(speed_entry(&models[i], models.len() + 1, true));
            }
        }
    }
    if selection.variants() {
        let set: HashSet<_> = bases.into_iter().collect();
        for name in ultra_models {
            if include(name) && !set.contains(name) && speed_candidate(name) {
                let entry = model_entry(
                    name,
                    models.len() + 1,
                    meta.get(name).copied(),
                    false,
                    selection.fast,
                );
                models.push(speed_entry(&entry, models.len() + 1, true));
            }
        }
    }
    if include_routes {
        let priority = (models.len() + 1).max(1000);
        for (index, &name) in routed.iter().enumerate() {
            models.push(model_entry(
                name,
                priority + index,
                meta.get(name).copied(),
                true,
                selection.fast,
            ));
        }
    }
    let mut base = docs
        .into_iter()
        .next()
        .unwrap_or_else(|| json!({"version":4}));
    base["models"] = Value::Array(models);
    plan.put_json(core, &file, &base)?;
    if track_routes {
        plan.state.push((
            "codexCatalogRouteSlugs",
            if include_routes {
                json!(routed)
            } else {
                json!([])
            },
        ));
    }
    Ok(())
}

pub fn catalog(core: &Core, sync: bool) -> Result<Value> {
    catalog_with_routes(core, sync, None)
}

// 用待生效规则计算模型目录，文件与路由一次提交。目录校验未通过时不能先启用路由。
pub(crate) fn catalog_with_routes(
    core: &Core,
    sync: bool,
    proposed: Option<&Value>,
) -> Result<Value> {
    let _lock = core.configs.0.lock();
    let proxy = core.db.get("proxyTakeover")?["codex"] == true;
    if sync && !proxy {
        return Err(Error::conflict(
            "请先在「本地代理 → 代理与接管」开启 Codex 代理接管，再同步跨协议模型到 Codex 目录。",
        ));
    }
    let mut plan = Plan::default();
    if let Some(p) = core.db.current("codex")? {
        let fast = fast_for(core, &p, &Value::Null)?;
        let all = core.db.snapshot()?;
        if let Some(group) = aggregation::active(core, "codex", &all, &p)? {
            build_aggregate(core, &mut plan, &group.models, &fast)?;
            plan.expected = Some(all);
            plan.warnings
                .push("当前是聚合模式。已保留路由设置，切回路由模式后才使用路由目录。");
        } else {
            let selection = Selection::new(&all, &p, &fast, proxy, false)?;
            build(core, &mut plan, &selection, sync, true, proposed)?;
        }
        if let Some(rules) = proposed {
            plan.state.push(("modelRoutes", rules.clone()));
        }
    } else if sync {
        return Err(Error::conflict("同步模型目录前请先选择 Codex 供应商。"));
    } else {
        plan.state.push(("codexCatalogRouteSlugs", json!([])));
    }
    plan.state.push(("codexIncludeRoutedModels", json!(sync)));
    plan.commit(
        core,
        "codex",
        if sync {
            "同步路由模型到 Codex 目录"
        } else {
            "从 Codex 目录移除路由模型"
        },
        Policy::default(),
    )
}

/// 刷新只同步已管理的模型字段，不重新接管、替换登录或更改其他客户端的连接地址。
pub fn refresh_catalog(core: &Core, updated_ids: &[String]) -> Result<Value> {
    refresh_menus(core, updated_ids, false)
}

pub(crate) fn refresh_menus(
    core: &Core,
    updated_ids: &[String],
    aggregates_only: bool,
) -> Result<Value> {
    if updated_ids.is_empty() {
        return Ok(no_change());
    }
    let _lock = core.configs.0.lock();
    let all = core.db.snapshot()?;
    let takeover = core.db.get("proxyTakeover")?;
    let groups = core.db.get("connectionAggregates")?;
    let paths = Paths::new(core);
    let mut plan = Plan::default();
    let mut client = "codex";
    for app in super::APPS {
        if !super::connection::grouped(&takeover, &groups, app)
            || !strings(&groups[app]).any(|id| updated_ids.iter().any(|updated| updated == id))
        {
            continue;
        }
        let p = super::connection::selected(&all, app)
            .ok_or_else(|| Error::conflict("聚合主线路已失效，请重新选择成员。"))?;
        let group = aggregation::active(core, app, &all, p)?
            .ok_or_else(|| Error::conflict("聚合模式已变化，请重新刷新。"))?;
        let root = core.proxy_root(app);
        let target = super::connection::Target::new(p, root.as_deref(), Some(&group))?;
        client = app;
        match app {
            "codex" => {
                let raw = plan.read(core, &paths.codex)?.unwrap_or_default();
                let doc = toml::parse(raw)?;
                let custom = &doc["model_providers"]["custom"];
                if doc["model_provider"] != "custom"
                    || doc["model_catalog_json"] != CATALOG
                    || !super::live::at_proxy(
                        app,
                        str_field(custom, "base_url"),
                        &core.db.get("proxySettings")?,
                    )
                {
                    return Err(Error::conflict(
                        "Codex 的原线路已在外部更改，请先确认连接模式。",
                    ));
                }
                if !group.models.iter().any(|m| m["id"] == doc["model"]) {
                    let next = toml::update(raw, &[], &json!({"model":target.default_model()}))?;
                    if str_field(p, "model").is_empty() {
                        super::connection::model_preference(
                            core,
                            &mut plan,
                            target,
                            "model",
                            doc.get("model"),
                            Some(target.default_model()),
                        )?;
                    }
                    plan.put(core, &paths.codex, next)?;
                }
                build_aggregate(
                    core,
                    &mut plan,
                    &group.models,
                    &fast_for(core, p, &Value::Null)?,
                )?;
            }
            "claude" => super::claude::refresh(core, &paths, &mut plan, target)?,
            "deepseek-harness" => super::dsh::refresh(core, &paths, &mut plan, target)?,
            "antigravity" | "gemini" => super::google::refresh(core, &paths, &mut plan, target)?,
            _ => {}
        }
    }
    if !aggregates_only
        && !super::connection::grouped(&takeover, &groups, "codex")
        && let Some(p) = super::connection::selected(&all, "codex")
    {
        let fast = fast_for(core, p, &Value::Null)?;
        let proxy = takeover["codex"] == true;
        let selection = Selection::new(&all, p, &fast, proxy, false)?;
        if [Some(p), selection.ultra, selection.only_astra]
            .into_iter()
            .flatten()
            .any(|p| updated_ids.iter().any(|id| p["id"] == *id))
            && (plan.read(core, &paths.catalog)?.is_some()
                || toml::parse(plan.read(core, &paths.codex)?.unwrap_or_default())
                    .is_ok_and(|doc| doc["model_catalog_json"] == CATALOG))
        {
            let routed = proxy && core.db.get("codexIncludeRoutedModels")? == true;
            build(core, &mut plan, &selection, routed, false, None)?;
        }
    }
    // 一个供应商可同时属于多个客户端，所有相关菜单共用一份可回退的计划。
    plan.expected = Some(all);
    plan.commit(
        core,
        client,
        "刷新客户端模型目录",
        Policy {
            skip_backup: true,
            ..Policy::default()
        },
    )
}
