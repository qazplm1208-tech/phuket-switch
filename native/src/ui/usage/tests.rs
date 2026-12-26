use super::*;
use serde_json::json;

fn row(id: &str, tag: &str, client: &str) -> Value {
    json!({"id":id,"conversationTag":tag,"model":"fallback","effectiveModel":"actual",
        "appType":client,"providerId":"alpha","providerName":"模拟供应商","upstreamTransport":"http",
        "statusCode":200,"outcome":"completed","latencyMs":80,"firstTokenMs":20,
        "inputTokens":100,"cachedTokens":30,"outputTokens":10,"cacheHitRatePct":30})
}

fn history(items: Vec<Value>) -> Arc<Value> {
    Arc::new(json!({"items":items}))
}

#[test]
fn tiny_charges_keep_eight_places_and_null_is_not_free() {
    assert_eq!(money(&json!(0.00000012)), "0.00000012");
    assert_eq!(money(&json!(0.10000000)), "0.10");
    assert_eq!(money(&json!("1.123456789")), "1.12345679");
    assert_eq!(money(&json!(0)), "0.00");
    assert_eq!(money(&Value::Null), "—");
    assert_eq!(money(&json!("NaN")), "—");
}

#[test]
fn default_seven_day_window_and_per_field_cost_fallback() {
    assert_eq!(Period::default().days(), 7);
    assert_eq!(Period::Month.days(), 30);
    assert_eq!(Period::Day.days(), 1);
    let mut data = json!({"stats":null,"keyUsageFallback":[
        {"today_actual_cost":0.00000012,"total_actual_cost":1.55},
        {"today_actual_cost":null,"total_actual_cost":2.05},
        {"today_actual_cost":0.00000009},"invalid",{}]});
    let costs = AccountCosts::from_dashboard(&data);
    assert!(costs.fallback);
    assert_eq!(amount(costs.today), "0.00000021");
    assert_eq!(amount(costs.total), "3.60");
    data["stats"] = json!({"today_actual_cost":0});
    let costs = AccountCosts::from_dashboard(&data);
    assert_eq!(amount(costs.today), "0.00");
    assert_eq!(amount(costs.total), "3.60");
    assert!(data["stats"]["total_requests"].is_null());
    assert!(data["stats"]["today_tokens"].is_null());
    let empty =
        AccountCosts::from_dashboard(&json!({"keyUsageFallback":[{},{"today_actual_cost":null}]}));
    assert_eq!(amount(empty.today), "—");
    assert_eq!(amount(empty.total), "—");
    assert!(!empty.fallback);
}

#[test]
fn recent_calls_use_active_key_names_only_and_reset_with_the_snapshot() {
    let keys = Arc::new(json!({"items":[
        {"id":1,"name":"工作台","status":"active","key":"not-a-label"},
        {"id":2,"name":"停用","status":"inactive"},
        {"id":"3","name":"  ","status":"active"}
    ]}));
    let usage = Arc::new(
        json!({"dashboard":{"models":[{"actual_cost":1},{"actual_cost":3},{"actual_cost":0}]}}),
    );
    let mut view = OnlineCache::default();
    view.update(&usage, &keys);
    assert_eq!(view.model_order, [1, 0, 2]);
    assert_eq!(view.key_label(&json!("1")), "工作台");
    assert_eq!(view.key_label(&json!(2)), "#2");
    assert_eq!(view.key_label(&json!(3)), "#3");
    assert_eq!(view.key_label(&json!(100)), "#100");
    assert_eq!(view.key_label(&Value::Null), "—");
    view.update(&usage, &Arc::new(Value::Null));
    assert_eq!(view.key_label(&json!(1)), "#1");
}

#[test]
fn ledger_uses_unique_log_ids_not_response_order_and_preserves_components() {
    let logs = history(vec![
        row("a", "one", "codex"),
        row("b", "one", "codex"),
        row("c", "two", "codex"),
        row("d", "", "codex"),
        row("other", "ignored", "codex"),
    ]);
    let bills = Arc::new(json!({
        "eligible":["d","b","a","c"],"ambiguous":["c"],"partial":true,
        "items":[{"logId":"b","actualCost":0.00000012,"cacheReadCost":0.00000002,"cacheWriteCost":0,"billedTier":"priority"},
            {"logId":"a","actualCost":0.3,"cacheReadCost":0.1,"cacheWriteCost":0.2,"billedTier":"standard"},
            {"logId":"c","actualCost":99,"billedTier":"flex"}]
    }));
    let mut cache = LocalCache::default();
    cache.observe(&logs, Some(&bills));
    cache.summarize(&logs, &Filters::default());
    let summary = &cache.charges.summary;
    assert_eq!(
        (
            summary.matched,
            summary.count,
            summary.pending(),
            summary.ambiguous
        ),
        (2, 4, 2, 1)
    );
    assert_eq!(amount(summary.actual), "0.30000012");
    assert_eq!(amount(summary.read), "0.10000002");
    assert_eq!(amount(summary.write), "0.20");
    assert_eq!(cache.charges.conversations.len(), 3);
    let one = &cache.charges.conversations[0];
    assert_eq!(one.tag, "one");
    assert_eq!(one.latest, 0);
    assert_eq!(one.charges.tier_names(), "标准 / Fast");
    assert_eq!(one.charges.matched, 2);
    assert_eq!(amount(cache.charges.conversations[1].charges.actual), "—");
    assert_eq!(cache.charges.conversations[2].tag, "");
    let rows = rows(&logs["items"]);
    let Some(Entry::Matched(b)) = cache.ledger.entry(&rows[1]) else {
        panic!("应该唯一匹配第二条日志")
    };
    assert_eq!(b.tier, "Fast");
    assert_eq!(amount(Some(b.actual)), "0.00000012");
    assert!(matches!(
        cache.ledger.entry(&rows[2]),
        Some(Entry::Ambiguous)
    ));
    assert!(matches!(cache.ledger.entry(&rows[3]), Some(Entry::Pending)));
    assert!(cache.ledger.entry(&rows[4]).is_none());
    let filtered = Filters {
        conversation: "two".into(),
        ..Default::default()
    };
    cache.summarize(&logs, &filtered);
    assert_eq!(cache.charges.summary.matched, 0);
    assert_eq!(cache.charges.summary.ambiguous, 1);
    assert_eq!(cache.charges.conversations.len(), 1);
    assert_eq!(amount(cache.charges.summary.actual), "—");
    cache.observe(&logs, None);
    cache.summarize(&logs, &filtered);
    assert!(cache.ledger.0.is_empty() && cache.charges.conversations.is_empty());
}

#[test]
fn duplicate_charges_and_partial_cache_fees_are_not_invented() {
    let records = vec![
        row("a", "one", "codex"),
        row("b", "two", "codex"),
        row("c", "one", "codex"),
    ];
    let ledger = Ledger::index(&json!({"eligible":["a","b","c"],"items":[
        {"logId":"a","actualCost":1,"cacheReadCost":0,"cacheWriteCost":0},
        {"logId":"b","actualCost":0.1,"cacheReadCost":0.01},
        {"logId":"c","actualCost":1},{"logId":"c","actualCost":1}
    ]}));
    let result = Reconciliation::build(&records, &[0, 1, 2], &ledger);
    assert_eq!(result.summary.matched, 2);
    assert_eq!(result.summary.ambiguous, 1);
    assert_eq!(amount(result.summary.actual), "1.10");
    assert_eq!(amount(result.summary.read), "—");
    assert_eq!(amount(result.summary.write), "—");
    assert_eq!(amount(result.conversations[0].charges.read), "0.00");
    assert_eq!(result.conversations[0].charges.tier_names(), "未知");
}

#[test]
fn models_are_grouped_by_client_and_effective_or_legacy_name() {
    let a = row("a", "first", "codex");
    let mut b = row("b", "first", "claude");
    b["effectiveModel"] = Value::Null;
    b["model"] = json!("actual");
    let mut c = row("c", "other", "claude");
    c["effectiveModel"] = json!(" ");
    c["model"] = json!("legacy");
    c["upstreamTransport"] = json!("websocket");
    let mut cancelled = row("d", "first", "codex");
    cancelled["statusCode"] = json!(499);
    let mut unsent = row("e", "first", "codex");
    unsent["attempts"] = json!(0);
    let mut metadata = row("f", "not-model", "other");
    metadata["inference"] = json!(false);
    let logs = history(vec![a, b, c, cancelled, unsent, metadata]);
    let mut cache = LocalCache::default();
    cache.observe(&logs, None);
    cache.summarize(&logs, &Filters::default());
    let r = &cache.report;
    assert_eq!(r.indices, [0, 1, 2, 3, 4]);
    assert_eq!(r.stats.requests, 3);
    assert_eq!(r.stats.total, Some(330));
    assert_eq!(r.groups.len(), 3);
    assert_eq!(r.groups[0].model, "actual");
    assert_eq!(r.groups[0].client, "codex");
    assert_eq!(r.groups[1].model, "actual");
    assert_eq!(r.groups[1].client, "claude");
    assert_eq!(r.groups[2].model, "legacy");
    assert_eq!(
        r.clients,
        [("claude".to_owned(), 2), ("codex".to_owned(), 1)]
    );
    assert_eq!(cache.options.models.len(), 3);
    let f = Filters {
        conversation: "other".into(),
        provider: "alpha".into(),
        model: "legacy".into(),
        wire: "websocket".into(),
    };
    cache.summarize(&logs, &f);
    assert_eq!(cache.report.indices, [2]);
}

#[test]
fn weighted_cache_and_latency_only_use_supported_readings() {
    let mut a = row("a", "one", "codex");
    let mut b = row("b", "one", "codex");
    let mut missing = row("c", "one", "codex");
    let mut invalid = row("d", "one", "codex");
    let mut failed = row("e", "one", "codex");
    a["cachedTokens"] = json!(0);
    b["inputTokens"] = json!(900);
    b["cachedTokens"] = json!(500);
    b["firstTokenMs"] = json!(40);
    missing["cachedTokens"] = Value::Null;
    missing["firstTokenMs"] = Value::Null;
    invalid["cachedTokens"] = json!(101);
    invalid["firstTokenMs"] = Value::Null;
    failed["error"] = json!("出错");
    failed["latencyMs"] = json!(160);
    failed["firstTokenMs"] = json!(900);
    let report = Report::build(&[a, b, missing, invalid, failed], &Filters::default());
    assert_eq!(report.stats.cache_reports, 2);
    assert_eq!(report.stats.cache_rate(), Some(50.));
    assert_eq!(report.stats.average(), Some(96.));
    assert_eq!(report.median_first, Some(30.));
    assert_eq!(report.median_latency, Some(80.));
    assert_eq!(report.average_first, Some(30.));
    let none = Report::build(
        &[json!({"statusCode":204,"model":"old"})],
        &Filters::default(),
    );
    assert!(
        none.stats.output.is_none()
            && none.stats.cache_rate().is_none()
            && none.stats.total.is_none()
    );
}

#[test]
fn repeated_redraws_never_rebuild_derived_data_or_hold_log_snapshots() {
    let logs = history(
        (0..1000)
            .map(|i| row(&i.to_string(), &format!("t{}", i % 220), "codex"))
            .collect(),
    );
    let bills = Arc::new(json!({"eligible":["1","2"],"items":[]}));
    let mut cache = LocalCache::default();
    let mut filter = Filters::default();
    for _ in 0..250 {
        cache.observe(&logs, Some(&bills));
        cache.summarize(&logs, &filter);
    }
    assert_eq!(cache.builds, [1, 1, 1, 1]);
    assert_eq!(Arc::strong_count(&logs), 1);
    assert_eq!(Arc::strong_count(&bills), 1);
    filter.conversation = "t1".into();
    cache.observe(&logs, Some(&bills));
    cache.summarize(&logs, &filter);
    assert_eq!(cache.builds, [1, 1, 2, 2]);
    let replacement = Arc::new(json!({"eligible":["1"],"items":[{"logId":"1","actualCost":0}]}));
    cache.observe(&logs, Some(&replacement));
    cache.summarize(&logs, &filter);
    assert_eq!(cache.builds, [1, 2, 2, 3]);
    assert_eq!(amount(cache.charges.summary.actual), "0.00");
    let fresh = history(vec![row("one", "t1", "gemini")]);
    cache.observe(&fresh, Some(&replacement));
    cache.summarize(&fresh, &filter);
    assert_eq!(cache.builds, [2, 2, 3, 4]);
    assert_eq!(cache.report.indices, [0]);
    assert_eq!(cache.charges.summary.count, 0);
}

#[test]
fn more_than_twelve_conversations_can_all_be_reached() {
    let logs = history(
        (0..43)
            .map(|i| row(&i.to_string(), &format!("t{i}"), "codex"))
            .collect(),
    );
    let ids: Vec<_> = (0..43).map(|i| i.to_string()).collect();
    let bills = Arc::new(json!({"eligible":ids,"items":[]}));
    let mut cache = LocalCache::default();
    cache.observe(&logs, Some(&bills));
    cache.summarize(&logs, &Filters::default());
    let n = cache.charges.conversations.len();
    assert_eq!(n, 43);
    let shown = (0..n.div_ceil(6))
        .flat_map(|mut p| page_range(&mut p, n, 6))
        .collect::<Vec<_>>();
    assert_eq!(shown, (0..n).collect::<Vec<_>>());
    let mut page = 90;
    assert_eq!(page_range(&mut page, 0, 6), 0..0);
    assert_eq!(page, 0);
}

#[test]
fn explicit_cancellation_is_silent_but_timeouts_and_real_errors_survive() {
    assert!(login_cancelled(499, "CODEX_ACCOUNT_CANCELLED"));
    assert!(!login_cancelled(400, "INVALID_REQUEST"));
    assert!(!login_cancelled(504, "CODEX_TIMEOUT"));
    assert!(!login_cancelled(502, "UPSTREAM_ERROR"));
    assert!(!login_cancelled(499, "OTHER_FAILURE"));
    assert!(!login_cancelled(400, "CODEX_ACCOUNT_CANCELLED"));
}
