//! 上游 WebSocket 使用与 HTTP 相同的池化客户端和出口。101 验证成功前不发任何推理帧。
use super::*;
use super::{
    metrics::{Frame, Sse, Trace},
    routing::Attempt,
    transport::Wire,
};
use crate::protocol::{self, Direction, Translator};
use axum::http::Version;
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures_util::{FutureExt, SinkExt, StreamExt};
use std::collections::VecDeque;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::derive_accept_key,
        protocol::{Role, WebSocketConfig},
    },
};

type Upstream = WebSocketStream<reqwest::Upgraded>;

pub(super) struct Socket {
    pub key: String,
    pub recovery_key: String,
    stream: Upstream,
}
pub(super) fn interrupted() -> Error {
    Error::new(
        502,
        "WS_UPSTREAM_INTERRUPTED",
        "上游 WebSocket 在完成前断开，本地代理未因此重发请求。同线路同模型的新请求将在五分钟内暂用 HTTP。",
    )
}
pub(super) fn has_token(headers: &HeaderMap, name: &str, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|part| part.trim().eq_ignore_ascii_case(token))
}
impl Socket {
    pub async fn connect(
        core: &Core,
        a: &Attempt,
        key: String,
        recovery_key: String,
    ) -> Result<(Self, Option<String>)> {
        let nonce = STANDARD.encode(rand::random::<[u8; 16]>());
        let expected = derive_accept_key(nonce.as_bytes());
        let mut headers = routing::pick(&a.headers, routing::SAFE_OPENAI);
        if let Some(auth) = a.headers.get(header::AUTHORIZATION) {
            headers.insert(header::AUTHORIZATION, auth.clone());
        }
        put_header(
            &mut headers,
            "openai-beta",
            "responses_websockets=2026-02-06",
        );
        put_header(&mut headers, "connection", "Upgrade");
        put_header(&mut headers, "upgrade", "websocket");
        put_header(&mut headers, "sec-websocket-version", "13");
        put_header(&mut headers, "sec-websocket-key", &nonce);
        let response = core
            .http(a.url.as_str())
            .await
            .get(a.url.clone())
            .version(Version::HTTP_11)
            .headers(headers)
            .send()
            .await?;
        let h = response.headers();
        if response.status() != StatusCode::SWITCHING_PROTOCOLS
            || !header_text(h, "upgrade").eq_ignore_ascii_case("websocket")
            || !has_token(h, "connection", "upgrade")
            || header_text(h, "sec-websocket-accept") != expected
            || h.get_all("sec-websocket-accept").iter().count() != 1
            || h.contains_key("sec-websocket-protocol")
            || h.contains_key("sec-websocket-extensions")
        {
            return Err(Error::upstream("上游拒绝 WebSocket 握手。"));
        }
        let turn = header_text(h, "x-codex-turn-state");
        let turn = (!turn.is_empty() && turn.len() <= 8192).then(|| turn.to_owned());
        let socket = response.upgrade().await?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_BODY))
            .max_frame_size(Some(MAX_BODY))
            .read_buffer_size(16 * 1024)
            .write_buffer_size(16 * 1024);
        let stream = WebSocketStream::from_raw_socket(socket, Role::Client, Some(config)).await;
        Ok((
            Self {
                key,
                recovery_key,
                stream,
            },
            turn,
        ))
    }
    // 仅在新一轮尚未提交时丢弃已由对端关闭或残留数据的连接。
    pub fn reusable(&mut self) -> bool {
        for _ in 0..8 {
            match self.stream.next().now_or_never() {
                None => return true,
                Some(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
                _ => return false,
            }
        }
        false
    }
    pub async fn send(&mut self, bytes: Bytes) -> Result<()> {
        if bytes.len() > MAX_BODY {
            return Err(Error::new(
                413,
                "REQUEST_TOO_LARGE",
                "请求超出 WebSocket 单帧大小限制。",
            ));
        }
        let text = bytes
            .try_into()
            .map_err(|_| Error::bad("无法编码 WebSocket 请求帧。"))?;
        self.stream
            .send(Message::Text(text))
            .await
            .map_err(|_| interrupted())
    }
    pub async fn close(&mut self) {
        let _ = tokio::time::timeout(Duration::from_millis(100), self.stream.close(None)).await;
    }
    async fn next(&mut self, received: bool, trace: &mut Trace) -> Result<Packet> {
        loop {
            match self.stream.next().await {
                Some(Ok(Message::Text(text))) => {
                    let event = serde_json::from_str::<Value>(&text).unwrap_or_default();
                    trace.upstream_event(&event);
                    return Ok(Packet {
                        event,
                        raw: Some(text.into()),
                        synthetic: false,
                    });
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                Some(Ok(Message::Close(Some(frame))))
                    if !received
                        && u16::from(frame.code) == 1013
                        && frame
                            .reason
                            .trim()
                            .eq_ignore_ascii_case("no available account") =>
                {
                    return Err(Error::new(
                        503,
                        "WS_NO_ACCOUNT",
                        "上游 WebSocket 暂无可用账号。",
                    ));
                }
                None | Some(Ok(Message::Close(_))) => {
                    trace.disconnected();
                    return Err(interrupted());
                }
                Some(Err(e)) => {
                    use tokio_tungstenite::tungstenite::{Error as WsError, error::ProtocolError};
                    if matches!(
                        e,
                        WsError::Io(_)
                            | WsError::ConnectionClosed
                            | WsError::AlreadyClosed
                            | WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake)
                    ) {
                        trace.disconnected();
                    }
                    return Err(interrupted());
                }
                _ => return Err(interrupted()),
            }
        }
    }
}
pub(super) struct Packet {
    pub event: Value,
    pub raw: Option<Bytes>,
    pub synthetic: bool,
}
impl Packet {
    fn new(event: Value, synthetic: bool) -> Self {
        Self {
            event,
            raw: None,
            synthetic,
        }
    }
    pub fn bytes(&mut self) -> Result<Bytes> {
        if let Some(raw) = self.raw.take() {
            Ok(raw)
        } else {
            Ok(serde_json::to_vec(&self.event)?.into())
        }
    }
}
pub(super) fn shell(model: &str) -> Value {
    json!({"id":format!("resp_{}",crate::id()),"object":"response","created_at":chrono::Utc::now().timestamp(),
        "status":"in_progress","model":model,"error":null,"incomplete_details":null,"output":[],"output_text":"","usage":null})
}
pub(super) struct HttpEvents {
    wire: Wire,
    queue: VecDeque<Packet>,
    sse: Sse,
    original: Option<Sse>,
    seen_original: bool,
    // 保留 HTTP 已拒绝重提的证据，不能在封装成 WS 事件后重新放行。
    pub(super) retry_block: Option<&'static str>,
    saw_done: bool,
    translator: Option<Translator>,
    ended: bool,
}
impl HttpEvents {
    pub async fn new(
        mut wire: Wire,
        mut retry_block: Option<&'static str>,
        direction: Option<Direction>,
        model: &str,
        trace: &mut Trace,
    ) -> Result<Self> {
        let mut queue = VecDeque::new();
        let ended = !wire.sse;
        if ended {
            let mut value = wire
                .json(if direction.is_some() {
                    16 * 1024 * 1024
                } else {
                    MAX_BODY
                })
                .await?;
            let synthetic = !value["id"].is_string() && !value["response"]["id"].is_string();
            if let Some(direction) = direction {
                trace.metrics.generation |= retry::generated(&value);
                value = protocol::response(direction, value, model)?;
            }
            if ws::terminal(&value) {
                queue.push_back(Packet::new(value, synthetic));
            } else if retry::failure(&value) {
                // 无事件类型的原始 JSON 会再包一层 response；在包装前按原字段核对，避免漏看内层响应号或异码。
                if direction.is_none()
                    && retry::gateway_blocked(&value, retry::status(&value), false)
                {
                    retry_block.get_or_insert("uncertain");
                }
                queue.push_back(Packet::new(
                    json!({"type":"response.failed","response":value}),
                    synthetic,
                ));
            } else if direction.is_none()
                && matches!(s(&value, "status"), "queued" | "in_progress" | "cancelled")
            {
                // 只有快照，无后续事件。保留状态和已有输出；未完成时交给现有流尾检查。
                trace.metrics.note_snapshot(&value);
                let kind = format!("response.{}", s(&value, "status"));
                queue.push_back(Packet::new(
                    json!({"type":kind,"sequence_number":0,"response":value}),
                    synthetic,
                ));
            } else {
                if !value["output"].is_array() && !value["output_text"].is_string() {
                    return Err(Error::new(
                        502,
                        "INVALID_RESPONSE",
                        "上游未返回有效的 Responses 对象。",
                    ));
                }
                if direction.is_none() {
                    trace.metrics.note_snapshot(&value);
                }
                let mut created = shell(model);
                if value["id"].is_string() {
                    created["id"] = value["id"].clone();
                }
                if list(&value["output"]).is_empty() && !s(&value, "output_text").is_empty() {
                    value["output"] = json!([{"id":format!("msg_{}",s(&created,"id")),"type":"message","role":"assistant","status":"completed",
                        "content":[{"type":"output_text","text":value["output_text"],"annotations":[]}]}]);
                }
                queue.push_back(Packet::new(
                    json!({"type":"response.created","sequence_number":0,"response":created}),
                    synthetic,
                ));
                for (i, item) in list(&value["output"]).iter().enumerate() {
                    for kind in ["response.output_item.added", "response.output_item.done"] {
                        queue.push_back(Packet::new(json!({"type":kind,"sequence_number":queue.len(),"item":item,"output_index":i}),synthetic));
                    }
                }
                let status = if value["status"] == "incomplete" {
                    "incomplete"
                } else {
                    "completed"
                };
                if let Value::Object(extra) = value {
                    created.as_object_mut().unwrap().extend(extra);
                }
                created["status"] = json!(status);
                let mut event =
                    json!({"type":format!("response.{status}"),"sequence_number":queue.len()});
                event["response"] = created;
                queue.push_back(Packet::new(event, synthetic));
            }
        }
        Ok(Self {
            wire,
            queue,
            ended,
            seen_original: false,
            retry_block,
            saw_done: false,
            sse: Sse::new(MAX_BODY),
            original: direction.map(|_| Sse::new(16 * 1024 * 1024)),
            translator: direction.map(|d| Translator::new(d, model)),
        })
    }
    // 结束符不下发给 WS；它之后的拒绝，以及事件名和载荷不一致的拒绝，均不能据此重发。
    pub fn ambiguous_gateway(&self) -> bool {
        self.saw_done
            || self.sse.conflicting_name
            || self
                .original
                .as_ref()
                .is_some_and(|sse| sse.conflicting_name)
    }
    fn queue_frames(&mut self, frames: Vec<Frame>) -> Result<()> {
        // 未注入自动参数时没有前缀预读，仍需在首个终态截断队列前看完同批证据。
        if self.original.is_none() && self.retry_block.is_none() {
            self.retry_block = retry::batch_block(&self.sse, &frames);
        }
        for frame in frames {
            match frame {
                Frame::Data(v) => {
                    let terminal = ws::terminal(&v);
                    self.queue.push_back(Packet::new(v, false));
                    if terminal {
                        break;
                    }
                }
                Frame::Done => self.saw_done = true,
                _ => {
                    return Err(Error::new(
                        502,
                        "INVALID_RESPONSE",
                        "上游事件格式无效或超出单帧大小限制。",
                    ));
                }
            }
        }
        Ok(())
    }
    pub async fn next(&mut self, trace: &mut Trace) -> Result<Packet> {
        loop {
            if let Some(packet) = self.queue.pop_front() {
                return Ok(packet);
            }
            if self.ended {
                return Err(forward::truncated());
            }
            if let Some(chunk) = self
                .wire
                .next()
                .await
                .inspect_err(|e| trace.http_read_error(e))?
            {
                if let Some(original) = self.original.as_mut() {
                    let frames = original.push(&chunk);
                    trace.upstream_frames(&frames);
                    for frame in frames {
                        self.saw_done |= matches!(frame, Frame::Done);
                        if let Frame::Data(v) = frame {
                            trace.metrics.generation |= retry::generated(&v);
                            if retry::failure(&v) && !self.seen_original {
                                let mut error = v;
                                error["type"] = json!("error");
                                return Ok(Packet::new(error, false));
                            }
                            self.seen_original = true;
                            if retry::failure(&v) {
                                trace.observe(&v);
                            }
                        }
                    }
                }
                let bytes = if let Some(t) = &mut self.translator {
                    Bytes::from(t.push(&chunk)?)
                } else {
                    chunk
                };
                let frames = self.sse.push(&bytes);
                if self.original.is_none() {
                    trace.upstream_frames(&frames);
                }
                self.queue_frames(frames)?;
            } else {
                self.ended = true;
                if let Some(t) = &mut self.translator {
                    let frames = self.sse.push(&t.finish()?);
                    self.queue_frames(frames)?;
                }
                let frames = self.sse.finish();
                if self.original.is_none() {
                    trace.upstream_frames(&frames);
                }
                self.queue_frames(frames)?;
            }
        }
    }
}
pub(super) enum Source {
    Native(Box<Socket>),
    Http(Box<HttpEvents>),
}
impl Source {
    pub async fn next(
        &mut self,
        trace: &mut Trace,
        received: bool,
        deadline: transport::Deadline,
    ) -> Result<Packet> {
        match self {
            Self::Native(ws) => deadline.run(ws.next(received, trace)).await,
            // HTTP 已按每个字节块重置空闲计时；不能再按完整 SSE 事件计时，否则心跳会失效。
            Self::Http(http) => http.next(trace).await,
        }
    }
    pub async fn cancel(&mut self, frame: Bytes) -> Result<()> {
        match self {
            Self::Native(ws) => ws.send(frame).await,
            Self::Http(_) => Err(cancelled()),
        }
    }
}
