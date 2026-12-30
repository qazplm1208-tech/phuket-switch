//! 推理已提交后的 502：只数本机真实收到的创建帧和 POST，不把握手当作推理。
use super::*;

fn rejected() -> Value {
    json!({"type":"response.failed","response":{"status":"failed","output":[],
        "error":{"status":502,"code":"bad_gateway","message":"模拟拒绝","retry_after_ms":0}}})
}

#[tokio::test]
async fn assigned_response_blocks_retry_and_failover_but_not_a_new_turn() {
    for native in [true, false] {
        let t = Sandbox::new();
        let mock = Mock::default();
        let url = mock.start().await;
        t.main(&url);
        t.provider(
            "codex",
            OPENAI,
            &url,
            "mock-backup",
            json!({"inFailoverQueue":true}),
            false,
        );
        let root = t.start(true).await;
        let mut client = ws_client(&root, ROUTE).await;
        let mut failed = rejected();
        failed["response"]["id"] = json!("resp_assigned");
        if native {
            mock.ws(WsReply::Events(vec![failed.clone()]));
            mock.ws(WsReply::Events(vec![complete_event("manual")]));
        } else {
            mock.push(Reply::sse(event(failed.clone())));
            mock.push(Reply::sse(event(complete_event("manual"))));
        }
        let input = json!({"model":MODEL,"store":false,"input":"相同合成输入"});
        let first = ws_turn(&mut client, input.clone()).await;
        assert_eq!(first, [failed]);
        assert_eq!(mock.frames.lock().len(), usize::from(native));
        assert_eq!(mock.seen.lock().len(), usize::from(!native));
        let next = ws_turn(&mut client, input).await;
        assert_eq!(next.last().unwrap()["response"]["id"], "manual");
        let rows = t.wait_logs(2).await;
        assert_eq!(rows[1]["statusCode"], 502);
        assert_eq!(rows[1]["attempts"], 1);
        assert_eq!(rows[1]["failoverCount"], 0);
        assert_eq!(rows[1]["retryBlocked"], "uncertain");
        assert!(rows[1].get("failureStage").is_none());
        assert_eq!(rows[1]["upstreamStatus"].as_u64(), (!native).then_some(200));
        assert_eq!(rows[0]["statusCode"], 200);
        assert_eq!(rows[0]["attempts"], 1);
        assert_eq!(mock.frames.lock().len() + mock.seen.lock().len(), 2);
        drop(client);
        t.core.close().await;
    }
}

#[tokio::test]
async fn ambiguous_gateway_or_prior_events_never_replay_and_results_keep_priority() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    let mut conflict = rejected();
    conflict["response"]["status"] = json!("completed");
    let mut paid = rejected();
    paid["response"]["usage"] = json!({"input_tokens":5});
    for (i,(events,reason)) in [
        (vec![json!({"type":"error","status":502,"error":{}})],"uncertain"),
        (vec![json!({"type":"error","status":502,"response_id":"resp_assigned","error":{"code":"bad_gateway"}})],"uncertain"),
        (vec![conflict],"uncertain"),
        (vec![json!({"type":"response.queued"}),rejected()],"uncertain"),
        (vec![paid],"result"),
        (vec![json!({"type":"response.output_text.delta","delta":"合成"}),rejected()],"result"),
    ].into_iter().enumerate(){
        mock.ws(WsReply::Events(events.clone()));
        let result=ws_turn(&mut client,json!({"model":MODEL,"input":"本机"})).await;
        assert_eq!(result,events);
        let rows=t.wait_logs(i+1).await;
        assert_eq!(rows[0]["attempts"],1);
        assert_eq!(rows[0]["retryBlocked"],reason);
        assert_eq!(mock.frames.lock().len(),i+1);
        assert!(mock.seen.lock().is_empty());
    }
    drop(client);
    t.core.close().await;
}

#[tokio::test]
async fn ws_http_gateway_obeys_sse_order_and_event_names() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    for (i, prefix) in [
        "data: [DONE]\n\n",
        "event: response.completed\n",
        "id: trace_qa\nevent: response.failed\n",
    ]
    .into_iter()
    .enumerate()
    {
        mock.push(Reply::sse(format!("{prefix}{}", event(rejected()))));
        if i == 2 {
            mock.push(Reply::success("recovered"));
        }
        let events = ws_turn(&mut client, json!({"model":MODEL,"input":"本机"})).await;
        let rows = t.wait_logs(i + 1).await;
        assert_eq!(rows[0]["upstreamStatus"], 200);
        if i == 2 {
            assert_eq!(events.last().unwrap()["response"]["id"], "recovered");
            assert_eq!(rows[0]["attempts"], 2);
        } else {
            assert_eq!(events, [rejected()]);
            assert_eq!(rows[0]["attempts"], 1);
            assert_eq!(rows[0]["retryBlocked"], "uncertain");
        }
    }
    assert_eq!(mock.seen.lock().len(), 4);
    assert!(mock.frames.lock().is_empty());
    drop(client);
    t.core.close().await;
}

#[tokio::test]
async fn gateway_tracking_fields_and_previous_turn_are_not_new_response_ids() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    mock.ws(WsReply::Events(vec![complete_event("prior")]));
    let _ = ws_turn(&mut client, json!({"model":MODEL,"input":"上一轮"})).await;
    let mut no_result = rejected();
    no_result["trace_id"] = json!("trace_qa");
    no_result["event_id"] = json!("event_qa");
    no_result["headers"] = json!({"x-request-id":"request_qa","trace_id":"trace_qa"});
    mock.ws(WsReply::Events(vec![no_result]));
    mock.ws(WsReply::Events(vec![complete_event("next")]));
    let next = ws_turn(
        &mut client,
        json!({"model":MODEL,"input":"增量","previous_response_id":"prior"}),
    )
    .await;
    assert_eq!(next.last().unwrap()["response"]["id"], "next");
    let rows = t.wait_logs(2).await;
    assert_eq!(rows[0]["statusCode"], 200);
    assert_eq!(rows[0]["attempts"], 2);
    assert_eq!(rows[0]["retryEvents"][0]["status"], 502);
    {
        let frames = mock.frames.lock();
        assert_eq!(frames.len(), 3);
        assert!(
            frames[1..]
                .iter()
                .all(|v| v["previous_response_id"] == "prior")
        );
    }
    assert!(mock.seen.lock().is_empty());
    drop(client);
    t.core.close().await;
}

#[tokio::test]
async fn reused_socket_cools_the_interrupted_wire_model_not_the_handshake_model() {
    for prewarm in [false, true] {
        let t = Sandbox::new();
        let mock = Mock::default();
        t.main(&mock.start().await);
        let second = "gpt-6.2-astra";
        let mut initial = json!({"model":MODEL,"service_tier":"default","input":"合成请求"});
        let mut switched = initial.clone();
        if prewarm {
            // 客户端型号相同，但预热用标准档；实际创建帧按映射使用另一型号。
            let mut fast = t.core.db.get("fastMode").unwrap();
            fast["strategy"] = json!("hybrid");
            fast["respectClientServiceTier"] = json!(true);
            fast["fastModelMap"] = json!({MODEL:second});
            t.core.db.set("fastMode", &fast).unwrap();
            switched["service_tier"] = json!("priority");
        } else {
            switched["model"] = json!(second);
            mock.ws(WsReply::Events(vec![complete_event("first")]));
        }
        mock.ws(WsReply::Disconnect);
        mock.ws(WsReply::Events(vec![complete_event("still-native")]));
        mock.push(Reply::success("cooled"));
        let root = t.start(true).await;
        let mut client = ws_client(&root, ROUTE).await;
        if prewarm {
            initial["generate"] = json!(false);
        }
        let _ = ws_turn(&mut client, initial.clone()).await;
        let sent = usize::from(!prewarm);
        assert_eq!(mock.frames.lock().len(), sent);
        assert_eq!(mock.upgrades.lock().len(), 1);
        let failure = ws_turn(&mut client, switched.clone()).await;
        assert_eq!(failure[0]["error"]["code"], "WS_UPSTREAM_INTERRUPTED");
        assert_eq!(mock.upgrades.lock().len(), 1);
        assert_eq!(mock.frames.lock().len(), sent + 1);
        assert_eq!(mock.frames.lock()[sent]["model"], second);
        assert!(mock.seen.lock().is_empty());

        remove(&mut initial, "generate");
        let unaffected = ws_turn(&mut client, initial).await;
        assert_eq!(unaffected.last().unwrap()["response"]["id"], "still-native");
        let cooled = ws_turn(&mut client, switched).await;
        assert_eq!(cooled.last().unwrap()["response"]["id"], "cooled");
        assert_eq!(mock.upgrades.lock().len(), 2);
        assert_eq!(mock.frames.lock().len(), sent + 2);
        assert_eq!(mock.frames.lock()[sent + 1]["model"], MODEL);
        assert_eq!(mock.seen.lock().len(), 1);
        assert_eq!(mock.seen.lock()[0].body["model"], second);
        let rows = t.wait_logs(sent + 3).await;
        assert_eq!(rows[0]["fallbackReason"], "ws_interrupted");
        assert_eq!(rows[1]["upstreamTransport"], "websocket");
        assert_eq!(rows[2]["attempts"], 1);
        drop(client);
        t.core.close().await;
    }
}
