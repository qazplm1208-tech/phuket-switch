//! 速度档位、专属分组及模型目录。虚拟后缀仅用于本地选择，不传给供应商。
use super::*;
use regex::Regex;
use std::{collections::HashSet, sync::LazyLock};

pub(super) const FALLBACK: [&str; 4] = [
    "gpt-6.3-astra",
    "gpt-6.2-astra",
    "gpt-6.2-sol",
    "gpt-6.1-terra",
];

pub(crate) fn ultra(p: &Value) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)ultra[-_\s]?fast").unwrap());
    matches!(
        p["phuketGroupId"].as_u64().or(p["id"].as_u64()),
        Some(153 | 154)
    ) || NAME.is_match(s(p, "name"))
        || NAME.is_match(s(p, "phuketGroupName"))
}
pub(crate) fn only_astra(p: &Value) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[\s_-])only[-_\s]?astra(?:$|[\s_-])|仅\s*astra").unwrap()
    });
    p["phuketGroupId"] == 155
        || p["id"] == 155
        || NAME.is_match(s(p, "name"))
        || NAME.is_match(s(p, "phuketGroupName"))
}
pub(crate) fn astra(model: &str) -> bool {
    static MODEL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(?:^|[-_/:])astra(?:[-_]|$)").unwrap());
    MODEL.is_match(virtual_model(model.trim()).0)
}
pub(super) fn virtual_model(m: &str) -> (&str, Option<&'static str>) {
    if let Some(m) = m.strip_suffix("--ultrafast") {
        (m, Some("ultrafast"))
    } else if let Some(m) = m.strip_suffix("--fast") {
        (m, Some("fast"))
    } else {
        (m, None)
    }
}
pub(super) fn mode(tier: &str, cfg: &Value) -> &'static str {
    match tier.trim().to_ascii_lowercase().as_str() {
        "ultrafast" => "ultrafast",
        "priority" | "fast" => "fast",
        _ if cfg["respectClientServiceTier"] == true => "standard",
        _ => match s(cfg, "speedMode") {
            "fast" => "fast",
            "ultrafast" => "ultrafast",
            "standard" => "standard",
            _ if cfg["enabled"] != true => "standard",
            _ if cfg["serviceTier"] == "ultrafast" => "ultrafast",
            _ => "fast",
        },
    }
}
pub(super) fn special(
    all: &[Value],
    current: Option<usize>,
    cfg: &Value,
    astra: bool,
) -> Option<usize> {
    if astra && cfg["routeAstraToOnlyAstra"] != true {
        return None;
    }
    let bound = &cfg[if astra {
        "astraOnlyProviderId"
    } else {
        "ultraFastProviderId"
    }];
    let is_group = if astra { only_astra } else { ultra };
    all.iter()
        .position(|p| bound.is_string() && p["id"] == *bound && p["protocol"] == OPENAI)
        .or_else(|| current.filter(|&i| all[i]["protocol"] == OPENAI && is_group(&all[i])))
        .or_else(|| {
            all.iter().position(|p| {
                p["protocol"] == OPENAI
                    && matches!(s(p, "appType"), "codex" | "gpt-native")
                    && is_group(p)
            })
        })
}

pub(super) fn rewrite(
    body: &mut Value,
    p: &Value,
    cfg: &Value,
    forced: Option<&str>,
    virtual_mode: bool,
) -> Option<String> {
    static OTHER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)grok|kimi|deepseek|glm|zhipu|moonshot|qwen|gemini").unwrap()
    });
    static GPT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(?:gpt-|codex|o[1-9](?:-|$))").unwrap());
    let mode = forced.unwrap_or_else(|| mode(s(body, "service_tier"), cfg));
    let model = if s(body, "model").is_empty() {
        s(p, "model")
    } else {
        s(body, "model")
    }
    .to_owned();
    if !model.is_empty() {
        body["model"] = json!(model);
    }
    let map = &cfg["fastModelMap"];
    let other = OTHER.is_match(&model) || OTHER.is_match(s(p, "phuketPlatform"));
    if !virtual_mode
        && mode != "ultrafast"
        && !GPT.is_match(&model)
        && map.get(&model).is_none()
        && p["codexFastConfig"].is_null()
        && (p["appType"] != "codex" || other)
    {
        return None;
    }
    body["service_tier"] = json!(match mode {
        "fast" => "priority",
        "ultrafast" => "ultrafast",
        _ => "default",
    });
    if virtual_mode || mode != "fast" || cfg["strategy"] == "tier_only" {
        return None;
    }
    if let Some(mapped) = map[&model].as_str().filter(|m| !m.is_empty()) {
        body["model"] = json!(mapped);
    }
    if cfg["strategy"] != "hybrid" {
        return None;
    }
    if map.get(&model).is_some() {
        return (body["model"] != model).then_some(model);
    }
    map.as_object()?
        .iter()
        .find(|(_, v)| **v == model)
        .map(|(k, _)| k.clone())
}
pub(super) fn names(p: &Value) -> Vec<String> {
    let mut seen = HashSet::new();
    p["model"]
        .as_str()
        .into_iter()
        .chain(list(&p["availableModels"]).iter().filter_map(Value::as_str))
        .map(str::trim)
        .filter(|m| !m.is_empty() && seen.insert(*m))
        .map(str::to_owned)
        .collect()
}
pub(crate) fn variant(m: &str) -> bool {
    static ELIGIBLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^gpt-[0-9]").unwrap());
    static DENIED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)gpt-image-|codex-auto-review|chat-latest|gpt-reserve|-fast$|--ultrafast$|^gpt-(?:5\.6|6)$").unwrap()
    });
    ELIGIBLE.is_match(m) && !DENIED.is_match(m)
}
fn ordered(models: Vec<String>) -> Vec<String> {
    crate::configs::sorted_models(
        models
            .iter()
            .map(String::as_str)
            .filter(|m| virtual_model(m).1.is_none()),
    )
    .into_iter()
    .map(str::to_owned)
    .collect()
}
pub(super) fn variants(
    bases: Vec<String>,
    dedicated: Option<&Value>,
    routed: &HashSet<&str>,
) -> Vec<String> {
    let ultra = dedicated
        .map(|p| {
            if list(&p["availableModels"]).is_empty() {
                names(p)
            } else {
                list(&p["availableModels"])
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            }
        })
        .unwrap_or_default();
    let bases = ordered(bases);
    let mut output = Vec::new();
    for base in &bases {
        if !variant(base) || routed.contains(base.as_str()) {
            continue;
        }
        output.push(format!("{base}--fast"));
        if dedicated.is_some() && (ultra.is_empty() || ultra.contains(base)) {
            output.push(format!("{base}--ultrafast"));
        }
    }
    for m in ordered(ultra) {
        if !bases.contains(&m) && variant(&m) && !routed.contains(m.as_str()) {
            output.push(format!("{m}--ultrafast"));
        }
    }
    output
}
