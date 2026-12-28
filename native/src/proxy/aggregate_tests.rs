//! 使用隔离数据目录和真实回环连接，既检查下游结果，也逐项核对上游实收消息。
use super::*;
use crate::aggregation::{self, Catalog};

#[path = "response_binding_tests.rs"]
mod response_binding;

fn enable(t: &Sandbox, app: &str, providers: &[&Value]) -> Catalog {
    let mut takeover = t.core.db.get("proxyTakeover").unwrap();
    let mut groups = t.core.db.get("connectionAggregates").unwrap();
    takeover[app] = json!(true);
    groups[app] = json!(providers.iter().map(|p| &p["id"]).collect::<Vec<_>>());
    t.core
        .db
        .set_many(&[
            ("proxyTakeover", &takeover),
            ("connectionAggregates", &groups),
        ])
        .unwrap();
    let current = t.core.db.current(app).unwrap().unwrap();
    aggregation::active(&t.core, app, &t.core.db.snapshot().unwrap(), &current)
        .unwrap()
        .unwrap()
}

fn local(group: &Catalog, p: &Value, model: &str) -> String {
    let row = group
        .models
        .iter()
        .find(|row| row["providerId"] == p["id"] && row["model"] == model)
        .unwrap();
    s(row, "id").to_owned()
}

async fn get(t: &Sandbox, root: &str, path: &str) -> Value {
    let res = t
        .core
        .client
        .get(format!("{root}{path}"))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "{path} {}", res.status());
    res.json().await.unwrap()
}

async fn post(t: &Sandbox, root: &str, path: &str, body: Value) -> reqwest::Response {
    t.core
        .client
        .post(format!("{root}{path}"))
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn local_discovery_exact_routes_compact_and_fail_closed() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let p = t.main(&url);
    let q = t.provider(
        "gpt-native",
        OPENAI,
        &url,
        "mock-selected",
        json!({"availableModels":["vendor/model","gpt-image-2"]}),
        true,
    );
    let backup = t.provider(
        "codex",
        OPENAI,
        &url,
        "mock-never",
        json!({"phuketGroupId":155,"inFailoverQueue":true}),
        false,
    );
    let group = enable(&t, "codex", &[&p, &q]);
    let alias = local(&group, &q, MODEL);
    let vendor = local(&group, &q, "vendor/model");
    let rules = json!([
        {"sourceClient":"codex","sourceModel":alias,"targetProviderId":backup["id"],"targetModel":"never","enabled":true},
        {"sourceClient":"codex","sourceModel":"*","targetProviderId":backup["id"],"targetModel":"routed","enabled":true}
    ]);
    let fast = json!({"routeAstraToOnlyAstra":true, "astraOnlyProviderId":backup["id"],
        "speedMode":"fast","strategy":"hybrid","fastModelMap":{MODEL:"gpt-mapped"}});
    t.core
        .db
        .set_many(&[("modelRoutes", &rules), ("fastMode", &fast)])
        .unwrap();
    t.cfg(json!({"autoRetryCount":0}));
    let root = t.start(false).await;
    let models = get(&t, &root, "/v1/models").await;
    let data = list(&models["data"]);
    assert_eq!(data.len(), 3);
    assert_eq!(data[0]["id"], MODEL);
    assert_eq!(data[1]["id"], alias);
    assert_ne!(data[0]["display_name"], data[1]["display_name"]);
    assert!(!models.to_string().contains("mock-"));
    assert!(mock.seen.lock().is_empty());

    let raw = event(complete_event("secondary"));
    mock.push(Reply::sse(raw.clone()));
    let delivery = t
        .post(
            &root,
            json!({"model":alias,"input":"测试消息","stream":true}),
        )
        .header("authorization", "Bearer incoming")
        .header("x-codex-turn-state", "external")
        .header("x-codex-routing-hint", "another-group")
        .send()
        .await
        .unwrap();
    let mut visible = complete_event("secondary");
    visible["response"]["model"] = json!(alias);
    assert_eq!(delivery.text().await.unwrap(), event(visible));
    mock.push(Reply::success("primary"));
    get_ok(
        t.post(&root, json!({"model":MODEL,"input":"主线路"}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    mock.push(Reply::json(
        200,
        json!({"id":"cmp","object":"response.compaction","output":[]}),
    ));
    get_ok(
        post(
            &t,
            &root,
            "/v1/responses/compact",
            json!({"model":vendor,"input":[]}),
        )
        .await,
    )
    .await;
    mock.push(Reply::json(200, json!({"object":"list","data":[]})));
    get(&t, &root, &format!("/v1/files?model={vendor}")).await;
    mock.push(Reply::json(
        503,
        json!({"error":{"code":"service_unavailable"}}),
    ));
    let bad = t
        .post(&root, json!({"model":alias,"input":"不可改走备用"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 503);
    let _ = bad.bytes().await.unwrap();
    for name in [
        "missing",
        "pks-ag-forged",
        "vendor/model",
        &format!("{alias}--fast"),
        &format!("{alias}--ultrafast"),
    ] {
        let res = t.post(&root, json!({"model":name})).send().await.unwrap();
        assert_eq!(res.status(), 400, "{name}");
    }
    assert_eq!(t.core.db.get("modelRoutes").unwrap(), rules);
    let logs = t.wait_logs(6).await;
    let row = list(&logs)
        .iter()
        .find(|row| row["model"] == alias && row["statusCode"] == 200)
        .unwrap();
    assert_eq!(row["appType"], "codex");
    assert_eq!(row["protocol"], OPENAI);
    assert_eq!(row["providerId"], q["id"]);
    assert_eq!(row["effectiveModel"], MODEL);
    assert_eq!(row["inputTokens"], 2048);
    assert_eq!(row["cachedTokens"], 1536);
    assert!(!logs.to_string().contains("mock-selected"));
    {
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), 5);
        for (i, row) in seen.iter().enumerate() {
            assert_eq!(
                row.headers["authorization"],
                if i == 1 {
                    format!("Bearer {TOKEN}")
                } else {
                    "Bearer mock-selected".to_owned()
                }
            );
            assert!(!row.headers.contains_key("x-codex-turn-state"));
            assert!(!row.headers.contains_key("x-codex-routing-hint"));
            assert!(!row.path.contains("pks-ag-") && !row.body.to_string().contains("pks-ag-"));
        }
        assert_eq!(seen[0].body["model"], MODEL);
        assert_eq!(seen[1].body["model"], MODEL);
        assert_eq!(seen[2].path, "/v1/responses/compact");
        assert_eq!(seen[2].body["model"], "vendor/model");
        assert_eq!(seen[3].path, "/v1/files");
    }
    t.core
        .db
        .set("proxyTakeover", &json!({"codex":false}))
        .unwrap();
    assert_eq!(
        t.post(&root, json!({"model":alias}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        t.core
            .client
            .get(format!("{root}/v1/files?model={alias}"))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(mock.seen.lock().len(), 5);
    mock.push(Reply::success("routed"));
    get_ok(t.post(&root, json!({"model":MODEL})).send().await.unwrap()).await;
    assert_eq!(mock.seen.lock()[5].body["model"], "routed");
    stop(&t.core).await.unwrap();
}

async fn get_ok(res: reqwest::Response) -> Value {
    let code = res.status();
    let body = res.json::<Value>().await.unwrap();
    assert_eq!(code, 200, "{body}");
    body
}

#[tokio::test]
async fn messages_responses_translation_both_directions() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let p = t.main(&url);
    let q = t.provider(
        "claude",
        CLAUDE,
        &url,
        "mock-claude",
        json!({"model":"vendor/claude-sonnet",
        "claudeModelMap":{"sonnet":"other-sonnet"}}),
        true,
    );
    let codex = enable(&t, "codex", &[&p, &q]);
    let claude = enable(&t, "claude", &[&q, &p]);
    let to_claude = local(&codex, &q, "vendor/claude-sonnet");
    let to_openai = local(&claude, &p, MODEL);
    let own = local(&claude, &q, "vendor/claude-sonnet");
    assert!(!to_claude.contains('/') && !own.contains('/'));
    assert_ne!(own, to_claude);
    let root = t.start(true).await;
    let list = get(&t, &root, "/claude-desktop/v1/models").await;
    assert_eq!(list["data"][0]["id"], own);
    let discovered = t
        .core
        .client
        .get(format!("{root}/v1/models"))
        .header("anthropic-version", "2023-06-01")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(discovered, list);
    let body =
        json!({"model":to_openai,"messages":[{"role":"user","content":"模拟"}],"max_tokens":16});
    let estimate = get_ok(post(&t, &root, "/v1/messages/count_tokens", body.clone()).await).await;
    assert!(estimate["input_tokens"].as_u64().unwrap() > 0);
    for path in ["/v1/responses/compact", "/v1/chat/completions"] {
        assert_eq!(
            post(&t, &root, path, json!({"model":to_claude}))
                .await
                .status(),
            400
        );
    }
    assert!(mock.seen.lock().is_empty());
    mock.push(Reply::success("translated"));
    let message = get_ok(post(&t, &root, "/claude-desktop/v1/messages", body).await).await;
    assert_eq!(message["type"], "message");
    assert_eq!(message["model"], to_openai);
    mock.push(Reply::sse(claude_stream()));
    let openai = json!({"model":to_claude,"input":"测试","stream":true});
    let reply = t
        .post(&root, openai.clone())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(reply.contains("跨协议回复") && reply.contains("response.completed"));
    mock.push(Reply::sse(claude_stream()));
    let mut ws = ws_client(&root, ROUTE).await;
    let translated = ws_turn(&mut ws, openai).await;
    assert_eq!(translated.last().unwrap()["type"], "response.completed");
    mock.push(Reply::json(200, json!({"type":"message","content":[]})));
    get_ok(
        post(
            &t,
            &root,
            "/v1/messages",
            json!({"model":own,"messages":[]}),
        )
        .await,
    )
    .await;
    {
        let rows = mock.seen.lock();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].path, ROUTE);
        assert_eq!(rows[0].body["model"], MODEL);
        assert_eq!(rows[0].headers["authorization"], format!("Bearer {TOKEN}"));
        assert!(!rows[0].headers.contains_key("x-api-key"));
        for row in &rows[1..] {
            assert_eq!(row.path, "/v1/messages");
            assert_eq!(row.body["model"], "vendor/claude-sonnet");
            assert_eq!(row.headers["x-api-key"], "mock-claude");
            assert!(!row.headers.contains_key("authorization"));
        }
    }
    assert!(mock.upgrades.lock().is_empty());
    let logs = t.wait_logs(7).await;
    assert!(
        super::list(&logs)
            .iter()
            .any(|r| r["translatedFrom"] == OPENAI
                && r["protocol"] == CLAUDE
                && r["model"] == to_claude
                && r["effectiveModel"] == "vendor/claude-sonnet")
    );
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn gemini_paths_discovery_and_harness_native() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let gem = t.provider(
        "gemini",
        GOOGLE,
        &url,
        "mock-gemini",
        json!({"model":"gemini-pro"}),
        true,
    );
    let ag = t.provider(
        "antigravity",
        GOOGLE,
        &url,
        "mock-antigravity",
        json!({"model":"models/gemini-pro",
        "availableModels":["vendor/model","../escape","gemini-image"]}),
        true,
    );
    let dsh = t.provider(
        DSH,
        GOOGLE,
        &url,
        "mock-dsh",
        json!({"model":"gemini-pro"}),
        true,
    );
    let groups = [
        ("gemini", &gem, &ag),
        ("antigravity", &ag, &gem),
        (DSH, &dsh, &ag),
    ];
    let root = t.start(false).await;
    let mut seen_ids = std::collections::HashSet::new();
    for (i, (app, main, other)) in groups.into_iter().enumerate() {
        let group = enable(&t, app, &[main, other]);
        let id = local(&group, other, "gemini-pro");
        assert!(seen_ids.insert(id.clone()));
        let path = format!("/{app}/v1beta/models");
        let data = get(&t, &root, &path).await;
        assert_eq!(list(&data["models"]).len(), 2);
        assert_eq!(data["models"][1]["name"], format!("models/{id}"));
        let meta = get(&t, &root, &format!("{path}/{id}")).await;
        assert_eq!(meta, data["models"][1]);
        if app == DSH {
            let dsh_list = get(&t, &root, "/deepseek-harness/v1/models").await;
            assert_eq!(dsh_list["data"][1]["id"], id);
            assert_eq!(
                post(
                    &t,
                    &root,
                    "/deepseek-harness/v1/responses",
                    json!({"model":id})
                )
                .await
                .status(),
                400
            );
        }
        for bad in [
            format!("{path}/{id}/extra:generateContent"),
            format!("{path}/{id}:predict"),
            format!("{path}/pks-ag-expired:generateContent"),
            format!("{path}/unknown:generateContent"),
        ] {
            assert_eq!(post(&t, &root, &bad, json!({})).await.status(), 400);
        }
        assert_eq!(mock.seen.lock().len(), i);
        mock.push(Reply::json(
            200,
            json!({"candidates":[],"usageMetadata":{"totalTokenCount":8}}),
        ));
        let body = json!({"model":format!("models/{id}"),"generateContentRequest":{"model":id}});
        get_ok(
            post(
                &t,
                &root,
                &format!("{path}/{id}:countTokens?key=bad&alt=json"),
                body,
            )
            .await,
        )
        .await;
        let requests = mock.seen.lock();
        let row = requests.last().unwrap();
        assert_eq!(row.path, "/v1beta/models/gemini-pro:countTokens?alt=json");
        assert_eq!(row.body["model"], "models/gemini-pro");
        assert_eq!(row.body["generateContentRequest"]["model"], "gemini-pro");
        assert_eq!(row.headers["x-goog-api-key"], s(other, "apiKey"));
    }
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn harness_text_protocol_selection() {
    for (proto, name, path, wrong) in [
        (OPENAI, MODEL, "/v1/responses", "/v1/messages"),
        (
            OPENAI,
            "deepseek-chat",
            "/v1/chat/completions",
            "/v1/responses",
        ),
        (
            CLAUDE,
            "claude-sonnet",
            "/v1/messages",
            "/v1/chat/completions",
        ),
    ] {
        let t = Sandbox::new();
        let mock = Mock::default();
        let url = mock.start().await;
        let main = t.provider(DSH, proto, &url, TOKEN, json!({"model":name}), true);
        let other = t.provider(
            DSH,
            proto,
            &url,
            "mock-harness",
            json!({"model":name}),
            false,
        );
        let group = enable(&t, DSH, &[&main, &other]);
        let id = local(&group, &other, name);
        let root = t.start(false).await;
        let data = get(&t, &root, "/deepseek-harness/v1/models").await;
        assert_eq!(data["data"][1]["id"], id);
        assert_eq!(
            post(
                &t,
                &root,
                &format!("/deepseek-harness{wrong}"),
                json!({"model":id})
            )
            .await
            .status(),
            400
        );
        mock.push(Reply::success("dsh"));
        get_ok(
            post(
                &t,
                &root,
                &format!("/deepseek-harness{path}"),
                json!({"model":id,"input":"测试"}),
            )
            .await,
        )
        .await;
        {
            let rows = mock.seen.lock();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].path, path);
            assert_eq!(rows[0].body["model"], name);
            if proto == OPENAI {
                assert_eq!(rows[0].headers["authorization"], "Bearer mock-harness");
            } else {
                assert_eq!(rows[0].headers["x-api-key"], "mock-harness");
            }
        }
        stop(&t.core).await.unwrap();
    }
}

#[tokio::test]
async fn websocket_and_http_history_pinned_across_same_key_groups() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let p = t.main(&url);
    // 地址、凭据、模型、显示名全部相同，供应商编号仍决定续接身份。
    let q = t.provider("codex", OPENAI, &url, TOKEN, json!({}), false);
    let group = enable(&t, "codex", &[&p, &q]);
    let alias = local(&group, &q, MODEL);
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    mock.ws(WsReply::Events(vec![complete_event("ws-one")]));
    mock.ws(WsReply::Events(vec![complete_event("ws-two")]));
    let warm = ws_turn(
        &mut client,
        json!({"model":alias,"generate":false,"input":"仅给副线路"}),
    )
    .await;
    let wid = &warm.last().unwrap()["response"]["id"];
    assert_eq!(warm[0]["response"]["model"], alias);
    let refuse = ws_turn(
        &mut client,
        json!({"model":MODEL,"previous_response_id":wid,"input":"换线"}),
    )
    .await;
    assert_eq!(refuse[0]["error"]["code"], "previous_response_not_found");
    let first = ws_turn(
        &mut client,
        json!({"previous_response_id":wid,"input":"第一轮"}),
    )
    .await;
    assert_eq!(first[0]["response"]["id"], "ws-one");
    let second = ws_turn(
        &mut client,
        json!({"previous_response_id":"ws-one","input":"第二轮"}),
    )
    .await;
    assert_eq!(second[0]["response"]["id"], "ws-two");
    for stale in ["ws-two", "unknown"] {
        let ev = ws_turn(
            &mut client,
            json!({"model":MODEL,"previous_response_id":stale,"input":"换线"}),
        )
        .await;
        assert_eq!(ev[0]["error"]["code"], "previous_response_not_found");
    }
    assert_eq!(mock.upgrades.lock().len(), 1);
    assert!(!mock.upgrades.lock()[0].contains_key("x-codex-routing-hint"));
    {
        let frames = mock.frames.lock();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["input"][0]["content"], "仅给副线路");
        assert_eq!(frames[0]["model"], MODEL);
        assert_eq!(frames[1]["previous_response_id"], "ws-one");
        assert_eq!(frames[1]["model"], MODEL);
    }
    t.cfg(json!({"logRequests":false}));
    mock.push(Reply::success("http-one"));
    mock.push(Reply::success("http-two"));
    get_ok(
        t.post(&root, json!({"model":alias,"input":"一"}))
            .send()
            .await
            .unwrap(),
    )
    .await;
    get_ok(
        t.post(
            &root,
            json!({"previous_response_id":"http-one","input":"二"}),
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(mock.seen.lock()[1].body["previous_response_id"], "http-one");
    assert_eq!(mock.seen.lock()[1].body["model"], MODEL);
    assert_eq!(
        t.post(
            &root,
            json!({"model":MODEL,"previous_response_id":"http-two"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        400
    );
    t.core.db.set_current("codex", s(&q, "id")).unwrap();
    assert_eq!(
        t.post(&root, json!({"model":alias}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    let ev = ws_turn(
        &mut client,
        json!({"model":alias,"input":"旧副线路已变主线路"}),
    )
    .await;
    assert_eq!(ev[0]["type"], "error");
    t.core.db.set("connectionAggregates", &json!({})).unwrap();
    assert_eq!(
        t.post(
            &root,
            json!({"model":MODEL,"previous_response_id":"http-two"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        400
    );
    assert_eq!(mock.seen.lock().len(), 2);
    assert_eq!(mock.frames.lock().len(), 2);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn listener_failure_only_reverts_new_binding() {
    let t = Sandbox::new();
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    t.cfg(json!({"port":socket.local_addr().unwrap().port()}));
    drop(socket);
    let reject = |value: &Value| -> Result<()> {
        assert_eq!(value["running"], true);
        Err(Error::bad("模拟配置提交失败"))
    };
    assert!(with_listener(&t.core, true, reject).await.is_err());
    assert_eq!(status(&t.core).unwrap()["running"], false);
    with_listener(&t.core, false, |value| {
        assert_eq!(value["running"], false);
        Ok(())
    })
    .await
    .unwrap();
    let before = start(&t.core).await.unwrap();
    assert!(with_listener(&t.core, true, reject).await.is_err());
    assert_eq!(status(&t.core).unwrap()["baseUrl"], before["baseUrl"]);
    stop(&t.core).await.unwrap();
}

#[test]
fn large_catalog_repeated_resolution_and_invalidation() {
    let t = Sandbox::new();
    let p = t.main("http://127.0.0.1:1");
    let names: Vec<_> = (0..4096)
        .map(|i| format!("vendor/long-model-prefix-abcdef-{i:04}"))
        .collect();
    let q = t.provider(
        "codex",
        OPENAI,
        "http://127.0.0.1:2",
        "mock-large",
        json!({"availableModels":names}),
        false,
    );
    let group = enable(&t, "codex", &[&p, &q]);
    assert_eq!(group.models.len(), 4098);
    let alias = local(&group, &q, &names[4095]);
    assert!(alias.len() <= 63);
    let req = json!({"model":alias});
    let run = || {
        routing::Plan::new(
            &t.core,
            t.core.db.get("proxySettings").unwrap(),
            Method::POST,
            &ROUTE.parse().unwrap(),
            HeaderMap::new(),
            &req,
        )
    };
    let start = Instant::now();
    assert_eq!(run().unwrap().provider(0)["id"], q["id"]);
    let cold = start.elapsed();
    let start = Instant::now();
    for _ in 0..10 {
        let plan = run().unwrap();
        assert_eq!(plan.target.as_deref(), Some(names[4095].as_str()));
        assert_eq!(plan.len(), 1);
    }
    eprintln!(
        "4098 项目录，首次解析 {:?}，同一快照后续 10 次共 {:?}",
        cold,
        start.elapsed()
    );
    t.core
        .db
        .set("connectionAggregates", &json!({"codex":[p["id"]]}))
        .unwrap();
    assert!(run().is_err());
    t.core
        .db
        .set("connectionAggregates", &json!({"codex":[q["id"],p["id"]]}))
        .unwrap();
    assert_eq!(run().unwrap().provider(0)["id"], q["id"]);
    t.core
        .db
        .update_provider(s(&q, "id"), &json!({"availableModels":["vendor/new"]}))
        .unwrap();
    assert!(run().is_err());
}

#[tokio::test]
async fn claude_code_gateway_discovery_without_version_header() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let codex = t.provider(
        "codex",
        OPENAI,
        &url,
        "mock-router",
        json!({"name":"路由二", "model":"vendor/reason", "availableModels":[MODEL]}),
        true,
    );
    let primary = t.provider("claude",CLAUDE,&url,"mock-messages",json!({"name":"线路一", "model":"sonnet-alt", "availableModels":["Claude-main","Anthropic-custom"]}),true);
    let other = t.provider(
        "claude",
        CLAUDE,
        &url,
        "mock-other",
        json!({"name":"线路三","model":"sonnet-alt"}),
        false,
    );
    let group = enable(&t, "claude", &[&primary, &codex, &other]);
    enable(&t, "codex", &[&codex]);
    let root = t.start(false).await;
    let path = "/claude/v1/models?limit=1000";
    let data = get(&t, &root, path).await;
    let rows = list(&data["data"]);
    assert_eq!(rows.len(), 6);
    // 还原 Claude Code 发现时的名称过滤，不依赖 anthropic-version。
    let shown = rows
        .iter()
        .filter(|r| {
            let id = s(r, "id").to_ascii_lowercase();
            id.contains("claude") || id.contains("anthropic")
        })
        .count();
    assert_eq!(shown, rows.len());
    let own = local(&group, &primary, "sonnet-alt");
    let second = local(&group, &other, "sonnet-alt");
    let via_openai = local(&group, &codex, "vendor/reason");
    for id in [&own, &second, &via_openai] {
        assert!(id.starts_with("pks-ag-claude-") && id.len() <= 63);
    }
    assert_ne!(own, second);
    assert_eq!(local(&group, &primary, "Claude-main"), "Claude-main");
    assert_eq!(
        local(&group, &primary, "Anthropic-custom"),
        "Anthropic-custom"
    );
    let row = rows.iter().find(|r| r["id"] == via_openai).unwrap();
    for k in ["display_name", "description"] {
        assert!(s(row, k).contains("vendor/reason") && s(row, k).contains("路由二"));
        assert!(!s(row, k).contains("claude"));
    }
    assert!(!data.to_string().contains("mock-"));
    assert_eq!(
        get(&t, &root, "/claude-desktop/v1/models?limit=1000").await,
        data
    );
    let standard = get(&t, &root, "/v1/models?limit=1000").await;
    assert_eq!(list(&standard["data"]).len(), 2);
    assert_ne!(standard["data"][0]["id"], data["data"][0]["id"]);
    assert!(mock.seen.lock().is_empty());
    let message = |id: &str| json!({"model":id,"messages":[{"role":"user","content":"测试"}],"max_tokens":24});
    let estimate = get_ok(
        post(
            &t,
            &root,
            "/claude/v1/messages/count_tokens",
            message(&via_openai),
        )
        .await,
    )
    .await;
    assert!(estimate["input_tokens"].as_u64().unwrap() > 0 && mock.seen.lock().is_empty());
    mock.push(Reply::success("gateway"));
    let text = get_ok(post(&t, &root, "/claude/v1/messages", message(&via_openai)).await).await;
    assert_eq!(text["type"], "message");
    for id in [&*own, "sonnet-alt", &*second] {
        mock.push(Reply::json(200, json!({"type":"message","content":[]})));
        get_ok(post(&t, &root, "/claude/v1/messages", message(id)).await).await;
    }
    assert_eq!(
        post(&t, &root, "/claude/v1/responses", message(&own))
            .await
            .status(),
        404
    );
    t.core.db.set("connectionAggregates", &json!({})).unwrap();
    assert_eq!(
        t.core
            .client
            .get(format!("{root}{path}"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        post(&t, &root, "/claude/v1/messages", message("sonnet-alt"))
            .await
            .status(),
        404
    );
    assert_eq!(
        post(&t, &root, "/v1/messages", message(&via_openai))
            .await
            .status(),
        400
    );
    {
        let requests = mock.seen.lock();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[0].path, ROUTE);
        assert_eq!(requests[0].body["model"], "vendor/reason");
        assert_eq!(requests[0].headers["authorization"], "Bearer mock-router");
        for (request, key) in
            requests[1..]
                .iter()
                .zip(["mock-messages", "mock-messages", "mock-other"])
        {
            assert_eq!(request.path, "/v1/messages");
            assert_eq!(request.headers["x-api-key"], key);
            assert_eq!(request.body["model"], "sonnet-alt");
        }
    }
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn dedicated_groups_need_explicit_matching_selection() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let normal = t.main(&url);
    let ultra = t.provider(
        "codex",
        OPENAI,
        &url,
        "mock-ultrafast",
        json!({"phuketGroupId":153, "availableModels":[MODEL,"plain"]}),
        false,
    );
    let only = t.provider(
        "codex",
        OPENAI,
        &url,
        "mock-astra",
        json!({"phuketGroupId":155, "availableModels":[MODEL,"gpt-6.2-sol"]}),
        false,
    );
    let group = enable(&t, "codex", &[&normal, &only, &ultra]);
    assert_eq!(group.models.len(), 3);
    let reserved = local(&group, &ultra, MODEL);
    let astra = local(&group, &only, MODEL);
    let root = t.start(false).await;
    let body = |id: &str| json!({"model":id,"input":"本地验证"});
    for wrong in [
        json!({"model":MODEL,"service_tier":"ultrafast"}),
        body("plain"),
        body("gpt-6.2-sol"),
        body(&format!("{astra}--fast")),
    ] {
        assert_eq!(post(&t, &root, ROUTE, wrong).await.status(), 400);
    }
    assert!(mock.seen.lock().is_empty());
    for (id, key) in [(MODEL, "main"), (&reserved, "ultra"), (&astra, "only")] {
        mock.push(Reply::success(key));
        get_ok(post(&t, &root, ROUTE, body(id)).await).await;
    }
    {
        let rows = mock.seen.lock();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].headers["authorization"], format!("Bearer {TOKEN}"));
        assert_eq!(rows[1].headers["authorization"], "Bearer mock-ultrafast");
        assert_eq!(rows[2].headers["authorization"], "Bearer mock-astra");
        assert_eq!(rows[1].body["service_tier"], "ultrafast");
        assert!(rows[0].body["service_tier"].is_null() && rows[2].body["service_tier"].is_null());
        assert!(rows.iter().all(|row| row.body["model"] == MODEL));
    }
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn ambiguous_response_id_cannot_cross_groups_even_after_a_stream() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let p = t.main(&url);
    let q = t.provider("codex", OPENAI, &url, "mock-secondary", json!({}), false);
    let group = enable(&t, "codex", &[&p, &q]);
    let alias = local(&group, &q, MODEL);
    let root = t.start(false).await;
    mock.push(Reply::sse(event(complete_event("duplicate"))));
    let stream = post(
        &t,
        &root,
        ROUTE,
        json!({"model":alias,"input":"仅给副线路","stream":true}),
    )
    .await;
    assert!(stream.text().await.unwrap().contains("response.completed"));
    let linked =
        |model: &str| json!({"model":model,"input":"续接","previous_response_id":"duplicate"});
    assert_eq!(post(&t, &root, ROUTE, linked(MODEL)).await.status(), 400);
    mock.push(Reply::success("continued"));
    get_ok(post(&t, &root, ROUTE, linked(&alias)).await).await;
    mock.push(Reply::success("duplicate"));
    get_ok(
        post(
            &t,
            &root,
            ROUTE,
            json!({"model":MODEL,"input":"来自另一组"}),
        )
        .await,
    )
    .await;
    for name in [&*alias, MODEL] {
        assert_eq!(post(&t, &root, ROUTE, linked(name)).await.status(), 400);
    }
    assert_eq!(mock.seen.lock().len(), 3);
    stop(&t.core).await.unwrap();
}
