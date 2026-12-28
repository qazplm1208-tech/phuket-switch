//! 适配用户交接的本机反馈模板。只处理输入框文本，路径识别不访问任何文件。
use super::MAX_CHARS;
use crate::{Error, Result};
use regex::{Captures, Regex};
use std::{net::Ipv6Addr, sync::LazyLock};

fn pattern(s: &str) -> Regex {
    Regex::new(s).expect("反馈脱敏规则为固定表达式")
}
static HEAD: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)(?:(?-u:\b)(GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS|CONNECT|TRACE)[ \t]+/|file://|(?:\\\\\?\\)?[a-z]:[\\/]|\\\\[^\\/\s]+[\\/]|/[^\s/\\，。；、<>|]+/|(?:~|\.\.?|\$HOME|%(?:USERPROFILE|APPDATA|LOCALAPPDATA|TEMP)%)[\\/])",
    )
});
static EXT: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)\.[a-z0-9][a-z0-9_-]{0,15}(?:\.[a-z0-9_-]{1,14})*"));
static PHRASE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)\s+(?:返回|响应|状态码|错误码|HTTP\b|调整|打开|关闭|点击|保存|删除|复制|导出|导入|依然|在|有|无法|不能|会|没有|时|显示|提示|报错|闪退|经常|偶尔|失效|切换|变成|出现|不见|遇到|消失|执行|重启|加载|弹窗|预览|发现|之后|后续|和|再次|文件|works?\b|fails?\b|is\b|when\b|cannot\b|does\b|after\b)",
    )
});
fn last_component(part: &str) -> usize {
    // 必须先分开状态描述，否则 401/403 的斜线会被纳入路径。
    static STATUS: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r"(?i)[ \t]+(?:(?:返回|响应|报错|状态码|错误码)[ \t]*[:：]?[ \t]*(?:HTTP[ \t]+)?|HTTP[ \t]+)[1-5][0-9]{2}(?:/[1-5][0-9]{2})*(?:$|\s)",
        )
    });
    let part = STATUS.find(part).map_or(part, |m| &part[..m.start()]);
    let i = part.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let leaf = &part[i..];
    for ext in EXT.find_iter(leaf) {
        if leaf[ext.end()..].chars().next().is_none_or(|c| {
            c.is_whitespace() || ".：:!".contains(c) || ('\u{3400}'..='\u{9fff}').contains(&c)
        }) {
            return i + ext.end();
        }
    }
    i + PHRASE
        .find(leaf)
        .map_or_else(|| leaf.trim_end().len(), |m| m.start())
}
fn closing(c: char) -> Option<char> {
    Some(match c {
        '“' => '”',
        '‘' => '’',
        '「' => '」',
        '『' => '』',
        '《' => '》',
        '(' => ')',
        '（' => '）',
        '"' | '\'' | '\u{60}' => c,
        _ => return None,
    })
}
fn paths(text: &str) -> String {
    let (mut cursor, mut scan) = (0, 0);
    let mut out = String::with_capacity(text.len());
    while let Some(matched) = HEAD.captures_at(text, scan) {
        let hit = matched.get(0).unwrap();
        let method = matched.get(1).map(|m| m.as_str()).unwrap_or("");
        let start = if method.is_empty() {
            hit.start()
        } else {
            hit.end() - 1
        };
        let previous = text[..start].chars().next_back();
        if previous.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            scan = hit.end();
            continue;
        }
        let rest = &text[hit.end()..];
        // 仅保留方法和路径完全匹配的公开接口。未知请求目标连同参数、片段一并隐藏。
        let route = if method.is_empty() {
            ""
        } else {
            rest.split(|c: char| c.is_whitespace() || "，。；！？、".contains(c))
                .next()
                .unwrap_or("")
        };
        if (method.eq_ignore_ascii_case("GET") && route == "v1/models")
            || (method.eq_ignore_ascii_case("POST")
                && matches!(
                    route,
                    "v1/responses"
                        | "v1/messages"
                        | "v1/chat/completions"
                        | "v1/images/generations"
                        | "v1/images/edits"
                ))
        {
            scan = hit.end() + route.len();
            continue;
        }
        let end = previous
            .and_then(closing)
            .and_then(|c| rest.find(c))
            .filter(|&n| !rest[..n].contains(['\n', '\r']))
            .unwrap_or_else(|| {
                let mut cut = rest
                    .find(|c| "\r\n\t\"“”‘’「」『』《》<>|，。；！？、,;".contains(c))
                    .unwrap_or(rest.len());
                if let Some(next) = HEAD
                    .find_iter(&rest[..cut])
                    .find(|v| rest[..v.start()].ends_with(char::is_whitespace))
                {
                    cut = rest[..next.start()].trim_end().len()
                }
                last_component(&rest[..cut])
            });
        out.push_str(&text[cursor..start]);
        out.push_str("[本机路径]");
        cursor = hit.end() + end.max(route.len());
        scan = cursor;
    }
    out.push_str(&text[cursor..]);
    out
}

fn normalized(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace("\\/", "/")
        .replace(['\r', '\u{2028}', '\u{2029}'], "\n")
        .replace(
            [
                '\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}', '\u{ad}',
            ],
            "",
        )
}

pub(super) fn validate(text: &str) -> Result<()> {
    if text.chars().nth(MAX_CHARS).is_some() {
        return Err(Error::bad("反馈正文最多 4000 字，请精简后再试。"));
    }
    let text = normalized(text);
    if text.trim().is_empty() {
        return Err(Error::bad("请先填写反馈正文。"));
    }
    if text.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\t'))
            || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{200e}'|'\u{200f}')
    }) {
        return Err(Error::bad("反馈正文中含有不支持的控制字符。"));
    }
    static EMBED: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r#"(?i)(?:data\s*:\s*(?:image|application|audio|video|text)\s*/|;\s*base64\s*,|!\s*\[[^\]\n]*\]\s*[\[(]|!\[\[|<\s*(?:img|image|svg|picture|video|audio|source|iframe|object|embed)\b|iVBORw0KGgo|/9j/4[A-Za-z0-9+/]{8}|R0lGOD[dl]h|-----\s*(?:BEGIN|END)\s+[^-\n]*PRIVATE KEY)"#,
        )
    });
    if EMBED.is_match(&text) {
        return Err(Error::bad("反馈仅接受纯文字，请移除嵌入图片、附件或私钥。"));
    }
    Ok(())
}

// 还原 JSON 标点和 ASCII 字段名，仅用于核对，不改写用户的正常描述。
fn json_view(text: &str) -> std::borrow::Cow<'_, str> {
    static ESCAPED: LazyLock<Regex> =
        LazyLock::new(|| pattern(r#"(?i)\\+(?:u00([2-7][0-9a-f])|(["']))"#));
    ESCAPED.replace_all(text, |m: &Captures<'_>| {
        if let Some(hex) = m.get(1) {
            char::from(u8::from_str_radix(hex.as_str(), 16).unwrap()).to_string()
        } else {
            m[2].to_string()
        }
    })
}

// 仅在生成或核对报告时检查，用户主动保存的加密草稿仍可在本机修改。
pub(super) fn sanitize(input: &str) -> Result<String> {
    static RAW: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r#"(?i)["'](?:messages|contents|input|output|input_text|output_text|tool_calls|(?:request|response)[_-]?body|prompt|instructions|content)["']\s*[:：]\s*[\[{"']|["']role["']\s*[:：]\s*["'](?:user|assistant|system|developer|tool|model)["']|["']type["']\s*[:：]\s*["'](?:userMessage|agentMessage|input_text|output_text|function_call_output|response\.(?:output_text|reasoning(?:_summary)?_text|function_call_arguments)\.delta)["']"#,
        )
    });
    let plain = normalized(input);
    let shape = json_view(&plain);
    if RAW.is_match(&shape) {
        return Err(Error::bad("请移除原始对话或请求内容，改用文字描述问题。"));
    }
    let clean = mask_text(&plain);
    if shape != plain {
        let decoded = json_view(&clean);
        if decoded != clean && mask_text(&decoded) != decoded {
            return Err(Error::bad("请移除转义的私人字段，改用文字描述问题。"));
        }
    }
    Ok(clean)
}

static URL: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"(?i)(?:(?:https?|wss?|s?ftp|ssh|git|socks[45]?h?|phuket|vscode|codex)://|(?:mailto|javascript|tel):|www\.|//[a-z0-9_-]+\.|(?:[\p{L}\p{N}._%+!'-]+[@＠])?(?:localhost|\[[a-f0-9:.]+(?:%[a-z0-9_.-]+)?\]|(?:[0-9]{1,3}\.){3}[0-9]{1,3}|(?:[a-z0-9_-]+\.)+[a-z]{2,63})(?::[0-9]{1,5})?[/#?])[^\s<>"'\x60，。；！？、（）“”‘’「」《》)]+"#,
    )
});

static FILTERS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    vec![
        (pattern(r"(?i)FB1-[a-z0-9_-]{24,}"), "[查询码]"),
        (
            pattern(r"(?i)[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}"),
            "[会话编号]",
        ),
        (
            pattern(
                r#"(?i)(?:set-cookie|cookie|proxy-authorization|authorization)["']?\s*[:=：]\s*[^\r\n，。]+"#,
            ),
            "[凭据]",
        ),
        (
            pattern(r#"(?i)(?:bearer|basic)\s+[a-z0-9+_.~/-]+=*"#),
            "[凭据]",
        ),
        (
            // 字段名、分隔符和值必须同时存在。技术说明中单独出现的字段名不隐藏。
            pattern(concat!(
                r"(?i)(?:",
                r"(?:x[-_ ])?api[-_ ]?key|(?:(?:access|refresh|id|auth)[-_ ]?)?token|password|passwd|(?:client[-_ ]?)?secret",
                "|",
                r"(?:session|thread|turn|conversation|user|account|(?:previous[-_ ]?)?response|message|request)[-_ ]?id",
                "|",
                r"(?:prompt[-_ ]?)?cache[-_ ]?key|conversation[-_ ]?tag|x-codex-(?:window-id|turn-state|routing-hint)",
                "|",
                r"account|(?:account|user)[-_ ]?name|密码|密钥|令牌|口令|查询码|[账帐][号户]名?|用户名|(?:用户|会话|线程|响应|消息)[ \t]?(?:编号|号|ID)",
                r#")["'”’」]?\s*[:=：]\s*(?:"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|“[^”\n]*”|‘[^’\n]*’|「[^」\n]*」|[^\s,，;；。]+)"#,
            )),
            "[已隐藏]",
        ),
        (
            pattern(
                r"(?i)(^|[^a-z0-9_])(?:(?:sk-|[sr]k_(?:live|test)_|rk-|ccs-|gh[pousr]_|github_pat_|AKIA|AIza|rt_|xox[baprs]-)[a-z0-9_./+=-]{6,}|eyJ[a-z0-9_-]+\.[a-z0-9_-]+\.[a-z0-9_-]+)",
            ),
            "${1}[密钥]",
        ),
        (pattern(r"(?i)[a-f0-9]{32,}"), "[长标识]"),
        (
            pattern(r"[\p{L}\p{N}._%+!'-]+[@＠][\p{L}\p{N}.-]+\.[\p{L}]{2,}"),
            "[邮箱]",
        ),
        (
            pattern(r"(?:\+?86[- ]?)?1[3-9][0-9][ -]?[0-9]{4}[ -]?[0-9]{4}"),
            "[手机号]",
        ),
        (
            pattern(
                r"(?:\+[1-9][0-9]{0,2}[- .]?)?(?:\([0-9]{2,4}\)|0[0-9]{2,3}|[0-9]{3}[- .])[ -]?[0-9]{3,4}[- .]?[0-9]{4}|\+[1-9](?:[- .]?[0-9]){7,14}",
            ),
            "[电话]",
        ),
        (
            pattern(
                r#"(?i)(?:[a-z0-9_-]+\.)+(?:com|cn|net|org|io|dev|app|ai|co|me|info|tech|cloud|local|internal|test|invalid|example)\b(?::[0-9]+)?(?:[/?#][^\s<>"'\x60，。；！？、（）“”‘’「」《》]*)?"#,
            ),
            "[网址]",
        ),
    ]
});

fn addresses(text: &str) -> String {
    static IPV6: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r"(?i)\[[a-f0-9:.]+(?:%[a-z0-9_.-]+)?\](?::\d{1,5})?|[a-z0-9_]*:[a-z0-9_:]*:[a-z0-9_:.]*(?:%[a-z0-9_.-]+)?",
        )
    });
    static IPV4: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?::[0-9]{1,5})?(?:/[0-9]{1,2})?"));
    let text = IPV6.replace_all(text, |caps: &Captures<'_>| {
        let raw = &caps[0];
        // 整段名称一起核实，避免把 Report::build 的一部分识别成地址。
        let addr = raw
            .trim_start_matches('[')
            .split([']', '%'])
            .next()
            .unwrap_or("")
            .trim_end_matches('.');
        if addr.parse::<Ipv6Addr>().is_ok() {
            "[IP地址]".to_owned()
        } else if let Some((label, value)) = addr.split_once(':')
            && value.parse::<Ipv6Addr>().is_ok()
        {
            format!("{label}:[IP地址]")
        } else {
            raw.to_owned()
        }
    });
    IPV4.replace_all(&text, "[IP地址]").into_owned()
}

fn mask_text(plain: &str) -> String {
    static REFERENCE: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?i)(?:resp_|thread_|session_|msg_)[a-z0-9_-]{6,}"));
    let mut text = paths(&URL.replace_all(plain.trim(), "[网址]"));
    for (rule, replacement) in FILTERS.iter() {
        if let std::borrow::Cow::Owned(next) = rule.replace_all(&text, *replacement) {
            text = next;
        }
    }
    // 缩进之外再消除 HTML 标签及内联链接的开头，避免不支持缩进代码块的查看器误解析。
    let text = REFERENCE.replace_all(&text, |m: &Captures<'_>| {
        match m[0].to_ascii_lowercase().as_str() {
            "session_expired" | "session_not_found" | "thread_not_found" | "thread_not_loaded" => {
                m[0].to_owned()
            }
            _ => "[会话编号]".to_owned(),
        }
    });
    addresses(&text)
        .replace('<', "＜")
        .replace('>', "＞")
        .replace("](", "]（")
}
