//! 旁路统计：绝不持久化原始响应、消息、会话 ID 或上游返回的自由文本。
use super::routing::{Attempt, Plan};
use super::*;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

pub(super) enum Frame {
    Data(Value),
    Done,
    Invalid,
    Large(String),
}
pub(super) struct Sse {
    line: Vec<u8>,
    data: Vec<u8>,
    name: String,
    limit: usize,
    size: usize,
    prev_cr: bool,
    skip: bool,
    in_line: bool,
}
impl Sse {
    pub fn new(limit: usize) -> Self {
        Self {
            line: Vec::new(),
            data: Vec::new(),
            name: String::new(),
            limit,
            size: 0,
            prev_cr: false,
            skip: false,
            in_line: false,
        }
    }
    fn add(&mut self, piece: &[u8]) {
        if piece.is_empty() {
            return;
        }
        self.in_line = true;
        self.size = self.size.saturating_add(piece.len());
        if self.size > self.limit && !self.skip {
            // 超大帧仅从头部辨认终态，不为统计缓存音视频或整段输出。
            if self.name.is_empty() {
                let mut head = self.line[..self.line.len().min(256)].to_vec();
                head.extend_from_slice(&piece[..piece.len().min(256)]);
                let prefix = String::from_utf8_lossy(&head);
                if let Some(rest) = prefix
                    .strip_prefix("data:")
                    .map(str::trim_start)
                    .and_then(|v| v.strip_prefix('{'))
                    .map(str::trim_start)
                    .and_then(|v| v.strip_prefix("\"type\""))
                    .map(str::trim_start)
                    .and_then(|v| v.strip_prefix(':'))
                    .map(str::trim_start)
                    .and_then(|v| v.strip_prefix('"'))
                    .and_then(|v| v.split_once('"'))
                {
                    self.name = rest.0.to_owned();
                }
            }
            self.skip = true;
            self.data.clear();
            self.line.clear();
        }
        if !self.skip {
            self.line.extend_from_slice(piece);
        }
    }
    fn end_line(&mut self, frames: &mut Vec<Frame>) {
        if self.in_line {
            if !self.skip {
                if let Some(v) = self.line.strip_prefix(b"data:") {
                    if !self.data.is_empty() {
                        self.data.push(b'\n');
                        self.size += 1;
                    }
                    self.data
                        .extend_from_slice(v.strip_prefix(b" ").unwrap_or(v));
                } else if let Some(v) = self.line.strip_prefix(b"event:") {
                    self.name = String::from_utf8_lossy(v).trim().to_owned();
                }
            }
            self.line.clear();
            self.in_line = false;
            return;
        }
        if self.skip {
            frames.push(Frame::Large(std::mem::take(&mut self.name)));
        } else if !self.data.is_empty() {
            let data = self.data.trim_ascii();
            if data == b"[DONE]" {
                frames.push(Frame::Done);
            } else if !data.is_empty() {
                match serde_json::from_slice::<Value>(data) {
                    Ok(mut v) if v.is_object() => {
                        if !self.name.is_empty() && s(&v, "type").is_empty() {
                            v["type"] = json!(self.name);
                        }
                        frames.push(Frame::Data(v));
                    }
                    _ => frames.push(Frame::Invalid),
                }
            }
        }
        self.name.clear();
        self.data.clear();
        self.size = 0;
        self.skip = false;
    }
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Frame> {
        let mut out = Vec::new();
        let mut first = 0;
        for (i, ch) in chunk.iter().enumerate() {
            if self.prev_cr {
                self.prev_cr = false;
                if *ch == b'\n' {
                    first = i + 1;
                    continue;
                }
            }
            if *ch == b'\r' || *ch == b'\n' {
                self.add(&chunk[first..i]);
                self.end_line(&mut out);
                self.prev_cr = *ch == b'\r';
                first = i + 1;
            }
        }
        self.add(&chunk[first..]);
        out
    }
    pub fn finish(&mut self) -> Vec<Frame> {
        let mut out = Vec::new();
        self.end_line(&mut out);
        self.end_line(&mut out);
        out
    }
}

#[derive(Default)]
pub(super) struct Metrics {
    pub first_byte: Option<u64>,
    first_token: Option<u64>,
    raw_input: Option<u64>,
    pub input: Option<u64>,
    pub cached: Option<u64>,
    creation: u64,
    read: u64,
    pub written: Option<u64>,
    pub tokens: Option<u64>,
    total: Option<u64>,
    pub output: bool,
    pub generation: bool,
    pub unknown: bool,
    pub done: bool,
    pub terminal: Option<&'static str>,
    pub failed: Option<u16>,
    pub tier: Option<String>,
    pub response_id: Option<String>,
    pub model: Option<String>,
    pub diagnostic: Option<Value>,
    pub rejected: Option<&'static str>,
    pub retry_at: Option<Instant>,
}
pub(super) fn tier(v: &str) -> Option<&str> {
    matches!(
        v,
        "default" | "priority" | "fast" | "auto" | "ultrafast" | "flex"
    )
    .then_some(v)
}
fn diagnostic(v: &Value) -> Option<Value> {
    let kind = s(v, "type");
    if !matches!(
        kind,
        "cache_hit" | "cache_miss" | "comparison_response_not_found" | "unavailable"
    ) {
        return None;
    }
    let mut result = json!({"type":kind});
    if kind == "cache_miss" {
        let reason = s(v, "reason");
        let reason = match reason {
            "model_changed"
            | "prompt_cache_key_changed"
            | "service_tier_changed"
            | "tools_changed"
            | "text_format_changed"
            | "reasoning_effort_changed"
            | "verbosity_changed"
            | "context_compacted"
            | "input_changed" => reason,
            _ => "other",
        };
        result["reason"] = json!(reason);
        for (key, source) in [
            ("missedTokens", "cache_missed_tokens"),
            ("reusableTokens", "comparison_reusable_tokens"),
        ] {
            if let Some(n) = retry::number(&v[source]) {
                result[key] = json!(n);
            }
        }
    }
    Some(result)
}
impl Metrics {
    pub fn wait(&mut self, ms: Option<u64>) {
        self.retry_at = ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    }
    fn usage(&mut self, u: &Value) {
        use retry::number;
        self.raw_input = number(&u["promptTokenCount"])
            .or_else(|| number(&u["input_tokens"]))
            .or_else(|| number(&u["prompt_tokens"]))
            .or(self.raw_input);
        let read = number(&u["cache_read_input_tokens"]);
        self.read = read.unwrap_or(self.read);
        self.creation = number(&u["cache_creation_input_tokens"]).unwrap_or(self.creation);
        self.input = self.raw_input.map(|n| n + self.read + self.creation);
        self.cached = read
            .or_else(|| number(&u["cachedContentTokenCount"]))
            .or_else(|| number(&u["input_tokens_details"]["cached_tokens"]))
            .or_else(|| number(&u["prompt_tokens_details"]["cached_tokens"]))
            .or(self.cached);
        self.written = number(&u["input_tokens_details"]["cache_write_tokens"]).or(self.written);
        if let Some(out) = number(&u["candidatesTokenCount"])
            .or_else(|| number(&u["output_tokens"]))
            .or_else(|| number(&u["completion_tokens"]))
        {
            self.tokens = Some(out + number(&u["thoughtsTokenCount"]).unwrap_or_default());
        }
        self.total = number(&u["totalTokenCount"])
            .or_else(|| number(&u["total_tokens"]))
            .or_else(|| Some(self.input? + self.tokens?))
            .or(self.total);
    }
    pub fn frames(&mut self, frames: Vec<Frame>, elapsed: u64) {
        for frame in frames {
            match frame {
                Frame::Data(v) => self.observe(&v, elapsed),
                Frame::Done => {
                    self.done = true;
                    if self.output {
                        self.terminal.get_or_insert("completed");
                    }
                }
                Frame::Invalid => self.unknown = true,
                Frame::Large(kind) => {
                    self.unknown = true;
                    if !kind.is_empty() {
                        self.observe(&json!({"type":kind}), elapsed);
                    }
                }
            }
        }
    }
    pub fn observe(&mut self, v: &Value, elapsed: u64) {
        if !v.is_object() {
            self.unknown = true;
            return;
        }
        self.first_byte.get_or_insert(elapsed);
        let kind = s(v, "type");
        let data = if v["response"].is_object() {
            &v["response"]
        } else if v["message"].is_object() {
            &v["message"]
        } else {
            v
        };
        self.generation |= retry::generated(v);
        let choice = &v["choices"][0];
        self.output |= retry::output(&data["output"])
            || retry::output_event(v)
            || !list(&choice["delta"]["tool_calls"]).is_empty()
            || !list(&choice["message"]["tool_calls"]).is_empty();
        let text = match kind {
            "response.output_text.delta"
            | "response.function_call_arguments.delta"
            | "response.reasoning_summary_text.delta" => !s(v, "delta").is_empty(),
            "content_block_delta" => ["text", "partial_json", "thinking"]
                .iter()
                .any(|k| !s(&v["delta"], k).is_empty()),
            _ => {
                !s(&choice["delta"], "content").is_empty()
                    || !s(&choice["message"], "content").is_empty()
            }
        };
        if text
            || (self.first_token.is_none()
                && (!s(data, "output_text").is_empty()
                    || list(&data["output"])
                        .iter()
                        .flat_map(|item| list(&item["content"]))
                        .any(|b| !s(b, "text").is_empty())
                    || list(&v["content"]).iter().any(|b| !s(b, "text").is_empty())
                    || list(&v["candidates"])
                        .iter()
                        .flat_map(|c| list(&c["content"]["parts"]))
                        .any(|p| !s(p, "text").is_empty())))
        {
            self.output = true;
            self.first_token.get_or_insert(elapsed);
        }
        if kind.is_empty() || kind == "response.completed" || v["status"] == "completed" {
            if let Some(diag) = diagnostic(&data["prompt_cache_diagnostics"]) {
                self.diagnostic = Some(diag);
            }
            if let Some(m) = data["model"].as_str().filter(|m| m.len() <= 256) {
                self.model = Some(m.to_owned());
            }
            if let Some(id) = data["id"].as_str().filter(|id| routing::valid_id(id, 512)) {
                self.response_id = Some(id.to_owned());
            }
        }
        if matches!(kind, "" | "response.completed" | "response.incomplete")
            && let Some(t) = tier(s(data, "service_tier")).or_else(|| tier(s(v, "service_tier")))
        {
            self.tier = Some(t.to_owned());
        }
        if self.terminal.is_none() {
            self.terminal = match (kind, s(v, "status")) {
                ("response.completed" | "message_stop", _) | (_, "completed") => Some("completed"),
                ("response.cancelled", _) | (_, "cancelled") => Some("cancelled"),
                ("response.incomplete", _) | (_, "incomplete") => Some("incomplete"),
                _ => None,
            }
        }
        let failed = retry::failure(v);
        if let Some(u) = [
            &v["usageMetadata"],
            &data["usageMetadata"],
            &data["usage"],
            &v["usage"],
        ]
        .into_iter()
        .find(|u| u.is_object())
            && (!failed
                || retry::nonzero(u, 0)
                || [
                    self.input,
                    self.tokens,
                    self.total,
                    self.cached,
                    self.written,
                ]
                .iter()
                .all(|n| n.unwrap_or(0) == 0))
        {
            self.usage(u);
        }
        if failed && self.failed.is_none() {
            self.unknown |= self.terminal.is_some();
            self.terminal = Some("failed");
            self.failed = Some(match retry::status(v) {
                0 if retry::invalid_parameter(v) => 400,
                0 => 502,
                n => n,
            });
            self.rejected = cache::rejection(v, true);
            if let Some(ms) = retry::event_after(v) {
                self.retry_at = self
                    .retry_at
                    .max(Some(Instant::now() + Duration::from_millis(ms)));
            }
        }
    }
}

pub(super) fn safe(all: &[Value], text: &str) -> String {
    let mut clean = crate::redact(text);
    for p in all {
        let key = s(p, "apiKey");
        if !key.is_empty() && clean.contains(key) {
            clean = clean.replace(key, "[已隐藏]");
        }
    }
    clean
}
fn label(all: &[Value], text: &str) -> String {
    let clean = safe(all, text);
    if clean.contains("://") || clean.chars().any(char::is_control) {
        return "[已隐藏]".into();
    }
    clean.chars().take(256).collect()
}

pub(super) struct Trace {
    pub core: Core,
    pub start: Instant,
    pub log: Value,
    pub metrics: Metrics,
    pub monitor: cache::Monitor,
    owner: Option<i64>,
    enabled: bool,
    finished: bool,
}
impl Trace {
    pub fn new(
        core: &Core,
        plan: &Plan,
        input: &Value,
        session: Option<String>,
        ws: bool,
        start: Instant,
    ) -> Self {
        let enabled = plan.cfg["logRequests"] == true;
        let inference = !plan.read_only() && plan.route != "/v1/messages/count_tokens";
        let billable = enabled
            && inference
            && (0..plan.len()).any(|i| {
                let p = plan.provider(i);
                p["phuketGroupId"].is_number() && routing::phuket(s(p, "baseUrl"))
            });
        let owner = if billable {
            core.db
                .get("phuketSession")
                .ok()
                .and_then(|v| v["account"]["id"].as_i64())
        } else {
            None
        };
        let model = label(&plan.all, &plan.model);
        let mut log = json!({"id":crate::id(),"createdAt":now(),"appType":plan.client,"protocol":plan.source,"providerId":null,
            "model":model,"effectiveModel":model,"statusCode":503,"latencyMs":0,"failoverCount":0,"fastFallback":false,
            "transport":if ws{"websocket"}else{"http"},"inference":inference,
            "streaming":ws||input["stream"]==true||plan.route.contains(":streamGenerateContent")});
        if plan.gpt() {
            let tier = plan.virtual_tier.or_else(|| input["service_tier"].as_str());
            log["clientServiceTier"] = json!(match tier {
                None => "unspecified",
                Some(t) if t == "standard" || self::tier(t).is_some() => t,
                _ => "other",
            });
        }
        static SALT: LazyLock<[u8; 32]> = LazyLock::new(rand::random);
        if let Some(id) = [
            routing::identity(&plan.headers),
            s(&input["client_metadata"], "session_id"),
            s(&input["client_metadata"], "thread_id"),
            s(input, "prompt_cache_key"),
        ]
        .into_iter()
        .map(str::trim)
        .find(|v| !v.is_empty())
        {
            let tag = Sha256::new()
                .chain_update(*SALT)
                .chain_update(id)
                .finalize();
            log["conversationTag"] = json!(hex::encode(&tag[..6]));
        }
        Self {
            core: core.clone(),
            log,
            metrics: Metrics::default(),
            start,
            monitor: cache::Monitor::new(core, session, enabled),
            owner,
            enabled,
            finished: false,
        }
    }
    pub fn elapsed(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    pub fn select(&mut self, plan: &Plan, index: usize, a: &Attempt) {
        let p = plan.provider(index);
        for k in [
            "phuketGroupId",
            "phuketGroupName",
            "translatedFrom",
            "nativeCache",
            "fallbackReason",
            "serviceTier",
        ] {
            remove(&mut self.log, k);
        }
        self.monitor.reset();
        self.log["providerId"] = json!(label(&plan.all, s(p, "id")));
        self.log["providerName"] = json!(label(&plan.all, s(p, "name")));
        self.log["appType"] =
            json!(
                if plan.dsh || plan.anthropic || plan.target.is_some() || plan.google {
                    plan.client
                } else {
                    s(p, "appType")
                }
            );
        self.log["protocol"] = p["protocol"].clone();
        if a.direction.is_some() {
            self.log["translatedFrom"] = json!(plan.source);
        }
        self.log["failoverCount"] = json!(index);
        if routing::phuket(a.url.as_str()) && p["phuketGroupId"].is_number() {
            self.log["phuketGroupId"] = p["phuketGroupId"].clone();
            self.log["phuketGroupName"] = json!(label(&plan.all, s(p, "phuketGroupName")));
        }
        self.model(plan, a);
    }
    pub fn model(&mut self, plan: &Plan, a: &Attempt) {
        let model = if plan.google || a.count_tokens || s(&a.body, "model").is_empty() {
            &a.base
        } else {
            s(&a.body, "model")
        };
        self.log["effectiveModel"] = json!(label(&plan.all, model));
        if let Some(t) = tier(s(&a.body, "service_tier")) {
            self.log["serviceTier"] = json!(t);
        }
    }
    pub fn attempt(&mut self, transport: &str) {
        self.log["upstreamTransport"] = json!(transport);
        self.log["attempts"] = json!(self.log["attempts"].as_u64().unwrap_or_default() + 1);
        self.metrics.retry_at = None;
    }
    pub fn retry(&mut self, reason: &str, code: u16) {
        if reason != "failover" {
            self.log["retryCount"] = json!(self.log["retryCount"].as_u64().unwrap_or_default() + 1);
        }
        if !self.log["retryEvents"].is_array() {
            self.log["retryEvents"] = json!([]);
        }
        if let Some(events) = self.log["retryEvents"].as_array_mut()
            && events.len() < 32
        {
            events.push(json!({"reason":reason,"status":code}));
        }
    }
    pub fn observe(&mut self, v: &Value) {
        self.metrics.observe(v, self.elapsed());
    }
    pub fn block(&mut self) {
        self.log["retryBlocked"] = json!(if self.metrics.generation || self.metrics.output {
            "result"
        } else {
            "uncertain"
        });
    }
    pub fn fail(&mut self, error: &Error) {
        if self.log["attempts"].as_u64().unwrap_or_default() > 0
            && matches!(
                error.code.as_str(),
                "TIMEOUT" | "WS_UPSTREAM_INTERRUPTED" | "TRUNCATED" | "INVALID_RESPONSE"
            )
        {
            self.block();
        }
        self.finish(error.status);
    }
    pub fn truncated(&mut self) {
        self.log["outcome"] = json!("truncated");
        self.log["error"] = json!("上游响应流提前结束，未收到有效的完成事件。");
        self.block();
        self.finish(502);
    }
    pub fn finish(&mut self, mut code: u16) {
        if self.finished {
            return;
        }
        self.finished = true;
        let m = &self.metrics;
        if let Some(failed) = m.failed
            && (code < 400 || code == 499)
        {
            code = failed;
        }
        self.log["statusCode"] = json!(code);
        if !self.log["outcome"].is_string()
            && let Some(outcome) = if code == 499 {
                Some("cancelled")
            } else if code >= 400 {
                Some("failed")
            } else {
                m.terminal
            }
        {
            self.log["outcome"] = json!(outcome);
        }
        if code >= 400 {
            if self.log["error"].is_null() {
                self.log["error"] = json!(match code {
                    499 => "客户端已取消请求。".to_owned(),
                    504 => "上游请求超时。".to_owned(),
                    429 => "上游请求限流（429）。".to_owned(),
                    _ => format!("代理请求失败（HTTP {code}）。"),
                });
            }
            if code != 499 {
                if m.generation || m.output {
                    self.log["retryBlocked"] = json!("result");
                } else if m.unknown {
                    self.log["retryBlocked"] = json!("uncertain");
                }
                if self.log["streaming"] == true
                    && (self.log["outcome"] == "truncated"
                        || m.output && m.terminal.is_none()
                        || code == 504 && m.first_byte.is_some())
                {
                    self.log["streamInterrupted"] = json!(true);
                }
            }
        }
        if code == 429
            && let Some(delay) = m
                .retry_at
                .and_then(|time| time.checked_duration_since(Instant::now()))
        {
            self.log["retryAfterMs"] = json!(delay.as_millis());
        }
        if let Some(t) = &m.tier {
            self.log["actualServiceTier"] = json!(t);
        }
        self.monitor.finish(&self.core, &mut self.log, m);
        if !self.enabled {
            return;
        }
        self.log["latencyMs"] = json!(self.elapsed());
        self.log["firstTokenMs"] = json!(m.first_token);
        self.log["ttftMs"] = json!(m.first_token.or(m.first_byte));
        self.log["inputTokens"] = json!(m.input);
        self.log["cachedTokens"] = json!(m.cached);
        self.log["outputTokens"] = json!(m.tokens);
        self.log["totalTokens"] = json!(m.total);
        self.log["cacheHitRatePct"] =
            json!(m.cached.zip(m.input).map(|(cached, input)| if input == 0 {
                0.0
            } else {
                (1000. * cached.min(input) as f64 / input as f64).round() / 10.
            }));
        let owner = if self.log["phuketGroupId"].is_number() {
            self.owner
        } else {
            None
        };
        let _ = self.core.db.add_log(&self.log, owner);
    }
}
impl Drop for Trace {
    fn drop(&mut self) {
        if !self.finished {
            let code = if self.metrics.terminal.is_some() {
                self.log["statusCode"]
                    .as_u64()
                    .filter(|&n| n < 400)
                    .unwrap_or(200) as u16
            } else {
                499
            };
            self.finish(code);
        }
    }
}
