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
