//! 所有数据放在隔离临时目录中，回环上游只使用虚构凭据，禁止外部模型请求。
use super::*;
use axum::{
    body::Body,
    extract::{ConnectInfo, WebSocketUpgrade, ws::Message},
    http::Uri,
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, stream};
use std::{
    collections::VecDeque,
    net::{Ipv4Addr, SocketAddr},
};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message as ClientMessage, client::IntoClientRequest},
};

const MODEL: &str = "gpt-6.3-astra";
const TOKEN: &str = "mock-secret-123456";
const ROUTE: &str = "/v1/responses";

#[path = "aggregate_tests.rs"]
mod aggregation_loopback;
mod cache_prefix;
mod failure_stage;
mod gateway_replay;
mod keep_alive;
mod redaction;
mod stream_evidence;
mod ws_gateway;

struct Sandbox {
    core: Core,
    _dir: tempfile::TempDir,
}
impl Sandbox {
    fn new() -> Self {
        let exe = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let mut core = Core::isolated(dir.path()).unwrap();
        core.client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        core.base_url = "http://127.0.0.1:1".to_owned();
        Self { core, _dir: dir }
    }
    fn provider(
        &self,
        app: &str,
        protocol: &str,
        url: &str,
        token: &str,
        patch: Value,
        current: bool,
    ) -> Value {
        let mut provider = json!({"appType":app,"protocol":protocol,"baseUrl":url,"apiKey":token,"name":"模拟分组","model":MODEL});
        if let Value::Object(patch) = patch {
            provider.as_object_mut().unwrap().extend(patch);
        }
        let p = self.core.db.create_provider(&provider).unwrap();
        if current {
            self.core.db.set_current(app, s(&p, "id")).unwrap()
        } else {
            p
        }
    }
    fn main(&self, url: &str) -> Value {
        self.provider("codex", OPENAI, url, TOKEN, json!({}), true)
    }
    fn cfg(&self, patch: Value) {
        let mut cfg = self.core.db.get("proxySettings").unwrap();
        cfg.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        self.core.db.set("proxySettings", &cfg).unwrap();
    }
    async fn start(&self, ws: bool) -> String {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        self.cfg(json!({"port":port,"openaiWebSocket":ws,"requestTimeoutMs":5000}));
        listen(&self.core, listener, port);
        s(&status(&self.core).unwrap(), "baseUrl").to_owned()
    }
    fn post(&self, root: &str, body: Value) -> reqwest::RequestBuilder {
        self.core
            .client
            .post(format!("{root}{ROUTE}"))
            .json(&body)
            .timeout(Duration::from_secs(6))
    }
    fn logs(&self) -> Value {
        self.core.db.logs(None, 100).unwrap()["items"].clone()
    }
    async fn wait_logs(&self, n: usize) -> Value {
        timeout(Duration::from_secs(3), async {
            loop {
                let logs = self.logs();
                if list(&logs).len() >= n {
                    return logs;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("等待请求日志超时")
    }
    fn plan(&self, path: &str, body: &Value, headers: HeaderMap) -> routing::Plan {
        routing::Plan::new(
            &self.core,
            self.core.db.get("proxySettings").unwrap(),
            if path.ends_with("/models") {
                Method::GET
            } else {
                Method::POST
            },
            &path.parse::<Uri>().unwrap(),
            headers,
            body,
        )
        .unwrap()
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        self.core.shutdown.cancel();
    }
}

struct Seen {
    peer: SocketAddr,
    path: String,
    headers: HeaderMap,
    body: Value,
}
struct Reply {
    code: u16,
    kind: &'static str,
    body: Body,
    headers: HeaderMap,
}
impl Reply {
    fn raw(code: u16, kind: &'static str, body: impl Into<Body>) -> Self {
        Self {
            code,
            kind,
            body: body.into(),
            headers: HeaderMap::new(),
        }
    }
    fn json(code: u16, body: Value) -> Self {
        Self::raw(code, "application/json", body.to_string())
    }
    fn success(id: &str) -> Self {
        Self::json(200, completed(id))
    }
    fn sse(text: impl Into<Body>) -> Self {
        Self::raw(200, "text/event-stream", text)
    }
    fn header(mut self, name: &'static str, val: &str) -> Self {
        put_header(&mut self.headers, name, val);
        self
    }
}
fn completed(id: &str) -> Value {
    json!({"id":id,"model":MODEL,"status":"completed","service_tier":"priority","output":[{"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"模拟回复"}]}],
        "usage":{"input_tokens":2048,"input_tokens_details":{"cached_tokens":1536,"cache_write_tokens":256},"output_tokens":8,"total_tokens":2056}})
}
fn event(v: Value) -> String {
    format!("data: {v}\n\n")
}
fn complete_event(id: &str) -> Value {
    json!({"type":"response.completed","response":completed(id)})
}
#[derive(Clone, Default)]
struct Mock {
    seen: Arc<Mutex<Vec<Seen>>>,
    replies: Arc<Mutex<VecDeque<Reply>>>,
    upgrades: Arc<Mutex<Vec<HeaderMap>>>,
    frames: Arc<Mutex<Vec<Value>>>,
    pattern: Arc<Mutex<VecDeque<WsReply>>>,
}
impl Mock {
    fn push(&self, reply: Reply) {
        self.replies.lock().push_back(reply);
    }
    fn ws(&self, reply: WsReply) {
        self.pattern.lock().push_back(reply);
    }
    async fn start(&self) -> String {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(mock_request)
            .with_state(self.clone());
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        url
    }
}
enum WsReply {
    Events(Vec<Value>),
    Disconnect,
    NoAccount,
    WaitCancel,
    Silent,
}
async fn mock_request(
    State(mock): State<Mock>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> Response {
    if req.headers().contains_key("upgrade") {
        mock.upgrades.lock().push(req.headers().clone());
        if mock.pattern.lock().is_empty() {
            return StatusCode::UPGRADE_REQUIRED.into_response();
        }
        let (mut parts, _) = req.into_parts();
        use axum::extract::FromRequestParts;
        let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &())
            .await
            .unwrap();
        let mut response=upgrade.on_upgrade(|mut socket|async move{
            while let Some(Ok(Message::Text(t)))=socket.next().await{
                let v:Value=serde_json::from_str(&t).unwrap();
                mock.frames.lock().push(v);
                let row=mock.pattern.lock().pop_front();
                match row{
                    Some(WsReply::Events(events))=>for ev in events{
                        if socket.send(Message::Text(ev.to_string().into())).await.is_err(){return;}
                    }
                    Some(WsReply::Disconnect)|None=>return,
                    Some(WsReply::NoAccount)=>{
                        let _=socket.send(Message::Close(Some(axum::extract::ws::CloseFrame{code:1013,reason:"no available account".into()}))).await;
                        return;
                    }
                    Some(WsReply::WaitCancel)=>{
                        let _=socket.send(Message::Text(json!({"type":"response.created","response":{"id":"waiting"}}).to_string().into())).await;
                        if let Some(Ok(Message::Text(cancel)))=socket.next().await{
                            mock.frames.lock().push(serde_json::from_str(&cancel).unwrap());
                            let _=socket.send(Message::Text(json!({"type":"response.cancelled","response":{"id":"waiting"}}).to_string().into())).await;
                        }
                    }
                    Some(WsReply::Silent)=>sleep(Duration::from_secs(10)).await,
                }
            }
        });
        put_header(response.headers_mut(), "x-codex-turn-state", "turn-via-101");
        return response;
    }
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_BODY).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or_default();
    mock.seen.lock().push(Seen {
        peer,
        path: parts.uri.to_string(),
        headers: parts.headers,
        body,
    });
    let Some(reply) = mock.replies.lock().pop_front() else {
        return StatusCode::IM_A_TEAPOT.into_response();
    };
    let mut response = Response::new(reply.body);
    *response.status_mut() = StatusCode::from_u16(reply.code).unwrap();
    *response.headers_mut() = reply.headers;
    put_header(response.headers_mut(), "content-type", reply.kind);
    response
}

type Client = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
async fn ws_client(root: &str, path: &str) -> Client {
    let mut request = format!("{}{path}", root.replacen("http:", "ws:", 1))
        .into_client_request()
        .unwrap();
    for (name, val) in [
        ("session_id", "session-test"),
        ("thread_id", "thread-test"),
        ("x-codex-window-id", "session-test:0"),
        ("x-codex-routing-hint", "first-group"),
        ("authorization", "Bearer unwanted"),
        ("cookie", "mock-cookie"),
        ("x-codex-turn-metadata", "private"),
    ] {
        put_header(request.headers_mut(), name, val);
    }
    tokio_tungstenite::connect_async(request).await.unwrap().0
}
async fn ws_write(client: &mut Client, v: Value) {
    client
        .send(ClientMessage::Text(v.to_string().into()))
        .await
        .unwrap();
}
async fn ws_read(client: &mut Client) -> Value {
    let msg = timeout(Duration::from_secs(5), client.next())
        .await
        .expect("等待本机事件超时")
        .unwrap()
        .unwrap();
    serde_json::from_str(msg.to_text().unwrap()).unwrap()
}
async fn ws_turn(client: &mut Client, mut body: Value) -> Vec<Value> {
    body["type"] = json!("response.create");
    ws_write(client, body).await;
    let mut out = Vec::new();
    loop {
        let ev = ws_read(client).await;
        let done = ws::terminal(&ev);
        out.push(ev);
        if done {
            break out;
        }
        assert!(out.len() < 128);
    }
}

#[tokio::test]
async fn lifecycle_settings_bind_guard_and_origin() {
    let test = Sandbox::new();
    let core = &test.core;
    let root = test.start(false).await;
    assert_eq!(start(core).await.unwrap()["baseUrl"], root);
    let cfg = core.db.get("proxySettings").unwrap();
    let mut change = cfg.clone();
    change["host"] = json!("0.0.0.0");
    assert!(update(core, change).await.is_err());
    let mut invalid = cfg.clone();
    invalid["autoRetryCount"] = json!(6);
    assert!(update(core, invalid).await.is_err());
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut next = cfg.clone();
    next["port"] = json!(other.local_addr().unwrap().port());
    let collision = update(core, next.clone()).await.unwrap_err();
    assert_eq!(collision.code, "PROXY_REBIND_FAILED");
    assert!(collision.message.contains(&format!(":{}", next["port"])));
    assert!(collision.message.contains(&format!(":{}", cfg["port"])));
    assert!(collision.message.contains("仍在"));
    assert!(status(core).unwrap()["lastError"].is_null());
    assert_eq!(status(core).unwrap()["baseUrl"], root);
    assert_eq!(core.db.get("proxySettings").unwrap(), cfg);
    for (key, value) in [
        ("host", "exterior.example"),
        ("origin", "https://exterior.example"),
        ("sec-fetch-site", "cross-site"),
        ("origin", "null"),
    ] {
        let res = core
            .client
            .get(format!("{root}/v1/models"))
            .header(key, value)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 403);
    }
    let response = core
        .client
        .get(format!("{root}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.json::<Value>().await.unwrap()["data"], json!([]));
    assert_eq!(
        core.client
            .post(format!("{root}/api/proxy/stop"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        test.post(&root, json!({})).send().await.unwrap().status(),
        503
    );
    let mut takeover = core.db.get("proxyTakeover").unwrap();
    takeover["codex"] = json!(true);
    core.db.set("proxyTakeover", &takeover).unwrap();
    drop(other);
    assert_eq!(update(core, next.clone()).await.unwrap_err().status, 409);
    takeover["codex"] = json!(false);
    core.db.set("proxyTakeover", &takeover).unwrap();
    let changed = update(core, next).await.unwrap();
    assert_ne!(changed["baseUrl"], root);
    assert!(
        core.client
            .get(format!("{root}/v1/models"))
            .send()
            .await
            .is_err()
    );
    assert_eq!(stop(core).await.unwrap()["running"], false);
    assert_eq!(
        handle(core, "POST", "/api/proxy/start", json!({}))
            .await
            .unwrap()["running"],
        true
    );
    assert_eq!(stop(core).await.unwrap()["baseUrl"], Value::Null);
    assert_eq!(stop(core).await.unwrap()["running"], false);
}

#[test]
fn url_guards_and_request_settings() {
    let cfg = json!({"port":15722});
    for base in [
        "http://localhost:15722",
        "http://127.3.4.5:15722",
        "http://[::ffff:127.0.0.1]:15722",
        "http://[::]:15722",
        "http://0.0.0.0:15722",
        "http://127.0.0.1:15720",
        "file:///a",
        "http://a:b@x",
        "http://x/?token=abc",
        "http://x/#bad",
        "http://x\\bad",
    ] {
        assert!(
            routing::endpoint(&json!({"baseUrl":base}), ROUTE, None, &cfg).is_err(),
            "{base}"
        );
    }
    let p = json!({"baseUrl":"https://example.invalid/a/v1","protocol":OPENAI});
    for path in [
        "/v1/../outside",
        "/v1/%2e%2e/b",
        "/v1/%252e%252e%252fadmin",
        "//host/v1/responses",
        "/v1beta/a\\b",
    ] {
        assert!(routing::endpoint(&p, path, None, &cfg).is_err(), "{path}");
    }
    assert_eq!(
        routing::endpoint(
            &p,
            ROUTE,
            Some("key=bad&%61pi_key=bad&alt=sse&foo=10%2B2"),
            &cfg
        )
        .unwrap()
        .as_str(),
        "https://example.invalid/a/v1/responses?alt=sse&foo=10%2B2"
    );
    let required = json!({"host":"127.0.0.1","port":15722,"logRequests":true,"failoverEnabled":true,"requestTimeoutMs":300000});
    let cfg = settings(required).unwrap();
    assert_eq!(cfg["autoRetryCount"], 2);
    assert_eq!(cfg["videoBridgeMode"], "client");
    for roots in [
        json!(["relative"]),
        json!(["\\\\remote\\share"]),
        json!(["C:\\"]),
        json!(["C:\\temp\\.."]),
        json!([null]),
    ] {
        let mut next = cfg.clone();
        next["mediaAllowedRoots"] = roots;
        assert!(settings(next).is_err());
    }
}

#[test]
fn group_selection_virtual_tiers_catalog_and_dedicated_isolation() {
    let t = Sandbox::new();
    let normal = t.main("http://127.0.0.1:11111");
    let dedicated = t.provider(
        "codex",
        OPENAI,
        "http://127.0.0.1:11112",
        "mock-ultra",
        json!({"phuketGroupId":153,"inFailoverQueue":true,"availableModels":[MODEL,"gpt-6.4-sol"]}),
        false,
    );
    let astra = t.provider(
        "codex",
        OPENAI,
        "http://127.0.0.1:11113",
        "mock-astra",
        json!({"phuketGroupId":155,"inFailoverQueue":true}),
        false,
    );
    let mut takeover = t.core.db.get("proxyTakeover").unwrap();
    takeover["codex"] = json!(true);
    let mut fast = t.core.db.get("fastMode").unwrap();
    fast["routeAstraToOnlyAstra"] = json!(true);
    fast["strategy"] = json!("hybrid");
    fast["fastModelMap"] = json!({MODEL:"gpt-6.3-astra-fast"});
    t.core
        .db
        .set_many(&[("proxyTakeover", &takeover), ("fastMode", &fast)])
        .unwrap();
    let route = |m: &str| t.plan(ROUTE, &json!({"model":m}), HeaderMap::new());
    let plan = route("gpt-6.3-astra--ultrafast");
    assert_eq!(plan.len(), 1);
    assert_eq!(plan.provider(0)["id"], dedicated["id"]);
    let attempt = plan
        .prepare(0, json!({"model":"gpt-6.3-astra--ultrafast"}))
        .unwrap();
    assert_eq!(attempt.body["service_tier"], "ultrafast");
    assert_eq!(attempt.body["model"], MODEL);
    let plan = route("gpt-6.3-astra--fast");
    assert_eq!(plan.len(), 2);
    assert_eq!(plan.provider(0)["id"], astra["id"]);
    assert_eq!(plan.provider(1)["id"], normal["id"]);
    assert_eq!(plan.prepare(0, json!({})).unwrap().body["model"], MODEL);
    let plan = route(MODEL);
    let attempt = plan.prepare(0, json!({"model":MODEL})).unwrap();
    assert_eq!(attempt.body["model"], "gpt-6.3-astra-fast");
    assert_eq!(attempt.hybrid.as_deref(), Some(MODEL));
    let plain = route("gpt-6.2-sol");
    assert_eq!(plain.len(), 1);
    assert_eq!(plain.provider(0)["id"], normal["id"]);
    let discovery = t.plan("/v1/models", &json!({}), HeaderMap::new());
    let models = discovery.models(json!({"data":[{"id":MODEL,"owned_by":"mock"}]}));
    assert_eq!(models["data"][0]["owned_by"], "mock");
    assert_eq!(
        list(&models["data"])
            .iter()
            .filter(|m| m["id"] == MODEL)
            .count(),
        1
    );
    for id in [
        "gpt-6.3-astra--fast",
        "gpt-6.3-astra--ultrafast",
        "gpt-6.4-sol--ultrafast",
    ] {
        assert!(list(&models["data"]).iter().any(|m| m["id"] == id));
    }
    assert!(!speed::astra("gpt-astral"));
    assert!(!speed::only_astra(
        &json!({"id":"155","name":"notonly-astra-v2"})
    ));
    assert!(speed::only_astra(&json!({"name":"仅 Astra"})));
    assert!(!speed::ultra(&json!({"id":"154"})));
    let invalid = routing::Plan::new(
        &t.core,
        t.core.db.get("proxySettings").unwrap(),
        Method::POST,
        &ROUTE.parse().unwrap(),
        HeaderMap::new(),
        &json!({"model":"gpt-6--fast--ultrafast"}),
    );
    assert!(invalid.is_err());
}
#[test]
fn explicit_mapping_beats_wildcard_and_claude_aliases_are_native() {
    let t = Sandbox::new();
    let codex = t.main("http://127.0.0.1:11111");
    let claude=t.provider("claude",CLAUDE,"http://127.0.0.1:11112","mock-claude",
        json!({"model":"sonnet","claudeModelMap":{"opus":"custom-opus","defaultModel":"custom-default"}}),true);
    t.core.db.set("modelRoutes",&json!([
        {"enabled":true,"sourceClient":"codex","sourceModel":"*","targetProviderId":codex["id"],"targetModel":"fallback"},
        {"enabled":true,"sourceClient":"codex","sourceModel":"route","targetProviderId":claude["id"],"targetModel":"mapped-claude"},
        {"enabled":true,"sourceClient":"claude","sourceModel":"gpt","targetProviderId":codex["id"],"targetModel":MODEL}
    ])).unwrap();
    let mut headers = HeaderMap::new();
    put_header(&mut headers, "session_id", "session-x");
    let body = json!({"model":"route","input":"模拟","stream":true});
    let to_claude = t
        .plan("/v1/responses?beta=test", &body, headers)
        .prepare(0, body)
        .unwrap();
    assert_eq!(
        to_claude.direction,
        Some(crate::protocol::Direction::OpenAiToClaude)
    );
    assert_eq!(to_claude.body["model"], "mapped-claude");
    assert_eq!(to_claude.headers["x-claude-code-session-id"], "session-x");
    assert_eq!(to_claude.headers["x-api-key"], "mock-claude");
    assert!(!to_claude.headers.contains_key("authorization"));
    assert_eq!(
        to_claude.url.as_str(),
        "http://127.0.0.1:11112/v1/messages?beta=test"
    );
    let body = json!({"model":"gpt","metadata":{"user_id":"user_x_session_12345678"},"messages":[{"role":"user","content":"模拟"}]});
    let to_gpt = t
        .plan("/claude-desktop/v1/messages", &body, HeaderMap::new())
        .prepare(0, body.clone())
        .unwrap();
    assert_eq!(
        to_gpt.direction,
        Some(crate::protocol::Direction::ClaudeToOpenAi)
    );
    assert_eq!(to_gpt.body["model"], MODEL);
    assert_eq!(to_gpt.body["service_tier"], "priority");
    assert_eq!(to_gpt.headers["session_id"], "12345678");
    assert_eq!(to_gpt.url.path(), ROUTE);
    assert!(
        t.plan("/v1/messages/count_tokens", &body, HeaderMap::new())
            .prepare(0, body)
            .unwrap()
            .count_tokens
    );
    let body = json!({"model":"claude-opus-6"});
    let alias = t
        .plan("/v1/messages", &body, HeaderMap::new())
        .prepare(0, body)
        .unwrap();
    assert_eq!(alias.body["model"], "custom-opus");
    assert_eq!(alias.headers["anthropic-version"], "2023-06-01");
}
#[test]
fn gemini_and_harness_native_model_and_headers() {
    let t = Sandbox::new();
    let url = "http://127.0.0.1:11111/v1beta";
    t.provider("gemini", GOOGLE, url, "mock-gemini", json!({}), true);
    t.provider(
        "antigravity",
        GOOGLE,
        "http://127.0.0.1:11112",
        "mock-agy",
        json!({}),
        true,
    );
    let dsh = t.provider(
        DSH,
        GOOGLE,
        "http://127.0.0.1:11113",
        "mock-dsh",
        json!({"model":"gemini-3"}),
        true,
    );
    let path = "/gemini/v1beta/models/gemini-3:streamGenerateContent?key=unwanted&alt=sse";
    let mut headers = HeaderMap::new();
    put_header(&mut headers, "session_id", "unwanted");
    let plan = t.plan(path, &json!({}), headers);
    assert_eq!(plan.model, "gemini-3");
    let a = plan.prepare(0, json!({"contents":[]})).unwrap();
    assert_eq!(
        a.url.as_str(),
        "http://127.0.0.1:11111/v1beta/models/gemini-3:streamGenerateContent?alt=sse"
    );
    assert_eq!(a.headers["x-goog-api-key"], "mock-gemini");
    assert_eq!(a.headers["authorization"], "Bearer mock-gemini");
    assert!(!a.headers.contains_key("session_id"));
    let agy = t.plan(
        "/antigravity/v1beta/models/gemini-3:generateContent",
        &json!({}),
        HeaderMap::new(),
    );
    assert_eq!(agy.provider(0)["apiKey"], "mock-agy");
    let dsh_models = t.plan("/deepseek-harness/v1/models", &json!({}), HeaderMap::new());
    assert_eq!(
        dsh_models.prepare(0, json!({})).unwrap().url.path(),
        "/v1beta/models"
    );
    let models = dsh_models.models(json!({"models":[{"name":"models/gemini-other"}]}));
    assert_eq!(models["data"][0]["id"], "gemini-other");
    t.core.db.set("modelRoutes",&json!([{"enabled":true,"sourceClient":DSH,"sourceModel":"gpt","targetProviderId":dsh["id"],"targetModel":"gemini-4.0"}])).unwrap();
    let plan = t.plan(
        "/deepseek-harness/v1beta/models/gpt:generateContent",
        &json!({}),
        HeaderMap::new(),
    );
    assert_eq!(
        plan.prepare(0, json!({})).unwrap().url.path(),
        "/v1beta/models/gemini-4.0:generateContent"
    );
    let unsupported = t.plan(
        "/deepseek-harness/v1/responses",
        &json!({"model":"gpt"}),
        HeaderMap::new(),
    );
    assert_eq!(unsupported.len(), 0);
}

#[tokio::test]
async fn http_stream_first_chunk_usage_headers_and_pool_reuse() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&format!("{url}/v1"));
    let root = t.start(false).await;
    let first = event(json!({"type":"response.output_text.delta","delta":"字节不改"}));
    let last = event(complete_event("resp_end"));
    let first_copy = first.clone();
    let last_copy = last.clone();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let stream = stream::once(async move { Ok::<_, std::io::Error>(Bytes::from(first_copy)) })
        .chain(stream::once(async move {
            let _ = rx.await;
            Ok::<_, std::io::Error>(Bytes::from(last_copy))
        }));
    mock.push(
        Reply::sse(Body::from_stream(stream))
            .header("x-codex-turn-state", "return-turn")
            .header("set-cookie", "unwanted")
            .header("request-id", "req-x"),
    );
    let mut res = t
        .post(
            &root,
            json!({"model":MODEL,"input":"只用于测试的正文","stream":true}),
        )
        .header("authorization", "Bearer client-secret")
        .header("session_id", "private-session-id")
        .header("x-codex-turn-state", "client-turn")
        .header("cookie", "bad")
        .header("x-codex-turn-metadata", "private")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["x-accel-buffering"], "no");
    assert!(!res.headers().contains_key("set-cookie"));
    assert_eq!(res.headers()["x-codex-turn-state"], "return-turn");
    let got = timeout(Duration::from_secs(1), res.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(got.as_ref(), first.as_bytes());
    tx.send(()).unwrap();
    assert_eq!(res.text().await.unwrap(), last);
    mock.push(Reply::success("resp_second"));
    let response = t
        .post(&root, json!({"model":MODEL,"input":"只用于测试的正文"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.json::<Value>().await.unwrap()["id"], "resp_second");
    let logs = t.wait_logs(2).await;
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].peer, seen[1].peer);
        assert_eq!(seen[0].path, ROUTE);
        assert_eq!(seen[0].headers["authorization"], format!("Bearer {TOKEN}"));
        assert_eq!(seen[0].headers["session_id"], "private-session-id");
        assert_eq!(seen[0].headers["x-codex-turn-state"], "client-turn");
        assert!(
            !seen[0].headers.contains_key("cookie")
                || seen[0].headers.contains_key("x-codex-turn-metadata")
        );
        assert_eq!(seen[0].body["service_tier"], "priority");
    }
    let row = &logs[1];
    assert_eq!(row["outcome"], "completed");
    assert_eq!(row["inputTokens"], 2048);
    assert_eq!(row["cachedTokens"], 1536);
    assert_eq!(row["cacheHitRatePct"], 75.0);
    assert_eq!(row["totalTokens"], 2056);
    assert_eq!(row["nativeCache"]["writeTokens"], 256);
    assert!(row["firstTokenMs"].is_number());
    assert_eq!(row["conversationTag"].as_str().unwrap().len(), 12);
    for sensitive in [
        "只用于测试的正文",
        "private-session-id",
        "client-turn",
        "字节不改",
        TOKEN,
        "resp_end",
        "client-secret",
    ] {
        assert!(!logs.to_string().contains(sensitive));
    }
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn http_failover_same_scope_and_unsupported_models_filtered() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    t.provider(
        "codex",
        OPENAI,
        &url,
        TOKEN,
        json!({"inFailoverQueue":true}),
        false,
    );
    t.provider(
        "codex",
        OPENAI,
        &url,
        "wrong-model",
        json!({"inFailoverQueue":true,"model":"other","availableModels":["other"]}),
        false,
    );
    t.provider(
        "codex",
        OPENAI,
        &url,
        "backup-one",
        json!({"inFailoverQueue":true}),
        false,
    );
    t.provider(
        "codex",
        OPENAI,
        &url,
        "backup-two",
        json!({"inFailoverQueue":true}),
        false,
    );
    let root = t.start(false).await;
    for code in [502, 401] {
        mock.push(Reply::json(code, json!({"error":{"message":"拒绝"}})));
    }
    mock.push(Reply::success("accepted"));
    let res=t.post(&root,json!({"model":MODEL,"input":"模拟","prompt_cache_options":{"comparison_response_id":"private","ttl":"30m"}}))
        .header("x-codex-routing-hint","old").header("x-codex-turn-state","account-bound").send().await.unwrap();
    assert_eq!(res.json::<Value>().await.unwrap()["id"], "accepted");
    let logs = t.wait_logs(1).await;
    assert_eq!(logs[0]["attempts"], 3);
    assert_eq!(logs[0]["failoverCount"], 2);
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[1].headers["authorization"], "Bearer backup-one");
        assert_eq!(seen[2].headers["authorization"], "Bearer backup-two");
        assert!(!seen[1].headers.contains_key("x-codex-routing-hint"));
        assert!(seen[2].body["prompt_cache_options"]["comparison_response_id"].is_null());
        assert_eq!(seen[2].body["prompt_cache_options"]["ttl"], "30m");
    }
    let plan = t.plan(ROUTE, &json!({"model":MODEL}), HeaderMap::new());
    assert_eq!(plan.len(), 2);
    assert_eq!(plan.provider(1)["apiKey"], "backup-two");
    mock.push(Reply::json(503, json!({})));
    let res = t
        .post(
            &root,
            json!({"model":MODEL,"previous_response_id":"private"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    assert_eq!(mock.seen.lock().len(), 4);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn http_fast_hybrid_budget_and_client_resubmission() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    let mut cfg = t.core.db.get("fastMode").unwrap();
    cfg["strategy"] = json!("hybrid");
    cfg["fastModelMap"] = json!({MODEL:"gpt-6.3-astra-fast"});
    t.core.db.set("fastMode", &cfg).unwrap();
    let root = t.start(false).await;
    t.cfg(json!({"autoRetryCount":1}));
    mock.push(Reply::json(502, json!({"error":{"message":"未接单"}})));
    mock.push(Reply::json(503, json!({"error":{"message":"未接单"}})));
    mock.push(Reply::success("new"));
    let req = || {
        t.post(&root, json!({"model":MODEL,"input":"重复内容"}))
            .header("idempotency-key", "same")
            .header("session_id", "same")
    };
    let first = req().send().await.unwrap();
    assert_eq!(first.status(), 503);
    let _ = first.bytes().await.unwrap();
    let next = req().send().await.unwrap();
    assert_eq!(next.json::<Value>().await.unwrap()["id"], "new");
    let logs = t.wait_logs(2).await;
    assert_eq!(logs[1]["fastFallback"], true);
    assert_eq!(logs[1]["retryCount"], 1);
    assert_eq!(logs[1]["retryEvents"][0]["reason"], "fast");
    assert_eq!(logs[0]["attempts"], 1);
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].body["model"], "gpt-6.3-astra-fast");
        assert_eq!(seen[1].body["model"], MODEL);
    }
    stop(&t.core).await.unwrap();
}

#[test]
fn rejection_and_metric_evidence_is_monotonic() {
    use retry::Evidence;
    let inspect =
        |v: Value| Evidence::inspect(502, "application/json", v.to_string().as_bytes()).block;
    for ev in [
        json!({"error":{"code":"server_error"},"usage":{"output_tokens":1}}),
        json!({"response":{"error":{},"output":[{"type":"reasoning","encrypted_content":"已执行"}]}}),
        json!({"type":"error","partial_output":"片段"}),
        json!({"error":{"data":{"type":"video_read_call"}}}),
        json!({"error":{},"choices":[{"delta":{"tool_calls":[{}]}}]}),
        json!({"response":{"status":"failed","output":[{"type":"function_call","name":"模拟"}]}}),
        json!({"type":"response.output_item.done","item":{"type":"image_generation_call"}}),
        json!({"type":"response.audio.done","audio":"模拟"}),
        json!({"type":"response.failed","response":{"usage":{"output_tokens_details":{"reasoning_tokens":1}}}}),
    ] {
        assert_eq!(inspect(ev), Some("result"));
    }
    for v in [
        json!({"status":"completed","output":[]}),
        json!({"type":"response.created"}),
        json!({"response":{"status":"in_progress"}}),
        json!([]),
    ] {
        assert_eq!(inspect(v), Some("uncertain"));
    }
    let empty = json!({"error":{"type":"bad_gateway"},"usage":{"input_tokens":0},"output":[{"type":"message","role":"assistant","status":"failed","content":[]}]});
    assert_eq!(inspect(empty), None);
    assert_eq!(
        Evidence::inspect(502, "application/json", b"{").block,
        Some("uncertain")
    );
    let mut sse = event(json!({"type":"response.created","response":{"output":[]}}));
    let end = event(json!({"type":"response.failed","response":{"error":{"code":"bad_gateway"}}}));
    assert_eq!(
        Evidence::inspect(502, "text/event-stream", format!("{sse}{end}").as_bytes()).block,
        None
    );
    sse += &event(json!({"type":"response.output_item.done","item":{"type":"function_call"}}));
    assert_eq!(
        Evidence::inspect(502, "text/event-stream", format!("{sse}{end}").as_bytes()).block,
        Some("result")
    );
    let mut metrics = metrics::Metrics::default();
    let raw = format!(
        ": 心跳\r\nevent: response.output_text.delta\r\ndata: {{\"delta\":\r\ndata: \"测试\"}}\r\n\r\n{}\n{}\ndata: [DONE]\n\n",
        event(json!({"usage":{"input_tokens":99,"output_tokens":5}})),
        event(
            json!({"type":"response.failed","response":{"error":{"status_code":429},"usage":{"input_tokens":0,"output_tokens":0}}})
        )
    );
    let mut decoder = metrics::Sse::new(4096);
    for byte in raw.bytes() {
        metrics.frames(decoder.push(&[byte]), 7);
    }
    metrics.frames(decoder.finish(), 8);
    assert_eq!(metrics.input, Some(99));
    assert_eq!(metrics.tokens, Some(5));
    assert!(metrics.output && metrics.generation);
    assert_eq!(metrics.failed, Some(429));
    assert_eq!(metrics.terminal, Some("failed"));
    let mut metrics = metrics::Metrics::default();
    metrics.observe(&json!({"type":"message_start","message":{"usage":{"input_tokens":25,"cache_read_input_tokens":15,"cache_creation_input_tokens":10}}}),1);
    metrics.observe(
        &json!({"type":"message_delta","usage":{"output_tokens":7}}),
        2,
    );
    assert_eq!(metrics.input, Some(50));
    assert_eq!(metrics.cached, Some(15));
    assert_eq!(metrics.tokens, Some(7));
    let mut google = metrics::Metrics::default();
    google.observe(&json!({"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2,"thoughtsTokenCount":3,"cachedContentTokenCount":8}}),4);
    assert_eq!(google.tokens, Some(5));
    assert_eq!(google.cached, Some(8));
    assert_eq!(retry::after("0.005"), Some(5));
    assert_eq!(retry::after("-1"), None);
    assert_eq!(retry::after("明天"), None);
    assert_eq!(retry::after("Wed, 21 Oct 2015 07:28:00 GMT"), Some(0));
}
#[tokio::test]
async fn no_automatic_replay_on_ambiguous_result_or_http200_failure() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    t.provider(
        "codex",
        OPENAI,
        &url,
        "backup",
        json!({"inFailoverQueue":true}),
        false,
    );
    let root = t.start(false).await;
    let fail = event(
        json!({"type":"response.failed","response":{"error":{"status":429,"retry_after_ms":5000,"message":"模拟敏感正文"}}}),
    );
    let first = event(json!({"type":"response.output_text.delta","delta":"部分输出"}));
    mock.push(Reply::json(
        502,
        json!({"error":{"message":TOKEN},"usage":{"input_tokens":1}}),
    ));
    mock.push(Reply::raw(502, "application/json", "{"));
    mock.push(Reply::json(503, json!({"status":"completed","output":[]})));
    mock.push(Reply::sse(first.clone() + &fail));
    mock.push(Reply::sse("data: [DONE]\n\n"));
    mock.push(Reply::sse(first));
    mock.push(Reply::raw(502, "application/json", "x".repeat(300 * 1024)));
    for (index, (status, reason)) in [
        (502, "result"),
        (502, "uncertain"),
        (503, "uncertain"),
        (429, "result"),
        (502, "uncertain"),
        (502, "result"),
        (502, "uncertain"),
    ]
    .into_iter()
    .enumerate()
    {
        let res = t
            .post(
                &root,
                json!({"model":MODEL,"input":"相同输入","stream":true}),
            )
            .header("session_id", "repeat")
            .send()
            .await
            .unwrap();
        let is_stream = (3..=5).contains(&index);
        assert_eq!(res.status().as_u16(), if is_stream { 200 } else { status });
        let text = res.text().await.unwrap();
        if index == 0 {
            assert!(!text.contains(TOKEN));
        }
        let logs = t.wait_logs(index + 1).await;
        assert_eq!(logs[0]["statusCode"], status, "{index}");
        assert_eq!(logs[0]["retryBlocked"], reason, "{index}");
        if index == 3 {
            assert!(logs[0]["retryAfterMs"].as_u64().unwrap() > 0);
        }
        assert_eq!(mock.seen.lock().len(), index + 1);
        assert!(!logs.to_string().contains("模拟敏感正文"));
    }
    stop(&t.core).await.unwrap();
}
#[tokio::test]
async fn short_and_long_retry_after_no_cross_request_gate() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    let root = t.start(false).await;
    mock.push(
        Reply::json(429, json!({"error":{"retry_after_ms":20}})).header("retry-after", "0.001"),
    );
    mock.push(Reply::success("after"));
    mock.push(Reply::json(429, json!({"error":{"retry_after":30}})));
    mock.push(Reply::success("manual"));
    let request = || {
        t.post(&root, json!({"model":MODEL,"input":"相同内容"}))
            .header("x-client-request-id", "same")
    };
    let started = Instant::now();
    let first = request().send().await.unwrap();
    assert_eq!(first.json::<Value>().await.unwrap()["id"], "after");
    assert!(started.elapsed() >= Duration::from_millis(18));
    let second = request().send().await.unwrap();
    assert_eq!(second.status(), 429);
    assert_eq!(second.headers()["retry-after"], "30");
    let _ = second.bytes().await.unwrap();
    let last = request().send().await.unwrap();
    assert_eq!(last.json::<Value>().await.unwrap()["id"], "manual");
    let rows = t.wait_logs(3).await;
    assert_eq!(rows[2]["retryEvents"][0]["status"], 429);
    assert_eq!(rows[2]["attempts"], 2);
    assert!(rows[1]["retryAfterMs"].as_u64().unwrap() > 20000);
    assert_eq!(mock.seen.lock().len(), 4);
    stop(&t.core).await.unwrap();
}
#[tokio::test]
async fn accepted_post_disconnect_does_not_retry_or_fail_over() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let t = Sandbox::new();
    let backup = Mock::default();
    let backup_url = backup.start().await;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    t.main(&url);
    t.provider(
        "codex",
        OPENAI,
        &backup_url,
        "backup",
        json!({"inFailoverQueue":true}),
        false,
    );
    let root = t.start(false).await;
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = vec![0; 16384];
        let mut read = 0;
        while read < buf.len() {
            let n = stream.read(&mut buf[read..]).await.unwrap();
            if n == 0 {
                break;
            }
            read += n;
            if String::from_utf8_lossy(&buf[..read]).contains("unique-delivered") {
                break;
            }
        }
        stream.shutdown().await.unwrap();
        String::from_utf8_lossy(&buf[..read]).contains("unique-delivered")
    });
    let res = t
        .post(&root, json!({"input":"unique-delivered","model":MODEL}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502);
    assert!(task.await.unwrap());
    assert!(backup.seen.lock().is_empty());
    let row = t.wait_logs(1).await;
    assert_eq!(row[0]["attempts"], 1);
    assert_eq!(row[0]["retryBlocked"], "uncertain");
    stop(&t.core).await.unwrap();
}
#[tokio::test]
async fn simultaneous_identical_http_requests_are_independent() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    let root = t.start(false).await;
    let (signal, release) = tokio::sync::oneshot::channel::<()>();
    let slow =
        stream::once(async { Ok::<_, std::io::Error>(Bytes::from_static(b": keepalive\n\n")) })
            .chain(stream::once(async move {
                let _ = release.await;
                Ok::<_, std::io::Error>(Bytes::from(event(complete_event("first"))))
            }));
    mock.push(Reply::sse(Body::from_stream(slow)));
    mock.push(Reply::success("second"));
    let request = || {
        t.post(&root, json!({"model":MODEL,"input":"相同内容"}))
            .header("idempotency-key", "exact")
            .header("session_id", "exact")
    };
    let mut first = request().send().await.unwrap();
    first.chunk().await.unwrap();
    let second = timeout(Duration::from_secs(1), request().send())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.json::<Value>().await.unwrap()["id"], "second");
    signal.send(()).unwrap();
    let _ = first.bytes().await.unwrap();
    assert_eq!(mock.seen.lock().len(), 2);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn ws_old_handshake_prewarm_reuse_and_affinity() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    mock.ws(WsReply::Events(vec![complete_event("real-1")]));
    mock.ws(WsReply::Events(vec![complete_event("real-2")]));
    mock.ws(WsReply::Events(vec![complete_event("real-3")]));
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    let warm = ws_turn(
        &mut client,
        json!({"model":MODEL,"input":"预热内容","instructions":"预置规则","generate":false,
        "prompt_cache_key":"explicit-key","prompt_cache_options":{"prewarm":true,"ttl":"30m"}}),
    )
    .await;
    assert_eq!(warm.len(), 2);
    assert_eq!(warm[0]["type"], "response.created");
    assert!(mock.frames.lock().is_empty());
    assert_eq!(mock.upgrades.lock().len(), 1);
    assert_eq!(status(&t.core).unwrap()["requestCount"], 0);
    let first = ws_turn(
        &mut client,
        json!({"model":MODEL,"previous_response_id":warm[1]["response"]["id"],"input":"实际请求"}),
    )
    .await;
    assert_eq!(first[0]["response"]["id"], "real-1", "{first:?}");
    let second = ws_turn(
        &mut client,
        json!({"model":MODEL,"previous_response_id":"real-1","input":"第二轮"}),
    )
    .await;
    assert_eq!(second[0]["response"]["id"], "real-2");
    {
        let upgrades = mock.upgrades.lock();
        assert_eq!(upgrades.len(), 1);
        assert_eq!(
            upgrades[0]["openai-beta"],
            "responses_websockets=2026-02-06"
        );
        assert_eq!(upgrades[0]["session_id"], "session-test");
        assert_eq!(upgrades[0]["authorization"], format!("Bearer {TOKEN}"));
        for name in [
            "cookie",
            "x-codex-turn-metadata",
            "x-openai-actor-authorization",
        ] {
            assert!(!upgrades[0].contains_key(name));
        }
        let frames = mock.frames.lock();
        assert_eq!(frames.len(), 2);
        assert!(
            frames[0].get("stream").is_none() && frames[0].get("previous_response_id").is_none()
        );
        assert_eq!(frames[0]["input"][0]["content"], "预热内容");
        assert_eq!(frames[0]["input"][1]["content"], "实际请求");
        assert_eq!(frames[0]["instructions"], "预置规则");
        assert_eq!(frames[0]["prompt_cache_key"], "explicit-key");
        assert_eq!(frames[0]["prompt_cache_options"], json!({"ttl":"30m"}));
        assert_eq!(frames[1]["previous_response_id"], "real-1");
    }
    let third=ws_turn(&mut client,json!({"model":MODEL,"input":"压缩后","client_metadata":{"session_id":"session-test","x-codex-window-id":"session-test:2"}})).await;
    assert_eq!(third[0]["response"]["id"], "real-3");
    {
        let upgrades = mock.upgrades.lock();
        assert_eq!(upgrades.len(), 2);
        assert_eq!(upgrades[1]["x-codex-window-id"], "session-test:2");
        assert!(!upgrades[1].contains_key("x-codex-routing-hint"));
    }
    let logs = t.wait_logs(3).await;
    assert_eq!(logs[0]["transport"], "websocket");
    assert_eq!(logs[0]["upstreamTransport"], "websocket");
    assert_eq!(status(&t.core).unwrap()["requestCount"], 3);
    assert!(!logs.to_string().contains("预热内容"));
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn ws_interruption_never_replays_then_new_request_uses_http() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    mock.ws(WsReply::Disconnect);
    mock.push(Reply::success("http-ok"));
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    let body = json!({"model":MODEL,"input":"测试断开"});
    let fail = ws_turn(&mut client, body.clone()).await;
    assert_eq!(
        fail[0]["error"]["code"], "WS_UPSTREAM_INTERRUPTED",
        "{fail:?}"
    );
    assert_eq!(
        fail[0]["error"]["message"],
        "上游 WebSocket 在完成前断开，本地代理未因此重发请求。同线路同模型的新请求将在五分钟内暂用 HTTP。"
    );
    assert_eq!(mock.frames.lock().len(), 1);
    assert!(mock.seen.lock().is_empty());
    let mut next = ws_client(&root, ROUTE).await;
    let events = ws_turn(&mut next, body).await;
    assert_eq!(events.last().unwrap()["response"]["id"], "http-ok");
    assert_eq!(events[2]["type"], "response.output_item.done");
    assert_eq!(mock.seen.lock().len(), 1);
    assert_eq!(mock.upgrades.lock().len(), 1);
    let rows = t.wait_logs(2).await;
    assert_eq!(rows[0]["fallbackReason"], "ws_interrupted");
    assert_eq!(rows[0]["upstreamTransport"], "http");
    assert_eq!(rows[1]["retryBlocked"], "uncertain");
    assert_eq!(rows[1]["streamInterrupted"], true);
    stop(&t.core).await.unwrap();
}
#[tokio::test]
async fn ws_no_account_1013_only_before_events_and_fallback_sse() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    mock.ws(WsReply::NoAccount);
    let ev = json!({"type":"response.output_text.delta","delta":"内容"});
    mock.push(Reply::sse(
        event(ev.clone()) + &event(complete_event("via-http")),
    ));
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    let events = ws_turn(&mut client, json!({"model":MODEL,"input":"模拟"})).await;
    assert_eq!(events[0], ev, "{events:?}");
    assert_eq!(events[1]["response"]["id"], "via-http");
    let logs = t.wait_logs(1).await;
    assert_eq!(logs[0]["attempts"], 2);
    assert_eq!(logs[0]["retryEvents"][0]["reason"], "ws");
    assert_eq!(logs[0]["fallbackReason"], "ws_no_account");
    assert_eq!(mock.frames.lock().len(), 1);
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 1);
        assert!(!seen[0].headers.contains_key("x-codex-turn-state"));
        assert!(!seen[0].headers.contains_key("x-codex-routing-hint"));
    }
    stop(&t.core).await.unwrap();
}
#[tokio::test]
async fn ws_retry_first_rejection_but_never_after_delivery() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    let rejected = json!({"type":"response.failed","response":{"error":{"status":503,"retry_after_ms":0},"output":[],"usage":{"input_tokens":0}}});
    mock.ws(WsReply::Events(vec![rejected.clone()]));
    mock.ws(WsReply::Events(vec![complete_event("ok")]));
    mock.ws(WsReply::Events(vec![
        json!({"type":"response.output_text.delta","delta":"已输出"}),
        rejected.clone(),
    ]));
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    let first = ws_turn(&mut client, json!({"model":MODEL,"input":"模拟"})).await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["response"]["id"], "ok", "{first:?}");
    let second = ws_turn(&mut client, json!({"model":MODEL,"input":"模拟"})).await;
    assert_eq!(second.len(), 2);
    assert_eq!(second[1], rejected);
    assert_eq!(mock.frames.lock().len(), 3);
    assert!(mock.seen.lock().is_empty());
    let rows = t.wait_logs(2).await;
    assert_eq!(rows[1]["retryCount"], 1);
    assert_eq!(rows[0]["retryBlocked"], "result");
    assert_eq!(
        mock.upgrades.lock()[1]["x-codex-turn-state"],
        "turn-via-101"
    );
    stop(&t.core).await.unwrap();
}
#[test]
fn ws_history_owns_input_and_output_only_after_acceptance() {
    let mut input = json!([{"type":"function_call_output","output":"合成工具结果".repeat(8192)}]);
    let mut done = json!({"type":"response.output_item.done","item":{"id":"原序","role":"assistant","content":"事件输出"}});
    let mut end = json!({"type":"response.completed","response":{"id":"r","output":[]}});
    let mut capture = history::Capture::new(&input, None, true, false);
    let input_ptr = s(&input[0], "output").as_ptr();
    let item_ptr = s(&done["item"], "content").as_ptr();
    let bytes = input.to_string().len() + done["item"].to_string().len();
    capture.accept_input(|| input.take());
    capture.observe(&mut done);
    let last = capture.finish(&mut end, &mut None).unwrap();
    assert_eq!(last.bytes, bytes);
    assert_eq!(s(&last.items[0], "output").as_ptr(), input_ptr);
    assert_eq!(s(&last.items[1], "content").as_ptr(), item_ptr);

    let mut prior = Some(last);
    let mut input = json!("继续");
    let mut end = complete_event("r2");
    let content = &end["response"]["output"][0]["content"][0];
    let text_ptr = s(content, "text").as_ptr();
    let mut capture = history::Capture::new(&input, prior.as_ref(), true, false);
    capture.accept_input(|| input.take());
    let last = capture.finish(&mut end, &mut prior).unwrap();
    assert!(prior.is_none());
    assert_eq!(
        last.items[2].to_string(),
        r#"{"role":"user","content":"继续"}"#
    );
    assert_eq!(s(&last.items[3]["content"][0], "text").as_ptr(), text_ptr);
}

#[test]
fn ws_history_exact_limit_and_invalid_turn_leave_prior_safe() {
    const LIMIT: usize = 32 * 1024 * 1024;
    let mut body = Value::String("x".repeat(LIMIT - 4));
    let mut capture = history::Capture::new(&body, None, true, false);
    capture.accept_input(|| body.take());
    let mut end = json!({"response":{"id":"a","output":[]}});
    let mut prior = capture.finish(&mut end, &mut None);
    assert_eq!(prior.as_ref().unwrap().bytes, LIMIT - 2);
    for (input, known) in [(json!("x"), true), (json!(""), false)] {
        let mut next = history::Capture::new(&input, prior.as_ref(), known, false);
        next.accept_input(|| panic!("超限或来源不明时不应获取输入"));
        assert!(next.finish(&mut end, &mut prior).is_none());
        assert_eq!(prior.as_ref().unwrap().id, "a");
    }
    let mut next = history::Capture::new(&json!(""), prior.as_ref(), true, false);
    next.accept_input(|| json!(""));
    assert_eq!(next.finish(&mut end, &mut prior).unwrap().bytes, LIMIT);
    assert!(prior.is_none());
}

#[tokio::test]
async fn ws_missing_continuation_expanded_once_then_scoped_switch() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    let mut first = complete_event("previous");
    first["response"]["output"] = json!([{"type":"reasoning","encrypted_content":"仅原账号可用"},{"id":"old-id","role":"assistant","type":"message","content":"历史回复"}]);
    mock.ws(WsReply::Events(vec![first]));
    mock.ws(WsReply::Events(vec![
        json!({"type":"error","status":400,"error":{"code":"previous_response_not_found"}}),
    ]));
    mock.ws(WsReply::Events(vec![complete_event("restored")]));
    mock.ws(WsReply::Events(vec![complete_event("new-owner")]));
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    let one = ws_turn(&mut client, json!({"model":MODEL,"input":"旧消息"})).await;
    assert_eq!(one[0]["response"]["id"], "previous");
    let two = ws_turn(
        &mut client,
        json!({"model":MODEL,"input":"增量","previous_response_id":"previous"}),
    )
    .await;
    assert_eq!(two[0]["response"]["id"], "restored", "{two:?}");
    assert_eq!(mock.frames.lock()[2]["input"].as_array().unwrap().len(), 4);
    t.provider("codex", OPENAI, &url, "other-key", json!({}), true);
    let three = ws_turn(
        &mut client,
        json!({"model":MODEL,"input":"换组","previous_response_id":"restored"}),
    )
    .await;
    assert_eq!(three[0]["response"]["id"], "new-owner", "{three:?}");
    {
        let frames = mock.frames.lock();
        let last = &frames[3];
        assert_eq!(last["input"][0]["content"], "旧消息");
        assert!(last.get("previous_response_id").is_none());
        assert!(!last.to_string().contains("仅原账号可用") && !last.to_string().contains("old-id"));
        assert_eq!(
            last["input"].as_array().unwrap().last().unwrap()["content"],
            "换组"
        );
    }
    let unknown = ws_turn(
        &mut client,
        json!({"model":MODEL,"input":"无法续接","previous_response_id":"previous"}),
    )
    .await;
    assert_eq!(unknown[0]["error"]["code"], "previous_response_not_found");
    assert_eq!(mock.frames.lock().len(), 4);
    stop(&t.core).await.unwrap();
}
#[tokio::test]
async fn ws_cancel_reaches_active_upstream_and_fifo_continues() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    mock.ws(WsReply::WaitCancel);
    mock.ws(WsReply::Events(vec![complete_event("next")]));
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    ws_write(
        &mut client,
        json!({"type":"response.create","model":MODEL,"input":"第一轮"}),
    )
    .await;
    assert_eq!(ws_read(&mut client).await["type"], "response.created");
    ws_write(
        &mut client,
        json!({"type":"response.create","model":MODEL,"input":"排队轮"}),
    )
    .await;
    ws_write(&mut client, json!({"type":"response.interrupt"})).await;
    let stopped = ws_read(&mut client).await;
    assert!(
        stopped["type"] == "response.cancelled" || stopped["status"] == 499,
        "{stopped}"
    );
    assert_eq!(ws_read(&mut client).await["response"]["id"], "next");
    {
        let frames = mock.frames.lock();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[1]["type"], "response.interrupt");
        assert_eq!(frames[2]["input"], "排队轮");
    }
    assert!(mock.seen.lock().is_empty());
    stop(&t.core).await.unwrap();
}
#[tokio::test]
async fn ws_timeout_disable_and_http_compatibility() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    mock.ws(WsReply::Silent);
    let root = t.start(true).await;
    t.cfg(json!({"requestTimeoutMs":500}));
    let mut client = ws_client(&root, ROUTE).await;
    let events = ws_turn(&mut client, json!({"model":MODEL,"input":"超时"})).await;
    assert_eq!(events[0]["status"], 504);
    let row = t.wait_logs(1).await;
    assert_eq!(row[0]["attempts"], 1);
    assert_eq!(row[0]["retryBlocked"], "uncertain");
    let mut cfg = t.core.db.get("proxySettings").unwrap();
    cfg["openaiWebSocket"] = json!(false);
    update(&t.core, cfg).await.unwrap();
    let closing = timeout(Duration::from_secs(2), client.next())
        .await
        .unwrap();
    assert!(matches!(closing, Some(Ok(ClientMessage::Close(_))) | None));
    for path in ["/v1/responses", "/deepseek-harness/v1/responses"] {
        let result =
            tokio_tungstenite::connect_async(format!("{}{path}", root.replace("http:", "ws:")))
                .await;
        assert!(
            matches!(result,Err(tokio_tungstenite::tungstenite::Error::Http(response)) if response.status()==426)
        );
    }
    mock.push(Reply::success("after-ws"));
    assert_eq!(
        t.post(&root, json!({"model":MODEL,"input":"HTTP"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["id"],
        "after-ws"
    );
    stop(&t.core).await.unwrap();
}

fn cache_input(tracking: &str, extra: bool) -> Value {
    let mut parts = vec![
        json!({"type":"additional_tools","id":tracking,"tools":[{"type":"function","name":"mock-tool","parameters":{"id":"value"}}]}),
        json!({"role":"developer","content":[{"type":"input_text","text":"长前缀".repeat(600)}]}),
        json!({"role":"user","content":[{"type":"input_text","text":"任务"}]}),
    ];
    if extra {
        parts.push(json!({"role":"user","content":"继续"}));
    }
    json!({"model":MODEL,"input":parts,"reasoning":{"effort":"high"}})
}
#[tokio::test]
async fn cache_affinity_complete_snapshots_only() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(false).await;
    let pad = "大帧".repeat(50_000);
    let replies = [
        (completed("first"), None),
        (json!({}), Some("first")),
        (
            json!({"id":"progress","status":"in_progress","output_text":pad,"usage":{"input_tokens":2048}}),
            Some("first"),
        ),
        (json!({"id":"later","status":"queued"}), Some("first")),
        (json!({"status":"cancelled","id":"cancel"}), Some("first")),
        (json!({"id":"empty","output":[],"usage":{}}), Some("first")),
        (json!({"id":"plain","output_text":pad}), Some("first")),
        (
            json!({"id":"counts","usage":{"input_tokens":2048}}),
            Some("plain"),
        ),
        (
            json!({"id":"tool","output":[{"type":"function_call","name":"demo","arguments":"{}"}]}),
            Some("counts"),
        ),
        (json!({"status":"completed","id":"ok"}), Some("tool")),
        (completed("last"), Some("ok")),
    ];
    let send = || {
        t.post(&root, cache_input("same", false))
            .header("session_id", "snapshots")
    };
    for (i, (reply, expected)) in replies.into_iter().enumerate() {
        mock.push(Reply::json(200, reply.clone()));
        let res = send().send().await.unwrap();
        assert_eq!(res.status(), 200);
        assert_eq!(res.text().await.unwrap(), reply.to_string());
        let logs = t.wait_logs(i + 1).await;
        assert_eq!(logs[0]["statusCode"], if i == 1 { 502 } else { 200 });
        if i == 1 {
            assert_eq!(logs[0]["outcome"], "truncated");
            assert_eq!(logs[0]["retryBlocked"], "uncertain");
        }
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), i + 1);
        assert_eq!(
            seen[i].body["prompt_cache_options"]["comparison_response_id"].as_str(),
            expected
        );
    }
    let damaged = "data: {\"type\":\n\n".to_owned() + &event(complete_event("bad"));
    let pending = event(json!({"id":"pending","status":"in_progress","output_text":"尚在生成"}))
        + "data: [DONE]\n\n";
    for raw in [damaged, pending] {
        mock.push(Reply::sse(raw.clone()));
        assert_eq!(send().send().await.unwrap().text().await.unwrap(), raw);
    }
    mock.push(Reply::success("tail"));
    send().send().await.unwrap().bytes().await.unwrap();
    assert_eq!(mock.seen.lock().len(), 14);
    assert_eq!(
        mock.seen.lock()[13].body["prompt_cache_options"]["comparison_response_id"],
        "last"
    );
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn cache_affinity_lost_read_requires_two_valid_distinct_receipts() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(false).await;
    let hit = json!({"input_tokens":8000,"input_tokens_details":{"cached_tokens":6000}});
    let zero = json!({"input_tokens":8000,"input_tokens_details":{"cached_tokens":0}});
    let empty = json!({"input_tokens":0,"input_tokens_details":{"cached_tokens":0}});
    let no_input = json!({"input_tokens_details":{"cached_tokens":6000}});
    let no_read = json!({"input_tokens":8000});
    let rows = [
        ("same", "a", &hit, false),
        ("same", "b", &empty, false),
        ("same", "c", &hit, false),
        ("same", "d", &no_read, false),
        ("same", "e", &zero, false),
        ("same", "f", &no_input, false),
        ("same", "g", &zero, false),
        ("same", "h", &hit, false),
        ("same", "h", &zero, false),
        ("same", "i", &hit, false),
        ("other", "j", &zero, false),
        ("same", "k", &zero, true),
        ("same", "l", &zero, false),
    ];
    for (i, (session, id, usage, expected)) in rows.into_iter().enumerate() {
        let mut end = complete_event(id);
        end["response"]["usage"] = usage.clone();
        let wire = event(end) + "data: [DONE]\n\n";
        mock.push(Reply::sse(wire.clone()));
        let mut body = json!({"model":MODEL,"stream":true,"input":"测试"});
        if id == "k" {
            body["previous_response_id"] = json!("i");
        }
        let reply = t
            .post(&root, body)
            .header("session_id", session)
            .send()
            .await
            .unwrap();
        assert!(reply.bytes().await.unwrap().as_ref() == wire.as_bytes());
        let logs = t.wait_logs(i + 1).await;
        let trace = &logs[0]["nativeCache"];
        let signals = list(&trace["signals"]);
        assert_eq!(
            signals.iter().filter(|v| *v == "lost_read").count(),
            usize::from(expected),
            "第 {i} 轮"
        );
        if expected {
            assert_eq!(trace["continuity"], "linked");
            assert_eq!(logs[0]["cacheHitRatePct"], 0.0);
        }
        assert_eq!(mock.seen.lock().len(), i + 1);
    }
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn cache_affinity_external_context_and_compaction() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let p = t.main(&mock.start().await);
    let root = t.start(false).await;
    let compact = |text: &str| {
        let mut body = cache_input("tools", false);
        body["input"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"compaction","id":"same","encrypted_content":text}));
        body
    };
    let cases = [
        (json!({}), false, false),
        (json!({}), true, true),
        (json!({"conversation":"conv_a"}), false, false),
        (json!({"conversation":{"id":"conv_a"}}), true, false),
        (json!({"conversation":"conv_b"}), false, false),
        (json!({"conversation":{}}), false, false),
        (
            json!({"conversation":"conv_b","prompt_cache_options":{"comparison_response_id":"client","ttl":"30m"}}),
            false,
            false,
        ),
        (json!({}), false, false),
        (json!({"prompt":{"id":"pmpt_ref"}}), false, false),
        (json!({}), false, false),
        (compact("甲"), false, false),
        (compact("甲"), true, true),
        (compact("乙"), false, false),
        (json!({"previous_response_id":"response_12"}), true, false),
        (json!({}), false, false),
        (json!({}), true, true),
        (compact(&"x".repeat(2 * 1024 * 1024 + 1)), false, false),
        (json!({}), false, false),
    ];
    for (i, (extra, compare, mark)) in cases.into_iter().enumerate() {
        let mut body = cache_input("tools", false);
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        body["prompt_cache_key"] = json!("fixed");
        mock.push(Reply::success(&format!("response_{i}")));
        t.post(&root, body.clone())
            .header("session_id", "group")
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), i + 1);
        let wire = &seen[i].body;
        let mut expected = body["prompt_cache_options"].clone();
        if compare {
            expected["comparison_response_id"] = json!(format!("response_{}", i - 1));
        }
        assert_eq!(wire["prompt_cache_options"], expected, "第 {i} 次");
        assert_eq!(wire["conversation"], body["conversation"]);
        assert_eq!(wire["previous_response_id"], body["previous_response_id"]);
        assert_eq!(wire["prompt_cache_key"], "fixed");
        if mark {
            body["input"][1]["content"][0]["prompt_cache_breakpoint"] = json!({"mode":"explicit"});
        }
        assert_eq!(wire["input"], body["input"]);
    }
    t.cfg(json!({"logRequests":false}));
    handle(
        &t.core,
        "PUT",
        "/api/proxy/native-cache",
        json!({"providerId":p["id"],"model":MODEL,"diagnostics":false,"breakpoints":true}),
    )
    .await
    .unwrap();
    for (i, mark) in [false, true, false, false, true].into_iter().enumerate() {
        let mut body = cache_input("tools", false);
        if i == 2 {
            body["conversation"] = json!("conv_a");
        }
        mock.push(Reply::success("muted"));
        t.post(&root, body)
            .header("session_id", "muted")
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let seen = mock.seen.lock();
        let wire = &seen.last().unwrap().body;
        assert!(wire["prompt_cache_options"].is_null());
        assert_eq!(
            wire["input"][1]["content"][0]["prompt_cache_breakpoint"].is_object(),
            mark
        );
    }
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn ws_http_snapshot_keeps_cancelled_and_pending_distinct_from_success() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    for (i, status) in ["cancelled", "in_progress", "queued"]
        .into_iter()
        .enumerate()
    {
        let mut snapshot = json!({"id":"resp_pending","status":status});
        if status == "in_progress" {
            snapshot["output_text"] = json!("片段");
        }
        mock.push(Reply::json(200, snapshot.clone()));
        let events = ws_turn(
            &mut client,
            json!({"model":MODEL,"input":"仅合成","store":false}),
        )
        .await;
        assert_eq!(events[0]["response"], snapshot);
        assert_eq!(events[0]["type"], format!("response.{status}"));
        assert!(!events.iter().any(|e| e["type"] == "response.completed"));
        let rows = t.wait_logs(i + 1).await;
        assert_eq!(rows[0]["upstreamStatus"], 200);
        assert_eq!(rows[0]["attempts"], 1);
        if status == "cancelled" {
            assert_eq!(events.len(), 1);
            assert_eq!(rows[0]["outcome"], "cancelled");
            assert_eq!(rows[0]["statusCode"], 200);
        } else {
            assert_eq!(events.len(), 2);
            assert_eq!(events[1]["error"]["code"], "TRUNCATED");
            assert_eq!(
                events[1]["error"]["message"],
                "上游响应流在完成前中断，本地代理未因此重发请求。"
            );
            assert_eq!(rows[0]["outcome"], "truncated");
            assert_eq!(rows[0]["statusCode"], 502);
            assert!(rows[0]["failureStage"] != "upstream_status");
        }
    }
    assert_eq!(mock.seen.lock().len(), 3);
    drop(client);
    t.core.close().await;
}

#[tokio::test]
async fn cache_affinity_ws_pending_snapshot() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    for status in ["completed", "in_progress", "completed"] {
        mock.push(Reply::json(
            200,
            json!({"id":status,"status":status,"output":[],"usage":{"input_tokens":2048}}),
        ));
        let events = ws_turn(
            &mut client,
            json!({"model":MODEL,"input":"测试","client_metadata":{"session_id":"snap"}}),
        )
        .await;
        if status == "in_progress" {
            // 仍校验原始编号；进行中快照不能合成为完成并写入续接历史。
            assert_eq!(events[0]["response"]["id"], status);
            assert_eq!(events[0]["type"], "response.in_progress");
            assert_eq!(events.last().unwrap()["error"]["code"], "TRUNCATED");
        } else {
            assert_eq!(events.last().unwrap()["response"]["id"], status);
            assert_eq!(events.last().unwrap()["type"], "response.completed");
        }
    }
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 3);
        for request in &seen[1..] {
            assert_eq!(
                request.body["prompt_cache_options"]["comparison_response_id"],
                "completed"
            );
        }
    }
    drop(client);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn cache_affinity_window_boundary_http() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(false).await;
    for (i, (header, meta)) in [
        ("group:0", None),
        ("group:0", None),
        ("group:1", None),
        ("group:1", Some("group:1")),
        ("group:2", Some("group:1")),
        ("group:2", Some("group:2")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut body = cache_input("tools", true);
        body["prompt_cache_key"] = json!("client-group");
        if let Some(value) = meta {
            body["client_metadata"] = json!({"x-codex-window-id":value});
        }
        mock.push(Reply::success(&format!("window-response-{i}")));
        let response = t
            .post(&root, body)
            .header("session_id", "group")
            .header("x-codex-window-id", header)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        response.bytes().await.unwrap();
        let logs = t.wait_logs(i + 1).await;
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), i + 1);
        let sent = &seen[i].body;
        let reuse = matches!(i, 1 | 3);
        let expected = reuse.then(|| format!("window-response-{}", i - 1));
        assert_eq!(seen[i].headers["x-codex-window-id"], header);
        assert_eq!(sent["prompt_cache_key"], "client-group");
        assert_eq!(sent["client_metadata"]["x-codex-window-id"].as_str(), meta);
        assert_eq!(
            sent["prompt_cache_options"]["comparison_response_id"].as_str(),
            expected.as_deref()
        );
        assert_eq!(
            sent["input"][1]["content"][0]["prompt_cache_breakpoint"].is_object(),
            reuse
        );
        if i == 2 {
            assert!(list(&logs[0]["nativeCache"]["signals"]).contains(&json!("compacted")));
        }
        assert_eq!(logs[0]["conversationTag"], logs[i]["conversationTag"]);
        assert!(!logs.to_string().contains("group:"));
    }
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn cache_affinity_ws_switch_without_session_header() {
    for fallback in [false, true] {
        let t = Sandbox::new();
        let mock = Mock::default();
        t.main(&mock.start().await);
        let root = t.start(true).await;
        let mut request = format!("{}{ROUTE}", root.replacen("http:", "ws:", 1))
            .into_client_request()
            .unwrap();
        put_header(request.headers_mut(), "x-codex-turn-state", "state-a");
        put_header(request.headers_mut(), "x-codex-routing-hint", "hint-a");
        let mut client = tokio_tungstenite::connect_async(request).await.unwrap().0;
        for (i, thread) in ["thread_a", "", "thread_a", "thread_b", ""]
            .into_iter()
            .enumerate()
        {
            let id = format!("resp-{i}");
            if fallback {
                mock.push(Reply::success(&id));
            } else {
                mock.ws(WsReply::Events(vec![complete_event(&id)]));
            }
            let mut body = json!({"model":MODEL,"input":"独立请求"});
            if thread.is_empty() {
                body["previous_response_id"] = json!(format!("resp-{}", i - 1));
            } else {
                body["prompt_cache_key"] = json!(thread);
                body["client_metadata"] = json!({"session_id":thread,"thread_id":thread});
            }
            let events = ws_turn(&mut client, body).await;
            assert_eq!(events.last().unwrap()["response"]["id"], id);
        }
        {
            let seen = mock.seen.lock();
            let upgrades = mock.upgrades.lock();
            let frames = mock.frames.lock();
            let headers: Vec<_> = if fallback {
                seen.iter().map(|r| &r.headers).collect()
            } else {
                upgrades.iter().collect()
            };
            let sent: Vec<_> = if fallback {
                seen.iter().map(|r| &r.body).collect()
            } else {
                frames.iter().collect()
            };
            assert_eq!(sent.len(), 5);
            assert_eq!(sent[3]["prompt_cache_key"], "thread_b");
            assert!(sent[3]["prompt_cache_options"]["comparison_response_id"].is_null());
            assert_eq!(sent[4]["previous_response_id"], "resp-3");
            assert_eq!(headers.len(), if fallback { 5 } else { 2 });
            assert_eq!(headers[0]["session_id"], "thread_a");
            assert_eq!(headers[0]["x-codex-turn-state"], "state-a");
            assert_eq!(headers[0]["x-codex-routing-hint"], "hint-a");
            for h in &headers[if fallback { 3 } else { 1 }..] {
                assert_eq!(h["session_id"], "thread_b");
                assert!(!h.contains_key("x-codex-turn-state"));
                assert!(!h.contains_key("x-codex-routing-hint"));
            }
        }
        drop(client);
        stop(&t.core).await.unwrap();
    }
}

#[tokio::test]
async fn cache_affinity_conversation_tags_follow_only_client_and_linked_threads() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    let group = "fixture-shared-session";
    let key = "fixture-shared-cache";
    for thread in ["private-a", "private-b"] {
        mock.push(Reply::success(thread));
        let response = t
            .post(
                &root,
                json!({"model":MODEL,"input":"样本","prompt_cache_key":key}),
            )
            .header("session-id", group)
            .header("thread-id", thread)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        response.bytes().await.unwrap();
    }
    let mut client =
        tokio_tungstenite::connect_async(format!("{}{ROUTE}", root.replacen("http:", "ws:", 1)))
            .await
            .unwrap()
            .0;
    let identity = |thread: &str| json!({"prompt_cache_key":key,"client_metadata":{"session_id":group,"thread_id":thread}});
    for (n, mut body) in [
        identity("private-a"),
        json!({"previous_response_id":"r0"}),
        identity("private-b"),
        json!({"previous_response_id":"r2"}),
        json!({"previous_response_id":"r0"}),
        json!({"client_metadata":{"session_id":group,"thread_id":"private-a","x-codex-window-id":"window-after"}}),
        json!({"previous_response_id":"unowned"}),
        json!({"prompt_cache_key":key}),
        json!({"previous_response_id":"r7"}),
        json!({}),
    ]
    .into_iter()
    .enumerate()
    {
        body["model"] = json!(MODEL);
        body["input"] = json!("样本");
        mock.ws(WsReply::Events(vec![complete_event(&format!("r{n}"))]));
        let result = ws_turn(&mut client, body).await;
        assert_eq!(result[0]["type"], "response.completed");
    }
    let rows = t.wait_logs(12).await;
    let tags: Vec<_> = list(&rows)
        .iter()
        .rev()
        .map(|r| s(r, "conversationTag"))
        .collect();
    let (a, b) = (tags[0], tags[1]);
    assert_eq!((a.len(), b.len()), (12, 12));
    assert_ne!(a, b);
    assert_eq!(tags, [a, b, a, a, b, b, a, a, "", "", "", ""]);
    assert!(list(&rows).iter().all(|r| r["attempts"] == 1));
    for marker in [
        "fixture-shared",
        "private-a",
        "private-b",
        "window-after",
        "unowned",
    ] {
        assert!(!rows.to_string().contains(marker));
    }
    assert_eq!(mock.seen.lock().len(), 2);
    assert_eq!(mock.frames.lock().len(), 10);
    assert_eq!(mock.frames.lock()[4]["previous_response_id"], "r0");
    assert_eq!(mock.frames.lock()[7]["prompt_cache_key"], key);
    drop(client);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn cache_affinity_ws_shared_key_and_abbreviated_prewarm() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    for id in ["resp-a", "resp-a-next", "resp-b"] {
        mock.ws(WsReply::Events(vec![complete_event(id)]));
    }
    let params = |thread: &str| {
        json!({"model":MODEL, "prompt_cache_key":"shared-key","input":"内容",
            "client_metadata":{"session_id":"session-test","thread_id":thread}})
    };
    let mut prewarm = params("a");
    prewarm["generate"] = json!(false);
    let warm = ws_turn(&mut client, prewarm).await;
    let first = ws_turn(
        &mut client,
        json!({"model":MODEL,"input":"首轮",
        "previous_response_id":warm[1]["response"]["id"]}),
    )
    .await;
    assert_eq!(first[0]["response"]["id"], "resp-a");
    let second = ws_turn(
        &mut client,
        json!({"model":MODEL,"input":"简写",
        "previous_response_id":"resp-a","client_metadata":{"session_id":"session-test"}}),
    )
    .await;
    assert_eq!(second[0]["response"]["id"], "resp-a-next");
    assert_eq!(mock.upgrades.lock().len(), 1);
    let next = ws_turn(&mut client, params("b")).await;
    assert_eq!(next[0]["response"]["id"], "resp-b");
    {
        let upgrades = mock.upgrades.lock();
        assert_eq!(upgrades.len(), 2);
        assert!(!upgrades[1].contains_key("x-codex-routing-hint"));
        assert!(!upgrades[1].contains_key("x-codex-turn-state"));
        let frames = mock.frames.lock();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0]["prompt_cache_key"], "shared-key");
        assert!(frames[0]["previous_response_id"].is_null());
        assert_eq!(frames[1]["previous_response_id"], "resp-a");
        assert!(frames[2]["prompt_cache_options"]["comparison_response_id"].is_null());
    }
    let rows = t.wait_logs(3).await;
    assert_eq!(rows[2]["conversationTag"], rows[1]["conversationTag"]);
    assert_ne!(rows[2]["conversationTag"], rows[0]["conversationTag"]);
    drop(client);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn cache_affinity_ws_body_window_and_linked_session() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    let mut client =
        tokio_tungstenite::connect_async(format!("{}{ROUTE}", root.replacen("http:", "ws:", 1)))
            .await
            .unwrap()
            .0;
    for id in ["first", "second", "new-window"] {
        mock.ws(WsReply::Events(vec![complete_event(id)]));
    }
    let warm = ws_turn(
        &mut client,
        json!({"model":MODEL,"input":[],"generate":false}),
    )
    .await;
    let params = |n| {
        json!({"model":MODEL,"input":"内容","client_metadata":{
        "session_id":"group","thread_id":"thread","x-codex-window-id":format!("group:{n}")}})
    };
    let mut first = params(0);
    first["previous_response_id"] = warm[1]["response"]["id"].clone();
    assert_eq!(
        ws_turn(&mut client, first).await[0]["response"]["id"],
        "first"
    );
    let second = ws_turn(
        &mut client,
        json!({"model":MODEL,"input":"简写","previous_response_id":"first",
        "client_metadata":{"thread_id":"thread"}}),
    )
    .await;
    assert_eq!(second[0]["response"]["id"], "second");
    {
        let upgrades = mock.upgrades.lock();
        assert_eq!(upgrades.len(), 2);
        assert_eq!(upgrades[1]["session_id"], "group");
        let frames = mock.frames.lock();
        assert!(frames[0]["previous_response_id"].is_null());
        assert_eq!(frames[1]["previous_response_id"], "first");
        assert_eq!(
            frames[1]["prompt_cache_options"]["comparison_response_id"],
            "first"
        );
    }
    let conflict = ws_turn(
        &mut client,
        json!({"model":MODEL,"input":"另一线程","previous_response_id":"second",
        "client_metadata":{"thread_id":"other"}}),
    )
    .await;
    assert_eq!(conflict[0]["error"]["code"], "previous_response_not_found");
    assert_eq!(
        ws_turn(&mut client, params(1)).await[0]["response"]["id"],
        "new-window"
    );
    {
        let upgrades = mock.upgrades.lock();
        assert_eq!(upgrades.len(), 3);
        for h in &upgrades[1..] {
            assert!(!h.contains_key("x-codex-turn-state"));
            assert!(!h.contains_key("x-codex-window-id"));
        }
        let frames = mock.frames.lock();
        assert_eq!(frames.len(), 3);
        assert!(frames[2]["prompt_cache_options"]["comparison_response_id"].is_null());
    }
    drop(client);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn cache_affinity_ws_key_only_and_long_threads() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    let mut client =
        tokio_tungstenite::connect_async(format!("{}{ROUTE}", root.replacen("http:", "ws:", 1)))
            .await
            .unwrap()
            .0;
    let long = |suffix| {
        json!({"client_metadata":{"session_id":"group",
        "thread_id":format!("{}{suffix}", "x".repeat(8192))}})
    };
    for (i, mut body) in [
        json!({"prompt_cache_key":"key-a"}),
        json!({"previous_response_id":"r0","prompt_cache_key":"key-b"}),
        json!({"prompt_cache_key":"key-b"}),
        long("a"),
        long("b"),
    ]
    .into_iter()
    .enumerate()
    {
        body["model"] = json!(MODEL);
        body["input"] = json!("轮次");
        mock.ws(WsReply::Events(vec![complete_event(&format!("r{i}"))]));
        assert_eq!(
            ws_turn(&mut client, body).await[0]["type"],
            "response.completed"
        );
    }
    {
        let upgrades = mock.upgrades.lock();
        let ids: Vec<_> = upgrades
            .iter()
            .map(|h| header_text(h, "session_id"))
            .collect();
        assert_eq!(ids, ["key-a", "key-b", "group", "group"]);
        let frames = mock.frames.lock();
        assert_eq!(frames.len(), 5);
        assert_eq!(frames[1]["prompt_cache_key"], "key-b");
        assert_eq!(frames[1]["previous_response_id"], "r0");
        assert!(
            frames
                .iter()
                .all(|f| f["prompt_cache_options"]["comparison_response_id"].is_null())
        );
    }
    let rows = t.wait_logs(5).await;
    assert_ne!(rows[0]["conversationTag"], rows[1]["conversationTag"]);
    assert!(
        list(&rows)[2..]
            .iter()
            .all(|r| r["conversationTag"].is_null())
    );
    drop(client);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn cache_affinity_tracking_id_is_part_of_metering_not_the_prefix() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(false).await;
    let output = "本地长返回".repeat(72_000);
    for (i, tracking) in [
        "at_first", "at_next", "at_next", "at_next", "at_next", "at_next",
    ]
    .into_iter()
    .enumerate()
    {
        let mut body = cache_input(tracking, false);
        if i >= 3 {
            // 只改变 id 所在的字段位置；移除后两种清单的顺序仍相同。
            let entry = &mut body["input"][0];
            remove(entry, "id");
            entry["id"] = json!(tracking);
        }
        let input = body["input"].as_array_mut().unwrap();
        input.push(json!({"type":"function_call_output","call_id":"call_test","output":output}));
        if i >= 4 {
            input.push(json!({"role":"user","content":"继续"}));
        }
        let mut reply = completed(&format!("qa_{i}"));
        reply["usage"] = json!({"input_tokens":8403+i,"output_tokens":5});
        mock.push(Reply::json(200, reply));
        let response = t
            .post(&root, body)
            .header("session_id", "local-test")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        response.bytes().await.unwrap();
        let rows = t.wait_logs(i + 1).await;
        let trace = &rows[0]["nativeCache"];
        let signals = list(&trace["signals"]);
        assert_eq!(signals.contains(&json!("metering")), matches!(i, 2 | 5));
        assert!(!signals.iter().any(|s| s == "tools" || s == "prefix"));
        if i > 0 {
            assert_eq!(trace["breakpoint"], "added");
        }
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), i + 1);
        assert_eq!(seen[i].body["input"][0]["id"], tracking);
        assert_eq!(seen[i].body["input"][3]["output"], output);
    }
    let logs = t.logs().to_string();
    for text in ["at_first", "at_next", "本地长返回", "call_test"] {
        assert!(!logs.contains(text));
    }
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn cache_affinity_breakpoints_comparison_pause_and_private_trace() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let p = t.main(&url);
    let root = t.start(false).await;
    let req = |body: Value| {
        t.post(&root, body)
            .header("session_id", "conversation-private")
    };
    let mut second = completed("baseline-2");
    second["prompt_cache_diagnostics"] = json!({"type":"cache_miss","reason":"自由文本绝不记录","cache_missed_tokens":500,"comparison_reusable_tokens":100,"key":TOKEN});
    mock.push(Reply::success("baseline-private"));
    mock.push(Reply::json(200, second));
    mock.push(Reply::json(400,json!({"error":{"code":"invalid_parameter","param":"prompt_cache_options.comparison_response_id","message":"unknown field"}})));
    mock.push(Reply::success("restored"));
    mock.push(Reply::success("paused"));
    for (tracking, extra, expected) in [
        ("alpha", false, "baseline-private"),
        ("beta", true, "baseline-2"),
        ("gamma", true, "restored"),
        ("delta", true, "paused"),
    ] {
        let res = req(cache_input(tracking, extra)).send().await.unwrap();
        assert_eq!(res.json::<Value>().await.unwrap()["id"], expected);
    }
    let rows = t.wait_logs(4).await;
    assert_eq!(rows[3]["nativeCache"]["diagnostic"], "baseline");
    assert_eq!(rows[2]["nativeCache"]["diagnostic"], "sent");
    assert_eq!(rows[2]["nativeCache"]["breakpoint"], "added");
    assert_eq!(rows[2]["nativeCache"]["result"]["reason"], "other");
    assert!(
        !list(&rows[2]["nativeCache"]["signals"])
            .iter()
            .any(|s| s == "tools" || s == "prefix")
    );
    assert_eq!(rows[1]["nativeCache"]["diagnostic"], "rejected");
    assert_eq!(rows[1]["retryEvents"][0]["reason"], "cache");
    assert_eq!(rows[0]["nativeCache"]["diagnostic"], "off");
    let profiles = handle(&t.core, "GET", "/api/proxy/native-cache", json!({}))
        .await
        .unwrap();
    assert_eq!(profiles[0]["diagnostics"], false);
    assert_eq!(profiles[0]["paused"], json!(["diagnostics"]));
    assert!(profiles[0].get("scope").is_none() && profiles[0].get("manual").is_none());
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 5);
        assert_eq!(seen[1].body["input"][0]["id"], "beta");
        assert_eq!(
            seen[1].body["prompt_cache_options"]["comparison_response_id"],
            "baseline-private"
        );
        assert_eq!(
            seen[1].body["input"][1]["content"][0]["prompt_cache_breakpoint"]["mode"],
            "explicit"
        );
        assert!(seen[3].body.get("prompt_cache_options").is_none());
        assert!(
            seen[3].body["input"][1]["content"][0]
                .get("prompt_cache_breakpoint")
                .is_none()
        );
        assert!(seen[4].body.get("prompt_cache_options").is_none());
    }
    for data in [
        TOKEN,
        "baseline-private",
        "自由文本绝不记录",
        "长前缀",
        "conversation-private",
    ] {
        assert!(!rows.to_string().contains(data) && !profiles.to_string().contains(data));
    }
    let manual = handle(
        &t.core,
        "PUT",
        "/api/proxy/native-cache",
        json!({"providerId":p["id"],"model":MODEL,"diagnostics":true,"breakpoints":false}),
    )
    .await
    .unwrap();
    assert_eq!(manual["diagnostics"], true);
    assert_eq!(manual["breakpoints"], false);
    assert!(manual["paused"].is_null());
    assert_eq!(mock.seen.lock().len(), 5);
    stop(&t.core).await.unwrap();
}
#[tokio::test]
async fn cache_sse_only_retries_rejected_automatic_first_event_once() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    let root = t.start(false).await;
    let req = || {
        t.post(&root, cache_input("stable", false))
            .header("session_id", "cache-stream")
    };
    let rejected = event(
        json!({"type":"error","error":{"type":"invalid_request_error","message":"unsupported prompt_cache_breakpoint"}}),
    );
    let first = event(complete_event("first"));
    let last = event(complete_event("second"));
    mock.push(Reply::sse(first.clone()));
    mock.push(Reply::sse(format!(": heartbeat\r\n\r\n{rejected}")));
    mock.push(Reply::sse(last.clone()));
    assert_eq!(req().send().await.unwrap().text().await.unwrap(), first);
    assert_eq!(req().send().await.unwrap().text().await.unwrap(), last);
    let after = event(json!({"type":"response.output_text.delta","delta":"已交付"}))
        + &event(
            json!({"type":"error","error":{"code":"invalid_parameter","message":"unknown comparison_response_id"}}),
        );
    mock.push(Reply::sse(after.clone()));
    assert_eq!(req().send().await.unwrap().text().await.unwrap(), after);
    let logs = t.wait_logs(3).await;
    assert_eq!(logs[1]["retryCount"], 1);
    assert_eq!(logs[1]["nativeCache"]["breakpoint"], "rejected");
    assert_eq!(logs[0]["retryBlocked"], "result");
    assert_eq!(logs[0]["statusCode"], 400);
    assert_eq!(logs[0]["nativeCache"]["diagnostic"], "rejected");
    assert_eq!(mock.seen.lock().len(), 4);
    stop(&t.core).await.unwrap();
}
#[tokio::test]
async fn cache_manual_probe_three_isolated_calls_no_keys_or_inference_logs() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let p = t.main(&url);
    let target = json!({"providerId":p["id"],"model":MODEL});
    let mut compare = completed("probe-2");
    compare["prompt_cache_diagnostics"] = json!({"type":"cache_hit"});
    let mut marker = completed("probe-3");
    marker["usage"]["input_tokens_details"] = json!({"cached_tokens":0,"cache_write_tokens":1536});
    mock.push(Reply::json(200, completed("probe-1")).header("x-codex-turn-state", "probe-turn"));
    mock.push(Reply::sse(event(
        json!({"type":"response.completed","response":compare}),
    )));
    mock.push(Reply::json(200, marker));
    let result = handle(
        &t.core,
        "POST",
        "/api/proxy/native-cache/check",
        target.clone(),
    )
    .await
    .unwrap();
    assert_eq!(result["baseline"]["input"], 2048);
    assert_eq!(result["comparison"]["diagnostic"]["type"], "cache_hit");
    assert_eq!(result["marker"]["written"], 1536);
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].body["store"], false);
        assert_eq!(seen[0].body["stream"], false);
        assert_eq!(
            seen[1].body["prompt_cache_options"]["comparison_response_id"],
            "probe-1"
        );
        assert_eq!(seen[1].headers["x-codex-turn-state"], "probe-turn");
        assert_eq!(seen[0].headers["session_id"], seen[1].headers["session_id"]);
        assert_ne!(seen[0].headers["session_id"], seen[2].headers["session_id"]);
        assert_eq!(seen[2].body["prompt_cache_options"]["mode"], "explicit");
    }
    assert_eq!(t.logs(), json!([]));
    for needle in [TOKEN, "probe-turn", "probe-1", "scope", "缓存兼容性测试"] {
        assert!(!result.to_string().contains(needle));
    }
    t.core
        .db
        .update_provider(s(&p, "id"), &json!({"apiKey":"different-mock"}))
        .unwrap();
    assert_eq!(profile::profiles(&t.core).unwrap(), json!([]));
    mock.push(Reply::json(429, json!({"error":{"message":"拒绝"}})));
    let reject = profile::check(&t.core, target).await.unwrap();
    assert_eq!(reject["baseline"]["problem"], "http");
    assert_eq!(mock.seen.lock().len(), 4);
}
#[test]
fn cache_affinity_key_matrix() {
    // 仅在内存中构造待发副本，不建立外部连接。
    let t = Sandbox::new();
    let p = t.provider(
        "codex",
        OPENAI,
        "https://ai.pukitcore.com/v1",
        TOKEN,
        json!({"phuketGroupId":155}),
        true,
    );
    let key = |sid: &str, tid: &str, meta: Value, patch: Value, group: u64| {
        let mut headers = HeaderMap::new();
        put_header(&mut headers, "session_id", sid);
        put_header(&mut headers, "thread-id", tid);
        let mut body = json!({"model":MODEL,"input":"合成请求","client_metadata":meta});
        body.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        let session = cache::session(&headers, &body);
        let mut monitor = cache::Monitor::new(&t.core, session, true, "codex");
        let mut provider = p.clone();
        provider["phuketGroupId"] = json!(group);
        let mut log = json!({"appType":"codex"});
        let original = body.clone();
        let undo = monitor.prepare(&t.core, &provider, &mut body, &mut log, false, true);
        let result = body["prompt_cache_key"].clone();
        undo.restore(&mut body);
        assert_eq!(body, original);
        result
    };
    let auto = |s, t, meta| key(s, t, meta, json!({}), 155);
    let pair = auto("s", "t", json!({}));
    assert!(pair.as_str().unwrap().starts_with("ps_"));
    assert_eq!(auto("s", "", json!({"thread_id":"t"})), pair);
    assert_eq!(auto("", "t", json!({"session_id":"s"})), pair);
    assert_eq!(
        auto("s", "t", json!({"session_id":"s","thread_id":"t"})),
        pair
    );
    assert_eq!(auto("s", "s", json!({})), auto("s", "", json!({})));
    assert_eq!(
        auto("s", "", json!({})),
        auto("", "", json!({"thread_id":"s"}))
    );
    // 两个独立身份只剩一个时，没有证据表明是同一线程。
    for (sid, tid) in [("s", ""), ("", "t"), ("s", "other"), ("other", "t")] {
        assert_ne!(auto(sid, tid, json!({})), pair);
    }
    assert_ne!(auto("s", "t", json!({"thread_id":"s"})), pair);
    assert!(auto("", "", json!({})).is_null());
    for value in [json!("client"), json!(""), Value::Null] {
        assert_eq!(
            key("s", "t", json!({}), json!({"prompt_cache_key":value}), 155),
            value
        );
    }
    assert!(
        key(
            "s",
            "t",
            json!({}),
            json!({"service_tier":"ultrafast"}),
            155
        )
        .is_null()
    );
    for group in [49, 142, 153, 154] {
        assert!(key("s", "t", json!({}), json!({}), group).is_null());
    }
}

#[test]
fn native_profile_compatibility_and_only_astra_session_scope() {
    let t = Sandbox::new();
    // 此测试只构造请求，不建立外部连接。
    let p = t.provider(
        "codex",
        OPENAI,
        "https://ai.pukitcore.com/v1",
        TOKEN,
        json!({"phuketGroupId":155}),
        true,
    );
    let mut headers = HeaderMap::new();
    put_header(&mut headers, "session_id", "same-user");
    let input = json!({"model":MODEL,"input":"模拟"});
    let plan = t.plan(ROUTE, &input, headers);
    let session = cache::session(&plan.headers, &input);
    let mut trace = metrics::Trace::new(
        &t.core,
        &plan,
        &input,
        session.clone(),
        false,
        Instant::now(),
    );
    let mut a = plan.prepare(0, input.clone()).unwrap();
    trace.select(&plan, 0, &a);
    let patch = transport::prepare_cache(&mut trace, &plan, 0, &mut a, false, true);
    assert_eq!(a.body["client_metadata"]["session_id"], "same-user");
    let key = s(&a.body, "prompt_cache_key").to_owned();
    assert!(key.starts_with("ps_"));
    assert_eq!(trace.log["nativeCache"]["sessionKey"], "added");
    assert_eq!(trace.log["nativeCache"]["diagnostic"], "off");
    patch.restore(&mut a.body);
    assert!(a.body.get("prompt_cache_key").is_none());
    trace.observe(&completed("resp-private"));
    trace.finish(200);
    let mut next = cache::Monitor::new(&t.core, session, true, "codex");
    let mut log = json!({"appType":"codex"});
    let patch = next.prepare(&t.core, &p, &mut a.body, &mut log, false, true);
    assert_eq!(a.body["prompt_cache_key"], key);
    patch.restore(&mut a.body);
    a.body["prompt_cache_key"] = json!("client-owned");
    next.prepare(&t.core, &p, &mut a.body, &mut log, false, true);
    assert_eq!(a.body["prompt_cache_key"], "client-owned");
    assert!(!profile::enabled(
        &p,
        &json!({"baseline":{"cached":2048}}),
        "breakpoints"
    ));
    assert!(!profile::enabled(
        &p,
        &json!({"marker":{"status":200,"input":1536,"written":1536}}),
        "breakpoints"
    ));
    assert!(profile::enabled(
        &p,
        &json!({"marker":{"status":200,"input":2000,"written":1536}}),
        "breakpoints"
    ));
    assert!(!profile::enabled(
        &p,
        &json!({"comparison":{"status":200,"diagnostic":{"type":"unavailable"}}}),
        "diagnostics"
    ));
    assert!(profile::enabled(
        &p,
        &json!({"comparison":{"status":200,"diagnostic":{"type":"cache_hit"}}}),
        "diagnostics"
    ));
    for id in ["gpt-5.6", "gpt-5.10-mini", "gpt-6.3-astra", "gpt-15.1"] {
        assert!(profile::eligible(&p, id));
    }
    for id in [
        "gpt-5.5",
        "gpt-5.6--fast",
        "gpt-6--ultrafast",
        "gpt-5.6evil",
        "claude-sonnet",
    ] {
        assert!(!profile::eligible(&p, id));
    }
    assert!(!t.logs().to_string().contains(&key));
}
#[tokio::test]
async fn ws_cache_rejection_once_and_same_bytes_on_following_turn() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    mock.ws(WsReply::Events(vec![complete_event("baseline")]));
    mock.ws(WsReply::Events(vec![json!({"type":"error","error":{"code":"invalid_parameter","param":"comparison_response_id","message":"not supported"}})]));
    mock.ws(WsReply::Events(vec![complete_event("recovered")]));
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    let input = json!({"model":MODEL,"input":"原始请求"});
    let _ = ws_turn(&mut client, input.clone()).await;
    let result = ws_turn(&mut client, input).await;
    assert_eq!(result[0]["response"]["id"], "recovered");
    let rows = t.wait_logs(2).await;
    assert_eq!(rows[0]["retryEvents"][0]["reason"], "cache");
    {
        let frames = mock.frames.lock();
        assert_eq!(frames.len(), 3);
        assert_eq!(
            frames[1]["prompt_cache_options"]["comparison_response_id"],
            "baseline"
        );
        assert!(frames[2].get("prompt_cache_options").is_none());
        assert_eq!(frames[2]["input"], "原始请求");
    }
    stop(&t.core).await.unwrap();
}

fn claude_stream() -> String {
    [
        json!({"type":"message_start","message":{"id":"msg_1","model":"claude-test","type":"message","role":"assistant","content":[],
            "usage":{"input_tokens":10,"cache_read_input_tokens":7,"cache_creation_input_tokens":3,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"跨协议回复"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
        json!({"type":"message_stop"})
    ].into_iter().map(event).collect()
}

#[tokio::test]
async fn auto_populate_prefers_current_targets_and_forwards_only_to_selected_groups() {
    let t = Sandbox::new();
    let alternate = Mock::default();
    let selected = Mock::default();
    let old = alternate.start().await;
    let url = selected.start().await;
    // 旧供应商建得更早，优先级也更高。模型名不能决定实际要去哪个分组。
    let spare = t.provider(
        "codex",
        OPENAI,
        &old,
        TOKEN,
        json!({"priority":1,"availableModels":["old-only","manual-off"]}),
        false,
    );
    t.provider(
        "claude",
        CLAUDE,
        &old,
        TOKEN,
        json!({"priority":1,"model":"claude-test"}),
        false,
    );
    t.provider(
        "gpt-native",
        OPENAI,
        &old,
        TOKEN,
        json!({"priority":2}),
        true,
    );
    t.provider(
        "deepseek-harness",
        CLAUDE,
        &old,
        TOKEN,
        json!({"priority":2,"model":"claude-test"}),
        true,
    );
    let gpt = t.provider(
        "codex",
        OPENAI,
        &url,
        TOKEN,
        json!({"model":"another","availableModels":[MODEL,"manual-off"]}),
        true,
    );
    let claude = t.provider(
        "claude",
        CLAUDE,
        &url,
        TOKEN,
        json!({"model":"claude-test"}),
        true,
    );
    let disabled = json!({"id":"hold","sourceClient":"claude","enabled":false,"sourceModel":"manual-off","targetProviderId":spare["id"],"targetModel":MODEL});
    t.core.db.set("modelRoutes", &json!([disabled])).unwrap();
    let populate = || t.core.call("POST", "/api/routes/auto-populate", json!({}));
    let result = populate().await.unwrap();
    let root = t.start(false).await;
    selected.push(Reply::success("selected"));
    alternate.push(Reply::success("wrong"));
    for mock in [&selected, &alternate] {
        mock.push(Reply::sse(claude_stream()));
    }
    let first = t.core.client.post(format!("{root}/v1/messages"))
        .json(&json!({"model":MODEL,"max_tokens":128,"messages":[{"role":"user","content":"模拟消息"}]}))
        .send().await.unwrap();
    assert!(first.status().is_success());
    assert_eq!(first.json::<Value>().await.unwrap()["type"], "message");
    let second = t
        .post(
            &root,
            json!({"model":"claude-test","input":"测试消息","stream":true}),
        )
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(second.contains("response.completed"));
    stop(&t.core).await.unwrap();
    assert_eq!(
        alternate.seen.lock().len(),
        0,
        "同名模型被发往了非当前的目标分组"
    );
    {
        let seen = selected.seen.lock();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].path, "/v1/responses");
        assert_eq!(seen[1].path, "/v1/messages");
    }
    let rules = result["rules"].as_array().unwrap();
    let target =
        |name: &str| &rules.iter().find(|r| r["sourceModel"] == name).unwrap()["targetProviderId"];
    assert_eq!(target(MODEL), &gpt["id"]);
    assert_eq!(target("claude-test"), &claude["id"]);
    assert_eq!(target("old-only"), &spare["id"]);
    assert_eq!(rules[0], disabled);
    // 已保存的规则保持固定；后续切换、再次填充都不能改掉显式目标。
    t.core.db.set_current("codex", s(&spare, "id")).unwrap();
    let again = populate().await.unwrap();
    assert_eq!(again["addedCount"], 0);
    assert_eq!(again["rules"], result["rules"]);
}

#[tokio::test]
async fn cross_protocol_real_http_json_sse_and_websocket() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let gpt = t.main(&url);
    let claude = t.provider(
        "claude",
        CLAUDE,
        &url,
        "mock-anthropic",
        json!({"model":"claude-test"}),
        true,
    );
    t.core.db.set("modelRoutes",&json!([
        {"enabled":true,"sourceClient":"codex","sourceModel":"to-claude","targetProviderId":claude["id"],"targetModel":"claude-test"},
        {"enabled":true,"sourceClient":"claude","sourceModel":"to-gpt","targetProviderId":gpt["id"],"targetModel":MODEL}
    ])).unwrap();
    let root = t.start(true).await;
    let claude_body = json!({"model":"to-gpt","system":"规则","max_tokens":128,"messages":[{"role":"user","content":"模拟消息"}]});
    let estimate = t
        .core
        .client
        .post(format!("{root}/v1/messages/count_tokens"))
        .json(&claude_body)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(estimate["input_tokens"].as_u64().unwrap() > 0);
    assert!(mock.seen.lock().is_empty());
    mock.push(Reply::success("converted"));
    let reply = t
        .core
        .client
        .post(format!("{root}/v1/messages"))
        .header("x-claude-code-session-id", "claude-session")
        .json(&claude_body)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(reply["type"], "message");
    assert_eq!(reply["content"][0]["text"], "模拟回复");
    let openai_body =
        json!({"model":"to-claude","instructions":"系统规则","input":"测试消息","stream":true});
    mock.push(Reply::sse(claude_stream()));
    let stream = t
        .post(&root, openai_body.clone())
        .header("session_id", "openai-session")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        stream.contains("event: response.output_text.delta")
            && stream.contains("跨协议回复")
            && stream.contains("event: response.completed")
    );
    mock.push(Reply::sse(claude_stream()));
    let mut client = ws_client(&root, ROUTE).await;
    let events = ws_turn(&mut client, openai_body).await;
    assert_eq!(
        events.last().unwrap()["type"],
        "response.completed",
        "{events:?}"
    );
    assert!(events.iter().any(|v| v["delta"] == "跨协议回复"));
    assert!(mock.upgrades.lock().is_empty());
    let logs = t.wait_logs(4).await;
    assert_eq!(logs[1]["translatedFrom"], OPENAI);
    assert_eq!(logs[1]["inputTokens"], 20);
    assert_eq!(logs[1]["cachedTokens"], 7);
    assert_eq!(logs[0]["fallbackReason"], "protocol");
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].path, "/v1/responses");
        assert_eq!(seen[0].body["prompt_cache_key"], "claude-session");
        assert_eq!(seen[0].body["max_output_tokens"], 128);
        assert_eq!(seen[1].path, "/v1/messages");
        assert_eq!(seen[1].body["model"], "claude-test");
        assert_eq!(seen[1].body["metadata"]["user_id"], "openai-session");
        assert_eq!(
            seen[1].body["system"][0]["cache_control"]["type"],
            "ephemeral"
        );
        assert_eq!(seen[1].headers["x-api-key"], "mock-anthropic");
    }
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn media_routes_dedicated_images_files_and_native_audio_video_preserved() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    t.core
        .db
        .set(
            "imagePrompt",
            &json!({"baseUrl":url,"apiKey":"mock-image","defaultModel":"gpt-image-2"}),
        )
        .unwrap();
    let root = t.start(true).await;
    for path in ["/v1/images/generations", "/v1/images/edits"] {
        mock.push(Reply::json(200, json!({"data":[{"b64_json":"AAECAw=="}]})));
        let reply=t.core.client.post(format!("{root}{path}")).header("authorization","Bearer unwanted")
            .json(&json!({"model":"gpt-image-2","prompt":"模拟图片请求","image":[{"image_url":"data:image/png;base64,AAECAw=="}]})).send().await.unwrap();
        assert_eq!(reply.status(), 200);
        assert_eq!(
            reply.json::<Value>().await.unwrap()["data"][0]["b64_json"],
            "AAECAw=="
        );
    }
    mock.push(Reply::json(200, json!({"data":[]})));
    let files = t
        .core
        .client
        .get(format!("{root}/v1/files"))
        .send()
        .await
        .unwrap();
    assert_eq!(files.status(), 200);
    let _ = files.bytes().await.unwrap();
    mock.push(Reply::raw(
        200,
        "application/octet-stream",
        vec![0, 1, 0, 255, 128],
    ));
    let raw = t
        .core
        .client
        .get(format!("{root}/v1/files/file-test/content"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(raw.as_ref(), &[0u8, 1, 0, 255, 128]);
    let parts = json!([{"type":"input_audio","file_id":"file-audio"},{"type":"input_video_reference","execution":"server","file_id":"file-video"}]);
    let original = json!({"model":MODEL,"tools":[{"type":"video_read","execution":"server"}],"input":[{"role":"user","content":parts}]});
    mock.push(Reply::json(400,json!({"error":{"code":"invalid_value","message":"Audio input is not supported by this model."}})));
    let res = t.post(&root, original.clone()).send().await.unwrap();
    assert_eq!(res.status(), 400);
    let _ = res.bytes().await.unwrap();
    mock.ws(WsReply::Events(vec![complete_event("video-ok")]));
    let mut client = ws_client(&root, ROUTE).await;
    let result = ws_turn(&mut client, original).await;
    assert_eq!(result[0]["response"]["id"], "video-ok");
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 5);
        assert_eq!(seen[0].headers["authorization"], "Bearer mock-image");
        assert_eq!(seen[1].headers["authorization"], "Bearer mock-image");
        assert_eq!(seen[2].headers["authorization"], format!("Bearer {TOKEN}"));
        assert_eq!(seen[4].body["input"][0]["content"], parts);
        assert_eq!(mock.frames.lock()[0]["input"][0]["content"], parts);
    }
    let logs = t.wait_logs(6).await;
    assert!(!logs.to_string().contains("模拟图片请求") && !logs.to_string().contains("file-audio"));
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn native_audio_local_attachment_and_denied_directory() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    let pcm = t.core.home.join("test.pcm");
    std::fs::write(&pcm, [0u8, 1, 2, 3]).unwrap();
    let root = t.start(true).await;
    let request = json!({"model":MODEL,"input":format!("# Files mentioned by the user:\n\n## 附件: {}\n\n## My request:\n分析附件",pcm.display().to_string().replace('\\',"/"))});
    mock.push(Reply::success("audio"));
    let res = t.post(&root, request.clone()).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let _ = res.bytes().await.unwrap();
    assert!(
        mock.seen.lock()[0]
            .body
            .to_string()
            .contains("data:audio/pcm;base64,AAECAw==")
    );
    t.cfg(json!({"mediaAllowedRoots":[t.core.data]}));
    let res = t
        .post(&root, request)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(res["error"]["code"], "MEDIA_NOT_AUTHORIZED");
    assert_eq!(mock.seen.lock().len(), 1);
    let logs = t.wait_logs(2).await;
    assert!(!logs.to_string().contains("test.pcm") && !logs.to_string().contains("AAECAw=="));
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn ws_http_fallback_on_non101_preserves_bytes_and_prevents_unsafe_rejection() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    let root = t.start(true).await;
    mock.push(Reply::json(502,json!({"error":{"code":"bad_gateway","message":format!("模拟 {TOKEN}")},"usage":{"input_tokens":5}})));
    mock.push(Reply::sse(event(complete_event("valid"))));
    let mut client = ws_client(&root, ROUTE).await;
    let input = json!({"model":MODEL,"input":"模拟推理"});
    let failed = ws_turn(&mut client, input.clone()).await;
    assert_eq!(failed[0]["status"], 502);
    assert!(!failed[0].to_string().contains(TOKEN));
    assert_eq!(mock.seen.lock().len(), 1);
    let res = ws_turn(&mut client, input).await;
    assert_eq!(res[0]["response"]["id"], "valid");
    assert_eq!(mock.upgrades.lock().len(), 1);
    let rows = t.wait_logs(2).await;
    assert_eq!(rows[1]["retryBlocked"], "result");
    assert_eq!(rows[0]["fallbackReason"], "ws_unavailable");
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn real_video_callback_keeps_rounds_scoped_and_hidden() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let p = t.main(&url);
    let mut ffmpeg = std::env::var_os("PHUKET_FFMPEG_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .map(|dir| dir.join("vendor/ffmpeg/win-x64"))
                .find(|dir| dir.is_dir())
        })
        .expect("缺少隔离测试所需的 FFmpeg 工具目录");
    ffmpeg.push(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX));
    let video = t.core.home.join("原生客户端回调.mp4");
    let mut command = std::process::Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    assert!(
        command
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=96x64:rate=4:duration=1",
                "-c:v",
                "libx264",
                "-threads",
                "1",
                "-pix_fmt",
                "yuv420p"
            ])
            .arg(&video)
            .status()
            .unwrap()
            .success()
    );
    let request = json!({"model":MODEL,"store":false,"stream":true,
        "input":format!("# Files mentioned by the user:\n\n## 附件: {}\n\n## My request:\n读取附件",video.display().to_string().replace('\\',"/"))});
    let mut normalized = request.clone();
    let scope = crate::media::prepare_scoped(&t.core, &p, &mut normalized, None)
        .await
        .unwrap();
    assert!(!scope.is_empty());
    let reference = list(&normalized["input"])
        .iter()
        .flat_map(|item| list(&item["content"]))
        .find(|part| part["type"] == "input_video_reference")
        .unwrap();
    let id = s(reference, "video_id");
    assert!(!id.is_empty());
    let call =
        json!({"type":"video_metadata_call","execution":"client","video_id":id,"call_id":"tool-1"});
    let done = json!({"type":"response.output_item.done","item":call});
    let intermediate = json!({"type":"response.completed","response":{"id":"hidden","output":[],"status":"completed"}});
    let final_event = complete_event("visible");
    let root = t.start(true).await;
    mock.push(Reply::sse(
        event(done.clone()) + &event(intermediate.clone()),
    ));
    mock.push(Reply::sse(event(final_event.clone())));
    let response = t
        .post(&root, request.clone())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(response, event(final_event));
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 2);
        let tool = list(&seen[1].body["input"]).last().unwrap();
        assert_eq!(tool["type"], "video_metadata_call_output");
        assert_eq!(tool["output"]["width"], 96);
        assert_eq!(tool["output"]["height"], 64);
    }
    mock.ws(WsReply::Events(vec![done.clone(), intermediate.clone()]));
    mock.ws(WsReply::Events(vec![complete_event("final-ws")]));
    mock.ws(WsReply::Events(vec![done.clone(), intermediate.clone()]));
    mock.ws(WsReply::Events(vec![complete_event("continuation-ws")]));
    let mut client = ws_client(&root, ROUTE).await;
    let events = ws_turn(&mut client, request.clone()).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["response"]["id"], "final-ws", "{events:?}");
    let next = ws_turn(
        &mut client,
        json!({"model":MODEL,"previous_response_id":"final-ws","input":"继续"}),
    )
    .await;
    assert_eq!(next[0]["response"]["id"], "continuation-ws");
    {
        let frames = mock.frames.lock();
        assert_eq!(frames.len(), 4);
        assert_eq!(
            list(&frames[1]["input"]).last().unwrap()["output"]["width"],
            96
        );
        assert_eq!(frames[3]["previous_response_id"], "hidden");
        assert_eq!(frames[3]["input"][0]["output"]["height"], 64);
    }
    mock.push(Reply::sse(event(done) + &event(intermediate)));
    mock.push(Reply::json(
        502,
        json!({"error":{"message":"回调之后上游拒绝"}}),
    ));
    let res = t.post(&root, request).send().await.unwrap();
    assert_eq!(res.status(), 502);
    let _ = res.bytes().await.unwrap();
    assert_eq!(mock.seen.lock().len(), 4);
    let rows = t.wait_logs(4).await;
    assert_eq!(rows[0]["attempts"], 2);
    assert_eq!(rows[0]["retryBlocked"], "result");
    assert!(!rows.to_string().contains("原生客户端回调") && !rows.to_string().contains(id));
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn large_payload_and_stream_terminal_are_bounded_and_preserved() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    let root = t.start(true).await;
    let text = "原始大请求".repeat(70000);
    let prompt = json!({"input":text,"model":MODEL});
    let final_frame = event(
        json!({"type":"response.completed","response":{"id":"ok","output_text":"文本".repeat(80000)}}),
    );
    mock.push(Reply::sse(final_frame.clone()));
    let res = t.post(&root, prompt.clone()).send().await.unwrap();
    assert_eq!(res.text().await.unwrap(), final_frame);
    assert_eq!(mock.seen.lock()[0].body["input"], text);
    let logs = t.wait_logs(1).await;
    assert_eq!(logs[0]["outcome"], "completed");
    assert!(logs[0]["inputTokens"].is_null());
    mock.ws(WsReply::Events(vec![complete_event("large-ok")]));
    let mut client = ws_client(&root, ROUTE).await;
    let replies = ws_turn(&mut client, prompt).await;
    assert_eq!(replies.last().unwrap()["response"]["id"], "large-ok");
    assert_eq!(mock.frames.lock()[0]["input"], text);
    stop(&t.core).await.unwrap();
}
#[tokio::test]
async fn translated_stream_incomplete_returns_failure_and_correct_log() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let claude = t.provider(
        "claude",
        CLAUDE,
        &url,
        "mock-claude",
        json!({"model":"claude-test"}),
        true,
    );
    t.core.db.set("modelRoutes",&json!([{"enabled":true,"sourceClient":"codex","sourceModel":"needs-claude","targetProviderId":claude["id"],"targetModel":"claude-test"}])).unwrap();
    let root = t.start(false).await;
    let stream = event(
        json!({"type":"message_start","message":{"id":"msg","type":"message","usage":{"input_tokens":1}}}),
    );
    mock.push(Reply::sse(stream));
    let res = t
        .post(
            &root,
            json!({"model":"needs-claude","input":"模拟","stream":true}),
        )
        .send()
        .await
        .unwrap();
    let body = res.text().await.unwrap();
    assert!(body.contains("response.failed"));
    let rows = t.wait_logs(1).await;
    assert_eq!(rows[0]["outcome"], "truncated");
    assert_eq!(rows[0]["statusCode"], 502);
    assert_eq!(mock.seen.lock().len(), 1);
    stop(&t.core).await.unwrap();
}
#[tokio::test]
async fn http_models_native_and_harness_real_wire() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    t.provider(
        DSH,
        GOOGLE,
        &url,
        "mock-dsh",
        json!({"model":"gemini-test"}),
        true,
    );
    let root = t.start(false).await;
    mock.push(Reply::json(
        200,
        json!({"data":[{"id":"server-model","owned_by":"upstream"}]}),
    ));
    let models = t
        .core
        .client
        .get(format!("{root}/v1/models?api_key=bad&after=foo"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(models["first_id"], "server-model");
    assert_eq!(models["data"][0]["owned_by"], "upstream");
    assert!(list(&models["data"]).iter().any(|m| m["id"] == MODEL));
    mock.push(Reply::json(
        200,
        json!({"models":[{"name":"models/official"}]}),
    ));
    let models = t
        .core
        .client
        .get(format!("{root}/deepseek-harness/v1/models?key=drop"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["id"], "official");
    mock.push(Reply::sse(event(json!({"candidates":[{"content":{"parts":[{"text":"内容"}]}}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":2}}))));
    let path = "/deepseek-harness/v1beta/models/gemini-test:streamGenerateContent?key=skip&alt=sse";
    let res = t
        .core
        .client
        .post(format!("{root}{path}"))
        .json(&json!({"contents":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let _ = res.bytes().await.unwrap();
    {
        let seen = mock.seen.lock();
        assert_eq!(seen[0].path, "/v1/models?after=foo");
        assert_eq!(seen[1].path, "/v1beta/models");
        assert_eq!(
            seen[2].path,
            "/v1beta/models/gemini-test:streamGenerateContent?alt=sse"
        );
        assert_eq!(seen[2].headers["x-goog-api-key"], "mock-dsh");
        assert_eq!(seen[2].body, json!({"contents":[]}));
    }
    let rows = t.wait_logs(3).await;
    assert_eq!(rows[0]["appType"], DSH);
    assert_eq!(rows[0]["inputTokens"], 5);
    stop(&t.core).await.unwrap();
}

// 通过真正的 HTTP/1.1 连接收完最后一块。已知长度时，下游不必再轮询一次 EOF。
#[tokio::test]
async fn preview_files_complete_on_last_frame_and_stay_out_of_model_usage() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(false).await;
    let mut count = 0;
    for path in ["/v1/files", "/v1/files/file_trial/content"] {
        for fixed in [true, false] {
            for size in [0usize, 66, 16_384] {
                let expected = vec![b'a'; size];
                let payload = if fixed {
                    Body::from(expected.clone())
                } else {
                    let data = expected.clone();
                    Body::from_stream(stream::iter(
                        data.chunks(32)
                            .map(|c| Ok::<_, std::io::Error>(Bytes::copy_from_slice(c)))
                            .collect::<Vec<_>>(),
                    ))
                };
                mock.push(Reply::raw(200, "application/octet-stream", payload));
                let result = t
                    .core
                    .client
                    .get(format!("{root}{path}"))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(result.status(), 200);
                if fixed {
                    assert_eq!(result.content_length(), Some(size as u64));
                }
                assert_eq!(result.bytes().await.unwrap().as_ref(), expected);
                count += 1;
                let logs = t.wait_logs(count).await;
                assert_eq!(logs[0]["statusCode"], 200, "定长={fixed}，字节={size}");
            }
        }
    }
    assert_eq!(mock.seen.lock().len(), count);
    assert!(
        list(&t.logs())
            .iter()
            .all(|log| log["inference"] == false && log["outcome"] == "completed")
    );
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn preview_ws_client_close_acknowledged_once_even_without_code() {
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    for frame in [
        Some(CloseFrame {
            code: CloseCode::Normal,
            reason: "已完成".into(),
        }),
        None,
        Some(CloseFrame {
            code: CloseCode::Away,
            reason: "结束本轮".into(),
        }),
    ] {
        mock.ws(WsReply::Events(vec![complete_event("结束")]));
        let mut ws = ws_client(&root, ROUTE).await;
        let events = ws_turn(&mut ws, json!({"model":MODEL,"input":"结束测试"})).await;
        assert_eq!(events.last().unwrap()["type"], "response.completed");
        ws.close(frame.clone()).await.unwrap();
        let close = timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(close, ClientMessage::Close(frame));
        assert!(
            timeout(Duration::from_secs(2), ws.next())
                .await
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(mock.frames.lock().len(), 3);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn preview_ws_close_during_generation_cancels_instead_of_replaying() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    mock.ws(WsReply::Silent);
    let mut client = ws_client(&root, ROUTE).await;
    ws_write(
        &mut client,
        json!({"type":"response.create","model":MODEL,"input":"关闭测试"}),
    )
    .await;
    timeout(Duration::from_secs(2), async {
        while mock.frames.lock().is_empty() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    client.close(None).await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(2), client.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        ClientMessage::Close(None)
    );
    assert_eq!(t.wait_logs(1).await[0]["statusCode"], 499);
    assert_eq!(mock.frames.lock().len(), 1);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn preview_restoring_provider_updates_forwarding_even_for_identical_model_names() {
    let t = Sandbox::new();
    let first = Mock::default();
    let second = Mock::default();
    let a = t.main(&first.start().await);
    let b = t.provider(
        "codex",
        OPENAI,
        &second.start().await,
        TOKEN,
        json!({"name":"二号"}),
        false,
    );
    let root = t.start(false).await;
    let activate =
        |p: &Value| async_call(&t.core, format!("/api/providers/{}/activate", s(p, "id")));
    async fn async_call(c: &Core, url: String) -> Value {
        c.call("POST", &url, json!({})).await.unwrap()
    }
    activate(&a).await;
    let before = activate(&b).await;
    second.push(Reply::success("B"));
    first.push(Reply::success("A"));
    for expected in ["B", "A"] {
        if expected == "A" {
            let backup = s(&before["system"], "backupId");
            async_call(&t.core, format!("/api/backups/{backup}/restore")).await;
        }
        let data = t
            .post(&root, json!({"model":MODEL,"input":"同名模型选路"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(data["id"], expected);
    }
    assert_eq!(first.seen.lock().len(), 1);
    assert_eq!(second.seen.lock().len(), 1);
    assert_eq!(t.core.db.current("codex").unwrap().unwrap()["id"], a["id"]);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn review_route_conflict_before_writing_or_syncing_and_reject_stale_decisions() {
    let t = Sandbox::new();
    let old = t.provider(
        "codex",
        OPENAI,
        "http://127.0.0.1:10501/v1",
        TOKEN,
        json!({"name":"优先级靠前","priority":1}),
        false,
    );
    let new = t.provider(
        "codex",
        OPENAI,
        "http://127.0.0.1:10502/v1",
        TOKEN,
        json!({"name":"当前分组","priority":100}),
        true,
    );
    let claude = t.provider(
        "claude",
        CLAUDE,
        "http://127.0.0.1:10503",
        TOKEN,
        json!({"model":"claude-review"}),
        true,
    );
    let db = &t.core.db;
    let draft = || {
        let source = db.snapshot().unwrap();
        let views = source
            .iter()
            .map(crate::db::provider_view)
            .collect::<Vec<_>>();
        let plan = crate::api::fill_plan(&views, &[], "all").unwrap();
        let choices = plan
            .items
            .iter()
            .map(|r| views[r.targets[0]]["id"].clone())
            .collect::<Vec<_>>();
        json!({"version":plan.version,"choices":choices})
    };
    let apply = |data| t.core.call("POST", "/api/desktop/routes/apply", data);
    let mut data = draft();
    let ordered = data["choices"].as_array().unwrap();
    let gpt_i = ordered.iter().position(|id| *id == new["id"]).unwrap();
    let reverse_i = ordered.iter().position(|id| *id == claude["id"]).unwrap();
    assert_eq!(ordered.len(), 2);
    data["choices"][gpt_i] = claude["id"].clone();
    assert_eq!(apply(data.clone()).await.unwrap_err().status, 409);
    assert_eq!(db.get("modelRoutes").unwrap(), json!([]));
    data["choices"][gpt_i] = old["id"].clone();
    db.set_current("codex", s(&old, "id")).unwrap();
    assert_eq!(apply(data.clone()).await.unwrap_err().status, 409);
    assert_eq!(db.get("modelRoutes").unwrap(), json!([]));
    db.set_current("codex", s(&new, "id")).unwrap();
    let mut data = draft();
    data["choices"][gpt_i] = old["id"].clone();
    data["choices"][reverse_i] = json!("");
    assert_eq!(apply(data).await.unwrap()["addedCount"], 1);
    let saved = db.get("modelRoutes").unwrap();
    assert_eq!(saved[0]["targetProviderId"], old["id"]);
    assert_eq!(saved[0]["sourceClient"], "claude");
    db.set("modelRoutes", &json!([])).unwrap();
    db.set("proxyTakeover", &json!({"codex":true})).unwrap();
    let catalog = t.core.home.join(".codex/phuket-switch-model-catalog.json");
    std::fs::create_dir_all(catalog.parent().unwrap()).unwrap();
    std::fs::write(&catalog, "{").unwrap();
    let mut with_sync = draft();
    with_sync["syncCodexCatalog"] = json!(true);
    assert!(apply(with_sync.clone()).await.is_err());
    assert_eq!(db.get("modelRoutes").unwrap(), json!([]));
    assert_eq!(std::fs::read_to_string(&catalog).unwrap(), "{");
    std::fs::write(&catalog, r#"{"models":[]}"#).unwrap();
    let done = apply(with_sync).await.unwrap();
    assert_eq!(done["addedCount"], 2);
    assert!(
        std::fs::read_to_string(catalog)
            .unwrap()
            .contains("claude-review")
    );
    assert_eq!(db.get("modelRoutes").unwrap(), done["rules"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_and_inference_finish_while_an_external_writer_holds_sqlite() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(false).await;
    let hold = rusqlite::Connection::open(t.core.data.join("phuket-switch.db")).unwrap();
    hold.execute_batch("BEGIN IMMEDIATE;").unwrap();
    // SQLite 锁由独立连接持有；收到完整响应之后才会主动解除，不能在响应路径上等写锁。
    let result = timeout(Duration::from_secs(2), async {
        for fixed in [true, false] {
            let payload = if fixed {
                Body::from("文件内容")
            } else {
                Body::from_stream(stream::iter([Ok::<_, std::io::Error>("文件"), Ok("内容")]))
            };
            mock.push(Reply::raw(200, "application/octet-stream", payload));
            let response = t
                .core
                .client
                .get(format!("{root}/v1/files/file_local/content"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            assert_eq!(
                response.bytes().await.unwrap().as_ref(),
                "文件内容".as_bytes()
            );
        }
        mock.push(Reply::success("response"));
        let reply = t
            .post(
                &root,
                json!({"model":MODEL,"input":"本机模拟锁等待","stream":false}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 200);
        assert_eq!(reply.json::<Value>().await.unwrap()["id"], "response");
        assert_eq!(t.core.proxy_status().unwrap()["running"], true);
        let logs = t.wait_logs(3).await;
        assert_eq!(logs[0]["model"], MODEL);
        assert_eq!(logs[1]["fileAction"], "content");
        assert_eq!(logs[2]["fileAction"], "content");
        assert!(!logs.to_string().contains("本机模拟锁等待"));
    })
    .await;
    hold.execute_batch("ROLLBACK;").unwrap();
    result.expect("文件、推理响应或读日志被 SQLite 写锁阻塞");
    t.core.close().await;
    assert_eq!(mock.seen.lock().len(), 3);
    assert_eq!(
        hold.query_row::<i64, _, _>("SELECT COUNT(*) FROM proxy_logs", [], |row| row.get(0))
            .unwrap(),
        3
    );
}

mod cache_receipt;
#[path = "vip_astra_tests.rs"]
mod vip_astra_tests;
