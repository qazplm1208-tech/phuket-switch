//! 两个前端用同一组计数边界，账单只用内存样本。
use super::*;
use serde_json::json;

fn sample(id: &str, input: u64, read: Option<u64>) -> Value {
    json!({"id":id,"inference":true,"attempts":1,"statusCode":200,"outcome":"completed",
        "model":"小模型","effectiveModel":"模型甲","appType":"codex","conversationTag":"会话甲",
        "providerId":"供应商甲","upstreamTransport":"http","inputTokens":input,"cachedTokens":read,
        "cacheHitRatePct":98.99,"outputTokens":10})
}

#[test]
fn selected_pairs_are_weighted_but_last_valid_is_the_first_matching_log() {
    let mut logs = vec![
        sample("a", 100, Some(50)),
        sample("b", 900, Some(0)),
        sample("c", 300, None),
    ];
    logs[1]["cacheHitRatePct"] = Value::Null;
    let report = Report::build(&logs, &Filters::default());
    assert_eq!(report.stats.cache_label(), "5%");
    assert_eq!(
        (report.stats.cache_reports, report.stats.successful),
        (2, 3)
    );
    assert_eq!(
        (report.stats.paired_read, report.stats.paired_input),
        (50, 1000)
    );
    assert_eq!(report.trend, [1, 0]);
    assert_eq!(cache_label(&logs[report.trend[1]]), "50%");
    assert_eq!(report.groups[0].stats.cache_label(), "5%");
    logs.insert(0, sample("new", 1_000_000, None));
    let filtered = Report::build(&logs, &Filters::default());
    assert_eq!(filtered.trend.last(), Some(&1));
    assert_eq!(filtered.stats.cache_label(), "5%");
    assert_eq!(filtered.stats.read, Some(50));
}

#[test]
fn missing_invalid_zero_and_half_up_rounding_do_not_overlap() {
    let mut logs = vec![
        sample("a", 50, None),
        sample("b", 0, Some(0)),
        sample("c", 10, Some(11)),
    ];
    for (k, v) in [
        ("inputTokens", json!(-2)),
        ("inputTokens", json!(9_007_199_254_740_992_u64)),
        ("cachedTokens", json!(-1)),
        ("cachedTokens", json!(0.5)),
        ("cachedTokens", json!("50")),
    ] {
        let mut row = sample("bad", 100, Some(30));
        row[k] = v;
        logs.push(row);
    }
    let none = Report::build(&logs, &Filters::default());
    assert_eq!(none.stats.cache_label(), "—");
    assert_eq!(none.stats.cache_reports, 0);
    assert!(none.trend.is_empty() && none.stats.read.is_none());
    logs.insert(0, sample("zero", 100, Some(0)));
    let zero = Report::build(&logs, &Filters::default());
    assert_eq!(zero.stats.cache_label(), "0%");
    assert_eq!(zero.stats.read, Some(0));
    assert_eq!(zero.trend, [0]);
    for (n, text) in [
        (32, "3.13%"),
        (20_000, "0.01%"),
        (40_000, "<0.01%"),
        (3, "33.33%"),
    ] {
        let v = sample("round", n, Some(1));
        assert_eq!(cache_label(&v), text);
        assert_eq!(
            Report::build(&[v], &Filters::default()).stats.cache_label(),
            text
        );
    }
}

#[test]
fn unsuccessful_cancelled_unsent_and_non_inference_never_feed_the_trend() {
    let mut rows = vec![];
    for (key, value) in [
        ("outcome", json!("failed")),
        ("outcome", json!("truncated")),
        ("outcome", json!("incomplete")),
        ("error", json!("合成错误")),
        ("statusCode", json!(503)),
        ("streamInterrupted", json!(true)),
        ("attempts", json!(0)),
        ("outcome", json!("not_sent")),
        ("outcome", json!("cancelled")),
        ("statusCode", json!(499)),
        ("inference", json!(false)),
        ("fileAction", json!("upload")),
        ("model", json!("files:content")),
    ] {
        let mut r = sample("skip", 100, Some(100));
        r[key] = value;
        assert!(cache_pair(&r).is_none());
        rows.push(r);
    }
    rows.push(sample("ok", 80, Some(20)));
    let report = Report::build(&rows, &Filters::default());
    assert_eq!((report.cancelled, report.unsent), (2, 2));
    assert_eq!((report.stats.requests, report.stats.successful), (7, 1));
    assert_eq!(report.stats.input, Some(80));
    assert_eq!(report.stats.cache_label(), "25%");
    assert_eq!(report.trend, [13]);
    let mut many: Vec<_> = (0..20)
        .map(|i| sample(&i.to_string(), 100, Some(0)))
        .collect();
    many.push(sample("older", 100, Some(100)));
    let view = Report::build(&many, &Filters::default());
    assert_eq!((view.stats.cache_reports, view.trend.len()), (21, 20));
    assert_eq!(view.stats.cache_label(), "4.76%");
    assert_eq!(view.trend.last(), Some(&0));
}

#[test]
fn anonymous_shared_tags_cannot_filter_a_real_conversation_or_trigger_a_cold_warning() {
    let mut list = vec![];
    for flag in ["continuity", "diagnostic", "continuity"] {
        let mut r = sample(&list.len().to_string(), 60_000, Some(0));
        r["nativeCache"] = json!({flag:"anonymous","sessionKey":"client"});
        list.push(r);
    }
    let mut known = sample("real", 100, Some(77));
    known["nativeCache"] = json!({"continuity":"first","sessionKey":"client"});
    known["upstreamTransport"] = json!("websocket");
    known["effectiveModel"] = json!("模型乙");
    list.push(known);
    let filters = Filters {
        conversation: "会话甲".into(),
        provider: "供应商甲".into(),
        model: "模型乙".into(),
        wire: "websocket".into(),
    };
    assert_eq!(Report::build(&list, &filters).stats.cache_label(), "77%");
    let name = Filters {
        conversation: "会话甲".into(),
        ..Default::default()
    };
    assert_eq!(Report::build(&list, &name).indices, [3]);
    let anonymous = Filters {
        conversation: UNASSIGNED.into(),
        ..Default::default()
    };
    let view = Report::build(&list, &anonymous);
    assert_eq!(view.indices, [0, 1, 2]);
    assert!(!view.cold);
    assert_eq!(Options::collect(&list).tags.len(), 3);
    let ledger = Ledger::index(&json!({"eligible":["0","1","2","real"],"items":[]}));
    let grouped = Reconciliation::build(&list, &[0, 1, 2, 3], &ledger);
    assert_eq!(grouped.conversations.len(), 2);
    assert!(grouped.conversations[0].tag.is_empty());
    assert_eq!(grouped.conversations[0].charges.count, 3);
}

#[test]
fn confirmed_cost_is_not_a_success_estimate_and_components_are_never_added_twice() {
    let mut logs: Vec<_> = ["a", "b", "c", "d", "e", "f", "g", "h"]
        .map(|id| sample(id, 100, Some(50)))
        .into();
    logs[4]["outcome"] = json!("cancelled");
    logs[5]["outcome"] = json!("not_sent");
    logs[6]["statusCode"] = json!(502);
    let bills = Ledger::index(
        &json!({"eligible":["a","b","c","d","e","f","g","h"],"partial":true,
        "ambiguous":["c"],"items":[
        {"logId":"a","actualCost":0.1,"cacheReadCost":0.02,"cacheWriteCost":0.01},
        {"logId":"b","actualCost":0.2,"cacheReadCost":0.2,"cacheWriteCost":0.1},
        {"logId":"c","actualCost":90},{"logId":"d","actualCost":2},{"logId":"d","actualCost":3},
        {"logId":"e","actualCost":0},{"logId":"f","actualCost":80},{"logId":"g","actualCost":0.000000005},
        {"logId":"h","actualCost":-0.000000001}]}),
    );
    let visible = Reconciliation::build(&logs, &[0, 1, 2, 3, 4, 5, 6, 7, 0], &bills);
    let all = visible.summary;
    assert_eq!((all.matched, all.pending(), all.ambiguous), (4, 3, 2));
    assert_eq!(amount(all.actual), "0.30000001");
    assert_eq!(
        (all.other, all.other_cost.to_string()),
        (2, "0.00000001".into())
    );
    assert_eq!(amount(all.read), "—");
    assert_eq!(amount(all.write), "—");
    let exact = Reconciliation::build(&logs, &[0], &bills).summary;
    assert_eq!(
        (
            amount(exact.actual),
            amount(exact.read),
            amount(exact.write)
        ),
        ("0.10".into(), "0.02".into(), "0.01".into())
    );
    assert_eq!(
        amount(Reconciliation::build(&logs, &[4], &bills).summary.actual),
        "0.00"
    );
    assert!(bills.entry(&logs[5]).is_none());
}

#[test]
fn unknown_is_visible_in_detail_and_billing_but_never_in_success_or_cache_denominators() {
    let mut missing = sample("no-status", 10000, Some(9999));
    missing["statusCode"] = Value::Null;
    missing["latencyMs"] = json!(99);
    let mut zero = sample("zero", 100, Some(0));
    zero["latencyMs"] = json!(0);
    zero["firstTokenMs"] = json!(0);
    let mut timeout = sample("timeout", 200, Some(100));
    timeout["statusCode"] = json!(504);
    timeout["latencyMs"] = json!(29000);
    let rows = [missing, zero, timeout];
    let all = Report::build(&rows, &Filters::default());
    assert_eq!(all.indices, [0, 1, 2]);
    assert_eq!(
        (all.unknown, all.stats.requests, all.stats.successful),
        (1, 2, 1)
    );
    assert_eq!((all.stats.paired_read, all.stats.paired_input), (0, 100));
    assert_eq!(all.median_first, Some(0.));
    assert_eq!(all.stats.average(), Some(14500.));
    assert_eq!(all.groups[0].stats.requests, 2);
    assert_eq!(all.stats.cache_label(), "0%");
    let only = Report::build(&rows[..1], &Filters::default());
    assert_eq!(
        (only.unknown, only.stats.requests, only.stats.successful),
        (1, 0, 0)
    );
    assert!(only.stats.cache_rate().is_none() && only.trend.is_empty() && only.groups.is_empty());
    let ledger = Ledger::index(
        &json!({"eligible":["no-status","timeout"],"items":[{"logId":"no-status","actualCost":0.45}]}),
    );
    let bill = Reconciliation::build(&rows, &all.indices, &ledger).summary;
    assert_eq!(amount(bill.actual), "0.45");
    assert_eq!((bill.other, bill.pending()), (1, 1));
    assert_eq!(
        amount(Reconciliation::build(&rows, &[2], &ledger).summary.actual),
        "—"
    );
}
