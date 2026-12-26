use super::*;
use regex::Regex;
use std::sync::LazyLock;
use url::Url;

pub(super) const HIDDEN: &str = "[已隐藏]";

#[derive(Default)]
pub(super) struct Secrets(Vec<String>);

impl Secrets {
    pub fn collect(core: &Core) -> Result<Self> {
        let mut result = Self::default();
        for provider in core.db.snapshot()?.iter() {
            result.add(s(provider, "apiKey"));
        }
        let session = core.db.get("phuketSession")?;
        for k in [
            "token",
            "accessToken",
            "refreshToken",
            "access_token",
            "refresh_token",
        ] {
            result.add(s(&session, k));
        }
        for source in ["imagePrompt", "aiAssistant"] {
            result.add(s(&core.db.get(source)?, "apiKey"));
        }
        result.0.sort_by_key(|x| std::cmp::Reverse(x.len()));
        Ok(result)
    }

    pub fn add(&mut self, raw: &str) {
        let raw = raw.trim();
        if !raw.is_empty() && !self.0.iter().any(|value| value == raw) {
            self.0.push(raw.to_owned());
        }
    }

    pub fn text(&self, raw: &str) -> String {
        static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r#"(?i)\b(?:sk-[a-z0-9._-]{4,}|bearer\s+[^\s,"'\\]+|(?:api[_-]?key|authorization|password|passwd|secret|credential|cookie|access[_-]?token|refresh[_-]?token|token)["']?\s*[:=：]\s*["']?[^\s,"'&;]+)"#
        ).unwrap()
        });
        let mut out = raw.to_owned();
        for secret in &self.0 {
            if out.contains(secret) {
                out = out.replace(secret, HIDDEN);
            }
        }
        crate::redact(&TOKEN.replace_all(&out, HIDDEN))
    }

    /// 先剔除敏感字段，再递归处理字符串；不要在序列化后的 JSON 上做替换。
    pub fn clean(&self, mut v: Value) -> Value {
        self.clean_in_place(&mut v, false);
        v
    }

    pub fn preview(&self, v: &Value) -> String {
        let mut copy = v.clone();
        self.clean_in_place(&mut copy, true);
        copy.to_string()
    }

    fn clean_in_place(&self, v: &mut Value, preview: bool) {
        match v {
            Value::String(text) => *text = self.text(text),
            Value::Array(items) => {
                for value in items {
                    self.clean_in_place(value, preview)
                }
            }
            Value::Object(fields) => {
                for (name, item) in fields.iter_mut() {
                    let lower = name.to_ascii_lowercase();
                    if matches!(
                        name.as_str(),
                        "encrypted_content" | "thoughtSignature" | "signature"
                    ) {
                        continue;
                    }
                    if name == "arguments"
                        && let Some(raw) = item.as_str()
                        && let Ok(mut parsed) = serde_json::from_str::<Value>(raw)
                        && parsed.is_object()
                    {
                        self.clean_in_place(&mut parsed, preview);
                        *item = Value::String(parsed.to_string());
                        continue;
                    }
                    if matches!(
                        lower.as_str(),
                        "apikey"
                            | "api_key"
                            | "key"
                            | "secret"
                            | "token"
                            | "refreshtoken"
                            | "accesstoken"
                            | "refresh_token"
                            | "access_token"
                            | "auth"
                            | "cookie"
                            | "password"
                            | "authorization"
                            | "credential"
                            | "headers"
                            | "passwd"
                            | "privatekey"
                            | "clientsecret"
                    ) {
                        *item = json!(HIDDEN);
                    } else if lower.ends_with("url") && item.is_string() {
                        let url = Url::parse(item.as_str().unwrap_or_default())
                            .ok()
                            .filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host());
                        if let Some(mut url) = url {
                            let _ = url.set_password(None);
                            let _ = url.set_username("");
                            url.set_query(None);
                            url.set_fragment(None);
                            if preview {
                                *item = json!(url.origin().ascii_serialization());
                            } else {
                                let mut normalized = url.to_string();
                                if normalized.ends_with('/')
                                    && !item.as_str().unwrap_or_default().ends_with('/')
                                {
                                    normalized.pop();
                                }
                                *item = json!(self.text(&normalized));
                            }
                        } else if item != "" {
                            *item = json!("[地址无效]");
                        }
                    } else {
                        self.clean_in_place(item, preview);
                    }
                }
            }
            _ => {}
        }
    }
}
