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
