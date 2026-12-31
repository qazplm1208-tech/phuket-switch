//! Astra 专线只看当前主供应商所属分组，不拿账号权限、价格或模型名推断 VIP。
use crate::Error;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

pub(crate) const VIP_MISSING: &str =
    "未配置 VIP Only Astra，请在「本地代理 → 极速模式」绑定或一键配置 VIP Only Astra。";
pub(crate) const NORMAL_MISSING: &str = "未配置仅 Astra 专属供应商，请先绑定 Only astra 分组。";

fn group_id(p: &Value) -> Option<i64> {
    p["phuketGroupId"].as_i64().or_else(|| p["id"].as_i64())
}

// 网站给出的分组名优先；只有没有分组信息的旧手动配置才从显示名识别。
fn title(p: &Value) -> &str {
    if let Some(name) = p["phuketGroupName"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name;
    }
    if p["phuketGroupId"].is_number() {
        return "";
    }
    p["name"].as_str().unwrap_or("").trim()
}

pub(crate) fn vip(p: &Value) -> bool {
    static VIP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[^a-z])vip(?:$|[^a-z]|only[-_\s]*astra|pro[\s_-]*500)").unwrap()
    });
    match group_id(p) {
        Some(142) => true,
        Some(49 | 155) => false,
        _ => VIP.is_match(title(p)),
    }
}

pub(crate) fn only(p: &Value) -> bool {
    static ONLY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[^a-z0-9])(?:vip)?(?:only[\s_-]*astra|仅[\s_-]*astra)(?:$|[^a-z0-9])")
            .unwrap()
    });
    match group_id(p) {
        Some(155) => true,
        Some(49 | 142 | 153 | 154) => false,
        _ => ONLY.is_match(title(p)),
    }
}

pub(crate) fn matches(p: &Value, is_vip: bool) -> bool {
    only(p) && vip(p) == is_vip
}

pub(crate) fn binding(is_vip: bool) -> &'static str {
    if is_vip {
        "vipAstraOnlyProviderId"
    } else {
        "astraOnlyProviderId"
    }
}

pub(crate) fn can_bind(p: &Value, is_vip: bool) -> bool {
    p["protocol"] == "openai-responses"
        && matches!(p["appType"].as_str(), Some("codex" | "gpt-native"))
        && vip(p) == is_vip
        && (!is_vip || only(p))
}

pub(crate) fn reserved(p: &Value, fast: &Value) -> bool {
    only(p)
        || p["id"].is_string()
            && [binding(false), binding(true)]
                .iter()
                .any(|k| fast[*k] == p["id"])
}

pub(crate) fn main_provider(all: &[Value]) -> Option<&Value> {
    ["codex", "gpt-native"].into_iter().find_map(|app| {
        all.iter()
            .find(|p| p["isCurrent"] == true && p["appType"] == app)
    })
}

/// 旧版本可能把 VIP 专线放在唯一的普通槽，读取时也必须校验目标类型。
pub(crate) fn selected<'a>(
    all: &'a [Value],
    current: Option<&'a Value>,
    fast: &Value,
) -> Option<&'a Value> {
    if fast["routeAstraToOnlyAstra"] != true {
        return None;
    }
    let is_vip = current.is_some_and(vip);
    let bound = fast[binding(is_vip)]
        .as_str()
        .or_else(|| fast[binding(false)].as_str());
    if let Some(id) = bound.filter(|s| !s.is_empty())
        && let Some(p) = all.iter().find(|p| p["id"] == id && can_bind(p, is_vip))
    {
        return Some(p);
    }
    let eligible = |p: &Value| only(p) && can_bind(p, is_vip);
    current.filter(|p| eligible(p)).or_else(|| {
        all.iter()
            .filter(|p| eligible(p))
            .min_by_key(|p| !is_vip && group_id(p) != Some(155))
    })
}

pub(crate) fn missing(is_vip: bool) -> Error {
    if is_vip {
        Error::new(503, "VIP_ASTRA_ONLY_PROVIDER_MISSING", VIP_MISSING)
    } else {
        Error::new(503, "ASTRA_ONLY_PROVIDER_MISSING", NORMAL_MISSING)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn line(id: &str, name: &str) -> Value {
        json!({"appType":"codex","protocol":"openai-responses","id":id,"phuketGroupName":name})
    }
    #[test]
    fn tiers_use_group_metadata_not_aliases_or_membership() {
        for name in [
            "VIP Only Astra",
            "Vip_ONLY-ASTRA downstream",
            "VIPOnlyAstra",
            "VIP 仅 Astra",
            "【VIP】Only Astra",
            "VIP-Only_Astra",
            "VIP专属分组 Only Astra",
        ] {
            assert!(matches(&line("v", name), true), "{name}");
            assert!(!matches(&line("v", name), false));
        }
        for name in ["Only Astra", "only_astra", "仅 Astra", "OnlyAstra"] {
            assert!(matches(&line("n", name), false));
        }
        for name in ["VIP", "VIPPro500", "Pro500VIP", "VIP专属分组 Pro 500"] {
            let p = line("v", name);
            assert!(vip(&p) && !only(&p));
        }
        assert!(vip(&json!({"phuketGroupId":142,"name":"工作"})));
        assert!(!vip(
            &json!({"phuketGroupId":49,"name":"VIP Only Astra","is_exclusive":true})
        ));
        assert!(!vip(&line("n", "nonVIP Pro 500")));
        assert!(!only(&line("n", "notonly-astra")));
        assert!(!only(&line("n", "Only Astral")));
        assert!(!only(
            &json!({"phuketGroupName":"VIP Pro 500","name":"VIP Only Astra"})
        ));
        assert!(matches(&json!({"id":155,"name":"普通"}), false));
        assert!(!only(&json!({"id":"155","name":"测试"})));
    }
    #[test]
    fn old_binding_and_both_directions_are_independent() {
        let v = line("vip", "VIP Pro 500");
        let n = line("n", "Pro 500");
        let all = [
            line("ordinary", "Only Astra"),
            line("v", "VIP Only Astra"),
            line("other", "VIP-Only-Astra"),
        ];
        let mut cfg = json!({"routeAstraToOnlyAstra":true,"astraOnlyProviderId":"other"});
        assert_eq!(selected(&all, Some(&v), &cfg), Some(&all[2]));
        assert_eq!(selected(&all, Some(&n), &cfg), Some(&all[0]));
        cfg["vipAstraOnlyProviderId"] = json!("v");
        cfg["astraOnlyProviderId"] = json!("ordinary");
        assert_eq!(selected(&all, Some(&v), &cfg), Some(&all[1]));
        assert!(selected(&all[..1], Some(&v), &cfg).is_none());
        assert!(selected(&all[1..], Some(&n), &cfg).is_none());
        cfg["routeAstraToOnlyAstra"] = json!(false);
        assert!(selected(&all, Some(&v), &cfg).is_none());
    }
}
