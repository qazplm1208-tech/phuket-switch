//! 同名线路的真实回环：上游只见原名；客户端只在协议模型字段看见本地 ID。
use super::*;

struct Pair {
    t: Sandbox,
    a: Mock,
    b: Mock,
    root: String,
    alias: String,
}

impl Pair {
    async fn new() -> Self {
        let t = Sandbox::new();
        let a = Mock::default();
        let b = Mock::default();
        let p = t.main(&a.start().await);
        let q = t.provider(
            "codex",
            OPENAI,
            &b.start().await,
            "mock-side-b",
            json!({}),
            false,
        );
        t.cfg(json!({"autoRetryCount":0}));
        let group = enable(&t, "codex", &[&p, &q]);
        let alias = local(&group, &q, MODEL);
        let root = t.start(true).await;
        Self {
            t,
            a,
            b,
            root,
            alias,
        }
    }
    fn route(&self) {
        self.t
            .core
            .db
            .set("connectionAggregates", &json!({}))
            .unwrap();
    }
    async fn http(&self, body: Value) -> reqwest::Response {
        post(&self.t, &self.root, ROUTE, body).await
    }
}

#[tokio::test]
async fn ws_to_http_after_exit_stops_before_primary() {
    let x = Pair::new().await;
    x.b.ws(WsReply::Events(vec![complete_event("owned-by-b-ws")]));
    let mut socket = ws_client(&x.root, ROUTE).await;
    let first = ws_turn(&mut socket, json!({"model":x.alias,"input":"首轮"})).await;
    assert_eq!(first[0]["response"]["id"], "owned-by-b-ws");
    drop(socket);
    x.route();
    x.a.push(Reply::success("must-not-arrive"));
    let reply = x
        .http(json!({"model":MODEL,"input":"不能交给甲","previous_response_id":"owned-by-b-ws"}))
        .await;
    assert!(
        x.a.seen.lock().is_empty(),
        "退出聚合后向错误供应商发送了续接请求"
    );
    assert_eq!(reply.status(), 400);
    assert_eq!(
        reply.json::<Value>().await.unwrap()["error"]["code"],
        "previous_response_not_found"
    );
    assert_eq!(x.b.frames.lock().len(), 1);
    stop(&x.t.core).await.unwrap();
}

#[tokio::test]
async fn http_to_ws_after_exit_stops_before_primary() {
    let x = Pair::new().await;
    x.b.push(Reply::success("owned-by-b-http"));
    let first = get_ok(x.http(json!({"model":x.alias,"input":"首轮"})).await).await;
    assert_eq!(first["id"], "owned-by-b-http");
    x.route();
    x.a.ws(WsReply::Events(vec![complete_event("must-not-arrive")]));
    let mut socket = ws_client(&x.root, ROUTE).await;
    let reply = ws_turn(
        &mut socket,
        json!({"model":MODEL,"input":"不能交给甲","previous_response_id":"owned-by-b-http"}),
    )
    .await;
    assert!(
        x.a.upgrades.lock().is_empty() && x.a.frames.lock().is_empty(),
        "退出聚合后向错误供应商发起了 WS 续接"
    );
    assert_eq!(reply[0]["error"]["code"], "previous_response_not_found");
    assert_eq!(x.b.seen.lock().len(), 1);
    stop(&x.t.core).await.unwrap();
}

#[tokio::test]
async fn same_name_json_sse_ws_restore_alias_and_keep_payload() {
    let x = Pair::new().await;
    let req = json!({"model":x.alias,"input":"不改实际模型"});
    let mut raw = completed("raw-json");
    raw["output"] = json!([
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":MODEL}]},
        {"type":"function_call","name":"read","arguments":format!("{{\"model\":\"{MODEL}\"}}")}
    ]);
    raw["metadata"] = json!({"model":MODEL,"response":{"model":MODEL}});
    let mut expected = raw.clone();
    expected["model"] = json!(x.alias);
    x.b.push(Reply::json(200, raw.clone()));
    let reply = get_ok(x.http(req.clone()).await).await;
    assert_eq!(reply["model"], x.alias, "JSON 向客户端泄漏了真实模型字段");
    assert_eq!(reply, expected);
    let mut packet = json!({"type":"response.completed","response":raw});
    packet["response"]["id"] = json!("raw-sse");
    x.b.push(Reply::sse(event(packet.clone())));
    let got = x
        .http(json!({"model":x.alias,"input":"流式","stream":true}))
        .await
        .text()
        .await
        .unwrap();
    let mut wanted = packet.clone();
    wanted["response"]["model"] = json!(x.alias);
    assert_eq!(got, event(wanted.clone()));
    packet["response"]["id"] = json!("raw-ws");
    wanted["response"]["id"] = json!("raw-ws");
    x.b.ws(WsReply::Events(vec![packet]));
    let mut socket = ws_client(&x.root, ROUTE).await;
    let got = ws_turn(&mut socket, req).await;
    assert_eq!(got[0], wanted);
    assert_eq!(x.b.frames.lock()[0]["model"], MODEL);
    assert!(x.b.seen.lock().iter().all(|row| row.body["model"] == MODEL));
    assert!(x.a.seen.lock().is_empty());
    let logs = x.t.wait_logs(3).await;
    assert!(
        list(&logs)
            .iter()
            .all(|row| row["model"] == x.alias && row["effectiveModel"] == MODEL)
    );
    stop(&x.t.core).await.unwrap();
}

#[tokio::test]
async fn valid_cross_transport_uses_bound_provider_and_local_warm_does_not_escape() {
    let x = Pair::new().await;
    x.t.cfg(json!({"logRequests":false}));
    x.b.ws(WsReply::Events(vec![complete_event("from-ws")]));
    x.b.ws(WsReply::Events(vec![complete_event("back-on-ws")]));
    let mut socket = ws_client(&x.root, ROUTE).await;
    let warm = ws_turn(
        &mut socket,
        json!({"model":x.alias,"input":"本连接预热","generate":false}),
    )
    .await;
    let warm_id = &warm.last().unwrap()["response"]["id"];
    let invalid = x
        .http(json!({"model":x.alias,"previous_response_id":warm_id,"input":"不能外传"}))
        .await;
    assert_eq!(invalid.status(), 400);
    let first = ws_turn(
        &mut socket,
        json!({"previous_response_id":warm_id,"input":"首轮"}),
    )
    .await;
    assert_eq!(first[0]["response"]["model"], x.alias);
    x.b.push(Reply::sse(event(complete_event("from-http"))));
    let via_http = x
        .http(json!({"previous_response_id":"from-ws","input":"仅给乙","stream":true}))
        .await;
    let body = via_http.text().await.unwrap();
    assert!(body.contains(&x.alias) && body.contains("from-http"));
    let reject = ws_turn(
        &mut socket,
        json!({"previous_response_id":"from-http","model":MODEL,"input":"不准切线"}),
    )
    .await;
    assert_eq!(reject[0]["error"]["code"], "previous_response_not_found");
    let second = ws_turn(
        &mut socket,
        json!({"previous_response_id":"from-http","input":"仅给乙"}),
    )
    .await;
    assert_eq!(second[0]["response"]["model"], x.alias);
    assert_eq!(x.b.frames.lock()[1]["previous_response_id"], "from-http");
    assert_eq!(x.b.seen.lock()[0].body["previous_response_id"], "from-ws");
    assert_eq!(x.b.seen.lock().len(), 1);
    assert_eq!(x.b.frames.lock().len(), 2);
    assert!(x.a.seen.lock().is_empty() && x.a.upgrades.lock().is_empty());
    stop(&x.t.core).await.unwrap();
}

#[tokio::test]
async fn aggregate_large_split_wire_only_rewrites_protocol_model() {
    let x = Pair::new().await;
    let text = "正文🧭{}".repeat(36_000);
    for sse in [false, true] {
        let fake = json!({"model":MODEL,"response":{"model":MODEL},"name":"模拟工具",
            "input":{"model":MODEL},"arguments":format!("{{\"model\":\"{MODEL}\"}}"),"text":text});
        let mut raw = format!(
            r#"{{ "output": [{fake}], "mo\u0064el" : "{MODEL}", "id":"split-{sse}", "metadata":{fake}, "status":"completed", "usage":{{"input_tokens":9,"output_tokens":3,"total_tokens":12}} }}"#
        );
        if sse {
            raw = format!(
                "\u{feff}: 保留注释 {MODEL}\r\nevent: response.completed\r\nid: 12\r\ndata: {{\"type\":\"response.completed\",\r\ndata: \"response\":{raw}}}\r\n\r\ndata: [DONE]\r\n\r\n"
            );
        }
        let wanted = raw.replacen(
            &format!(r#""mo\u0064el" : "{MODEL}""#),
            &format!(r#""mo\u0064el" : "{}""#, x.alias),
            1,
        );
        assert_ne!(raw.len(), wanted.len());
        let data = Bytes::from(raw);
        let chunks = (0..data.len()).step_by(3111).map(move |start| {
            Ok::<Bytes, std::io::Error>(data.slice(start..(start + 3111).min(data.len())))
        });
        let kind = if sse {
            "text/event-stream"
        } else {
            "application/json"
        };
        x.b.push(Reply::raw(
            200,
            kind,
            Body::from_stream(stream::iter(chunks)),
        ));
        let res = x
            .http(json!({"model":x.alias,"input":"大分片","stream":sse}))
            .await;
        assert_eq!(res.status(), 200);
        let received = res.bytes().await.unwrap();
        assert_eq!(received.len(), wanted.len());
        assert!(
            received.as_ref() == wanted.as_bytes(),
            "模型字段以外的字节发生了变化"
        );
    }
    let logs = x.t.wait_logs(2).await;
    assert!(
        list(&logs)
            .iter()
            .all(|row| row["inputTokens"] == 9 && row["effectiveModel"] == MODEL)
    );
    x.route();
    for id in ["split-true", "split-false"] {
        assert_eq!(
            x.http(json!({"model":MODEL,"previous_response_id":id}))
                .await
                .status(),
            400
        );
    }
    assert!(x.a.seen.lock().is_empty());
    stop(&x.t.core).await.unwrap();
}

#[tokio::test]
async fn sse_id_is_protected_before_connection_closes() {
    let x = Pair::new().await;
    let first = event(
        json!({"type":"response.created","response":{"model":MODEL,"id":"pending","status":"in_progress"}}),
    );
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let parts = stream::once(async move { Ok::<Bytes, std::io::Error>(Bytes::from(first)) }).chain(
        stream::once(async move {
            let _ = rx.await;
            Ok(Bytes::from(event(complete_event("pending"))))
        }),
    );
    x.b.push(Reply::sse(Body::from_stream(parts)));
    let mut res = x
        .http(json!({"model":x.alias,"input":"首帧","stream":true}))
        .await;
    let ready = timeout(Duration::from_secs(1), res.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(std::str::from_utf8(&ready).unwrap().contains(&x.alias));
    x.route();
    let mut socket = ws_client(&x.root, ROUTE).await;
    let reject = ws_turn(
        &mut socket,
        json!({"previous_response_id":"pending","model":MODEL,"input":"不能带出"}),
    )
    .await;
    assert_eq!(reject[0]["error"]["code"], "previous_response_not_found");
    assert!(x.a.upgrades.lock().is_empty());
    tx.send(()).unwrap();
    let last = res.text().await.unwrap();
    assert!(last.contains(&x.alias));
    stop(&x.t.core).await.unwrap();
}

#[tokio::test]
async fn ws_http_fallback_and_non_aggregate_passthrough() {
    let x = Pair::new().await;
    x.b.push(Reply::success("fallback-json"));
    x.b.push(Reply::sse(event(complete_event("fallback-stream"))));
    let mut socket = ws_client(&x.root, ROUTE).await;
    for id in ["fallback-json", "fallback-stream"] {
        let events = ws_turn(&mut socket, json!({"model":x.alias,"input":"回退同一组"})).await;
        assert_eq!(events.last().unwrap()["response"]["model"], x.alias);
        assert_eq!(events.last().unwrap()["response"]["id"], id);
    }
    assert!(x.a.seen.lock().is_empty());
    x.route();
    let opaque = format!(
        "data: {{ \"type\":\"response.completed\", \"response\":{{\"status\":\"completed\", \"model\" : \"{MODEL}\"}} }}\r\n\r\n"
    );
    x.a.push(Reply::sse(opaque.clone()));
    let result = x
        .http(json!({"model":"custom-primary","input":"不改响应","stream":true}))
        .await;
    assert_eq!(result.text().await.unwrap(), opaque);
    x.a.ws(WsReply::Events(vec![complete_event("ordinary")]));
    let mut client = ws_client(&x.root, ROUTE).await;
    let reply = ws_turn(
        &mut client,
        json!({"model":"custom-primary","input":"普通路由"}),
    )
    .await;
    assert_eq!(reply[0]["response"]["model"], MODEL);
    stop(&x.t.core).await.unwrap();
}

#[tokio::test]
async fn chat_claude_and_gemini_only_change_their_own_model_fields() {
    let x = Pair::new().await;
    let claude = x.t.provider(
        "claude",
        CLAUDE,
        &x.a.start().await,
        TOKEN,
        json!({"model":"claude-test"}),
        true,
    );
    let side = x.t.provider(
        "claude",
        CLAUDE,
        &x.b.start().await,
        "mock-claude-b",
        json!({"model":"claude-test"}),
        false,
    );
    let messages = enable(&x.t, "claude", &[&claude, &side]);
    let name = local(&messages, &side, "claude-test");
    let copy = json!({"type":"tool_use","input":{"model":"claude-test"},"model":"claude-test"});
    x.b.push(Reply::json(
        200,
        json!({"type":"message","model":"claude-test","content":[copy]}),
    ));
    let result = get_ok(
        post(
            &x.t,
            &x.root,
            "/claude/v1/messages",
            json!({"model":name,"messages":[]}),
        )
        .await,
    )
    .await;
    assert_eq!(result["model"], name);
    assert_eq!(result["content"][0], copy);
    let start = json!({"type":"message_start","message":{"model":"claude-test","content":[copy]}});
    let tool = event(json!({"type":"content_block_start","content_block":copy}));
    let stop_event = event(json!({"type":"message_stop"}));
    x.b.push(Reply::sse(format!(
        "{}{tool}{stop_event}",
        event(start.clone())
    )));
    let stream = post(
        &x.t,
        &x.root,
        "/claude-desktop/v1/messages",
        json!({"model":name,"messages":[],"stream":true}),
    )
    .await
    .text()
    .await
    .unwrap();
    let mut wanted = start;
    wanted["message"]["model"] = json!(name);
    assert_eq!(stream, format!("{}{tool}{stop_event}", event(wanted)));

    let mut chat = json!({"model":MODEL,"choices":[{"message":{"model":MODEL,"content":MODEL,"tool_calls":[{"function":{"arguments":"{\"model\":1}"}}]}}]});
    x.b.push(Reply::sse(format!(
        "{}data: [DONE]\n\n",
        event(chat.clone())
    )));
    let got = post(
        &x.t,
        &x.root,
        "/v1/chat/completions",
        json!({"model":x.alias,"messages":[],"stream":true}),
    )
    .await
    .text()
    .await
    .unwrap();
    chat["model"] = json!(x.alias);
    assert_eq!(got, format!("{}data: [DONE]\n\n", event(chat)));

    let gem = x.t.provider(
        "gemini",
        GOOGLE,
        &x.a.start().await,
        TOKEN,
        json!({"model":"gemini-test"}),
        true,
    );
    let gem_b = x.t.provider(
        "gemini",
        GOOGLE,
        &x.b.start().await,
        "mock-gem-b",
        json!({"model":"gemini-test"}),
        false,
    );
    let group = enable(&x.t, "gemini", &[&gem, &gem_b]);
    let name = local(&group, &gem_b, "gemini-test");
    let path = format!("/gemini/v1beta/models/{name}:streamGenerateContent");
    let mut data = json!({"modelVersion":"gemini-version","candidates":[{"modelVersion":"gemini-version","content":{"parts":[{"text":"gemini-test"}]}}]});
    x.b.push(Reply::json(200, json!([data, data])));
    let gem_json = get_ok(post(&x.t, &x.root, &path, json!({"contents":[]})).await).await;
    x.b.push(Reply::sse(event(data.clone())));
    let gem_events = post(
        &x.t,
        &x.root,
        &format!("{path}?alt=sse"),
        json!({"contents":[]}),
    )
    .await
    .text()
    .await
    .unwrap();
    data["modelVersion"] = json!(name);
    assert_eq!(gem_json, json!([data, data]));
    assert_eq!(gem_events, event(data));
    assert!(x.a.seen.lock().is_empty());
    assert_eq!(x.b.seen.lock().len(), 5);
    stop(&x.t.core).await.unwrap();
}

#[tokio::test]
async fn ws_large_frame_and_cross_transport_collision_are_isolated() {
    let x = Pair::new().await;
    let mut large = complete_event("ambiguous");
    large["response"]["output"][0]["content"][0]["text"] =
        json!(format!("{}{}", MODEL, "🧭模型".repeat(80_000)));
    large["response"]["output"][0]["content"][0]["model"] = json!(MODEL);
    x.b.ws(WsReply::Events(vec![large.clone()]));
    let mut socket = ws_client(&x.root, ROUTE).await;
    let events = ws_turn(&mut socket, json!({"model":x.alias,"input":"大帧"})).await;
    large["response"]["model"] = json!(x.alias);
    assert!(events[0] == large);
    x.a.push(Reply::success("ambiguous"));
    get_ok(
        x.http(json!({"model":MODEL,"input":"不同线路返回相同编号"}))
            .await,
    )
    .await;
    for model in [MODEL, &x.alias] {
        let linked =
            json!({"model":model,"previous_response_id":"ambiguous","input":"拒绝不明确的续接"});
        assert_eq!(x.http(linked.clone()).await.status(), 400);
        let rejection = ws_turn(&mut socket, linked).await;
        assert_eq!(rejection[0]["error"]["code"], "previous_response_not_found");
    }
    assert!(x.a.frames.lock().is_empty() && x.b.seen.lock().is_empty());
    assert_eq!(x.a.seen.lock().len(), 1);
    assert_eq!(x.b.frames.lock().len(), 1);
    stop(&x.t.core).await.unwrap();
}

#[tokio::test]
async fn translated_http_sse_records_the_client_id_not_the_upstream_id() {
    let x = Pair::new().await;
    let main = x.t.core.db.current("codex").unwrap().unwrap();
    let claude = x.t.provider(
        "claude",
        CLAUDE,
        &x.b.start().await,
        "mock-claude",
        json!({"model":"claude-test"}),
        true,
    );
    let group = enable(&x.t, "codex", &[&main, &claude]);
    let alias = local(&group, &claude, "claude-test");
    x.b.push(Reply::sse(claude_stream()));
    let data = x
        .http(json!({"model":alias,"input":"合成输入","stream":true}))
        .await
        .text()
        .await
        .unwrap();
    assert!(data.contains("resp_msg_1") && data.contains(&alias));
    x.route();
    let mut socket = ws_client(&x.root, ROUTE).await;
    let linked = json!({"model":MODEL,"input":"不可切换到甲","previous_response_id":"resp_msg_1"});
    let refusal = ws_turn(&mut socket, linked).await;
    assert_eq!(refusal[0]["error"]["code"], "previous_response_not_found");
    assert!(x.a.upgrades.lock().is_empty() && x.a.seen.lock().is_empty());
    stop(&x.t.core).await.unwrap();
}

#[tokio::test]
async fn evicted_aggregate_ids_cannot_be_reused_as_route_continuations() {
    let x = Pair::new().await;
    let id = "resp/早期-旧线路";
    x.b.ws(WsReply::Events(vec![complete_event(id)]));
    let mut client = ws_client(&x.root, ROUTE).await;
    let response = ws_turn(&mut client, json!({"model":x.alias,"input":"早期请求"})).await;
    assert_eq!(response[0]["response"]["id"], id);
    let plan = x.t.plan(ROUTE, &json!({"model":x.alias}), HeaderMap::new());
    let binding = history::Binding::from_plan(&plan).unwrap();
    // 与真实交付共用入口，填满最近记录，不做一千次无关网络往返。
    for n in 0..1024 {
        binding.remember(&x.t.core, &format!("mock-active-{n}"), false);
    }
    x.route();
    let linked = json!({"model":MODEL,"previous_response_id":id,"input":"不转发"});
    assert_eq!(x.http(linked.clone()).await.status(), 400);
    let refused = ws_turn(&mut client, linked).await;
    assert_eq!(refused[0]["error"]["code"], "previous_response_not_found");
    assert!(x.a.seen.lock().is_empty() && x.a.upgrades.lock().is_empty());
    x.a.push(Reply::success("ordinary-result"));
    let normal = x
        .http(json!({"model":MODEL,"previous_response_id":"ordinary-id","input":"正常路由"}))
        .await;
    assert_eq!(get_ok(normal).await["id"], "ordinary-result");
    assert_eq!(x.a.seen.lock().len(), 1);
    stop(&x.t.core).await.unwrap();
}
