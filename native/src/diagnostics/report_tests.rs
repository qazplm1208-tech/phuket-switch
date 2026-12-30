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

fn gateway_row(extra: Value) -> Value {
    let private = "合成标识 | 私有内容\nhttps://example.invalid/hidden";
    let base = json!({"id":private,"model":private,"providerId":private,"providerName":private,
        "conversationTag":private,"createdAt":"2026-12-29T01:00:00Z","appType":"codex","inference":true,
        "transport":"http","upstreamTransport":"http","attempts":1,"statusCode":502,"outcome":"failed",
        "error":"余额不足，伪造上游返回 HTTP 502","headers":{"伪造":private},"requestBody":private,
        "responseBody":{"failureStage":"upstream_status","upstreamStatus":502,"detail":private}});
    patch(base, extra)
}

fn results(text: &str) -> Vec<&str> {
    assert!(crate::redact(text) == text);
    for secret in [
        "合成标识",
        "私有内容",
        "伪造",
        "example.invalid",
        "before_headers",
        "connect_failed",
        "upstream_status",
        "stream_interrupted",
    ] {
        assert!(!text.contains(secret), "报告出现非白名单内容");
    }
    text.lines()
        .filter_map(|s| s.strip_prefix("| ")?.strip_suffix(" |"))
        .skip(2)
        .map(|line| {
            let fields: Vec<_> = line.split(" | ").collect();
            assert_eq!(fields.len(), 9);
            fields[5]
        })
        .collect()
}

#[test]
fn gateway_evidence_uses_identical_fixed_cells_in_every_scope() {
    let examples = [
        (
            json!({"failureStage":"before_headers","retryBlocked":"uncertain"}),
            "502 失败 未取到响应头，送达未知",
        ),
        (
            json!({"failureStage":"upstream_status","upstreamStatus":502}),
            "502 失败 上游返回 HTTP 502",
        ),
        (
            json!({"failureStage":"stream_interrupted","upstreamStatus":200,"streaming":true,
            "outcome":"truncated","streamInterrupted":true,"retryBlocked":"result"}),
            "502 流中断 部分输出后中断",
        ),
        (
            json!({"upstreamStatus":200,"attempts":2,"retryEvents":[{"status":502,"reason":"retry"}]}),
            "502 失败 上游 HTTP 200，响应异常",
        ),
        (
            json!({"upstreamStatus":200,"streamInterrupted":true,"streaming":true,
            "outcome":"truncated","retryBlocked":"uncertain"}),
            "502 流中断 上游 HTTP 200，响应异常",
        ),
        (
            json!({"failureStage":"stream_interrupted","streaming":true,"streamInterrupted":true,
            "transport":"websocket","upstreamTransport":"websocket","outcome":"truncated"}),
            "502 流中断 部分输出后中断",
        ),
        (
            json!({"failureStage":"stream_interrupted","streaming":true,"streamInterrupted":true,
            "upstreamStatus":206,"outcome":"failed"}),
            "502 流中断 部分输出后中断",
        ),
        (
            json!({"failureStage":"before_headers","attempts":2,"ttftMs":12,"retryEvents":[{"status":502,"reason":"retry"}]}),
            "502 失败 未取到响应头，送达未知",
        ),
        (
            json!({"failureStage":"connect_failed","attempts":2,"ttftMs":12,"retryEvents":[{"status":502,"reason":"retry"}]}),
            "502 失败 未建立上游连接",
        ),
    ];
    let rows = examples
        .iter()
        .map(|(extra, _)| gateway_row(extra.clone()))
        .collect::<Vec<_>>();
    let expected = examples.iter().map(|(_, text)| *text).collect::<Vec<_>>();
    let n = rows.len();
    let global = super::report::render(&rows, &Value::Null, &Value::Null);
    assert_eq!(results(&global), expected);
    assert!(global.contains("成功 0，异常或未完成 9") && global.contains("502 同供应商重试"));
    for scope in ["recent", "filtered"] {
        let receipt = selection(&params(scope, n, &rows)).unwrap();
        assert!(receipt["matched"] == n && receipt["included"] == n);
        assert_eq!(results(receipt["report"].as_str().unwrap()), expected);
    }
    for (index, row) in rows.iter().enumerate() {
        let receipt = selection(&params("single", 1, std::slice::from_ref(row))).unwrap();
        assert_eq!(
            results(receipt["report"].as_str().unwrap()),
            [expected[index]]
        );
    }
    let inspection = super::report::inspection(&rows, &[0, 2, 4, 8], 0, chrono::Utc::now());
    assert!(
        inspection["inspected"] == n && inspection["pending"] == 4 && inspection["unknown"] == 0
    );
    assert_eq!(
        results(inspection["all"]["report"].as_str().unwrap()),
        expected
    );
    assert_eq!(
        results(inspection["unresolved"]["report"].as_str().unwrap()),
        [expected[0], expected[2], expected[4], expected[8]]
    );
}

#[test]
fn contradictory_and_untrusted_gateway_hints_keep_the_legacy_result() {
    for extra in [
        json!({}),
        json!({"failureStage":"connect_failed","upstreamStatus":null}),
        json!({"failureStage":"connect_failed","upstreamStatus":502}),
        json!({"failureStage":"connect_failed","retryBlocked":"result","attempts":2}),
        json!({"failureStage":"connect_failed","observedUsage":true}),
        json!({"failureStage":"connect_failed","transport":"websocket","upstreamTransport":"websocket"}),
        json!({"failureStage":"before_headers","upstreamStatus":null}),
        json!({"failureStage":"before_headers","upstreamStatus":502}),
        json!({"failureStage":"before_headers","firstTokenMs":0}),
        json!({"failureStage":"before_headers","retryBlocked":"result"}),
        json!({"failureStage":"before_headers","outputTokens":3}),
        json!({"failureStage":"before_headers","attempts":0}),
        json!({"failureStage":"before_headers","attempts":"1"}),
        json!({"failureStage":"before_headers","outcome":"cancelled"}),
        json!({"failureStage":"before_headers","outcome":"not_sent"}),
        json!({"failureStage":"upstream_status","upstreamStatus":503}),
        json!({"failureStage":"upstream_status","upstreamStatus":"502"}),
        json!({"failureStage":"upstream_status","upstreamStatus":502.0}),
        json!({"failureStage":"upstream_status","upstreamStatus":502,"statusCode":200}),
        json!({"failureStage":"upstream_status","upstreamStatus":502,"outcome":"completed"}),
        json!({"failureStage":"upstream_status","upstreamStatus":502,"upstreamTransport":"websocket"}),
        json!({"failureStage":"stream_interrupted","upstreamStatus":200,"streaming":true}),
        json!({"failureStage":"stream_interrupted","upstreamStatus":502,"streaming":true,"streamInterrupted":true}),
        json!({"failureStage":"stream_interrupted","upstreamStatus":204,"streaming":true,"streamInterrupted":true}),
        json!({"failureStage":"stream_interrupted","streamInterrupted":true,"streaming":false}),
        json!({"failureStage":"合成标识","upstreamStatus":200}),
        json!({"failureStage":{"value":"upstream_status"},"upstreamStatus":502}),
        json!({"failureStage":null,"upstreamStatus":200}),
        json!({"upstreamStatus":502}),
        json!({"upstreamStatus":200,"outcome":"incomplete"}),
        json!({"retryEvents":[{"reason":"retry","status":502,"failureStage":"upstream_status"}]}),
    ] {
        let mut row = gateway_row(extra);
        let actual = super::report::render(std::slice::from_ref(&row), &Value::Null, &Value::Null);
        let _ = results(&actual);
        let map = row.as_object_mut().unwrap();
        map.remove("failureStage");
        map.remove("upstreamStatus");
        let prior = super::report::render(&[row], &Value::Null, &Value::Null);
        assert_eq!(
            actual.split_once("## 本地代理").unwrap().1,
            prior.split_once("## 本地代理").unwrap().1
        );
    }
}

// 使用独立的预期字面量，防止说明、空格或换行变化绕过桌面回执契约。
fn assert_attempt_note(body: &str, global: bool, expected: bool) {
    const BASE: &str =
        "所有时间为 UTC。代号只在本报告内有效。未包含账号、地址、密钥、对话正文及原始错误文本。";
    const EXTRA: &str =
        "发送次数按尝试计，不代表送达或扣费。502 描述末次尝试，首字耗时可能来自此前的尝试。";
    let prefix = if global {
        "仅含本机最近的请求概要，"
    } else {
        ""
    };
    let suffix = if expected { EXTRA } else { "" };
    let next = if global {
        "## 本地代理"
    } else {
        "## 请求记录"
    };
    assert!(body.contains(&format!("\n{prefix}{BASE}{suffix}\n\n{next}\n")));
    assert_eq!(body.matches(BASE).count(), 1);
    assert_eq!(body.matches(EXTRA).count(), usize::from(expected));
    let cells = results(body);
    assert_eq!(
        cells
            .iter()
            .any(|cell| cell.starts_with("502 失败 ") || cell.starts_with("502 流中断 ")),
        expected
    );
}

#[test]
fn attempt_note_matches_the_result_not_prior_codes_or_timing() {
    for (extra, expected) in [
        (json!({"failureStage":"connect_failed"}), true),
        (
            json!({"failureStage":"before_headers","attempts":2,"firstTokenMs":88}),
            true,
        ),
        (
            json!({"outcome":"truncated","streaming":true,"streamInterrupted":true}),
            true,
        ),
        (json!({"upstreamStatus":200}), true),
        (json!({"attempts":null,"statusCode":502.0}), true),
        (
            json!({"failureStage":"connect_failed","upstreamStatus":502}),
            true,
        ),
        (
            json!({"outcome":"cancelled","streamInterrupted":true}),
            false,
        ),
        (json!({"outcome":"not_sent"}), false),
        (json!({"attempts":0}), false),
        (json!({"outcome":"incomplete"}), false),
        (json!({"statusCode":"502"}), false),
        (json!({"statusCode":501.9}), false),
        (
            json!({"statusCode":null,"outcome":null,"error":null}),
            false,
        ),
        (
            json!({"statusCode":429,"attempts":502,"latencyMs":502,"firstTokenMs":502,
            "upstreamStatus":502,"retryEvents":[{"reason":"retry","status":502}]}),
            false,
        ),
    ] {
        let r = gateway_row(extra);
        let net = json!({"direct":{"configured":true,"statusCode":502,"latencyMs":502}});
        let rows = std::slice::from_ref(&r);
        let global = super::report::render(rows, &net, &Value::Null);
        assert_attempt_note(&global, true, expected);
        for scope in ["single", "filtered", "recent"] {
            let answer = selection(&params(scope, 1, rows)).unwrap();
            assert_attempt_note(answer["report"].as_str().unwrap(), false, expected);
        }
    }
}

#[test]
fn attempt_note_is_local_to_the_visible_range_and_each_inspection_receipt() {
    let prior =
        gateway_row(json!({"statusCode":429,"retryEvents":[{"status":502,"reason":"retry"}]}));
    let failed = gateway_row(json!({"failureStage":"upstream_status","upstreamStatus":502}));
    let mut rows = vec![prior.clone(); 100];
    rows.push(failed.clone());
    assert_attempt_note(
        &super::report::render(&rows, &Value::Null, &Value::Null),
        true,
        false,
    );
    for expected in [false, true] {
        if expected {
            rows[99] = failed.clone();
        }
        let answer = selection(&params("filtered", 101, &rows[..100])).unwrap();
        assert_attempt_note(answer["report"].as_str().unwrap(), false, expected);
    }
    let mixed = [prior, failed.clone(), failed];
    for (pending, expected) in [(&[0][..], false), (&[1, 2][..], true)] {
        let pair = super::report::inspection(&mixed, pending, 0, chrono::Utc::now());
        assert_attempt_note(pair["all"]["report"].as_str().unwrap(), false, true);
        assert_attempt_note(
            pair["unresolved"]["report"].as_str().unwrap(),
            false,
            expected,
        );
    }
}

#[tokio::test]
async fn attempt_note_keeps_persisted_previous_timing_and_last_connection_stage_separate() {
    let (_temp, core) = isolated();
    let sample = patch(
        row("末次建连"),
        json!({"inference":true,"statusCode":502,"outcome":"failed",
        "failureStage":"connect_failed","transport":"websocket","upstreamTransport":"http","attempts":2,
        "latencyMs":848,"firstTokenMs":88,"inputTokens":50,"retryEvents":[{"reason":"retry","status":429}]}),
    );
    core.db.add_log(&sample, None).unwrap();
    let saved = core.db.logs(None, 100).unwrap();
    let global = core.call("GET", LEGACY, json!({})).await.unwrap();
    let text = global.as_str().unwrap();
    assert_attempt_note(text, true, true);
    assert_eq!(results(text), ["502 失败 未建立上游连接"]);
    assert!(text.contains(
        "WS → HTTP | 未记录 | 502 失败 未建立上游连接 | 2 | 429 同供应商重试 | 848 / 88 |"
    ));
    assert!(!text.contains("上游返回 HTTP 502"));
    assert_eq!(core.db.logs(None, 100).unwrap(), saved);
    core.close().await;
}
