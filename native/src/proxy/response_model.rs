//! 仅在交付同协议聚合响应时恢复模型标识。按 JSON 层级识别协议字段，
//! 原文、工具入参、SSE 行和换行保持原样；不为一个模型名缓存整个响应或事件。
use super::{CLAUDE, GOOGLE, routing::Plan};
use bytes::Bytes;

#[derive(Clone, Copy)]
enum Format {
    Responses,
    Completions,
    Messages,
    Gemini,
}

pub(super) struct ModelRewrite {
    alias: Vec<u8>,
    format: Format,
    lines: Option<Lines>,
    json: JsonPath,
}

impl ModelRewrite {
    pub fn new(plan: &Plan, sse: bool) -> Option<Self> {
        if !plan.aggregated
            || plan.target.as_deref() == Some(&plan.model)
            || plan.len() != 1
            || plan.provider(0)["protocol"] != plan.source
        {
            return None;
        }
        let format = match plan.source.as_str() {
            GOOGLE => Format::Gemini,
            CLAUDE => Format::Messages,
            _ if plan.route == "/v1/chat/completions" => Format::Completions,
            _ => Format::Responses,
        };
        Some(Self {
            alias: serde_json::to_vec(&plan.model).ok()?,
            format,
            lines: sse.then(Lines::default),
            json: JsonPath::default(),
        })
    }

    pub fn push(&mut self, bytes: Bytes) -> Bytes {
        let mut out = Vec::new();
        let mut start = 0;
        for (i, &b) in bytes.iter().enumerate() {
            let hiding = self.json.string == StringKind::Model;
            if let Some(lines) = &mut self.lines {
                match lines.byte(b) {
                    Line::Data => (),
                    Line::Reset => {
                        self.json = JsonPath::default();
                        if hiding {
                            start = i;
                        }
                        continue;
                    }
                    Line::Ignore => continue,
                }
            }
            self.json.byte(b, self.format);
            match (hiding, self.json.string == StringKind::Model) {
                (false, true) => {
                    out.extend_from_slice(&bytes[start..i]);
                    out.extend_from_slice(&self.alias);
                }
                (true, false) => start = i + 1,
                _ => (),
            }
        }
        if self.json.string == StringKind::Model {
            return Bytes::from(out);
        }
        if out.is_empty() {
            return bytes.slice(start..);
        }
        out.extend_from_slice(&bytes[start..]);
        out.into()
    }
}

enum Line {
    Data,
    Reset,
    Ignore,
}

#[derive(Default)]
struct Lines {
    prefix: Vec<u8>,
    prev_cr: bool,
    started: bool,
}

impl Lines {
    fn byte(&mut self, b: u8) -> Line {
        if std::mem::replace(&mut self.prev_cr, b == b'\r') && b == b'\n' {
            return Line::Ignore;
        }
        if matches!(b, b'\r' | b'\n') {
            self.started = true;
            let empty = self.prefix.is_empty();
            self.prefix.clear();
            return if empty { Line::Reset } else { Line::Ignore };
        }
        if self.prefix == b"data:" {
            return Line::Data;
        }
        if self.prefix.len() < 5 {
            self.prefix.push(b);
            if !self.started && self.prefix == b"\xef\xbb\xbf" {
                self.started = true;
                self.prefix.clear();
            }
        }
        Line::Ignore
    }
}

#[derive(Default, PartialEq)]
enum StringKind {
    #[default]
    None,
    Key,
    Model,
    Other,
}

#[derive(Default, PartialEq)]
enum Field {
    #[default]
    Other,
    Envelope,
    Model,
}

#[derive(Default)]
struct JsonPath {
    depth: usize,
    root_array: bool,
    envelope: bool,
    next_key: bool,
    field: Field,
    string: StringKind,
    escaped: bool,
    key: Vec<u8>,
}

impl JsonPath {
    fn field(&self, format: Format, root: usize) -> Field {
        // 仅协议字段名需要解码。超长键、正文及工具字符串从不进入缓冲区。
        let decoded;
        let key = if self.key.contains(&b'\\') {
            let Ok(value) = serde_json::from_slice::<String>(&self.key) else {
                return Field::Other;
            };
            decoded = value;
            decoded.as_bytes()
        } else {
            &self.key[1..self.key.len() - 1]
        };
        match (format, key) {
            (Format::Responses, b"response") | (Format::Messages, b"message")
                if self.depth == root =>
            {
                Field::Envelope
            }
            (Format::Gemini, b"modelVersion" | b"model_version") => Field::Model,
            (Format::Gemini, _) => Field::Other,
            (_, b"model") => Field::Model,
            _ => Field::Other,
        }
    }

    fn byte(&mut self, b: u8, format: Format) {
        let root = 1 + usize::from(self.root_array);
        if self.string != StringKind::None {
            if self.string == StringKind::Key && self.key.len() < 96 {
                self.key.push(b);
            }
            if self.escaped {
                self.escaped = false;
            } else if b == b'\\' {
                self.escaped = true;
            } else if b == b'"' {
                self.field = if self.string == StringKind::Key && self.key.len() < 96 {
                    self.field(format, root)
                } else {
                    Field::Other
                };
                self.string = StringKind::None;
            }
            return;
        }
        match b {
            b'{' | b'[' => {
                if self.depth == 0 {
                    self.root_array = b == b'[' && matches!(format, Format::Gemini);
                }
                if self.depth == root {
                    self.envelope = b == b'{' && self.field == Field::Envelope;
                }
                self.depth += 1;
                self.next_key = b == b'{';
            }
            b'}' | b']' => {
                self.depth = self.depth.saturating_sub(1);
                if self.depth <= root {
                    self.envelope = false;
                }
                self.next_key = false;
            }
            b',' => self.next_key = true,
            b'"' => {
                self.string = if self.next_key
                    && (self.depth == root || self.depth == root + 1 && self.envelope)
                {
                    self.key.clear();
                    self.key.push(b);
                    StringKind::Key
                } else if self.field == Field::Model {
                    StringKind::Model
                } else {
                    StringKind::Other
                };
                self.next_key = false;
            }
            b':' | b' ' | b'\t' | b'\r' | b'\n' => return,
            _ => self.next_key = false,
        }
        self.field = Field::Other;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewrite(parts: impl IntoIterator<Item = Bytes>, sse: bool) -> Vec<u8> {
        let mut rewrite = ModelRewrite {
            alias: b"\"pks-ag-test\"".to_vec(),
            format: Format::Responses,
            lines: sse.then(Lines::default),
            json: JsonPath::default(),
        };
        let mut out = Vec::new();
        for part in parts {
            out.extend_from_slice(&rewrite.push(part));
        }
        out
    }

    #[test]
    fn every_boundary_preserves_whitespace_escapes_and_non_data_fields() {
        let message = r#"{ "re\u0073ponse":{"x":{"model":"same"},"mo\u0064el" : "sa\"me","output":[{"role":"assistant","content":"\"model\":\"same\"","model":"same"}]}, "item":{"model":"same"} }"#;
        let wanted = message.replacen(r#""sa\"me""#, r#""pks-ag-test""#, 1);
        for sse in [false, true] {
            let envelope = |s: &str| {
                if sse {
                    format!(
                        "\u{feff}: model\r\nid: {{\"model\":\"same\"}}\r\nevent: response.created\r\ndata: {s}\r\n\r\ndata: {s}\r\rdata: [DONE]\n\n"
                    )
                } else {
                    s.to_owned()
                }
            };
            let input = Bytes::from(envelope(message));
            let output = envelope(&wanted);
            for split in 0..=input.len() {
                let actual = rewrite([input.slice(..split), input.slice(split..)], sse);
                assert_eq!(actual, output.as_bytes(), "分段位置 {split}");
            }
            let actual = rewrite((0..input.len()).map(|i| input.slice(i..i + 1)), sse);
            assert_eq!(actual, output.as_bytes());
        }
    }
}
