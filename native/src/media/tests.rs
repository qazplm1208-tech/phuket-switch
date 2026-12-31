use super::*;
use crate::Core;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
use tempfile::TempDir;

fn isolated() -> (TempDir, Core) {
    let temp = tempfile::tempdir_in(transport::scratch_root()).unwrap();
    let mut core = Core::isolated(temp.path()).unwrap();
    core.client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    (temp, core)
}

fn provider(base: &str) -> Value {
    json!({"id":"provider","name":"Pro 500","appType":"codex","protocol":"openai-responses","model":"gpt-6.3-astra",
        "baseUrl":format!("{base}/v1/"),"apiKey":"test-provider-only","phuketGroupId":49})
}

#[test]
fn models_and_scoped_modes() {
    let mut p = provider("http://127.0.0.1:9");
    for m in [
        "gpt-6.3-astra",
        "gpt-6.2-sol",
        "gpt-5.4-codex",
        "codex-mini",
        "o3",
    ] {
        assert!(bridge::eligible(&p, m));
        assert!(!bridge::native_astra(&p, m));
    }
    for m in [
        "claude-opus-5-5",
        "gemini-4-neon",
        "deepseek-v4",
        "grok-4",
        "kimi-k2",
        "glm-5",
        "qwen3-coder",
        "MiniMax-M1",
        "gpt-image-2",
        "",
    ] {
        assert!(!bridge::eligible(&p, m));
    }
    p["name"] = json!("Only Astra");
    p["phuketGroupId"] = Value::Null;
    assert!(!bridge::native_astra(&p, "gpt-6.3-astra"));
    p["baseUrl"] = json!("https://ai.pukitcore.com/v1");
    assert!(bridge::native_astra(&p, "gpt-6.3-astra"));
    p["phuketGroupId"] = json!(49);
    assert!(!bridge::native_astra(&p, "gpt-6.3-astra"));
    p["phuketGroupId"] = json!(155);
    assert!(bridge::native_astra(&p, "gpt-6.3-astra"));
    assert!(!bridge::native_astra(&p, "gpt-6.2-sol"));
    p["protocol"] = json!("anthropic-messages");
    assert!(!bridge::eligible(&p, "gpt-6.3-astra"));
}

#[test]
fn media_futures_can_run_on_proxy_worker() {
    fn assert_send<T: Send>(_: T) {}
    let (_tmp, core) = isolated();
    let p = provider("http://127.0.0.1:9");
    let mut body = json!({});
    assert_send(forward(&core, Request::new(Body::empty())));
    assert_send(prepare_scoped(&core, &p, &mut body, None));
    assert_send(VideoSession::default().advance(&core, &mut body, &Value::Null, &[]));
}

#[derive(Clone)]
struct Hit {
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Bytes,
}

struct Mock {
    base: String,
    hits: Arc<parking_lot::Mutex<Vec<Hit>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn server(reply: impl Fn(&Hit, usize, &str) -> Response + Send + Sync + 'static) -> Mock {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let hits = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let app = Router::new().fallback({
        let base = base.clone();
        let hits = hits.clone();
        let reply = Arc::new(reply);
        move |req: Request| {
            let (base, hits, reply) = (base.clone(), hits.clone(), reply.clone());
            async move {
                let (head, body) = req.into_parts();
                let hit = Hit {
                    method: head.method,
                    path: head.uri.to_string(),
                    headers: head.headers,
                    body: to_bytes(body, 128 * transport::MIB).await.unwrap(),
                };
                let mut recorded = hits.lock();
                let result = reply(&hit, recorded.len(), &base);
                recorded.push(hit);
                result
            }
        }
    });
    let task = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    Mock { base, hits, task }
}

fn request(method: &str, path: &str, kind: &str, body: impl Into<Body>) -> Request {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, kind)
        .header("x-codex-local", "private-test")
        .header("authorization", "Bearer local-test")
        .body(body.into())
        .unwrap()
}

fn image(core: &Core, base: &str) {
    core.db.set("imagePrompt",&json!({"baseUrl":format!("{base}/v1/"),"apiKey":"mock-image-secret","defaultModel":"gpt-image-2.5"})).unwrap();
}
fn activate(core: &Core, p: Value) -> Value {
    let created = core.db.create_provider(&p).unwrap();
    core.db
        .set_current(
            p["appType"].as_str().unwrap(),
            created["id"].as_str().unwrap(),
        )
        .unwrap()
}

async fn bytes(res: Response) -> Bytes {
    to_bytes(res.into_body(), 128 * transport::MIB)
        .await
        .unwrap()
}
async fn response(core: &Core, req: Request) -> Response {
    forward(core, req)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}
async fn json_of(res: Response) -> Value {
    serde_json::from_slice(&bytes(res).await).unwrap()
}
fn json_image(route: &str, body: Value) -> Request {
    let mut req = request(
        "POST",
        route,
        "application/json; charset=utf-8",
        body.to_string(),
    );
    req.headers_mut().insert(
        "x-openai-actor-authorization",
        "actor-local".parse().unwrap(),
    );
    req.headers_mut()
        .insert("x-codex-image-turn-id", "turn-local".parse().unwrap());
    req
}

#[tokio::test]
async fn images_dedicated_group_model_inline_assets_and_redacted_logs() {
    let (_tmp, core) = isolated();
    let mock=server(|hit,_,base|{
        match hit.path.as_str(){
            "/out"=> (StatusCode::FOUND,[(header::LOCATION,"/asset")]).into_response(),
            "/asset"=>vec![0_u8,255,128].into_response(),
            _=>Json(json!({"background":"opaque","data":[{"url":format!("{base}/out"),"generation_id":"generated"},{"b64_json":"AA==","url":"drop-me"}]})).into_response()
        }
    }).await;
    image(&core, &mock.base);
    let path = "/v1/images/generations";
    let result = json_of(
        forward(
            &core,
            json_image(path, json!({"model":"requested","prompt":"不可写入日志"})),
        )
        .await
        .unwrap(),
    )
    .await;
    assert!(result["created"].is_i64());
    assert_eq!(result["background"], "opaque");
    assert_eq!(
        result["data"],
        json!([{"generation_id":"generated","b64_json":STANDARD.encode([0,255,128])},{"b64_json":"AA=="}])
    );
    {
        let hits = mock.hits.lock();
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].headers["authorization"], "Bearer mock-image-secret");
        assert!(
            hits[1..]
                .iter()
                .all(|h| !h.headers.contains_key("authorization"))
        );
        assert!(hits.iter().all(|h| {
            h.headers
                .keys()
                .all(|k| !k.as_str().starts_with("x-codex-") && k != "x-openai-actor-authorization")
        }));
        assert_eq!(
            serde_json::from_slice::<Value>(&hits[0].body).unwrap()["model"],
            "gpt-image-2.5"
        );
    }
    let logs = core.db.logs(None, 10).unwrap();
    assert_eq!(logs["items"][0]["model"], "requested");
    assert_eq!(logs["items"][0]["effectiveModel"], "gpt-image-2.5");
    for secret in [
        "mock-image-secret",
        "不可写入日志",
        "turn-local",
        "AA==",
        "actor-local",
    ] {
        assert!(!logs.to_string().contains(secret));
    }
    for (req, want) in [
        ("manual", "manual"),
        ("imagegen_premium", "gpt-image-2.5"),
        ("", "gpt-image-2.5"),
    ] {
        let _ = forward(
            &core,
            request(
                "POST",
                path,
                "application/json",
                json!({"model":req}).to_string(),
            ),
        )
        .await
        .unwrap();
        let hits = mock.hits.lock();
        assert_eq!(
            serde_json::from_slice::<Value>(&hits[hits.len() - 3].body).unwrap()["model"],
            want
        );
    }
}

#[tokio::test]
async fn edit_converts_all_images_once_and_passthrough_multipart() {
    let (_tmp, core) = isolated();
    let mock = server(|hit, _, _| {
        if hit.headers[header::CONTENT_TYPE] == "application/json" {
            return (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                Json(json!({"error":{"message":"需要表单"}})),
            )
                .into_response();
        }
        Json(json!({"created":123.8,"data":[{"b64_json":"AA=="}]})).into_response()
    })
    .await;
    image(&core, &mock.base);
    let path = "/v1/images/edits";
    let input = json!({"model":"manual","prompt":"组合图片","background":"transparent","n":1,"input_fidelity":"high",
        "images":[{"image_url":"data:image/png;base64,AP+A"},{"b64_json":"data:image/webp;base64,V0VCUA=="}]});
    let output = json_of(
        forward(&core, json_image(path, input.clone()))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(output["created"], 123);
    {
        let hits = mock.hits.lock();
        assert_eq!(hits.len(), 2);
        assert_eq!(
            serde_json::from_slice::<Value>(&hits[0].body).unwrap()["images"],
            input["images"]
        );
        let form = String::from_utf8_lossy(&hits[1].body);
        assert_eq!(form.matches("name=\"image[]\"").count(), 2);
        for marker in [
            "image-0.png",
            "image-1.webp",
            "image/webp",
            "WEBP",
            "transparent",
            "input_fidelity",
            "high",
            "组合图片",
            "gpt-image-2.5",
        ] {
            assert!(form.contains(marker), "{marker}");
        }
        assert!(hits[1].body.windows(3).any(|w| w == [0, 255, 128]));
    }
    for bad in [
        json!({"image_url":"https://example.invalid/" }),
        json!({"b64_json":"****"}),
        json!({"image_url":"data:image/png;base64,"}),
    ] {
        let mut data = input.clone();
        data["images"][1] = bad;
        assert_eq!(
            forward(&core, json_image(path, data))
                .await
                .unwrap()
                .status(),
            415
        );
    }
    let raw = b"--test\r\nraw\0\xff\r\n--test--";
    let _ = forward(
        &core,
        request(
            "POST",
            path,
            "multipart/form-data; boundary=test",
            raw.as_slice(),
        ),
    )
    .await
    .unwrap();
    let hits = mock.hits.lock();
    assert_eq!(hits.len(), 6);
    assert_eq!(hits[5].body.as_ref(), raw);
    assert_eq!(
        hits[5].headers["content-type"],
        "multipart/form-data; boundary=test"
    );
}

#[tokio::test]
async fn image_asset_constraints_and_failures() {
    let (_tmp, core) = isolated();
    let req = || json_image("/v1/images/generations", json!({"prompt":"模拟"}));
    assert_eq!(
        forward(&core, req()).await.unwrap_err().code,
        "IMAGE_PROVIDER_MISSING"
    );
    image(&core, "http://127.0.0.1:15722");
    assert_eq!(forward(&core, req()).await.unwrap_err().status, 409);
    let other = server(|_, _, _| "不可到达".into_response()).await;
    let cross = other.base.clone();
    let mock=server(move|hit,i,base|{
        if hit.path=="/redirect" {return (StatusCode::TEMPORARY_REDIRECT,[(header::LOCATION,cross.clone())]).into_response();}
        let url=match i {
            0=>cross.clone(),1=>"file:///invalid".to_owned(),2=>"http://localhost/".to_owned(),
            3=>"http://[::1]/".to_owned(),4=>"http://10.0.0.1/".to_owned(),5=>"http://user:pass@127.0.0.1/".to_owned(),
            6=>format!("{base}/redirect"),
            _=>return (StatusCode::UNPROCESSABLE_ENTITY,Json(json!({"error":{"code":"invalid_size","token":"secret","message":"bad mock-image-secret / sk-placeholder"}}))).into_response()
        };
        Json(json!({"data":[{"url":url}]})).into_response()
    }).await;
    image(&core, &mock.base);
    for _ in 0..7 {
        assert_eq!(forward(&core, req()).await.unwrap_err().status, 502);
    }
    assert_eq!(other.hits.lock().len(), 0);
    let res = forward(&core, req()).await.unwrap();
    assert_eq!(res.status(), 422);
    let error = json_of(res).await;
    assert_eq!(error["error"]["token"], "[REDACTED]");
    assert_eq!(error["error"]["message"], "bad [REDACTED] / [REDACTED]");
    assert!(
        !core
            .db
            .logs(None, 50)
            .unwrap()
            .to_string()
            .contains("invalid_size")
    );
    for ip in [
        "127.0.0.1",
        "0.0.0.0",
        "224.1.1.1",
        "198.18.3.1",
        "192.0.2.9",
        "172.31.255.255",
        "100.73.1.2",
        "169.254.169.254",
        "::",
        "::1",
        "::ffff:127.0.0.1",
        "2001:db8::1",
        "fe80::1",
        "ff02::1",
        "fc00::1",
    ] {
        assert!(!images::public_ip(ip.parse().unwrap()), "{ip}");
    }
    for ip in ["8.8.8.8", "2606:4700:4700::1111"] {
        assert!(images::public_ip(ip.parse().unwrap()));
    }
}

#[tokio::test]
async fn files_crud_bytes_and_headers() {
    let (_tmp, core) = isolated();
    let mock = server(|hit, _, _| {
        if hit.path == "/v1/files/file_1/content" {
            return (
                [
                    (header::CONTENT_TYPE, "video/mp4"),
                    (header::CONTENT_DISPOSITION, "attachment; filename=clip.mp4"),
                    (header::HeaderName::from_static("x-request-id"), "trace_1"),
                    (header::SET_COOKIE, "no"),
                ],
                vec![0_u8, 255, 0, 12],
            )
                .into_response();
        }
        Json(json!({"id":"file_1","method":hit.method.as_str(),"path":hit.path})).into_response()
    })
    .await;
    activate(&core, provider(&mock.base));
    let raw = b"--bound\r\nbinary\0\xff\r\n--bound--";
    let res = forward(
        &core,
        request(
            "POST",
            "/v1/files",
            "multipart/form-data; boundary=bound",
            raw.as_slice(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(json_of(res).await["id"], "file_1");
    for (method, path) in [
        ("GET", "/v1/files?purpose=user_data&limit=5"),
        ("GET", "/v1/files/file_1"),
        ("GET", "/v1/files/content"),
        ("DELETE", "/v1/files/file_1"),
    ] {
        let res = forward(&core, request(method, path, "", Body::empty()))
            .await
            .unwrap();
        let reply = json_of(res).await;
        assert_eq!(reply["method"], method);
        assert_eq!(reply["path"], path);
    }
    let res = forward(
        &core,
        request("GET", "/v1/files/file_1/content", "", Body::empty()),
    )
    .await
    .unwrap();
    assert_eq!(res.headers()["content-type"], "video/mp4");
    assert_eq!(res.headers()["content-length"], "4");
    assert_eq!(res.headers()["x-request-id"], "trace_1");
    assert!(!res.headers().contains_key("set-cookie"));
    assert_eq!(bytes(res).await.as_ref(), [0, 255, 0, 12]);
    let logs = core.db.logs(None, 10).unwrap();
    assert_eq!(logs["total"], 6);
    assert!(!logs.to_string().contains("test-provider-only"));
    assert!(
        logs["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["statusCode"] == 200)
    );
    let hits = mock.hits.lock();
    assert_eq!(hits[0].body.as_ref(), raw);
    assert_eq!(
        hits[0].headers["content-type"],
        "multipart/form-data; boundary=bound"
    );
    assert!(hits.iter().all(
        |h| h.headers["authorization"] == "Bearer test-provider-only"
            && !h.headers.contains_key("x-codex-local")
    ));
    assert_eq!(
        transport::timeout(&json!({"requestTimeoutMs":1})).as_secs(),
        300
    );
}

#[tokio::test]
async fn aggregate_media_scope_distinguishes_group_changes_and_explicit_file_hints() {
    let (_tmp, core) = isolated();
    let main = server(|_, _, _| Json(json!({"id":"main"})).into_response()).await;
    let second = server(|_, _, _| Json(json!({"id":"selected"})).into_response()).await;
    let first = activate(&core, provider(&main.base));
    let mut extra = provider(&second.base);
    extra["name"] = json!("第二条线路");
    let other = core.db.create_provider(&extra).unwrap();
    core.db
        .set_many(&[
            (
                "connectionAggregates",
                &json!({"codex":[first["id"],other["id"]]}),
            ),
            ("proxyTakeover", &json!({"codex":true})),
        ])
        .unwrap();
    let all = core.db.snapshot().unwrap();
    let group = crate::aggregation::active(&core, "codex", &all, &first)
        .unwrap()
        .unwrap();
    let alias = group
        .models
        .iter()
        .find(|m| m["providerId"] == other["id"])
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let path = format!("/v1/files?purpose=user_data&MoDeL={alias}");
    let reply = forward(&core, request("GET", &path, "", Body::empty()))
        .await
        .unwrap();
    assert_eq!(json_of(reply).await["id"], "selected");
    let conflict = format!("{path}&model=gpt-6.3-astra");
    assert!(
        forward(&core, request("GET", &conflict, "", Body::empty()))
            .await
            .is_err()
    );
    assert!(main.hits.lock().is_empty());
    assert_eq!(second.hits.lock().len(), 1);
    assert_eq!(second.hits.lock()[0].path, "/v1/files?purpose=user_data");
    let mut changed = other.clone();
    changed["name"] = json!("只改名称");
    assert_eq!(
        callbacks::scope(&core, &other),
        callbacks::scope(&core, &changed)
    );
    // 同一条配置即使地址和密钥均未变，变更分组也不能复用旧 file_id 或本地视频授权。
    changed["phuketGroupId"] = json!(155);
    assert_ne!(
        callbacks::scope(&core, &other),
        callbacks::scope(&core, &changed)
    );
}

#[tokio::test]
async fn aggregate_files_target_is_explicit_and_cannot_fail_over_to_another_account() {
    let (_tmp, core) = isolated();
    let main = server(|_, _, _| Json(json!({"id":"main"})).into_response()).await;
    let second = server(|hit, _, _| {
        if hit.method == Method::DELETE {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        Json(json!({"id":"other"})).into_response()
    })
    .await;
    let p = activate(&core, provider(&main.base));
    let mut extra = provider(&second.base);
    extra["name"] = json!("另一个分组");
    extra["apiKey"] = json!("other-account-fixture");
    let other = core.db.create_provider(&extra).unwrap();
    let ids = [
        p["id"].as_str().unwrap().to_owned(),
        other["id"].as_str().unwrap().to_owned(),
    ];
    core.db
        .set_many(&[
            ("connectionAggregates", &json!({"codex":ids})),
            ("proxyTakeover", &json!({"codex":true})),
        ])
        .unwrap();
    let all = core.db.snapshot().unwrap();
    let catalog = crate::aggregation::active(&core, "codex", &all, &p)
        .unwrap()
        .unwrap();
    let alias = catalog
        .models
        .iter()
        .find(|v| v["providerId"] == other["id"])
        .unwrap()["id"]
        .as_str()
        .unwrap();
    assert!(crate::aggregation::is_alias(alias));
    let mut upload = request(
        "POST",
        "/v1/files",
        "multipart/form-data; boundary=mock",
        "--mock--",
    );
    upload
        .headers_mut()
        .insert("x-phuket-model", alias.parse().unwrap());
    let res = forward(&core, upload).await.unwrap();
    assert_eq!(json_of(res).await["id"], "other");
    let logs = core.db.logs(None, 1).unwrap();
    assert_eq!(logs["items"][0]["providerId"], other["id"]);
    assert_eq!(logs["items"][0]["effectiveModel"], p["model"]);
    assert_eq!(logs["items"][0]["inference"], false);
    assert!(!logs.to_string().contains("other-account-fixture"));
    let path = format!("/v1/files/file_1?model={alias}");
    let delete = response(&core, request("DELETE", &path, "", Body::empty())).await;
    assert_eq!(delete.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(main.hits.lock().is_empty());
    let mut ambiguous = request("GET", &path, "", Body::empty());
    ambiguous
        .headers_mut()
        .insert("x-phuket-model", "gpt-6.3-astra".parse().unwrap());
    assert!(forward(&core, ambiguous).await.is_err());
    core.db.set("connectionAggregates", &json!({})).unwrap();
    assert!(
        forward(&core, request("GET", &path, "", Body::empty()))
            .await
            .is_err()
    );
    assert!(main.hits.lock().is_empty());
    let hits = second.hits.lock();
    assert_eq!(hits.len(), 2);
    for hit in hits.iter() {
        assert_eq!(hit.headers["authorization"], "Bearer other-account-fixture");
        assert!(!hit.headers.contains_key("x-phuket-model"));
        assert!(!hit.path.contains(alias));
    }
}

#[tokio::test]
async fn vip_astra_files_follow_the_same_tier_and_do_not_upload_if_missing() {
    let (_tmp, core) = isolated();
    let mock = server(|_, _, _| Json(json!({"ok":true})).into_response()).await;
    let make = |id: i64, name: &str, key: &str| {
        let mut p = provider(&mock.base);
        p["phuketGroupId"] = json!(id);
        p["phuketGroupName"] = json!(name);
        p["apiKey"] = json!(key);
        p["inFailoverQueue"] = json!(true);
        core.db.create_provider(&p).unwrap()
    };
    let main = make(142, "VIP专属分组 Pro 500", "test-vip");
    core.db
        .set_current("codex", main["id"].as_str().unwrap())
        .unwrap();
    let normal = make(155, "Only Astra", "test-normal-astra");
    let cfg = json!({"routeAstraToOnlyAstra":true,"astraOnlyProviderId":normal["id"]});
    core.db.set("fastMode", &cfg).unwrap();
    let upload = || {
        request(
            "POST",
            "/v1/files?model=gpt-6.3-astra--fast",
            "multipart/form-data; boundary=t",
            "--t--",
        )
    };
    assert_eq!(
        forward(&core, upload()).await.unwrap_err().code,
        "VIP_ASTRA_ONLY_PROVIDER_MISSING"
    );
    assert!(mock.hits.lock().is_empty());
    let mut vip = make(724, "VIP Only Astra", "test-vip-astra");
    let _ = bytes(forward(&core, upload()).await.unwrap()).await;
    {
        let hits = mock.hits.lock();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].headers["authorization"], "Bearer test-vip-astra");
    }
    let all = core.db.snapshot().unwrap();
    let list = files::providers(&all, &cfg, true, false, "gpt-6.3-astra").unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|p| crate::astra::vip(p)));
    vip["baseUrl"] = json!("https://ai.pukitcore.com/v1");
    assert!(bridge::native_astra(&vip, "gpt-6.3-astra"));
    vip["baseUrl"] = json!("https://example.invalid/v1");
    assert!(!bridge::native_astra(&vip, "gpt-6.3-astra"));
}

#[tokio::test]
async fn files_routes_failover_and_rewind_disk_body() {
    let (_tmp, core) = isolated();
    let mock = server(|hit, _, _| {
        if hit.headers["authorization"] == "Bearer test-provider-only" {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        Json(json!({"result":"ok"})).into_response()
    })
    .await;
    let p = activate(&core, provider(&mock.base));
    let add = |app: &str, key: &str, gid: i64| {
        let mut item = provider(&mock.base);
        item["appType"] = json!(app);
        item["apiKey"] = json!(key);
        item["phuketGroupId"] = json!(gid);
        item["inFailoverQueue"] = json!(true);
        core.db.create_provider(&item).unwrap()
    };
    let astra = add("codex", "astra-fixture", 155);
    add("codex", "ultra-fixture", 153);
    add("codex", "backup-fixture", 65);
    core.db
        .set(
            "fastMode",
            &json!({"routeAstraToOnlyAstra":true,"astraOnlyProviderId":astra["id"]}),
        )
        .unwrap();
    let raw = vec![0x9fu8; transport::MIB + 50];
    let _ = bytes(
        forward(
            &core,
            request(
                "POST",
                "/v1/files",
                "multipart/form-data; boundary=test",
                raw.clone(),
            ),
        )
        .await
        .unwrap(),
    )
    .await;
    let mut hint = request(
        "GET",
        "/v1/files?purpose=user_data&model=any",
        "",
        Body::empty(),
    );
    hint.headers_mut()
        .insert("x-phuket-model", "gpt-6.3-astra".parse().unwrap());
    let _ = bytes(forward(&core, hint).await.unwrap()).await;
    let _ = bytes(
        forward(
            &core,
            request(
                "GET",
                "/v1/files?model=gpt-6.3-astra&limit=3",
                "",
                Body::empty(),
            ),
        )
        .await
        .unwrap(),
    )
    .await;
    let mut dsh = provider(&mock.base);
    dsh["appType"] = json!("deepseek-harness");
    dsh["protocol"] = json!("anthropic-messages");
    activate(&core, dsh.clone());
    let dsh_req = || {
        request(
            "GET",
            "/deepseek-harness/v1/files/file_1/content",
            "",
            Body::empty(),
        )
    };
    assert_eq!(
        forward(&core, dsh_req()).await.unwrap_err().code,
        "NO_PROVIDER"
    );
    dsh["protocol"] = json!("openai-responses");
    activate(&core, dsh);
    add("deepseek-harness", "dsh-backup", 65);
    let _ = bytes(forward(&core, dsh_req()).await.unwrap()).await;
    assert_eq!(
        core.db.logs(None, 10).unwrap()["items"][0]["appType"],
        "deepseek-harness"
    );
    let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = dead.local_addr().unwrap();
    drop(dead);
    core.db
        .update_provider(
            p["id"].as_str().unwrap(),
            &json!({"baseUrl":format!("http://{addr}")}),
        )
        .unwrap();
    let _ = bytes(
        forward(
            &core,
            request(
                "POST",
                "/v1/files",
                "multipart/form-data; boundary=t",
                "--t--",
            ),
        )
        .await
        .unwrap(),
    )
    .await;
    let hits = mock.hits.lock();
    assert_eq!(hits.len(), 7);
    assert_eq!(hits[0].body.as_ref(), raw);
    assert_eq!(hits[1].body.as_ref(), raw);
    assert_eq!(hits[2].path, "/v1/files?purpose=user_data");
    assert_eq!(hits[3].path, "/v1/files?limit=3");
    assert_eq!(hits[4].path, "/v1/files/file_1/content");
    for (hit, key) in hits.iter().zip([
        "test-provider-only",
        "backup-fixture",
        "astra-fixture",
        "astra-fixture",
        "test-provider-only",
        "dsh-backup",
        "backup-fixture",
    ]) {
        assert_eq!(hit.headers["authorization"], format!("Bearer {key}"));
        assert!(!hit.headers.contains_key("x-phuket-model"));
    }
}

#[tokio::test]
async fn files_validation_redaction_and_no_redirects() {
    let (_tmp, core) = isolated();
    let mock=server(|_,i,base|match i{
        0=>(StatusCode::FOUND,[(header::LOCATION,format!("{base}/bad"))]).into_response(),
        1=>(StatusCode::UNAUTHORIZED,[("x-request-id","trace_err")],Json(json!({"error":{"api_key":"secret","token":"hidden","message":"test-provider-only or Bearer sk-fake"}}))).into_response(),
        _=>(StatusCode::TOO_MANY_REQUESTS,[("retry-after","5")],format!("失败 test-provider-only {}", "测".repeat(17000))).into_response()
    }).await;
    let p = activate(&core, provider(&mock.base));
    for bad in [
        ".",
        "..",
        "%2E%2E",
        "file%20space",
        "a%2Fb",
        "ab%00",
        "a..b",
        "..%2fmodels",
        "file;drop",
        &"a".repeat(129),
    ] {
        for route in [
            format!("/v1/files/{bad}"),
            format!("/v1/files/{bad}/content"),
            format!("/deepseek-harness/v1/files/{bad}"),
        ] {
            assert_eq!(
                response(&core, request("GET", &route, "", Body::empty()))
                    .await
                    .status(),
                400
            );
        }
    }
    for (kind, raw) in [
        ("application/json", "{}"),
        ("multipart/form-data", "no"),
        ("multipart/form-data; boundary=aa", ""),
    ] {
        assert_eq!(
            response(&core, request("POST", "/v1/files", kind, raw))
                .await
                .status(),
            400
        );
    }
    image(&core, &mock.base);
    for (route, len) in [("/v1/files", 512), ("/v1/images/edits", 64)] {
        let mut req = request("POST", route, "multipart/form-data; boundary=x", "a");
        req.headers_mut()
            .insert("content-length", (len * transport::MIB + 1).into());
        assert_eq!(response(&core, req).await.status(), 413);
    }
    let req = || request("GET", "/v1/files", "", Body::empty());
    assert_eq!(
        forward(&core, req()).await.unwrap_err().code,
        "UPSTREAM_REDIRECT"
    );
    let res = forward(&core, req()).await.unwrap();
    assert_eq!(res.status(), 401);
    assert_eq!(res.headers()["x-request-id"], "trace_err");
    let err = json_of(res).await;
    assert_eq!(err["error"]["token"], "[REDACTED]");
    assert_eq!(err["error"]["message"], "[REDACTED] or [REDACTED]");
    let res = forward(&core, req()).await.unwrap();
    assert_eq!(res.headers()["retry-after"], "5");
    let text = String::from_utf8(bytes(res).await.to_vec()).unwrap();
    assert!(text.len() <= 16 * 1024 && text.starts_with("失败 [REDACTED]"));
    core.db
        .update_provider(
            p["id"].as_str().unwrap(),
            &json!({"baseUrl":"http://[::ffff:127.0.0.1]:15722/v1"}),
        )
        .unwrap();
    assert_eq!(forward(&core, req()).await.unwrap_err().status, 409);
    assert_eq!(mock.hits.lock().len(), 3);
}

fn fixture(core: &Core, path: &Path, kind: &str) {
    let mut child = std::process::Command::new(ffmpeg::binary(core, "ffmpeg").unwrap());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        child.creation_flags(0x08000000);
    }
    child.args(["-nostdin", "-v", "error", "-y"]);
    if matches!(kind, "av" | "silent" | "video-webm") {
        child.args([
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=10:duration=2",
        ]);
    }
    if matches!(kind, "av" | "wav" | "audio-webm" | "flac") {
        child.args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=520:duration=2",
            "-ac",
            "1",
            "-ar",
            "16000",
        ]);
    }
    match kind {
        "av" | "silent" => {
            child.args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-threads", "1"]);
        }
        "audio-webm" => {
            child.args(["-c:a", "libopus"]);
        }
        "video-webm" => {
            child.args(["-c:v", "libvpx", "-threads", "1"]);
        }
        _ => {}
    }
    let output = child.arg(path).output().unwrap();
    assert!(
        output.status.success(),
        "生成隔离素材失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
fn attach(file: &Path) -> Value {
    json!({"model":"gpt-6.3-astra","input":format!("# Files mentioned by the user:\n\n## 附件: {}\n\n## My request:\n请分析附件",file.display().to_string().replace('\\',"/"))})
}
fn references(body: &Value, kind: &str) -> Vec<Value> {
    body["input"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|part| part["type"] == kind)
        .cloned()
        .collect()
}

#[tokio::test]
async fn authorization_role_roots_path_types_and_size() {
    let (temp, core) = isolated();
    let p = provider("http://127.0.0.1:9");
    let dir = temp.path().join("本地 音频素材");
    std::fs::create_dir(&dir).unwrap();
    let pcm = dir.join("sample tone.pcm");
    std::fs::write(&pcm, [0_u8, 1, 2, 3]).unwrap();
    let raw = attach(&pcm);
    let path = pcm.display().to_string();
    let mut body = raw.clone();
    prepare(&core, &p, &mut body).await.unwrap();
    assert_eq!(
        references(&body, "input_audio"),
        vec![
            json!({"type":"input_audio","audio_url":"data:audio/pcm;base64,AAECAw==","format":{"type":"audio/pcm","sample_rate":16000}})
        ]
    );
    let uri = url::Url::from_file_path(&pcm).unwrap();
    let mut body = json!({"input":format!("附件：{uri} 和 \"{path}\"")});
    prepare(&core, &p, &mut body).await.unwrap();
    assert_eq!(references(&body, "input_audio").len(), 1);
    for role in ["assistant", "system", "developer", "tool", "function"] {
        let before = json!({"input":[{"role":role,"content":raw["input"]}]});
        let mut b = before.clone();
        prepare(&core, &p, &mut b).await.unwrap();
        assert_eq!(b, before);
    }
    for before in [
        json!({"input":[{"role":"user","content":path},{"role":"assistant","content":"略"},{"role":"user","content":"继续"}]}),
        json!({"input":[{"role":"user","content":path},{"type":"function_call_output","output":path}]}),
        json!({"input":[{"role":"user","type":"function_call_output","content":path}]}),
        json!({"input":[{"role":"user","content":[{"type":"input_audio","file_id":"caller"},{"type":"input_text","text":path}]}]}),
        json!({"input":[{"role":"user","content":[{"type":"input_video_reference","execution":"client","video_id":"untrusted"},{"type":"text","text":path}]}]}),
        json!({"input":format!("# AGENTS.md instructions\n{path}")}),
        json!({"input":format!("<environment_context>{path}</environment_context>")}),
        json!({"input":format!("https://example.invalid/{}",path.replace('\\',"/"))}),
        json!({"input":format!("{path}.bak")}),
        json!({"input":format!("{}:hidden.pcm",path)}),
    ] {
        let mut b = before.clone();
        let session = prepare_scoped(&core, &p, &mut b, None).await.unwrap();
        assert!(session.is_empty());
        assert_eq!(b, before);
    }
    core.db
        .set("proxySettings", &json!({"mediaAllowedRoots":[core.home]}))
        .unwrap();
    let mut b = raw.clone();
    assert_eq!(
        prepare(&core, &p, &mut b).await.unwrap_err().code,
        "MEDIA_NOT_AUTHORIZED"
    );
    let mut casual = json!({"input":path});
    prepare(&core, &p, &mut casual).await.unwrap();
    assert!(casual["input"].is_string());
    core.db
        .set("proxySettings", &json!({"mediaBridgeEnabled":false}))
        .unwrap();
    prepare(&core, &p, &mut b).await.unwrap();
    assert_eq!(b, raw);
    core.db
        .set("proxySettings", &json!({"mediaAllowedRoots":[dir]}))
        .unwrap();
    prepare(&core, &p, &mut b).await.unwrap();
    assert!(b["input"].is_array());
    let code = dir.join("source.ts");
    std::fs::write(&code, "export const x='示例';").unwrap();
    let mut ts = attach(&code);
    prepare(&core, &p, &mut ts).await.unwrap();
    assert!(ts["input"].is_string());
    let mpeg = dir.join("actual.ts");
    let mut tsbuf = [0u8; 376];
    tsbuf[0] = 0x47;
    tsbuf[188] = 0x47;
    std::fs::write(&mpeg, tsbuf).unwrap();
    assert_eq!(
        local::extract(mpeg.to_str().unwrap(), &json!({}))
            .await
            .unwrap()
            .len(),
        1
    );
    let many: Vec<_> = (0..6)
        .map(|n| {
            let name = dir.join(format!("audio {n}.pcm"));
            std::fs::write(&name, [1, 2]).unwrap();
            format!("\"{}\"", name.display())
        })
        .collect();
    assert_eq!(
        local::extract(&many.join(" "), &json!({}))
            .await
            .unwrap()
            .len(),
        4
    );
    let link = dir.join("linked.pcm");
    #[cfg(windows)]
    let created = std::os::windows::fs::symlink_file(&pcm, &link).is_ok();
    #[cfg(unix)]
    let created = std::os::unix::fs::symlink(&pcm, &link).is_ok();
    if created {
        assert!(
            local::extract(link.to_str().unwrap(), &json!({}))
                .await
                .unwrap()
                .is_empty()
        );
    }
    let file = std::fs::File::create(&pcm).unwrap();
    file.set_len(1200 * 32000 + 2).unwrap();
    drop(file);
    assert_eq!(
        prepare(&core, &p, &mut raw.clone()).await.unwrap_err().code,
        "AUDIO_TOO_LONG"
    );
    let big = dir.join("big.mp4");
    std::fs::File::create(&big)
        .unwrap()
        .set_len(512 * 1024 * 1024 + 1)
        .unwrap();
    assert_eq!(
        prepare(&core, &p, &mut attach(&big))
            .await
            .unwrap_err()
            .code,
        "MEDIA_UNAVAILABLE"
    );
    std::fs::remove_file(pcm).unwrap();
    assert_eq!(
        prepare(&core, &p, &mut raw.clone()).await.unwrap_err().code,
        "MEDIA_UNAVAILABLE"
    );
}

#[tokio::test]
async fn only_astra_original_video_with_audio_and_no_implicit_replay() {
    let (temp, core) = isolated();
    let file = temp.path().join("原片 with sound.mp4");
    fixture(&core, &file, "av");
    let wav = temp.path().join("音频.wav");
    fixture(&core, &wav, "wav");
    let original = std::fs::read(&file).unwrap();
    let mock = server(|_, i, _| {
        if i == 0 {
            Json(json!({"id":"file_native"})).into_response()
        } else {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error":{"message":"文件接口拒绝 test-provider-only"}})),
            )
                .into_response()
        }
    })
    .await;
    let mut p = provider(&mock.base);
    p["phuketGroupId"] = json!(155);
    let mut body = attach(&file);
    let session = prepare_scoped(&core, &p, &mut body, None).await.unwrap();
    assert!(session.is_empty());
    assert_eq!(
        body["tools"],
        json!([{"type":"video_read","execution":"server"}])
    );
    assert_eq!(body["input"][0]["content"].as_array().unwrap().len(), 2);
    assert_eq!(
        body["input"][0]["content"][1],
        json!({"type":"input_video_reference","file_id":"file_native","execution":"server"})
    );
    let mut second = attach(&file);
    prepare(&core, &p, &mut second).await.unwrap();
    assert_eq!(body, second);
    let mut audio = attach(&wav);
    prepare(&core, &p, &mut audio).await.unwrap();
    assert_eq!(
        audio["input"][0]["content"][1]["audio_url"],
        format!(
            "data:audio/wav;base64,{}",
            STANDARD.encode(std::fs::read(wav).unwrap())
        )
    );
    let mut client = attach(&file);
    client["tools"] = json!([{"type":"video_read","execution":"client"}]);
    assert!(
        !prepare_scoped(&core, &p, &mut client, None)
            .await
            .unwrap()
            .is_empty()
    );
    let mut external = json!({"tools":[{"type":"video_read"}],"input":[{"role":"user","content":[{"type":"input_video_reference","file_id":"external"}]}]});
    prepare(&core, &p, &mut external).await.unwrap();
    assert_eq!(external["tools"][0]["execution"], "server");
    assert_eq!(external["input"][0]["content"][0]["file_id"], "external");
    p["apiKey"] = json!("second-mock");
    let failure = prepare(&core, &p, &mut attach(&file)).await.unwrap_err();
    assert_eq!(failure.status, 404);
    let hits = mock.hits.lock();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].path, "/v1/files");
    assert_eq!(
        hits[0].headers["authorization"],
        "Bearer test-provider-only"
    );
    assert!(hits[0].body.windows(original.len()).any(|w| w == original));
    let multipart = String::from_utf8_lossy(&hits[0].body);
    assert!(multipart.contains("user_data"));
    assert!(multipart.contains("video/mp4"));
}

#[tokio::test]
async fn no_lossy_fallback_audio_webm_classification_and_limits() {
    let (temp, core) = isolated();
    let mock = server(|_, _, _| Json(json!({"id":"file_audio"})).into_response()).await;
    let mut p = provider(&mock.base);
    for (name, kind, mime) in [
        ("flac.flac", "flac", "audio/flac"),
        ("voice.webm", "audio-webm", "audio/webm"),
    ] {
        let path = temp.path().join(name);
        fixture(&core, &path, kind);
        let mut data = attach(&path);
        prepare(&core, &p, &mut data).await.unwrap();
        assert_eq!(
            references(&data, "input_audio")[0]["audio_url"],
            format!(
                "data:{mime};base64,{}",
                STANDARD.encode(std::fs::read(path).unwrap())
            )
        );
    }
    let file = temp.path().join("clip.webm");
    fixture(&core, &file, "video-webm");
    let mut body = attach(&file);
    prepare(&core, &p, &mut body).await.unwrap();
    assert_eq!(body["tools"][0]["execution"], "client");
    let audio = temp.path().join("large.wav");
    std::fs::File::create(&audio)
        .unwrap()
        .set_len(38 * 1024 * 1024)
        .unwrap();
    assert_eq!(
        prepare(&core, &p, &mut attach(&audio))
            .await
            .unwrap_err()
            .code,
        "AUDIO_TOO_LARGE"
    );
    assert_eq!(mock.hits.lock().len(), 0);
    p["phuketGroupId"] = json!(155);
    let mut data = attach(&audio);
    prepare(&core, &p, &mut data).await.unwrap();
    assert_eq!(
        references(&data, "input_audio")[0],
        json!({"type":"input_audio","file_id":"file_audio"})
    );
    std::fs::File::create(&audio)
        .unwrap()
        .set_len(100 * 1024 * 1024 + 1)
        .unwrap();
    assert_eq!(
        prepare(&core, &p, &mut attach(&audio))
            .await
            .unwrap_err()
            .code,
        "AUDIO_TOO_LARGE"
    );
    assert_eq!(mock.hits.lock().len(), 1);
}

#[tokio::test]
async fn bundled_probe_reads_a_rotated_video_with_audio() {
    let (temp, core) = isolated();
    let input = temp.path().join("带音轨.mp4");
    let rotated = temp.path().join("带旋转信息 90度.mp4");
    fixture(&core, &input, "av");
    // 只改变显示矩阵，不转码；核对实际随包探测器的参数兼容性和方向识别。
    let mut child = std::process::Command::new(ffmpeg::binary(&core, "ffmpeg").unwrap());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        child.creation_flags(0x08000000);
    }
    let result = child
        .args([
            "-nostdin",
            "-v",
            "error",
            "-display_rotation:v:0",
            "90",
            "-i",
        ])
        .arg(&input)
        .args(["-c", "copy"])
        .arg(&rotated)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "制备旋转样片失败：{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let meta = ffmpeg::probe(&core, &rotated).await.unwrap().video.unwrap();
    assert_eq!((meta.width, meta.height), (120, 160));
    assert!(meta.has_audio);
    assert_eq!(meta.source_fps, 10.);
    assert!((meta.duration_seconds - 2.).abs() < 0.1);
}

#[test]
fn probe_rotation_crop_before_scale_and_strict_times() {
    let info = ffmpeg::parse_probe(&json!({"streams":[
        {"codec_type":"video","disposition":{"attached_pic":1},"width":12,"height":12},
        {"codec_type":"video","width":120,"height":160,"avg_frame_rate":"30000/1001","side_data_list":[{"rotation":-90}]},
        {"codec_type":"audio","duration":"1.5"}]}));
    let meta = info.video.unwrap();
    assert_eq!((meta.width, meta.height), (160, 120));
    assert_eq!(meta.duration_seconds, 1.5);
    assert_eq!(meta.source_fps, 29.97);
    assert!(meta.has_audio);
    let cfg =
        json!({"crop":{"x":100,"y":12,"width":80,"height":60},"size":{"width":40,"height":30}});
    assert_eq!(
        ffmpeg::filters(&cfg, &meta).unwrap(),
        ["crop=60:60:100:12", "scale=40:30:flags=lanczos"]
    );
    assert!(ffmpeg::filters(&json!({"size":{"width":8193,"height":3}}), &meta).is_err());
    for (a, b) in [(0.25, 1.5), (0.0000003, 0.00000032)] {
        let times = ffmpeg::timestamps(a, b, 48);
        assert!(!times.is_empty());
        assert!(times.windows(2).all(|w| w[0] < w[1]));
        assert!(times.iter().all(|t| *t >= a && *t < b));
    }
}

#[tokio::test]
async fn client_video_callbacks_raw_turn_and_scoped_continuation() {
    let (temp, core) = isolated();
    let file = temp.path().join("video.mp4");
    fixture(&core, &file, "av");
    let silent = temp.path().join("silent.mp4");
    fixture(&core, &silent, "silent");
    let p = provider("http://127.0.0.1:9");
    let mut body = json!({"input":[{"role":"user","content":format!("## a: {}\n## b: {}",file.display(),silent.display())}],
        "store":false,"include":["message.output_text.logprobs"],"previous_response_id":"old"});
    let mut session = prepare_scoped(&core, &p, &mut body, None).await.unwrap();
    assert!(!session.is_empty());
    assert_eq!(
        body["include"],
        json!([
            "message.output_text.logprobs",
            "reasoning.encrypted_content"
        ])
    );
    let refs = references(&body, "input_video_reference");
    assert_eq!(refs.len(), 2);
    let id = &refs[0]["video_id"];
    assert_eq!(id.as_str().unwrap().len(), 28);
    assert_eq!(refs[0]["execution"], "client");
    let mut other = attach(&file);
    prepare(&core, &p, &mut other).await.unwrap();
    assert_eq!(
        references(&other, "input_video_reference")[0]["video_id"],
        *id
    );
    let calls = vec![
        json!({"type":"reasoning","encrypted_content":"opaque-history"}),
        json!({"type":"video_metadata_call","call_id":"m","video_id":id}),
        json!({"type":"video_read_call","call_id":"r","video_id":id,"start_seconds":0,"end_seconds":1.5,"modalities":["frames","audio"],
            "frames":{"fps":2,"crop":{"x":16,"y":16,"width":80,"height":60},"size":{"width":40,"height":30}}}),
        json!({"type":"video_read_call","call_id":"s","video_id":refs[1]["video_id"],"start_seconds":0,"end_seconds":1.0,"modalities":["frames","audio"],"frames":{"fps":2}}),
        json!({"type":"video_read_call","execution":"server","call_id":"server"}),
        json!({"type":"video_metadata_call","call_id":"unknown","video_id":"vid_unknown"}),
        json!({"type":"video_read_call","call_id":"invalid","video_id":id,"start_seconds":1,"end_seconds":0,"modalities":["audio"]}),
    ];
    assert!(
        session
            .advance(
                &core,
                &mut body,
                &json!({"status":"completed","id":"resp_1","output":[]}),
                &calls
            )
            .await
            .unwrap()
    );
    assert!(body.get("previous_response_id").is_none());
    let all = body["input"].as_array().unwrap();
    assert_eq!(all.len(), 1 + calls.len() + 5);
    assert_eq!(all[1], calls[0]);
    let tools = &all[(1 + calls.len())..];
    assert_eq!(tools[0]["output"]["width"], 160);
    assert_eq!(tools[0]["output"]["has_audio"], true);
    assert_eq!(tools[1]["type"], "video_read_call_output");
    assert_eq!(tools[1]["status"], "completed");
    let frames = tools[1]["output"]["frames"]
        .as_array()
        .unwrap_or_else(|| panic!("回调失败：{}", tools[1]));
    assert!((1..=48).contains(&frames.len()));
    assert!(
        frames[0]["image_url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/jpeg;base64,")
    );
    assert!(
        tools[1]["output"]["audio"]["audio_url"]
            .as_str()
            .unwrap()
            .starts_with("data:audio/wav;base64,")
    );
    assert!(tools[2]["output"]["frames"].is_array() && tools[2]["output"].get("audio").is_none());
    assert!(tools[3]["output"].is_string() && tools[4]["output"].is_string());
    assert!(
        !session
            .advance(
                &core,
                &mut body,
                &json!({"id":"final","status":"completed","output":[]}),
                &[]
            )
            .await
            .unwrap()
    );
    let continuing = || json!({"previous_response_id":"final","input":"继续"});
    let mut next = continuing();
    let mut resumed = prepare_scoped(&core, &p, &mut next, Some(&session))
        .await
        .unwrap();
    assert!(!resumed.is_empty());
    assert_eq!(next["tools"][0]["execution"], "client");
    let mut wrong = continuing();
    wrong["previous_response_id"] = json!("stale");
    assert!(
        prepare_scoped(&core, &p, &mut wrong, Some(&session))
            .await
            .unwrap()
            .is_empty()
    );
    let mut p2 = p.clone();
    p2["apiKey"] = json!("other");
    assert!(
        prepare_scoped(&core, &p2, &mut continuing(), Some(&session))
            .await
            .unwrap()
            .is_empty()
    );
    let meta = json!({"id":"resp_2","status":"completed","output":[calls[1]]});
    assert!(resumed.advance(&core, &mut next, &meta, &[]).await.unwrap());
    assert_eq!(next["previous_response_id"], "resp_2");
    assert_eq!(next["input"].as_array().unwrap().len(), 1);
    assert_eq!(next["input"][0]["output"]["height"], 120);
    // 切换权限、改变文件、重复工具回合都不能穿透本轮授权。
    core.db
        .set("proxySettings", &json!({"mediaAllowedRoots":[core.home]}))
        .unwrap();
    assert!(resumed.advance(&core, &mut next, &meta, &[]).await.unwrap());
    assert!(next["input"][0]["output"].is_string());
    assert!(!next.to_string().contains(&file.display().to_string()));
    core.db
        .set("proxySettings", &json!({"mediaBridgeEnabled":false}))
        .unwrap();
    assert!(resumed.advance(&core, &mut next, &meta, &[]).await.unwrap());
    assert!(next["input"][0]["output"].is_string());
    core.db.set("proxySettings", &json!({})).unwrap();
    std::fs::write(&file, b"changed").unwrap();
    assert!(resumed.advance(&core, &mut next, &meta, &[]).await.unwrap());
    assert!(next["input"][0]["output"].is_string());
    for _ in 4..MAX_VIDEO_TOOL_ROUNDS - 1 {
        assert!(resumed.advance(&core, &mut next, &meta, &[]).await.unwrap());
    }
    assert!(resumed.advance(&core, &mut next, &meta, &[]).await.is_err());
    assert!(
        !session
            .advance(
                &core,
                &mut body,
                &json!({"status":"failed","output":[calls[1]]}),
                &[]
            )
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn client_default_explicit_execution_and_rejected_upload_are_separate() {
    let (temp, core) = isolated();
    let mock = server(|_, _, _| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error":{"message":"拒绝 test-provider-only"}})),
        )
            .into_response()
    })
    .await;
    let p = provider(&mock.base);
    let video = temp.path().join("with_sound.mp4");
    fixture(&core, &video, "av");
    let mut body = attach(&video);
    assert!(
        !prepare_scoped(&core, &p, &mut body, None)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(body["tools"][0]["execution"], "client");
    assert!(mock.hits.lock().is_empty());
    for modes in [
        json!([{"type":"video_read","execution":"invalid"}]),
        json!([{"type":"video_read","execution":"server"},{"type":"video_read","execution":"client"}]),
        json!({}),
    ] {
        let mut req = attach(&video);
        req["tools"] = modes;
        assert_eq!(prepare(&core, &p, &mut req).await.unwrap_err().status, 400);
    }
    assert!(mock.hits.lock().is_empty());
    let mut explicit = attach(&video);
    explicit["tools"] = json!([{"type":"video_read","execution":"server"}]);
    let untouched = explicit.clone();
    let err = prepare(&core, &p, &mut explicit).await.unwrap_err();
    assert_eq!(err.status, 404);
    assert!(!err.message.contains("test-provider-only"));
    assert_eq!(untouched, explicit);
    assert_eq!(mock.hits.lock().len(), 1);
    core.db
        .set("proxySettings", &json!({"videoBridgeMode":"server"}))
        .unwrap();
    let mut configured = attach(&video);
    let session = prepare_scoped(&core, &p, &mut configured, None)
        .await
        .unwrap();
    assert!(!session.is_empty());
    assert_eq!(configured["tools"][0]["execution"], "client");
    assert_eq!(mock.hits.lock().len(), 2);
    let pcm = temp.path().join("多块.pcm");
    let payload: Vec<u8> = (0..(3 * 64 * 1024 + 17)).map(|i| (i % 251) as u8).collect();
    std::fs::write(&pcm, &payload).unwrap();
    let mut audio = attach(&pcm);
    prepare(&core, &p, &mut audio).await.unwrap();
    let data = references(&audio, "input_audio");
    let raw = data[0]["audio_url"]
        .as_str()
        .unwrap()
        .split_once(',')
        .unwrap()
        .1;
    assert_eq!(STANDARD.decode(raw).unwrap(), payload);
    assert_eq!(mock.hits.lock().len(), 2);
}

#[tokio::test]
async fn disabling_logs_and_cancellation_preserve_no_data() {
    let (temp, core) = isolated();
    let mock = server(|_, _, _| Json(json!({"data":[{"b64_json":"AA=="}]})).into_response()).await;
    image(&core, &mock.base);
    core.db
        .set("proxySettings", &json!({"logRequests":false}))
        .unwrap();
    let req = json_image("/v1/images/generations", json!({"prompt":"模拟"}));
    assert_eq!(forward(&core, req).await.unwrap().status(), 200);
    assert_eq!(core.db.logs(None, 5).unwrap()["total"], 0);
    let file = temp.path().join("sample.pcm");
    std::fs::write(&file, [0, 0]).unwrap();
    let mut body = attach(&file);
    let old = body.clone();
    core.shutdown.cancel();
    assert_eq!(
        prepare(&core, &provider(&mock.base), &mut body)
            .await
            .unwrap_err()
            .status,
        499
    );
    assert_eq!(old, body);
    assert_eq!(mock.hits.lock().len(), 1);
}

#[tokio::test]
async fn files_real_cancellation_is_not_success_or_a_model_request() {
    let (_dir, core) = isolated();
    let mock = server(|_, _, _| vec![b'x'; 512 * 1024].into_response()).await;
    activate(&core, provider(&mock.base));
    let res = forward(&core, request("GET", "/v1/files/file_x/content", "", ""))
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    // 拿到响应头就放弃读取，与交付最后一块不同。
    drop(res);
    let log = &core.db.logs(None, 1).unwrap()["items"][0];
    assert_eq!(log["statusCode"], 499);
    assert_eq!(log["outcome"], "cancelled");
    assert_eq!(log["inference"], false);
    assert_eq!(log["fileAction"], "content");
}
