//! 每次尝试只进行一次上游提交。复用统一出口的连接池，读超时按数据活动续期。
use super::metrics::{Frame, Sse, Trace};
use super::retry::{Budget, Evidence, Next};
use super::routing::{Attempt, Plan};
use super::*;
use bytes::Bytes;
use std::collections::VecDeque;
use tokio::time::{timeout, timeout_at};

#[path = "rejection.rs"]
mod rejection;

pub(super) const MAX_DIAGNOSTIC: usize = 256 * 1024;
const MAX_OPTION: usize = 64 * 1024;
const RESPONSE_HEADERS: &[&str] = &[
    "retry-after",
    "request-id",
    "x-request-id",
    "x-codex-turn-state",
    "x-codex-routing-hint",
    "x-reasoning-included",
];

pub(super) fn streaming(headers: &HeaderMap) -> bool {
    header_text(headers, "content-type")
        .to_ascii_lowercase()
        .contains("text/event-stream")
}
pub(super) fn payload(req: reqwest::RequestBuilder, bytes: Bytes) -> reqwest::RequestBuilder {
    // 不向传输层提供可克隆的 POST 体，所有自动重试只由本模块的证据判定触发。
    let size = bytes.len();
    let body = reqwest::Body::wrap_stream(futures_util::stream::once(async move {
        Ok::<_, std::io::Error>(bytes)
    }));
    req.header(header::CONTENT_LENGTH, size).body(body)
}
pub(super) async fn encode(body: &mut Value, large: bool) -> Result<Bytes> {
    if large {
        let data = body.take();
        let (data, result) = tokio::task::spawn_blocking(move || {
            let bytes = serde_json::to_vec(&data);
            (data, bytes)
        })
        .await
        .map_err(|_| Error::internal("无法编码请求数据。"))?;
        *body = data;
        return Ok(result?.into());
    }
    Ok(serde_json::to_vec(body)?.into())
}
pub(super) fn prepare_cache(
    trace: &mut Trace,
    plan: &Plan,
    index: usize,
    a: &mut Attempt,
    switched: bool,
    allow: bool,
) -> cache::Patch {
    if !a.native {
        return cache::Patch::default();
    }
    if trace.monitor.window.is_none() && a.headers.contains_key("x-codex-window-id") {
        let header = header_text(&a.headers, "x-codex-window-id");
        trace.monitor.window = cache::window_hash(header, &a.body["client_metadata"]);
    }
    trace.monitor.prepare(
        &trace.core,
        plan.provider(index),
        &mut a.body,
        &mut trace.log,
        switched || index > 0,
        allow,
    )
}

#[derive(Clone, Copy)]
pub(super) struct Deadline {
    idle: Duration,
    end: Instant,
}
impl Deadline {
    pub fn new(start: Instant, ms: u64) -> Self {
        let total = if ms >= 10_000 {
            (ms * 6).max(1_800_000)
        } else {
            (ms * 20).max(60_000)
        };
        Self {
            idle: Duration::from_millis(ms),
            end: start + Duration::from_millis(total),
        }
    }
    pub fn left(&self) -> Duration {
        self.end.saturating_duration_since(Instant::now())
    }
    pub fn idle(&self) -> Duration {
        self.idle.min(self.left())
    }
    pub async fn run<T>(&self, job: impl std::future::Future<Output = Result<T>>) -> Result<T> {
        timeout(self.idle(), job)
            .await
            .map_err(|_| timeout_error())?
    }
}

pub(super) struct Wire {
    pub(super) approval: Option<crate::network::Approval>,
    response: reqwest::Response,
    feedback: Option<crate::network::PoolUse>,
    pending: VecDeque<Bytes>,
    failure: Option<Error>,
    eof: bool,
    pub omitted_error: bool,
    pub status: u16,
    pub headers: HeaderMap,
    pub content_type: String,
    pub sse: bool,
    pub wait: Option<u64>,
    pub deadline: Deadline,
}
impl Wire {
    fn new(
        response: reqwest::Response,
        deadline: Deadline,
        plan: &Plan,
        mut feedback: Option<crate::network::PoolUse>,
    ) -> Self {
        if let Some(track) = &mut feedback {
            track.headers(&response);
        }
        let status = response.status().as_u16();
        let all = response.headers();
        let sse = streaming(all);
        let content_type = header_text(all, "content-type").to_ascii_lowercase();
        let wait = retry::after(header_text(all, "retry-after"));
        let mut headers = routing::pick(all, RESPONSE_HEADERS);
        if let Some(v) = all.get(header::CONTENT_TYPE) {
            headers.insert(header::CONTENT_TYPE, v.clone());
        }
        headers.retain(|_, value| {
            value.to_str().is_ok_and(|t| {
                !plan.all.iter().any(|p| {
                    let key = s(p, "apiKey");
                    !key.is_empty() && t.contains(key)
                })
            })
        });
        if sse {
            put_header(&mut headers, "x-accel-buffering", "no");
        }
        Self {
            response,
            feedback,
            approval: None,
            pending: VecDeque::new(),
            failure: None,
            eof: false,
            omitted_error: false,
            status,
            headers,
            content_type,
            sse,
            wait,
            deadline,
        }
    }
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub async fn next(&mut self) -> Result<Option<Bytes>> {
        let chunk = if let Some(chunk) = self.pending.pop_front() {
            Some(chunk)
        } else if let Some(err) = self.failure.take() {
            return Err(err);
        } else if self.eof {
            None
        } else {
            timeout(self.deadline.idle(), self.response.chunk())
                .await
                .map_err(|_| timeout_error())?
                .map_err(|_| Error::upstream("上游响应流异常中断。"))?
        };
        if let Some(track) = &mut self.feedback {
            track.chunk(chunk.as_ref());
            if chunk.is_none() {
                // 起点是实际读尽，不是收到响应头，也不包含后续业务处理。
                self.approval = track.approval();
                self.feedback = None;
            }
        }
        Ok(chunk)
    }
    pub async fn read(&mut self, limit: usize) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        while let Some(chunk) = self.next().await? {
            if buf.len().saturating_add(chunk.len()) > limit {
                return Err(Error::upstream("上游响应超出处理上限。"));
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf)
    }
    pub async fn json(&mut self, limit: usize) -> Result<Value> {
        let bytes = self.read(limit).await?;
        serde_json::from_slice(&bytes).map_err(|_| Error::upstream("上游未返回有效的 JSON 数据。"))
    }
    fn option_evidence(plan: &Plan, decoder: &Sse, frames: Vec<Frame>) -> Evidence {
        let block = if plan.responses() {
            retry::batch_block(decoder, &frames)
        } else {
            None
        };
        match frames.into_iter().next() {
            Some(Frame::Data(event)) => Evidence { event, block },
            _ => Evidence::unknown(),
        }
    }
    fn peek_deadline(&self) -> tokio::time::Instant {
        tokio::time::Instant::now() + self.deadline.idle().min(Duration::from_millis(1200))
    }

    // 只预读有界前缀判定重试。证据不足不重放；明确拒绝的正文还需独立检查。
    async fn peek(
        &mut self,
        plan: &Plan,
        a: &Attempt,
        option: bool,
        deadline: tokio::time::Instant,
    ) -> Evidence {
        let max = if option { MAX_OPTION } else { MAX_DIAGNOSTIC };
        if !(self.sse && option)
            && self
                .response
                .content_length()
                .is_some_and(|n| n > max as u64)
        {
            return Evidence::unknown();
        }
        let mut decoder = Sse::new(max);
        let mut bytes = Vec::new();
        loop {
            match timeout_at(deadline, self.response.chunk()).await {
                Err(_) => return Evidence::unknown(),
                Ok(Err(_)) => {
                    self.failure = Some(Error::upstream("上游拒绝响应未完整传输。"));
                    return Evidence::unknown();
                }
                Ok(Ok(None)) => {
                    self.eof = true;
                    break;
                }
                Ok(Ok(Some(chunk))) => {
                    self.pending.push_back(chunk.clone());
                    if bytes.len() + chunk.len() > max {
                        return Evidence::unknown();
                    }
                    bytes.extend_from_slice(&chunk);
                    if self.sse && option {
                        let frames = decoder.push(&chunk);
                        if !frames.is_empty() {
                            return Self::option_evidence(plan, &decoder, frames);
                        }
                    }
                }
            }
        }
        if option && self.sse {
            let frames = decoder.finish();
            return Self::option_evidence(plan, &decoder, frames);
        }
        if !option && plan.responses() && !plan.read_only() {
            // 入口虽是 Responses，实际交给 Messages 的推理须按消息编号和停止原因判断。
            if self.status == 502
                && plan.method == Method::POST
                && matches!(
                    a.direction,
                    Some(crate::protocol::Direction::OpenAiToClaude)
                )
            {
                return Evidence::post_gateway("/v1/messages", &self.content_type, &bytes);
            }
            // 502 空体或非结构化网关文字不能证明推理未送达；保留真实响应，不自动再次提交。
            return Evidence::responses_error(self.status, &self.content_type, &bytes);
        }
        if !option && self.status == 502 && plan.method == Method::POST {
            // Messages 映射到 Responses 时按本次实际请求判定，不能把合法的嵌套拒绝当作空壳。
            if plan.route == "/v1/messages"
                && matches!(
                    a.direction,
                    Some(crate::protocol::Direction::ClaudeToOpenAi)
                )
            {
                return Evidence::responses_error(502, &self.content_type, &bytes);
            }
            return Evidence::post_gateway(&plan.route, &self.content_type, &bytes);
        }
        Evidence::inspect(self.status, &self.content_type, &bytes)
    }
    pub async fn inspect(
        &mut self,
        plan: &Plan,
        a: &Attempt,
        trace: &mut Trace,
        injected: bool,
    ) -> Evidence {
        let mut evidence = Evidence::default();
        let mut withheld = None;
        if !plan.read_only() && !self.ok() {
            let until = self.peek_deadline();
            evidence = self.peek(plan, a, false, until).await;
            // 按实际入口判定，不依赖用户是否开启请求日志。
            let protect = (400..=599).contains(&self.status)
                && plan.route != "/v1/messages/count_tokens"
                && trace.log["transport"] != "websocket";
            if protect && !rejection::prepare(self, &plan.all) {
                withheld = Some(until);
                evidence.block.get_or_insert("uncertain");
            }
            if self.status == 429 {
                self.wait = self.wait.max(retry::event_after(&evidence.event));
                if let Some(wait) = self.wait
                    && !self.headers.contains_key(header::RETRY_AFTER)
                {
                    put_header(
                        &mut self.headers,
                        "retry-after",
                        &wait.div_ceil(1000).to_string(),
                    );
                }
            }
            if let Some(reason) = evidence.block {
                trace.log["retryBlocked"] = json!(reason);
                if evidence.event.is_object() {
                    trace.observe(&evidence.event);
                }
            }
            // 非推理接口和 WS 的 HTTP 回退仍沿用原有错误处理。
            if !protect && self.eof && !self.pending.is_empty() {
                let joined = self
                    .pending
                    .iter()
                    .flat_map(|b| b.iter().copied())
                    .collect::<Vec<_>>();
                if let Ok(text) = std::str::from_utf8(&joined)
                    && let Some(safe) = metrics::safe_error_body(&plan.all, text)
                {
                    self.pending.clear();
                    self.pending.push_back(Bytes::from(safe));
                }
            }
        } else if injected
            && self.status == 200
            && (self.sse || self.content_type.contains("application/json"))
        {
            evidence = self.peek(plan, a, true, self.peek_deadline()).await;
            if plan.responses() && retry::failure(&evidence.event) {
                // 首个 SSE 事件也会直接到达自动选项降级入口。这里只判定能否重提，后续仍按原字节交付和计量。
                evidence.guard_gateway(retry::status(&evidence.event));
                if let Some(reason) = evidence.block {
                    trace.log["retryBlocked"] = json!(reason);
                }
            }
        }
        trace.metrics.wait(self.wait);
        if let Some(until) = withheld {
            Box::pin(rejection::withhold(self, &plan.all, trace, until)).await;
        }
        evidence
    }
}

pub(super) enum Open {
    Reply(Box<Wire>, Evidence),
    Repeat,
    Backup,
}
pub(super) struct Post<'a> {
    pub plan: &'a Plan,
    pub index: usize,
    pub budget: &'a mut Budget,
    pub deadline: Deadline,
    pub large: bool,
    pub switched: bool,
    pub allow_cache: bool,
    pub follow_up: bool,
}
impl Post<'_> {
    pub async fn open(&mut self, a: &mut Attempt, trace: &mut Trace) -> Result<Open> {
        let plan = self.plan;
        let lease = crate::network::forwarding_client(&trace.core, &a.url).await;
        let mut req = lease
            .client
            .request(plan.method.clone(), a.url.clone())
            .headers(a.headers.clone());
        let mut injected = false;
        if !plan.read_only() {
            let patch = if !self.follow_up {
                prepare_cache(trace, plan, self.index, a, self.switched, self.allow_cache)
            } else {
                cache::Patch::default()
            };
            injected = patch.any();
            let bytes = encode(&mut a.body, self.large).await;
            patch.restore(&mut a.body);
            req = payload(req, bytes?);
        }
        trace.model(plan, a);
        trace.attempt("http");
        let wait = Duration::from_millis(self.budget.first_byte(plan.read_only()))
            .min(self.deadline.idle());
        let sent = Instant::now();
        let result = timeout(wait, req.send()).await;
        let response = match result {
            Ok(Ok(response)) => response,
            err => {
                let (safe, timed_out, request_error, connect) = match err {
                    Ok(Err(e)) => {
                        if let Some(track) = lease.feedback
                            && !plan.read_only()
                        {
                            track.failed(sent, &e);
                        }
                        let connect = e.is_connect();
                        (
                            connect || plan.read_only(),
                            e.is_timeout(),
                            e.is_request(),
                            connect && e.status().is_none(),
                        )
                    }
                    _ => (plan.read_only(), true, false, false),
                };
                if safe && !self.follow_up && !self.deadline.left().is_zero() {
                    match self.budget.decide(plan, a, trace, 0, None).await? {
                        Next::Repeat => return Ok(Open::Repeat),
                        Next::Backup => return Ok(Open::Backup),
                        Next::Deliver => (),
                    }
                }
                if !safe || self.follow_up {
                    trace.block();
                }
                // 重试与换线已经决策完毕。只解释末次推理连接，不能由只读可重试推断建连失败。
                let connect_failed = trace
                    .before_headers(connect && !timed_out && !self.follow_up && !plan.read_only());
                return Err(if timed_out {
                    timeout_error()
                } else if connect_failed {
                    Error::upstream(
                        "本机 502：末次尝试未建立上游连接。请检查网络或代理，重试前先核对已有回复和实际用量。",
                    )
                } else if a.native && !safe && request_error && !self.follow_up {
                    // 只说明末次 HTTP 尝试；此前可能已按明确拒绝恢复过。原生 WS 断开另有提示。
                    let mut message =
                        "本机 502：末次尝试未收到响应头，送达未知。重试前请核对上一条回复或用量。"
                            .to_owned();
                    if plan.cfg["logRequests"] == true {
                        message.push_str("见 Phuket Switch → 本地代理 → 请求日志。");
                    }
                    Error::upstream(message)
                } else {
                    Error::upstream("无法连接上游供应商或连接已中断。")
                });
            }
        };
        trace.http_headers(response.status().as_u16());
        lease.observe(&response);
        let mut wire = Wire::new(response, self.deadline, plan, lease.feedback);
        if (300..400).contains(&wire.status) {
            trace.block();
            return Err(Error::new(
                502,
                "UPSTREAM_REDIRECT",
                "上游返回意外跳转，未跟随。",
            ));
        }
        if !plan.read_only()
            && wire.ok()
            && (wire.status == 204 || wire.content_type.contains("text/html"))
        {
            trace.block();
            return Err(Error::new(
                502,
                "INVALID_RESPONSE",
                "上游返回了空响应或网页，未收到有效的模型回复。",
            ));
        }
        let evidence = wire.inspect(plan, a, trace, injected).await;
        if !self.follow_up && evidence.block.is_none() {
            if injected
                && matches!(wire.status, 200 | 400 | 422)
                && trace.monitor.reject(
                    &trace.core,
                    &mut trace.log,
                    &evidence.event,
                    wire.status == 200,
                )
            {
                trace.retry("cache", wire.status);
                return Ok(Open::Repeat);
            }
            if !wire.ok()
                && !(a.body["previous_response_id"].is_string()
                    && ws::missing_continuation(wire.status, &evidence.event))
            {
                match self
                    .budget
                    .decide(plan, a, trace, wire.status, wire.wait)
                    .await?
                {
                    Next::Repeat => return Ok(Open::Repeat),
                    Next::Backup => return Ok(Open::Backup),
                    Next::Deliver => (),
                }
            }
        }
        Ok(Open::Reply(Box::new(wire), evidence))
    }
}
