//! 只对本进程的回环夹具断言，不使用真实账户、会话、供应商或端点。
use super::*;
use chrono::Utc;

const LOGIN: &str = "/api/phuket/login";
const ME: &str = "/api/phuket/account";
const EXIT: &str = "/api/phuket/logout";
const SID: &str = "123e4567-e89b-42d3-a456-426614174000";
const OTHER: &str = "123e4567-e89b-42d3-a456-426614174001";

fn features() -> Value {
    json!({"setup":true,"version":"mock","quota_per_unit":250000,
        "password_login_enabled":true,"password_login_encryption_enabled":false,
        "turnstile_check":false})
}
fn input() -> Value {
    json!({"username":"tester","password":"sample-new-password"})
}
fn ok(value: Value) -> Reply {
    Reply::raw(200, json!({"success":true,"message":"","data":value}))
}
fn account(id: i64) -> Value {
    json!({"id":id,"username":"tester","email":"tester@example.invalid","group":"default",
        "status":1,"quota":625000,"used_quota":125000,"request_count":12,
        "permissions":{"test":"sample-secret-field"},"access_token":"sample-user-access"})
}
fn grant(token: &str, sid: &str, id: i64, secret: &str, life: i64) -> Reply {
    let next = ok(json!({"token_type":"Bearer","access_token":token,
        "access_expires_at":Utc::now().timestamp()+life,"user":account(id),
        "session":{"sid":sid,"current":true,"ip":"sample-secret-field"}}));
    let mut next = next.header("set-cookie", "new_api_has_session=1; Path=/");
    next.response.headers_mut().append("set-cookie",format!("new_api_refresh={sid}.{secret}; Path=/api/user/auth; HttpOnly; SameSite=Strict; Max-Age=600").parse().unwrap());
    next
}

fn forbid(message: &Value) {
    no_secrets(message);
    for needle in [
        "new_api_refresh",
        "new_api_has_session",
        "sample-secret-field",
        SID,
        OTHER,
        "sample-challenge",
        "newapi:v1:",
        "mock-new-refresh",
        "nap_synthetic",
    ] {
        assert!(
            !message.to_string().contains(needle),
            "返回了不应显示的凭据或内部字段"
        );
    }
}

#[tokio::test]
async fn password_session_survives_reopen_then_rotates_once_and_logout_has_no_cross_origin_cookie()
{
    let f = Fixture::new(|c| match c.path() {
        "/api/status" => ok(features()),
        "/api/user/login" => grant("sample-user-access", SID, 9, "sample-rotation-only", 15),
        "/api/user/auth/refresh" => {
            grant("sample-rotated-access", SID, 9, "mock-new-refresh", 3600)
        }
        "/api/user/self" => ok(account(9)),
        "/api/user/auth/logout" => ok(json!({"revoked_sid":SID})),
        _ => Reply::raw(404, Value::Null),
    })
    .await;
    let status = f.api("POST", LOGIN, input()).await;
    forbid(&status);
    assert_eq!(status["backend"], "newapi");
    assert_eq!(status["account"]["id"], 9);
    assert_eq!(status["account"]["balance"], 2.5);
    assert_eq!(status["account"]["usedQuota"], 0.5);
    assert_eq!(status["account"]["requests"], 12);
    assert!(status["account"]["total_recharged"].is_null());
    let data = f.core.db.get("phuketSession").unwrap();
    assert!(data["token"].as_str().unwrap().starts_with("newapi:v1:"));
    no_secrets(&data);
    assert!(!data.to_string().contains(SID));
    let mut reopen = f.core.clone();
    reopen.cloud = Cloud::default();
    let reads = (0..8).map(|_| handle(&reopen, "GET", ME, Value::Null));
    for row in futures_util::future::join_all(reads).await {
        let row = row.unwrap();
        forbid(&row);
        assert_eq!(row["balance"], 2.5);
    }
    assert_eq!(f.count("/api/user/auth/refresh"), 1);
    let renewed = f.core.db.get("phuketSession").unwrap();
    assert!(renewed["token"] != data["token"]);
    no_secrets(&renewed);
    let next = handle(&reopen, "POST", EXIT, Value::Null).await.unwrap();
    assert!(next.is_null() && f.core.db.get("phuketSession").unwrap().is_null());
    let calls = f.calls.lock();
    assert_eq!(calls.len(), 12);
    for c in calls.iter() {
        assert!(c.uri.query().is_none() && !c.headers.contains_key("new-api-user"));
        let cookie = c.headers.get("cookie").and_then(|v| v.to_str().ok());
        match c.path() {
            "/api/status" => assert!(
                c.bearer().is_empty()
                    && c.method == Method::GET
                    && cookie.is_none()
                    && c.body.is_null()
            ),
            "/api/user/login" => assert!(
                c.body == input()
                    && c.method == Method::POST
                    && cookie.is_none()
                    && c.bearer().is_empty()
            ),
            "/api/user/self" => assert!(
                c.bearer() == "Bearer sample-rotated-access"
                    && cookie.is_none()
                    && !c.headers.contains_key("x-auth-session")
            ),
            "/api/user/auth/refresh" | "/api/user/auth/logout" => {
                let logout = c.path().ends_with("logout");
                let secret = if logout {
                    "mock-new-refresh"
                } else {
                    "sample-rotation-only"
                };
                assert!(
                    c.headers["origin"] == f.core.base_url && c.headers["x-auth-session"] == SID
                );
                assert!(
                    cookie == Some(format!("new_api_refresh={SID}.{secret}").as_str())
                        && c.body.is_null()
                );
                assert!(if logout {
                    c.bearer() == "Bearer sample-rotated-access"
                } else {
                    c.bearer().is_empty()
                });
            }
            _ => panic!("新站发生旧站请求"),
        }
    }
}

#[tokio::test]
async fn bound_email_and_second_factor_use_one_opaque_flow_and_never_log_in_by_username() {
    let f=Fixture::new(|c|match c.path(){
        "/api/status"=>ok(features()),
        "/api/user/login"=>ok(json!({"require_verification":true,"flow_token":"sample-challenge",
            "expires_at":Utc::now().timestamp()+250,"methods":[{"method":"passkey","available":true},{"method":"2fa","available":true}]})),
        "/api/user/login/verify" if c.body["code"]=="001122"=>grant("sample-user-access",SID,9,"sample-rotation-only",3500),
        "/api/user/login/verify"=>Reply::raw(200,json!({"success":false,"message":"sample-new-password 000000 sample-challenge"})),
        _=>Reply::raw(404,Value::Null)
    }).await;
    let pending = f
        .api(
            "POST",
            LOGIN,
            json!({"email":" tester＠example.invalid ","password":"sample-new-password"}),
        )
        .await;
    forbid(&pending);
    assert!(pending["requires2fa"] == true && pending["authenticated"] == false);
    assert!(f.core.db.get("phuketSession").unwrap().is_null());
    let submission = |code: &str| json!({"tempToken":pending["tempToken"],"totpCode":code});
    let failure = f
        .status_error("POST", LOGIN, submission("000000"), 401)
        .await;
    forbid(&json!(failure.message));
    assert!(!failure.message.contains("000000"));
    let status = f.api("POST", LOGIN, submission("001122")).await;
    forbid(&status);
    assert_eq!(status["authenticated"], true);
    f.status_error("POST", LOGIN, submission("001122"), 400)
        .await;
    assert_eq!(f.count("/api/user/login/verify"), 2);
    assert_eq!(f.count("/api/user/login"), 1);
    let calls = f.calls.lock();
    assert!(
        calls[1].body == json!({"email":"tester@example.invalid","password":"sample-new-password"})
    );
    assert!(
        calls[3].body == json!({"flow_token":"sample-challenge","method":"2fa","code":"001122"})
    );
    assert!(
        calls
            .iter()
            .all(|c| c.bearer().is_empty() && !c.headers.contains_key("cookie"))
    );
}

#[tokio::test]
async fn personal_access_uses_only_self_and_never_reuses_old_cookies_or_model_keys() {
    let f = Fixture::new(|c| match c.path() {
        "/api/status" => ok(features()),
        "/api/user/self" if c.bearer() == "Bearer nap_synthetic" => ok(account(9)),
        _ => Reply::raw(401, json!({"success":false,"message":"nap_synthetic"})),
    })
    .await;
    f.seed(true, false);
    f.status_error("POST", LOGIN, json!({"token":"sk-invalid"}), 400)
        .await;
    f.status_error(
        "POST",
        LOGIN,
        json!({"username":"abc","email":"u@example.invalid","password":"demo"}),
        400,
    )
    .await;
    assert!(f.calls.lock().is_empty());
    let status = f
        .api("POST", LOGIN, json!({"token":"Bearer nap_synthetic"}))
        .await;
    forbid(&status);
    let stored = f.core.db.get("phuketSession").unwrap();
    assert_eq!(stored["renewable"], false);
    assert!(!stored.to_string().contains("nap_synthetic"));
    assert_ne!(session_owner(&status), Some(9));
    f.status_error(
        "POST",
        LOGIN,
        json!({"token":"nap_synthetic","refreshToken":"sample-rotation-only"}),
        400,
    )
    .await;
    assert!(f.core.db.get("phuketSession").unwrap() == stored);
    f.status_error("GET", "/api/phuket/payment/checkout-info", json!({}), 422)
        .await;
    f.status_error("GET", "/api/monitors", json!({}), 403).await;
    assert_eq!(
        f.core
            .call(
                "GET",
                "/api/diagnostics/workbench-models",
                json!({"keyId":newapi::keys::key_id(11).unwrap()})
            )
            .await
            .unwrap_err()
            .status,
        403
    );
    f.api("POST", EXIT, Value::Null).await;
    assert!(f.calls.lock().iter().all(|c| c.method == Method::GET
        && c.uri.query().is_none()
        && !c.headers.contains_key("cookie")
        && !c.headers.contains_key("x-auth-session")
        && match c.path() {
            "/api/status" => c.bearer().is_empty(),
            "/api/user/self" => c.bearer() == "Bearer nap_synthetic",
            _ => false,
        }));
    assert_eq!(f.count("/api/user/self"), 1);
}

#[tokio::test]
async fn site_selection_does_not_retry_credentials_or_trust_an_invalid_status() {
    for reason in [
        "拒绝",
        "人机验证",
        "通行密钥",
        "密钥失效",
        "重定向",
        "额度单位缺失",
        "服务故障",
    ] {
        let f=Fixture::new(move |c|match c.path(){
            "/api/status"=>{
                let mut site=features();
                match reason{
                    "人机验证"=>site["turnstile_check"]=json!(true),
                    "密钥失效"=>site["password_login_encryption_enabled"]=json!(true),
                    "额度单位缺失"=>site["quota_per_unit"]=json!(0),
                    "服务故障"=>return Reply::raw(503,Value::Null),
                    "重定向"=>return Reply::raw(302,Value::Null).header("location","https://other.invalid/"),
                    _=>{}
                }
                ok(site)
            }
            "/api/user/login/encryption-key"=>ok(json!({"enabled":false})),
            "/api/user/login" if reason=="通行密钥"=>ok(json!({"require_verification":true,"flow_token":"sample-challenge","methods":[{"method":"passkey","available":true}]})),
            "/api/user/login"=>Reply::raw(200,json!({"success":false,"message":"sample-new-password sample-secret-field"})),
            _=>Reply::raw(404,Value::Null)
        }).await;
        f.seed(true, false);
        let old = f.core.db.get("phuketSession").unwrap();
        let err = handle(&f.core, "POST", LOGIN, input()).await.unwrap_err();
        forbid(&json!(err.message));
        assert!(f.core.db.get("phuketSession").unwrap() == old);
        assert_eq!(
            f.count("/api/user/login"),
            usize::from(matches!(reason, "拒绝" | "通行密钥"))
        );
        assert!(
            f.calls.lock().iter().all(|c| c.bearer().is_empty()
                && !c.headers.contains_key("cookie")
                && c.uri.query().is_none()
                && match c.path() {
                    "/api/status" | "/api/user/login/encryption-key" =>
                        c.method == Method::GET && c.body.is_null(),
                    "/api/user/login" => c.method == Method::POST,
                    _ => false,
                }),
            "站点识别失败时出现意外调用：{reason}"
        );
    }
}

#[tokio::test]
async fn invalid_rotations_never_overwrite_accounts_and_rejected_writes_are_not_replayed() {
    for mode in ["错号", "错会话", "限流", "失效", "写拒绝"] {
        let f = Fixture::new(move |c| match c.path() {
            "/api/status" => ok(features()),
            "/api/user/login" => grant(
                "sample-user-access",
                SID,
                9,
                "sample-rotation-only",
                if mode == "写拒绝" { 3600 } else { 15 },
            ),
            "/api/user/auth/refresh" => match mode {
                "错号" => grant("sample-rotated-access", SID, 10, "mock-new-refresh", 3600),
                "错会话" => grant("sample-rotated-access", OTHER, 9, "mock-new-refresh", 3600),
                "失效" => Reply::raw(401, json!({"success":false})),
                _ => Reply::raw(429, json!({"success":false})),
            },
            "/api/token/" => Reply::raw(401, json!({"success":false})),
            _ => Reply::raw(404, Value::Null),
        })
        .await;
        f.api("POST", LOGIN, input()).await;
        let old = f.core.db.get("phuketSession").unwrap();
        if mode == "写拒绝" {
            let active = Session::required(&f.core).unwrap();
            let err = active
                .panel("POST", "token/", &json!({"name":"合成"}))
                .await
                .unwrap_err();
            assert_eq!(err.status, 401);
            assert_eq!(f.count("/api/token/"), 1);
            assert_eq!(f.count("/api/user/auth/refresh"), 0);
        } else {
            assert!(handle(&f.core, "GET", ME, Value::Null).await.is_err());
            assert_eq!(f.count("/api/user/auth/refresh"), 1);
        }
        let current = f.core.db.get("phuketSession").unwrap();
        if mode == "失效" {
            assert!(current.is_null());
        } else {
            assert!(current == old);
        }
    }
}

#[tokio::test]
async fn credentials_are_bound_to_their_issuer_and_not_in_legacy_headers() {
    let f = Fixture::new(|_| Reply::raw(401, json!({}))).await;
    let mut state = newapi::test_session(&f.core, 9, 500000.);
    state["origin"] = json!("https://elsewhere.invalid");
    f.core.db.set("phuketSession", &state).unwrap();
    assert!(f.get("/api/phuket/status").await["authenticated"] == false);
    assert!(handle(&f.core, "GET", ME, Value::Null).await.is_err());
    state["origin"] = json!(f.core.base_url);
    state["account"]["id"] = json!(17);
    f.core.db.set("phuketSession", &state).unwrap();
    assert!(handle(&f.core, "GET", ME, Value::Null).await.is_err());
    assert!(f.calls.lock().is_empty());
}

#[tokio::test]
async fn public_groups_discover_once_without_signing_in_or_leaking_the_catalog() {
    let f=Fixture::new(|c|match c.path(){
        "/api/status"=>ok(features()),
        "/api/user/groups"=>ok(json!({"default":{"ratio":1,"desc":"普通"}})),
        "/api/pricing"=>ok(json!([{"model_name":"gpt-a","enable_groups":["default"],"supported_endpoint_types":["openai-response"]}])),
        _=>Reply::raw(404,Value::Null)
    }).await;
    let data = f.get("/api/phuket/groups").await;
    assert_eq!(data["authenticated"], false);
    assert_eq!(data["backend"], "newapi");
    assert_eq!(data["groups"][0]["name"], "default");
    assert!(allowed_models(&data["groups"][0]).is_empty());
    assert_eq!(f.count("/api/status"), 1);
    assert_eq!(f.count("/api/v1/model-plaza"), 0);
    assert_eq!(f.get("/api/phuket/status").await["backend"], "newapi");
    assert!(f.calls.lock().iter().all(|c| c.method == Method::GET
        && c.bearer().is_empty()
        && !c.headers.contains_key("cookie")));
}

fn workbench_site(c: &Call, online_ok: bool) -> Reply {
    match c.path() {
        "/api/status" => ok(features()),
        "/api/user/login" => grant("sample-user-access", SID, 9, "sample-rotation-only", 3600),
        "/api/user/self/groups" => ok(json!({"default":{"ratio":1,"desc":"普通"}})),
        "/api/user/models" => ok(json!(["gpt-a", "gpt-b"])),
        "/api/pricing" => ok(json!([
            {"model_name":"gpt-a","enable_groups":["default"],"supported_endpoint_types":["openai-response"]},
            {"model_name":"gpt-b","enable_groups":["default"],"supported_endpoint_types":["openai-response"]}
        ])),
        "/api/token/7" => ok(json!({
            "id":7,"user_id":9,"name":"模拟令牌","key":"abcd**********WXYZ","group":"default",
            "status":1,"created_time":500,"accessed_time":500,"expired_time":-1,
            "remain_quota":5000,"used_quota":0,"unlimited_quota":false,
            "model_limits_enabled":true,"model_limits":"gpt-b","allow_ips":"",
            "allow_user_quota_query":false,"auto_groups":null,"cross_group_retry":false
        })),
        "/api/phuket/workbench/7/models" => Reply::raw(
            200,
            json!({"object":"list","data":[
                {"id":"gpt-a"},{"id":"gpt-b"},{"id":"gpt-image-2"},{"id":"gpt-c"}
            ]}),
        ),
        "/api/phuket/workbench/7/chat/completions" if !online_ok => {
            Reply::raw(502, json!({"error":{"message":"sample-user-access"}}))
        }
        "/api/phuket/workbench/7/chat/completions" => event_stream(
            "data: {\"choices\":[{\"delta\":{\"content\":\"OK\"}}]}\n\ndata: [DONE]\n\n",
        ),
        "/api/token/7/key" => ok(json!({"key":format!("abcd{}WXYZ","n".repeat(40))})),
        "/v1/responses" => event_stream(
            "event: response.output_text.delta\ndata: {\"delta\":\"OK\"}\n\nevent: response.completed\ndata: {\"response\":{\"status\":\"completed\"}}\n\n",
        ),
        _ => Reply::raw(404, Value::Null),
    }
}

fn event_stream(body: &'static str) -> Reply {
    Reply {
        response: ([("content-type", "text/event-stream")], body).into_response(),
        wait: None,
    }
}

#[tokio::test]
async fn empty_authorized_groups_cannot_recreate_old_defaults_in_other_clients() {
    let f = Fixture::new(|c| match c.path() {
        "/api/user/self/groups" => ok(json!({})),
        _ => workbench_site(c, false),
    })
    .await;
    f.api("POST", LOGIN, input()).await;
    let data = f.get("/api/phuket/groups").await;
    assert_eq!(data["backend"], "newapi");
    assert_eq!(data["groups"], json!([]));
    let req = json!({"targets":["claude"],"groupId":32,"autoCreatePhuketKey":true});
    assert!(
        f.core
            .call("POST", "/api/image-prompt/apply", req)
            .await
            .is_err()
    );
    assert_eq!(f.count("/api/token/"), 0);
    assert_eq!(f.count("/api/v1/keys"), 0);
    assert!(f.core.db.snapshot().unwrap().is_empty());
}

#[tokio::test]
async fn visible_workbench_models_and_a_denied_provider_never_request_a_clear_key() {
    let f = Fixture::new(|c| workbench_site(c, false)).await;
    f.api("POST", LOGIN, input()).await;
    let id = newapi::keys::key_id(7).unwrap();
    let data = f
        .core
        .call(
            "GET",
            "/api/diagnostics/workbench-models",
            json!({"keyId":id}),
        )
        .await
        .unwrap();
    assert_eq!(data, json!([{"id":"gpt-b","label":"gpt-b"}]));
    let denied = json!({"keyId":id,"model":"gpt-a"});
    assert!(
        f.core
            .call("POST", "/api/diagnostics/connection", denied)
            .await
            .is_err()
    );
    let bad = json!({"appType":"codex","name":"测试","model":"gpt-a","protocol":"openai-responses",
        "phuketKeyId":id,"baseUrl":format!("{}/v1",f.core.base_url)});
    assert!(f.core.call("POST", "/api/providers", bad).await.is_err());
    assert_eq!(f.count("/api/token/7/key"), 0);
    assert_eq!(f.count("/api/phuket/workbench/7/chat/completions"), 0);
    assert_eq!(f.count("/v1/responses"), 0);
    assert!(f.core.db.snapshot().unwrap().is_empty());
}

#[tokio::test]
async fn workbench_first_only_then_bearer_scoped_key_and_no_replayed_inference() {
    for success in [false, true] {
        let f = Fixture::new(move |c| workbench_site(c, success)).await;
        f.api("POST", LOGIN, input()).await;
        let id = newapi::keys::key_id(7).unwrap();
        let req = json!({"keyId":id,"model":"gpt-b","localTarget":"direct"});
        let data = f
            .core
            .call("POST", "/api/diagnostics/connection", req)
            .await
            .unwrap();
        forbid(&data);
        assert!(!data.to_string().contains(&"n".repeat(40)));
        assert_eq!(
            data["overallStatus"],
            if success { "passed" } else { "online_failed" }
        );
        let calls = f.calls.lock();
        let posts: Vec<_> = calls.iter().filter(|c| c.method == Method::POST).collect();
        assert_eq!(posts.len(), if success { 4 } else { 2 });
        let wb = posts[1];
        assert_eq!(wb.path(), "/api/phuket/workbench/7/chat/completions");
        assert!(wb.bearer() == "Bearer sample-user-access");
        assert_eq!(wb.body["model"], "gpt-b");
        if success {
            assert_eq!(posts[2].path(), "/api/token/7/key");
            assert!(posts[2].bearer() == "Bearer sample-user-access");
            assert_eq!(posts[3].path(), "/v1/responses");
            assert!(posts[3].bearer() == format!("Bearer sk-abcd{}WXYZ", "n".repeat(40)));
            assert_eq!(posts[3].body["model"], "gpt-b");
        }
        assert!(calls.iter().all(|c| {
            [
                "x-user-ui-request",
                "x-api-key-id",
                "cookie",
                "new-api-user",
                "x-auth-session",
            ]
            .iter()
            .all(|k| !c.headers.contains_key(*k))
        }));
    }
}

#[tokio::test]
async fn refresh_retains_the_choice_but_never_adds_a_model_outside_the_token_catalog() {
    for mode in ["受限", "空", "故障"] {
        let f = Fixture::new(move |c| match c.path() {
            "/v1/models" if mode == "故障" => Reply::raw(503, Value::Null),
            "/v1/models" if mode == "空" => Reply::raw(200, json!({"data":[]})),
            "/v1/models" => Reply::raw(200, json!({"data":[{"id":"gpt-b"}]})),
            _ => workbench_site(c, false),
        })
        .await;
        f.api("POST", LOGIN, input()).await;
        let provider = f.provider("codex", "/v1", Some("gpt-a"));
        let id = provider["id"].as_str().unwrap();
        let group = newapi::catalog::group_id("default").unwrap();
        f.core
            .db
            .update_provider(
                id,
                &json!({"phuketGroupId":group,"availableModels":["gpt-a","gpt-b"]}),
            )
            .unwrap();
        let out = refresh_models(&f.core, &json!({"providerId":id}))
            .await
            .unwrap();
        forbid(&out);
        let after = f.core.db.provider(id).unwrap();
        assert_eq!(after["model"], "gpt-a");
        match mode {
            "故障" => {
                assert_eq!(after["availableModels"], json!(["gpt-a", "gpt-b"]));
                assert_eq!(out["errors"].as_array().unwrap().len(), 1);
            }
            "空" => assert_eq!(after["availableModels"], json!([])),
            _ => assert_eq!(after["availableModels"], json!(["gpt-b"])),
        }
        assert_eq!(f.count("/v1/models"), 1);
        assert_eq!(f.count("/api/user/models"), 0);
    }
}

#[tokio::test]
async fn provider_usage_separates_wallet_and_key_and_uses_the_configured_unit() {
    for wallet in [false, true] {
        let f=Fixture::new(move |c|match c.path(){
            "/api/usage/token/"=>{
                let mut row=json!({"object":"token_usage","name":"sample-secret-field","total_granted":500000,"total_used":125000,
                    "total_available":375000,"unlimited_quota":wallet});
                if wallet {row["user_quota"]=json!({"total_available":2500000});}
                Reply::raw(200,json!({"code":true,"data":row}))
            },
            _=>workbench_site(c,false)
        }).await;
        if wallet {
            f.api("POST", LOGIN, input()).await;
        }
        let p = f.provider("claude", "", None);
        let id = p["id"].as_str().unwrap();
        let group = newapi::catalog::group_id("default").unwrap();
        let p = f
            .core
            .db
            .update_provider(id, &json!({"phuketGroupId":group}))
            .unwrap();
        let view = providers::usage(&f.core, &p).await.unwrap();
        forbid(&view);
        assert_eq!(view["totalActualCost"], 0.5);
        if wallet {
            assert_eq!(view["balance"], 10.0);
            assert!(view["remaining"].is_null());
        } else {
            assert!(view["balance"].is_null());
            assert_eq!(view["remaining"], 1.5);
        }
        assert_eq!(f.count("/api/usage/token/"), 1);
        assert_eq!(f.count("/v1/usage"), 0);
        assert_eq!(f.count("/api/status"), 1);
        assert!(
            f.calls
                .lock()
                .iter()
                .filter(|c| c.path() == "/api/usage/token/")
                .all(|c| c.bearer() == "Bearer sample-provider-credential"
                    && !c.headers.contains_key("cookie")
                    && !c.headers.contains_key("x-api-key")
                    && !c.headers.contains_key("x-goog-api-key")
                    && c.uri.query().is_none())
        );
    }
}

#[tokio::test]
async fn old_html_shell_is_not_a_login_endpoint_and_requires_independent_public_confirmation() {
    for legacy in [false, true] {
        let f = Fixture::new(move |c| match c.path() {
            "/api/status" => Reply {
                response: axum::response::Html("<html>首页</html>").into_response(),
                wait: None,
            },
            "/api/v1/settings/public" if legacy => {
                Reply::data(json!({"registration_enabled":false}))
            }
            "/api/v1/auth/login" => Reply::data(json!({"access_token":"sample-user-access"})),
            "/api/v1/user/agreement" => Reply::data(json!({"required":false})),
            "/api/v1/auth/me" => Reply::data(json!({"id":7,"email":"user@example.test"})),
            _ => Reply::raw(404, Value::Null),
        })
        .await;
        let status = handle(
            &f.core,
            "POST",
            LOGIN,
            json!({"email":"user@example.test","password":"sample-new-password"}),
        )
        .await;
        assert_eq!(status.is_ok(), legacy);
        assert_eq!(f.count("/api/v1/auth/login"), usize::from(legacy));
        assert_eq!(f.count("/api/user/login"), 0);
        assert!(
            f.calls
                .lock()
                .iter()
                .take(2)
                .all(|c| c.method == Method::GET
                    && c.bearer().is_empty()
                    && c.body.is_null()
                    && !c.headers.contains_key("cookie"))
        );
    }
}

#[tokio::test]
async fn unconfirmed_signout_never_restores_credentials_or_reports_remote_success() {
    for mode in ["不匹配", "未认证", "断开"] {
        let f = Fixture::new(move |c| match c.path() {
            "/api/user/auth/logout" => match mode {
                "不匹配" => ok(json!({"revoked_sid":OTHER})),
                "未认证" => Reply::raw(401, Value::Null),
                _ => Reply::raw(503, Value::Null),
            },
            _ => workbench_site(c, false),
        })
        .await;
        f.api("POST", LOGIN, input()).await;
        let error = handle(&f.core, "POST", EXIT, Value::Null)
            .await
            .unwrap_err();
        assert_eq!(error.code, "LOGOUT_LOCAL_ONLY");
        assert!(f.core.db.get("phuketSession").unwrap().is_null());
        assert_eq!(f.count("/api/user/auth/logout"), 1);
        assert_eq!(f.count("/api/user/auth/refresh"), 0);
    }
}

#[tokio::test]
async fn new_password_is_preserved_and_no_legacy_agreement_is_sent() {
    let f = Fixture::new(|c| workbench_site(c, false)).await;
    let pass = "  合成\u{200b}口令  ";
    let v = f
        .api(
            "POST",
            LOGIN,
            json!({"username":"tester","password":pass,"acceptAgreement":true}),
        )
        .await;
    forbid(&v);
    assert_eq!(f.calls.lock().len(), 2);
    assert!(
        f.calls
            .lock()
            .last()
            .is_some_and(|c| c.path() == "/api/user/login"
                && c.body == json!({"username":"tester","password":pass}))
    );
    let err = handle(&f.core, "POST", EXIT, Value::Null)
        .await
        .unwrap_err();
    assert_eq!(err.code, "LOGOUT_LOCAL_ONLY");
    assert!(f.core.db.get("phuketSession").unwrap().is_null());
}
