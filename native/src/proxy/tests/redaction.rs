//! 请求记录与错误出口回归，全程只用隔离 SQLite 和本机回环。
use super::*;

#[tokio::test]
async fn new_and_legacy_logs_are_safe_without_rewriting_old_payloads() {
    let t = Sandbox::new();
    let db = &t.core.db;
    let conn = rusqlite::Connection::open(t.core.data.join("phuket-switch.db")).unwrap();
    let marker = crate::id().replace('-', "");
    let mut row = json!({"id":"new","model":MODEL,"statusCode":429,"retryAfterMs":9000,
        "outcome":"failed","error":format!("HTTP 429；Authorization: Bearer {marker}；等待9秒")});
    db.add_log(&row, Some(31)).unwrap();
    let stored = |id: &str| {
        conn.query_row("SELECT metadata FROM proxy_logs WHERE id=?1", [id], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
    };
    assert!(!stored("new").contains(&marker));
    row["id"] = json!("legacy");
    row["error"] = json!(format!(
        "限流 9 秒；[已隐藏] {marker}；{marker}@example.invalid；/home/{marker}/.config"
    ));
    let old = row.to_string();
    conn.execute(
        "INSERT INTO proxy_logs(id,metadata) VALUES(?1,?2)",
        ["legacy", &old],
    )
    .unwrap();
    row["id"] = json!("nested");
    row["error"] = json!({"message":"请求过多","headers":{"X-API-Key":marker}});
    db.record_response(&row, None);
    for _ in 0..2 {
        let result = t
            .core
            .call("GET", "/api/proxy/logs", json!({"limit":1000}))
            .await
            .unwrap();
        assert!(!result.to_string().contains(&marker));
        assert_eq!(result["total"], 3);
        assert!(
            list(&result["items"])
                .iter()
                .all(|r| r["model"] == MODEL && r["retryAfterMs"] == 9000)
        );
        assert!(result.to_string().contains("限流 9 秒"));
        assert!(
            db.billing_logs(31)
                .unwrap()
                .iter()
                .all(|r| !r.to_string().contains(&marker))
        );
        assert_eq!(db.billing_logs(32).unwrap().len(), 2);
        db.flush_logs().await;
    }
    assert!(!stored("nested").contains(&marker));
    assert!(stored("legacy") == old);
    let report = t
        .core
        .call("GET", "/api/desktop/report", json!({}))
        .await
        .unwrap();
    assert!(!report.to_string().contains(&marker));
}

#[tokio::test]
async fn upstream_error_is_still_json_and_success_is_not_filtered() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    t.cfg(json!({"autoRetryCount":0,"failoverEnabled":false}));
    let root = t.start(false).await;
    let marker = crate::id().replace('-', "");
    let error = json!({"error":{"code":"rate_limit_exceeded","message":format!(
        "HTTP 429；Authorization: Basic {marker}==；限流，请等待 9 秒。"),
        "headers":{"Authorization":format!("Bearer {marker}"),"X-API-Key":marker},"model":MODEL,"price":0.125}});
    mock.push(Reply::json(429, error).header("retry-after", "9"));
    let r = t
        .post(&root, json!({"model":MODEL,"input":"测试"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 429);
    assert_eq!(r.headers()["retry-after"], "9");
    let body: Value = r.json().await.unwrap();
    assert!(!body.to_string().contains(&marker));
    assert_eq!(body["error"]["code"], "rate_limit_exceeded");
    assert_eq!(body["error"]["model"], MODEL);
    assert_eq!(body["error"]["price"], 0.125);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("限流，请等待 9 秒")
    );
    let mut good = completed("ok");
    good["output_text"] = json!(format!("Authorization: Bearer {marker}"));
    let original = good.to_string();
    mock.push(Reply::json(200, good));
    let r = t
        .post(&root, json!({"model":MODEL,"input":"继续测试"}))
        .send()
        .await
        .unwrap();
    assert!(r.text().await.unwrap() == original);
    assert_eq!(mock.seen.lock().len(), 2);
}

#[tokio::test]
async fn websocket_hides_nested_error_headers_without_losing_the_code() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    t.cfg(json!({"autoRetryCount":0,"failoverEnabled":false}));
    let root = t.start(true).await;
    let marker = crate::id().replace('-', "");
    mock.ws(WsReply::Events(vec![
        json!({"type":"error","status":429,"error":{
            "message":format!("请求限流，9秒后重试。邮箱：{marker}@example.invalid"),
            "headers":{"x-api-key":marker,"retry-after":"9"},"code":"rate_limit_exceeded"
        }}),
    ]));
    let mut client = ws_client(&root, ROUTE).await;
    let output = ws_turn(&mut client, json!({"model":MODEL,"input":"仅本机校验"})).await;
    assert_eq!(output.len(), 1);
    assert!(!output[0].to_string().contains(&marker));
    assert_eq!(output[0]["error"]["code"], "rate_limit_exceeded");
    assert_eq!(output[0]["error"]["headers"]["retry-after"], "9");
    assert!(
        output[0]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("9秒")
    );
    assert_eq!(mock.frames.lock().len(), 1);
}

#[tokio::test]
async fn unsafe_refusals_keep_status_wait_and_never_retry_or_leak_prefixes() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    t.main(&url);
    t.provider(
        "codex",
        OPENAI,
        &url,
        "fixture-backup",
        json!({"inFailoverQueue":true}),
        false,
    );
    t.cfg(json!({"autoRetryCount":2,"failoverEnabled":true}));
    let root = t.start(false).await;
    let mime = "application/json";
    let large =
        json!({"error":{"message":format!("{TOKEN}{}","x".repeat(transport::MAX_DIAGNOSTIC))}})
            .to_string();
    let pieces = large
        .as_bytes()
        .chunks(4093)
        .map(|part| Ok::<_, std::io::Error>(Bytes::copy_from_slice(part)))
        .collect::<Vec<_>>();
    let prefix = Bytes::from(format!("{{\"error\":\"{TOKEN}"));
    let stalled = stream::iter([Ok::<_, std::io::Error>(prefix.clone())]).chain(stream::pending());
    let broken = stream::iter([Ok::<_, std::io::Error>(prefix)]).chain(stream::once(async {
        sleep(Duration::from_millis(100)).await;
        Err(std::io::Error::other("合成断流"))
    }));
    let cases = [
        Reply::raw(429, mime, large),
        Reply::raw(503, mime, Body::from_stream(stream::iter(pieces))),
        Reply::raw(503, mime, Body::from_stream(stalled)),
        Reply::raw(503, mime, Body::from_stream(broken)),
        Reply::raw(403, "application/octet-stream", format!("\0{TOKEN}")),
        Reply::raw(503, mime, [&[0xffu8][..], TOKEN.as_bytes()].concat()),
        Reply::raw(502, mime, format!("{{\"error\":\"{TOKEN}\"}} trailing")),
        Reply::raw(
            429,
            "text/event-stream",
            format!("data: {{\"error\":\"{TOKEN}\"\n\n"),
        ),
    ];
    for (i, reply) in cases.into_iter().enumerate() {
        let code = reply.code;
        mock.push(
            reply
                .header("retry-after", "17")
                .header("x-request-id", "local-trace")
                .header("request-id", TOKEN)
                .header("x-codex-routing-hint", "hidden"),
        );
        let result = t
            .post(&root, json!({"model":MODEL,"input":"本机拒绝测试"}))
            .send()
            .await
            .unwrap();
        assert_eq!(result.status().as_u16(), code);
        assert_eq!(result.headers()["retry-after"], "17");
        assert_eq!(result.headers()["x-request-id"], "local-trace");
        assert!(!result.headers().contains_key("request-id"));
        assert!(!result.headers().contains_key("x-codex-routing-hint"));
        assert!(header_text(result.headers(), "content-type").contains("application/json"));
        let data = result.bytes().await.unwrap();
        assert!(data.len() < 1024);
        let value: Value = serde_json::from_slice(&data).unwrap();
        let message = s(&value["error"], "message");
        assert!(
            message.contains("已省略")
                && message.contains(&code.to_string())
                && !value.to_string().contains(TOKEN)
        );
        let logs = t.wait_logs(i + 1).await;
        assert_eq!(mock.seen.lock().len(), i + 1);
        assert_eq!(logs[0]["statusCode"], code);
        assert_eq!(logs[0]["attempts"], 1);
        assert_eq!(logs[0]["retryBlocked"], "uncertain");
        assert!(!logs.to_string().contains(TOKEN));
        if code == 429 {
            assert!(logs[0]["retryAfterMs"].as_u64().is_some_and(|ms| ms > 0));
        }
    }
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn short_sse_refusal_is_cleaned_as_complete_events_and_keeps_retry_metadata() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    t.cfg(json!({"autoRetryCount":0,"failoverEnabled":false}));
    let root = t.start(false).await;
    let marker = crate::id();
    let raw = format!(
        "event: error\r\ndata: {{\r\ndata: \"error\":{{\"status_code\":429,\"retry_after_ms\":17000,\"message\":\"等待 17 秒\",\"\\u0061pi_key\":\"{marker}\",\"nested\":{{\"{TOKEN}\":42}}}}\r\ndata: }}\r\n\r\n"
    );
    let parts = raw
        .as_bytes()
        .chunks(3)
        .map(|b| Ok::<_, std::io::Error>(Bytes::copy_from_slice(b)))
        .collect::<Vec<_>>();
    mock.push(Reply::raw(
        429,
        "text/event-stream",
        Body::from_stream(stream::iter(parts)),
    ));
    let res = t
        .post(
            &root,
            json!({"model":MODEL,"input":"本机事件测试","stream":true}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 429);
    assert_eq!(res.headers()["retry-after"], "17");
    assert!(transport::streaming(res.headers()));
    let text = res.text().await.unwrap();
    assert!(!text.contains(&marker) && !text.contains(TOKEN) && text.contains("event: error"));
    let mut sse = metrics::Sse::new(transport::MAX_DIAGNOSTIC);
    let mut frames = sse.push(text.as_bytes());
    frames.extend(sse.finish());
    let [metrics::Frame::Data(event)] = frames.as_slice() else {
        panic!("应交付一条完整的错误事件")
    };
    assert_eq!(event["error"]["message"], "等待 17 秒");
    assert_eq!(event["error"]["retry_after_ms"], 17000);
    assert_eq!(event["error"]["api_key"], "[已隐藏]");
    assert_eq!(mock.seen.lock().len(), 1);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn exact_limit_and_ordinary_refusals_keep_their_original_bytes() {
    let t = Sandbox::new();
    let mock = Mock::default();
    t.main(&mock.start().await);
    t.cfg(json!({"autoRetryCount":0,"failoverEnabled":false}));
    let root = t.start(false).await;
    let mut limit = r#"{"error": {"message": "等待 3 秒", "code": "invalid_field"}}"#.to_owned();
    limit.push_str(&" ".repeat(transport::MAX_DIAGNOSTIC - limit.len()));
    for (mime, body) in [
        ("application/problem+json", limit),
        (
            "text/plain; charset=utf-8",
            "HTTP 400：请输入支持的模型。".to_owned(),
        ),
        (
            "text/event-stream",
            "event: error\r\ndata: {\"error\":{\"message\":\"参数不兼容\"}}\r\n\r\n".to_owned(),
        ),
    ] {
        mock.push(Reply::raw(400, mime, body.clone()));
        let res = t
            .post(&root, json!({"model":MODEL,"input":"本机测试"}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 400);
        assert!(res.bytes().await.unwrap().as_ref() == body.as_bytes());
    }
    assert_eq!(mock.seen.lock().len(), 3);
    stop(&t.core).await.unwrap();
}

#[tokio::test]
async fn disabled_logging_does_not_bypass_rejection_safety_on_aggregate_or_native_routes() {
    let t = Sandbox::new();
    let mock = Mock::default();
    let url = mock.start().await;
    let primary = t.main(&url);
    let secondary = t.provider(
        "gpt-native",
        OPENAI,
        &url,
        "fixture-aggregate",
        json!({}),
        true,
    );
    t.provider(
        "claude",
        CLAUDE,
        &url,
        "fixture-claude",
        json!({"model":"claude-test"}),
        true,
    );
    t.provider(
        "gemini",
        GOOGLE,
        &url,
        "fixture-gemini",
        json!({"model":"gemini-test"}),
        true,
    );
    let mut takeover = t.core.db.get("proxyTakeover").unwrap();
    let mut groups = t.core.db.get("connectionAggregates").unwrap();
    takeover["codex"] = json!(true);
    groups["codex"] = json!([primary["id"], secondary["id"]]);
    t.core
        .db
        .set_many(&[
            ("proxyTakeover", &takeover),
            ("connectionAggregates", &groups),
        ])
        .unwrap();
    let catalog =
        crate::aggregation::active(&t.core, "codex", &t.core.db.snapshot().unwrap(), &primary)
            .unwrap()
            .unwrap();
    let selected = catalog
        .models
        .iter()
        .find(|v| v["providerId"] == secondary["id"] && v["model"] == MODEL)
        .unwrap();
    t.cfg(json!({"logRequests":false,"autoRetryCount":2}));
    let root = t.start(false).await;
    for (path, body) in [
        (
            ROUTE,
            json!({"model":selected["id"],"input":"本机聚合测试"}),
        ),
        (
            "/v1/chat/completions",
            json!({"model":MODEL,"messages":[{"role":"user","content":"本机测试"}]}),
        ),
        (
            "/v1/messages",
            json!({"model":"claude-test","max_tokens":8,"messages":[{"role":"user","content":"本机测试"}]}),
        ),
        (
            "/gemini/v1beta/models/gemini-test:generateContent",
            json!({"contents":[{"role":"user","parts":[{"text":"本机测试"}]}]}),
        ),
    ] {
        let data = [
            &[0xff, 0x00][..],
            TOKEN.as_bytes(),
            b"fixture-aggregate",
            b"fixture-gemini",
            b"fixture-claude",
        ]
        .concat();
        mock.push(
            Reply::raw(503, "application/octet-stream", data)
                .header("retry-after", "3")
                .header("x-request-id", "local-aggregate"),
        );
        let res = t
            .core
            .client
            .post(format!("{root}{path}"))
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 503);
        assert_eq!(res.headers()["retry-after"], "3");
        assert_eq!(res.headers()["x-request-id"], "local-aggregate");
        let bytes = res.bytes().await.unwrap();
        let safe: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            bytes.len() < 1024
                && !safe.to_string().contains("fixture-")
                && !safe.to_string().contains(TOKEN)
        );
        assert!(s(&safe["error"], "message").contains("已省略"));
        match path {
            "/v1/messages" => assert_eq!(safe["type"], "error"),
            p if p.starts_with("/gemini/") => assert_eq!(safe["error"]["code"], 503),
            _ => assert_eq!(safe["error"]["code"], "UPSTREAM_ERROR"),
        }
    }
    assert_eq!(mock.seen.lock().len(), 4);
    assert!(t.logs().as_array().unwrap().is_empty());
    stop(&t.core).await.unwrap();
}
