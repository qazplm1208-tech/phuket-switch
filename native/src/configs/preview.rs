use super::{
    VIRTUAL, app_name, dsh,
    files::{self, Paths},
    google, provider_plan, str_field, toml,
};
use crate::{Core, Result};
use regex::Regex;
use serde_json::{Value, json};
use std::{path::Path, sync::LazyLock};

pub(crate) fn secret(key: &str) -> bool {
    super::matches_re!(
        r"(?i)key|token|authorization|password|passwd|secret|credential|cookie|headers|private[_-]?key",
        key
    )
}

pub(crate) fn recognizable(input: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r#"(?i)rt_[a-z\d_-]{16,}|AIza[a-z\d_-]{12,}|\bsk-[a-z\d_-]+|\bccs-[a-z\d_-]{8,}|\beyJ[\w-]+\.[\w-]+\.[\w-]+|\b(?:Bearer|Basic)\s+[^\s,"'\\]+|\b(?:ghp_|github_pat_|AKIA)[\w-]{8,}|(?:https?|socks[45]h?)://[^\s/@]+@|[?&](?:key|api[_-]?key|token|password|secret)=[^&\s"']+"#
    ).unwrap()
    });
    RE.replace_all(input, "[REDACTED]").into_owned()
}

fn mask_json(v: &mut Value) {
    match v {
        Value::Array(arr) => {
            for item in arr {
                mask_json(item);
            }
        }
        Value::Object(map) => {
            for (key, val) in map {
                if key == "auto_compact_token_limit" && val.is_number() {
                    continue;
                }
                if secret(key) {
                    *val = json!("[REDACTED]");
                } else {
                    mask_json(val);
                }
            }
        }
        _ => {}
    }
}

fn safe(
    file: &Path,
    raw: Option<&str>,
    paths: &Paths,
    secrets: &Secrets,
) -> Result<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut result = if file == paths.credentials || file == paths.patch {
        dsh::redact(raw, file == paths.credentials)?
    } else if file == paths.codex {
        toml::redact(raw)?
    } else if file == paths.env {
        google::redact(raw)?
    } else {
        let mut doc = files::parse_json(Some(raw))?;
        mask_json(&mut doc);
        files::json_text(&doc)?
    };
    for secret in &secrets.0 {
        if !secret.is_empty() && result.contains(secret) {
            result = result.replace(secret, "[REDACTED]");
        }
    }
    Ok(Some(recognizable(&result)))
}

pub fn preview(core: &Core, provider: &Value) -> Result<Value> {
    let _lock = core.configs.0.lock();
    let app = app_name(provider)?;
    let root = core.proxy_root(app);
    let plan = provider_plan(core, provider, &json!({"proxyRoot":root}))?;
    let mut secrets = Secrets::collect(core, str_field(provider, "apiKey"))?;
    let paths = Paths::new(core);
    // 外部档案中的旧值有时也出现在备注里。不只遮住字段本身，还要遮住同值副本。
    for entry in &plan.entries {
        let Some(raw) = entry.before_text()? else {
            continue;
        };
        if entry.file == paths.codex {
            secrets.remember(&toml::parse(raw)?, false);
        } else if entry.file == paths.env {
            secrets.remember(&google::parse_env(raw)?, false);
        } else if entry.file.extension().is_some_and(|s| s == "json")
            && entry.file.parent() != paths.catalog.parent()
            && let Ok(doc) = files::parse_json(Some(raw))
        {
            secrets.remember(&doc, false);
        }
    }
    secrets
        .0
        .sort_unstable_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
    secrets.0.dedup();
    let mut files = Vec::new();
    for entry in plan.targets() {
        files.push(json!({"path":entry.file,
            "before":safe(&entry.file,entry.before_text()?,&paths,&secrets)?,
            "after":safe(&entry.file,entry.after_text()?,&paths,&secrets)?}));
    }
    let warnings = if files.is_empty() {
        vec![VIRTUAL]
    } else {
        plan.warnings
    };
    Ok(json!({"appType":app,"providerId":provider["id"],"files":files,"warnings":warnings}))
}

// 提示词可能来自旧预设和用户补充要求。只对受管片段和预览使用，文件其余部分原样保留。
pub(crate) struct Secrets(Vec<String>);
impl Secrets {
    fn remember(&mut self, value: &Value, private: bool) {
        match value {
            Value::Object(o) => {
                for (key, v) in o {
                    self.remember(v, private || secret(key));
                }
            }
            Value::Array(a) => {
                for v in a {
                    self.remember(v, private);
                }
            }
            Value::String(s) if private && s.len() >= 6 => self.0.push(s.clone()),
            _ => {}
        }
    }
    pub(crate) fn collect(core: &Core, extra: &str) -> Result<Self> {
        let session = core.db.get("phuketSession")?;
        let image = core.db.get("imagePrompt")?;
        let assistant = core.db.get("aiAssistant")?;
        let providers = core.db.snapshot()?;
        let mut keys: Vec<_> = providers
            .iter()
            .map(|p| str_field(p, "apiKey"))
            .chain([
                extra,
                str_field(&session, "token"),
                str_field(&session, "refreshToken"),
                str_field(&image, "apiKey"),
                str_field(&assistant, "apiKey"),
            ])
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        keys.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        keys.dedup();
        Ok(Self(keys))
    }
    pub(crate) fn clean(&self, input: &str) -> String {
        let mut result = input.to_owned();
        for key in &self.0 {
            if result.contains(key) {
                result = result.replace(key, "[REDACTED]");
            }
        }
        crate::error::redaction::configuration(&recognizable(&result))
    }
}
