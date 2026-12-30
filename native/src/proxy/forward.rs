//! HTTP 的普通成功路径逐块传递 Bytes，由下游背压驱动读取；仅协议转换或工具回调需要解包。
use super::metrics::{Frame, JsonProbe, Sse, Trace};
use super::response_model::ModelRewrite;
use super::routing::{Attempt, Plan};
use super::transport::{Deadline, MAX_DIAGNOSTIC, Open, Post, Wire};
use super::*;
use crate::{
    media::{self, VideoSession},
    protocol::{self, Direction, Translator},
};
use axum::body::Body;
use bytes::Bytes;
use futures_util::stream;
use std::error::Error as _;

#[cfg(test)]
#[path = "http_outcome_tests.rs"]
mod http_outcome_tests;

fn large_body() -> Error {
    Error::new(413, "REQUEST_TOO_LARGE", "请求体超出 128 MiB 限制。")
}
async fn parse(bytes: Bytes) -> Result<Value> {
    let large = bytes.len() > 512 * 1024;
    let decode = move || {
        serde_json::from_slice::<Value>(&bytes).map_err(|_| Error::bad("请提交有效的 JSON 请求。"))
    };
    if large {
        return tokio::task::spawn_blocking(decode)
            .await
            .map_err(|_| Error::internal("解析推理请求失败。"))?;
    }
    decode()
}
enum Delivery {
    Ready(Response, u16),
    Stream(Box<Wire>, Option<Direction>),
}
fn response(status: u16, headers: HeaderMap, body: Body) -> Response {
    let mut res = Response::new(body);
    *res.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    *res.headers_mut() = headers;
    res
}
fn json_response(value: Value, mut headers: HeaderMap) -> Result<Delivery> {
    put_header(&mut headers, "content-type", "application/json");
    Ok(Delivery::Ready(
        response(200, headers, Body::from(serde_json::to_vec(&value)?)),
        200,
    ))
}
pub(super) async fn http(service: &Service, req: Request) -> Result<Response> {
    let started = Instant::now();
    let core = &service.core;
    let cfg = core.db.get("proxySettings")?;
    let (parts, body) = req.into_parts();
    let read = parts.method == Method::GET || parts.method == Method::HEAD;
    let mut bytes = if read {
        Bytes::new()
    } else {
        if header_text(&parts.headers, "content-length")
            .parse::<u64>()
            .is_ok_and(|n| n > MAX_BODY as u64)
        {
            return Err(large_body());
        }
        let content_type = header_text(&parts.headers, "content-type")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !content_type.is_empty()
            && content_type != "application/json"
            && !content_type.ends_with("+json")
        {
            return Err(Error::bad("推理请求应使用 JSON 格式。"));
        }
        tokio::time::timeout(
            Duration::from_secs(300),
            axum::body::to_bytes(body, MAX_BODY),
        )
        .await
        .map_err(|_| Error::new(408, "REQUEST_TIMEOUT", "读取推理请求超时。"))?
        .map_err(|e| {
            if e.source()
                .is_some_and(|v| v.is::<http_body_util::LengthLimitError>())
            {
                large_body()
            } else {
                Error::bad("无法读取推理请求。")
            }
        })?
    };
    let large = bytes.len() > 512 * 1024;
    let mut input = if read {
        json!({})
    } else {
        parse(bytes.clone()).await?
    };
    let linked = !input["previous_response_id"].is_null();
    let previous = history::Bindings::previous(core, &mut input)?;
    let mut plan = Plan::new(core, cfg, parts.method, &parts.uri, parts.headers, &input)?;
    if linked && (previous.is_some() || plan.aggregated) {
        history::check_binding(previous.as_ref(), &plan, false)?;
        if !plan.responses() || plan.provider(0)["protocol"] != OPENAI {
            return Err(resend());
        }
    }
    if plan.len() <= 1 {
        bytes = Bytes::new();
    }
    let session = if plan.responses() {
        cache::session(&plan.headers, &input)
    } else {
        None
    };
    let mut trace = Trace::new(core, &plan, &input, session, false, started);
    core.proxy.0.counter.fetch_add(1, Ordering::Relaxed);
    let deadline = Deadline::new(Instant::now(), plan.timeout());
    let job = run(&mut plan, &mut trace, input, bytes, large, deadline);
    let delivery = tokio::time::timeout(deadline.left(), job)
        .await
        .unwrap_or_else(|_| Err(timeout_error()));
    match delivery {
        Err(error) => {
            trace.fail(&error);
            Err(error)
        }
        Ok(Delivery::Ready(response, code)) => {
            trace.finish(code);
            Ok(response)
        }
        Ok(Delivery::Stream(wire, direction)) => {
            Ok(pipe(service.stop.clone(), wire, trace, direction, &plan))
        }
    }
}

pub(super) async fn prepare_video(
    core: &Core,
    plan: &Plan,
    index: usize,
    a: &mut Attempt,
    prior: Option<&VideoSession>,
    deadline: Deadline,
) -> Result<Option<VideoSession>> {
    if !a.native {
        return Ok(None);
    }
    let video = deadline
        .run(media::prepare_scoped(
            core,
            plan.provider(index),
            &mut a.body,
            prior,
        ))
        .await?;
    Ok((!video.is_empty()).then_some(video))
}
pub(super) fn no_provider() -> Error {
    Error::new(503, "NO_PROVIDER", "当前协议没有可用的供应商。")
}
pub(super) fn resend() -> Error {
    Error::new(
        400,
        "previous_response_not_found",
        "无法续接上轮响应，请使用完整上下文重新发送。",
    )
}
pub(super) fn truncated() -> Error {
    Error::new(
        502,
        "TRUNCATED",
        "上游响应流在完成前中断，本地代理未因此重发请求。",
    )
}
pub(super) fn upstream_failure(plan: &Plan, code: u16, v: &Value) -> Error {
    let detail = retry::detail(v);
    let msg = s(detail, "message");
    let message = if !msg.is_empty() && (plan.google || plan.responses()) {
        metrics::safe(&plan.all, msg)
            .chars()
            .take(2000)
            .collect::<String>()
    } else {
        format!("上游供应商返回 HTTP {code}。")
    };
    let error_code = s(detail, "code");
    let code_name = if !plan.google
        && routing::valid_id(error_code, 128)
        && metrics::safe(&plan.all, error_code) == error_code
    {
        error_code
    } else {
        "UPSTREAM_ERROR"
    };
    Error::new(code, code_name, message)
}
async fn run(
    plan: &mut Plan,
    trace: &mut Trace,
    mut input: Value,
    mut original: Bytes,
    large: bool,
    deadline: Deadline,
) -> Result<Delivery> {
    if let Some(e) = plan.missing.take() {
        return Err(e);
    }
    if let Some(catalog) = plan.local_catalog.take() {
        return json_response(catalog, HeaderMap::new());
    }
    if plan.len() == 0 {
        if plan.discovery() {
            return json_response(plan.models(Value::Null), HeaderMap::new());
        }
        return Err(no_provider());
    }
    let previous = input["previous_response_id"].is_string();
    'provider: for index in 0..plan.len() {
        if index > 0 && previous {
            return Err(resend());
        }
        if index > 0 {
            input = if plan.read_only() {
                json!({})
            } else {
                parse(original.clone()).await?
            };
            if index + 1 == plan.len() {
                original = Bytes::new();
            }
        }
        let mut a = plan.prepare(index, input.take())?;
        trace.select(plan, index, &a);
        if a.count_tokens {
            let mut prompt = json!({});
            for name in ["system", "messages", "tools"] {
                if let Some(v) = remove(&mut a.body, name) {
                    prompt[name] = v;
                }
            }
            let size = serde_json::to_vec(&prompt)?.len();
            return json_response(
                json!({"input_tokens":size.div_ceil(4).max(1)}),
                HeaderMap::new(),
            );
        }
        let mut video = prepare_video(&trace.core, plan, index, &mut a, None, deadline).await?;
        let mut budget = retry::Budget::new(plan, index);
        let mut round = 0usize;
        loop {
            let job = Post {
                plan,
                index,
                budget: &mut budget,
                deadline,
                large,
                switched: false,
                allow_cache: video.is_none(),
                follow_up: round > 0,
            }
            .open(&mut a, trace)
            .await;
            let (mut wire, evidence) = match job {
                Ok(Open::Repeat) => continue,
                Ok(Open::Backup) => continue 'provider,
                Ok(Open::Reply(wire, evidence)) => (wire, evidence),
                Err(_) if plan.discovery() && !plan.local_names.is_empty() => {
                    return json_response(plan.models(Value::Null), HeaderMap::new());
                }
                Err(e) => return Err(e),
            };
            if plan.discovery() && (wire.ok() || !plan.local_names.is_empty()) {
                let upstream = if wire.ok() && plan.method != Method::HEAD {
                    wire.json(16 * 1024 * 1024).await.unwrap_or_default()
                } else {
                    Value::Null
                };
                return json_response(plan.models(upstream), HeaderMap::new());
            }
            if !wire.ok()
                && (wire.omitted_error
                    || plan.dsh
                    || plan.google
                    || plan.anthropic
                    || a.direction.is_some())
            {
                let code = wire.status;
                let err = if wire.omitted_error {
                    Error::new(
                        code,
                        "UPSTREAM_ERROR",
                        format!("上游返回 HTTP {code}。错误正文无法完整、安全地显示，已省略。"),
                    )
                } else {
                    upstream_failure(plan, code, &evidence.event)
                };
                let mut result = error_response(err, plan.google, plan.anthropic);
                wire.headers.remove(header::CONTENT_TYPE);
                wire.headers.remove("x-accel-buffering");
                result.headers_mut().extend(wire.headers);
                return Ok(Delivery::Ready(result, code));
            }
            if wire.ok()
                && let Some(video) = &mut video
            {
                match video_response(plan, trace, &mut a, &mut wire, video).await? {
                    Some(result) => return Ok(result),
                    None => {
                        round += 1;
                        if round >= media::MAX_VIDEO_TOOL_ROUNDS {
                            return Err(Error::upstream("客户端视频工具超过最大轮数。"));
                        }
                        continue;
                    }
                }
            }
            if let Some(direction) = a.direction
                && !wire.sse
            {
                let v = wire.json(16 * 1024 * 1024).await?;
                trace.observe(&v);
                let reply = protocol::response(direction, v, &plan.model)?;
                trace.bind_delivery(&reply);
                return json_response(reply, wire.headers);
            }
            return Ok(Delivery::Stream(wire, a.direction));
        }
    }
    Err(Error::upstream("没有供应商可以完成请求。"))
}

async fn video_response(
    plan: &Plan,
    trace: &mut Trace,
    a: &mut Attempt,
    wire: &mut Wire,
    video: &mut VideoSession,
) -> Result<Option<Delivery>> {
    let mut done = Vec::new();
    let mut raw = Vec::new();
    let mut terminal = Value::Null;
    if wire.sse {
        let mut decoder = Sse::new(MAX_BODY);
        'read: while let Some(chunk) = wire
            .next()
            .await
            .inspect_err(|e| trace.http_read_error(e))?
        {
            if raw.len().saturating_add(chunk.len()) > MAX_BODY {
                return Err(Error::upstream("视频回调响应过大。"));
            }
            let elapsed = trace.elapsed();
            trace.metrics.first_byte.get_or_insert(elapsed);
            raw.extend_from_slice(&chunk);
            for frame in decoder.push(&chunk) {
                let Frame::Data(mut event) = frame else {
                    continue;
                };
                trace.upstream_event(&event);
                trace.metrics.generation |= retry::generated(&event);
                if event["type"] == "response.output_item.done" && event["item"].is_object() {
                    done.push(event["item"].take());
                }
                if ws::terminal(&event) {
                    terminal = event;
                    break 'read;
                }
            }
        }
        if terminal.is_null() {
            for frame in decoder.finish() {
                if let Frame::Data(v) = frame
                    && ws::terminal(&v)
                {
                    terminal = v;
                }
            }
        }
        if terminal.is_null() {
            return Err(truncated());
        }
    } else {
        raw = wire.read(MAX_BODY).await?;
        terminal = serde_json::from_slice(&raw)
            .map_err(|_| Error::upstream("上游视频结果不是有效 JSON。"))?;
    }
    let value = if wire.sse {
        &terminal["response"]
    } else {
        &terminal
    };
    if !retry::failure(&terminal)
        && (!wire.sse || terminal["type"] == "response.completed")
        && wire
            .deadline
            .run(video.advance(&trace.core, &mut a.body, value, &done))
            .await?
    {
        trace.metrics.generation = true;
        return Ok(None);
    }
    trace.observe(&terminal);
    trace.bind_delivery(&terminal);
    let mut raw = Bytes::from(raw);
    if let Some(mut model) = ModelRewrite::new(plan, wire.sse) {
        raw = model.push(raw);
    }
    let headers = std::mem::take(&mut wire.headers);
    Ok(Some(Delivery::Ready(
        response(wire.status, headers, Body::from(raw)),
        wire.status,
    )))
}

struct Pipe {
    stop: CancellationToken,
    wire: Box<Wire>,
    trace: Trace,
    decoder: Sse,
    translator: Option<Translator>,
    model: Option<ModelRewrite>,
    translated_ids: Option<Sse>,
    check_terminal: bool,
    read_only: bool,
    json: JsonProbe,
    size: usize,
    done: bool,
}
impl Pipe {
    fn observe_frames(&mut self, frames: Vec<Frame>, elapsed: u64) {
        if self.wire.ok() && self.translator.is_none() {
            self.trace.bind_frames(&frames);
        }
        if self.wire.ok() {
            self.trace.upstream_frames(&frames);
        }
        self.trace.metrics.frames(frames, elapsed);
    }
    fn bind_translated(&mut self, bytes: &[u8], finish: bool) {
        if let Some(ids) = &mut self.translated_ids {
            for part in bytes.chunks(16 * 1024) {
                self.trace.bind_frames(&ids.push(part));
            }
            if finish {
                self.trace.bind_frames(&ids.finish());
            }
        }
    }

    fn observe(&mut self, chunk: &Bytes) {
        let elapsed = self.trace.elapsed();
        self.trace.metrics.first_byte.get_or_insert(elapsed);
        self.size = self.size.saturating_add(chunk.len());
        if self.wire.sse {
            // 单个网络块也可能含大量小事件，限制一次暂存的帧数，不改变下游分块。
            for piece in chunk.chunks(16 * 1024) {
                let frames = self.decoder.push(piece);
                self.observe_frames(frames, elapsed);
            }
        } else {
            self.json.push(chunk);
        }
    }
    fn finish(&mut self) -> Result<Option<Bytes>> {
        self.done = true;
        let mut last = None;
        if self.wire.sse {
            let elapsed = self.trace.elapsed();
            let frames = self.decoder.finish();
            self.observe_frames(frames, elapsed);
            self.trace.metrics.finish_http_response(true);
            if let Some(t) = &mut self.translator {
                let bytes = t.finish()?;
                let failed = t.is_failed();
                self.bind_translated(&bytes, true);
                if !bytes.is_empty() {
                    last = Some(Bytes::from(bytes));
                }
                if failed && self.trace.metrics.failed.is_none() {
                    self.trace.truncated();
                    return Ok(last);
                }
            }
            if self.wire.ok()
                && self.translator.is_none()
                && (self.check_terminal || self.trace.metrics.done)
                && self.trace.metrics.terminal.is_none()
            {
                self.trace.truncated();
                return Ok(last);
            }
        } else if self.size == 0 && self.wire.ok() && !self.read_only {
            self.trace.block();
            self.trace.finish(502);
            return Ok(None);
        } else {
            let snapshot = self.check_terminal && self.wire.status == 200;
            match self.json.finish() {
                // 大帧投影为空不代表原文为空。此时字节已原样交付，仅修正日志，绝不补发。
                Some(Frame::Data(v)) if snapshot && v.as_object().is_some_and(|o| o.is_empty()) => {
                    self.trace.truncated();
                    return Ok(None);
                }
                Some(Frame::Data(v) | Frame::Large(v)) => {
                    if snapshot {
                        self.trace.metrics.note_snapshot(&v);
                    }
                    if self.wire.ok() {
                        self.trace.bind_delivery(&v);
                    }
                    self.trace.observe(&v);
                    self.trace.metrics.finish_http_response(false);
                }
                _ if self.check_terminal
                    && self.wire.ok()
                    && self.wire.content_type.contains("json") =>
                {
                    self.trace.truncated();
                    return Ok(None);
                }
                _ => {}
            }
        }
        self.trace.finish(self.wire.status);
        // HTTP 读尽不等于业务完成。仅接受本次原生响应的已有成功终态，不另读正文。
        if let Some(proof) = self.wire.approval.take()
            && self.check_terminal
            && self.wire.status == 200
            && self.trace.log["statusCode"] == 200
            && self.trace.log["attempts"] == 1
            && self.trace.metrics.terminal == Some("completed")
            && self.trace.metrics.failed.is_none()
            && !self.trace.metrics.unknown
            && self.trace.log.get("retryBlocked").is_none()
        {
            proof.success();
        }
        Ok(last)
    }
    async fn next(&mut self) -> Result<Option<Bytes>> {
        while !self.done {
            let chunk = tokio::select! {
                _=self.stop.cancelled()=>return Err(cancelled()),
                chunk=self.wire.next()=>chunk.inspect_err(|error| {
                    self.trace.http_read_error(error);
                    self.trace.interrupted_output();
                })?
            };
            let Some(chunk) = chunk else {
                return self.finish();
            };
            self.observe(&chunk);
            let bytes = if let Some(t) = &mut self.translator {
                let data = t.push(&chunk)?;
                self.bind_translated(&data, false);
                Bytes::from(data)
            } else if let Some(model) = &mut self.model {
                model.push(chunk)
            } else {
                chunk
            };
            if self.wire.sse
                && (self.trace.metrics.failed.is_some()
                    || self
                        .translator
                        .as_ref()
                        .is_some_and(Translator::is_finished))
            {
                self.done = true;
                if self.translator.as_ref().is_some_and(Translator::is_failed)
                    && self.trace.metrics.failed.is_none()
                {
                    self.trace.truncated();
                } else {
                    self.trace.finish(self.wire.status);
                }
            }
            if !bytes.is_empty() {
                return Ok(Some(bytes));
            }
        }
        Ok(None)
    }
}
fn pipe(
    stop: CancellationToken,
    mut wire: Box<Wire>,
    mut trace: Trace,
    direction: Option<Direction>,
    plan: &Plan,
) -> Response {
    if wire.sse {
        trace.log["streaming"] = json!(true);
    }
    let status = wire.status;
    let headers = std::mem::take(&mut wire.headers);
    let model = if wire.ok() {
        ModelRewrite::new(plan, wire.sse)
    } else {
        None
    };
    // 跨协议时转换器会生成客户端看到的新编号，不能用原 Messages 编号登记续接。
    let translated_ids = (plan.aggregated && plan.responses() && direction.is_some())
        .then(|| Sse::new(MAX_DIAGNOSTIC));
    let check_terminal = plan.responses() && direction.is_none() && !plan.read_only();
    if check_terminal && wire.ok() {
        trace.metrics.watch_http_response();
    }
    let state = Pipe {
        stop,
        wire,
        trace,
        decoder: Sse::new(MAX_DIAGNOSTIC),
        model,
        translated_ids,
        translator: direction.map(|d| Translator::new(d, &plan.model)),
        check_terminal,
        read_only: plan.read_only(),
        json: JsonProbe::new(MAX_DIAGNOSTIC),
        size: 0,
        done: false,
    };
    let stream = stream::try_unfold(state, |mut pipe| async move {
        match pipe.next().await {
            Ok(bytes) => Ok::<_, Error>(bytes.map(|b| (b, pipe))),
            Err(e) => {
                if e.status != 499 && !pipe.read_only {
                    pipe.trace.block();
                }
                pipe.trace.fail(&e);
                Err(e)
            }
        }
    });
    response(status, headers, Body::from_stream(stream))
}
