//! Responses WebSocket：同一连接串行创建，控制帧独立接收。只在交付前的明确拒绝上重试。
use super::*;
use super::{
    history::{self, Affinity, Capture, History},
    metrics::Trace,
    retry::{Budget, Next},
    routing::{Attempt, Plan},
    transport::{Deadline, Open, Post},
    ws_stream::{self, HttpEvents, Packet, Socket, Source},
};
use axum::{
    extract::{
        FromRequestParts, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::{Uri, Version},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, stream::SplitSink};
use regex::Regex;
use std::{collections::VecDeque, sync::LazyLock};
use tokio::{sync::mpsc, time::timeout};

type Sink = SplitSink<WebSocket, Message>;
pub(super) fn terminal(v: &Value) -> bool {
    matches!(
        s(v, "type"),
        "response.completed"
            | "response.cancelled"
            | "response.incomplete"
            | "response.failed"
            | "error"
    )
}
pub(super) fn missing_continuation(code: u16, v: &Value) -> bool {
    // 同一拒绝也可能命中续接提示；已有本轮回执时，不能换一个恢复分支再提交。
    if !matches!(code, 0 | 400 | 404) || retry::current_response(v) {
        return false;
    }
    let detail = retry::detail(v);
    static MISSING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)previous[_ ]response(?:[_ ]id)?.*(?:not[_ ]found|not available for this user|requires an openai api[- ]?key|not supported.*http|http requests)").unwrap()
    });
    matches!(
        s(detail, "code"),
        "previous_response_not_found" | "previous_response_id_not_found"
    ) || MISSING.is_match(s(detail, "message"))
}
fn eligible(p: &Value, cfg: &Value) -> bool {
    static OTHER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("(?i)deepseek|kimi|glm|zhipu|moonshot|qwen|minimax|grok").unwrap()
    });
    cfg["openaiWebSocket"] == true
        && p["protocol"] == OPENAI
        && !["phuketPlatform", "phuketGroupName", "model"]
            .iter()
            .any(|k| OTHER.is_match(s(p, k)))
}
pub(super) async fn upgrade(service: &Service, req: Request) -> Result<Response> {
    let core = &service.core;
    let token = core.proxy.0.ws_cancel.lock().clone();
    if core.db.get("proxySettings")?["openaiWebSocket"] != true {
        return Err(Error::new(
            426,
            "WS_DISABLED",
            "WebSocket 未启用，请使用 HTTP 请求。",
        ));
    }
    let (mut parts, _) = req.into_parts();
    let headers = &parts.headers;
    let key = header_text(headers, "sec-websocket-key");
    if parts.method != Method::GET
        || parts.version != Version::HTTP_11
        || !header_text(headers, "upgrade").eq_ignore_ascii_case("websocket")
        || !ws_stream::has_token(headers, "connection", "upgrade")
        || headers.get_all("sec-websocket-key").iter().count() != 1
        || key.len() != 24
        || !STANDARD
            .decode(key)
            .is_ok_and(|b| b.len() == 16 && STANDARD.encode(&b) == key)
    {
        return Err(Error::bad("WebSocket 握手无效。"));
    }
    if header_text(headers, "sec-websocket-version") != "13" {
        return Ok((
            StatusCode::UPGRADE_REQUIRED,
            [("sec-websocket-version", "13")],
        )
            .into_response());
    }
    let mut safe = routing::pick(headers, routing::SAFE_OPENAI);
    let turn = safe
        .remove("x-codex-turn-state")
        .and_then(|h| h.to_str().ok().map(str::to_owned));
    let uri = parts.uri.clone();
    let client = WebSocketUpgrade::from_request_parts(&mut parts, &())
        .await
        .map_err(|_| Error::bad("无法完成 WebSocket 握手。"))?;
    let session = Session {
        core: core.clone(),
        uri,
        identity: routing::identity(&safe).to_owned(),
        headers: safe,
        turn,
        previous: None,
        scope: None,
        socket: None,
        history: History::default(),
        fallback: HashMap::new(),
        video: None,
    };
    let stop = service.stop.clone();
    Ok(client
        .max_message_size(MAX_BODY)
        .max_frame_size(MAX_BODY)
        .read_buffer_size(16 * 1024)
        .write_buffer_size(16 * 1024)
        .on_upgrade(move |socket| session.serve(socket, stop, token)))
}

struct RequestFrame {
    body: Value,
    encoded: Option<Bytes>,
    size: usize,
}
enum Incoming {
    Create(RequestFrame),
    Cancel(Bytes),
    Bad(Error),
    Ignore,
    PeerClose,
    Disconnected,
    Close(u16),
}
fn incoming(message: Option<std::result::Result<Message, axum::Error>>) -> Incoming {
    match message {
        Some(Ok(Message::Text(text))) => {
            let size = text.len();
            // 大请求排队时只留下网络帧，不同时展开多份格式复杂的上下文。
            if size > 512 * 1024 {
                #[derive(serde::Deserialize)]
                struct Envelope<'a> {
                    #[serde(rename = "type")]
                    kind: &'a str,
                }
                if let Ok(envelope) = serde_json::from_str::<Envelope<'_>>(&text)
                    && envelope.kind == "response.create"
                {
                    return Incoming::Create(RequestFrame {
                        body: Value::Null,
                        encoded: Some(text.into()),
                        size,
                    });
                }
                return Incoming::Bad(Error::bad("较大的帧必须是有效的推理创建事件。"));
            }
            let Ok(body) = serde_json::from_str::<Value>(&text) else {
                return Incoming::Bad(Error::bad("请发送有效的 JSON 事件。"));
            };
            match s(&body, "type") {
                "response.create" => Incoming::Create(RequestFrame {
                    body,
                    encoded: None,
                    size,
                }),
                "response.cancel" | "response.interrupt" => Incoming::Cancel(text.into()),
                _ => Incoming::Bad(Error::bad("请使用 response.create 创建推理请求。")),
            }
        }
        Some(Ok(Message::Ping(_) | Message::Pong(_))) => Incoming::Ignore,
        Some(Ok(Message::Binary(_))) => Incoming::Close(1003),
        Some(Ok(Message::Close(_))) => Incoming::PeerClose,
        None | Some(Err(_)) => Incoming::Disconnected,
    }
}
async fn send(sink: &mut Sink, bytes: Bytes) -> Result<()> {
    let text = bytes
        .try_into()
        .map_err(|_| Error::upstream("上游返回了无效的文本帧。"))?;
    sink.send(Message::Text(text))
        .await
        .map_err(|_| cancelled())
}
async fn send_error(sink: &mut Sink, e: &Error, wait: Option<u64>) -> Result<()> {
    let mut event = json!({"type":"error","status":e.status,"error":{"code":e.code,"message":crate::redact(&e.message)}});
    if let Some(delay) = wait.filter(|&n| n > 0 && e.status == 429) {
        event["retry_after_ms"] = json!(delay);
    }
    send(sink, serde_json::to_vec(&event)?.into()).await
}
async fn route_identity(core: &Core, url: &Url) -> String {
    let config = core.db.get("networkRouting").ok();
    let bypass = core.db.get("directBypass").ok();
    if Url::parse(&core.base_url).is_ok_and(|base| base.origin() == url.origin())
        && let Ok(state) =
            crate::network::handle(core, "GET", "/api/network/startup-check", json!({})).await
    {
        let r = &state["routing"];
        return routing::digest(&(
            config,
            bypass,
            &r["active"],
            &r["proxyId"],
            &r["proxyRequired"],
            &r["proxyExcluded"],
        ));
    }
    routing::digest(&(config, bypass))
}
struct Session {
    core: Core,
    uri: Uri,
    headers: HeaderMap,
    identity: String,
    turn: Option<String>,
    scope: Option<String>,
    previous: Option<String>,
    socket: Option<Box<Socket>>,
    history: History,
    fallback: HashMap<String, &'static str>,
    video: Option<crate::media::VideoSession>,
}

impl Session {
    async fn serve(
        mut self,
        socket: WebSocket,
        stop: CancellationToken,
        disabled: CancellationToken,
    ) {
        let (mut sink, mut reader) = socket.split();
        let mut queue = VecDeque::<std::result::Result<RequestFrame, Error>>::new();
        let mut bytes = 0;
        let mut closing = 1000u16;
        let mut peer_closed = false;
        'session: loop {
            if queue.is_empty() {
                let msg = tokio::select! {
                    _=stop.cancelled()=>{closing=1001;break;},
                    _=disabled.cancelled()=>{closing=1001;break;},
                    msg=reader.next()=>incoming(msg)
                };
                match msg {
                    Incoming::Create(req) => {
                        bytes += req.size;
                        queue.push_back(Ok(req));
                    }
                    Incoming::Bad(e) => queue.push_back(Err(e)),
                    Incoming::PeerClose | Incoming::Disconnected => {
                        peer_closed = true;
                        break;
                    }
                    Incoming::Close(code) => {
                        closing = code;
                        break;
                    }
                    _ => continue,
                }
            }
            let Some(item) = queue.pop_front() else {
                continue;
            };
            let job = match item {
                Ok(req) => req,
                Err(e) => {
                    if send_error(&mut sink, &e, None).await.is_err() {
                        break;
                    }
                    continue;
                }
            };
            let size = job.size;
            let (tx, rx) = mpsc::channel(1);
            let mut cancelling = None;
            let mut turn = Box::pin(self.turn(job, &mut sink, rx));
            let result = loop {
                let expire = cancelling
                    .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(60));
                tokio::select! {
                    biased;
                    _=stop.cancelled()=>{closing=1001;break 'session;},
                    _=disabled.cancelled()=>{closing=1001;break 'session;},
                    result=&mut turn=>break result,
                    _=tokio::time::sleep_until(expire),if cancelling.is_some()=>break Err((cancelled(),None)),
                    msg=reader.next()=>match incoming(msg){
                        Incoming::Create(req)=>{
                            if queue.len()>=7 || bytes+req.size>MAX_BODY{closing=1009;break 'session;}
                            bytes+=req.size;queue.push_back(Ok(req));
                        }
                        Incoming::Cancel(frame) if cancelling.is_none()=>{
                            let _=tx.try_send(frame);
                            cancelling=Some(tokio::time::Instant::now()+Duration::from_millis(100));
                        }
                        Incoming::Bad(e)=>{if queue.len()>=7{closing=1009;break 'session;}queue.push_back(Err(e));}
                        Incoming::PeerClose | Incoming::Disconnected=>{peer_closed=true;break 'session;}
                        Incoming::Close(code)=>{closing=code;break 'session;}
                        _=>()
                    }
                }
            };
            drop(turn);
            bytes = bytes.saturating_sub(size);
            if let Err((e, wait)) = result {
                if e.status == 499 {
                    self.socket = None;
                }
                if !matches!(
                    timeout(Duration::from_secs(3), send_error(&mut sink, &e, wait)).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
        }
        let reason = match closing {
            1009 => "请求队列已满。",
            1003 => "仅接受文本帧。",
            1001 => "本地代理已关闭。",
            _ => "",
        };
        let _ = timeout(Duration::from_millis(500), async {
            if peer_closed {
                // 收到对端关闭帧时，底层已排好原样应答。不能再写一个 Close；
                // 重新合并读写半部，丢弃尚未交给协议层的业务帧，再将应答刷出。
                if let Ok(mut socket) = sink.reunite(reader) {
                    let _ = socket.flush().await;
                }
                return;
            }
            if sink
                .send(Message::Close(Some(CloseFrame {
                    code: closing,
                    reason: reason.into(),
                })))
                .await
                .is_ok()
            {
                // 服务端主动结束时，在有界时间内等客户端确认，不阻塞代理退出。
                while let Some(Ok(frame)) = reader.next().await {
                    if matches!(frame, Message::Close(_)) {
                        break;
                    }
                }
            }
        })
        .await;
        if let Some(socket) = &mut self.socket {
            socket.close().await;
        }
    }

    fn clear_sticky(&mut self) {
        self.turn = None;
        self.headers.remove("x-codex-routing-hint");
    }
    fn bind_affinity(&mut self, body: &Value, prewarm: bool) -> Result<()> {
        // 只有明确引用本连接已见的响应，才能沿用被简写的字段，不能按共享缓存键拼接历史。
        fn linked_id(value: &str, previous: Option<&str>) -> Result<String> {
            let value = value.trim();
            if value.is_empty() {
                return Ok(previous.unwrap_or_default().to_owned());
            }
            // 超长标识只保留不可提升为请求头的摘要，不能把不同线程都当成缺失。
            let current = if value.len() > 8192 || value.starts_with('\0') {
                format!("\0{}", routing::digest(value))
            } else {
                value.to_owned()
            };
            if previous.is_some_and(|old| !old.is_empty() && old != current) {
                return Err(forward::resend());
            }
            Ok(current)
        }
        let id = s(body, "previous_response_id");
        let meta = &body["client_metadata"];
        let linked = self.history.linked(id);
        let meta_session = linked_id(
            s(meta, "session_id"),
            linked.map(|a| a.meta_session.as_str()),
        )?;
        let meta_thread = linked_id(s(meta, "thread_id"), linked.map(|a| a.meta_thread.as_str()))?;
        let next = id
            .is_empty()
            .then(|| history::next_window(&self.headers, meta))
            .flatten();
        if let Some(window) = &next {
            put_header(&mut self.headers, "x-codex-window-id", window);
        }
        let session = cache::session_ids(&self.headers, &meta_session, &meta_thread);
        let header_window = header_text(&self.headers, "x-codex-window-id");
        let window = if let Some(prior) = linked
            && header_window.is_empty()
            && s(meta, "x-codex-window-id").is_empty()
        {
            prior.window.clone()
        } else {
            cache::window_hash(header_window, meta)
        };
        // 真正的续接优先沿用已成功的握手，预热则允许首个实际请求补齐身份。
        let same_link = linked.filter(|a| {
            !a.prewarm && a.meta_session == meta_session && a.meta_thread == meta_thread
        });
        let identity = [
            header_text(&self.headers, "session-id"),
            header_text(&self.headers, "session_id"),
            header_text(&self.headers, "x-session-id"),
            same_link.map(|a| a.identity.as_str()).unwrap_or_default(),
            &meta_session,
            &meta_thread,
            s(body, "prompt_cache_key"),
            linked.map(|a| a.identity.as_str()).unwrap_or_default(),
        ]
        .into_iter()
        .map(str::trim)
        .find(|v| !v.is_empty() && v.len() <= 8192 && v.bytes().all(|b| (32..=126).contains(&b)))
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if self.identity.is_empty() {
                self.identity = crate::id();
            }
            self.identity.clone()
        });
        let old = &self.history.affinity;
        if next.is_some()
            || !old.identity.is_empty()
                && (old.identity != identity || old.session != session || old.window != window)
        {
            self.clear_sticky();
            self.video = None;
        }
        if id.is_empty() && !prewarm {
            self.video = None;
            if self.scope.is_some() {
                self.turn = None;
            }
        }
        self.history.affinity = Arc::new(Affinity {
            prewarm,
            identity,
            session,
            window,
            meta_session,
            meta_thread,
        });
        Ok(())
    }
    fn switch_scope(&mut self, scope: &str) {
        if self.scope.as_deref().is_some_and(|old| old != scope) {
            self.clear_sticky();
            self.socket = None;
            self.video = None;
        }
        self.scope = Some(scope.to_owned());
    }
    fn headers(&self, a: &mut Attempt) {
        a.headers.remove("x-codex-turn-state");
        if self.headers.get("x-codex-routing-hint").is_none() {
            a.headers.remove("x-codex-routing-hint");
        }
        if a.direction.is_none()
            && let Some(token) = &self.turn
        {
            put_header(&mut a.headers, "x-codex-turn-state", token);
        }
    }
    fn fallback(&mut self, scope: &str, reason: &'static str) {
        if self.fallback.len() >= 128 {
            self.fallback.clear();
        }
        self.fallback.insert(scope.to_owned(), reason);
        self.socket = None;
    }

    async fn connection(
        &mut self,
        plan: &Plan,
        index: usize,
        a: &Attempt,
        scope: &str,
    ) -> (Option<Box<Socket>>, Option<&'static str>) {
        let p = plan.provider(index);
        if !eligible(p, &plan.cfg) {
            self.socket = None;
            return (None, Some("protocol"));
        }
        if let Some(reason) = self.fallback.get(scope) {
            self.socket = None;
            return (None, Some(*reason));
        }
        // 只读现有选路快照。测速更新不打断在途请求，新一轮再核对实际出口。
        let route = route_identity(&self.core, &a.url).await;
        let identity = (&p["id"], scope, &route, a.url.as_str());
        let key = routing::digest(&(
            identity,
            header_text(&a.headers, "session-id"),
            header_text(&a.headers, "session_id"),
            header_text(&a.headers, "x-codex-window-id"),
            &self.history.affinity.session,
            &self.history.affinity.window,
        ));
        let recovery_key = routing::digest(&(identity, &a.body["model"]));
        if self.core.proxy.0.ws_cooldown.active(&recovery_key) {
            self.socket = None;
            return (None, Some("ws_interrupted"));
        }
        if let Some(mut socket) = self.socket.take() {
            if socket.key == key && socket.reusable() {
                // 连接可跨型号复用，中断冷却只属于本次实际发送的型号。
                socket.recovery_key = recovery_key;
                return (Some(socket), None);
            }
            socket.close().await;
        }
        let budget = Duration::from_millis((plan.timeout() / 2).clamp(1, 8000));
        if let Ok(Ok((socket, state))) =
            timeout(budget, Socket::connect(&self.core, a, key, recovery_key)).await
        {
            if state.is_some() {
                self.turn = state;
            }
            (Some(Box::new(socket)), None)
        } else {
            self.fallback(scope, "ws_unavailable");
            (None, Some("ws_unavailable"))
        }
    }

    async fn turn(
        &mut self,
        job: RequestFrame,
        sink: &mut Sink,
        mut cancel: mpsc::Receiver<Bytes>,
    ) -> std::result::Result<(), (Error, Option<u64>)> {
        let start = Instant::now();
        let map = |e: Error| (e, None);
        let mut body = if let Some(bytes) = job.encoded {
            tokio::task::spawn_blocking(move || serde_json::from_slice::<Value>(&bytes))
                .await
                .map_err(|_| map(Error::internal("无法解析请求事件。")))?
                .map_err(|_| map(Error::bad("无效的推理请求。")))?
        } else {
            job.body
        };
        remove(&mut body, "type");
        let linked = !body["previous_response_id"].is_null();
        let prior = history::Bindings::previous(&self.core, &mut body).map_err(map)?;
        let prewarm = body["generate"] == false && !body["previous_response_id"].is_string();
        self.bind_affinity(&body, prewarm).map_err(map)?;
        let size = job.size + self.history.expand_warm(&mut body);
        let id = s(&body, "previous_response_id").to_owned();
        let mut headers = self.headers.clone();
        if !headers.contains_key("session_id") && !headers.contains_key("session-id") {
            put_header(&mut headers, "session_id", &self.history.affinity.identity);
        }
        let session = self.history.affinity.session.clone();
        let cfg = self.core.db.get("proxySettings").map_err(map)?;
        if cfg["openaiWebSocket"] != true {
            return Err((cancelled(), None));
        }
        body["stream"] = json!(true);
        let mut plan =
            Plan::new(&self.core, cfg, Method::POST, &self.uri, headers, &body).map_err(map)?;
        if linked {
            history::check_binding(
                prior.as_ref(),
                &plan,
                body["previous_response_id"].is_null(),
            )
            .map_err(map)?;
        }
        if plan.aggregated && self.scope.is_none() {
            self.clear_sticky();
        }
        if prewarm {
            if let Some(error) = plan.missing.take() {
                return Err(map(error));
            }
            if plan.len() == 0 {
                return Err(map(forward::no_provider()));
            }
            let binding = history::Binding::from_plan(&plan);
            let scope = binding
                .as_ref()
                .map_or_else(|| routing::scope(plan.provider(0)), |b| b.scope.clone());
            self.switch_scope(&scope);
            let mut a = plan.prepare(0, body.clone()).map_err(map)?;
            self.headers(&mut a);
            let (socket, _) = self.connection(&plan, 0, &a, &scope).await;
            self.socket = socket;
            let mut response = ws_stream::shell(if plan.aggregated {
                &plan.model
            } else {
                s(&a.body, "model")
            });
            self.history
                .warm(s(&response, "id"), body, size)
                .map_err(map)?;
            if let Some(binding) = binding {
                binding.remember(&self.core, s(&response, "id"), true);
            }
            let created =
                json!({"type":"response.created","sequence_number":0,"response":response});
            send(sink, created.to_string().into()).await.map_err(map)?;
            response["status"] = json!("completed");
            response["usage"] = json!({"input_tokens":0,"output_tokens":0,"total_tokens":0});
            let completed =
                json!({"type":"response.completed","sequence_number":1,"response":response});
            return send(sink, completed.to_string().into()).await.map_err(map);
        }
        self.core.proxy.0.counter.fetch_add(1, Ordering::Relaxed);
        let mut trace = Trace::new(&self.core, &plan, &body, session, true, start);
        trace.monitor.window = self.history.affinity.window.clone();
        let deadline = Deadline::new(start, plan.timeout());
        let result = timeout(
            deadline.left(),
            self.infer(
                &mut plan,
                &mut trace,
                body,
                size,
                &id,
                deadline,
                sink,
                &mut cancel,
            ),
        )
        .await
        .unwrap_or_else(|_| Err(timeout_error()));
        match result {
            Ok(()) => {
                trace.finish(200);
                Ok(())
            }
            Err(e) => {
                if e.code == "TRUNCATED" {
                    trace.truncated();
                } else {
                    trace.fail(&e);
                }
                Err((e, trace.log["retryAfterMs"].as_u64()))
            }
        }
    }
    fn interrupt(&self, trace: &mut Trace, key: &str) {
        trace.log["streamInterrupted"] = json!(true);
        trace.block();
        self.core
            .proxy
            .0
            .ws_cooldown
            .pause(key.to_owned(), 300, 256);
    }
    fn restore_history(
        &mut self,
        id: &str,
        a: &mut Attempt,
        expanded: &mut bool,
        trace: &mut Trace,
        code: u16,
    ) -> Result<()> {
        if *expanded || id.is_empty() || a.direction.is_some() {
            return Err(forward::resend());
        }
        let prior = self.history.prior(id).ok_or_else(forward::resend)?;
        history::expand(&mut a.body, &prior.items);
        *expanded = true;
        self.clear_sticky();
        self.socket = None;
        trace.retry("continuation", code);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn infer(
        &mut self,
        plan: &mut Plan,
        trace: &mut Trace,
        mut body: Value,
        size: usize,
        id: &str,
        deadline: Deadline,
        sink: &mut Sink,
        cancel: &mut mpsc::Receiver<Bytes>,
    ) -> Result<()> {
        if let Some(error) = plan.missing.take() {
            return Err(error);
        }
        if plan.len() == 0 {
            return Err(forward::no_provider());
        }
        'provider: for index in 0..plan.len() {
            let p = plan.provider(index);
            let binding = history::Binding::from_plan(plan);
            let scope = binding
                .as_ref()
                .map_or_else(|| routing::scope(p), |b| b.scope.clone());
            // 来自另一传输的已核验续接不应被本 WS 上一轮恰好选中的分组覆盖。
            let previous = if plan.aggregated {
                None
            } else {
                self.previous.as_deref()
            };
            let stale = self.history.stale(id, &scope, previous, index > 0)?;
            if stale && plan.aggregated {
                return Err(forward::resend());
            }
            self.switch_scope(&scope);
            let mut request = if index + 1 == plan.len() {
                body.take()
            } else {
                body.clone()
            };
            let to_claude = p["protocol"] == CLAUDE;
            let mut expanded = false;
            if stale || to_claude && !id.is_empty() {
                let prior = self.history.prior(id).ok_or_else(forward::resend)?;
                if stale {
                    history::expand(&mut request, &history::portable(&prior.items)?);
                } else {
                    history::expand(&mut request, &prior.items);
                }
                expanded = true;
            }
            let mut original = if to_claude && size <= 32 * 1024 * 1024 {
                request["input"].clone()
            } else {
                Value::Null
            };
            let mut a = plan.prepare(index, request)?;
            trace.select(plan, index, &a);
            let mut video = forward::prepare_video(
                &self.core,
                plan,
                index,
                &mut a,
                if stale { None } else { self.video.as_ref() },
                deadline,
            )
            .await?;
            let mut budget = Budget::new(plan, index);
            let mut round = 0usize;
            let mut tool_history: Option<Capture> = None;
            'attempt: loop {
                if cancel.try_recv().is_ok() {
                    return Err(cancelled());
                }
                trace.model(plan, &a);
                self.headers(&mut a);
                let (socket, fallback) = self.connection(plan, index, &a, &scope).await;
                if let Some(reason) = fallback {
                    trace.log["fallbackReason"] = json!(reason);
                } else {
                    remove(&mut trace.log, "fallbackReason");
                }
                if cancel.try_recv().is_ok() {
                    return Err(cancelled());
                }
                let mut source = if let Some(mut socket) = socket {
                    let patch = if round == 0 {
                        transport::prepare_cache(trace, plan, index, &mut a, stale, video.is_none())
                    } else {
                        cache::Patch::default()
                    };
                    let stream = remove(&mut a.body, "stream");
                    a.body["type"] = json!("response.create");
                    let data = transport::encode(&mut a.body, size > 512 * 1024).await?;
                    remove(&mut a.body, "type");
                    if let Some(value) = stream {
                        a.body["stream"] = value;
                    }
                    patch.restore(&mut a.body);
                    if cancel.try_recv().is_ok() {
                        return Err(cancelled());
                    }
                    trace.attempt("websocket");
                    if let Err(e) = deadline.run(socket.send(data)).await {
                        if e.code == "WS_UPSTREAM_INTERRUPTED" {
                            self.interrupt(trace, &socket.recovery_key);
                        }
                        return Err(e);
                    }
                    Source::Native(socket)
                } else {
                    if !expanded
                        && !to_claude
                        && a.body["store"] == false
                        && let Some(prior) = self.history.prior(id)
                    {
                        history::expand(&mut a.body, &prior.items);
                        expanded = true;
                    }
                    remove(&mut a.body, "generate");
                    a.body["stream"] = json!(true);
                    put_header(&mut a.headers, "accept", "text/event-stream");
                    let mut post = Post {
                        plan,
                        index,
                        budget: &mut budget,
                        deadline,
                        large: size > 512 * 1024,
                        switched: stale,
                        allow_cache: video.is_none(),
                        follow_up: round > 0,
                    };
                    let result = tokio::select! {
                        biased;
                        _=cancel.recv()=>return Err(cancelled()),
                        reply=post.open(&mut a,trace)=>reply?
                    };
                    let (wire, evidence) = match result {
                        Open::Repeat => continue 'attempt,
                        Open::Backup => continue 'provider,
                        Open::Reply(wire, evidence) => (wire, evidence),
                    };
                    let token = header_text(&wire.headers, "x-codex-turn-state");
                    if !token.is_empty() && token.len() <= 8192 {
                        self.turn = Some(token.to_owned());
                    }
                    if !wire.ok() {
                        if round == 0
                            && !id.is_empty()
                            && evidence.block.is_none()
                            && missing_continuation(wire.status, &evidence.event)
                        {
                            self.restore_history(id, &mut a, &mut expanded, trace, wire.status)?;
                            continue 'attempt;
                        }
                        return Err(forward::upstream_failure(
                            plan,
                            wire.status,
                            &evidence.event,
                        ));
                    }
                    let events =
                        HttpEvents::new(*wire, evidence.block, a.direction, &plan.model, trace)
                            .await
                            .inspect_err(|_e| {
                                trace.block();
                            })?;
                    Source::Http(Box::new(events))
                };
                let mut capture = tool_history.take().unwrap_or_else(|| {
                    Capture::new(
                        if to_claude {
                            &original
                        } else {
                            &a.body["input"]
                        },
                        self.history.prior(id),
                        (id.is_empty() || self.history.prior(id).is_some())
                            && (!to_claude || !original.is_null()),
                        expanded,
                    )
                });
                let mut received = false;
                let mut delivered = false;
                let mut cancelling = false;
                let mut buffered = Vec::<Packet>::new();
                let mut buffered_bytes = 0usize;
                let mut items = Vec::new();
                loop {
                    let event = tokio::select! {
                        biased;
                        frame=cancel.recv(),if !cancelling=>{
                            cancelling=true;
                            let frame=frame.ok_or_else(cancelled)?;
                            if source.cancel(frame).await.is_err(){return Err(cancelled());}
                            continue;
                        }
                        next=source.next(trace,received,deadline)=>next
                    };
                    let mut packet = match event {
                        Ok(packet) => packet,
                        Err(_) if cancelling => return Err(cancelled()),
                        Err(e)
                            if e.code == "WS_NO_ACCOUNT"
                                && !received
                                && !delivered
                                && round == 0 =>
                        {
                            self.fallback(&scope, "ws_no_account");
                            self.clear_sticky();
                            trace.retry("ws", 503);
                            continue 'attempt;
                        }
                        Err(e) => {
                            trace.interrupted_output();
                            if e.code == "WS_UPSTREAM_INTERRUPTED"
                                && let Source::Native(socket) = &source
                            {
                                self.interrupt(trace, &socket.recovery_key);
                            }
                            trace.block();
                            return Err(e);
                        }
                    };
                    if retry::failure(&packet.event) {
                        let mut changed = false;
                        // 只处理错误字段，不遍历或改写响应中的模型输出和用量。
                        for ptr in [
                            "/error",
                            "/response/error",
                            "/message",
                            "/headers",
                            "/response/headers",
                        ] {
                            if let Some(value) = packet.event.pointer_mut(ptr) {
                                changed |= metrics::safe_error_value(&plan.all, value);
                            }
                        }
                        if changed {
                            packet.raw = None;
                        }
                    }
                    let v = &packet.event;
                    let end = terminal(v);
                    let failed = retry::failure(v);
                    if !v.is_object() || v.as_object().is_some_and(|o| o.is_empty()) {
                        trace.metrics.unknown = true;
                    }
                    trace.metrics.generation |= retry::generated(v);
                    if failed {
                        let code = retry::status(v);
                        if cancelling && !trace.metrics.generation {
                            return Err(cancelled());
                        }
                        if trace.metrics.generation || trace.metrics.unknown || retry::has_result(v)
                        {
                            trace.block();
                            if retry::has_result(v) && !trace.metrics.unknown {
                                trace.log["retryBlocked"] = json!("result");
                            }
                        } else if let Source::Http(http) = &source
                            && let Some(reason) = http.retry_block
                        {
                            trace.log["retryBlocked"] = json!(reason);
                        } else if retry::gateway_blocked(
                            v,
                            code,
                            received
                                || delivered
                                || round != 0
                                || matches!(&source, Source::Http(http) if http.ambiguous_gateway()),
                        ) {
                            // 已提交的创建帧和回退 POST 同等处理。送达不明时交付本次错误，不能再选路或重提。
                            trace.block();
                        } else if !received && !delivered && round == 0 {
                            if v["type"] == "error"
                                && trace.monitor.reject(&trace.core, &mut trace.log, v, true)
                            {
                                trace.retry("cache", code);
                                continue 'attempt;
                            }
                            if !id.is_empty() && missing_continuation(code, v) {
                                self.restore_history(id, &mut a, &mut expanded, trace, code)?;
                                continue 'attempt;
                            }
                            if code > 0 {
                                let wait =
                                    retry::event_after(v).max(trace.metrics.retry_at.map(|t| {
                                        t.saturating_duration_since(Instant::now()).as_millis()
                                            as u64
                                    }));
                                trace.metrics.wait(wait);
                                match budget.decide(plan, &mut a, trace, code, wait).await? {
                                    Next::Repeat => continue 'attempt,
                                    Next::Backup => continue 'provider,
                                    Next::Deliver => (),
                                }
                            }
                        }
                    }
                    // 首次明确拒绝、切换供应商或恢复历史都已在上面处理。此后只有视频回调还要改写请求体。
                    if !received && round == 0 {
                        capture.accept_input(|| {
                            if to_claude {
                                original.take()
                            } else if video.is_some() {
                                a.body["input"].clone()
                            } else {
                                a.body.get_mut("input").map(Value::take).unwrap_or_default()
                            }
                        });
                    }
                    received = true;
                    if let Some(video) = video.as_mut() {
                        let payload = packet.bytes()?;
                        buffered_bytes = buffered_bytes.saturating_add(payload.len());
                        if buffered_bytes > MAX_BODY {
                            return Err(Error::upstream("视频工具事件累计超过本地缓冲上限。"));
                        }
                        packet.raw = Some(payload);
                        if packet.event["type"] == "response.output_item.done"
                            && packet.event["item"].is_object()
                        {
                            items.push(packet.event["item"].clone());
                        }
                        if packet.event["type"] == "response.completed"
                            && !cancelling
                            && deadline
                                .run(video.advance(
                                    &self.core,
                                    &mut a.body,
                                    &packet.event["response"],
                                    &items,
                                ))
                                .await?
                        {
                            round += 1;
                            if round >= crate::media::MAX_VIDEO_TOOL_ROUNDS {
                                return Err(Error::upstream("客户端视频工具超过最大轮数。"));
                            }
                            trace.metrics.generation = true;
                            capture.append_tools(&packet.event["response"], &items, &a.body);
                            tool_history = Some(capture);
                            if let Source::Native(socket) = source {
                                self.socket = Some(socket);
                            }
                            continue 'attempt;
                        }
                        buffered.push(packet);
                        if !end {
                            continue;
                        }
                    } else {
                        buffered.push(packet);
                    }
                    for mut packet in buffered.drain(..) {
                        let mut payload = packet.bytes()?;
                        // 只改下游交付副本。原事件仍供计量、视频回调及历史捕获使用。
                        if (packet.event["response"]["model"].is_string()
                            || packet.event["model"].is_string())
                            && let Some(mut model) = response_model::ModelRewrite::new(plan, false)
                        {
                            payload = model.push(payload);
                        }
                        // 已固定交付字节。统计读完原始事件后，历史可以接收其中的输出而不再克隆。
                        let v = &mut packet.event;
                        trace.observe(v);
                        if packet.synthetic {
                            trace.metrics.response_id = None;
                        }
                        capture.observe(v);
                        self.history.remember(s(&v["response"], "id"), Some(&scope));
                        if let Some(binding) = &binding {
                            binding.remember(&self.core, s(&v["response"], "id"), packet.synthetic);
                        }
                        self.previous = Some(scope.clone());
                        delivered = true;
                        deadline.run(send(sink, payload)).await?;
                        if matches!(s(v, "type"), "response.completed" | "response.incomplete") {
                            self.history.last =
                                std::mem::take(&mut capture).finish(v, &mut self.history.last);
                        }
                    }
                    if end {
                        if !failed && !cancelling {
                            if trace.metrics.terminal == Some("completed") {
                                self.video = video;
                            }
                            if let Source::Native(socket) = source {
                                self.socket = Some(socket);
                            }
                        }
                        return Ok(());
                    }
                }
            }
        }
        Err(forward::no_provider())
    }
}
