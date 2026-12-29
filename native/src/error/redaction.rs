//! 错误只隐藏敏感片段。鉴权方案和实际值必须在同一个匹配中消费。
use regex::Regex;
use serde_json::Value;
use std::{borrow::Cow, sync::LazyLock};

const HIDDEN: &str = "[已隐藏]";
const FIELDS: &str = r"(?i:(?:proxy[-_])?authorization|(?:(?:x|openai|anthropic|gemini)[-_])?(?:api[-_]?key|auth[-_]?token)|(?:access|refresh|session|id)[-_]?token|token|password|passwd|(?:set[-_])?cookie|(?:client[-_])?secret|credential|(?:x-amz-)?signature)";

static FIELD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("^{FIELDS}$")).expect("凭据字段脱敏规则"));

static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    // 同时接受头部、键值、JSON 和转义后的引号。方案分支在普通单值之前。
    Regex::new(&[
        r#"(?i)(?:(?:(?-u:\b)"#,FIELDS,r#"|[?&](?:key|sig|auth|code))[\s\\"'“”‘’]*[:=：][\s\\"'“”‘’<]*"#,
        r#"(?:(?:bearer|basic)[\s:"'\\“”‘’<]+)?[^\s&"'\\,;；，。、“”‘’<>}]+|"#,
        r#"(?-u:\b)bearer[\s:"'\\“”‘’<]+[^\s&"'\\,;；，。、“”‘’<>}]+|"#,
        r#"(?-u:\b)basic[\s:"'\\“”‘’<]+[a-z0-9._~+/\-]{8,}={0,2}|"#,
        r#"rt_[\w-]{16,}|AIza[\w-]{12,}|(?-u:\b)(?:sk-[\w.-]+|ccs-[\w-]{8,}|eyJ[\w-]+\.[\w-]+\.[\w-]+))"#,
    ].concat()).expect("凭据脱敏规则")
});

static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:https?|wss?|ftp|socks[45]h?|file):(?:\\*/){2,3}[^\s<>"'“”‘’，；。、]+"#)
        .expect("地址脱敏规则")
});
static MAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[\p{L}\p{N}._%+\-]+@[\p{L}\p{N}._\-]+\.\p{L}{2,}").expect("邮箱脱敏规则")
});
static PATH: LazyLock<Regex> = LazyLock::new(|| {
    // 不把模型命名空间、API 路由或斜线分隔的读写价格当成文件系统路径。
    Regex::new(concat!(
        r#"(?i)(?:["'“‘](?:[a-z]:[\\/]|\\\\|~/|/(?:home|users|root|tmp|private|var|mnt|volumes|storage)/)[^"'”’\r\n]+["'”’]|"#,
        // 未加引号的用户目录也可能含空格，先吃完整个用户名段，避免只遮住前半。
        r#"(?P<lead>^|[^a-z0-9_./-])(?:(?:[a-z]:[\\/]+users|/(?:home|users))[\\/]+[^\\/"'“”‘’<>,;；，。、}\r\n]+[\\/]+|"#,
        r#"[a-z]:[\\/]+|\\\\+[\w.-]+[\\/]+|~/|/(?:home|users|root|tmp|private|var|mnt|volumes|storage)/)"#,
        r#"(?:program files(?: \(x86\))?[\\/]+)?[^\s"'“”‘’<>,;；，。、}]+)"#
    )).expect("路径脱敏规则")
});

fn replace(text: &mut String, pattern: &Regex) {
    if let Cow::Owned(clean) = pattern.replace_all(text, HIDDEN) {
        *text = clean;
    }
}

fn legacy_tail(text: &mut String) {
    if !text.contains(HIDDEN) {
        return;
    }
    // 旧版可能已吞掉整个 Authorization 前缀，或只遮住了地址中的账户。
    static LEGACY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\[已隐藏\](?:[ \t]+[\\"'<]*([A-Za-z0-9._~+/=-]{6,})|[\w.-]+(?:\.[\w.-]+|:\d+)[/?#][^\s"'，；。、;<>]*)"#)
            .expect("旧记录残留脱敏规则")
    });
    let clean = LEGACY.replace_all(text, |cap: &regex::Captures<'_>| {
        if let Some(candidate) = cap.get(1) {
            let word = candidate.as_str();
            // 普通状态码、限流提示、模型及带单位的数字不能仅凭前一个占位符判为凭据。
            let model = word.rsplit('/').next().unwrap_or(word);
            let price = word.split_once('.').is_some_and(|(integer, fraction)| {
                !integer.is_empty()
                    && integer.bytes().all(|n| n.is_ascii_digit())
                    && fraction.as_bytes().first().is_some_and(u8::is_ascii_digit)
            });
            let opaque = !word.starts_with('/')
                && !price
                && word.bytes().any(|b| b.is_ascii_alphabetic())
                && (word.bytes().any(|b| b.is_ascii_digit())
                    || word.contains(['+', '/', '='])
                    || word.len() >= 12
                        && (word.bytes().any(|b| b.is_ascii_uppercase())
                            || word.len() >= 16
                                && word.bytes().all(|b| b.is_ascii_alphanumeric())));
            if !opaque
                || [
                    "gpt-",
                    "claude-",
                    "gemini-",
                    "deepseek-",
                    "qwen",
                    "o1-",
                    "o3-",
                    "o4-",
                ]
                .iter()
                .any(|prefix| {
                    model
                        .get(..prefix.len())
                        .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
                })
            {
                return cap[0].to_owned();
            }
        }
        HIDDEN.to_owned()
    });
    if let Cow::Owned(clean) = clean {
        *text = clean;
    }
}

/// 仅用于本机可执行配置。合法路径和普通查询参数是配置内容，不能套用异常展示规则。
/// 对外的错误、日志、助手和诊断仍使用严格脱敏。
pub(crate) fn configuration(input: &str) -> String {
    let mut text = input.to_owned();
    legacy_tail(&mut text);
    if text.contains(['?', '@', '#']) && (text.contains("://") || text.contains(r":\/")) {
        let clean = ADDRESS.replace_all(&text, |cap: &regex::Captures<'_>| {
            let address = &cap[0];
            let sensitive = address.contains(['@', '#'])
                || address.split_once('?').is_some_and(|(_, query)| {
                    url::form_urlencoded::parse(query.as_bytes()).any(|(key, value)| {
                        FIELD.is_match(&key)
                            || key.to_ascii_lowercase().split(['-', '_']).any(|part| {
                                matches!(
                                    part,
                                    "key"
                                        | "sig"
                                        | "auth"
                                        | "code"
                                        | "token"
                                        | "password"
                                        | "secret"
                                        | "signature"
                                        | "credential"
                                        | "session"
                                )
                            })
                            || CREDENTIAL.is_match(&value)
                    })
                });
            if sensitive {
                HIDDEN.to_owned()
            } else {
                address.to_owned()
            }
        });
        if let Cow::Owned(clean) = clean {
            text = clean;
        }
    }
    replace(&mut text, &CREDENTIAL);
    text
}

/// 日常标签保留普通网址；错误中的完整 URL（含路径）不回显。
pub(super) fn scrub(text: &mut String, error: bool) {
    legacy_tail(text);
    if text.contains("://") || text.contains(r":\/") {
        let clean = ADDRESS.replace_all(text, |cap: &regex::Captures<'_>| {
            if error || cap[0].contains(['?', '#', '@']) {
                HIDDEN.to_owned()
            } else {
                cap[0].to_owned()
            }
        });
        if let Cow::Owned(clean) = clean {
            *text = clean;
        }
    }
    if text.contains('@') {
        replace(text, &MAIL);
    }
    if text.contains(['/', '\\'])
        && let Cow::Owned(clean) = PATH.replace_all(text, "${lead}[已隐藏]")
    {
        *text = clean;
    }
    replace(text, &CREDENTIAL);
}

pub(crate) fn message(text: &mut String) {
    scrub(text, true);
}

/// JSON 要按字段处理；直接替换序列化后的键值会破坏引号和错误结构。
pub(crate) fn value(value: &mut Value, keys: &[&str]) -> bool {
    match value {
        Value::String(s) => {
            let mut clean = s.clone();
            for key in keys.iter().filter(|key| !key.is_empty()) {
                if clean.contains(*key) {
                    clean = clean.replace(*key, HIDDEN);
                }
            }
            message(&mut clean);
            if clean == *s {
                return false;
            }
            *s = clean;
            true
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= self::value(item, keys);
            }
            changed
        }
        Value::Object(items) => {
            // 已知上游密钥若被回显在动态键名中，不保留该条目。
            let before = items.len();
            if !keys.is_empty() {
                items.retain(|name, _| !keys.iter().any(|k| !k.is_empty() && name.contains(*k)));
            }
            let mut changed = items.len() != before;
            for (key, item) in items {
                if FIELD.is_match(key) {
                    if *item != HIDDEN {
                        *item = Value::String(HIDDEN.into());
                        changed = true;
                    }
                } else {
                    changed |= self::value(item, keys);
                }
            }
            changed
        }
        _ => false,
    }
}
