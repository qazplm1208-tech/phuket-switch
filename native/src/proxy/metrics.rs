//! 旁路统计：绝不持久化原始响应、消息、会话 ID 或上游返回的自由文本。
use super::routing::{Attempt, Plan};
use super::*;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

#[cfg(test)]
#[path = "usage_tests.rs"]
mod usage_tests;

#[path = "metrics_json.rs"]
mod metrics_json;
pub(crate) use metrics_json::JsonProbe;

pub(crate) enum Frame {
    Data(Value),
    Done,
    Invalid,
    // 只有统计可以消费投影。重试检查和协议转换都必须拿到完整原帧。
    Large(Value),
}

#[derive(Default)]
enum Field {
    #[default]
    Prefix,
    Data,
    Event,
    Ignore,
}

pub(crate) struct Sse {
    prefix: Vec<u8>,
    field: Field,
    name: Vec<u8>,
    data: JsonProbe,
    has_data: bool,
    at_start: bool,
    prev_cr: bool,
    // 只为 502 重试判据保留冲突证据，不更改原始事件或普通统计。
    pub(super) conflicting_name: bool,
}
impl Sse {
    pub fn new(limit: usize) -> Self {
        Self {
            prefix: Vec::new(),
            field: Field::Prefix,
            name: Vec::new(),
            data: JsonProbe::new(limit),
            has_data: false,
            at_start: true,
            prev_cr: false,
            conflicting_name: false,
        }
    }
    pub(crate) fn preview(&mut self, limit: usize) {
        self.data.preview(limit);
    }
    fn add(&mut self, mut piece: &[u8]) {
        // 行首最多读到 event:，后续数据直接喂给 JSON 解码器，不缓存整条 data 行。
        while !piece.is_empty() && matches!(self.field, Field::Prefix) {
            self.prefix.push(piece[0]);
            piece = &piece[1..];
            match self.prefix.as_slice() {
                b"\xef\xbb\xbf" if self.at_start => {
                    self.at_start = false;
                    self.prefix.clear();
                }
                b"data:" => {
                    self.field = Field::Data;
                    if self.has_data {
                        self.data.push(b"\n");
                    }
                    self.has_data = true;
                }
                b"event:" => {
                    self.field = Field::Event;
                    self.name.clear();
                }
                _ if self.prefix.len() >= 6 => self.field = Field::Ignore,
                _ => (),
            }
        }
        match self.field {
            Field::Data => self.data.push(piece),
            Field::Event if self.name.len().saturating_add(piece.len()) <= 256 => {
                self.name.extend_from_slice(piece)
            }
            Field::Event => {
                self.name.clear();
                self.field = Field::Ignore;
            }
            _ => (),
        }
    }
    fn end_line(&mut self, frames: &mut Vec<Frame>) {
        self.at_start = false;
        if !self.prefix.is_empty() {
            self.prefix.clear();
            self.field = Field::Prefix;
            return;
        }
        if self.has_data
            && let Some(mut frame) = self.data.finish()
        {
            if !self.name.is_empty() {
                let name = String::from_utf8_lossy(&self.name);
                let name = name.trim();
                if !name.is_empty()
                    && let Frame::Data(v) = &frame
                {
                    let kind = s(v, "type");
                    self.conflicting_name |= !kind.is_empty() && kind != name;
                }
                let failed = self.data.measuring()
                    && matches!(
                        name,
                        "error"
                            | "response.failed"
                            | "response.cancelled"
                            | "response.canceled"
                            | "response.incomplete"
                    );
                match &mut frame {
                    Frame::Data(v) | Frame::Large(v) if failed || s(v, "type").is_empty() => {
                        v["type"] = json!(name);
                    }
                    Frame::Done if failed => frame = Frame::Invalid,
                    _ => {}
                }
            }
            frames.push(frame);
        }
        self.name.clear();
        self.has_data = false;
    }
    // 只看这一批已读到的位置，不为确认尾部再等下一段。注释心跳不构成新事件。
    pub(super) fn pending_event(&self) -> bool {
        self.has_data
            || !self.name.is_empty()
            || matches!(self.field, Field::Event)
            || !self.prefix.is_empty() && !self.prefix.starts_with(b":")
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

// 仅直通 Responses HTTP 启用；WS、转换流和其他协议继续走原判据。
#[derive(Default, PartialEq, Eq)]
enum HttpTail {
    #[default]
    Off,
    Open,
    Pending,
    Contradictory,
}

impl HttpTail {
    fn observe(&mut self, v: &Value, kind: &str, output: bool) -> Option<&'static str> {
        let states = [&v["status"], &v["response"]["status"]];
        let has = |state: &str| states.iter().any(|s| **s == state);
        if matches!(kind, "response.cancelled" | "response.canceled")
            || has("cancelled")
            || has("canceled")
        {
            return Some("cancelled");
        }
        if kind == "response.incomplete" || has("incomplete") {
            return Some("incomplete");
        }
        let pending = matches!(kind, "response.in_progress" | "response.queued")
            || has("in_progress")
            || has("queued");
        if matches!(kind, "response.completed" | "message_stop") || has("completed") {
            if !pending && states.iter().all(|s| s.is_null() || **s == "completed") {
                *self = Self::Open;
                return Some("completed");
            }
            // 先等待真正的终态，不将互相矛盾的快照当作本轮成功。
            *self = Self::Contradictory;
        } else if *self != Self::Contradictory {
            if pending {
                *self = Self::Pending;
            } else if output {
                // 开头的进行中不能否决后续有效输出；心跳和纯用量也不能抹掉末尾的进行中。
                *self = Self::Open;
            }
        }
        None
    }
}

enum Snapshot {
    Unknown,
    Implicit,
    Tool,
}

#[derive(Default)]
pub(super) struct Metrics {
    pub first_byte: Option<u64>,
    first_token: Option<u64>,
    counts: crate::protocol::Usage,
    pub input: Option<u64>,
    pub cached: Option<u64>,
    pub written: Option<u64>,
    pub tokens: Option<u64>,
    total: Option<u64>,
    pub output: bool,
    attempt_output: bool,
    pub generation: bool,
    pub unknown: bool,
    pub done: bool,
    snapshot: Option<Snapshot>,
    http_tail: HttpTail,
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
    pub(super) fn watch_http_response(&mut self) {
        self.http_tail = HttpTail::Open;
    }

    pub(super) fn finish_http_response(&mut self, stream: bool) {
        // 只在正常读完时修正业务结果。缺尾、空流、无效帧和真实传输错误仍由原路径判定。
        if self.terminal.is_none()
            && !self.unknown
            && (self.http_tail == HttpTail::Contradictory
                || self.http_tail == HttpTail::Pending && (!stream || self.done && self.output))
        {
            self.terminal = Some("incomplete");
        }
    }

    // 仅用于缓存。WS 回退会把快照转换成事件，不能用合成的完成事件证明上游已经完成。
    pub fn note_snapshot(&mut self, v: &Value) {
        self.snapshot = if v["type"] == "response.completed" || v["status"] == "completed" {
            None
        } else if !v["type"].is_null() || !v["status"].is_null() || !v["response"].is_null() {
            Some(Snapshot::Unknown)
        } else if list(&v["output"])
            .iter()
            .any(|item| s(item, "type").ends_with("_call"))
        {
            Some(Snapshot::Tool)
        } else {
            Some(Snapshot::Implicit)
        };
    }
    pub fn cache_complete(&self) -> bool {
        if self.failed.is_some() || self.unknown || self.terminal.is_some_and(|v| v != "completed")
        {
            return false;
        }
        match self.snapshot {
            None => self.terminal == Some("completed"),
            Some(Snapshot::Unknown) => false,
            Some(Snapshot::Tool) => true,
            // 无状态的非流快照需有可见输出或已识别的非零用量，不复用防重试的宽泛证据。
            Some(Snapshot::Implicit) => {
                self.first_token.is_some()
                    || [
                        self.input,
                        self.tokens,
                        self.total,
                        self.cached,
                        self.written,
                    ]
                    .into_iter()
                    .flatten()
                    .any(|n| n > 0)
            }
        }
    }
    pub fn wait(&mut self, ms: Option<u64>) {
        self.retry_at = ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    }
    fn usage(&mut self, u: &Value) {
        self.counts.observe(u);
        self.input = self.counts.input();
        self.cached = self.counts.cached();
        self.written = self.counts.written;
        self.tokens = self.counts.output();
        self.total = self.counts.total();
    }
    pub fn frames(&mut self, frames: Vec<Frame>, elapsed: u64) {
        for frame in frames {
            match frame {
                Frame::Data(v) | Frame::Large(v) => {
                    // 只有进行中快照再收到 [DONE]，说明传输结束，不证明后台任务完成。
                    if self.terminal.is_none() {
                        let pending = matches!(
                            s(&v, "type"),
                            "response.created" | "response.in_progress" | "response.queued"
                        ) || [&v["status"], &v["response"]["status"]]
                            .into_iter()
                            .any(|status| !status.is_null() && *status != "completed");
                        self.snapshot = pending.then_some(Snapshot::Unknown);
                    }
                    self.observe(&v, elapsed);
                }
                Frame::Done => {
                    self.done = true;
                    if self.output
                        && !self.unknown
                        && matches!(self.http_tail, HttpTail::Off | HttpTail::Open)
                    {
                        self.terminal.get_or_insert("completed");
                    }
                }
                Frame::Invalid => self.unknown = true,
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
        let produced = retry::output(&data["output"])
            || retry::output_event(v)
            || !list(&choice["delta"]["tool_calls"]).is_empty()
            || !list(&choice["message"]["tool_calls"]).is_empty();
        self.output |= produced;
        self.attempt_output |= produced;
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
        let visible = text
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
                        .any(|p| !s(p, "text").is_empty())));
        if visible {
            self.output = true;
            self.attempt_output = true;
            self.first_token.get_or_insert(elapsed);
        }
        // 线路归属仍按交付编号登记；自动缓存比较不能借用进行中或自相矛盾的编号。
        let accept_id = self.http_tail == HttpTail::Off || self.terminal.is_none();
        if self.http_tail != HttpTail::Off && self.terminal.is_none() {
            self.terminal = self.http_tail.observe(v, kind, produced || visible);
            if self.http_tail != HttpTail::Open {
                self.response_id = None;
            }
        }
        if kind.is_empty() || kind == "response.completed" || v["status"] == "completed" {
            if let Some(diag) = diagnostic(&data["prompt_cache_diagnostics"]) {
                self.diagnostic = Some(diag);
            }
            if let Some(m) = data["model"].as_str().filter(|m| m.len() <= 256) {
                self.model = Some(m.to_owned());
            }
            if accept_id
                && matches!(self.http_tail, HttpTail::Off | HttpTail::Open)
                && let Some(id) = data["id"].as_str().filter(|id| routing::valid_id(id, 512))
            {
                self.response_id = Some(id.to_owned());
            }
        }
        if matches!(kind, "" | "response.completed" | "response.incomplete")
            && let Some(t) = tier(s(data, "service_tier")).or_else(|| tier(s(v, "service_tier")))
        {
            self.tier = Some(t.to_owned());
        }
        if self.http_tail == HttpTail::Off && self.terminal.is_none() {
            self.terminal = match (kind, s(v, "status")) {
                ("response.completed" | "message_stop", _) | (_, "completed") => Some("completed"),
                ("response.cancelled", _) | (_, "cancelled") => Some("cancelled"),
                ("response.incomplete", _) | (_, "incomplete") => Some("incomplete"),
                _ => None,
            }
        }
        if kind == "response.completed"
            && [&v["status"], &data["status"]]
                .into_iter()
                .any(|status| !status.is_null() && *status != "completed")
        {
            self.snapshot = Some(Snapshot::Unknown);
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
    let mut clean = text.to_owned();
    for p in all {
        let key = s(p, "apiKey");
        if !key.is_empty() && clean.contains(key) {
            clean = clean.replace(key, "[已隐藏]");
        }
    }
    crate::error::redaction::message(&mut clean);
    clean
}

pub(super) fn safe_error_value(all: &[Value], body: &mut Value) -> bool {
    let keys = all
        .iter()
        .map(|p| s(p, "apiKey"))
        .filter(|key| !key.is_empty())
        .collect::<Vec<_>>();
    crate::error::redaction::value(body, &keys)
}

// 仅用于已收齐的有限长度 HTTP 错误，不改写成功响应或重试判据。
pub(super) fn safe_error_body(all: &[Value], text: &str) -> Option<String> {
    if text.trim_start().starts_with(['{', '['])
        && let Ok(mut body) = serde_json::from_str::<Value>(text)
    {
        return safe_error_value(all, &mut body).then(|| body.to_string());
    }
    let clean = safe(all, text);
    (clean != text).then_some(clean)
}

fn label(all: &[Value], text: &str) -> String {
    let clean = safe(all, text);
    if clean.contains("://") || clean.chars().any(char::is_control) {
        return "[已隐藏]".into();
    }
    clean.chars().take(256).collect()
}

// 仅记录最后一次实际尝试的传输证据。正文里的错误码和响应头状态不能互相代替。
#[derive(Clone, Copy)]
enum FailureStage {
    ConnectFailed,
    BeforeHeaders,
    UpstreamStatus,
    StreamInterrupted,
}
#[path = "stream_evidence.rs"]
mod stream_evidence;

#[derive(Default)]
struct AttemptEvidence {
    observed: stream_evidence::Observed,
    status: Option<u16>,
    failure: Option<FailureStage>,
}
impl AttemptEvidence {
    fn record(&self, log: &mut Value, code: u16) {
        if let Some(status) = self.status {
            log["upstreamStatus"] = json!(status);
        }
        if code < 400 || code == 499 {
            return;
        }
        let (stage, message) = match self.failure {
            Some(FailureStage::ConnectFailed)
                if code == 502
                    && self.status.is_none()
                    && log["outcome"] == "failed"
                    && log.get("retryBlocked").is_none() =>
            {
                (
                    "connect_failed",
                    crate::diagnostics::insights::CONNECT_FAILED_LOG,
                )
            }
            Some(FailureStage::BeforeHeaders) => (
                "before_headers",
                "本机 HTTP 502：未取到上游响应头，送达未知。",
            ),
            Some(FailureStage::UpstreamStatus) if self.status == Some(code) => {
                ("upstream_status", "上游返回 HTTP 502。")
            }
            Some(FailureStage::StreamInterrupted) => (
                "stream_interrupted",
                "已收到部分输出，随后响应中断（本机 502）。",
            ),
            _ => return,
        };
        log["failureStage"] = json!(stage);
        if code == 502 {
            log["error"] = json!(message);
        }
    }
}

pub(super) struct Trace {
    pub core: Core,
    pub start: Instant,
    pub log: Value,
    pub metrics: Metrics,
    evidence: AttemptEvidence,
    pub monitor: cache::Monitor,
    binding: Option<history::Binding>,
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
                .and_then(|v| crate::cloud::session_owner(&v))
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
        let monitor = cache::Monitor::new(core, session, enabled, plan.client);
        // Responses 复用补握手头前确认的缓存身份。临时握手和可跨线程共享的缓存键都不能证明归属。
        let conversation = if plan.responses() {
            monitor.history_key.as_deref()
        } else {
            [
                routing::identity(&plan.headers),
                s(&input["client_metadata"], "session_id"),
                s(&input["client_metadata"], "thread_id"),
                s(input, "prompt_cache_key"),
            ]
            .into_iter()
            .map(str::trim)
            .find(|v| !v.is_empty())
        };
        if let Some(id) = conversation {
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
            evidence: AttemptEvidence::default(),
            start,
            monitor,
            binding: if ws {
                None
            } else {
                history::Binding::from_plan(plan)
            },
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
        self.evidence = AttemptEvidence::default();
        self.metrics.attempt_output = false;
        // 上次拒绝的终态不属于本次尝试。整轮已有输出、用量与防重放证据继续保留。
        if self.metrics.failed.take().is_some() {
            self.metrics.terminal = None;
            self.metrics.rejected = None;
        }
        self.log["upstreamTransport"] = json!(transport);
        self.log["attempts"] = json!(self.log["attempts"].as_u64().unwrap_or_default() + 1);
        self.metrics.retry_at = None;
    }
    pub fn http_headers(&mut self, status: u16) {
        if (100..=599).contains(&status) {
            self.evidence.status = Some(status);
            if status >= 400 {
                self.evidence.failure = Some(FailureStage::UpstreamStatus);
            }
        }
    }
    pub fn before_headers(&mut self, connect: bool) -> bool {
        if self.evidence.status.is_some() || self.evidence.failure.is_some() {
            return false;
        }
        // 先前的明确拒绝只留在重试记录里；有生成、终态或防重放证据时不作建连结论。
        let m = &self.metrics;
        let failed = connect
            && self.log["inference"] == true
            && self.log["upstreamTransport"] == "http"
            && self.log.get("retryBlocked").is_none()
            && !m.generation
            && !m.output
            && !m.unknown
            && m.terminal.is_none()
            && m.failed.is_none();
        self.evidence.failure = Some(if failed {
            FailureStage::ConnectFailed
        } else {
            FailureStage::BeforeHeaders
        });
        failed
    }
    pub fn interrupted_output(&mut self) {
        // 心跳、首字节、请求的流式参数，单独都不能证明已输出。
        if self.log["streaming"] == true
            && self.metrics.attempt_output
            && self.metrics.terminal.is_none()
            && self.metrics.failed.is_none()
            && self.evidence.failure.is_none()
        {
            self.evidence.failure = Some(FailureStage::StreamInterrupted);
        }
    }

    pub fn retry(&mut self, reason: &str, code: u16) {
        // 若回退准备阶段被取消或本地拒绝，前一笔状态也只能出现在重试记录里。
        self.evidence = AttemptEvidence::default();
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

    pub fn bind_delivery(&self, value: &Value) {
        if let Some(binding) = &self.binding {
            let response = if value["response"].is_object() {
                &value["response"]
            } else {
                value
            };
            binding.remember(&self.core, s(response, "id"), false);
        }
    }

    pub fn bind_frames(&self, frames: &[Frame]) {
        if self.binding.is_some() {
            for frame in frames {
                if let Frame::Data(v) | Frame::Large(v) = frame
                    && v["response"].is_object()
                {
                    self.bind_delivery(v);
                }
            }
        }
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
        self.interrupted_output();
        self.log["outcome"] = json!("truncated");
        self.log["error"] = json!("上游响应未完整结束，未收到有效的结果。");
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
        self.evidence.record(&mut self.log, code);
        self.evidence.observed.record(&mut self.log);
        self.log["latencyMs"] = json!(self.elapsed());
        self.log["firstTokenMs"] = json!(m.first_token);
        self.log["ttftMs"] = json!(m.first_token.or(m.first_byte));
        self.log["inputTokens"] = json!(m.input);
        self.log["cachedTokens"] = json!(m.cached);
        self.log["outputTokens"] = json!(m.tokens);
        self.log["totalTokens"] = json!(m.total);
        self.log["cacheHitRatePct"] = json!(m.counts.cache_pct());
        let owner = if self.log["phuketGroupId"].is_number() {
            self.owner
        } else {
            None
        };
        self.core.db.record_response(&self.log, owner);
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
