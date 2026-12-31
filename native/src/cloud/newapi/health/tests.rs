//! 仅用合成会员快照，不读取现有账号，不请求联调站点。
use super::*;

const NOW: i64 = 1_800_000_000;

fn quality(series: Value) -> Value {
    json!({"connection":"ready","as_of":NOW,"groups":[{
        "group":"default","enabled":true,"state":"ready","ratio":123,
        "series":series,"internal":"不应展示"
    }]})
}

fn performance(summary: Value) -> Value {
    json!({
        "window_start":NOW - DAY,"window_end":NOW,
        "groups":[{"group":"Default","summary":{"success_rate":100,"avg_latency_ms":44}},
                  {"group":"default","summary":summary}],
        "models":[{"model_name":"不应展示","success_rate":100}],
        "summary":{"success_rate":100,"avg_latency_ms":44},
        "group_series":{"default":[{"ts":NOW,"success_rate":100}]}
    })
}

fn sample(verdict: &str) -> Value {
    json!({"model":"m","source":"不应展示","kind":"answer","effort":"不应展示",
        "points":[{"ts":NOW,"verdict":verdict,"method":"不应展示","ms":71}]})
}

#[test]
fn group_traffic_is_not_model_availability_or_accuracy() {
    let q = quality(json!([sample("passed"),
        {"kind":"sub2api","model":"second","points":[{"ts":NOW-1,"verdict":"degraded"}]}]));
    let p = performance(json!({"success_rate":0.75,"avg_latency_ms":320,"avg_tps":9}));
    let list = project(&q, &p, None).unwrap();
    let row = &list[0];
    let id = group_id("default").unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(row["id"], id);
    assert_eq!(row["group_id"], id);
    assert_eq!(row["primary_model"], "m");
    assert_eq!(row["primary_status"], "operational");
    assert_eq!(row["primary_latency_ms"], 71);
    assert_eq!(row["newapi_health"]["success_rate_24h"], 0.75);
    assert_eq!(row["newapi_health"]["avg_latency_24h_ms"], 320);
    assert_eq!(row["extra_models"][0]["status"], "degraded");
    assert_eq!(row["timeline"][0]["latency_ms"], 71);
    assert_eq!(row["timeline"][0]["checked_at"], "2027-01-15T08:00:00Z");
    let detail = project(&q, &Value::Null, Some(id)).unwrap();
    assert_eq!(detail["models"][0]["latest_status"], "operational");
    assert_eq!(detail["models"][1]["model"], "second");
    assert!(detail["models"][1]["latest_latency_ms"].is_null());
    for result in [list, detail] {
        let text = result.to_string();
        for field in [
            "不应展示",
            "availability_",
            "ping_latency",
            "accuracy",
            r#""ratio""#,
            "avg_tps",
        ] {
            assert!(!text.contains(field));
        }
    }
}

#[test]
fn unavailable_disabled_and_incomplete_groups_do_not_show_failures() {
    for (key, value) in [
        ("enabled", json!(false)),
        ("state", json!("disabled")),
        ("state", json!("unmatched")),
        ("state", json!("unconfigured")),
        ("state", json!("pool_disabled")),
        ("state", json!("partial")),
        ("state", json!("unavailable")),
        ("limited", json!(true)),
        ("series", json!([])),
        ("series", Value::Null),
    ] {
        let mut q = quality(json!([sample("error")]));
        q["groups"][0][key] = value;
        let list = project(&q, &performance(Value::Null), None).unwrap();
        assert_eq!(list[0]["primary_status"], "unknown");
        assert!(list[0]["primary_latency_ms"].is_null());
        assert_eq!(list[0]["timeline"], json!([]));
        assert!(list[0]["newapi_health"]["success_rate_24h"].is_null());
        assert!(list[0]["newapi_health"]["avg_latency_24h_ms"].is_null());
    }
}

#[test]
fn uncertain_latest_never_falls_back_to_an_earlier_result() {
    let mut ambiguous = sample("error");
    ambiguous["latest_uncertain"] = json!(true);
    let mut passive = sample("changed");
    passive["kind"] = json!("passive");
    for series in [
        json!([ambiguous]),
        json!([passive]),
        json!([sample("error"), sample("passed")]),
        json!([sample("unknown")]),
        json!([{"model":"m","kind":"probe",
            "points":[{"ts":NOW-2,"verdict":"error","ms":3},{"ts":NOW,"verdict":"unknown"}]}]),
    ] {
        let q = quality(series);
        let list = project(&q, &performance(json!({"success_rate":0})), None).unwrap();
        assert_eq!(list[0]["primary_status"], "unknown");
        assert!(list[0]["primary_latency_ms"].is_null());
        assert_eq!(list[0]["newapi_health"]["success_rate_24h"], 0.0);
        let id = group_id("default").unwrap();
        let detail = project(&q, &Value::Null, Some(id)).unwrap();
        for m in detail["models"].as_array().unwrap() {
            assert_eq!(m["latest_status"], "unknown");
            assert!(m["latest_latency_ms"].is_null());
        }
    }
}

#[test]
fn bounded_chronological_checks_ignore_invalid_metrics_and_non_member_data() {
    let points: Vec<_> = (0..70)
        .map(|n| {
            json!({
                "ts":NOW-n,"verdict":if n == 0 {"error"} else {"passed"},"ms":n-1
            })
        })
        .collect();
    let q = quality(json!([
        {"model":"m","kind":"probe","points":points},
        {"model":"old","kind":"answer","points":[{"ts":NOW-DAY-1,"verdict":"passed"}]},
        {"model":"https://example.invalid","kind":"probe","points":[{"ts":NOW,"verdict":"passed"}]}
    ]));
    let p = performance(json!({"success_rate":101,"avg_latency_ms":-3}));
    let list = project(&q, &p, None).unwrap();
    let r = &list[0];
    assert_eq!(r["timeline"].as_array().unwrap().len(), 60);
    assert_eq!(r["timeline"][0]["latency_ms"], 58);
    assert_eq!(r["timeline"][59]["status"], "error");
    assert!(r["primary_latency_ms"].is_null());
    assert!(r["newapi_health"]["success_rate_24h"].is_null());
    assert!(r["newapi_health"]["avg_latency_24h_ms"].is_null());
    assert_eq!(r["extra_models"], json!([]));
}

#[test]
fn ambiguous_traffic_and_tied_models_do_not_invent_a_primary_or_a_rate() {
    let mut other = sample("error");
    other["model"] = json!("another");
    let q = quality(json!([sample("passed"), other]));
    let mut p = performance(json!({"success_rate":100,"avg_latency_ms":500}));
    p["groups"][0]["group"] = json!("default");
    let list = project(&q, &p, None).unwrap();
    assert!(list[0]["primary_model"].is_null());
    assert_eq!(list[0]["primary_status"], "unknown");
    assert_eq!(list[0]["extra_models"].as_array().unwrap().len(), 2);
    assert!(list[0]["newapi_health"]["success_rate_24h"].is_null());
    assert!(list[0]["newapi_health"]["avg_latency_24h_ms"].is_null());
    let mut wrong_window = performance(json!({"success_rate":100}));
    wrong_window["window_start"] = json!(NOW - 7 * DAY);
    assert!(summaries(&wrong_window).is_empty());
}

#[test]
fn only_visible_unique_groups_can_be_selected() {
    let mut q = quality(json!([]));
    let id = group_id("default").unwrap();
    let other = group_id("Default").unwrap();
    assert_eq!(
        project(&q, &Value::Null, Some(other)).unwrap_err().status,
        404
    );
    let duplicate = q["groups"][0].clone();
    q["groups"].as_array_mut().unwrap().push(duplicate);
    assert_eq!(project(&q, &Value::Null, Some(id)).unwrap_err().status, 409);
    q["groups"] = json!([]);
    assert_eq!(
        project(&q, &performance(json!({"success_rate":100})), None).unwrap(),
        json!([])
    );
    assert!(project(&Value::Null, &Value::Null, None).is_err());
    assert!(
        permission(Error::new(403, "DENIED", "不应展示"))
            .message
            .contains("权限")
    );
    assert_eq!(permission(malformed()).status, 502);
}

#[tokio::test]
async fn authenticated_reads_only_use_the_two_member_endpoints() {
    use axum::{
        Json, Router,
        body::Bytes,
        http::{HeaderMap, Method, Uri},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let dir = tempfile::Builder::new()
        .prefix("phuket-ba81-health-")
        .tempdir()
        .unwrap();
    let mut core = crate::Core::isolated(dir.path()).unwrap();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    core.base_url = format!("http://{}", socket.local_addr().unwrap());
    core.client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let app = Router::new().fallback(
        move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let index = calls.fetch_add(1, Ordering::SeqCst);
            async move {
                assert_eq!(method, Method::GET);
                assert!(body.is_empty() && uri.query().is_none());
                assert!(
                    headers
                        .get("authorization")
                        .is_some_and(|h| h.as_bytes().starts_with(b"Bearer "))
                );
                let data = match (index, uri.path()) {
                    (0 | 2, "/api/phuket/health/quality") => quality(json!([sample("passed")])),
                    (1, "/api/phuket/health/performance") => performance(Value::Null),
                    _ => panic!("发现未约定的监控请求"),
                };
                Json(json!({"success":true,"data":data}))
            }
        },
    );
    let mut server = tokio::task::JoinSet::new();
    server.spawn(async move { axum::serve(socket, app).await.unwrap() });
    let anonymous = Session::open(&core).unwrap();
    assert_eq!(monitors(&anonymous).await.unwrap_err().status, 401);
    let seed = |id| {
        let data = crate::cloud::newapi::test_session(&core, id, 500_000.);
        core.db.set("phuketSession", &data).unwrap();
    };
    seed(9);
    let session = Session::required(&core).unwrap();
    assert_eq!(monitors(&session).await.unwrap_err().status, 403);
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let grant = crate::cloud::newapi::test_session_kind(&core, 9, 500_000., true);
    core.db.set("phuketSession", &grant).unwrap();
    let session = Session::required(&core).unwrap();
    assert!(detail(&session, 3).await.is_err());
    let list = monitors(&session).await.unwrap();
    let id = list[0]["id"].as_i64().unwrap();
    assert_eq!(
        detail(&session, id).await.unwrap()["models"][0]["model"],
        "m"
    );
    seed(10);
    assert!(monitors(&session).await.is_err());
    assert_eq!(count.load(Ordering::SeqCst), 3);
    server.shutdown().await;
}
