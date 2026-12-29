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
                conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}").await.unwrap();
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
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["code"],
        "UPSTREAM_ERROR"
    );
    server.await.unwrap();
    let logs = t.wait_logs(1).await;
    fields(&logs[0], None, Some("before_headers"));
    assert_eq!(logs[0]["attempts"], 2);
    assert_eq!(logs[0]["retryBlocked"], "uncertain");
    assert!(s(&logs[0], "error").contains("送达未知"));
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
