use super::{Direction, to_claude::ToClaude, to_openai::ToOpenAi};
use crate::{Error, Result};
use serde::Serialize;
use serde_json::Value;

const MAX_EVENT_BYTES: usize = 16 * 1024 * 1024;
pub(super) const FAILURE_MESSAGE: &str = "上游模型流式响应失败。";

pub(super) fn stream_error() -> Error {
    Error::upstream(FAILURE_MESSAGE)
}

#[derive(Serialize)]
struct Event<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    sequence_number: Option<u64>,
    #[serde(flatten)]
    fields: Value,
}

pub(super) fn emit(
    out: &mut Vec<u8>,
    kind: &str,
    sequence: Option<u64>,
    fields: Value,
) -> Result<()> {
    // 事件名来自本地协议枚举，绝不把上游传来的 event 字段拼进头部。
    out.extend_from_slice(b"event: ");
    out.extend_from_slice(kind.as_bytes());
    out.extend_from_slice(b"\ndata: ");
    serde_json::to_writer(
        &mut *out,
        &Event {
            kind,
            sequence_number: sequence,
            fields,
        },
    )?;
    out.extend_from_slice(b"\n\n");
    Ok(())
}

enum Stream {
    OpenAi(ToOpenAi),
    Claude(ToClaude),
    End { failed: bool },
}

/// 每个上游响应各用一个实例。push 只产出完整 SSE 事件；同一批的首个终态之后不再输出。
/// 流已经开始时，解析失败或上游截断也要返回客户端协议的失败终帧，不能退回普通 JSON。
pub struct Translator {
    decoder: Decoder,
    stream: Stream,
}

impl Translator {
    pub fn new(direction: Direction, model: &str) -> Self {
        let stream = match direction {
            Direction::OpenAiToClaude => Stream::OpenAi(ToOpenAi::new(model)),
            Direction::ClaudeToOpenAi => Stream::Claude(ToClaude::new(model)),
        };
        Self {
            decoder: Decoder::default(),
            stream,
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<u8>> {
        self.process(chunk, false)
    }

    /// 处理没有末尾空行的事件。只有明确的协议终态才算完成，单独的 [DONE] 不算。
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        self.process(&[], true)
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.stream, Stream::End { .. })
    }

    pub fn is_failed(&self) -> bool {
        matches!(self.stream, Stream::End { failed: true })
    }

    fn process(&mut self, chunk: &[u8], eof: bool) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if self.is_finished() {
            return Ok(out);
        }
        let result = self
            .decoder
            .feed(chunk, eof, |event| match &mut self.stream {
                Stream::OpenAi(state) => state.convert(event, &mut out),
                Stream::Claude(state) => state.convert(event, &mut out),
                Stream::End { .. } => Ok(true),
            });
        match result {
            Ok(false) if !eof => return Ok(out),
            Ok(true) => self.stream = Stream::End { failed: false },
            _ => {
                match &mut self.stream {
                    Stream::OpenAi(state) => state.failure(&mut out)?,
                    Stream::Claude(state) => state.failure(&mut out)?,
                    Stream::End { .. } => {}
                }
                self.stream = Stream::End { failed: true };
            }
        }
        self.decoder = Decoder::default();
        Ok(out)
    }
}

/// 在原始字节上分行，等整个事件收齐后再解码 JSON，允许任意 UTF-8 与 CRLF 切分。
/// 只限制单个未完成事件的字节数，不限制整条流的长度。
#[derive(Default)]
struct Decoder {
    partial: Vec<u8>,
    data: Vec<u8>,
    event: String,
    size: usize,
    has_data: bool,
    skip_lf: bool,
    seen_line: bool,
}

impl Decoder {
    fn feed(
        &mut self,
        mut bytes: &[u8],
        eof: bool,
        mut accept: impl FnMut(Value) -> Result<bool>,
    ) -> Result<bool> {
        while !bytes.is_empty() {
            if std::mem::take(&mut self.skip_lf) && bytes[0] == b'\n' {
                bytes = &bytes[1..];
                continue;
            }
            let len = bytes
                .iter()
                .position(|&b| b == b'\r' || b == b'\n')
                .unwrap_or(bytes.len());
            let (piece, rest) = bytes.split_at(len);
            self.size += len + usize::from(!rest.is_empty());
            if self.size > MAX_EVENT_BYTES {
                return Err(stream_error());
            }
            if rest.is_empty() {
                self.partial.extend_from_slice(piece);
                break;
            }
            self.skip_lf = rest[0] == b'\r';
            bytes = &rest[1..];
            let event = if self.partial.is_empty() {
                self.line(piece)?
            } else {
                let mut line = std::mem::take(&mut self.partial);
                line.extend_from_slice(piece);
                let event = self.line(&line)?;
                if line.capacity() <= 64 * 1024 {
                    line.clear();
                    self.partial = line;
                }
                event
            };
            if let Some(event) = event
                && accept(event)?
            {
                return Ok(true);
            }
        }
        if eof {
            if !self.partial.is_empty() {
                let line = std::mem::take(&mut self.partial);
                if let Some(event) = self.line(&line)?
                    && accept(event)?
                {
                    return Ok(true);
                }
            }
            if let Some(event) = self.dispatch()? {
                return accept(event);
            }
        }
        Ok(false)
    }

    fn line(&mut self, mut line: &[u8]) -> Result<Option<Value>> {
        if !std::mem::replace(&mut self.seen_line, true) {
            line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
        }
        if line.is_empty() {
            return self.dispatch();
        }
        if let Some(data) = line.strip_prefix(b"data:") {
            if self.has_data {
                self.data.push(b'\n');
            }
            self.has_data = true;
            self.data
                .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
        } else if let Some(event) = line.strip_prefix(b"event:") {
            self.event.clear();
            self.event.push_str(
                std::str::from_utf8(event)
                    .map_err(|_| stream_error())?
                    .trim(),
            );
        }
        Ok(None)
    }

    fn dispatch(&mut self) -> Result<Option<Value>> {
        self.size = 0;
        let mut event = None;
        if self.has_data && self.data.trim_ascii() != b"[DONE]" {
            let mut parsed: Value =
                serde_json::from_slice(&self.data).map_err(|_| stream_error())?;
            if !parsed.is_object() {
                return Err(stream_error());
            }
            if parsed["type"].as_str().is_none_or(str::is_empty) {
                parsed["type"] = Value::String(std::mem::take(&mut self.event));
            }
            event = Some(parsed);
        }
        self.has_data = false;
        self.data.clear();
        self.event.clear();
        if self.data.capacity() > 64 * 1024 {
            self.data = Vec::new();
        }
        if self.event.capacity() > 64 * 1024 {
            self.event = String::new();
        }
        Ok(event)
    }
}
