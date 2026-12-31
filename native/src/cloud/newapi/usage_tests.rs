//! BA81 合成会话及内存回包；不启用服务或读取本机账号。
use super::*;

const TODAY: i64 = 1_798_646_400; // 2026-12-31 00:00:00 +08:00

fn scope() -> Scope {
    Scope {
        owner: 9,
        unit: 500_000.,
        rates_allowed: true,
        window: Window {
            start: TODAY - DAY,
            end: TODAY + DAY - 1,
        },
    }
}

#[tokio::test]
async fn session_pins_real_owner_and_site_unit_without_requesting_logs() {
    let dir = tempfile::Builder::new()
        .prefix("phuket-ba81-usage-")
        .tempdir()
        .unwrap();
    let core = crate::Core::isolated(dir.path()).unwrap();
    let window = scope().window;
    let signed_out = Session::open(&core).unwrap();
    assert!(Scope::open(&signed_out, window).is_err());
    let seed = |id| {
        let synthetic = crate::cloud::newapi::test_session(&core, id, 250_000.);
        core.db.set("phuketSession", &synthetic).unwrap();
    };
    seed(9);
    let first = Session::required(&core).unwrap();
    let current = Scope::open(&first, window).unwrap();
    assert_eq!(current.owner, 9);
    assert_eq!(current.unit, 250_000.);
    seed(12);
    let next = Session::required(&core).unwrap();
    assert_eq!(Scope::open(&next, window).unwrap().owner, 12);
    assert!(current.confirm(&first).is_err());
}

#[test]
fn shanghai_day_includes_both_edges_and_preserves_billing_pages() {
    let params = json!({
        "start_date":"2026-12-30","end_date":"2026-12-31","page":"2","page_size":100
    });
    let (window, p, size) = billing_query(&params, TODAY).unwrap();
    assert!(window.whole_hours());
    assert_eq!(
        window.log_query(p, size),
        json!({"start_timestamp":1798560000,"end_timestamp":1798732799,"p":2,"page_size":100,"type":2})
    );
    let (week, first, default_size) = billing_query(&json!({}), TODAY + 42).unwrap();
    assert_eq!(week.start, TODAY - 6 * DAY);
    assert_eq!(week.end, TODAY + DAY - 1);
    assert_eq!((first, default_size), (1, 20));
    for days in [1, 7, 30] {
        let date = json!(match days {
            1 => "2026-12-31",
            7 => "2026-12-25",
            _ => "2026-12-02",
        });
        let q = Window::new(Some(&date), Some(&json!("2026-12-31")), TODAY).unwrap();
        assert_eq!(q.end - q.start + 1, days * DAY);
    }
}

#[test]
fn second_precision_honours_offsets_and_rejects_implicit_filters() {
    let (range, _, _) = billing_query(
        &json!({"start_date":"2026-12-30T16:00:00.001Z","end_date":"2026-12-31T00:00:02.998+08:00"}),
        TODAY,
    )
    .unwrap();
    assert_eq!((range.start, range.end), (TODAY + 1, TODAY + 2));
    assert!(!range.whole_hours());
    for params in [
        json!({"start_date":"2026-02-29"}),
        json!({"end_date":"2026-12-31T16:00:00"}),
        json!({"start_date":"2026-12-31","end_date":"2026-12-30"}),
        json!({"start_date":"1970-01-01T00:00:00Z"}),
        json!({"page":0}),
        json!({"page_size":101}),
        json!({"api_key_id":8}),
        json!({"user_id":9}),
        json!({"type":1}),
    ] {
        assert!(billing_query(&params, TODAY).is_err());
    }
}

#[test]
fn net_quota_is_summed_before_conversion_and_is_not_lifetime_usage() {
    let usage = json!([
        {"user_id":9,"created_at":TODAY+3600,"model_name":"a","count":0,"token_used":0,
            "cache_read_tokens":0,"cache_creation_tokens":0,"quota":-250000},
        {"user_id":9,"created_at":TODAY-3600,"model_name":"b","count":1,"token_used":11,
            "cache_read_tokens":0,"cache_creation_tokens":2,"quota":0},
        {"user_id":9,"created_at":TODAY,"model_name":"a","count":1,"token_used":100,
            "cache_read_tokens":25,"cache_creation_tokens":7,"quota":750000},
        {"user_id":9,"created_at":TODAY,"model_name":"b","count":2,"token_used":4,
            "cache_read_tokens":1,"cache_creation_tokens":0,"quota":125000}
    ]);
    let result = dashboard_view(
        &scope(),
        TODAY,
        Ok(usage),
        Err(malformed()),
        Ok(json!({"id":9,"username":"测试用户","request_count":28,"used_quota":1125000,"quota":17})),
        Ok(json!({"rpm":7,"tpm":45,"quota":875000})),
    )
    .unwrap();
    let d = &result["dashboard"];
    assert_eq!(
        d["stats"],
        json!({"today_actual_cost":1.25,"today_requests":3,"today_tokens":104,
            "today_cache_read_tokens":26,"today_cache_creation_tokens":7,
            "total_requests":28,"total_actual_cost":2.25,"rpm":7,"tpm":45})
    );
    assert_eq!(d["trend"][0]["date"], "2026-12-30");
    assert_eq!(d["trend"][0]["actual_cost"], 0);
    assert_eq!(d["trend"][1]["date"], "2026-12-31");
    assert_eq!(d["trend"][1]["actual_cost"], 1.25);
    assert_eq!(
        d["models"][0],
        json!({"model":"a","requests":1,"total_tokens":100,
            "cache_read_tokens":25,"cache_creation_tokens":7,"actual_cost":1})
    );
    assert_eq!(d["models"][1]["total_tokens"], 15);
    assert!(d["models"][1]["input_tokens"].is_null());
    assert!(d["stats"]["total_tokens"].is_null());
    assert!(d["keyUsageFallback"].is_null());
    assert_eq!(d["recentLogs"], json!([]));
}

#[test]
fn missing_counters_refunds_and_old_dates_are_not_free_or_today() {
    let mut stats = json!({});
    let rows = json!([
        {"user_id":9,"created_at":TODAY-DAY,"model_name":"a","count":1,"token_used":20,"quota":1},
        {"user_id":9,"created_at":TODAY-3600,"model_name":"a","count":2,"token_used":"3","quota":null},
        {"user_id":9,"created_at":TODAY-7200,"model_name":"b","count":0,"quota":-50}
    ]);
    let (trend, models) = scope().charts(&rows, TODAY, &mut stats).unwrap();
    assert_eq!(trend.len(), 1);
    assert_eq!(trend[0]["requests"], 3);
    assert!(trend[0]["actual_cost"].is_null());
    assert!(trend[0]["total_tokens"].is_null());
    assert!(trend[0]["cache_read_tokens"].is_null());
    assert!(models[1]["actual_cost"].is_null());
    assert_eq!(stats, json!({}));
    let mut totals = Totals::EMPTY;
    totals.add(&json!({"count":MAX_ID,"quota":1,"token_used":false}));
    totals.add(&json!({"count":1,"quota":0,"token_used":0}));
    let view = totals.view(250_000.);
    assert!(view["requests"].is_null());
    assert!(view["total_tokens"].is_null());
    assert_eq!(view["actual_cost"], 0.000004);
}

fn log() -> Value {
    json!({
        "id":101,"user_id":9,"type":2,"token_id":7,"model_name":"m","quota":125000,
        "created_at":TODAY+1,"prompt_tokens":201,"completion_tokens":7,"use_time":3,
        "group":"7","group_id":7,"api_key_id":7,"request_id":"不能回显",
        "content":"不能回显","token_name":"不能回显","ip":"不能回显",
        "other":json!({"cache_tokens":120,"正文":"不能回显"}).to_string()
    })
}

#[test]
fn logs_namespace_keys_but_do_not_make_display_ids_into_receipts() {
    let page = json!({"page":2,"page_size":100,"items":[log()],"total":101});
    let out = scope().log_page(&page, 2, 100).unwrap();
    assert_eq!(
        out,
        json!({"page":2,"page_size":100,"total":101,"items":[{
            "api_key_id":keys::key_id(7).unwrap(),"model":"m","created_at":"2026-12-30T16:00:01Z",
            "actual_cost":0.25,"input_tokens":201,"output_tokens":7,"duration_ms":3000
        }]})
    );
    let row = &out["items"][0];
    assert_ne!(row["api_key_id"], 7);
    for key in ["id", "group_id", "group", "api_key", "cache_read_tokens"] {
        assert!(row.get(key).is_none());
    }
    for raw in [
        json!(0),
        json!(keys::key_id(7).unwrap()),
        json!("7"),
        Value::Null,
    ] {
        let mut invalid = page.clone();
        invalid["items"][0]["token_id"] = raw;
        assert!(scope().log_page(&invalid, 2, 100).unwrap()["items"][0]["api_key_id"].is_null());
    }
}

#[test]
fn adjustments_preserve_page_count_without_fabricating_calls() {
    let mut pending = log();
    pending["other"] = json!(json!({"settlement":{"pending_reconciliation":true}}).to_string());
    let mut subscription = log();
    subscription["other"] =
        json!(json!({"billing_source":"subscription","subscription_consumed":250000}).to_string());
    subscription["prompt_tokens"] = json!(0);
    subscription["completion_tokens"] = json!(0);
    subscription["use_time"] = json!(0);
    let mut extra = log();
    extra["other"] = json!(json!({"is_task_adjustment":true}).to_string());
    let page = json!({"page":1,"page_size":20,"items":[pending,subscription,extra],"total":3});
    let logs = scope().log_page(&page, 1, 20).unwrap();
    assert_eq!(logs["items"].as_array().unwrap().len(), 3);
    let result = dashboard_view(
        &scope(),
        TODAY,
        Ok(json!([])),
        Ok(logs),
        Err(malformed()),
        Ok(json!({"quota":0,"rpm":1})),
    )
    .unwrap();
    let d = &result["dashboard"];
    assert!(d["stats"].is_null());
    let recent = d["recentLogs"].as_array().unwrap();
    assert_eq!(recent.len(), 2);
    assert!(recent[0]["actual_cost"].is_null());
    assert_eq!(recent[1]["actual_cost"], 0.5);
    assert!(recent[1]["input_tokens"].is_null());
    assert!(recent[1]["output_tokens"].is_null());
    assert!(recent[1]["duration_ms"].is_null());
}

#[test]
fn reject_wrong_owner_page_kind_and_timestamp_units() {
    let scope = scope();
    for (field, value) in [
        ("user_id", json!(11)),
        ("user_id", Value::Null),
        ("type", json!(6)),
        ("created_at", json!(TODAY * 1000)),
        ("created_at", json!(TODAY + DAY)),
    ] {
        let mut row = log();
        row[field] = value;
        let p = json!({"page":1,"page_size":20,"items":[row],"total":1});
        assert!(scope.log_page(&p, 1, 20).is_err());
    }
    let p = json!({"page":1,"page_size":20,"items":[log()],"total":1});
    assert!(scope.log_page(&p, 2, 20).is_err());
    assert!(scope.log_page(&p, 1, 100).is_err());
    let foreign = json!([{"user_id":8,"created_at":TODAY,"quota":1}]);
    assert!(scope.charts(&foreign, TODAY, &mut json!({})).is_err());
    assert!(
        dashboard_view(
            &scope,
            TODAY,
            Ok(json!([])),
            Err(malformed()),
            Ok(json!({"id":8,"used_quota":1})),
            Err(malformed())
        )
        .is_err()
    );
    assert!(!literal_name(&json!({"username":"%"})));
    assert!(!literal_name(&json!({})));
}
