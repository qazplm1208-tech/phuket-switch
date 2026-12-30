//! 只对可以确认未送达或明确被拒的尝试重试。未知、截断、已计量和工具调用均禁止自动重放。
use super::*;
use super::{
    metrics::{Frame, Sse, Trace},
    routing::{Attempt, Plan},
};
use std::time::SystemTime;

pub(super) fn number(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|n| *n <= 9_007_199_254_740_991)
}
pub(super) fn failure(v: &Value) -> bool {
    matches!(s(v, "type"), "error" | "response.failed")
        || v["status"] == "failed"
        || v["response"]["status"] == "failed"
        || v["error"].is_object()
        || v["response"]["error"].is_object()
}
pub(super) fn detail(v: &Value) -> &Value {
    [&v["error"], &v["response"]["error"], &v["message"]["error"]]
        .into_iter()
        .find(|x| x.is_object())
        .unwrap_or(v)
}
pub(super) fn status(v: &Value) -> u16 {
    let e = detail(v);
    for n in [
        &v["status"],
        &v["status_code"],
        &e["status"],
        &e["status_code"],
        &v["response"]["status_code"],
        &v["response"]["status"],
        &e["code"],
        &v["code"],
    ] {
        if let Some(code @ 400..=599) = number(n) {
            return code as u16;
        }
    }
    [
        s(e, "code"),
        s(v, "code"),
        s(e, "type"),
        s(&v["response"], "code"),
    ]
    .into_iter()
    .find_map(symbolic_status)
    .unwrap_or_default()
}

// 展示仍按原先的数字、符号优先级取首项。是否能再提交，不能只看首项。
fn symbolic_status(key: &str) -> Option<u16> {
    Some(match key {
        "rate_limit_error" | "rate_limit_exceeded" | "too_many_requests" => 429,
        "overloaded_error" => 529,
        "server_error" | "bad_gateway" => 502,
        "service_unavailable" => 503,
        "timeout" | "gateway_timeout" => 504,
        "previous_response_not_found" | "previous_response_id_not_found" => 400,
        _ => return None,
    })
}

fn parameter_code(key: &str) -> bool {
    [
        "invalid_parameter",
        "invalid_request_error",
        "unsupported_parameter",
        "unknown_parameter",
        "unrecognized_parameter",
        "invalid_argument",
        "invalid_value",
    ]
    .iter()
    .any(|code| key.eq_ignore_ascii_case(code))
}
pub(super) fn invalid_parameter(v: &Value) -> bool {
    let e = detail(v);
    parameter_code(s(e, "code")) || parameter_code(s(e, "type"))
}

pub(super) fn after(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 64 {
        return None;
    }
    if raw.bytes().all(|c| c.is_ascii_digit() || c == b'.')
        && !raw.starts_with('.')
        && !raw.ends_with('.')
    {
        return Some((raw.parse::<f64>().ok()? * 1000.).ceil().min(86_400_000.) as u64);
    }
    if !raw.ends_with(" GMT") || raw.len() != 29 {
        return None;
    }
    Some(
        httpdate::parse_http_date(raw)
            .ok()?
            .duration_since(SystemTime::now())
            .unwrap_or_default()
            .as_millis()
            .min(86_400_000) as u64,
    )
}
pub(super) fn event_after(v: &Value) -> Option<u64> {
    for src in [detail(v), v, &v["response"]] {
        let value = &src["retry_after_ms"];
        if let Some(ms) = value
            .as_f64()
            .or_else(|| value.as_str()?.parse().ok())
            .filter(|ms| ms.is_finite() && *ms >= 0.0)
        {
            return Some(ms.ceil().min(86_400_000.) as u64);
        }
        for value in [
            &src["retry_after"],
            &src["headers"]["retry-after"],
            &src["headers"]["Retry-After"],
        ] {
            if value.is_number() {
                if let Some(ms) = after(&value.to_string()) {
                    return Some(ms);
                }
            } else if let Some(ms) = value.as_str().and_then(after) {
                return Some(ms);
            }
        }
    }
    None
}
pub(super) fn nonzero(v: &Value, depth: u8) -> bool {
    if depth > 6 {
        return true;
    }
    match v {
        Value::Null => false,
        Value::Array(a) => a.iter().any(|x| nonzero(x, depth + 1)),
        Value::Object(o) => o.values().any(|x| nonzero(x, depth + 1)),
        _ => v.as_f64().or_else(|| v.as_str()?.parse().ok()) != Some(0.0),
    }
}
fn populated(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(t) => !t.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Array(a) => !a.is_empty(),
        _ => true,
    }
}
fn placeholder(v: &Value) -> bool {
    if !matches!(s(v, "type"), "message" | "reasoning")
        || (v["type"] == "message" && v["role"] != "assistant")
        || (!v["status"].is_null()
            && !matches!(
                s(v, "status"),
                "in_progress" | "queued" | "failed" | "incomplete"
            ))
    {
        return false;
    }
    v.as_object().is_some_and(|o| {
        o.iter().all(|(name, value)| match name.as_str() {
            "type" | "role" | "id" | "status" | "phase" => true,
            "content" | "summary" | "text" | "encrypted_content" | "refusal" | "annotations" => {
                !populated(value)
            }
            _ => false,
        })
    })
}
pub(super) fn output(v: &Value) -> bool {
    if let Some(items) = v.as_array() {
        items.iter().any(|item| !placeholder(item))
    } else {
        populated(v)
    }
}
pub(super) fn output_event(v: &Value) -> bool {
    matches!(
        s(v, "type"),
        "response.output_item.added" | "response.output_item.done"
    ) && !placeholder(&v["item"])
}
pub(super) fn generated(v: &Value) -> bool {
    generated_at(v, 0)
}
fn generated_at(v: &Value, depth: u8) -> bool {
    if !v.is_object() {
        return false;
    }
    if depth > 6 {
        return true;
    }
    let kind = s(v, "type");
    if kind.ends_with("_call")
        || matches!(kind, "tool_use" | "server_tool_use" | "content_block_start")
        || kind.starts_with("response.function_call")
        || kind.starts_with("response.custom_tool_call")
        || kind.starts_with("response.image_generation")
        || (kind.starts_with("response.") && kind.contains("_call."))
        || output_event(v)
        || (kind == "response.output_text.done" && populated(&v["text"]))
    {
        return true;
    }
    if (kind.starts_with("response.audio") || kind.starts_with("response.output_audio"))
        && ["audio", "transcript", "data"]
            .iter()
            .any(|k| populated(&v[*k]))
    {
        return true;
    }
    if (kind.starts_with("response.reasoning_")
        || kind.starts_with("response.content_part")
        || kind.starts_with("response.refusal"))
        && [
            &v["text"],
            &v["refusal"],
            &v["part"]["text"],
            &v["part"]["refusal"],
            &v["encrypted_content"],
        ]
        .into_iter()
        .any(populated)
    {
        return true;
    }
    if nonzero(&v["usage"], 0) || nonzero(&v["usageMetadata"], 0) || output(&v["output"]) {
        return true;
    }
    [
        "output_text",
        "choices",
        "candidates",
        "tool_calls",
        "function_call",
        "delta",
        "content",
        "partial_output",
    ]
    .iter()
    .any(|k| populated(&v[*k]))
        || ["response", "error", "data", "message"]
            .iter()
            .any(|k| generated_at(&v[*k], depth + 1))
}
pub(super) fn has_result(v: &Value) -> bool {
    result_at(v, 0)
}
fn result_at(v: &Value, depth: u8) -> bool {
    if !v.is_object() {
        return false;
    }
    if depth > 6 || generated(v) {
        return true;
    }
    if failure(v) && (status(v) > 0 || v["type"] == "response.failed" || v["status"] == "failed") {
        return false;
    }
    [
        "usage",
        "usageMetadata",
        "output",
        "output_text",
        "choices",
        "candidates",
        "tool_calls",
        "function_call",
        "delta",
        "content",
    ]
    .iter()
    .any(|k| !v[*k].is_null())
        || [
            "response.output_",
            "response.function_call",
            "response.reasoning_",
            "response.image_generation",
            "content_block_",
            "message_delta",
        ]
        .iter()
        .any(|prefix| s(v, "type").starts_with(prefix))
        || ["response", "error", "data", "message"]
            .iter()
            .any(|k| result_at(&v[*k], depth + 1))
}

// 中转可能原样返回这些故障。即使带说明，也不能由此证明推理未执行。
// 只匹配既有结构化字段的完整码，不把它们解释成新的 HTTP 状态。
fn uncertain_code(tag: &str) -> bool {
    matches!(
        tag,
        "UPSTREAM_ERROR"
            | "TRUNCATED"
            | "WS_UPSTREAM_INTERRUPTED"
            | "INVALID_RESPONSE"
            | "UPSTREAM_REDIRECT"
    )
}

// 参数错误在原有业务口径下单独归为 400，不把它并入状态展示的首选码表。
fn symbol_conflict(node: &Value) -> bool {
    ["code", "type"].iter().any(|key| {
        let tag = s(node, key);
        symbolic_status(tag).is_some_and(|code| code != 502)
            || parameter_code(tag)
            || uncertain_code(tag)
    })
}

// 仅核对协议已有的状态位置。既不匹配消息文字，也不递归搜索模型正文或扩展数据。
fn gateway_errors(v: &Value) -> impl Iterator<Item = &Value> {
    [&v["error"], &v["response"]["error"], &v["message"]["error"]]
        .into_iter()
        .filter(|node| node.is_object())
}

fn gateway_nodes(v: &Value) -> impl Iterator<Item = &Value> {
    [v, &v["response"]]
        .into_iter()
        .filter(|n| n.is_object())
        .chain(gateway_errors(v))
}

// 至多两层错误。错误对象自己的 id、请求追踪和前轮号都不代表本轮已分配响应。
fn wrapped_nodes(v: &Value) -> impl Iterator<Item = (&Value, bool)> {
    gateway_errors(v)
        .flat_map(|e| {
            [
                (&e["response"], true),
                (&e["error"], false),
                (&e["error"]["response"], true),
                (&e["response"]["error"], false),
                (&e["response"]["error"]["response"], true),
                // 与 detail 的第三个固定位置一致。只读结构化字段，不把消息字符串当作 JSON。
                (&e["message"]["error"], false),
                (&e["message"]["error"]["response"], true),
            ]
        })
        .filter(|(n, _)| n.is_object())
}

fn execution_state(node: &Value) -> bool {
    matches!(
        s(node, "status"),
        "queued" | "in_progress" | "completed" | "incomplete" | "cancelled" | "canceled"
    ) || matches!(
        s(node, "type"),
        "response.queued"
            | "response.in_progress"
            | "response.completed"
            | "response.incomplete"
            | "response.cancelled"
    )
}

// 参数拒绝只核对本轮回执和已进入执行的结构化状态。错误自己的 id、请求追踪字段、
// 历史对照号和自由文本不是响应编号。沿用网关已有的位置和层数，不递归搜索消息正文。
pub(super) fn current_response(v: &Value) -> bool {
    let current = |node: &Value| {
        populated(&node["response_id"])
            || execution_state(node)
            || matches!(s(node, "type"), "response.created" | "response.canceled")
    };
    populated(&v["id"])
        || populated(&v["response"]["id"])
        || gateway_nodes(v).any(current)
        || wrapped_nodes(v)
            .any(|(node, is_response)| current(node) || is_response && populated(&node["id"]))
}

fn wrapped_conflict(v: &Value) -> bool {
    let assigned = |node: &Value| !s(node, "response_id").trim().is_empty();
    gateway_errors(v).any(assigned)
        || wrapped_nodes(v).any(|(node, is_response)| {
            assigned(node)
                || is_response && !s(node, "id").trim().is_empty()
                || execution_state(node)
                || ["status", "status_code", "code"].iter().any(|key| {
                    number(&node[*key])
                        .is_some_and(|code| (100..=599).contains(&code) && code != 502)
                })
                || symbol_conflict(node)
        })
}

fn gateway_signal(v: &Value) -> bool {
    gateway_nodes(v)
        .chain(wrapped_nodes(v).map(|(node, _)| node))
        .any(|node| {
            ["status", "status_code", "code"]
                .iter()
                .any(|key| number(&node[*key]) == Some(502))
                || ["code", "type"]
                    .iter()
                    .any(|key| symbolic_status(s(node, key)) == Some(502))
        })
}

// 非成功 HTTP 取实际响应码；WS 和 HTTP 200 的业务事件取原有首选码。
// 首选异码或无可用状态时，另一个明确的 502 不能授权切线、降级或展开历史。
pub(super) fn gateway_blocked(v: &Value, code: u16, ambiguous: bool) -> bool {
    if code == 502 {
        ambiguous || !gateway_refusal(v, Gateway::Responses)
    } else {
        gateway_signal(v)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gateway {
    Responses,
    Chat,
    Messages,
    Gemini,
}

// 只在去掉客户端前缀的精确推理路径上使用，避免把文件、模型发现和计数作为生成。
fn write_gateway(route: &str) -> Option<Gateway> {
    match route {
        "/v1/chat/completions" => Some(Gateway::Chat),
        "/v1/messages" => Some(Gateway::Messages),
        _ => {
            let (model, op) = route.strip_prefix("/v1beta/models/")?.split_once(':')?;
            (!model.is_empty()
                && !model.contains('/')
                && matches!(op, "generateContent" | "streamGenerateContent"))
            .then_some(Gateway::Gemini)
        }
    }
}

// 仅用于真实的 Responses HTTP 502。空壳、相互矛盾的状态或已分配的响应编号，
// 即使带 error 也不足以让本地代理再次提交。是否已有输出或用量由原有判据优先检查。
// 上述原规则不变。其他推理协议只在实际 HTTP 502 时复用并核对自己的响应字段。
fn gateway_conflict(v: &Value, prior: bool, kind: Gateway) -> bool {
    let response = &v["response"];
    if !response.is_null() && !response.is_object() {
        return true;
    }
    // 只读协议定义的回执位置，不把 error.id、请求追踪号或消息文字当作本轮号。
    let receipt = match kind {
        Gateway::Chat => matches!(s(v, "object"), "chat.completion" | "chat.completion.chunk"),
        Gateway::Messages => {
            populated(&v["message"]["id"])
                || populated(&v["stop_reason"])
                || populated(&v["message"]["stop_reason"])
        }
        Gateway::Gemini => {
            populated(&v["promptFeedback"])
                || gateway_nodes(v)
                    .chain(wrapped_nodes(v).map(|(node, _)| node))
                    .any(|node| populated(&node["responseId"]))
        }
        Gateway::Responses => false,
    };
    if receipt {
        return true;
    }
    gateway_nodes(v).any(|node| {
        let status = &node["status"];
        let status_ok = status.is_null()
            // Gemini 的结构化错误同时提供数字 code 和符号 status，单有符号不能授权重提。
            || kind == Gateway::Gemini && number(&node["code"]) == Some(502)
                && matches!(status.as_str(), Some("UNAVAILABLE" | "INTERNAL"))
            || if prior {
                matches!(status.as_str(), Some("queued" | "in_progress"))
            } else {
                status == "failed" || number(status) == Some(502)
            };
        !status_ok
            || !node["status_code"].is_null() && number(&node["status_code"]) != Some(502)
            || number(&node["code"]).is_some_and(|n| n != 502)
            || symbol_conflict(node)
    }) || [v, response].iter().any(|node| {
        kind != Gateway::Gemini && populated(&node["id"])
            || populated(&node["response_id"])
            || prior && !node["error"].is_null()
    })
}

// WS 业务事件也复用同一拒绝判据，但不能将事件码记成 HTTP 响应头。
fn gateway_refusal(v: &Value, kind: Gateway) -> bool {
    if !v.is_object()
        || gateway_conflict(v, false, kind)
        || wrapped_conflict(v)
        || kind != Gateway::Responses
            && (!v["response"].is_null() || v["type"] == "response.failed")
        || !v["type"].is_null() && !matches!(s(v, "type"), "error" | "response.failed")
    {
        return false;
    }
    // 只接受唯一的结构化错误。顶层 message、孤立事件名、请求编号或退避参数都不算。
    let error = match (v.get("error"), v["response"].get("error")) {
        (Some(e), None) | (None, Some(e)) if e.is_object() => e,
        _ => return false,
    };
    // 已识别的异类状态不能借 502 获得重试；保留已有的嵌套错误说明、错误类型与错误码。
    match status(error) {
        502 => true,
        0 => !s(error, "message").trim().is_empty(),
        _ => false,
    }
}

// 首次拒绝只允许同批出现结束符或心跳。先检查已读到的结果，不从半帧猜测内容。
pub(super) fn batch_block(decoder: &Sse, frames: &[Frame]) -> Option<&'static str> {
    let [Frame::Data(first), rest @ ..] = frames else {
        return None;
    };
    if !failure(first) {
        return None;
    }
    if rest
        .iter()
        .any(|f| matches!(f, Frame::Data(v) | Frame::Large(v) if generated(v)))
    {
        return Some("result");
    }
    (decoder.conflicting_name
        || decoder.pending_event()
        || rest.iter().any(|f| !matches!(f, Frame::Done)))
    .then_some("uncertain")
}

#[derive(Default)]
pub(super) struct Evidence {
    pub event: Value,
    pub block: Option<&'static str>,
}
impl Evidence {
    pub fn unknown() -> Self {
        Self {
            event: Value::Null,
            block: Some("uncertain"),
        }
    }
    pub fn inspect(code: u16, content_type: &str, bytes: &[u8]) -> Self {
        Self::inspect_body(code, content_type, bytes, None)
    }

    #[cfg(test)]
    pub fn responses_gateway(content_type: &str, bytes: &[u8]) -> Self {
        Self::responses_error(502, content_type, bytes)
    }

    pub fn responses_error(code: u16, content_type: &str, bytes: &[u8]) -> Self {
        let mut evidence = Self::inspect_body(code, content_type, bytes, Some(Gateway::Responses));
        evidence.guard_gateway(code);
        evidence
    }

    pub fn guard_gateway(&mut self, code: u16) {
        if self.block.is_none() && gateway_blocked(&self.event, code, false) {
            self.block = Some(if generated(&self.event) {
                "result"
            } else {
                "uncertain"
            });
        }
    }

    pub(super) fn post_gateway(route: &str, content_type: &str, bytes: &[u8]) -> Self {
        let Some(kind) = write_gateway(route) else {
            return Self::inspect(502, content_type, bytes);
        };
        let mut proof = Self::inspect_body(502, content_type, bytes, Some(kind));
        if proof.block.is_none() && !gateway_refusal(&proof.event, kind) {
            proof.block = Some("uncertain");
        }
        proof
    }

    fn inspect_body(code: u16, content_type: &str, bytes: &[u8], kind: Option<Gateway>) -> Self {
        let responses = kind == Some(Gateway::Responses);
        let gateway = kind.is_some() && code == 502;
        let Ok(raw) = std::str::from_utf8(bytes) else {
            return Self::unknown();
        };
        let raw = raw.trim();
        if raw.is_empty() {
            return Self::default();
        }
        if content_type.contains("event-stream")
            || raw
                .lines()
                .any(|l| l.starts_with("data:") || l.starts_with("event:"))
        {
            let mut decoder = Sse::new(256 * 1024);
            let mut frames = decoder.push(bytes);
            frames.extend(decoder.finish());
            let mut events = Vec::new();
            let mut done = false;
            let mut ambiguous = decoder.conflicting_name;
            for frame in frames {
                match frame {
                    Frame::Data(v) => {
                        ambiguous |= done;
                        events.push(v);
                    }
                    Frame::Done => done = true,
                    // 后续坏帧不能抹掉前面已完整解析的消费证据。
                    _ if gateway => ambiguous = true,
                    _ => return Self::unknown(),
                }
            }
            let Some(last) = events.last() else {
                return Self::unknown();
            };
            let declared = failure(last) && (status(last) > 0 || last["type"] == "response.failed");
            if let Some(entry) = events.iter().find(|ev| {
                if declared {
                    generated(ev)
                } else {
                    has_result(ev)
                }
            }) {
                return Self {
                    event: entry.clone(),
                    block: Some("result"),
                };
            }
            if !failure(last)
                // 其他协议没有 Responses 的无编号创建壳，拒绝之前不能有额外业务事件。
                || gateway && (ambiguous || !responses && events.len() != 1)
                // 真正的参数拒绝也必须是唯一业务事件；不能忽略前面的进度或本轮编号。
                || responses && matches!(code, 400 | 422)
                    && (ambiguous || events.len() != 1) && cache::rejection(last, false).is_some()
                || events[..events.len() - 1].iter().any(|ev| {
                    !declared
                        || gateway && gateway_conflict(ev, true, Gateway::Responses)
                        || responses && !gateway && gateway_signal(ev)
                        || !matches!(
                            s(ev, "type"),
                            "response.created" | "response.in_progress" | "response.queued"
                        )
                })
            {
                return Self::unknown();
            }
            // 已收到排队或执行事件，不再用后到的网关拒绝重提。无编号的创建壳仍按原规则判断。
            let progress = gateway
                && events[..events.len() - 1]
                    .iter()
                    .any(|ev| matches!(s(ev, "type"), "response.queued" | "response.in_progress"));
            return Self {
                event: events.pop().unwrap_or_default(),
                block: progress.then_some("uncertain"),
            };
        }
        if !raw.starts_with(['{', '[']) && !content_type.contains("json") {
            return Self::default();
        }
        let Ok(event) = serde_json::from_str::<Value>(raw) else {
            return Self::unknown();
        };
        if !event.is_object() {
            return Self::unknown();
        }
        let contradictory = [&event, &event["response"]].iter().any(|v| {
            matches!(
                s(v, "status"),
                "completed" | "incomplete" | "in_progress" | "queued" | "cancelled"
            )
        }) || matches!(
            s(&event, "type"),
            "response.created"
                | "response.in_progress"
                | "response.completed"
                | "response.incomplete"
                | "response.queued"
                | "response.cancelled"
        );
        let block = if contradictory {
            Some(if generated(&event) {
                "result"
            } else {
                "uncertain"
            })
        } else if if failure(&event) && matches!(code, 429 | 502 | 503 | 504) {
            generated(&event)
        } else {
            has_result(&event)
        } {
            Some("result")
        } else {
            None
        };
        Self { event, block }
    }
}

#[derive(PartialEq, Eq, Debug)]
pub(super) enum Next {
    Repeat,
    Backup,
    Deliver,
}

pub(super) struct Budget {
    used: u64,
    limit: u64,
    pub more: bool,
    index: usize,
    timeout: u64,
}
impl Budget {
    pub fn new(plan: &Plan, index: usize) -> Self {
        Self {
            used: 0,
            limit: plan.cfg["autoRetryCount"].as_u64().unwrap_or(2).min(5),
            more: index + 1 < plan.len(),
            index,
            timeout: plan.timeout(),
        }
    }
    pub fn first_byte(&self, read_only: bool) -> u64 {
        if read_only && (self.more || self.used < self.limit) && self.timeout >= 30_000 {
            (self.timeout * 45 / 100).clamp(15_000, 120_000)
        } else {
            self.timeout
        }
    }
    pub async fn decide(
        &mut self,
        plan: &Plan,
        a: &mut Attempt,
        trace: &mut Trace,
        code: u16,
        wait: Option<u64>,
    ) -> Result<Next> {
        if trace.log["retryBlocked"].is_string() || trace.metrics.generation || trace.metrics.output
        {
            return Ok(Next::Deliver);
        }
        if self.index > 0 && matches!(code, 401 | 403 | 404) {
            let key = format!(
                "{}:{}",
                routing::scope(plan.provider(self.index)),
                plan.model
            );
            trace.core.proxy.0.backup_cooldown.pause(key, 60, 512);
            if self.more {
                trace.retry("failover", code);
                return Ok(Next::Backup);
            }
            return Err(Error::new(
                503,
                "NO_HEALTHY_PROVIDER",
                "备用供应商拒绝请求，请检查分组和密钥。",
            ));
        }
        if matches!(code, 502 | 503)
            && self.used < self.limit
            && let Some(base) = a.hybrid.as_deref()
            && a.body["model"] != base
        {
            a.body["model"] = json!(base);
            trace.log["fastFallback"] = json!(true);
            self.used += 1;
            trace.retry("fast", code);
            return Ok(Next::Repeat);
        }
        // 0 只能由明确的建连失败传入，不能代表已经写入的请求超时。
        if !matches!(code, 0 | 408 | 429 | 500 | 502 | 503 | 504 | 529) {
            return Ok(Next::Deliver);
        }
        if self.more {
            trace.retry("failover", code);
            return Ok(Next::Backup);
        }
        if self.used >= self.limit
            || (code == 429 && wait.is_some_and(|n| n > (self.timeout / 2).min(15_000)))
        {
            return Ok(Next::Deliver);
        }
        self.used += 1;
        trace.retry("retry", code);
        let delay = wait.map(|ms| ms.min(15_000)).unwrap_or_else(|| {
            if self.timeout < 2000 {
                15 * self.used
            } else {
                (400 << (self.used - 1)).min(2000)
            }
        });
        tokio::time::sleep(Duration::from_millis(delay)).await;
        Ok(Next::Repeat)
    }
}
