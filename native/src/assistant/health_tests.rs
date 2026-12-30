//! 只用合成历史和纯判读，不运行体检、网络探测、模型或修复。
use super::*;

fn status() -> Value {
    json!({"running":true,"takeover":{"codex":true},"settings":{"openaiWebSocket":true}})
}
fn change(src: &Value, extra: Value) -> Value {
    let mut row = src.clone();
    row.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    row
}
fn pair() -> (Value, Value) {
    let start = Utc::now() - chrono::Duration::seconds(15);
    let bad = json!({"appType":"codex","protocol":"openai-responses","model":"test-1","providerId":"内部来源",
        "phuketGroupId":42,"statusCode":429,"error":"合成私有标记","outcome":"failed","attempts":1,
        "transport":"http","upstreamTransport":"http","createdAt":start.to_rfc3339()});
    let ok = change(
        &bad,
        json!({"createdAt":(start+chrono::Duration::seconds(3)).to_rfc3339(),"statusCode":200,
        "error":null,"outcome":"completed","outputTokens":10}),
    );
    (bad, ok)
}
fn review(rows: &[Value]) -> Value {
    let item = finding(rows, &status()).unwrap_or_default();
    assert!(!item.to_string().contains("合成私有标记") && !item.to_string().contains("内部来源"));
    item
}

#[test]
fn recovery_requires_same_identifiable_route_and_a_later_model_completion() {
    let (err, ok) = pair();
    for delta in [
        json!({"attempts":0}),
        json!({"attempts":-1}),
        json!({"attempts":"1"}),
        json!({"streamInterrupted":true}),
        json!({"outcome":"incomplete"}),
        json!({"statusCode":499}),
        json!({"error":{"message":"合成私有标记"}}),
        json!({"statusCode":null}),
        json!({"providerId":"另一路"}),
        json!({"protocol":"another"}),
        json!({"appType":"claude"}),
        json!({"effectiveModel":"另一个模型"}),
        json!({"phuketGroupId":null}),
        json!({"phuketGroupId":43}),
        json!({"fileAction":"list"}),
        json!({"model":"files:get","effectiveModel":"test-1"}),
        json!({"createdAt":err["createdAt"]}),
        json!({"createdAt":(Utc::now()+chrono::Duration::hours(1)).to_rfc3339()}),
        json!({"latencyMs":-1}),
    ] {
        assert_eq!(
            review(&[change(&ok, delta), err.clone()])["id"],
            "recent-proxy-errors"
        );
    }
    for delta in [
        json!({"providerId":" "}),
        json!({"appType":null}),
        json!({"protocol":null}),
        json!({"phuketGroupId":"42"}),
        json!({"phuketGroupId":0}),
        json!({"phuketGroupId":null,"phuketGroupName":"同名"}),
    ] {
        assert_eq!(
            review(&[change(&err, delta.clone()), change(&ok, delta)])["id"],
            "recent-proxy-errors"
        );
    }
    for delta in [
        json!({}),
        json!({"statusCode":200.0,"attempts":1.0}),
        json!({"phuketGroupName":"另一个显示名"}),
        json!({"model":"别名","effectiveModel":"test-1"}),
    ] {
        assert_eq!(
            review(&[err.clone(), change(&ok, delta)])["id"],
            "recent-proxy-history"
        );
    }
    let bare = json!({"phuketGroupId":null});
    assert_eq!(
        review(&[change(&err, bare.clone()), change(&ok, bare)])["id"],
        "recent-proxy-history"
    );
}

#[test]
fn old_completion_needs_an_actual_output_count_even_when_it_is_zero() {
    let (bad, ok) = pair();
    let legacy = change(&ok, json!({"outcome":null,"attempts":null}));
    for count in [
        Value::Null,
        json!(-1),
        json!(1.5),
        json!("2"),
        json!(9007199254740992u64),
    ] {
        let partial = change(&legacy, json!({"outputTokens":count}));
        assert_eq!(
            review(&[bad.clone(), partial.clone()])["id"],
            "recent-proxy-errors"
        );
        assert_eq!(review(&[partial])["id"], "recent-proxy-unknown");
    }
    assert_eq!(
        review(&[bad, change(&legacy, json!({"outputTokens":0}))])["id"],
        "recent-proxy-history"
    );
}

#[test]
fn unknown_or_cancelled_records_are_not_a_failure_or_a_green_light() {
    let (bad, ok) = pair();
    for delta in [
        json!({"statusCode":null}),
        json!({"statusCode":103}),
        json!({"statusCode":600}),
        json!({"statusCode":"200"}),
        json!({"statusCode":0}),
        json!({"statusCode":499}),
    ] {
        let row = change(&ok, delta);
        let notice = review(std::slice::from_ref(&row));
        assert!(!failed(&row));
        assert_eq!(notice["severity"], "warn");
        assert!(notice["recommendedAction"].is_null() && !notice.to_string().contains("未发现"));
        let pending = review(&[row, bad.clone()]);
        assert_eq!(pending["id"], "recent-proxy-errors");
        assert!(s(&pending, "title").contains("429 × 1"));
    }
    assert!(review(&[change(&bad, json!({"attempts":0}))]).is_null());
    let cancel = review(&[change(&bad, json!({"outcome":"cancelled"}))]);
    assert!(s(&cancel, "detail").contains("未计为上游故障"));
}

#[test]
fn failures_keep_specific_reasons_and_unknown_dates_are_not_history() {
    let (err, ok) = pair();
    for (change_set, reason) in [
        (json!({"streamInterrupted":true}), "流中断"),
        (json!({"outcome":"incomplete"}), "未完成"),
        (json!({"outcome":"truncated"}), "流中断"),
    ] {
        let row = change(&ok, change_set);
        assert!(failed(&row) && category(&row).contains(reason));
        let actual = review(&[row]);
        assert!(s(&actual, "detail").contains(reason) && !actual.to_string().contains("200"));
    }
    for timestamp in [
        Value::Null,
        json!("时间无效"),
        json!((Utc::now() + chrono::Duration::days(1)).to_rfc3339()),
    ] {
        let r = change(
            &err,
            json!({"createdAt":timestamp,"retryAfterMs":60000,"retryBlocked":"uncertain"}),
        );
        let notice = review(&[r, ok.clone()]);
        assert_eq!(notice["id"], "recent-proxy-errors");
        assert!(
            s(&notice, "detail").contains("60 秒") && s(&notice, "detail").contains("核对用量")
        );
        assert!(!notice.to_string().contains("30 分钟") && notice["recommendedAction"].is_null());
    }
    for block in [json!(true), json!("result"), json!("uncertain")] {
        let r = change(&err, json!({"retryAfterMs":60000,"retryBlocked":block}));
        let item = review(&[r]);
        assert!(s(&item, "detail").contains("停止重试") && s(&item, "detail").contains("等待约"));
    }
    let file = change(&err, json!({"fileAction":"get","inference":false}));
    let notice = review(&[file, ok]);
    assert_eq!(notice["id"], "recent-proxy-errors");
    assert!(s(&notice, "detail").contains("文件操作"));
}

#[test]
fn a_ws_failure_needs_a_real_lane_before_suggesting_a_switch() {
    let (bad, ok) = pair();
    let ws = change(
        &bad,
        json!({"statusCode":502,"transport":"websocket","upstreamTransport":"websocket"}),
    );
    for delta in [
        json!({"attempts":0}),
        json!({"phuketGroupId":null}),
        json!({"streamInterrupted":true}),
        json!({"transport":"http","upstreamTransport":"websocket"}),
        json!({"upstreamTransport":null}),
    ] {
        let item = review(&[ws.clone(), change(&ok, delta)]);
        assert_eq!(item["id"], "recent-proxy-errors");
        assert!(item["recommendedAction"].is_null());
    }
    let http = review(&[ok.clone(), ws.clone()]);
    assert_eq!(http["id"], "recent-proxy-fallback");
    assert_eq!(http["recommendedAction"], "switch_to_http");
    let confirmed = change(
        &ok,
        json!({"transport":"websocket","upstreamTransport":"websocket"}),
    );
    assert_eq!(review(&[ws, confirmed])["id"], "recent-proxy-history");
}

#[test]
fn the_read_window_does_not_reach_outside_the_supplied_rows() {
    let (err, ok) = pair();
    let mut rows = vec![err; 25];
    rows.push(ok);
    let window = review(&rows[..25]);
    assert!(s(&window, "title").contains("429 × 25"));
    assert_eq!(review(&rows)["id"], "recent-proxy-history");
}

#[test]
fn diagnosis_uses_last_attempt_evidence_without_free_text_or_actions() {
    let (bad, ok) = pair();
    let base = change(
        &bad,
        json!({"statusCode":502,"error":"合成私有标记：余额不足 insufficient balance",
        "model":"合成模型标识","providerName":"合成提供者标识","headers":{"伪造":"合成头标识"},
        "body":"合成正文标识","attempts":2,"retryEvents":[{"reason":"retry","status":502}]}),
    );
    for (extra, expected) in [
        (
            json!({"failureStage":"connect_failed","inference":true}),
            "未建立上游连接",
        ),
        (
            json!({"failureStage":"before_headers","retryBlocked":"uncertain"}),
            "未取到响应头，送达未知",
        ),
        (
            json!({"failureStage":"upstream_status","upstreamStatus":502}),
            "上游返回 HTTP 502",
        ),
        (
            json!({"failureStage":"stream_interrupted","streaming":true,"streamInterrupted":true,
            "retryBlocked":"result","outcome":"truncated","upstreamStatus":200}),
            "部分输出后中断",
        ),
        (json!({"upstreamStatus":200}), "上游 HTTP 200，响应异常"),
    ] {
        let row = change(&base, extra);
        assert_eq!(category(&row), expected);
        let item = review(std::slice::from_ref(&row));
        let detail = s(&item, "detail");
        assert!(
            detail.starts_with("最后一次尝试：")
                && detail.contains(expected)
                && detail.contains("不要重复提交")
        );
        assert!(item["recommendedAction"].is_null() && item["id"] == "recent-proxy-errors");
        for word in [
            "合成",
            "内部来源",
            "余额",
            "配额",
            "connect_failed",
            "before_headers",
            "stream_interrupted",
            "upstream_status",
        ] {
            assert!(
                !item.to_string().contains(word),
                "诊断夹带了原始字段或误报余额"
            );
        }
        let resolved = change(&ok, json!({"model":"合成模型标识"}));
        assert_eq!(review(&[row, resolved])["id"], "recent-proxy-history");
    }
}

#[test]
fn stale_unknown_or_nested_evidence_cannot_attribute_a_502() {
    let (bad, _) = pair();
    let base = change(
        &bad,
        json!({"statusCode":502,"model":"合成模型标识","error":"余额不足 上游返回 HTTP 502",
        "responseBody":{"failureStage":"upstream_status","upstreamStatus":502}}),
    );
    for patch in [
        json!({}),
        json!({"failureStage":"connect_failed","inference":true,"upstreamStatus":502}),
        json!({"failureStage":"connect_failed","inference":true,"retryBlocked":"result"}),
        json!({"failureStage":"before_headers","upstreamStatus":502}),
        json!({"failureStage":"upstream_status","upstreamStatus":200}),
        json!({"failureStage":"合成未知枚举","upstreamStatus":200}),
        json!({"failureStage":"stream_interrupted","upstreamStatus":200}),
        json!({"upstreamStatus":502}),
    ] {
        let row = change(&base, patch);
        assert_eq!(category(&row), "上游或网络服务异常");
        let item = review(&[row]);
        assert!(item["recommendedAction"].is_null());
        for word in [
            "余额",
            "合成",
            "上游返回 HTTP 502",
            "部分输出后中断",
            "送达未知",
            "上游 HTTP 200",
        ] {
            assert!(!item.to_string().contains(word));
        }
    }
}

#[test]
fn http_evidence_on_other_statuses_keeps_the_existing_diagnosis_and_location() {
    let (bad, ok) = pair();
    let now = Utc::now();
    for (code, extra) in [
        (
            429,
            json!({"retryAfterMs":60000,"retryBlocked":"uncertain"}),
        ),
        (403, json!({})),
        (403, json!({"error":"余额不足"})),
        (403, json!({"error":"Insufficient balance"})),
        (400, json!({"nativeCache":{"diagnostic":"sent"}})),
        (503, json!({})),
        (200, json!({})),
        (
            200,
            json!({"transport":"websocket","fallbackReason":"ws_interrupted"}),
        ),
        (200, json!({"outcome":"incomplete"})),
        (
            200,
            json!({"outcome":"truncated","streaming":true,"streamInterrupted":true}),
        ),
    ] {
        let mut old = change(if code == 200 { &ok } else { &bad }, extra);
        old["statusCode"] = json!(code);
        let read = |row: &Value| assess(std::slice::from_ref(row), &status(), now);
        let original = read(&old);
        let mut current = change(&old, json!({"upstreamStatus":code}));
        for complete in [false, true] {
            if complete && code >= 400 {
                current["failureStage"] = json!("upstream_status");
            }
            let check = read(&current);
            assert!(
                check.finding == original.finding
                    && check.pending == original.pending
                    && check.unknown == original.unknown,
                "非 502 的状态、定位、建议和计数应完全一致：{code}"
            );
            assert_eq!(category(&current), category(&old));
            if code == 403 && old["error"] != "合成私有标记" {
                assert_eq!(category(&current), "余额或配额不足");
            }
            if let Some(finding) = check.finding
                && finding["id"] != "recent-proxy-ok"
            {
                assert!(s(&finding, "detail").contains("codex / test-1"));
            }
        }
    }
}
