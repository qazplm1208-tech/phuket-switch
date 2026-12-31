use super::*;

#[test]
fn model_ranking_respects_versions_variants_and_protocols() {
    let names: Vec<String> = [
        "gpt-5.9",
        "gpt-5.10",
        "gpt-5.10-astra",
        "gpt-5.10-terra",
        "gpt-5.10",
        "gpt-5.10-20251001",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(
        models::sorted(names.clone()),
        [
            "gpt-5.10-astra",
            "gpt-5.10-terra",
            "gpt-5.10-20251001",
            "gpt-5.10",
            "gpt-5.9"
        ]
    );
    assert_eq!(
        models::recommended(&names, "openai-responses").as_deref(),
        Some("gpt-5.10-astra")
    );
    let gemini = vec![
        "gemini-4-flash".to_owned(),
        "gemini-4-pro".to_owned(),
        "gemini-5-lite".to_owned(),
    ];
    assert_eq!(
        models::recommended(&gemini, "gemini-native").as_deref(),
        Some("gemini-4-pro")
    );
    assert_eq!(models::claude_map(&gemini)["haiku"], "gemini-4-flash");
}

#[test]
fn reject_ambiguous_targets_and_bad_query_names() {
    for target in [
        "http://u:p@demo.invalid",
        "https://@demo.invalid",
        "http:///invalid",
        "http://demo.invalid?a",
        "https://demo.invalid#x",
        "http://demo.invalid/../v1",
        "https://demo.invalid/%2e%2e/v1",
        "https://demo.invalid/\\test",
        "file:///test",
        "https://demo.invalid/a%2Fb",
    ] {
        assert!(http::checked_base(target).is_err());
    }
    for route in [
        "../auth/me",
        "/usage",
        "usage?key=x",
        "example.invalid",
        "auth//me",
        "usage/%2e%2e",
        "http://example.invalid",
    ] {
        assert!(http::validate_route("GET", route, &json!({})).is_err());
    }
    assert!(http::validate_route("GET", "usage", &json!({"access_token":"模拟值"})).is_err());
}

use axum::{
    Json, Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use parking_lot::Mutex;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Notify;

#[derive(Clone)]
struct Call {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Value,
}

impl Call {
    fn path(&self) -> &str {
        self.uri.path()
    }
    fn bearer(&self) -> &str {
        self.headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    }
}

struct Reply {
    response: Response,
    wait: Option<Arc<Notify>>,
}

impl Reply {
    fn raw(status: u16, value: Value) -> Self {
        Self {
            response: (StatusCode::from_u16(status).unwrap(), Json(value)).into_response(),
            wait: None,
        }
    }
    fn data(value: Value) -> Self {
        Self::raw(200, json!({"code":0,"data":value}))
    }
    fn delayed(mut self, signal: Arc<Notify>) -> Self {
        self.wait = Some(signal);
        self
    }
    fn header(mut self, k: &'static str, v: &str) -> Self {
        self.response.headers_mut().insert(k, v.parse().unwrap());
        self
    }
}

struct Fixture {
    core: Core,
    calls: Arc<Mutex<Vec<Call>>>,
    listener: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.core.shutdown.cancel();
        self.listener.abort();
    }
}

impl Fixture {
    async fn new(router: impl Fn(&Call) -> Reply + Send + Sync + 'static) -> Self {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let root = if dir.ends_with("native") {
            dir.parent().unwrap().join(".desktop/native")
        } else {
            dir.to_path_buf()
        };
        std::fs::create_dir_all(&root).unwrap();
        let dir = tempfile::tempdir_in(root).unwrap();
        let mut core = Core::isolated(dir.path()).unwrap();
        core.client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        core.base_url = format!("http://{}", socket.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let captured = calls.clone();
        let router = Arc::new(router);
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let router = router.clone();
                let captured = captured.clone();
                async move {
                    let call = Call {
                        method,
                        uri,
                        headers,
                        body: serde_json::from_slice(&body).unwrap_or_default(),
                    };
                    captured.lock().push(call.clone());
                    let reply = router(&call);
                    if let Some(signal) = reply.wait {
                        signal.notified().await;
                    }
                    reply.response
                }
            },
        );
        let listener = tokio::spawn(async move {
            axum::serve(socket, app).await.unwrap();
        });
        Self {
            core,
            calls,
            listener,
            _dir: dir,
        }
    }
    fn seed(&self, refresh: bool, expired: bool) {
        let mut data = json!({"token":"sample-user-access","account":{"id":9,"email":"user@example.test","allowed_groups":null}});
        if refresh {
            data["refreshToken"] = json!("sample-rotation-only");
        }
        if expired {
            data["expiresAt"] = json!(0);
        }
        self.core.db.set("phuketSession", &data).unwrap();
    }
    fn count(&self, path: &str) -> usize {
        self.calls
            .lock()
            .iter()
            .filter(|c| c.path() == path)
            .count()
    }
    async fn api(&self, method: &str, path: &str, body: Value) -> Value {
        handle(&self.core, method, path, body).await.unwrap()
    }
    async fn get(&self, path: &str) -> Value {
        self.api("GET", path, json!({})).await
    }
    async fn status_error(&self, method: &str, path: &str, body: Value, status: u16) -> Error {
        let e = handle(&self.core, method, path, body).await.unwrap_err();
        assert_eq!(e.status, status, "接口 {path} 状态不符：{e}");
        e
    }
    fn provider(&self, app: &str, base: &str, model: Option<&str>) -> Value {
        self.core.db.create_provider(&json!({"name":app,"appType":app,"protocol":crate::protocol_for(app),
            "baseUrl":format!("{}{base}",self.core.base_url),"apiKey":"sample-provider-credential","model":model})).unwrap()
    }
}

fn no_secrets(value: &Value) {
    let s = value.to_string();
    for sample in [
        "sample-user-access",
        "sample-rotation-only",
        "sample-rotated-access",
        "sample-provider-credential",
        "sample-secret-field",
        "sample-new-password",
        "sample-redemption-code",
        "sample-session-cookie",
    ] {
        assert!(!s.contains(sample), "结果包含不应返回的敏感字段");
    }
}

#[tokio::test]
async fn password_and_two_factor_preserve_session_privacy() {
    let f = Fixture::new(|c| match c.path() {
        "/api/v1/auth/login" => Reply::data(json!({"requires_2fa":true,"temp_token":"fixture-challenge","user_email_masked":"u***@example.test"})),
        "/api/v1/auth/login/2fa" if c.body["totp_code"] == "000000" =>
            Reply::raw(200,json!({"code":"invalid_totp","message":"fixture-challenge 000000"})),
        "/api/v1/auth/login/2fa" => Reply::data(json!({"accessToken":"sample-user-access","refreshToken":"sample-rotation-only","expiresIn":"120.9"})),
        "/api/v1/user/agreement" => Reply::data(json!({"required":false})),
        "/api/v1/auth/me" => Reply::data(json!({"id":9,"email":"user@example.test","credits":"12.5",
            "token":"sample-user-access","password":"sample-new-password","refreshToken":"sample-rotation-only"})),
        _ => Reply::raw(404,json!({})),
    }).await;
    let pending = f
        .api(
            "POST",
            "/api/phuket/login",
            json!({"email":"\u{3000}u\u{200b}ser＠example.test ",
        "password":"  sample-new-password  \r\n"}),
        )
        .await;
    assert_eq!(pending["tempToken"], "fixture-challenge");
    assert_eq!(pending["requires2fa"], true);
    assert_eq!(f.get("/api/phuket/status").await["authenticated"], false);
    let bad = f
        .status_error(
            "POST",
            "/api/phuket/login",
            json!({"tempToken":"fixture-challenge","totpCode":"000000"}),
            401,
        )
        .await;
    assert!(
        bad.message.contains("动态验证码")
            && !bad.message.contains("000000")
            && !bad.message.contains("fixture-challenge")
    );
    let before = chrono::Utc::now().timestamp_millis();
    let result = f
        .api(
            "POST",
            "/api/phuket/login",
            json!({"tempToken":"fixture-challenge","totpCode":"012345"}),
        )
        .await;
    assert_eq!(result["account"]["balance"], 12.5);
    assert_eq!(result["authenticated"], true);
    no_secrets(&result);
    no_secrets(&f.get("/api/phuket/status").await);
    let saved = f.core.db.get("phuketSession").unwrap();
    assert!(saved["expiresAt"].as_i64().unwrap() >= before + 120_000);
    assert!(!saved.to_string().contains("sample-new-password"));
    let mut calls = f.calls.lock().clone();
    let probe = calls.remove(0);
    assert!(
        probe.method == Method::GET
            && probe.path() == "/api/status"
            && probe.bearer().is_empty()
            && probe.body.is_null()
            && probe.uri.query().is_none()
            && !probe.headers.contains_key("cookie")
    );
    assert_eq!(
        calls[0].body,
        json!({"email":"user@example.test","password":"  sample-new-password  "})
    );
    assert_eq!(calls[0].headers["accept-language"], "zh-CN");
    assert_eq!(calls[0].headers["user-agent"], http::agent());
    assert_eq!(
        calls[2].body,
        json!({"temp_token":"fixture-challenge","totp_code":"012345"})
    );
    for call in &calls[3..] {
        assert_eq!(call.bearer(), "Bearer sample-user-access");
        assert_eq!(call.headers["x-user-ui-request"], "1");
        assert_eq!(call.uri.query(), None);
    }
    assert!(
        f.api("POST", "/api/phuket/logout", Value::Null)
            .await
            .is_null()
    );
    assert!(f.core.db.get("phuketSession").unwrap().is_null());
}

#[tokio::test]
async fn token_normalization_cookie_and_auth_validation() {
    let f = Fixture::new(|c| match c.path() {
        "/api/v1/auth/login" => Reply::raw(204, Value::Null).header(
            "set-cookie",
            "session=sample-session-cookie; HttpOnly; Secure",
        ),
        "/api/v1/user/agreement" => Reply::data(json!({"required":false})),
        "/api/v1/auth/me" => Reply::data(json!({"id":9,"username":"mock","quota":"8"})),
        "/api/v1/keys" => Reply::raw(401, json!({"message":"sample-session-cookie"})),
        _ => Reply::raw(404, json!({})),
    })
    .await;
    for req in [
        json!({"token":"auth_token=\"Bearer sk-invalid\""}),
        json!({"token":"ok","refreshToken":"bad\nvalue"}),
        json!({"token":"ok","password":"not-alone"}),
        json!({"email":"u@example.test","password":"sample-new-password","token":"sample-user-access"}),
        json!({"tempToken":"abc","totpCode":"1234"}),
        json!({"token":"ok","baseUrl":"http://other.invalid"}),
        json!({"email":"u@example.test","password":"sample-new-password","refreshToken":"sample-rotation-only"}),
    ] {
        f.status_error("POST", "/api/phuket/login", req, 400).await;
    }
    assert!(f.calls.lock().is_empty());
    let response = f
        .api(
            "POST",
            "/api/phuket/login",
            json!({"token":"\u{feff}access_token='Bearer sample-user-\u{200b}access'\r\n",
        "refreshToken":"sample-rotation-only"}),
        )
        .await;
    no_secrets(&response);
    assert_eq!(response["account"]["balance"], 8);
    assert!(f.calls.lock().iter().all(|c| if c.path() == "/api/status" {
        c.method == Method::GET && c.bearer().is_empty() && c.body.is_null()
    } else {
        c.bearer() == "Bearer sample-user-access"
    }));
    let cookie = f
        .api(
            "POST",
            "/api/phuket/login",
            json!({"email":"u@example.test","password":"ok"}),
        )
        .await;
    no_secrets(&cookie);
    let last = f.calls.lock().last().unwrap().clone();
    assert_eq!(last.bearer(), "");
    assert_eq!(last.headers["cookie"], "session=sample-session-cookie");
    let e = f
        .status_error("GET", "/api/phuket/keys", json!({}), 401)
        .await;
    no_secrets(&json!(e.message));
    assert_eq!(f.get("/api/phuket/status").await["authenticated"], false);
}

#[tokio::test]
async fn agreements_and_minimal_login_profile() {
    let reads = AtomicUsize::new(0);
    let me = AtomicUsize::new(0);
    let f= Fixture::new(move |c| match c.path(){
        "/api/v1/auth/login" => Reply::data(json!({"access_token":"sample-user-access","user":{"username":"minimal","remain_quota":"9.25","password":"sample-new-password"}})),
        "/api/v1/user/agreement" => Reply::data(json!({"required":reads.fetch_add(1,Ordering::SeqCst)==1,"revision":"test-revision"})),
        "/api/v1/user/agreement/accept" => Reply::data(json!({"accepted":true})),
        "/api/v1/auth/me" => Reply::raw(if me.fetch_add(1,Ordering::SeqCst)==0 {423} else {503},json!({})),
        "/api/v1/usage" => Reply::raw(423,json!({})),
        _ => Reply::raw(404,json!({})),
    }).await;
    let result = f
        .api(
            "POST",
            "/api/phuket/login",
            json!({"email":"u@example.test","password":"ok","acceptAgreement":true}),
        )
        .await;
    assert_eq!(result["account"]["balance"], 9.25);
    assert_eq!(result["account"]["id"], 0);
    no_secrets(&result);
    let e = remote(&f.core, "GET", "usage", &json!({"page":1}))
        .await
        .unwrap_err();
    assert_eq!(e.status, 423);
    assert_eq!(f.count("/api/v1/user/agreement"), 2);
    assert_eq!(f.count("/api/v1/user/agreement/accept"), 1);
    assert_eq!(
        f.calls
            .lock()
            .iter()
            .find(|c| c.path().ends_with("/accept"))
            .unwrap()
            .body,
        json!({"revision":"test-revision","accepted":true,"language":"zh"})
    );
}

#[tokio::test]
async fn concurrent_refresh_is_shared_before_expiry_and_after_401() {
    for expired in [true, false] {
        let f = Fixture::new(|c| match c.path() {
            "/api/v1/auth/refresh" => Reply::data(json!({"access_token":"sample-rotated-access","refresh_token":"mock-new-refresh","expires_in":7200})),
            _ if c.bearer() == "Bearer sample-user-access" => Reply::raw(401,json!({"message":"sample-user-access"})),
            "/api/v1/auth/me" => Reply::data(json!({"id":9,"email":"u@example.test","balance":11})),
            "/api/v1/keys/4" => Reply::data(json!({"id":4,"status":"active"})),
            "/api/v1/keys" => Reply::data(json!({"items":[],"total":0})),
            _ => Reply::raw(404,json!({})),
        }).await;
        f.seed(true, expired);
        let (a, b, c) = tokio::join!(
            f.get("/api/phuket/account"),
            f.get("/api/phuket/keys"),
            f.api("PUT", "/api/phuket/keys/4", json!({"status":"active"}))
        );
        no_secrets(&json!([a, b, c]));
        assert_eq!(f.count("/api/v1/auth/refresh"), 1);
        let calls = f.calls.lock();
        let refresh = calls
            .iter()
            .find(|c| c.path().ends_with("refresh"))
            .unwrap();
        assert_eq!(
            refresh.body,
            json!({"refresh_token":"sample-rotation-only"})
        );
        assert_eq!(refresh.bearer(), "");
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.bearer() == "Bearer sample-rotated-access")
                .count(),
            3
        );
        if expired {
            assert!(
                calls
                    .iter()
                    .all(|c| c.bearer() != "Bearer sample-user-access")
            );
        }
        let saved = f.core.db.get("phuketSession").unwrap();
        assert_eq!(saved["refreshToken"], "mock-new-refresh");
        assert_eq!(saved["account"]["balance"], 11);
    }
}

#[tokio::test]
async fn stale_and_failed_refresh_never_replace_another_login() {
    let sent = Arc::new(Notify::new());
    let go = Arc::new(Notify::new());
    let started = sent.clone();
    let release = go.clone();
    let f = Fixture::new(move |c| match c.path() {
        "/api/v1/auth/refresh" => {
            started.notify_one();
            Reply::data(json!({"access_token":"sample-rotated-access"})).delayed(release.clone())
        }
        "/api/v1/user/agreement" => Reply::data(json!({})),
        "/api/v1/auth/me" => Reply::data(json!({"id":12,"username":"new"})),
        _ => Reply::raw(404, json!({})),
    })
    .await;
    f.seed(true, true);
    let core = f.core.clone();
    let old =
        tokio::spawn(async move { handle(&core, "GET", "/api/phuket/account", json!({})).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), sent.notified())
        .await
        .unwrap();
    f.api("POST", "/api/phuket/logout", json!({})).await;
    f.api(
        "POST",
        "/api/phuket/login",
        json!({"token":"replacement-user"}),
    )
    .await;
    go.notify_one();
    assert_eq!(old.await.unwrap().unwrap_err().status, 409);
    assert_eq!(
        f.core.db.get("phuketSession").unwrap()["token"],
        "replacement-user"
    );
    for (status, expected) in [(503, 502), (401, 401)] {
        let failed = Fixture::new(move |_| {
            Reply::raw(
                status,
                json!({"message":"sample-user-access sample-rotation-only"}),
            )
        })
        .await;
        failed.seed(true, true);
        let e = failed
            .status_error("GET", "/api/phuket/account", json!({}), expected)
            .await;
        no_secrets(&json!(e.message));
        assert_eq!(
            failed.core.db.get("phuketSession").unwrap().is_null(),
            status == 401
        );
    }
}

fn catalog_reply(c: &Call) -> Reply {
    match c.path() {
        "/api/v1/model-plaza" => Reply::data(json!({"groups":[
            {"id":65,"name":" GPT ","platform":"openai","status":"active","models":[
                {"name":"gpt-6.3-astra","pricing":{"input_price":0.001,"secret":"sample-secret-field",
                    "intervals":[{"min_tokens":4,"max_tokens":null,"token":"sample-secret-field"}]}},
                {"name":"gpt-denied","operating_access":{"allowed":false}}]},
            {"id":107,"name":"Claude","platform":"anthropic","status":"active","models":[
                {"name":"claude-sonnet-4-5"},{"name":"claude-sonnet-5-5"},{"name":"claude-opus-5-5"},
                {"name":"claude-haiku-5-5"},{"name":"claude-sonnet-7","operating_access":{"allowed":false}}]},
            {"id":32,"name":"生图","platform":"openai","status":"active"},
            {"id":129,"name":"视频","platform":"grok","status":"active"},
            {"id":124,"name":"Gemini","platform":"gemini","status":"active"},
            {"id":127,"name":"DeepSeek","platform":"deepseek","status":"active"},
            {"id":142,"name":"VIP","platform":"openai","is_exclusive":true,"status":"active"}
        ]})),
        "/api/v1/groups/available" => Reply::data(
            json!([{"id":"65","name":" official ","models":[],"rate_multiplier":0.4},
            {"id":"177","name":"反重力","platform":"antigravity","status":"active"}]),
        ),
        "/api/v1/groups/rates" => {
            Reply::data(json!({"rates":[{"group_id":65,"user_rate_multiplier":"0.25"}]}))
        }
        _ => Reply::raw(404, json!({})),
    }
}

#[tokio::test]
async fn public_catalog_fallback_and_private_permission_merge() {
    let f = Fixture::new(catalog_reply).await;
    let public = f.get("/api/phuket/groups").await;
    assert_eq!(public["authenticated"], false);
    assert!(f.calls.lock().iter().all(|c| c.bearer().is_empty()));
    assert_eq!(f.count("/api/v1/groups/available"), 0);
    f.seed(false, false);
    let groups = f.get("/api/phuket/groups").await;
    no_secrets(&groups);
    let list = groups["groups"].as_array().unwrap();
    let group = |id: i64| list.iter().find(|g| g["id"] == id).unwrap();
    assert_eq!(group(65)["name"], "official");
    assert_eq!(group(65)["rate_multiplier"], 0.25);
    assert_eq!(allowed_models(group(65)), ["gpt-6.3-astra"]);
    assert_eq!(
        group(65)["models"][0]["pricing"]["intervals"][0]["min_tokens"],
        4
    );
    assert_eq!(group(32)["adapterCategory"], "image_prompt");
    assert_eq!(group(129)["protocol"], Value::Null);
    assert_eq!(group(177)["supportedAppTypes"][0], "antigravity");
    assert_eq!(group(124)["protocol"], "gemini-native");
    assert_eq!(group(127)["supportedAppTypes"][0], "deepseek-harness");
    assert!(groups::can_create(group(32), &json!({})));
    assert!(!groups::can_create(group(129), &json!({})));
    assert!(!groups::can_create(
        group(142),
        &json!({"allowed_groups":[]})
    ));
    assert!(groups::can_create(
        group(142),
        &json!({"allowed_groups":null})
    ));
    assert!(f.calls.lock().iter().all(|c| if c.path() == "/api/status" {
        c.uri.query().is_none() && c.method == Method::GET && c.bearer().is_empty()
    } else {
        c.uri.query() == Some("timezone=Asia%2FShanghai")
    }));
    let offline = Fixture::new(|_| Reply::raw(503, json!({}))).await;
    let reference = offline.get("/api/phuket/groups").await;
    assert!(
        reference["groups"]
            .as_array()
            .unwrap()
            .iter()
            .all(|g| g["status"] == "unknown" && g["models"] == json!([]))
    );
    offline.seed(false, false);
    offline
        .status_error("GET", "/api/phuket/groups", json!({}), 502)
        .await;
}

fn key_reply(c: &Call) -> Reply {
    match (c.method.as_str(), c.path()) {
        ("GET", "/api/v1/keys") => {
            let rows = if c.uri.query().unwrap_or_default().starts_with("page=2&") {
                json!([{"id":14,"status":"active","name":"Claude","key":"sample-provider-credential","group_id":107,"user_id":9}])
            } else {
                json!([
                    {"id":10,"group_id":65,"status":"inactive","key":"sample-provider-credential"},
                    {"id":11,"group_id":65,"status":"active","key":"sample-provider-credential","name":"existing","user_id":9,
                        "token":"sample-secret-field","group":{"id":65,"name":"gpt","token":"sample-secret-field"}},
                    {"id":12,"group_id":32,"status":"active","key":"sample-provider-credential"},
                    {"id":13,"group_id":65,"status":"active","key":"masked...only"},
                    {"id":15,"group_id":65,"status":"active","key":"sample-provider-credential","user_id":23}
                ])
            };
            Reply::data(json!({"items":rows,"total":6}))
        }
        ("POST", "/api/v1/keys") => Reply::data(
            json!({"item":{"id":99,"name":c.body["name"],"status":"active","group_id":c.body["group_id"]},"key":"sample-provider-credential"}),
        ),
        ("POST", "/api/v1/usage/dashboard/api-keys-usage") => Reply::data(
            json!({"usage":{"11":{"today_actual_cost":2,"total_actual_cost":8,"api_key":"sample-provider-credential"}}}),
        ),
        ("PUT", "/api/v1/keys/11") => Reply::data(
            json!({"id":11,"status":c.body["status"],"key":"sample-provider-credential"}),
        ),
        ("DELETE", "/api/v1/keys/11") => Reply::raw(204, Value::Null),
        _ => catalog_reply(c),
    }
}

#[tokio::test]
async fn key_crud_and_import_do_not_return_saved_credentials() {
    let f = Fixture::new(key_reply).await;
    f.seed(false, false);
    let list = f
        .api(
            "GET",
            "/api/phuket/keys",
            json!({"page":"1","pageSize":"10"}),
        )
        .await;
    no_secrets(&list);
    assert_eq!(list["items"][1]["total_actual_cost"], 8);
    assert_eq!(
        list["items"][1]["key_display"],
        crate::mask("sample-provider-credential")
    );
    assert!(list["items"][1].get("key").is_none());
    assert_eq!(list["pageSize"], 10);
    assert_eq!(
        f.calls.lock()[0].uri.query(),
        Some("page=1&page_size=10&sort_by=created_at&sort_order=desc&timezone=Asia%2FShanghai")
    );
    let new = f
        .api(
            "POST",
            "/api/phuket/keys",
            json!({"name":" test ","group_id":65,"quota":2.5,"expires_at":null}),
        )
        .await;
    assert_eq!(new["key"], "sample-provider-credential");
    assert_eq!(new["item"]["name"], "test");
    no_secrets(&new["item"]);
    let edited = f
        .api("PUT", "/api/phuket/keys/11", json!({"status":"inactive"}))
        .await;
    no_secrets(&edited);
    assert_eq!(edited["status"], "inactive");
    let internal = raw_key(&f.core, 14).await.unwrap();
    assert_eq!(internal["key"], "sample-provider-credential");
    assert!(internal["item"].get("key").is_none());
    assert_eq!(raw_key(&f.core, 13).await.unwrap_err().status, 409);
    assert_eq!(raw_key(&f.core, 15).await.unwrap_err().status, 409);
    assert_eq!(raw_key(&f.core, 777).await.unwrap_err().status, 404);
    for (id, app, status) in [(12, "codex", 409), (11, "claude", 400), (10, "codex", 400)] {
        f.status_error(
            "POST",
            &format!("/api/phuket/keys/{id}/import-provider"),
            json!({"appType":app}),
            status,
        )
        .await;
    }
    let imported = f
        .api(
            "POST",
            "/api/phuket/keys/14/import-provider",
            json!({"appType":"claude-desktop"}),
        )
        .await;
    no_secrets(&imported);
    assert_eq!(imported["model"], "claude-sonnet-5-5");
    assert_eq!(imported["claudeModelMap"]["opus"], "claude-opus-5-5");
    assert_eq!(imported["availableModels"].as_array().unwrap().len(), 4);
    assert_eq!(imported["isCurrent"], false);
    assert_eq!(
        f.core
            .db
            .provider(imported["id"].as_str().unwrap())
            .unwrap()["apiKey"],
        "sample-provider-credential"
    );
    assert!(
        f.api("DELETE", "/api/phuket/keys/11", json!({}))
            .await
            .is_null()
    );
}

#[tokio::test]
async fn key_resolution_never_mints_without_explicit_authorization() {
    let f = Fixture::new(key_reply).await;
    let manual = group_key(&f.core, 65, &json!({"apiKey":"sample-provider-credential"}))
        .await
        .unwrap();
    assert_eq!(manual["item"]["group_id"], 65);
    for p in [
        json!({"autoCreatePhuketKey":"true"}),
        json!({"phuketKeyId":11,"autoCreatePhuketKey":true}),
        json!({"apiKey":"x","phuketKeyId":11}),
        json!({"phuketGroupId":107}),
        json!({"baseUrl":"https://ai.pukitcore.com.evil.invalid/v1","phuketKeyId":11}),
        json!({"baseUrl":"http://ai.pukitcore.com/v1","phuketKeyId":11}),
        json!({"baseUrl":"https://ai.pukitcore.com/api/v1/","phuketKeyId":11}),
        json!({"endpoint":"https://u@ai.pukitcore.com","autoCreatePhuketKey":true}),
    ] {
        assert_eq!(group_key(&f.core, 65, &p).await.unwrap_err().status, 400);
    }
    assert!(f.calls.lock().is_empty());
    assert_eq!(
        group_key(&f.core, 65, &json!({"phuketKeyId":11}))
            .await
            .unwrap_err()
            .status,
        401
    );
    f.seed(false, false);
    for (id, key) in [(65, 10), (107, 11)] {
        assert_eq!(
            group_key(&f.core, id, &json!({"phuketKeyId":key}))
                .await
                .unwrap_err()
                .status,
            400
        );
    }
    assert_eq!(
        group_key(&f.core, 65, &json!({})).await.unwrap()["item"]["id"],
        11
    );
    assert_eq!(
        group_key(&f.core, 127, &json!({}))
            .await
            .unwrap_err()
            .status,
        404
    );
    assert_eq!(
        group_key(&f.core, 129, &json!({"autoCreatePhuketKey":true}))
            .await
            .unwrap_err()
            .status,
        400
    );
    assert_eq!(
        group_key(
            &f.core,
            65,
            &json!({"autoCreatePhuketKey":true,"appType":"claude"})
        )
        .await
        .unwrap_err()
        .status,
        400
    );
    let creates = || {
        f.calls
            .lock()
            .iter()
            .filter(|c| c.method == "POST" && c.path() == "/api/v1/keys")
            .count()
    };
    assert_eq!(creates(), 0);
    let created = group_key(
        &f.core,
        65,
        &json!({"autoCreatePhuketKey":true,"name":"single","appType":"codex",
        "baseUrl":"https://ai.pukitcore.com/v1"}),
    )
    .await
    .unwrap();
    assert_eq!(created["item"]["id"], 99);
    assert_eq!(creates(), 1);
    // 旧版 createKey 与普通账号接口一样附带上海时区；只有支付或认证写入不带。
    let calls = f.calls.lock();
    let creation = calls
        .iter()
        .find(|c| c.method == "POST" && c.path() == "/api/v1/keys")
        .unwrap();
    assert_eq!(creation.uri.query(), Some("timezone=Asia%2FShanghai"));
    assert_eq!(creation.body, json!({"name":"single","group_id":65}));
}

#[path = "newapi/login_tests.rs"]
mod newapi_login;
#[path = "usage_tests.rs"]
mod usage_tests;

#[tokio::test]
async fn dashboard_degrades_per_panel_and_monitors_filter_nested_fields() {
    let f=Fixture::new(|c| match c.path() {
        "/api/v1/usage/dashboard/stats"=>Reply::raw(503,json!({})),
        "/api/v1/usage/dashboard/trend"=>Reply::data(json!({"points":[{"date":"2026-01-01","requests":7}]})),
        "/api/v1/usage/dashboard/models"=>Reply::data(json!({"models":[{"model":"m","requests":3}]})),
        "/api/v1/usage"=>Reply::data(json!({"items":[{"id":1,"api_key_id":11,"request_body":"sample-secret-field",
            "key":"sample-provider-credential","actual_cost":2}]})),
        "/api/v1/channel-monitors"=>Reply::data(json!({"channels":[{"id":3,"token":"sample-secret-field","primary_status":"degraded",
            "extra_models":[{"model":"m","token":"sample-secret-field"}],"timeline":[{"latency_ms":4,"token":"sample-secret-field"}]}]})),
        "/api/v1/channel-monitors/3/status"=>Reply::data(json!({"id":3,"models":[{"model":"m","availability_30d":0.9,"token":"sample-secret-field"}]})),
        _ => key_reply(c),
    }).await;
    assert_eq!(f.get("/api/phuket/usage").await["source"], "none");
    f.seed(false, false);
    let usage = f
        .api(
            "GET",
            "/api/phuket/usage",
            json!({"from":"2026-01-01","to":"2026-02-01"}),
        )
        .await;
    no_secrets(&usage);
    let d = &usage["dashboard"];
    assert!(d["stats"].is_null());
    assert_eq!(d["trend"][0]["requests"], 7);
    assert_eq!(d["models"][0]["model"], "m");
    assert_eq!(d["recentLogs"][0]["actual_cost"], 2);
    assert_eq!(d["keyUsageFallback"][0]["total_actual_cost"], 8);
    assert!(
        f.calls
            .lock()
            .iter()
            .find(|c| c.path() == "/api/v1/usage")
            .unwrap()
            .uri
            .query()
            .unwrap()
            .starts_with("start_date=2026-01-01&end_date=2026-02-01&page=1&page_size=20&")
    );
    let monitors = f.get("/api/monitors").await;
    let detail = f.get("/api/monitors/3/status").await;
    no_secrets(&monitors);
    no_secrets(&detail);
    assert_eq!(monitors[0]["timeline"][0]["latency_ms"], 4);
    assert_eq!(detail["models"][0]["availability_30d"], 0.9);
    let raw = remote(&f.core, "GET", "usage", &json!({"page":2}))
        .await
        .unwrap();
    assert_eq!(raw["items"][0]["api_key_id"], 11);
    assert!(raw.get("data").is_none());
}

#[tokio::test]
async fn payment_and_redemption_validate_receipts_and_hide_codes() {
    let f = Fixture::new(|c| {
        let record = json!({"id":42,"out_trade_no":"trade-42","status":"pending","payment_type":"alipay",
            "qr_code":"mock:42","pay_url":"https://pay.example.test/42?x=1","token":"sample-secret-field"});
        match (c.method.as_str(),c.path()) {
            ("GET","/api/v1/payment/checkout-info") => Reply::data(json!({
                "recharge_fee_rate":1,"methods":{"alipay":{"single_min":10,"token":"sample-secret-field"}},
                "plans":[{"id":12,"secret":"sample-secret-field"}],"recharge_bonus_tiers":[{"amount":25}]})),
            ("POST","/api/v1/payment/orders")=>Reply::data(record),
            ("GET","/api/v1/payment/orders/my")=>Reply::data(json!({"items":[record],"page_size":20,"total":1})),
            ("GET","/api/v1/payment/orders/42")=> {
                let mut blocked = record;blocked["pay_url"]=json!("https://user:pass@pay.example.test/");
                Reply::data(blocked)
            }
            ("POST","/api/v1/payment/orders/verify")=> {
                let mut verified = record; verified["status"]=json!("paid"); verified["pay_url"]=json!("javascript:bad");
                Reply::data(verified)
            }
            ("POST","/api/v1/payment/orders/42/cancel")=>Reply::data(Value::Null),
            ("POST","/api/v1/redeem") if c.body["code"]=="MiXeD-1234" => Reply::data(json!({"type":"balance","value":50,"code":"sample-redemption-code"})),
            ("POST","/api/v1/redeem")=>Reply::raw(200,json!({"code":21,"message":"sample-redemption-code","data":null})),
            ("GET","/api/v1/redeem/history")=>Reply::data(json!({"items":[{"id":1,"code":"sample-redemption-code"},{"id":2,"code":"PIN"}]})),
            _ => Reply::raw(404,json!({})),
        }
    }).await;
    f.status_error("GET", "/api/phuket/payment/checkout-info", json!({}), 401)
        .await;
    assert!(f.calls.lock().is_empty());
    f.seed(false, false);
    let data = f.get("/api/phuket/payment/checkout-info").await;
    no_secrets(&data);
    assert_eq!(data["methods"]["alipay"]["single_min"], 10);
    let created = f
        .api(
            "POST",
            "/api/phuket/payment/orders",
            json!({"amount":20,"payment_type":"alipay","order_type":"balance"}),
        )
        .await;
    assert_eq!(created["order_id"], 42);
    assert_eq!(created["status"], "PENDING");
    assert_eq!(created["pay_url"], "https://pay.example.test/42?x=1");
    assert_eq!(created["qr_code"], "mock:42");
    no_secrets(&created);
    let list = f
        .api(
            "GET",
            "/api/phuket/payment/orders",
            json!({"status":"PENDING"}),
        )
        .await;
    no_secrets(&list);
    assert_eq!(list["total"], 1);
    assert!(f.get("/api/phuket/payment/orders/42").await["pay_url"].is_null());
    let verified = f
        .api(
            "POST",
            "/api/phuket/payment/orders/verify",
            json!({"out_trade_no":"trade-42"}),
        )
        .await;
    assert_eq!(verified["status"], "PAID");
    assert!(verified["pay_url"].is_null());
    assert_eq!(
        f.api("POST", "/api/phuket/payment/orders/42/cancel", Value::Null)
            .await,
        json!({"ok":true})
    );
    let redeem = f
        .api("POST", "/api/phuket/redeem", json!({"code":" MiXeD-1234 "}))
        .await;
    assert_eq!(redeem, json!({"ok":true,"type":"balance","value":50}));
    let history = f
        .api(
            "GET",
            "/api/phuket/redeem/history",
            json!({"page":"2","page_size":"5"}),
        )
        .await;
    no_secrets(&history);
    assert_eq!(history["items"][0]["code"], "••••code");
    assert_eq!(history["items"][1]["code"], "••••");
    let err = f
        .status_error(
            "POST",
            "/api/phuket/redeem",
            json!({"code":"sample-redemption-code"}),
            502,
        )
        .await;
    no_secrets(&json!(err.message));
    let calls = f.calls.lock();
    assert_eq!(
        calls[1].body,
        json!({"amount":20,"payment_type":"alipay","order_type":"balance","is_mobile":false,
        "payment_source":"hosted_redirect","return_url":"https://ai.pukitcore.com/payment/result"})
    );
    assert_eq!(
        calls[2].uri.query(),
        Some("page=1&page_size=20&status=PENDING&timezone=Asia%2FShanghai")
    );
    for call in calls.iter() {
        assert_eq!(call.bearer(), "Bearer sample-user-access");
        assert_eq!(call.uri.query().is_some(), call.method == "GET");
    }
}

#[tokio::test]
async fn invalid_public_inputs_never_reach_upstream() {
    let f = Fixture::new(|_| Reply::raw(500, Value::Null)).await;
    f.seed(false, false);
    for (method, path, params) in [
        (
            "POST",
            "/api/phuket/payment/orders",
            json!({"amount":0,"payment_type":"alipay","order_type":"balance"}),
        ),
        (
            "POST",
            "/api/phuket/payment/orders",
            json!({"amount":1,"payment_type":"alipay","order_type":"balance","return_url":"invalid"}),
        ),
        ("GET", "/api/phuket/payment/orders", json!({"status":"bad"})),
        ("GET", "/api/phuket/payment/orders/01", json!({})),
        ("POST", "/api/phuket/payment/orders/0/cancel", json!({})),
        (
            "POST",
            "/api/phuket/payment/orders/verify",
            json!({"out_trade_no":"  "}),
        ),
        ("POST", "/api/phuket/redeem", json!({"code":" "})),
        (
            "GET",
            "/api/phuket/redeem/history",
            json!({"page_size":"101"}),
        ),
        ("GET", "/api/phuket/keys", json!({"pageSize":101})),
        (
            "POST",
            "/api/phuket/keys",
            json!({"group_id":1,"name":"valid","quota":-1}),
        ),
        ("PUT", "/api/phuket/keys/3", json!({"status":"invalid"})),
        ("DELETE", "/api/phuket/keys/9007199254740992", json!({})),
        (
            "POST",
            "/api/phuket/keys/44/import-provider",
            json!({"baseUrl":"http://example.invalid"}),
        ),
        (
            "GET",
            "/api/phuket/usage",
            json!({"from":"2026-02-05","to":"2026-01-01"}),
        ),
        ("GET", "/api/phuket/usage", json!({"from":"2026-02-31"})),
        ("GET", "/api/monitors/..%2F/status", json!({})),
        (
            "POST",
            "/api/monitors/probe-local",
            json!({"providerId":"demo","endpoint":"https://other.invalid"}),
        ),
    ] {
        f.status_error(method, path, params, 400).await;
    }
    f.status_error("GET", "/api/phuket/keys/11", json!({}), 404)
        .await;
    assert_eq!(
        remote(&f.core, "GET", "//wrong.invalid", &json!({}))
            .await
            .unwrap_err()
            .status,
        400
    );
    assert_eq!(
        refresh_models(&f.core, &json!({"providerId":""}))
            .await
            .unwrap_err()
            .status,
        400
    );
    assert!(f.calls.lock().is_empty());
}

#[tokio::test]
async fn provider_discovery_fallback_probe_and_key_usage() {
    let f=Fixture::new(|c| match c.path() {
        "/antigravity/v1beta/models" => Reply::raw(405,json!({})),
        "/antigravity/v1/models" => Reply::data(json!({"models":[{"name":"models/gemini-4-pro"},{"name":"models/gemini-4-flash"}]})),
        "/v1/usage" => Reply::data(json!({"remaining_quota":"23.5","plan":{"name":"trial","token":"sample-secret-field"},
            "usage":{"today":{"requests":5,"actual_cost":"0.01"},"total":{"total_tokens":48}},"key":"sample-provider-credential"})),
        _ => Reply::raw(404,json!({})),
    }).await;
    let provider = f.provider("antigravity", "/antigravity/v1beta/", None);
    let id = provider["id"].as_str().unwrap();
    let tested = test_provider(&f.core, &provider).await.unwrap();
    no_secrets(&tested);
    assert_eq!(tested["models"], json!(["gemini-4-pro", "gemini-4-flash"]));
    assert_eq!(tested["usage"]["todayActualCost"], 0.01);
    assert_eq!(tested["usage"]["totalTokens"], 48);
    assert_eq!(f.core.db.provider(id).unwrap()["lastTestOk"], true);
    let probe = f
        .api(
            "POST",
            "/api/monitors/probe-local",
            json!({"providerId":id}),
        )
        .await;
    assert_eq!(probe["statusCode"], 405);
    assert_eq!(probe["ok"], false);
    assert_eq!(probe["model"], "gemini-4-pro");
    assert_eq!(f.count("/antigravity/v1/models"), 1);
    f.core.db.set_current("antigravity", id).unwrap();
    let usage = f.get("/api/phuket/usage").await;
    no_secrets(&usage);
    assert_eq!(usage["source"], "key");
    assert_eq!(usage["keyUsage"]["remaining"], 23.5);
    for c in f.calls.lock().iter() {
        assert_eq!(c.method, "GET");
        assert_eq!(c.bearer(), "Bearer sample-provider-credential");
        assert_eq!(c.headers["x-goog-api-key"], "sample-provider-credential");
    }
}

#[tokio::test]
async fn refresh_single_all_noop_and_offline_with_group_fallback() {
    let f = Fixture::new(|c| match c.path() {
        "/v1/models" => Reply::data(
            json!([{"id":"gpt-6.2-sol"},{"id":"gpt-6.3-astra"},{"id":"gpt-6.3-astra--fast"}]),
        ),
        "/offline/v1/models" => Reply::raw(503, json!({"error":"sample-provider-credential"})),
        "/v1/usage" => Reply::raw(404, json!({})),
        _ => catalog_reply(c),
    })
    .await;
    let empty = refresh_models(&f.core, &json!({})).await.unwrap();
    assert_eq!(
        empty,
        json!({"updatedCount":0,"addedModels":[],"errors":[],"providers":[]})
    );
    let first = f.provider("codex", "/v1", Some("gpt-6.2-astra"));
    let second = f.provider("codex", "/offline/v1", None);
    let third = f.provider("claude", "/offline", Some("claude-sonnet-5-5"));
    f.core
        .db
        .update_provider(second["id"].as_str().unwrap(), &json!({"phuketGroupId":65}))
        .unwrap();
    let one = refresh_models(&f.core, &json!({"providerId":first["id"]}))
        .await
        .unwrap();
    assert_eq!(one["updatedCount"], 1);
    assert_eq!(one["addedModels"], json!(["gpt-6.3-astra", "gpt-6.2-sol"]));
    assert_eq!(f.count("/api/v1/model-plaza"), 0);
    let all = refresh_models(&f.core, &json!({})).await.unwrap();
    no_secrets(&all);
    assert_eq!(all["updatedCount"], 1);
    assert_eq!(all["addedModels"], json!(["gpt-6.3-astra"]));
    assert_eq!(
        all["errors"],
        json!([{"name":"claude","providerId":third["id"]}])
    );
    assert_eq!(f.count("/api/v1/model-plaza"), 1);
    assert_eq!(
        f.core.db.provider(first["id"].as_str().unwrap()).unwrap()["model"],
        "gpt-6.2-astra"
    );
    assert_eq!(
        f.core.db.provider(second["id"].as_str().unwrap()).unwrap()["model"],
        "gpt-6.3-astra"
    );
    let again = refresh_models(&f.core, &json!({})).await.unwrap();
    assert_eq!(again["updatedCount"], 0);
    assert_eq!(again["addedModels"], json!([]));
    let tested = test_provider(&f.core, &first).await.unwrap();
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["usageOk"], false);
}

#[tokio::test]
async fn changed_targets_redirects_and_self_loops_do_not_receive_secrets() {
    let f = Fixture::new(|_| Reply::raw(302, json!({})).header("location", "/not-allowed")).await;
    let p = f.provider("claude", "/v1", None);
    let mut swapped = p.clone();
    swapped["baseUrl"] = json!(format!("{}/forbidden", f.core.base_url));
    assert_eq!(
        test_provider(&f.core, &swapped).await.unwrap_err().status,
        409
    );
    let self_loop = f
        .core
        .db
        .create_provider(
            &json!({"name":"self","appType":"codex","protocol":"openai-responses",
        "baseUrl":"http://127.0.0.1:15722/v1","apiKey":"sample-provider-credential"}),
        )
        .unwrap();
    f.status_error(
        "POST",
        "/api/monitors/probe-local",
        json!({"providerId":self_loop["id"]}),
        400,
    )
    .await;
    assert!(f.calls.lock().is_empty());
    let result = test_provider(&f.core, &p).await.unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(f.count("/not-allowed"), 0);
    assert_eq!(f.count("/v1/models"), 1);
    let mut wrong = f.core.clone();
    wrong.base_url = "https://ai.pukitcore.com.example.invalid".to_owned();
    f.seed(false, false);
    assert_eq!(
        remote(&wrong, "GET", "usage", &json!({}))
            .await
            .unwrap_err()
            .status,
        400
    );
    let calls = f.calls.lock();
    assert!(
        calls
            .iter()
            .all(|c| c.headers["x-api-key"] == "sample-provider-credential")
    );
}

#[tokio::test]
async fn management_futures_are_send_with_borrowed_routes() {
    fn assert_send<T: Send>(_: T) {}
    fn boxed<'a>(
        core: &'a Core,
        method: &'a str,
        path: &'a str,
        params: Value,
    ) -> futures_util::future::BoxFuture<'a, Result<Value>> {
        Box::pin(async move {
            if path == "/api/providers/refresh-models" {
                refresh_models(core, &params).await
            } else {
                handle(core, method, path, params).await
            }
        })
    }
    let f = Fixture::new(|_| Reply::raw(404, Value::Null)).await;
    let params = json!({});
    let path = String::from("/api/phuket/status");
    assert_send(refresh_models(&f.core, &params));
    assert_send(handle(&f.core, "GET", &path, params.clone()));
    assert_send(group_key(&f.core, 65, &params));
    assert_send(test_provider(&f.core, &params));
    assert_send(raw_key(&f.core, 1));
    assert_send(remote(&f.core, "GET", "usage", &params));
    let report = boxed(
        &f.core,
        "POST",
        "/api/providers/refresh-models",
        params.clone(),
    )
    .await
    .unwrap();
    assert_eq!(report["updatedCount"], 0);
    assert_eq!(
        boxed(&f.core, "GET", &path, params).await.unwrap()["authenticated"],
        false
    );
}

#[tokio::test]
async fn direct_database_replacement_discards_both_late_success_and_late_401() {
    for status in [200, 401] {
        let sent = Arc::new(Notify::new());
        let started = sent.clone();
        let release = Arc::new(Notify::new());
        let gate = release.clone();
        let f=Fixture::new(move |_|{
            started.notify_one();
            Reply::raw(status,json!({"data":{"items":[{"id":11,"key":"sample-provider-credential","status":"active","group_id":65}]}}))
                .delayed(gate.clone())
        }).await;
        f.seed(false, false);
        let core = f.core.clone();
        let request = tokio::spawn(async move { raw_key(&core, 11).await });
        tokio::time::timeout(std::time::Duration::from_secs(3), sent.notified())
            .await
            .unwrap();
        f.core
            .db
            .set(
                "phuketSession",
                &json!({"token":"replacement-user","account":{"id":55,"username":"another"}}),
            )
            .unwrap();
        release.notify_one();
        let error = request.await.unwrap().unwrap_err();
        assert_eq!(error.status, 409);
        assert_eq!(
            f.core.db.get("phuketSession").unwrap()["token"],
            "replacement-user"
        );
        assert_eq!(f.get("/api/phuket/status").await["account"]["id"], 55);
        assert_eq!(f.calls.lock().len(), 1);
    }
}

#[tokio::test]
async fn reflected_credentials_in_labels_are_not_displayed_or_saved_as_names() {
    let f=Fixture::new(|call|match call.path() {
        "/api/v1/auth/me"=>Reply::data(json!({"id":9,"username":"用户 sample-user-access","email":"u@example.test","avatar_url":"sample-rotation-only"})),
        "/api/v1/keys"=>Reply::data(json!({"items":[{"id":11,"status":"active","group_id":65,
            "name":"测试 sample-provider-credential","key":"sample-provider-credential",
            "group":{"id":65,"name":"sample-provider-credential"}}],"total":1})),
        "/v1/usage"=>Reply::data(json!({"plan_name":"测试 sample-provider-credential","balance":1})),
        _=>catalog_reply(call),
    }).await;
    f.seed(true, false);
    no_secrets(&f.get("/api/phuket/account").await);
    no_secrets(&f.get("/api/phuket/status").await);
    no_secrets(&f.get("/api/phuket/keys").await);
    let imported = f
        .api("POST", "/api/phuket/keys/11/import-provider", json!({}))
        .await;
    no_secrets(&imported);
    let id = imported["id"].as_str().unwrap();
    let p = f.core.db.provider(id).unwrap();
    assert_eq!(p["apiKey"], "sample-provider-credential");
    no_secrets(&providers::usage(&f.core, &p).await.unwrap());
}

#[tokio::test]
async fn explicitly_supplied_authorization_uses_only_the_official_identity_endpoint() {
    let f = Fixture::new(|c| match c.path() {
        "/api/status" => Reply::raw(404, json!({})),
        "/api/v1/user/agreement" => Reply::data(json!({"required":false})),
        "/api/v1/auth/me" if c.bearer() == "Bearer sample-user-access" => {
            Reply::data(json!({"id":9,"username":"authorized","balance":10}))
        }
        _ => Reply::raw(
            401,
            json!({"message":"sample-user-access sample-rotation-only"}),
        ),
    })
    .await;
    let raw = json!({"access_token":"sample-user-access","refresh_token":"sample-rotation-only",
        "token_type":"Bearer","expires_in":7200})
    .to_string();
    let result = f
        .api("POST", "/api/phuket/login", json!({"token":raw}))
        .await;
    no_secrets(&result);
    assert_eq!(result["account"]["id"], 9);
    let saved = f.core.db.get("phuketSession").unwrap();
    assert_eq!(saved["refreshToken"], "sample-rotation-only");
    assert!(
        saved["expiresAt"].as_i64().unwrap() > chrono::Utc::now().timestamp_millis() + 7_000_000
    );
    assert!(f.calls.lock().iter().all(|c| c.method == "GET"
        && c.body.is_null()
        && if c.path() == "/api/status" {
            c.bearer().is_empty()
        } else {
            c.bearer() == "Bearer sample-user-access"
                && matches!(c.path(), "/api/v1/user/agreement" | "/api/v1/auth/me")
        }
        && !c.headers.contains_key("cookie")
        && c.uri.query().is_none()));
    let previous = f.calls.lock().len();
    for input in [
        json!({"token":"cookie:session=sample-session-cookie"}),
        json!({"token":"Cookie: sid=abc; other=x"}),
        json!({"token":"auth_token=abc; refresh_token=def"}),
        json!({"token":"https://example.invalid/authorize?access_token=abc"}),
        json!({"token":"/tmp/credentials"}),
        json!({"token":"C:\\unrelated\\auth.json"}),
        json!({"token":"{\"access_token\":\"valid\",\"url\":\"https://wrong.invalid\"}"}),
        json!({"token":"{\"access_token\":\"valid\",\"cookie\":\"abc\"}"}),
        json!({"token":"{\"access_token\":\"valid\",\"token\":\"duplicate\"}"}),
        json!({"token":"{\"auth_mode\":\"chatgpt\",\"tokens\":{\"access_token\":\"wrong\"}}"}),
        json!({"token":"{\"access_token\":\"sk-invalid\"}"}),
        json!({"token":"{\"token\":\"ok\",\"refresh_token\":\"abc\"}","refreshToken":"another"}),
        json!({"token":"{\"token\":\"ok\",\"token_type\":\"Cookie\"}"}),
        json!({"token":"ok","refreshToken":"cookie:session=bad"}),
    ] {
        f.status_error("POST", "/api/phuket/login", input, 400)
            .await;
    }
    assert_eq!(previous, f.calls.lock().len());
    let error = f
        .status_error(
            "POST",
            "/api/phuket/login",
            json!({"token":"invalid-new-access"}),
            401,
        )
        .await;
    no_secrets(&json!(error.message));
    assert_eq!(f.core.db.get("phuketSession").unwrap(), saved);
}

#[tokio::test]
async fn status_and_an_unchanged_profile_are_read_only() {
    let f = Fixture::new(|_| Reply::data(json!({"id":9,"username":"reader","credits":"18"}))).await;
    f.seed(false, false);
    let connection = rusqlite::Connection::open_with_flags(
        f.core.data.join("phuket-switch.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let revision = || {
        connection
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let start = revision();
    for _ in 0..3 {
        let _ = f.get("/api/phuket/status").await;
    }
    assert_eq!(revision(), start);
    assert!(f.calls.lock().is_empty());
    let _ = f.get("/api/phuket/account").await;
    let after = revision();
    assert_ne!(after, start);
    let _ = f.get("/api/phuket/account").await;
    let _ = f.get("/api/phuket/status").await;
    assert_eq!(revision(), after);
}
