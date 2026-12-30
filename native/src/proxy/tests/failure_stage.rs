//! 只检查真实网络事件和日志白名单。测试上游均在回环地址，使用隔离的临时库。
use super::*;

fn fields(row: &Value, status: Option<u64>, stage: Option<&str>) {
    assert_eq!(row.get("upstreamStatus").and_then(Value::as_u64), status);
    assert_eq!(row.get("failureStage").and_then(Value::as_str), stage);
    assert_eq!(row.get("upstreamStatus").is_some(), status.is_some());
    assert_eq!(row.get("failureStage").is_some(), stage.is_some());
}

#[tokio::test]
async fn http_status_and_in_band_502_are_distinct_including_a_prior_refusal() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(false).await;
    t.cfg(json!({"autoRetryCount":1,"failoverEnabled":false}));
    let fail = event(
        json!({"type":"response.failed","response":{"error":{"status":502,"message":"不写入日志"}}}),
    );
    let delta = event(json!({"type":"response.output_text.delta","delta":"部分回执"}));
    for (i, (last, http, code, phase)) in [
        (Reply::success("resp_last"), 200, 200, None),
        (
            Reply::json(502, json!({"error":{"message":"模拟拒绝"}})),
            502,
            502,
            Some("upstream_status"),
        ),
        (
            Reply::json(403, json!({"error":{"status":502}})),
            403,
            403,
            Some("upstream_status"),
        ),
        (Reply::sse(fail.clone()), 200, 502, None),
        (Reply::sse(delta.clone() + &fail), 200, 502, None),
        (
            Reply::sse(delta.clone()),
            200,
            502,
            Some("stream_interrupted"),
        ),
        (Reply::sse(": heartbeat\n\n"), 200, 502, None),
        (
            Reply::raw(200, "text/html", "<html>拒绝</html>"),
            200,
            502,
            None,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        mock.push(Reply::json(502, json!({"error":{"message":"未接单"}})));
        mock.push(last);
        let reply = t
            .post(
                &root,
                json!({"model":MODEL,"input":"仅合成", "stream":true}),
            )
            .send()
            .await
            .unwrap();
        let _ = reply.bytes().await.unwrap();
        let logs = t.wait_logs(i + 1).await;
        let row = &logs[0];
        assert_eq!(mock.seen.lock().len(), 2 * (i + 1));
        assert_eq!(row["attempts"], 2);
        assert_eq!(row["statusCode"], code);
        fields(row, Some(http), phase);
        if phase == Some("stream_interrupted") {
            assert_eq!(row["retryBlocked"], "result");
            assert_eq!(row["streamInterrupted"], true);
        }
        assert!(!row.to_string().contains("不写入日志"));
    }
    t.core.close().await;
}

#[tokio::test]
async fn missing_headers_on_final_attempt_cannot_reuse_an_old_502() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let t = Sandbox::new();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    t.main(&format!("http://{}", listener.local_addr().unwrap()));
    let root = t.start(false).await;
    t.cfg(json!({"autoRetryCount":1,"failoverEnabled":false}));
    let server = tokio::spawn(async move {
        for i in 0..2 {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut data = vec![];
            let mut chunk = [0; 4096];
            while !data.windows(8).any(|v| v == b"qa-input") {
                let n = conn.read(&mut chunk).await.unwrap();
                assert!(n > 0 && data.len() < 64 * 1024);
                data.extend_from_slice(&chunk[..n]);
            }
            if i == 0 {
                conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 32\r\n\r\n{\"error\":{\"code\":\"bad_gateway\"}}").await.unwrap();
            }
            conn.shutdown().await.unwrap();
        }
    });
    let response = t
        .post(&root, json!({"model":MODEL,"input":"qa-input"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 502);
    let reply = response.json::<Value>().await.unwrap();
    assert_eq!(reply["error"]["code"], "UPSTREAM_ERROR");
    let message = s(&reply["error"], "message");
    assert!(message.contains("末次尝试未收到响应头，送达未知"));
    assert!(message.contains("重试前请核对上一条回复或用量"));
    assert!(message.contains("Phuket Switch → 本地代理 → 请求日志"));
    assert!(!message.contains("未重放") && !message.contains("qa-input"));
    server.await.unwrap();
    let logs = t.wait_logs(1).await;
    fields(&logs[0], None, Some("before_headers"));
    assert_eq!(logs[0]["attempts"], 2);
    assert_eq!(logs[0]["retryBlocked"], "uncertain");
    assert!(s(&logs[0], "error").contains("送达未知"));
    t.core.close().await;
}

// 上一笔收到明确拒绝，第二笔根本未能建连。只读最后一次证据，不把第一次的头带过来。
#[tokio::test]
async fn refused_connection_after_an_http_rejection_is_only_the_last_attempt() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let t = Sandbox::new();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    t.main(&format!("http://{}", listener.local_addr().unwrap()));
    let root = t.start(false).await;
    t.cfg(json!({"autoRetryCount":1,"failoverEnabled":false,"requestTimeoutMs":10000}));
    let first = tokio::spawn(async move {
        let (mut conn, _) = listener.accept().await.unwrap();
        drop(listener);
        let mut bytes = Vec::new();
        let mut part = [0; 4096];
        while !bytes.windows(8).any(|chunk| chunk == b"qa-input") {
            let n = conn.read(&mut part).await.unwrap();
            assert!(n > 0 && bytes.len() < 65536);
            bytes.extend_from_slice(&part[..n]);
        }
        conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 32\r\n\r\n{\"error\":{\"code\":\"bad_gateway\"}}").await.unwrap();
        conn.shutdown().await.unwrap();
    });
    let response = t
        .post(&root, json!({"model":MODEL,"input":"qa-input"}))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 502);
    let reply = response.json::<Value>().await.unwrap();
    first.await.unwrap();
    let message = s(&reply["error"], "message");
    assert!(message.contains("末次尝试未建立上游连接"));
    let logs = t.wait_logs(1).await;
    let row = &logs[0];
    fields(row, None, Some("connect_failed"));
    assert_eq!(row["attempts"], 2);
    assert_eq!(row["retryEvents"][0]["status"], 502);
    assert!(row.get("retryBlocked").is_none());
    assert_eq!(
        row["error"],
        crate::diagnostics::insights::CONNECT_FAILED_LOG
    );
    for forbidden in [
        "送达未知",
        "未发送",
        "未扣费",
        "127.0.0.1",
        "qa-input",
        TOKEN,
    ] {
        assert!(!reply.to_string().contains(forbidden) && !row.to_string().contains(forbidden));
    }
    let report = t
        .core
        .call("GET", "/api/desktop/report", json!({}))
        .await
        .unwrap();
    assert!(
        report
            .as_str()
            .unwrap()
            .contains(" | 502 失败 未建立上游连接 | 2 | 502 同供应商重试 | ")
    );
    t.core.close().await;
}

#[tokio::test]
async fn connection_evidence_does_not_override_headers_results_cancellation_or_native_ws() {
    let t = Sandbox::new();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    t.main(&format!("http://{}", listener.local_addr().unwrap()));
    let input = json!({"model":MODEL,"input":"合成对照","stream":true});
    let plan = t.plan(ROUTE, &input, HeaderMap::new());
    let make = || metrics::Trace::new(&t.core, &plan, &input, None, false, Instant::now());
    for (index, case) in [
        "响应头",
        "已有生成",
        "取消",
        "非推理",
        "原生套接字",
        "未确认",
    ]
    .into_iter()
    .enumerate()
    {
        let mut trace = make();
        trace.attempt(if case == "原生套接字" {
            "websocket"
        } else {
            "http"
        });
        match case {
            "响应头" => trace.http_headers(502),
            "已有生成" => {
                trace.observe(&json!({"type":"response.output_text.delta","delta":"合成回复"}));
                trace.retry("retry", 502);
                trace.attempt("http");
            }
            "非推理" => trace.log["inference"] = json!(false),
            "未确认" => trace.block(),
            _ => {}
        }
        let accepted = trace.before_headers(true);
        assert_eq!(accepted, case == "取消");
        trace.finish(if case == "取消" { 499 } else { 502 });
        let logs = t.wait_logs(index + 1).await;
        assert_ne!(logs[0]["failureStage"], "connect_failed");
        if case == "响应头" {
            fields(&logs[0], Some(502), Some("upstream_status"));
        }
        if case == "取消" {
            fields(&logs[0], None, None);
        }
    }
    t.core.close().await;
}

#[tokio::test]
async fn websocket_output_and_disconnect_have_no_http_status() {
    let t = Sandbox::new();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    t.main(&format!("http://{}", listener.local_addr().unwrap()));
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = seen.clone();
    let api = Router::new().fallback(move |upgrade: WebSocketUpgrade| {
        let counter = counter.clone();
        async move {
            upgrade.on_upgrade(move |mut socket| async move {
                if socket.recv().await.is_some() {
                    counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    socket
                        .send(Message::Text(
                            json!({"type":"response.output_text.delta","delta":"部分输出"})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                    socket.send(Message::Close(None)).await.unwrap();
                }
            })
        }
    });
    let task = tokio::spawn(async move {
        axum::serve(listener, api).await.unwrap();
    });
    let root = t.start(true).await;
    let mut client = ws_client(&root, ROUTE).await;
    let reply = ws_turn(&mut client, json!({"model":MODEL,"input":"仅合成"})).await;
    assert_eq!(reply[0]["type"], "response.output_text.delta");
    let rows = t.wait_logs(1).await;
    fields(&rows[0], None, Some("stream_interrupted"));
    assert_eq!(rows[0]["retryBlocked"], "result");
    assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 1);
    drop(client);
    task.abort();
    t.core.close().await;
}

#[tokio::test]
async fn log_whitelist_does_not_accept_untrusted_stage_or_status_values() {
    let t = Sandbox::new();
    for (index, entry) in [
        json!({"upstreamStatus": {"value":502},"failureStage":{"where":"upstream_status"}}),
        json!({"upstreamStatus": -1,"failureStage":"unknown"}),
        json!({"upstreamStatus": 600,"failureStage":"upstream_status"}),
        json!({"upstreamStatus": 99,"failureStage":"响应头"}),
        json!({"upstreamStatus": "502","failureStage":"before_headers"}),
        json!({"upstreamStatus": 502.5,"failureStage":["upstream_status"]}),
        json!({"upstreamStatus": false,"failureStage":false}),
        json!({"error":"上游返回 HTTP 502。"}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut v = entry;
        v["id"] = json!(format!("模拟-{index}"));
        v["statusCode"] = json!(502);
        t.core.db.add_log(&v, None).unwrap();
        fields(&t.logs()[0], None, None);
    }
    let mut v = json!({"id":"不一致","upstreamStatus":200,"failureStage":"upstream_status","statusCode":502});
    t.core.db.add_log(&v, None).unwrap();
    fields(&t.logs()[0], Some(200), None);
    v["id"] = json!("未识别");
    v["failureStage"] = json!("其他任意文本");
    t.core.db.add_log(&v, None).unwrap();
    fields(&t.logs()[0], Some(200), None);
    t.core.close().await;
}

#[tokio::test]
async fn genuine_read_interruption_does_not_invent_a_gateway_response() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(false).await;
    let head = event(json!({"type":"response.output_text.delta","delta":"有输出"}));
    let expected = head.clone();
    let (cut, gate) = tokio::sync::oneshot::channel::<()>();
    let stream = stream::once(async move { Ok::<_, std::io::Error>(Bytes::from(head)) }).chain(
        stream::once(async move {
            let _ = gate.await;
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset))
        }),
    );
    mock.push(Reply::sse(Body::from_stream(stream)));
    let mut r = t
        .post(&root, json!({"model":MODEL,"input":"仅合成","stream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.chunk().await.unwrap().unwrap().as_ref(),
        expected.as_bytes()
    );
    cut.send(()).unwrap();
    assert!(r.bytes().await.is_err());
    let rows = t.wait_logs(1).await;
    assert_eq!(rows[0]["statusCode"], 502);
    fields(&rows[0], Some(200), Some("stream_interrupted"));
    assert_eq!(rows[0]["retryBlocked"], "result");
    assert_eq!(mock.seen.lock().len(), 1);
    t.core.close().await;
}

#[tokio::test]
async fn timeout_before_headers_is_not_a_received_504() {
    let t = Sandbox::new();
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    t.main(&format!("http://{}", socket.local_addr().unwrap()));
    let root = t.start(false).await;
    t.cfg(json!({"requestTimeoutMs":250,"autoRetryCount":0,"failoverEnabled":false}));
    let hold = tokio::spawn(async move {
        let (peer, _) = socket.accept().await.unwrap();
        let _peer = peer;
        std::future::pending::<()>().await;
    });
    let result = t
        .post(&root, json!({"model":MODEL,"input":"本机合成"}))
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), 504);
    hold.abort();
    let rows = t.wait_logs(1).await;
    fields(&rows[0], None, Some("before_headers"));
    assert_eq!(rows[0]["attempts"], 1);
    t.core.close().await;
}

#[tokio::test]
async fn attempt_evidence_is_reset_independently_of_existing_retry_protection() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let body = json!({"model":MODEL,"input":"本机合成","stream":true});
    let plan = t.plan(ROUTE, &body, HeaderMap::new());
    // 独立验证状态机，不发送请求。先有一条流内逻辑拒绝，再开始另一次尝试。
    let mut trace = metrics::Trace::new(&t.core, &plan, &body, None, false, Instant::now());
    trace.attempt("http");
    trace.http_headers(200);
    trace.observe(&json!({"type":"response.failed","response":{"error":{"status":502}}}));
    assert_eq!(trace.metrics.failed, Some(502));
    trace.retry("cache", 502);
    trace.attempt("websocket");
    trace.observe(&complete_event("done"));
    trace.finish(200);
    let rows = t.wait_logs(1).await;
    fields(&rows[0], None, None);
    assert_eq!(rows[0]["statusCode"], 200);
    assert_eq!(rows[0]["outcome"], "completed");
    assert_eq!(rows[0]["attempts"], 2);
    assert!(mock.seen.lock().is_empty());
    t.core.close().await;
}

#[tokio::test]
async fn pending_file_recovery_only_keeps_valid_stage_and_integer_status() {
    let t = Sandbox::new();
    // 普通自动恢复需要已有记录作为参照；另一归属的旧行不计入下面的两条样本。
    t.core
        .db
        .add_log(&json!({"id":"恢复参照","statusCode":200}), Some(9))
        .unwrap();
    let lock = rusqlite::Connection::open(t.core.data.join("phuket-switch.db")).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    t.core.db.record_response(
        &json!({"id":"有效","statusCode":502,"streaming":true,"streamInterrupted":true,
        "failureStage":"stream_interrupted","upstreamStatus":200}),
        Some(3),
    );
    t.core.db.record_response(
        &json!({"id":"无效","statusCode":502,"failureStage":{"私有字段":1},
        "upstreamStatus":[502]}),
        Some(3),
    );
    t.core.close().await;
    lock.execute_batch("ROLLBACK").unwrap();
    drop(lock);
    let restored = Core::isolated(t._dir.path()).unwrap();
    let rows = restored.db.billing_logs(3).unwrap();
    assert_eq!(rows.len(), 2);
    fields(&rows[0], None, None);
    fields(&rows[1], Some(200), Some("stream_interrupted"));
    assert!(restored.db.billing_logs(4).unwrap().is_empty());
    restored.close().await;
}

#[tokio::test]
async fn responses_gateway_without_a_receipt_never_resubmits_http_or_ws_fallback() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(true).await;
    let mut ws = ws_client(&root, ROUTE).await;
    let request = json!({"model":MODEL,"input":"仅合成","store":false});
    for (i, body) in ["", "Bad Gateway", "Bad Gateway"].into_iter().enumerate() {
        mock.push(Reply::raw(502, "text/plain", body));
        if i == 2 {
            let frames = ws_turn(&mut ws, request.clone()).await;
            assert_eq!(frames.last().unwrap()["status"], 502);
        } else {
            let res = t.post(&root, request.clone()).send().await.unwrap();
            assert_eq!(res.status(), 502);
            assert_eq!(res.text().await.unwrap(), body);
        }
        assert_eq!(mock.seen.lock().len(), i + 1);
        let rows = t.wait_logs(i + 1).await;
        fields(&rows[0], Some(502), Some("upstream_status"));
        assert_eq!(rows[0]["attempts"], 1);
        assert_eq!(rows[0]["retryBlocked"], "uncertain");
    }
    // 有结构化拒绝且无消费证据时仍遵从已有的有限重试。
    mock.push(Reply::json(
        502,
        json!({"error":{"code":"bad_gateway","message":"明确拒绝"}}),
    ));
    mock.push(Reply::success("resp_verified"));
    let res = t.post(&root, request).send().await.unwrap();
    assert_eq!(res.status(), 200);
    res.bytes().await.unwrap();
    let rows = t.wait_logs(4).await;
    fields(&rows[0], Some(200), None);
    assert_eq!(rows[0]["attempts"], 2);
    assert_eq!(mock.seen.lock().len(), 5);
    drop(ws);
    t.core.close().await;
}

// 真实 502 不等于供应商已明确拒单，空体之外还需辨别空壳、矛盾和已有结果。
#[test]
fn responses_gateway_requires_a_consistent_error_and_prioritizes_results() {
    use super::super::retry::Evidence;
    let json_gate = |value: Value| {
        Evidence::responses_gateway("application/json", value.to_string().as_bytes()).block
    };
    for value in [
        json!({}),
        json!({"message":"没有拒单凭证"}),
        json!({"error":null}),
        json!({"status":502,"error":{}}),
        json!({"error":{"message":" \t","code":null}}),
        json!({"error":{"request_id":"mock"}}),
        json!({"type":"error","message":"仅外层消息"}),
        json!({"error":{"status":200,"code":"bad_gateway"}}),
        json!({"error":{"status_code":302,"message":"冲突"}}),
        json!({"status":200,"error":{"code":"bad_gateway"}}),
        json!({"error":{"message":"错误"},"response":{"id":"resp_qa"}}),
        json!({"type":"response.failed","response":{"status":"queued","error":{"code":"bad_gateway"}}}),
    ] {
        assert_eq!(json_gate(value), Some("uncertain"));
    }
    for value in [
        json!({"error":{"message":"拒绝"}}),
        json!({"error":{"code":"bad_gateway"}}),
        json!({"error":{"type":"server_error"},"usage":{"input_tokens":0}}),
        json!({"type":"response.failed","response":{"status":"failed","error":{"status":502}}}),
    ] {
        assert_eq!(json_gate(value), None);
    }
    for value in [
        json!({"error":{},"usage":{"input_tokens":1}}),
        json!({"error":{"code":"bad_gateway"},"status":"completed","output_text":"合成"}),
        json!({"error":{"data":{"usage":{"output_tokens":2}}}}),
    ] {
        assert_eq!(json_gate(value), Some("result"));
    }
    let sse_gate =
        |text: &str| Evidence::responses_gateway("text/event-stream", text.as_bytes()).block;
    let end = event(
        json!({"type":"response.failed","response":{"status":"failed","error":{"code":"bad_gateway"}}}),
    );
    for text in [
        ": ping\n\n".to_owned(),
        "event: error\n\n".to_owned(),
        "event: error\ndata: {}\n\n".to_owned(),
        event(json!({"type":"response.failed","response":{"error":{}}})),
        format!("data: [DONE]\n\n{end}"),
        format!("event: response.completed\n{end}"),
        event(json!({"type":"response.created","response":{"status":"completed"}})) + &end,
    ] {
        assert_eq!(sse_gate(&text), Some("uncertain"));
    }
    assert_eq!(
        sse_gate(&format!("event: response.failed\n{end}data: [DONE]\n\n")),
        None
    );
    let delta = event(json!({"type":"response.output_text.delta","delta":"片段"}));
    for tail in [&end[..], "data: {\n\n"] {
        assert_eq!(sse_gate(&format!("{delta}{tail}")), Some("result"));
    }
}

#[tokio::test]
async fn unclear_gateway_never_fails_over_but_manual_repeat_still_reaches_the_provider() {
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
    let input = json!({"model":MODEL,"input":"重复的合成请求","store":false});
    let submit = || {
        t.post(&root, input.clone())
            .header("idempotency-key", "same")
            .header("session_id", "same")
    };
    mock.push(Reply::json(502, json!({})));
    mock.push(Reply::success("manual"));
    let response = submit().send().await.unwrap();
    assert_eq!(response.status(), 502);
    assert_eq!(response.text().await.unwrap(), "{}");
    assert_eq!(mock.seen.lock().len(), 1);
    let response = submit().send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.json::<Value>().await.unwrap()["id"], "manual");
    assert_eq!(mock.seen.lock().len(), 2);
    let mut ws = ws_client(&root, ROUTE).await;
    mock.push(Reply::raw(
        502,
        "text/event-stream",
        "event: error\ndata: {}\n\n",
    ));
    let events = ws_turn(&mut ws, input).await;
    assert_eq!(events.last().unwrap()["status"], 502);
    assert_eq!(mock.seen.lock().len(), 3);
    let rows = t.wait_logs(3).await;
    for i in [0, 2] {
        assert_eq!(rows[i]["attempts"], 1);
        assert_eq!(rows[i]["failoverCount"], 0);
        assert_eq!(rows[i]["retryBlocked"], "uncertain");
        fields(&rows[i], Some(502), Some("upstream_status"));
    }
    fields(&rows[1], Some(200), None);
    assert_eq!(rows[1]["attempts"], 1);
    drop(ws);
    t.core.close().await;
}

#[tokio::test]
async fn gateway_guard_does_not_change_discovery_chat_or_other_retryable_codes() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    let root = t.start(false).await;
    for (i, (route, status)) in [
        ("/v1/models", 502),
        ("/v1/chat/completions", 502),
        (ROUTE, 429),
        (ROUTE, 503),
    ]
    .into_iter()
    .enumerate()
    {
        // Chat 为写入型推理，应以真实结构化拒绝验证原来的恢复次数；其余控制不变。
        let error = if route == "/v1/chat/completions" {
            json!({"error":{"message":"明确拒绝"}})
        } else {
            json!({})
        };
        mock.push(Reply::json(status, error).header("retry-after", "0"));
        let request = match route {
            "/v1/models" => {
                mock.push(Reply::json(200, json!({"data":[{"id":"synthetic-model"}]})));
                t.core.client.get(format!("{root}{route}"))
            }
            "/v1/chat/completions" => {
                mock.push(Reply::json(
                    200,
                    json!({"choices":[{"message":{"role":"assistant","content":"合成"}}]}),
                ));
                t.core
                    .client
                    .post(format!("{root}{route}"))
                    .json(&json!({"model":MODEL,"messages":[{"role":"user","content":"合成"}]}))
            }
            _ => {
                mock.push(Reply::success("accepted"));
                t.post(&root, json!({"model":MODEL,"input":"合成"}))
            }
        };
        let reply = request.send().await.unwrap();
        assert_eq!(reply.status(), 200);
        reply.bytes().await.unwrap();
        assert_eq!(mock.seen.lock().len(), 2 * (i + 1));
    }
    t.core.close().await;
}

#[tokio::test]
async fn 写入型网关空壳和本轮回执不重提而明确拒绝仍能恢复() {
    for (app, protocol, path) in [
        ("codex", OPENAI, "/v1/chat/completions"),
        ("claude", CLAUDE, "/v1/messages"),
        (
            "gemini",
            GOOGLE,
            "/gemini/v1beta/models/local:generateContent",
        ),
        (
            "gemini",
            GOOGLE,
            "/gemini/v1beta/models/local:streamGenerateContent?alt=sse",
        ),
    ] {
        let t = Sandbox::new();
        let mock = Mock::default();
        t.provider(
            app,
            protocol,
            &mock.start().await,
            "",
            json!({"model":"local"}),
            true,
        );
        t.cfg(json!({"autoRetryCount":1,"failoverEnabled":false}));
        let root = t.start(false).await;
        let (body, rejected, receipt, good) = match protocol {
            CLAUDE => (
                json!({"model":"local","messages":[{"role":"user","content":"合成"}],"max_tokens":8}),
                json!({"type":"error","error":{"type":"api_error","message":"明确拒绝"},"request_id":"req_local"}),
                json!({"message":{"id":"msg_local"}}),
                json!({"id":"msg_next","type":"message","role":"assistant","content":[{"type":"text","text":"合成"}],"stop_reason":"end_turn"}),
            ),
            GOOGLE => (
                json!({"contents":[{"parts":[{"text":"合成"}]}]}),
                json!({"error":{"code":502,"status":"UNAVAILABLE","message":"明确拒绝"},"requestId":"req_local"}),
                json!({"responseId":"current"}),
                json!({"candidates":[{"content":{"parts":[{"text":"合成"}]},"finishReason":"STOP"}]}),
            ),
            _ => (
                json!({"model":"local","messages":[{"role":"user","content":"合成"}]}),
                json!({"error":{"id":"err_local","code":"bad_gateway","message":"明确拒绝"}}),
                json!({"id":"chatcmpl_current"}),
                json!({"choices":[{"message":{"role":"assistant","content":"合成"},"finish_reason":"stop"}]}),
            ),
        };
        let mut started = rejected.clone();
        started
            .as_object_mut()
            .unwrap()
            .extend(receipt.as_object().unwrap().clone());
        let mut cases = vec![json!({}), started];
        if protocol == GOOGLE {
            let mut nested = rejected.clone();
            nested["error"]["responseId"] = json!("current");
            cases.push(nested);
        }
        let blocked = cases.len();
        cases.push(rejected);
        for (i, v) in cases.into_iter().enumerate() {
            let retry = i == blocked;
            mock.push(Reply::json(502, v).header("retry-after", "0"));
            if retry {
                mock.push(if path.ends_with("alt=sse") {
                    Reply::sse(event(good.clone()))
                } else {
                    Reply::json(200, good.clone())
                });
            }
            let r = t
                .core
                .client
                .post(format!("{root}{path}"))
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status().as_u16(), if retry { 200 } else { 502 });
            r.bytes().await.unwrap();
            let logs = t.wait_logs(i + 1).await;
            assert_eq!(mock.seen.lock().len(), i + 1 + usize::from(retry));
            assert_eq!(logs[0]["attempts"], if retry { 2 } else { 1 });
            if retry {
                fields(&logs[0], Some(200), None);
                assert!(logs[0]["retryBlocked"].is_null());
            } else {
                fields(&logs[0], Some(502), Some("upstream_status"));
                assert_eq!(logs[0]["retryBlocked"], "uncertain");
            }
        }
        t.core.close().await;
    }
}

#[test]
fn 网关范围不包含计数文件或相似后缀() {
    for path in [
        "/v1/files",
        "/v1/models",
        "/v1/messages/count_tokens",
        "/v1/responses/compact",
        "/v1beta/models/m:countTokens",
        "/v1beta/files/m:generateContent",
        "/v1beta/models/m/n:generateContent",
        "/v1beta/models/:generateContent",
        "/v1beta/models/m:generateContentExtra",
    ] {
        assert!(
            retry::Evidence::post_gateway(path, "application/json", b"{}")
                .block
                .is_none()
        );
    }
}

#[tokio::test]
async fn 消息转响应沿用实际发出的协议识别嵌套拒绝() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.provider("claude", CLAUDE, &url, "", json!({"model":"local"}), true);
    let upstream = t.provider("codex", OPENAI, &url, "", json!({"model":"local"}), true);
    t.core.db.set("modelRoutes",&json!([{"enabled":true,"sourceClient":"claude","sourceModel":"local","targetProviderId":upstream["id"],"targetModel":"local"}])).unwrap();
    t.cfg(json!({"autoRetryCount":1,"failoverEnabled":false}));
    let root = t.start(false).await;
    for assigned in [true, false] {
        let mut event = json!({"type":"response.failed","response":{"status":"failed","error":{"code":"bad_gateway","message":"明确拒绝"}}});
        if assigned {
            event["response"]["id"] = json!("resp_current");
        }
        mock.push(Reply::json(502, event).header("retry-after", "0"));
        if !assigned {
            mock.push(Reply::success("resp_next"));
        }
        let r=t.core.client.post(format!("{root}/v1/messages"))
            .json(&json!({"model":"local","max_tokens":8,"messages":[{"role":"user","content":"本机合成"}]}))
            .send().await.unwrap();
        assert_eq!(r.status().as_u16(), if assigned { 502 } else { 200 });
        r.bytes().await.unwrap();
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), if assigned { 1 } else { 3 });
        assert!(seen.iter().all(|entry| entry.path == ROUTE));
    }
    t.core.close().await;
}

#[tokio::test]
async fn 响应转消息按实际消息回执阻止重提并保留明确拒绝恢复() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let target = t.provider("claude", CLAUDE, &url, "", json!({"model":"local"}), true);
    t.provider("codex", OPENAI, &url, "", json!({"model":"local"}), true);
    t.core.db.set("modelRoutes",&json!([{"enabled":true,"sourceClient":"codex","sourceModel":"local","targetProviderId":target["id"],"targetModel":"local"}])).unwrap();
    t.cfg(json!({"autoRetryCount":1,"failoverEnabled":false}));
    let root = t.start(false).await;
    for (i, extra) in [
        json!({"message":{"id":"msg_current"}}),
        json!({"stop_reason":"end_turn"}),
        json!({"request_id":"trace"}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut err = json!({"type":"error","error":{"type":"api_error","message":"明确拒绝"}});
        err.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let retry = i == 2;
        mock.push(Reply::json(502, err).header("retry-after", "0"));
        if retry {
            mock.push(Reply::json(200,json!({"type":"message","id":"msg_next","model":"local","role":"assistant","content":[{"type":"text","text":"合成"}],"stop_reason":"end_turn"})));
        }
        let res = t
            .post(&root, json!({"model":"local","input":"本机合成"}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), if retry { 200 } else { 502 });
        res.bytes().await.unwrap();
        let logs = t.wait_logs(i + 1).await;
        assert_eq!(logs[0]["attempts"], if retry { 2 } else { 1 });
        if retry {
            fields(&logs[0], Some(200), None);
        } else {
            fields(&logs[0], Some(502), Some("upstream_status"));
            assert_eq!(logs[0]["retryBlocked"], "uncertain");
        }
        let seen = mock.seen.lock();
        assert_eq!(seen.len(), i + 1 + usize::from(retry));
        assert!(seen.iter().all(|r| r.path == "/v1/messages"));
    }
    t.core.close().await;
}
