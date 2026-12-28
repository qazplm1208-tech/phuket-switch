//! 旁路 JSON 解码。小帧走原生解析；大帧逐个词法单元检查，只投影统计需要的路径。
//! 投影不交给重试、协议转换或客户端；必须等完整根对象闭合且无尾随垃圾才采信。
use super::{Frame, Value, json, retry};

pub(in crate::proxy) struct JsonProbe {
    limit: usize,
    small: Vec<u8>,
    large: Option<Projection>,
}

impl JsonProbe {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            small: Vec::new(),
            large: None,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        if let Some(parser) = &mut self.large {
            parser.push(bytes);
        } else if self.small.len().saturating_add(bytes.len()) <= self.limit {
            self.small.extend_from_slice(bytes);
        } else {
            let mut parser = Projection::default();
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
        let result = match data {
            b"" => None,
            b"[DONE]" => Some(Frame::Done),
            _ => Some(match serde_json::from_slice::<Value>(data) {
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

#[derive(Default, PartialEq)]
enum Lex {
    #[default]
    Idle,
    String,
    Escape,
    Unicode(u8),
    Atom,
}

struct Level {
    array: bool,
    scope: String,
    key: String,
    value: Value,
}

#[derive(Default)]
struct Projection {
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

    fn end_string(&mut self) {
        self.lex = Lex::Idle;
        let key = matches!(self.need, Need::Key | Need::FirstKey);
        let text = if self.oversized {
            // 大文本只保留非空证据，不能把截短的类型、用量、标识或档位当成真值。
            match self.stack.last().map(|p| p.key.as_str()) {
                Some(
                    "type" | "text" | "output_text" | "content" | "delta" | "thinking"
                    | "partial_json" | "refusal" | "audio" | "transcript" | "data"
                    | "encrypted_content" | "partial_output",
                ) if !key => "…".to_owned(),
                _ => String::new(),
            }
        } else {
            self.token.push(b'"');
            let Ok(s) = serde_json::from_slice::<String>(&self.token) else {
                self.need = Need::Invalid;
                return;
            };
            s
        };
        if key {
            let parent = self.stack.last_mut().unwrap();
            parent.key = if keep(&parent.scope, &text) {
                text
            } else {
                String::new()
            };
            self.need = Need::Colon;
        } else {
            self.accept(Value::String(text));
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        if self.need == Need::Invalid || !self.valid_utf8(bytes) {
            self.need = Need::Invalid;
            return;
        }
        for &b in bytes {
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
                    if self.lex == Lex::String && b == b'"' {
                        self.end_string();
                        if self.need == Need::Invalid {
                            return;
                        }
                        continue;
                    }
                    self.lex = match self.lex {
                        Lex::String if b == b'\\' => Lex::Escape,
                        Lex::String if b >= 0x20 => Lex::String,
                        Lex::Escape if b == b'u' => Lex::Unicode(4),
                        Lex::Escape if b"\"\\/bfnrt".contains(&b) => Lex::String,
                        Lex::Unicode(n) if b.is_ascii_hexdigit() => {
                            if n == 1 {
                                Lex::String
                            } else {
                                Lex::Unicode(n - 1)
                            }
                        }
                        _ => {
                            self.need = Need::Invalid;
                            return;
                        }
                    };
                    if self.token.len() < 1024 {
                        self.token.push(b);
                    } else {
                        self.oversized = true;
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
