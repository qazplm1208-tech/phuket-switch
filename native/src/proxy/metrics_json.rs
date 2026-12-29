//! 旁路 JSON 解码。小帧走原生解析；大帧逐个词法单元检查，只投影统计需要的路径。
//! 投影不交给重试、协议转换或客户端；必须等完整根对象闭合且无尾随垃圾才采信。
use super::{Frame, Value, json, retry};

const TOKEN_LIMIT: usize = 1024;
const PLAIN_BLOCK: usize = 16;

pub(crate) struct JsonProbe {
    limit: usize,
    small: Vec<u8>,
    large: Option<Projection>,
    preview: Option<usize>,
}

impl JsonProbe {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            small: Vec::new(),
            large: None,
            preview: None,
        }
    }

    pub(crate) fn preview(&mut self, limit: usize) {
        // 显示已满时仍需识别真实非空增量，保持首字和末字时序。
        self.preview = Some(limit.max(2));
    }
    pub(super) fn measuring(&self) -> bool {
        self.preview.is_some()
    }
    pub fn push(&mut self, bytes: &[u8]) {
        if let Some(parser) = &mut self.large {
            parser.push(bytes);
        } else if self.small.len().saturating_add(bytes.len()) <= self.limit {
            self.small.extend_from_slice(bytes);
        } else {
            let mut parser = Projection {
                preview: self.preview.map(|left| {
                    Box::new(Preview {
                        left,
                        text: String::new(),
                    })
                }),
                ..Projection::default()
            };
            parser.push(&self.small);
            self.small = Vec::new();
            parser.push(bytes);
            self.large = Some(parser);
        }
    }

    pub fn finish(&mut self) -> Option<Frame> {
        if let Some(parser) = self.large.take() {
            return Some(parser.finish().map_or(Frame::Invalid, Frame::Large));
        }
        let data = self.small.trim_ascii();
        let json = if self.measuring() {
            self.small.as_slice()
        } else {
            data
        };
        let result = match data {
            b"" => None,
            b"[DONE]" => Some(Frame::Done),
            _ => Some(match serde_json::from_slice::<Value>(json) {
                Ok(v) if v.is_object() => Frame::Data(v),
                _ => Frame::Invalid,
            }),
        };
        self.small.clear();
        result
    }
}

// 每层只保留固定字段，数组只留一个能证明有输出的样本；不按正文长度或数组长度分配。
fn keep(parent: &str, key: &str) -> bool {
    match parent {
        "$" if matches!(key, "response" | "message" | "item" | "part") => true,
        "$" | "response" | "message" => matches!(
            key,
            "type"
                | "status"
                | "status_code"
                | "code"
                | "id"
                | "model"
                | "service_tier"
                | "error"
                | "usage"
                | "usageMetadata"
                | "prompt_cache_diagnostics"
                | "retry_after"
                | "retry_after_ms"
                | "headers"
                | "output"
                | "output_text"
                | "choices"
                | "candidates"
                | "delta"
                | "content"
                | "tool_calls"
                | "function_call"
                | "text"
                | "audio"
                | "transcript"
                | "data"
                | "refusal"
                | "encrypted_content"
                | "partial_output"
        ),
        "error" => matches!(
            key,
            "type"
                | "code"
                | "status"
                | "status_code"
                | "retry_after"
                | "retry_after_ms"
                | "headers"
        ),
        "headers" => matches!(key, "retry-after" | "Retry-After"),
        "prompt_cache_diagnostics" => matches!(
            key,
            "type" | "reason" | "cache_missed_tokens" | "comparison_reusable_tokens"
        ),
        "usage" | "usageMetadata" => matches!(
            key,
            "promptTokenCount"
                | "candidatesTokenCount"
                | "thoughtsTokenCount"
                | "cachedContentTokenCount"
                | "totalTokenCount"
                | "input_tokens"
                | "output_tokens"
                | "prompt_tokens"
                | "completion_tokens"
                | "total_tokens"
                | "input_tokens_details"
                | "prompt_tokens_details"
                | "output_tokens_details"
                | "cache_read_input_tokens"
                | "cache_creation_input_tokens"
                | "prompt_cache_hit_tokens"
        ),
        "input_tokens_details" | "prompt_tokens_details" | "output_tokens_details" => matches!(
            key,
            "cached_tokens" | "cache_write_tokens" | "reasoning_tokens"
        ),
        "output" | "item" => matches!(
            key,
            "type"
                | "role"
                | "status"
                | "content"
                | "text"
                | "summary"
                | "encrypted_content"
                | "refusal"
        ),
        "choices" => matches!(key, "delta" | "message"),
        "delta" => matches!(
            key,
            "text" | "partial_json" | "thinking" | "content" | "tool_calls"
        ),
        "candidates" => key == "content",
        "content" => matches!(key, "text" | "refusal" | "parts"),
        "part" | "parts" => matches!(key, "text" | "refusal"),
        _ => false,
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Need {
    #[default]
    Value,
    FirstKey,
    Key,
    Colon,
    FirstItem,
    Separator,
    Done,
    Invalid,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Lex {
    #[default]
    Idle,
    String,
    Escape,
    Unicode(u8),
    AfterD,
    HighTail(u8),
    PairSlash,
    PairU,
    LowD,
    LowSecond,
    Atom,
}

impl Lex {
    // Unicode 转义先辨别前两位：D8..DB 为高代理项，后面必须紧接 DC..DF。
    // 普通投影已丢弃长字符串时也走同一检查，不能依赖最后一次字符串解码。
    #[inline]
    fn advance(self, b: u8) -> Option<Self> {
        use Lex::*;
        Some(match (self, b) {
            (String, b'\\') => Escape,
            (String, 0x20..) => String,
            (Escape, b'u') => Unicode(4),
            (Escape, b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => String,
            (Unicode(4), b'd' | b'D') => AfterD,
            (AfterD, b'0'..=b'7') => Unicode(2),
            (AfterD, b'8'..=b'9' | b'a'..=b'b' | b'A'..=b'B') => HighTail(2),
            (HighTail(2), _) if b.is_ascii_hexdigit() => HighTail(1),
            (HighTail(1), _) if b.is_ascii_hexdigit() => PairSlash,
            (PairSlash, b'\\') => PairU,
            (PairU, b'u') => LowD,
            (LowD, b'd' | b'D') => LowSecond,
            (LowSecond, b'c'..=b'f' | b'C'..=b'F') => Unicode(2),
            (Unicode(1), _) if b.is_ascii_hexdigit() => String,
            (Unicode(n @ 2..=4), _) if b.is_ascii_hexdigit() => Unicode(n - 1),
            _ => return None,
        })
    }
}

struct Level {
    array: bool,
    scope: String,
    key: String,
    value: Value,
}

// 只有检测端需要答案预览。整个大帧共享一个 UTF-16 预算；跳过的内容仍完整校验。
struct Preview {
    left: usize,
    text: String,
}

impl Preview {
    fn append(&mut self, text: &str) {
        if self.left == 0 {
            return;
        }
        let mut end = 0;
        for ch in text.chars() {
            if ch.len_utf16() > self.left {
                self.left = 0;
                break;
            }
            self.left -= ch.len_utf16();
            end += ch.len_utf8();
        }
        self.text.push_str(&text[..end]);
    }

    // 投影仍只保留一个数组样本。按原顺序合并可见片段，不能把最后一项冒充全文。
    fn join(scope: &str, first: &mut Value, next: &Value) -> bool {
        let path = match scope {
            "content" | "parts" => "/text",
            "output" => "/content/0/text",
            "candidates" => "/content/parts/0/text",
            _ => return false,
        };
        let Some(Value::String(text)) = first.pointer_mut(path) else {
            return false;
        };
        if let Some(part) = next.pointer(path).and_then(Value::as_str) {
            text.push_str(part);
        }
        !text.is_empty()
    }
}

#[derive(Default)]
struct Projection {
    preview: Option<Box<Preview>>,
    stack: Vec<Level>,
    root: Value,
    need: Need,
    lex: Lex,
    token: Vec<u8>,
    oversized: bool,
    utf8_tail: Vec<u8>,
}

impl Projection {
    fn finish(self) -> Option<Value> {
        (self.need == Need::Done && self.utf8_tail.is_empty() && self.root.is_object())
            .then_some(self.root)
    }

    // 被跳过的长字符串也必须是合法 UTF-8。只跨块保留最后一个未完字符。
    fn valid_utf8(&mut self, mut bytes: &[u8]) -> bool {
        while !self.utf8_tail.is_empty() && !bytes.is_empty() {
            self.utf8_tail.push(bytes[0]);
            bytes = &bytes[1..];
            match std::str::from_utf8(&self.utf8_tail) {
                Ok(_) => self.utf8_tail.clear(),
                Err(e) if e.error_len().is_some() => return false,
                _ => (),
            }
        }
        if let Err(e) = std::str::from_utf8(bytes) {
            if e.error_len().is_some() {
                return false;
            }
            self.utf8_tail.extend_from_slice(&bytes[e.valid_up_to()..]);
        }
        true
    }

    fn open(&mut self, array: bool) {
        if self.stack.len() >= 128 {
            self.need = Need::Invalid;
            return;
        }
        let scope = match self.stack.last() {
            None => "$".to_owned(),
            Some(parent) if parent.array && !array => parent.scope.clone(),
            Some(parent) if parent.array => String::new(),
            Some(parent) if parent.scope == "choices" && parent.key == "message" => {
                "delta".to_owned()
            }
            Some(parent) => parent.key.clone(),
        };
        let value = if scope.is_empty() {
            Value::Null
        } else if array {
            json!([])
        } else {
            json!({})
        };
        self.stack.push(Level {
            array,
            scope,
            value,
            key: String::new(),
        });
        self.need = if array {
            Need::FirstItem
        } else {
            Need::FirstKey
        };
    }

    fn accept(&mut self, value: Value) {
        let Some(parent) = self.stack.last_mut() else {
            self.root = value;
            self.need = Need::Done;
            return;
        };
        self.need = Need::Separator;
        if parent.scope.is_empty() {
            return;
        }
        if let Value::Array(items) = &mut parent.value {
            if self.preview.is_some()
                && let Some(first) = items.first_mut()
                && Preview::join(&parent.scope, first, &value)
            {
                return;
            }
            if items.is_empty() {
                items.push(value);
            } else if (parent.scope == "output"
                && (!retry::output(&parent.value)
                    || value["content"][0]["text"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())))
                || (matches!(parent.scope.as_str(), "content" | "parts")
                    && value["text"].as_str().is_some_and(|s| !s.is_empty()))
                || (parent.scope == "candidates"
                    && value["content"]["parts"][0]["text"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty()))
            {
                parent.value[0] = value;
            }
        } else if !parent.key.is_empty() {
            parent.value[std::mem::take(&mut parent.key)] = value;
        }
    }

    fn visible(&self) -> bool {
        self.preview.is_some()
            && !matches!(self.need, Need::Key | Need::FirstKey)
            && self.stack.last().is_some_and(|p| {
                matches!(
                    (p.scope.as_str(), p.key.as_str()),
                    ("$" | "response" | "message", "output_text")
                        | ("$", "delta")
                        | ("content" | "parts", "text")
                        | ("delta", "text" | "content" | "thinking" | "partial_json")
                )
            })
    }

    // 在完整字符和完整转义的边界分段解码，避免为巨大字符串留存整份原文。
    // 代理对和所有转义已在词法阶段检查。预览填满后不再重复构造解码字符串。
    fn segment(&mut self) -> bool {
        if self.visible()
            && let Some(preview) = &mut self.preview
            && preview.left > 0
        {
            if self.token.contains(&b'\\') {
                self.token.push(b'"');
                let Ok(part) = serde_json::from_slice::<String>(&self.token) else {
                    return false;
                };
                preview.append(&part);
            } else {
                let Ok(part) = std::str::from_utf8(&self.token[1..]) else {
                    return false;
                };
                preview.append(part);
            }
        }
        self.token.truncate(1);
        self.oversized = true;
        true
    }

    fn end_string(&mut self) {
        self.lex = Lex::Idle;
        let key = matches!(self.need, Need::Key | Need::FirstKey);
        let part = if !self.oversized || self.preview.is_some() {
            self.token.push(b'"');
            let Ok(s) = serde_json::from_slice::<String>(&self.token) else {
                self.need = Need::Invalid;
                return;
            };
            s
        } else {
            String::new()
        };
        let text = if self.visible() {
            let preview = self.preview.as_mut().unwrap();
            preview.append(&part);
            std::mem::take(&mut preview.text)
        } else if self.oversized {
            // 大文本只保留非空证据，不能把截短的类型、用量、标识或档位当成真值。
            match self.stack.last().map(|p| p.key.as_str()) {
                Some("error") if self.preview.is_some() && !key => "…".to_owned(),
                Some(
                    "type" | "text" | "output_text" | "content" | "delta" | "thinking"
                    | "partial_json" | "refusal" | "audio" | "transcript" | "data"
                    | "encrypted_content" | "partial_output",
                ) if !key => "…".to_owned(),
                _ => String::new(),
            }
        } else {
            part
        };
        if key {
            let parent = self.stack.last_mut().unwrap();
            let diagnosis = self.preview.is_some()
                && matches!(
                    (parent.scope.as_str(), text.as_str()),
                    ("$", "modelVersion" | "model_version")
                        | ("choices", "finish_reason")
                        | ("candidates", "finishReason")
                        | (
                            "$" | "response" | "message",
                            "stop_reason" | "ok" | "success"
                        )
                        | ("delta", "stop_reason")
                );
            parent.key = if diagnosis || keep(&parent.scope, &text) {
                text
            } else {
                String::new()
            };
            self.need = Need::Colon;
        } else {
            self.accept(Value::String(text));
        }
    }

    // 整块都在普通字符串中才批量复制；引号、反斜线和控制字符交回逐字节检查。
    // 有预览时不得越过分段边界。UTF-8 仍按完整原始输入（含跨块余字节）校验。
    fn plain_run<'a>(&mut self, bytes: &'a [u8]) -> &'a [u8] {
        let room = TOKEN_LIMIT.saturating_sub(self.token.len());
        let part = if self.preview.is_some() {
            &bytes[..room.min(bytes.len())]
        } else {
            bytes
        };
        let mut n = 0;
        for block in part.as_chunks::<PLAIN_BLOCK>().0 {
            let mut special = false;
            for &b in block {
                special |= (b < 0x20) | (b == b'"') | (b == b'\\');
            }
            if special {
                break;
            }
            n += PLAIN_BLOCK;
        }
        if n != 0 {
            self.token.extend_from_slice(&bytes[..n.min(room)]);
            self.oversized |= n > room;
        }
        &bytes[n..]
    }

    fn push(&mut self, mut bytes: &[u8]) {
        if self.need == Need::Invalid || !self.valid_utf8(bytes) {
            self.need = Need::Invalid;
            return;
        }
        while let Some((&b, rest)) = bytes.split_first() {
            bytes = rest;
            match self.lex {
                Lex::Idle => (),
                Lex::Atom => {
                    if !matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                        if self.token.len() >= 128 {
                            self.need = Need::Invalid;
                            return;
                        }
                        self.token.push(b);
                        continue;
                    }
                    let Ok(v) = serde_json::from_slice::<Value>(&self.token) else {
                        self.need = Need::Invalid;
                        return;
                    };
                    self.lex = Lex::Idle;
                    self.accept(v);
                }
                _ => {
                    if self.lex == Lex::String {
                        if b == b'"' {
                            self.end_string();
                            if self.need == Need::Invalid {
                                return;
                            }
                            continue;
                        }
                        if self.preview.is_some()
                            && self.token.len() >= TOKEN_LIMIT
                            && (b & 0xc0) != 0x80
                            && !self.segment()
                        {
                            self.need = Need::Invalid;
                            return;
                        }
                    }
                    let Some(next) = self.lex.advance(b) else {
                        self.need = Need::Invalid;
                        return;
                    };
                    self.lex = next;
                    if self.token.len() < TOKEN_LIMIT || self.preview.is_some() {
                        self.token.push(b);
                    } else {
                        self.oversized = true;
                    }
                    // 每个块只试探一次，密集转义不会反复扫描同一段。
                    if bytes.len().is_multiple_of(PLAIN_BLOCK)
                        && bytes.len() >= PLAIN_BLOCK
                        && self.lex == Lex::String
                    {
                        bytes = self.plain_run(bytes);
                    }
                    continue;
                }
            }
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                continue;
            }
            match (self.need, b) {
                (Need::FirstKey | Need::FirstItem | Need::Separator, b'}' | b']') => {
                    let level = self.stack.pop().unwrap();
                    if level.array != (b == b']') {
                        self.need = Need::Invalid;
                        return;
                    }
                    self.accept(level.value);
                }
                (Need::Separator, b',') => {
                    self.need = if self.stack.last().unwrap().array {
                        Need::Value
                    } else {
                        Need::Key
                    }
                }
                (Need::Colon, b':') => self.need = Need::Value,
                (Need::FirstKey | Need::Key | Need::FirstItem | Need::Value, b'"') => {
                    self.token.clear();
                    self.token.push(b);
                    self.oversized = false;
                    self.lex = Lex::String;
                }
                (Need::Value | Need::FirstItem, b'{' | b'[') => {
                    self.open(b == b'[');
                    if self.need == Need::Invalid {
                        return;
                    }
                }
                (Need::Value | Need::FirstItem, b'-' | b'0'..=b'9' | b't' | b'f' | b'n') => {
                    self.token.clear();
                    self.token.push(b);
                    self.lex = Lex::Atom;
                }
                _ => {
                    self.need = Need::Invalid;
                    return;
                }
            }
        }
    }
}
