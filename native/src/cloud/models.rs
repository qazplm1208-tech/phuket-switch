//! 模型目录排序和各协议的默认模型选择。
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::HashSet;

fn rank(name: &str) -> (Reverse<Vec<u64>>, Reverse<u8>, Reverse<u32>, String) {
    let lower = name.to_ascii_lowercase();
    let dated = lower
        .rsplit_once('-')
        .filter(|(_, s)| s.len() == 8 && s.bytes().all(|c| c.is_ascii_digit()));
    let (slug, date) = dated
        .map(|(slug, date)| (slug, date.parse().unwrap_or(0)))
        .unwrap_or((&lower, 0));
    let version = slug
        .split(|c: char| !c.is_ascii_digit())
        .filter(|n| !n.is_empty())
        .map(|s| s.parse().unwrap_or(u64::MAX))
        .collect();
    let variant = if slug.split('-').skip(1).any(|s| s == "astra") {
        2
    } else if slug.split('-').skip(1).any(|s| s == "terra") {
        1
    } else {
        0
    };
    (Reverse(version), Reverse(variant), Reverse(date), lower)
}

pub(super) fn sorted(models: Vec<String>) -> Vec<String> {
    let mut unique = HashSet::new();
    let mut list: Vec<String> = models
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && unique.insert(s.clone()))
        .collect();
    list.sort_by_cached_key(|name| rank(name));
    list
}

fn chat(models: &[String]) -> Vec<String> {
    sorted(
        models
            .iter()
            .filter(|m| !m.to_ascii_lowercase().contains("image"))
            .cloned()
            .collect(),
    )
}

fn version(model: &str) -> &str {
    let suffix = model.get(7..).unwrap_or_default();
    suffix
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()
        .unwrap_or_default()
}

fn gemini<'a>(models: &[&'a str]) -> Option<&'a str> {
    let native: Vec<_> = models
        .iter()
        .copied()
        .filter(|m| m.to_ascii_lowercase().starts_with("gemini-"))
        .collect();
    let flagship: Vec<_> = native
        .iter()
        .copied()
        .filter(|m| !m.to_ascii_lowercase().contains("lite"))
        .collect();
    let latest = flagship.first().map(|m| version(m));
    flagship
        .iter()
        .copied()
        .find(|m| {
            Some(version(m)) == latest
                && m.to_ascii_lowercase()
                    .split('-')
                    .any(|s| matches!(s, "hydrogen" | "pro"))
        })
        .or_else(|| flagship.first().copied())
        .or_else(|| native.first().copied())
        .or_else(|| models.first().copied())
}

pub(super) fn claude_map(models: &[String]) -> Value {
    let sorted = chat(models);
    if sorted.is_empty() {
        return json!({});
    }
    let names: Vec<_> = sorted.iter().map(String::as_str).collect();
    let find = |pattern: &str| {
        names
            .iter()
            .copied()
            .find(|m| m.to_ascii_lowercase().contains(pattern))
    };
    let opus = find("opus");
    let native = opus.is_some()
        || find("sonnet").is_some()
        || find("haiku").is_some()
        || names
            .iter()
            .any(|m| m.to_ascii_lowercase().starts_with("claude-"));
    let sonnet = find("sonnet")
        .or(opus)
        .or_else(|| if native { None } else { gemini(&names) })
        .unwrap_or(names[0]);
    let flash: Vec<_> = names
        .iter()
        .copied()
        .filter(|m| {
            let s = m.to_ascii_lowercase();
            !native && s.starts_with("gemini-") && s.contains("flash")
        })
        .collect();
    let haiku = find("haiku")
        .or_else(|| {
            flash
                .iter()
                .copied()
                .find(|m| !m.to_ascii_lowercase().contains("lite"))
        })
        .or_else(|| flash.first().copied())
        .unwrap_or(sonnet);
    json!({"opus":opus.unwrap_or(sonnet),"sonnet":sonnet,"haiku":haiku,"defaultModel":sonnet})
}

pub(super) fn recommended(models: &[String], protocol: &str) -> Option<String> {
    if protocol == "anthropic-messages" {
        return claude_map(models)["defaultModel"]
            .as_str()
            .map(str::to_owned);
    }
    let sorted = chat(models);
    let names: Vec<_> = sorted.iter().map(String::as_str).collect();
    if protocol == "gemini-native" {
        return gemini(&names).map(str::to_owned);
    }
    let usable: Vec<_> = names
        .iter()
        .copied()
        .filter(|m| {
            let s = m.to_ascii_lowercase();
            !s.contains("chat-latest") && !s.contains("codex-auto-review")
        })
        .collect();
    let base: Vec<_> = usable
        .iter()
        .copied()
        .filter(|m| !m.ends_with("-fast"))
        .collect();
    let pool = if !base.is_empty() {
        &base
    } else if !usable.is_empty() {
        &usable
    } else {
        &names
    };
    let preferred = base
        .iter()
        .copied()
        .find(|m| {
            let s = m.to_ascii_lowercase();
            s.starts_with("gpt-")
                && s.as_bytes().get(4).is_some_and(u8::is_ascii_digit)
                && !["mini", "nano", "codex", "chat"]
                    .iter()
                    .any(|word| s.contains(word))
        })
        .or_else(|| pool.first().copied())?;
    if preferred.to_ascii_lowercase().starts_with("gemini-") {
        gemini(pool).map(str::to_owned)
    } else {
        Some(preferred.to_owned())
    }
}
