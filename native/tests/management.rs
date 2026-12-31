//! 使用空白工作区、合成业务数据及回环端口，验证桌面/HTTP 共享处理链。
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request},
};
use phuket_switch::{Core, api, db, runtime::Runtime};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use tower::ServiceExt;

fn sandbox() -> (tempfile::TempDir, Core) {
    let temp = tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
    let root = temp.path();
    let core = Core::new(root.join("user"), root.join("data"), root.join("resources")).unwrap();
    (temp, core)
}

async fn send(core: &Core, request: Request<Body>) -> (u16, Value) {
    let response = api::router(core.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    let status = response.status().as_u16();
    let body = to_bytes(response.into_body(), 4 << 20).await.unwrap();
    let parsed = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    (status, parsed)
}
async fn call(core: &Core, method: &str, path: &str, body: Value, status: u16) -> Value {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "127.0.0.1:15720");
    let body = if body.is_null() {
        Body::empty()
    } else {
        request = request.header("content-type", "application/json; charset=utf-8");
        Body::from(serde_json::to_vec(&body).unwrap())
    };
    let (code, result) = send(core, request.body(body).unwrap()).await;
    assert_eq!(code, status, "{method} {path}：{}", result["error"]);
    result
}

fn example(app: &str, name: &str, model: &str) -> Value {
    json!({"appType":app,"name":name,"model":model,"protocol":phuket_switch::protocol_for(app),
        "baseUrl":"http://127.0.0.1:1/v1","apiKey":"synthetic-example-only-for-local-tests",
        "availableModels":[model,"same-model"],"priority":3})
}

#[test]
fn contract_is_identical_to_legacy_management_reference() {
    let doc = include_str!("../../shared/api-contract.md");
    let mut expected = BTreeSet::new();
    for line in doc
        .lines()
        .filter(|s| s.starts_with("| ") && s.contains(" /api/"))
    {
        let mut columns = line
            .split('|')
            .skip(1)
            .map(|s| s.trim().trim_matches('\u{60}'));
        let (method, path) = columns.next().unwrap().split_once(' ').unwrap();
        let empty = columns.next().unwrap() == "NoBody";
        let code = columns.next().and_then(|s| s.parse::<u16>().ok()).unwrap();
        assert!(expected.insert((method, path, code, empty)));
    }
    assert_eq!(expected.len(), 90);
    assert_eq!(expected.len(), api::contract::ROUTES.len());
    assert_eq!(expected, api::contract::ROUTES.iter().copied().collect());
}

#[tokio::test]
async fn http_boundary_rejects_cross_site_and_desktop_only_actions() {
    let (_temp, core) = sandbox();
    let health = call(&core, "GET", "/api/health", Value::Null, 200).await;
    assert_eq!(
        health,
        json!({"ok":true,"app":"phuket-switch","apiVersion":1})
    );
    assert!(
        call(&core, "HEAD", "/api/health", Value::Null, 200)
            .await
            .is_null()
    );
    for (host, origin, site) in [
        (None, None, None),
        (Some("external.invalid"), None, None),
        (
            Some("127.0.0.1:15720"),
            Some("https://example.invalid"),
            None,
        ),
        (Some("localhost"), None, Some("cross-site")),
    ] {
        let mut req = Request::builder().uri("/api/health");
        if let Some(h) = host {
            req = req.header("host", h)
        }
        if let Some(o) = origin {
            req = req.header("origin", o)
        }
        if let Some(s) = site {
            req = req.header("sec-fetch-site", s)
        }
        let (code, response) = send(&core, req.body(Body::empty()).unwrap()).await;
        assert_eq!(code, 403);
        assert_eq!(response["error"]["code"], "LOOPBACK_ONLY");
    }
    for path in [
        "/api/desktop/accounts/list",
        "/api/desktop/updates/state",
        "/api/desktop/report",
        "/api/desktop/health",
        "/api/desktop/backups/preview",
    ] {
        call(&core, "GET", path, Value::Null, 404).await;
    }
    for path in [
        "/api/desktop/accounts/add",
        "/api/desktop/accounts/threads",
        "/api/desktop/accounts/continue",
        "/api/desktop/accounts/transcript",
        "/api/desktop/routes/apply",
        "/api/desktop/backups/restore",
        "/api/desktop/backups/rescue",
        "/api/desktop/updates/install",
        "/api/desktop/updates/check",
    ] {
        call(&core, "POST", path, json!({}), 404).await;
    }
    for (mime, data, expected) in [
        ("text/plain", "{}".to_string(), 415),
        ("application/json", "[".into(), 400),
        ("application/json", " ".repeat(2 * 1024 * 1024 + 1), 413),
    ] {
        let req = Request::builder()
            .method(Method::PUT)
            .uri("/api/settings")
            .header("host", "127.0.0.1")
            .header("content-type", mime)
            .body(Body::from(data))
            .unwrap();
        assert_eq!(send(&core, req).await.0, expected);
    }
    call(&core, "GET", "/api/health?extra=1", Value::Null, 400).await;
    call(
        &core,
        "GET",
        "/api/proxy/logs?limit=1&limit=2",
        Value::Null,
        400,
    )
    .await;
    call(&core, "GET", "/api/proxy/logs?limit=1001", Value::Null, 400).await;
    call(
        &core,
        "PUT",
        "/api/settings",
        json!({"backupBeforeSwitch":"false"}),
        400,
    )
    .await;
    assert!(core.db.get("settings").unwrap()["backupBeforeSwitch"] == true);
}

#[tokio::test]
async fn public_views_and_preview_never_publish_provider_keys_or_write_files() {
    let (_temp, core) = sandbox();
    let req = example("codex", "示意供应商", "gpt-example");
    let created = call(&core, "POST", "/api/providers", req.clone(), 201).await;
    let id = created["id"].as_str().unwrap();
    let up = format!("/api/providers/{id}");
    assert!(!created["maskedKey"].as_str().unwrap().is_empty());
    assert!(created.get("apiKey").is_none());
    for value in [
        call(
            &core,
            "GET",
            "/api/providers?appType=codex",
            Value::Null,
            200,
        )
        .await,
        call(
            &core,
            "POST",
            &format!("{up}/activate"),
            json!({"applyToSystem":false}),
            200,
        )
        .await,
        call(
            &core,
            "GET",
            &format!("{up}/preview-diff"),
            Value::Null,
            200,
        )
        .await,
        call(&core, "GET", "/api/overview", Value::Null, 200).await,
    ] {
        assert!(!value.to_string().contains(req["apiKey"].as_str().unwrap()));
    }
    assert!(!core.home.join(".codex/config.toml").exists());
    let p = call(&core, "PUT", &up, json!({"name":"改名"}), 200).await;
    assert_eq!(p["name"], "改名");
    assert_eq!(core.db.provider(id).unwrap()["apiKey"], req["apiKey"]);
    call(
        &core,
        "PUT",
        &up,
        json!({"baseUrl":"https://example.invalid/v1"}),
        400,
    )
    .await;
    call(&core, "PUT", &up, json!({"phuketGroupId":18}), 400).await;
    call(&core, "PUT", &up, json!({"appType":"claude"}), 400).await;
    call(
        &core,
        "PUT",
        &up,
        json!({"baseUrl":"https://example.invalid/v1","phuketKeyId":17}),
        400,
    )
    .await;
    call(&core, "DELETE", &up, Value::Null, 409).await;
    assert_eq!(core.db.provider(id).unwrap()["baseUrl"], req["baseUrl"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn concurrent_activation_is_exclusive_and_deletion_cleans_references() {
    let (_temp, core) = sandbox();
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..12 {
        let c = core.clone();
        tasks.spawn(async move {
            let p = call(
                &c,
                "POST",
                "/api/providers",
                example("codex", &format!("供应商{i}"), "gpt-example"),
                201,
            )
            .await;
            let id = p["id"].as_str().unwrap();
            call(
                &c,
                "POST",
                &format!("/api/providers/{id}/activate"),
                json!({"applyToSystem":false}),
                200,
            )
            .await;
        });
    }
    while let Some(done) = tasks.join_next().await {
        done.unwrap();
    }
    let snapshot = core.db.snapshot().unwrap();
    assert_eq!(snapshot.len(), 12);
    assert_eq!(
        snapshot
            .iter()
            .filter(|item| item["isCurrent"] == true)
            .count(),
        1
    );
    let previous = snapshot
        .iter()
        .find(|item| item["isCurrent"] == false)
        .unwrap();
    let id = previous["id"].as_str().unwrap();
    let route = json!({"sourceClient":"claude","enabled":true,"sourceModel":"*","targetProviderId":id,"targetModel":"gpt-example"});
    call(
        &core,
        "PUT",
        "/api/routes",
        json!({"rules":[route.clone()]}),
        200,
    )
    .await;
    let mut duplicate = route;
    duplicate["id"] = json!("相同编号");
    call(
        &core,
        "PUT",
        "/api/routes",
        json!({"rules":[duplicate.clone(),duplicate]}),
        400,
    )
    .await;
    let mut fast = db::fast_defaults();
    fast["astraOnlyProviderId"] = json!(id);
    fast["routeAstraToOnlyAstra"] = json!(true);
    call(
        &core,
        "PUT",
        "/api/fast-mode",
        json!({"config":fast,"applyToCodex":false}),
        200,
    )
    .await;
    core.db
        .set("nativeCacheProfiles", &json!([{"providerId":id}]))
        .unwrap();
    core.db
        .set("aiAssistant", &json!({"providerId":id}))
        .unwrap();
    let changed = call(
        &core,
        "PUT",
        &format!("/api/providers/{id}"),
        json!({"model":"new-model","phuketGroupId":100,"apiKey":"second-synthetic-key"}),
        200,
    )
    .await;
    assert_eq!(changed["id"], id);
    assert_eq!(
        core.db.get("modelRoutes").unwrap()[0]["targetProviderId"],
        id
    );
    assert!(
        call(
            &core,
            "DELETE",
            &format!("/api/providers/{id}"),
            Value::Null,
            204
        )
        .await
        .is_null()
    );
    assert_eq!(core.db.get("modelRoutes").unwrap(), json!([]));
    assert_eq!(core.db.get("nativeCacheProfiles").unwrap(), json!([]));
    assert!(core.db.get("aiAssistant").unwrap()["providerId"].is_null());
    assert_eq!(
        core.db.get("fastMode").unwrap()["routeAstraToOnlyAstra"],
        false
    );
    assert!(
        core.db.get("settings").unwrap()["defaultGptFastConfig"]["astraOnlyProviderId"].is_null()
    );
    assert_eq!(core.db.snapshot().unwrap().len(), 11);
    assert_eq!(snapshot.len(), 12);
}

#[tokio::test]
async fn fast_settings_reject_invalid_limits_and_do_not_implicitly_write_codex() {
    let (_temp, core) = sandbox();
    let url = "/api/fast-mode";
    let before = core.db.get("fastMode").unwrap();
    for value in [
        json!({"codexContextWindow":32000,"codexAutoCompactTokenLimit":32000}),
        json!({"codexContextWindow":30000}),
        json!({"codexContextWindow":2000001}),
        json!({"codexAutoCompactTokenLimit":0}),
        json!({"speedMode":"wrong"}),
        json!({"ultraFastProviderId":"不存在"}),
        json!({"fastModelMap":{"gpt-x":""}}),
    ] {
        call(&core, "PUT", url, json!({"config":value}), 400).await;
    }
    call(
        &core,
        "PUT",
        url,
        json!({"config":{"speedMode":"standard"},"applyToCodex":true}),
        409,
    )
    .await;
    assert_eq!(core.db.get("fastMode").unwrap(), before);
    let c = core
        .db
        .create_provider(&example("codex", "测试", "gpt-example"))
        .unwrap();
    core.db
        .set_current("codex", c["id"].as_str().unwrap())
        .unwrap();
    for (mode, tier) in [
        ("standard", "default"),
        ("fast", "priority"),
        ("ultrafast", "ultrafast"),
    ] {
        let mut cfg = before.clone();
        cfg["speedMode"] = mode.into();
        let value = call(
            &core,
            "PUT",
            url,
            json!({"config":cfg,"applyToCodex":false}),
            200,
        )
        .await;
        assert_eq!(value["config"]["serviceTier"], tier);
        assert_eq!(value["system"]["applied"], false);
    }
    assert!(!core.home.join(".codex/config.toml").exists());
    let data = json!({"config":{"codexContextWindow":500000,"codexAutoCompactTokenLimit":450000},"applyToCodex":true});
    let saved = call(&core, "PUT", url, data, 200).await;
    assert_eq!(saved["system"]["applied"], true);
    let file = std::fs::read_to_string(core.home.join(".codex/config.toml")).unwrap();
    assert!(file.contains("500000") && file.contains("450000"));
}

const SETUP_ASTRA: &str = "/api/fast-mode/setup-astra-only";

fn grouped(core: &Core, app: &str, alias: &str, group: &str, id: i64) -> Value {
    let mut p = example(app, alias, "gpt-6.3-astra");
    p["phuketGroupId"] = json!(id);
    p["phuketGroupName"] = json!(group);
    core.db.create_provider(&p).unwrap()
}

#[tokio::test]
async fn astra_bindings_survive_reopen_and_removing_one_preserves_the_other() {
    let (_tmp, core) = sandbox();
    let ordinary = grouped(&core, "codex", "日常", "Only Astra", 155);
    let vip = grouped(&core, "codex", "专属", "VIP Only Astra", 724);
    let main = grouped(&core, "codex", "主线", "VIP Pro 500", 142);
    let cfg = json!({"routeAstraToOnlyAstra":true,"astraOnlyProviderId":ordinary["id"],"vipAstraOnlyProviderId":vip["id"]});
    let pid = main["id"].as_str().unwrap();
    core.db.set_current("codex", pid).unwrap();
    core.db
        .update_provider(pid, &json!({"codexFastConfig":cfg}))
        .unwrap();
    call(&core, "PUT", "/api/fast-mode", json!({"config":cfg}), 200).await;
    let db = db::Db::open(&core.data).unwrap();
    assert_eq!(
        db.get("fastMode").unwrap()["vipAstraOnlyProviderId"],
        vip["id"]
    );
    db.delete_provider(ordinary["id"].as_str().unwrap())
        .unwrap();
    for prefs in [
        db.get("fastMode").unwrap(),
        db.get("settings").unwrap()["defaultGptFastConfig"].clone(),
        db.provider(pid).unwrap()["codexFastConfig"].clone(),
    ] {
        assert!(prefs["astraOnlyProviderId"].is_null());
        assert_eq!(prefs["vipAstraOnlyProviderId"], vip["id"]);
        assert_eq!(prefs["routeAstraToOnlyAstra"], true);
    }
}

#[tokio::test]
async fn astra_setup_follows_codex_then_native_and_keeps_both_bindings() {
    let (_temp, core) = sandbox();
    let primary = grouped(&core, "codex", "VIP Only Astra", "Pro 500", 49);
    let native = grouped(&core, "gpt-native", "常用线路", "VIP Pro 500", 142);
    let regular = grouped(&core, "codex", "VIP Only Astra", "Only Astra", 155);
    let vip = grouped(
        &core,
        "gpt-native",
        "普通别名",
        "VIP Only Astra",
        5_103_401_333,
    );
    let ultra = grouped(&core, "codex", "高速", "UltraFast", 153);
    let mut cfg = db::fast_defaults();
    cfg["ultraFastProviderId"] = ultra["id"].clone();
    core.db.set("fastMode", &cfg).unwrap();
    core.db
        .set_current("gpt-native", native["id"].as_str().unwrap())
        .unwrap();
    let wrong = json!({"vip":false,"enableProxyTakeover":false});
    call(&core, "POST", SETUP_ASTRA, wrong.clone(), 409).await;
    assert_eq!(core.db.get("fastMode").unwrap(), cfg);
    let first = call(
        &core,
        "POST",
        SETUP_ASTRA,
        json!({"vip":true,"enableProxyTakeover":false}),
        200,
    )
    .await;
    assert_eq!(first["provider"]["id"], vip["id"]);
    assert_eq!(first["fastMode"]["vipAstraOnlyProviderId"], vip["id"]);
    assert!(first["fastMode"]["astraOnlyProviderId"].is_null());
    assert!(core.db.current("codex").unwrap().is_none());
    let id = primary["id"].as_str().unwrap();
    core.db.set_current("codex", id).unwrap();
    let second = call(&core, "POST", SETUP_ASTRA, wrong, 200).await;
    assert_eq!(second["provider"]["id"], regular["id"]);
    let fast = &second["fastMode"];
    assert_eq!(fast["astraOnlyProviderId"], regular["id"]);
    assert_eq!(fast["vipAstraOnlyProviderId"], vip["id"]);
    assert_eq!(fast["routeAstraToOnlyAstra"], true);
    assert_eq!(fast["ultraFastProviderId"], ultra["id"]);
    assert_eq!(
        &core.db.get("settings").unwrap()["defaultGptFastConfig"],
        fast
    );
    assert_eq!(core.db.current("codex").unwrap().unwrap()["id"], id);
    assert_eq!(core.db.snapshot().unwrap().len(), 5);
}

#[tokio::test]
async fn astra_setup_migrates_old_vip_before_replacing_the_regular_slot() {
    let (_temp, core) = sandbox();
    let main = grouped(&core, "codex", "主线", "Pro 500", 49);
    let ordinary = grouped(&core, "codex", "普通", "Only Astra", 155);
    let vip = grouped(&core, "codex", "贵宾", "VIP Only Astra", 724);
    let mut old = db::fast_defaults();
    old.as_object_mut()
        .unwrap()
        .remove("vipAstraOnlyProviderId");
    old["astraOnlyProviderId"] = vip["id"].clone();
    old["routeAstraToOnlyAstra"] = json!(true);
    core.db.set("fastMode", &old).unwrap();
    let id = main["id"].as_str().unwrap();
    core.db.set_current("codex", id).unwrap();
    old["codexContextWindow"] = json!(320000);
    core.db
        .update_provider(id, &json!({"codexFastConfig": old}))
        .unwrap();
    let result = call(
        &core,
        "POST",
        SETUP_ASTRA,
        json!({"enableProxyTakeover":false}),
        200,
    )
    .await;
    let pref = &core.db.provider(id).unwrap()["codexFastConfig"];
    for cfg in [&result["fastMode"], pref] {
        assert_eq!(cfg["vipAstraOnlyProviderId"], vip["id"]);
        assert_eq!(cfg["astraOnlyProviderId"], ordinary["id"]);
        assert_eq!(cfg["routeAstraToOnlyAstra"], true);
    }
    assert_eq!(pref["codexContextWindow"], 320000);
    let url = "/api/fast-mode";
    for bad in [
        json!({"astraOnlyProviderId":vip["id"]}),
        json!({"vipAstraOnlyProviderId":ordinary["id"]}),
        json!({"vipAstraOnlyProviderId":main["id"]}),
        json!({"vipAstraOnlyProviderId":"不存在"}),
    ] {
        call(&core, "PUT", url, json!({"config":bad}), 400).await;
        call(
            &core,
            "PUT",
            "/api/settings",
            json!({"defaultGptFastConfig":bad}),
            400,
        )
        .await;
        call(
            &core,
            "PUT",
            &format!("/api/providers/{id}"),
            json!({"codexFastConfig":bad}),
            400,
        )
        .await;
    }
    assert_eq!(core.db.get("fastMode").unwrap(), result["fastMode"]);
    let saved = call(
        &core,
        "PUT",
        url,
        json!({"config":{"astraOnlyProviderId":null,"routeAstraToOnlyAstra":true}}),
        200,
    )
    .await;
    assert!(saved["config"]["astraOnlyProviderId"].is_null());
    assert_eq!(saved["config"]["vipAstraOnlyProviderId"], vip["id"]);
    assert_eq!(
        core.db.provider(id).unwrap()["codexFastConfig"]["vipAstraOnlyProviderId"],
        vip["id"]
    );
}

#[tokio::test]
async fn astra_setup_defaults_to_regular_and_never_falls_back_from_vip() {
    let (_temp, core) = sandbox();
    let regular = grouped(&core, "codex", "VIP Only Astra", "Only Astra", 155);
    let vip_main = grouped(&core, "codex", "普通别名", "VIP Pro 500", 142);
    call(&core, "POST", SETUP_ASTRA, json!({"vip":"true"}), 400).await;
    call(
        &core,
        "POST",
        "/api/fast-mode/setup-ultrafast",
        json!({"vip":false}),
        400,
    )
    .await;
    let setup = json!({"enableProxyTakeover":false});
    let first = call(&core, "POST", SETUP_ASTRA, setup.clone(), 200).await;
    assert_eq!(first["provider"]["id"], regular["id"]);
    core.db
        .set_current("codex", vip_main["id"].as_str().unwrap())
        .unwrap();
    let error = call(&core, "POST", SETUP_ASTRA, setup, 401).await;
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("VIP Only Astra")
    );
    assert_eq!(core.db.get("fastMode").unwrap(), first["fastMode"]);
    assert_eq!(core.db.snapshot().unwrap().len(), 2);
}

#[tokio::test]
async fn astra_setup_checks_authorized_directory_before_using_any_key() {
    use axum::{Json, Router, http::Uri};
    use std::sync::{Arc, Mutex};

    // 集成测试链接正式凭据保护层。仅在 Windows 用 DPAPI 处理合成会话，不访问系统钥匙串。
    for new_api in [false, true] {
        if new_api && !cfg!(windows) {
            continue;
        }
        let (_temp, mut core) = sandbox();
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        core.base_url = format!("http://{}", socket.local_addr().unwrap());
        core.client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let keys = Arc::new(Mutex::new(Vec::new()));
        let calls = keys.clone();
        let router = Router::new().fallback(move |method: Method, uri: Uri| {
            let calls = calls.clone();
            async move {
                let path = uri.path();
                if path.starts_with("/api/token") || path.starts_with("/api/v1/keys") {
                    calls.lock().unwrap().push(format!("{method} {path}"));
                }
                let token = json!({
                    "id":7,"user_id":9,"name":"合成样本","key":"abcd**********WXYZ",
                    "group":"VIP Only Astra","status":1,"created_time":500,"accessed_time":500,
                    "expired_time":-1,"remain_quota":5000,"used_quota":0,"unlimited_quota":false,
                    "model_limits_enabled":false,"model_limits":"","allow_ips":"",
                    "allow_user_quota_query":false,"auto_groups":null,"cross_group_retry":false
                });
                let data = match path {
                    "/api/v1/model-plaza" => json!({"groups":[
                        {"id":155,"name":"Only Astra","platform":"openai","status":"active"},
                        {"id":721,"name":"VIP Only Astra","status":"disabled"},
                        {"id":722,"name":"VIP Only Astra","status":"active","operating_access":{"allowed":false}},
                        {"id":723,"name":"VIP Only Astra","status":"active","is_exclusive":true}
                    ]}),
                    "/api/v1/groups/available" => json!([
                        {"id":724,"name":"VIP Only Astra","platform":"openai","status":"active",
                         "is_exclusive":true,"models":[{"name":"gpt-6.3-astra"}]}
                    ]),
                    "/api/v1/groups/rates" => json!({}),
                    "/api/v1/keys" => json!({"total":2,"items":[
                        {"id":8,"group_id":155,"status":"active","key":"synthetic-ordinary"},
                        {"id":7,"group_id":724,"status":"active","key":"synthetic-vip"}
                    ]}),
                    "/api/status" => json!({"setup":true,"version":"mock","quota_per_unit":500000,
                        "password_login_enabled":true,"password_login_encryption_enabled":false,"turnstile_check":false}),
                    "/api/user/self" => json!({"id":9,"username":"tester","group":"default",
                        "status":1,"quota":50000,"used_quota":0,"request_count":0}),
                    "/api/user/self/groups" => json!({"Only Astra":{},"VIP Only Astra":{}}),
                    "/api/user/models" => json!(["gpt-6.3-astra"]),
                    "/api/pricing" => json!([{"model_name":"gpt-6.3-astra",
                        "enable_groups":["all"],"supported_endpoint_types":["openai-response"]}]),
                    "/api/token/" => json!({"page":1,"page_size":100,"total":1,"items":[token]}),
                    "/api/token/7" => token,
                    "/api/token/7/key" => json!({"key":format!("abcd{}WXYZ","n".repeat(40))}),
                    _ => panic!("意外的本机模拟请求：{method} {path}"),
                };
                Json(if new_api {
                    json!({"success":true,"message":"","data":data})
                } else {
                    json!({"code":0,"data":data})
                })
            }
        });
        let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        if new_api {
            call(
                &core,
                "POST",
                "/api/phuket/login",
                json!({"token":"nap_synthetic"}),
                200,
            )
            .await;
        } else {
            core.db
                .set(
                    "phuketSession",
                    &json!({"token":"synthetic-session","account":{"id":9,"allowed_groups":[724]}}),
                )
                .unwrap();
        }
        let main = grouped(&core, "codex", "测试主线", "VIP Pro 500", 142);
        core.db
            .set_current("codex", main["id"].as_str().unwrap())
            .unwrap();
        let catalog = call(&core, "GET", "/api/phuket/groups", Value::Null, 200).await;
        let groups = catalog["groups"].as_array().unwrap();
        let regular = &groups.iter().find(|g| g["name"] == "Only Astra").unwrap()["id"];
        let target = &groups
            .iter()
            .find(|g| g["name"] == "VIP Only Astra" && (new_api || g["id"] == 724))
            .unwrap()["id"];
        for wrong in [regular.clone(), json!(721), json!(722), json!(723)] {
            call(
                &core,
                "POST",
                SETUP_ASTRA,
                json!({"groupId":wrong,"autoCreatePhuketKey":true,"enableProxyTakeover":false}),
                400,
            )
            .await;
        }
        assert!(keys.lock().unwrap().is_empty());
        assert_eq!(core.db.snapshot().unwrap().len(), 1);
        let saved = call(
            &core,
            "POST",
            SETUP_ASTRA,
            json!({"vip":true,"enableProxyTakeover":false}),
            200,
        )
        .await;
        assert_eq!(&saved["provider"]["phuketGroupId"], target);
        assert_eq!(saved["provider"]["phuketGroupName"], "VIP Only Astra");
        assert!(saved["provider"].get("apiKey").is_none());
        assert_eq!(
            saved["fastMode"]["vipAstraOnlyProviderId"],
            saved["provider"]["id"]
        );
        assert!(saved["fastMode"]["astraOnlyProviderId"].is_null());
        let expected = if new_api {
            vec![
                "GET /api/token/",
                "GET /api/token/7",
                "POST /api/token/7/key",
            ]
        } else {
            vec!["GET /api/v1/keys"]
        };
        assert_eq!(*keys.lock().unwrap(), expected);
        server.abort();
        let _ = server.await;
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test]
async fn ultrafast_menu_when_unselected_uses_a_normal_codex_provider_and_enables_takeover() {
    let (_temp, core) = sandbox();
    let mut cfg = core.db.get("proxySettings").unwrap();
    cfg["port"] = json!(free_port());
    core.db.set("proxySettings", &cfg).unwrap();
    let mut dedicated = example("codex", "UltraFast 专属", "gpt-example");
    dedicated["phuketGroupId"] = json!(154);
    let upper = core.db.create_provider(&dedicated).unwrap();
    let normal = core
        .db
        .create_provider(&example("codex", "普通线路", "gpt-normal"))
        .unwrap();
    let result = call(
        &core,
        "POST",
        "/api/fast-mode/setup-ultrafast",
        json!({"enableCodexMenu":true,"applyToCodex":true}),
        200,
    )
    .await;
    assert_eq!(result["fastMode"]["ultraFastProviderId"], upper["id"]);
    assert_eq!(result["fastMode"]["catalogSpeedVariants"], true);
    assert!(result["system"]["applied"] == true);
    assert_eq!(
        core.db.current("codex").unwrap().unwrap()["id"],
        normal["id"]
    );
    assert!(core.proxy_status().unwrap()["takeover"]["codex"] == true);
    assert!(core.proxy_status().unwrap()["running"] == true);
    let text = std::fs::read_to_string(core.home.join(".codex/config.toml")).unwrap();
    assert!(text.contains(&format!("127.0.0.1:{}", cfg["port"])));
    assert!(!text.contains("synthetic-example-only"));
    core.close().await;
}
#[tokio::test]
async fn occupied_proxy_port_does_not_activate_the_wrong_profile() {
    let (_temp, core) = sandbox();
    let blocker = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut cfg = core.db.get("proxySettings").unwrap();
    cfg["port"] = json!(blocker.local_addr().unwrap().port());
    core.db.set("proxySettings", &cfg).unwrap();
    let mut dedicated = example("codex", "仅 Astra", "gpt-example");
    dedicated["phuketGroupId"] = json!(155);
    core.db.create_provider(&dedicated).unwrap();
    assert!(
        core.call(
            "POST",
            "/api/fast-mode/setup-astra-only",
            json!({"enableProxyTakeover":true})
        )
        .await
        .is_err()
    );
    assert!(core.db.current("codex").unwrap().is_none());
    assert!(core.db.get("fastMode").unwrap()["astraOnlyProviderId"].is_null());
    assert!(!core.home.join(".codex/config.toml").exists());
    assert!(core.proxy_status().unwrap()["running"] == false);
    drop(blocker);
    core.close().await;
}
#[tokio::test]
async fn auto_routes_are_repeatable_and_preserve_manual_overrides() {
    let (_temp, core) = sandbox();
    for app in ["claude", "codex", "gemini"] {
        core.db
            .create_provider(&example(app, app, &format!("{app}-model")))
            .unwrap();
    }
    let before = core.db.providers(Some("claude")).unwrap().remove(0);
    let route = json!({"sourceClient":"codex","enabled":false,"sourceModel":"same-model","targetProviderId":before["id"],"targetModel":"manual"});
    call(&core, "PUT", "/api/routes", json!({"rules":[route]}), 200).await;
    let all = call(&core, "POST", "/api/routes/auto-populate", json!({}), 200).await;
    assert_eq!(all["addedCount"], 3);
    assert_eq!(all["rules"][0]["targetModel"], "manual");
    assert_eq!(all["rules"][0]["enabled"], false);
    let again = call(&core, "POST", "/api/routes/auto-populate", json!({}), 200).await;
    assert_eq!(again["addedCount"], 0);
    assert_eq!(again["rules"], all["rules"]);
    call(
        &core,
        "POST",
        "/api/routes/auto-populate",
        json!({"syncCodexCatalog":true}),
        409,
    )
    .await;
    let gemini = core.db.providers(Some("gemini")).unwrap().remove(0);
    let mut rule = json!({"sourceClient":"codex","enabled":true,"sourceModel":"g","targetModel":"gemini-model","targetProviderId":gemini["id"]});
    call(&core, "PUT", "/api/routes", json!({"rules":[rule]}), 400).await;
    assert_eq!(core.db.get("modelRoutes").unwrap(), all["rules"]);
    rule["sourceClient"] = "deepseek-harness".into();
    call(&core, "PUT", "/api/routes", json!({"rules":[rule]}), 200).await;
}
#[tokio::test]
async fn logs_respect_window_owner_and_legacy_outcome_without_recording_input() {
    let (_temp, core) = sandbox();
    for n in 0..1002 {
        let record = json!({"id":format!("row-{n}"),"outcome":"completed","model":"example","statusCode":200,
                           "requestBody":"不应进入日志","headers":{"Authorization":"不应进入日志"},
                           "error":"错误 502，token=never-store-this-secret","inputTokens":4100,"cachedTokens":4096});
        core.db.add_log(&record, Some(n % 2)).unwrap();
    }
    let batch = call(&core, "GET", "/api/proxy/logs?limit=2", Value::Null, 200).await;
    assert_eq!(batch["total"], 1000);
    assert_eq!(batch["items"][0]["id"], "row-1001");
    for phrase in ["_billingOwner", "不应进入日志", "never-store-this-secret"] {
        assert!(!batch.to_string().contains(phrase));
    }
    let batch = call(
        &core,
        "GET",
        "/api/proxy/logs?limit=2&cursor=row-1000",
        Value::Null,
        200,
    )
    .await;
    assert_eq!(batch["items"][0]["id"], "row-999");
    assert_eq!(core.db.billing_logs(1).unwrap().len(), 500);
    core.db.add_log(&json!({"outcome":"duplicate","error":"旧重复提交提示","previousStatus":429,"guardRemainingMs":100,"statusCode":409}),None).unwrap();
    let row = &core.db.logs(None, 1).unwrap()["items"][0];
    assert_eq!(row["outcome"], "not_sent");
    assert!(!row.to_string().contains("guardRemainingMs"));
    assert!(!row.to_string().contains("旧重复提交提示"));
    assert_eq!(row["attempts"], 0);
    let mut p = core.db.get("proxySettings").unwrap();
    p["logRequests"] = false.into();
    core.db.set("proxySettings", &p).unwrap();
    call(&core, "DELETE", "/api/proxy/logs", Value::Null, 204).await;
    core.db
        .add_log(&json!({"outcome":"completed","statusCode":200}), None)
        .unwrap();
    assert_eq!(core.db.logs(None, 1).unwrap()["total"], 0);
}

#[test]
fn cache_observes_external_changes_and_blocks_the_other_apps_data_dir() {
    let (temp, core) = sandbox();
    let original = core.db.get("settings").unwrap();
    let external = db::Db::open(&core.data).unwrap();
    let cached = core.db.snapshot().unwrap();
    assert!(std::sync::Arc::ptr_eq(
        &cached,
        &core.db.snapshot().unwrap()
    ));
    let mut next = original;
    next["theme"] = "dark".into();
    external.set("settings", &next).unwrap();
    external
        .create_provider(&example("codex", "切换", "gpt-test"))
        .unwrap();
    assert_eq!(core.db.get("settings").unwrap()["theme"], "dark");
    assert_eq!(core.db.snapshot().unwrap().len(), 1);
    let forbidden = temp.path().join(".cc-switch").join("native");
    assert!(db::Db::open(&forbidden).is_err());
    assert!(!forbidden.exists());
}

#[tokio::test]
async fn runtime_profile_lock_is_released_after_shutdown() {
    let temp = tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
    async fn launch(path: &Path, port: u16) -> phuket_switch::Result<Runtime> {
        Runtime::launch(
            path.join("home"),
            path.join("data"),
            path.join("resources"),
            port,
            false,
        )
        .await
    }
    let first = launch(temp.path(), 0).await.unwrap();
    let endpoint = first.addr;
    assert!(endpoint.ip().is_loopback());
    assert!(launch(temp.path(), 0).await.is_err());
    let another = temp.path().join("other");
    assert!(launch(&another, endpoint.port()).await.is_err());
    assert!(!another.exists());
    let result = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{endpoint}/api/health"))
        .send()
        .await
        .unwrap();
    assert!(result.status().is_success());
    drop(result);
    first.stop().await;
    launch(temp.path(), endpoint.port())
        .await
        .unwrap()
        .stop()
        .await;
}

#[tokio::test]
async fn existing_database_is_snapshotted_once_before_native_writes_and_checked() {
    let temp = tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
    let root = temp.path();
    let data = root.join("data");
    {
        let db = db::Db::open(&data).unwrap();
        db.set("extra", &json!({"unchanged":"升级前"})).unwrap();
    }
    for _ in 0..2 {
        let r = Runtime::launch(
            root.join("home"),
            data.clone(),
            root.join("resources"),
            0,
            false,
        )
        .await
        .unwrap();
        r.core
            .db
            .set("extra", &json!({"unchanged":"升级后"}))
            .unwrap();
        r.stop().await;
    }
    let files = std::fs::read_dir(data.join("native-update-backups"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(files.len(), 1);
    let conn = rusqlite::Connection::open_with_flags(
        files[0].path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let integrity: String = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .unwrap();
    let state: String = conn
        .query_row("SELECT value FROM kv_state WHERE key='extra'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(integrity, "ok");
    assert_eq!(state, json!({"unchanged":"升级前"}).to_string());
}

#[tokio::test]
async fn installation_consent_is_desktop_only_and_cannot_be_enabled_by_http_settings() {
    let (_tmp, c) = sandbox();
    let original = c.db.get("settings").unwrap();
    assert_ne!(original["autoInstallSignedUpdates"], true);
    call(
        &c,
        "PUT",
        "/api/settings",
        json!({"autoInstallSignedUpdates":true}),
        403,
    )
    .await;
    assert_eq!(original, c.db.get("settings").unwrap());
    c.call(
        "PUT",
        "/api/settings",
        json!({"autoInstallSignedUpdates":true}),
    )
    .await
    .unwrap();
    assert_eq!(
        c.db.get("settings").unwrap()["autoInstallSignedUpdates"],
        true
    );
    call(&c, "PUT", "/api/settings", json!({"theme":"dark"}), 200).await;
    assert_eq!(
        c.db.get("settings").unwrap()["autoInstallSignedUpdates"],
        true
    );
}
