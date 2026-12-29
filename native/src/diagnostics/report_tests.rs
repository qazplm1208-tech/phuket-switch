//! 范围报告只能使用当前窗口交来的合成快照；管理路由用内存请求，不绑定端口。
use super::{
    report::selection,
    tests::{isolated, patch, row},
};
use axum::{body::Body, http::Request};
use serde_json::{Value, json};
use tower::ServiceExt;

const PATH: &str = "/api/desktop/report/selection";
const LEGACY: &str = "/api/desktop/report";

fn params(scope: &str, matched: usize, rows: &[Value]) -> Value {
    json!({"scope":scope,"matched":matched,"items":rows})
}

#[tokio::test]
async fn selection_uses_snapshot_order_even_after_refresh_and_with_duplicate_ids() {
    let (_temp, core) = isolated();
    let source: Vec<_> = (0..150)
        .map(|i| {
            patch(
                row("同号"),
                json!({
                    "createdAt":format!("2026-12-29T11:{:02}:{:02}+08:00",i/60,i%60),
                    "statusCode":if i==147 {429}else{200}
                }),
            )
        })
        .collect();
    let single = params("single", 1, &source[147..148]);
    let filtered = params(
        "filtered",
        3,
        &[source[147].clone(), source[3].clone(), source[90].clone()],
    );
    drop(source);
    let changed = patch(
        row("同号"),
        json!({"createdAt":"2026-12-30T19:42:57Z","statusCode":502}),
    );
    core.db.add_log(&changed, None).unwrap();

    let answer = core.call("GET", PATH, single).await.unwrap();
    assert_eq!(answer.as_object().unwrap().len(), 5);
    assert_eq!(answer["version"], 1);
    assert_eq!(answer["scope"], "single");
    assert_eq!(answer["included"], 1);
    assert_eq!(answer["matched"], 1);
    let report = answer["report"].as_str().unwrap();
    assert!(report.contains("单条请求") && report.contains("UTC") && report.contains("429"));
    assert!(
        report.contains("| 2026-12-29 03:02:27 |") && !report.contains("| 2026-12-30 19:42:57 |")
    );
    assert_eq!(
        report.lines().filter(|s| s.starts_with("| 2026-")).count(),
        1
    );

    let answer = core.call("GET", PATH, filtered).await.unwrap();
    let order: Vec<_> = answer["report"]
        .as_str()
        .unwrap()
        .lines()
        .filter(|s| s.starts_with("| 2026-"))
        .map(|s| s.split_whitespace().nth(2).unwrap())
        .collect();
    assert_eq!(order, ["03:02:27", "03:00:03", "03:01:30"]);
    let old = core.call("GET", LEGACY, json!({})).await.unwrap();
    let text = old.as_str().unwrap();
    assert!(
        text.contains("| 2026-12-30 19:42:57 |")
            && text.contains("502")
            && text.contains("## 最近网络检测")
    );
    assert_eq!(core.db.logs(None, 100).unwrap()["total"], 1);
    core.close().await;
}

#[test]
fn selection_matches_exact_count_and_marks_only_a_real_cutoff() {
    for (scope, title) in [("filtered", "当前匹配"), ("recent", "最近记录")] {
        for n in [1usize, 99, 100, 101, crate::db::LOG_CAPACITY] {
            let included = n.min(100);
            let answer = selection(&params(scope, n, &vec![row("同号"); included])).unwrap();
            let report = answer["report"].as_str().unwrap();
            assert_eq!(answer.as_object().unwrap().len(), 5);
            assert_eq!(answer["version"], 1);
            assert_eq!(answer["scope"], scope);
            assert_eq!(answer["matched"], n);
            assert_eq!(answer["included"], included);
            assert!(report.contains(title) && report.contains("UTC"));
            assert!(report.contains(&format!("命中 {n} 条，实际收录 {included} 条")));
            assert_eq!(report.contains("仅含最近 100 条"), n > 100);
            assert_eq!(
                report.lines().filter(|s| s.starts_with("| 2026-")).count(),
                included
            );
        }
    }
}

#[test]
fn selection_keeps_retry_evidence_but_never_echoes_free_text() {
    let private = "合成标记 | \n# 注入\nhttps://example.invalid/x?a=1 name@example.invalid C:\\Users\\合成目录";
    let mut log = patch(
        row(private),
        json!({
            "statusCode":429,"outcome":"failed","attempts":2,"retryAfterMs":9000,"firstTokenMs":47,
            "transport":"websocket","upstreamTransport":"http","serviceTier":"priority","actualServiceTier":"default",
            "retryEvents":[{"reason":"retry","status":503,"error":private},{"reason":private,"status":private}],
            "nativeCache":{"trace":private},"fallbackReason":private,"retryBlocked":private
        }),
    );
    for key in [
        "model",
        "effectiveModel",
        "error",
        "providerName",
        "providerId",
        "phuketGroupName",
        "conversationTag",
        "conversationId",
        "prompt",
        "clientServiceTier",
        "url",
        "networkCode",
    ] {
        log[key] = json!(private);
    }
    let mut unknown = log.clone();
    for key in [
        "createdAt",
        "appType",
        "outcome",
        "attempts",
        "statusCode",
        "phuketGroupId",
        "transport",
        "upstreamTransport",
        "actualServiceTier",
        "serviceTier",
        "firstTokenMs",
        "latencyMs",
        "retryAfterMs",
    ] {
        unknown[key] = json!(private);
    }
    let answer = selection(&params("filtered", 2, &[log, unknown])).unwrap();
    let body = answer["report"].as_str().unwrap();
    for expected in [
        "429 失败 限流",
        "| 2 |",
        "限流等待 9000 ms",
        "503 同供应商重试",
        "WS → HTTP",
        "Fast → 上游 标准",
        "2000 / 47",
        "C1 / M1",
        "未记录",
    ] {
        assert!(body.contains(expected), "缺失白名单字段：{expected}");
    }
    let wire = answer.to_string();
    for forbidden in [
        "合成",
        "注入",
        "example.invalid",
        "://",
        "@",
        "Users",
        "## 本地代理",
        "## 最近网络检测",
        "仅含本机最近的请求概要",
    ] {
        assert!(!wire.contains(forbidden));
    }
    assert!(crate::redact(body) == body);
}

#[tokio::test]
async fn selection_rejects_bad_shapes_without_echo_or_fallback() {
    let (_temp, core) = isolated();
    let marker = "合成私有标记";
    let r = row(marker);
    let one = std::slice::from_ref(&r);
    for bad in [
        Value::Null,
        json!({}),
        json!([]),
        params("single", 0, &[]),
        params("single", 2, &[r.clone(), r.clone()]),
        params("filtered", 2, one),
        params("recent", 1, &[]),
        params("recent", 1, &[json!({})]),
        params("recent", 2, &[r.clone(), json!(null)]),
        params("filtered", 1, &[json!(marker)]),
        params("filtered", 101, &vec![r.clone(); 101]),
        params("recent", crate::db::LOG_CAPACITY + 1, &vec![r.clone(); 100]),
        params(marker, 1, one),
        json!({"scope":"single","matched":1,"items":{}}),
        json!({"scope":"single","matched":"1","items":one}),
        json!({"scope":"single","matched":1.0,"items":one}),
        json!({"scope":"single","matched":1,"items":one,"unknown":marker}),
    ] {
        let Err(e) = core.call("GET", PATH, bad).await else {
            panic!("无效参数不应生成报告")
        };
        assert_eq!(e.status, 400);
        assert!(!e.message.contains(marker));
    }
    assert!(
        core.call("GET", LEGACY, params("filtered", 1, one))
            .await
            .is_err()
    );
    assert!(
        core.call("POST", PATH, params("single", 1, one))
            .await
            .is_err()
    );
    core.close().await;
}

#[tokio::test]
async fn selection_and_legacy_reports_are_not_management_routes() {
    let (_temp, core) = isolated();
    let router = crate::api::router(core.clone());
    for path in [PATH, LEGACY] {
        for method in ["GET", "HEAD", "POST"] {
            let request = Request::builder()
                .method(method)
                .uri(path)
                .header("host", "127.0.0.1")
                .body(Body::empty())
                .unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), 404);
        }
    }
    core.close().await;
}
