//! 实验室和连接检测的共用观测器。首字按实际文本到达计时，不把响应头、心跳或创建事件算作首字。
use super::{MAX_ID, array, number, s};
use crate::proxy::metrics::{Frame, JsonProbe, Sse};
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
    counts: crate::protocol::Usage,
    pub output: Option<u64>,
    reasoning: u64,
    pub tier: Option<String>,
    pub reported_model: Option<String>,
    pub terminal: bool,
    needs_terminal: bool,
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
        self.counts.input()
    }

    pub fn cached(&self) -> Option<u64> {
        self.input().filter(|&n| n > 0)?;
        self.counts.cached()
    }

    pub fn cache_pct(&self) -> Option<f64> {
        if self.failure.is_some() {
            return None;
        }
        let read = self.cached()?;
        let input = self.input()?;
        // 实验室回执提供未按显示位数取整的比例；极端边界仍以同一收据的两个整数为准。
        Some(if read == input {
            100.0
        } else {
            (100.0 * read as f64 / input as f64).min(100.0_f64.next_down())
        })
    }

    fn observe_model(&mut self, v: &Value, kind: &str) {
        // 只读取协议定义的业务字段，不从错误、工具参数、文本或元数据猜测。
        let model = match kind {
            "message_start" => v["message"].get("model"),
            "response.created"
            | "response.completed"
            | "response.failed"
            | "response.incomplete" => v["response"].get("model").or_else(|| v.get("model")),
            "" | "response" | "message" => v
                .get("model")
                .or_else(|| v["response"].get("model"))
                .or_else(|| v.get("modelVersion"))
                .or_else(|| v.get("model_version")),
            _ => None,
        };
        if let Some(value) = model {
            let name = value
                .as_str()
                .filter(|s| s.len() <= 128 && crate::api::model_slug(s));
            if self.reported_model.as_deref() != name {
                self.reported_model = name.map(str::to_owned);
            }
        }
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
        self.counts.observe(u);
        self.output = self.counts.output();
        self.reasoning =
            tokens(&u["output_tokens_details"]["reasoning_tokens"]).unwrap_or(self.reasoning);
    }

    pub fn observe(&mut self, v: &Value, event: &str, ms: u64) {
        let kind = v["type"]
            .as_str()
            .filter(|v| !v.is_empty())
            .unwrap_or(event);
        self.observe_model(v, kind);
        let response = if v["response"].is_object() {
            &v["response"]
        } else {
            &v["message"]
        };
        let statuses = [&v["status"], &response["status"]];
        let chat_end = s(&v["choices"][0], "finish_reason");
        let gemini_end = s(&v["candidates"][0], "finishReason");
        let explicit = kind == "response.completed"
            || matches!(kind, "" | "response") && statuses.iter().any(|s| *s == "completed");
        self.needs_terminal |= statuses.iter().any(|status| {
            matches!(
                status.as_str(),
                Some("in_progress" | "queued" | "pending" | "requires_action")
            )
        }) || kind.starts_with("response.")
            || matches!(
                kind,
                "message_start" | "message_delta" | "content_block_delta"
            );
        let rejected = matches!(
            kind,
            "response.failed" | "error" | "response.cancelled" | "response.canceled"
        ) || event == "error"
            || statuses.iter().any(|status| {
                matches!(
                    status.as_str(),
                    Some("failed" | "error" | "cancelled" | "canceled")
                )
            })
            || [v, response].iter().any(|data| {
                let err = &data["error"];
                err.is_object()
                    || err == true
                    || err.as_str().is_some_and(|s| !s.is_empty())
                    || data["ok"] == false
                    || data["success"] == false
                    || tokens(&data["status_code"]).is_some_and(|n| (400..600).contains(&n))
                    || tokens(&data["status"]).is_some_and(|n| (400..600).contains(&n))
            });
        let incomplete = kind == "response.incomplete"
            || statuses.iter().any(|status| {
                *status == "incomplete" || explicit && !status.is_null() && *status != "completed"
            })
            || matches!(chat_end, "length" | "content_filter")
            || matches!(
                gemini_end,
                "MAX_TOKENS" | "SAFETY" | "RECITATION" | "BLOCKLIST"
            )
            || s(v, "stop_reason") == "max_tokens"
            || s(&v["delta"], "stop_reason") == "max_tokens";
        let failed = rejected || incomplete;
        if failed && self.failure.is_none() {
            self.failure = Some(if rejected {
                upstream_error(v, None)
            } else {
                error("TRUNCATED", "上游响应未完整结束。")
            });
        }
        self.terminal |= failed
            || explicit
            || kind == "message_stop"
            || !self.needs_terminal
                && (matches!(chat_end, "stop" | "function_call" | "tool_calls")
                    || gemini_end == "STOP");
        if let Some(u) = [
            &v["usageMetadata"],
            &response["usageMetadata"],
            &response["usage"],
            &v["usage"],
        ]
        .into_iter()
        .find(|u| u.is_object())
            && (!failed
                || (self.input().is_none() && self.output.is_none())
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

// 小帧如常解析；越过阈值后只保留合法字段和当前检测所需的预览。
const MAX_EVENT: usize = 256 * 1024;

impl Metrics {
    fn invalid(&mut self) {
        self.terminal = false;
        self.failure = Some(error("INVALID_RESPONSE", "上游没有返回有效的 JSON 响应。"));
    }

    pub(super) fn json(&self) -> JsonProbe {
        let mut parser = JsonProbe::new(MAX_EVENT);
        parser.preview(self.limit);
        parser
    }

    pub(super) fn snapshot(&mut self, frame: Option<Frame>, ms: u64) {
        let Some(Frame::Data(v) | Frame::Large(v)) = frame else {
            self.invalid();
            return;
        };
        self.observe(&v, "", ms);
        // 忽略 stream 的供应商可直接返回无状态的完整答复，但进行中快照和增量不算完成。
        let pending = [&v["status"], &v["response"]["status"]]
            .iter()
            .any(|status| !status.is_null() && *status != "completed")
            || v["choices"][0]["delta"].is_object() && !self.terminal;
        if self.failure.is_none()
            && (pending || !self.terminal && (self.needs_terminal || self.first.is_none()))
        {
            self.invalid();
        }
    }
}

pub(super) struct Stream(Sse);

impl Default for Stream {
    fn default() -> Self {
        Self(Sse::new(MAX_EVENT))
    }
}

impl Stream {
    fn observe(frames: Vec<Frame>, stats: &mut Metrics, ms: u64) {
        for frame in frames {
            if stats.failure.is_some() {
                break;
            }
            match frame {
                Frame::Data(v) | Frame::Large(v) => stats.observe(&v, "", ms),
                Frame::Invalid => stats.invalid(),
                // 兼容 Chat Completions；Responses 和 Messages 不能靠传输结束替代业务终态。
                Frame::Done if !stats.needs_terminal && stats.first.is_some() => {
                    stats.terminal = true
                }
                Frame::Done => {}
            }
        }
    }

    pub fn push(&mut self, bytes: &[u8], stats: &mut Metrics, ms: u64) {
        for part in bytes.chunks(16 * 1024) {
            if stats.failure.is_some() {
                break;
            }
            self.0.preview(stats.limit.saturating_sub(stats.length));
            Self::observe(self.0.push(part), stats, ms);
        }
    }

    pub fn finish(&mut self, stats: &mut Metrics, ms: u64) {
        Self::observe(self.0.finish(), stats, ms);
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod frame_tests;
