//! 固定时刻、合成库和内存网络守卫。只运行体检，不启动代理或调用模型。
use super::*;
use axum::{body::Body, http::Request};
use chrono::{DateTime, Utc};
use std::cell::Cell;
use tower::ServiceExt;

const PATH: &str = "/api/desktop/assistant/diagnose";
const OLD: &str = "/api/assistant/rescue";

thread_local! {
    static CHECKS:Cell<usize>=const{Cell::new(0)};
    static INSERT:Cell<bool>=const{Cell::new(false)};
}

fn guard(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    assert!(method == "POST" && path == "/api/network/startup-check" && params == json!({}));
    CHECKS.set(CHECKS.get() + 1);
    if INSERT.replace(false) {
        core.db.add_log(
            &json!({"id":"插入","statusCode":503,"outcome":"failed","latencyMs":55555}),
            None,
        )?;
    }
    Ok(json!({"recommendation":{"kind":"ready","title":"合成状态","summary":"仅内存检查"}}))
}

fn isolated() -> (tempfile::TempDir, Core) {
    let dir = tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
    let c = Core::isolated(dir.path()).unwrap();
    CHECKS.set(0);
    INSERT.set(false);
    *c.assistant.0.mock.write() = Some(guard);
    (dir, c)
}

fn item(index: usize, at: DateTime<Utc>) -> Value {
    json!({"id":format!("同批-{index}"),"appType":"codex","protocol":"openai-responses","inference":true,
        "createdAt":at.to_rfc3339(),"providerId":format!("合成供应商{index}"),"phuketGroupId":867500+index,
        "providerName":"合成同名","model":"model-private","conversationTag":"合成会话","firstTokenMs":0,
        "statusCode":200,"outcome":"completed","latencyMs":1000+index,"attempts":1})
}

fn lines(receipt: &Value) -> Vec<&str> {
    s(receipt, "report")
        .lines()
        .filter(|l| l.starts_with("| ") && !l.starts_with("| 时间") && !l.starts_with("| ---"))
        .collect()
}

fn verify(v: &Value, scope: &str, title: &str, expected: &[usize]) {
    assert_eq!(v.as_object().unwrap().len(), 5);
    assert_eq!(v["scope"], scope);
    assert!(v["version"] == 1 && v["matched"] == expected.len() && v["included"] == expected.len());
    let text = s(v, "report");
    assert!(
        text.starts_with(&format!("# Phuket Switch 故障报告 · {title}\n"))
            && text.contains(" UTC，版本 ")
    );
    assert!(crate::redact(text) == text);
    let rows = lines(v);
    assert_eq!(rows.len(), expected.len());
    for (r, n) in rows.iter().zip(expected) {
        assert_eq!(r.split('|').count(), 11);
        assert!(r.ends_with(&format!("| {} / 0 |", 1000 + n)));
    }
}

#[tokio::test]
async fn inspection_is_a_single_pre_network_snapshot_not_the_global_report() {
    for total in [25usize, 39] {
        let (_dir, c) = isolated();
        let at = Utc::now() - chrono::Duration::minutes(2);
        for i in (0..total).rev() {
            let mut r = item(i, at);
            match i {
                2 | 9 | 38 => {
                    r["statusCode"] = json!(if i == 2 {
                        429
                    } else if i == 9 {
                        504
                    } else {
                        502
                    });
                    r["outcome"] = json!("failed");
                    r["error"] = json!("合成秘密 | 上游说明 https://ignored.invalid/path");
                }
                20 => r["streamInterrupted"] = true.into(),
                _ => (),
            }
            if i == 9 {
                r["createdAt"] = json!((at + chrono::Duration::seconds(2)).to_rfc3339());
            }
            c.db.add_log(&r, Some(42)).unwrap();
        }
        let legacy = c
            .call("POST", OLD, json!({"action":"diagnose_all"}))
            .await
            .unwrap();
        assert!(legacy.get("inspection").is_none());
        assert_eq!(CHECKS.get(), 1);
        INSERT.set(true);
        let answer = c.call("POST", PATH, json!({})).await.unwrap();
        assert_eq!(CHECKS.get(), 2);
        assert!(answer["action"] == "diagnose_all" && answer["changed"] == false);
        assert!(answer["findings"] == legacy["findings"] && answer["summary"] == legacy["summary"]);
        assert_eq!(list(&answer["steps"]).len(), list(&legacy["steps"]).len());
        let cap = &answer["inspection"];
        assert_eq!(cap.as_object().unwrap().len(), 7);
        assert!(
            cap["version"] == 1
                && cap["inspected"] == 25
                && cap["pending"] == 3
                && cap["unknown"] == 0
        );
        let stamp = DateTime::parse_from_rfc3339(s(cap, "sampledAt")).unwrap();
        assert_eq!(stamp.offset().local_minus_utc(), 0);
        verify(
            &cap["all"],
            "inspection",
            "本次体检",
            &(0..25).collect::<Vec<_>>(),
        );
        verify(&cap["unresolved"], "unresolved", "待核实失败", &[2, 9, 20]);
        assert!(lines(&cap["unresolved"])[0].contains("P1 G1"));
        assert!(lines(&cap["unresolved"])[2].contains("流中断"));
        let body = cap["all"].to_string() + &cap["unresolved"].to_string();
        for forbidden in [
            "合成",
            "model-private",
            "867500",
            "上游说明",
            "://",
            "55555",
            "502 失败",
            "## 最近网络检测",
            "## 本地代理",
        ] {
            assert!(!body.contains(forbidden));
        }
        assert_eq!(c.db.logs(None, 1000).unwrap()["total"], total + 1);
        c.close().await;
    }
}

#[test]
fn identity_and_pending_positions_are_local_to_the_supplied_slice() {
    let now = Utc::now();
    let at = now - chrono::Duration::seconds(50);
    let mut bad = item(0, at);
    bad["statusCode"] = json!(429);
    bad["outcome"] = json!("failed");
    let mut other = bad.clone();
    other["latencyMs"] = json!(1001);
    other["createdAt"] = json!((at + chrono::Duration::seconds(20)).to_rfc3339());
    let mut answered = item(0, at);
    let first = health::assess(
        &[bad.clone(), other.clone(), answered.clone()],
        &json!({}),
        now,
    );
    assert_eq!(first.pending, [0, 1]);
    answered["createdAt"] = json!((at + chrono::Duration::seconds(10)).to_rfc3339());
    assert_eq!(
        health::assess(&[bad.clone(), other, answered.clone()], &json!({}), now).pending,
        [1]
    );
    answered["phuketGroupId"] = json!(867501);
    assert_eq!(
        health::assess(&[bad.clone(), answered.clone()], &json!({}), now).pending,
        [0]
    );
    bad["createdAt"] = json!((now - chrono::Duration::minutes(31)).to_rfc3339());
    assert!(
        health::assess(&[bad, answered], &json!({}), now)
            .pending
            .is_empty()
    );
}

#[tokio::test]
async fn missing_evidence_counts_only_model_rows_and_empty_reports_are_null() {
    let (_dir, c) = isolated();
    let empty = c.call("POST", PATH, json!({})).await.unwrap();
    let x = &empty["inspection"];
    assert!(
        x["inspected"] == 0
            && x["pending"] == 0
            && x["unknown"] == 0
            && x["all"].is_null()
            && x["unresolved"].is_null()
    );
    for (i, change) in [
        json!({"statusCode":null}),
        json!({"providerId":null}),
        json!({"createdAt":"时间无效"}),
        json!({"outcome":null}),
        json!({"statusCode":499}),
        json!({"attempts":0}),
        json!({"inference":false}),
        json!({"fileAction":"list"}),
        json!({"outcome":null,"outputTokens":0}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut r = item(i, Utc::now() - chrono::Duration::minutes(1));
        r.as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        c.db.add_log(&r, None).unwrap();
    }
    let answer = c.call("POST", PATH, json!({})).await.unwrap();
    let cap = &answer["inspection"];
    assert!(cap["inspected"] == 9 && cap["pending"] == 0 && cap["unknown"] == 4);
    assert!(cap["unresolved"].is_null());
    assert_eq!(lines(&cap["all"]).len(), 9);
    assert_eq!(CHECKS.get(), 2);
    c.close().await;
}

#[tokio::test]
async fn invalid_evidence_does_not_fake_an_empty_page_or_repeat_the_check() {
    let (_dir, c) = isolated();
    let external = rusqlite::Connection::open(c.data.join("phuket-switch.db")).unwrap();
    external
        .execute(
            "INSERT INTO proxy_logs (id,metadata) VALUES ('broken','{')",
            [],
        )
        .unwrap();
    let v = c.call("POST", PATH, json!({})).await.unwrap();
    assert_eq!(CHECKS.get(), 1);
    assert!(v.get("inspection").is_some_and(Value::is_null));
    assert!(
        list(&v["findings"])
            .iter()
            .any(|r| r["id"] == "recent-proxy-unavailable" && r["severity"] == "warn")
    );
    assert!(v["changed"] == false && v["action"] == "diagnose_all");
    c.close().await;
}

#[tokio::test]
async fn desktop_diagnose_rejects_actions_and_is_not_a_management_api() {
    let (_dir, c) = isolated();
    for p in [
        Value::Null,
        json!([]),
        json!({"action":"diagnose_all"}),
        json!({"action":"restart_proxy"}),
        json!({"limit":100}),
        json!({"items":[]}),
        json!({"inspection":true}),
    ] {
        assert!(
            c.call("POST", PATH, p)
                .await
                .is_err_and(|e| e.status == 400)
        );
    }
    assert!(
        c.call("GET", PATH, json!({}))
            .await
            .is_err_and(|e| e.status == 404)
    );
    assert!(
        c.call(
            "POST",
            OLD,
            json!({"action":"diagnose_all","inspection":true})
        )
        .await
        .is_err()
    );
    for scope in ["inspection", "unresolved"] {
        assert!(
            c.call(
                "GET",
                "/api/desktop/report/selection",
                json!({"scope":scope,"matched":1,"items":[item(0,Utc::now())]})
            )
            .await
            .is_err()
        );
    }
    for method in ["GET", "HEAD", "POST"] {
        let req = Request::builder()
            .method(method)
            .uri(PATH)
            .header("host", "127.0.0.1")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        assert_eq!(
            crate::api::router(c.clone())
                .oneshot(req)
                .await
                .unwrap()
                .status(),
            404
        );
    }
    assert_eq!(CHECKS.get(), 0);
    c.close().await;
}
