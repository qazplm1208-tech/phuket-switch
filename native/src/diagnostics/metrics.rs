//! 实验室和连接检测的共用观测器。首字按实际文本到达计时，不把响应头、心跳或创建事件算作首字。
use super::{MAX_ID, array, number, s};
use serde_json::{Value, json};

fn tokens(v: &Value) -> Option<u64> {
    number(v)
        .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= MAX_ID as f64)
        .map(|v| v as u64)
}

pub(super) fn error(code: &str, message: &str) -> Value {
    json!({"code":code,"httpStatus":null,"networkCode":null,"upstreamType":null,"upstreamCode":null,"message":message})
}

fn detail(v: &Value) -> &Value {
    [&v["error"], &v["response"]["error"], &v["message"]["error"]]
        .into_iter()
        .find(|e| !e.is_null())
        .unwrap_or(v)
}

fn reported_status(v: &Value) -> u16 {
    let e = detail(v);
    for status in [
        &v["status"],
        &v["status_code"],
        &e["status"],
        &e["status_code"],
        &v["response"]["status_code"],
        &v["response"]["status"],
        &e["code"],
        &v["code"],
    ] {
        if let Some(code) = tokens(status).filter(|v| (400..600).contains(v)) {
            return code as u16;
        }
    }
    for code in [
        s(e, "code"),
        s(v, "code"),
        s(e, "type"),
        s(&v["response"], "code"),
    ] {
        match code {
            "rate_limit_error" | "rate_limit_exceeded" | "too_many_requests" => return 429,
            "overloaded_error" => return 529,
            "server_error" | "bad_gateway" => return 502,
            "service_unavailable" => return 503,
            "timeout" | "gateway_timeout" => return 504,
            "previous_response_not_found" => return 400,
            _ => {}
        }
    }
    // 仅供诊断显示，不把流内推断状态码用作重新提交的依据。
    if [s(e, "code"), s(e, "type")].iter().any(|v| {
        matches!(
            *v,
            "invalid_parameter"
                | "invalid_request_error"
                | "unsupported_parameter"
                | "unknown_parameter"
                | "unrecognized_parameter"
                | "invalid_argument"
                | "invalid_value"
        )
    }) {
        400
    } else {
        200
    }
}

pub(super) fn upstream_error(data: &Value, http: Option<u16>) -> Value {
    let code = http.map_or_else(|| "UPSTREAM_ERROR".into(), |v| format!("HTTP_{v}"));
    let fallback = http.map_or_else(
        || "上游报告推理失败。".into(),
        |v| format!("上游返回 HTTP {v}。"),
    );
    let e = detail(data);
    let message = [
        s(e, "message"),
        s(data, "message"),
        s(data, "reason"),
        data.as_str().unwrap_or_default(),
    ]
    .into_iter()
    .map(str::trim)
    .find(|v| !v.is_empty())
    .unwrap_or(&fallback);
    let mut err = error(&code, message);
    err["httpStatus"] = json!(http.unwrap_or_else(|| reported_status(data)));
    for (source, dest) in [("type", "upstreamType"), ("code", "upstreamCode")] {
        let field = if e[source].is_null() {
            &data[source]
        } else {
            &e[source]
        };
        if field.is_string() {
            err[dest] = field.clone();
        } else if field.is_number() {
            err[dest] = json!(field.to_string());
        }
    }
    err
}

#[derive(Default)]
pub(super) struct Metrics {
    pub text: String,
    limit: usize,
    length: usize,
    pub first: Option<u64>,
    first_text: Option<u64>,
    last_text: Option<u64>,
    raw_input: Option<u64>,
    cache_read: u64,
    cache_write: u64,
    cached: Option<u64>,
    pub output: Option<u64>,
    reasoning: u64,
    pub tier: Option<String>,
    pub terminal: bool,
    pub failure: Option<Value>,
}

impl Metrics {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    pub fn input(&self) -> Option<u64> {
        self.raw_input
            .map(|n| n + self.cache_read + self.cache_write)
    }

    pub fn cache_pct(&self) -> Option<f64> {
        let (n, read) = (self.input()?, self.cached?);
        Some(if n > 0 {
            (1000.0 * read.min(n) as f64 / n as f64).round() / 10.0
        } else {
            0.0
        })
    }

    pub fn decode_rate(&self) -> Option<f64> {
        let duration = self.last_text?.checked_sub(self.first_text?)?;
        let tokens = self.output?.checked_sub(self.reasoning + 1)?;
        (duration > 0 && tokens > 0).then(|| 1000.0 * tokens as f64 / duration as f64)
    }

    fn token(&mut self, value: &Value, ms: u64) {
        let Some(text) = value.as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        self.first.get_or_insert(ms);
        if self.length >= self.limit {
            return;
        }
        let mut end = 0;
        for c in text.chars() {
            if self.length + c.len_utf16() > self.limit {
                self.length = self.limit;
                break;
            }
            self.length += c.len_utf16();
            end += c.len_utf8();
        }
        self.text.push_str(&text[..end]);
    }

    fn usage(&mut self, u: &Value) {
        let read = tokens(&u["cache_read_input_tokens"]);
        self.raw_input = tokens(&u["promptTokenCount"])
            .or_else(|| tokens(&u["input_tokens"]))
            .or_else(|| tokens(&u["prompt_tokens"]))
            .or(self.raw_input);
        self.cache_read = read.unwrap_or(self.cache_read);
        self.cache_write = tokens(&u["cache_creation_input_tokens"]).unwrap_or(self.cache_write);
        self.cached = read
            .or_else(|| tokens(&u["cachedContentTokenCount"]))
            .or_else(|| tokens(&u["input_tokens_details"]["cached_tokens"]))
            .or_else(|| tokens(&u["prompt_tokens_details"]["cached_tokens"]))
            .or(self.cached);
        self.reasoning =
            tokens(&u["output_tokens_details"]["reasoning_tokens"]).unwrap_or(self.reasoning);
        if let Some(n) = tokens(&u["candidatesTokenCount"])
            .or_else(|| tokens(&u["output_tokens"]))
            .or_else(|| tokens(&u["completion_tokens"]))
        {
            self.output = Some(n + tokens(&u["thoughtsTokenCount"]).unwrap_or_default());
        }
    }

    pub fn observe(&mut self, v: &Value, event: &str, ms: u64) {
        let kind = v["type"]
            .as_str()
            .filter(|v| !v.is_empty())
            .unwrap_or(event);
        let response = if v["response"].is_object() {
            &v["response"]
        } else {
            &v["message"]
        };
        let failed = matches!(kind, "response.failed" | "error" | "response.cancelled")
            || event == "error"
            || response["status"] == "failed"
            || v["status"] == "failed"
            || v["error"].is_object()
            || response["error"].is_object();
        if failed && self.failure.is_none() {
            self.failure = Some(upstream_error(v, None));
        }
        self.terminal |= failed
            || matches!(
                kind,
                "response.completed" | "message_stop" | "response.incomplete"
            )
            || matches!(s(v, "status"), "completed" | "incomplete");
        if let Some(u) = [
            &v["usageMetadata"],
            &response["usageMetadata"],
            &response["usage"],
            &v["usage"],
        ]
        .into_iter()
        .find(|u| u.is_object())
            && (!failed
                || (self.raw_input.is_none() && self.output.is_none())
                || u.as_object()
                    .is_some_and(|m| m.values().any(|v| tokens(v).is_some_and(|n| n > 0))))
        {
            self.usage(u);
        }
        if matches!(kind, "" | "response.completed" | "response.incomplete") {
            let tier = response["service_tier"]
                .as_str()
                .unwrap_or(s(v, "service_tier"));
            if matches!(
                tier,
                "default" | "priority" | "fast" | "ultrafast" | "auto" | "flex"
            ) {
                self.tier = Some(tier.to_owned());
            }
        }
        for candidate in array(&v["candidates"]) {
            for part in array(&candidate["content"]["parts"]) {
                self.token(&part["text"], ms);
            }
        }
        match kind {
            "response.output_text.delta" if !s(v, "delta").is_empty() => {
                self.first_text.get_or_insert(ms);
                self.last_text = Some(ms);
                self.token(&v["delta"], ms);
            }
            "response.function_call_arguments.delta" | "response.reasoning_summary_text.delta" => {
                self.token(&v["delta"], ms)
            }
            "content_block_delta" => {
                if let Some(text) = ["text", "partial_json", "thinking"]
                    .iter()
                    .find_map(|&key| v["delta"].get(key))
                {
                    self.token(text, ms);
                }
            }
            _ if v["choices"].is_array() => {
                let choice = &v["choices"][0];
                self.token(
                    choice["delta"]
                        .get("content")
                        .unwrap_or(&choice["message"]["content"]),
                    ms,
                );
            }
            _ => {}
        }
        // 兼容忽略 stream 的供应商，以及仅在末帧附带完整文本的上游。
        if self.first.is_none() {
            let output = response.get("output").unwrap_or(&v["output"]);
            for item in array(output) {
                for p in array(&item["content"]) {
                    self.token(&p["text"], ms);
                }
            }
            for block in array(&v["content"]) {
                self.token(&block["text"], ms);
            }
            if self.first.is_none() {
                self.token(response.get("output_text").unwrap_or(&v["output_text"]), ms);
            }
        }
    }
}

// 观测器只保留一帧数据。超大快照跳过正文解析，但仍可从 event 行确认终态。
const MAX_EVENT: usize = 256 * 1024;

#[derive(Default)]
pub(super) struct Stream {
    line: Vec<u8>,
    data: Vec<u8>,
    event: String,
    size: usize,
    skip_lf: bool,
    first_line: bool,
}

impl Stream {
    pub fn push(&mut self, bytes: &[u8], stats: &mut Metrics, ms: u64) {
        for &byte in bytes {
            if std::mem::take(&mut self.skip_lf) && byte == b'\n' {
                continue;
            }
            if byte == b'\r' || byte == b'\n' {
                self.skip_lf = byte == b'\r';
                self.end_line(stats, ms);
                if stats.failure.is_some() {
                    return;
                }
            } else {
                self.size = self.size.saturating_add(1);
                if self.size <= MAX_EVENT || self.line.is_empty() {
                    self.line.push(byte)
                }
            }
        }
    }

    fn end_line(&mut self, stats: &mut Metrics, ms: u64) {
        let mut line = self.line.as_slice();
        if !std::mem::replace(&mut self.first_line, true) {
            line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
        }
        if line.is_empty() {
            if self.size > MAX_EVENT {
                if !self.event.is_empty() {
                    stats.observe(&Value::Null, &self.event, ms);
                } else {
                    // 某些网关只给 data，且 type 是第一项。
                    let prefix = String::from_utf8_lossy(&self.data[..self.data.len().min(256)]);
                    let rest = prefix
                        .trim_start()
                        .strip_prefix('{')
                        .map(str::trim_start)
                        .and_then(|v| v.strip_prefix("\"type\""))
                        .map(str::trim_start)
                        .and_then(|v| v.strip_prefix(':'))
                        .map(str::trim_start)
                        .and_then(|v| v.strip_prefix('"'))
                        .and_then(|v| v.split_once('"'));
                    if let Some((kind, _)) = rest {
                        stats.observe(&Value::Null, kind, ms)
                    }
                }
            } else if self.data.trim_ascii() == b"[DONE]" {
                stats.terminal |= stats.first.is_some();
            } else if let Ok(v) = serde_json::from_slice::<Value>(&self.data)
                && v.is_object()
            {
                stats.observe(&v, &self.event, ms);
            }
            self.data.clear();
            self.event.clear();
            self.size = 0;
        } else if let Some(raw) = line.strip_prefix(b"data:") {
            if !self.data.is_empty() {
                self.data.push(b'\n');
            }
            self.data
                .extend_from_slice(raw.strip_prefix(b" ").unwrap_or(raw));
        } else if let Some(raw) = line.strip_prefix(b"event:") {
            self.event = String::from_utf8_lossy(raw).trim().to_owned();
        }
        self.line.clear();
    }

    pub fn finish(&mut self, stats: &mut Metrics, ms: u64) {
        if !self.line.is_empty() {
            self.end_line(stats, ms);
        }
        self.end_line(stats, ms);
    }
}
