//! 登录声明只用于区分本机展示身份；官方服务通过 app-server 核验登录和额度。
use crate::{Error, Result};
use base64::{
    Engine as _,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) fn changed() -> Error {
    Error::conflict("Codex 的登录或配置发生了变化，请刷新账号后重试。")
}

fn invalid() -> Error {
    Error::conflict("未能识别完整的 ChatGPT 登录，请先在 Codex 重新登录。")
}

fn clean_plan(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        (1..=40).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b' '))
    })
}

fn identity(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control))
}

fn email_label(raw: &str) -> bool {
    raw.split_once('@').is_some_and(|(user, domain)| {
        (1..=100).contains(&user.chars().count())
            && (1..=150).contains(&domain.chars().count())
            && !domain.contains('@')
            && !raw.chars().any(|c| c.is_control() || c.is_whitespace())
    })
}

/// 不实现 Debug 和 Serialize；原文只能交给官方客户端、加密存储或受管配置事务。
#[derive(Clone)]
pub(super) struct Profile {
    pub raw: String,
    pub id: String,
    pub workspace: String,
    label: String,
    plan: Option<String>,
}

fn auth_json(raw: &str) -> Result<Value> {
    let value =
        serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')).map_err(|_| invalid())?;
    if !value.is_object() {
        return Err(invalid());
    }
    Ok(value)
}

impl Profile {
    pub fn current(raw: Option<&str>) -> Result<Option<Self>> {
        let Some(raw) = raw.filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let doc = auth_json(raw)?;
        if doc["auth_mode"] != "chatgpt" {
            return Ok(None);
        }
        Ok(Some(Self::from_doc(raw, &doc)?))
    }

    pub fn parse(raw: &str) -> Result<Self> {
        Self::current(Some(raw))?.ok_or_else(invalid)
    }

    fn from_doc(raw: &str, doc: &Value) -> Result<Self> {
        let tokens = &doc["tokens"];
        for name in ["access_token", "refresh_token"] {
            if tokens[name].as_str().is_none_or(|s| s.trim().is_empty()) {
                return Err(invalid());
            }
        }
        let encoded = tokens["id_token"]
            .as_str()
            .and_then(|v| v.split('.').nth(1))
            .filter(|s| !s.is_empty() && s.len() <= 256 * 1024)
            .ok_or_else(invalid)?;
        let decoded = URL_SAFE_NO_PAD
            .decode(encoded)
            .or_else(|_| URL_SAFE.decode(encoded))
            .map_err(|_| invalid())?;
        let claims: Value = serde_json::from_slice(&decoded).map_err(|_| invalid())?;
        let auth = &claims["https://api.openai.com/auth"];
        let workspace = if tokens["account_id"].is_null() {
            identity(&auth["chatgpt_account_id"])
        } else {
            identity(&tokens["account_id"])
        }
        .ok_or_else(invalid)?;
        if !auth["chatgpt_account_id"].is_null() && auth["chatgpt_account_id"] != workspace {
            return Err(invalid());
        }
        let user = [&auth["chatgpt_user_id"], &claims["sub"], &claims["email"]]
            .into_iter()
            .find_map(identity)
            .ok_or_else(invalid)?;
        let hash = Sha256::digest(serde_json::to_vec(&(workspace, user))?);
        let id = hex::encode(&hash[..12]);
        let label = claims["email"]
            .as_str()
            .filter(|s| email_label(s))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("ChatGPT · {}", &id[..6]));
        Ok(Self {
            raw: raw.to_owned(),
            id,
            label,
            workspace: workspace.to_owned(),
            plan: clean_plan(&auth["chatgpt_plan_type"]).map(str::to_owned),
        })
    }

    pub fn view(&self, current: bool, result: Option<&Value>) -> Value {
        let mut view = json!({"id":self.id,"label":self.label,"plan":self.plan,"current":current});
        if let Some(result) = result {
            for field in ["quota", "error"] {
                if let Some(value) = result.get(field) {
                    view[field] = value.clone();
                }
            }
        }
        view
    }
}

fn positive(value: &Value) -> Option<&Value> {
    value
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|_| value)
}

fn window(value: &Value) -> Option<Value> {
    let percent = value["usedPercent"]
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)?;
    let used = if percent > 100.0 {
        json!(100)
    } else {
        value["usedPercent"].clone()
    };
    let minutes = positive(&value["windowDurationMins"]);
    let reset = positive(&value["resetsAt"])
        .and_then(Value::as_f64)
        .filter(|n| *n < 8_640_000_000_000.0)
        .map(|s| (s * 1000.0) as i64);
    Some(json!({"usedPercent":used,"minutes":minutes,"resetsAt":reset}))
}

fn credits(v: &Value) -> Option<&str> {
    if v["unlimited"] == true {
        return Some("不限量");
    }
    let s = v["balance"].as_str()?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (s.len() <= 128
        && (digits(s)
            || s.split_once('.')
                .is_some_and(|(a, b)| digits(a) && digits(b))))
    .then_some(s)
}

pub(super) fn quota(data: &Value, workspace: &str) -> Result<Value> {
    if !data["accountId"].is_null() && data["accountId"] != workspace {
        return Err(changed());
    }
    let base = &data["rateLimits"];
    let groups = &data["rateLimitsByLimitId"];
    let mut candidates = serde_json::Map::new();
    if base.as_object().is_some_and(|o| !o.is_empty()) {
        let id = identity(&base["limitId"]).unwrap_or("codex");
        candidates.insert(id.to_owned(), base.clone());
    }
    if let Some(groups) = groups.as_object() {
        for (id, bucket) in groups {
            if bucket.is_object() {
                candidates.insert(
                    identity(&bucket["limitId"]).unwrap_or(id).to_owned(),
                    bucket.clone(),
                );
            }
        }
    }
    let mut buckets = Vec::new();
    for (key, bucket) in candidates {
        let windows: Vec<_> = [&bucket["primary"], &bucket["secondary"]]
            .into_iter()
            .filter_map(window)
            .collect();
        if windows.is_empty() {
            continue;
        }
        let name = if key == "codex" {
            "Codex"
        } else {
            identity(&bucket["limitName"]).unwrap_or(&key)
        };
        let name = crate::redact(
            &name
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect::<String>(),
        );
        buckets.push(json!({"name":name,"windows":windows}));
    }
    let wallet = if base["credits"].is_null() {
        &groups["codex"]["credits"]
    } else {
        &base["credits"]
    };
    let credits = credits(wallet);
    let allowed = data["ordinaryUsageAllowed"].as_bool();
    if buckets.is_empty() && credits.is_none() && allowed.is_none() {
        return Err(Error::upstream("官方没有返回可用的额度数据，请稍后刷新。"));
    }
    let plan = clean_plan(&base["planType"]).or_else(|| clean_plan(&groups["codex"]["planType"]));
    Ok(
        json!({"checkedAt":chrono::Utc::now().timestamp_millis(),"allowed":allowed,
        "buckets":buckets,"credits":credits,"plan":plan}),
    )
}
