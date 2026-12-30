//! 只验证局部回执的展示投影。确认材料仅在内存中传回原调用，不打印整份回执。
use super::{
    selection_tests::{act, batch, fixture, payload, read},
    *,
};
use axum::{body::Body, http::Request};
use std::fs;
use tower::ServiceExt;

const PATH: &str = "/api/desktop/logs/recovery";

async fn expanded(core: &Core) -> Value {
    let old = read(core).await;
    let answer = core.call("GET", PATH, json!({"version":2})).await.unwrap();
    assert!(answer.as_object().is_some_and(|m| m.len() == 3) && answer["version"] == 2);
    assert!(answer["review"] == old && answer.get("display").is_some());
    for private in [
        "模拟-",
        "不得输出",
        "createdAt",
        "billingOwner",
        "revision",
        "pending-logs",
        "phuket-switch.db",
        "T08",
    ] {
        assert!(!answer["display"].to_string().contains(private));
    }
    answer
}

#[tokio::test]
async fn only_the_explicit_desktop_get_accepts_version_two() {
    let (_tmp, core, p) = fixture();
    assert!(expanded(&core).await["display"].is_null());
    fs::write(&p[0], batch(0)).unwrap();
    let only = expanded(&core).await;
    assert!(only["display"].is_null() && only["review"]["canRestore"] == true);
    for number in [json!(-1), json!(0), json!(1), json!(3)] {
        assert!(
            core.call("GET", PATH, json!({"version":number}))
                .await
                .is_err_and(|e| e.status == 400 && e.code == "UNSUPPORTED_RECOVERY_VERSION")
        );
    }
    for bad in [
        Value::Null,
        json!([]),
        json!({"version":"2"}),
        json!({"version":2.0}),
        json!({"version":true}),
        json!({"version":null}),
        json!({"version":2,"slot":"extraA"}),
        json!({"version":2,"action":"discard"}),
    ] {
        assert!(
            core.call("GET", PATH, bad)
                .await
                .is_err_and(|e| e.status == 400 && e.code == "INVALID_REQUEST")
        );
    }
    let mut action =
        json!({"action":"discard","revision":only["review"]["revision"],"confirm":true});
    for key in ["version", "slot", "days", "display", "otherItems"] {
        action[key] = json!(2);
        assert!(
            core.call("POST", PATH, action.clone())
                .await
                .is_err_and(|e| e.status == 400)
        );
        action.as_object_mut().unwrap().remove(key);
    }
    action["confirm"] = false.into();
    assert!(
        core.call("POST", PATH, action)
            .await
            .is_err_and(|e| e.status == 403)
    );
    let router = crate::api::router(core.clone());
    for method in ["GET", "HEAD", "POST"] {
        let req = Request::builder()
            .method(method)
            .uri(format!("{PATH}?version=2"))
            .header("host", "127.0.0.1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(router.clone().oneshot(req).await.unwrap().status(), 404);
    }
    assert!(fs::read(&p[0]).unwrap() == batch(0));
    core.close().await;
}

#[tokio::test]
async fn equal_batches_keep_their_own_labels_and_explicit_confirmation() {
    let (_tmp, core, p) = fixture();
    for (i, path) in p.iter().enumerate() {
        fs::write(path, batch(i)).unwrap();
    }
    let unchanged = || p.each_ref().map(|path| fs::read(path).ok());
    let expected = ["main", "extraA", "extraB"];
    for (i, name) in expected.into_iter().enumerate() {
        let before = unchanged();
        let v = expanded(&core).await;
        let review = &v["review"];
        assert!(review["count"] == 2 && review["state"] == "ambiguous");
        assert!(
            v["display"]
                == json!({"slot":name,"otherItems":2-i,"days":["2026-12-30","2026-12-30"]})
        );
        assert!(before == unchanged() && expanded(&core).await == v);
        let action = if i == 1 { "discard" } else { "restore" };
        let done = act(&core, review, action).await.unwrap();
        assert!(done == json!({"action":action,"ok":true,"pendingRecoveryError":i<2}));
        assert!(
            !p[i].exists()
                && act(&core, review, action)
                    .await
                    .is_err_and(|e| e.status == 409)
        );
        assert_eq!(
            core.db.billing_logs((i + 2) as i64).unwrap().len(),
            if i == 1 { 0 } else { 2 }
        );
    }
    assert!(expanded(&core).await["display"].is_null());
    core.close().await;
}

#[tokio::test]
async fn dates_use_the_whole_verified_batch_and_never_guess() {
    let (_tmp, core, p) = fixture();
    let dates = [
        "2026-12-31T00:01:00+08:00",
        "2026-12-28T23:59:00-03:00",
        "2026-12-26T23:59:59Z",
    ];
    fs::write(&p[2], payload(2, &dates)).unwrap();
    let v = expanded(&core).await;
    assert!(
        v["display"] == json!({"slot":"extraB","otherItems":0,"days":["2026-12-26","2026-12-30"]})
    );
    for bad in [
        "",
        "无效",
        "2026-02-29T12:00:00Z",
        "2026-12-28T12:00:00",
        "2026-12-28T12:00:00-00:00",
        "2026-12-28",
    ] {
        fs::write(&p[2], payload(2, &[dates[0], bad, dates[1]])).unwrap();
        let now = expanded(&core).await;
        assert!(now["display"] == json!({"slot":"extraB","otherItems":0,"days":null}));
        assert!(
            act(&core, &v["review"], "discard")
                .await
                .is_err_and(|e| e.status == 409)
        );
    }
    fs::write(&p[2], b"{\"phuketSwitchPendingLogs\":3}\n{\"id\":\"1\"}\n").unwrap();
    let missing = expanded(&core).await;
    assert!(
        missing["display"].is_null()
            && missing["review"]["canRestore"] == false
            && missing["review"]["canDiscard"] == false
    );
    core.close().await;
}

#[tokio::test]
async fn damaged_items_count_as_problems_and_do_not_create_permissions() {
    let (_tmp, core, p) = fixture();
    fs::write(&p[0], "不是暂存").unwrap();
    let mut malformed = batch(1);
    malformed.truncate(malformed.len() - 6);
    fs::write(&p[1], &malformed).unwrap();
    fs::write(&p[2], batch(2)).unwrap();
    let current = expanded(&core).await;
    assert!(current["display"]["slot"] == "extraB" && current["display"]["otherItems"] == 2);
    assert!(
        act(&core, &current["review"], "discard").await.unwrap()["pendingRecoveryError"] == true
    );
    let rest = expanded(&core).await;
    assert!(
        rest["display"].is_null()
            && rest["review"]["canRestore"] == false
            && rest["review"]["canDiscard"] == false
    );
    assert!(p[0].exists() && fs::read(&p[1]).unwrap() == malformed);
    core.close().await;
}

#[tokio::test]
async fn old_hold_never_uses_dates_from_the_new_file_at_the_same_position() {
    let (_tmp, core, p) = fixture();
    fs::write(&p[0], payload(0, &["2026-02-01T00:10:00Z"])).unwrap();
    {
        let mut db = core.db.0.lock();
        let tx = db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let snap = files::pending_snapshot(&core).unwrap().unwrap();
        assert!(advance(&tx, &core, Some(&snap), None).unwrap().is_some());
        tx.commit().unwrap();
    }
    let replacement = payload(0, &["2026-11-29T00:10:00Z"]);
    fs::write(&p[0], &replacement).unwrap();
    let v = expanded(&core).await;
    assert!(v["review"]["state"] == "different" && v["review"]["canRestore"] == false);
    assert!(
        v["display"] == json!({"slot":"main","otherItems":1,"days":["2026-02-01","2026-02-01"]})
    );
    fs::write(&p[1], batch(1)).unwrap();
    let next = expanded(&core).await;
    assert!(next["display"]["slot"] == "extraA" && next["display"]["otherItems"] == 2);
    assert!(
        act(&core, &v["review"], "discard")
            .await
            .is_err_and(|e| e.status == 409)
    );
    assert!(act(&core, &next["review"], "discard").await.unwrap()["pendingRecoveryError"] == true);
    let old = expanded(&core).await;
    assert!(old["display"] == v["display"]);
    assert!(act(&core, &old["review"], "discard").await.unwrap()["pendingRecoveryError"] == true);
    assert!(fs::read(&p[0]).unwrap() == replacement);
    assert!(expanded(&core).await["display"].is_null());
    core.close().await;
}

#[tokio::test]
async fn matching_receipts_count_once_and_different_generations_never_merge() {
    let (_tmp, core, p) = fixture();
    for (i, path) in p.iter().enumerate() {
        fs::write(path, batch(i)).unwrap();
    }
    {
        let mut db = core.db.0.lock();
        let tx = db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let snap = files::pending_snapshot(&core).unwrap().unwrap();
        consume(&tx, snap.stamp).unwrap();
        let extras = extra::Inventory::scan(&tx, &core).unwrap();
        extras.clear(&tx, &core).unwrap();
        tx.commit().unwrap();
    }
    let same = expanded(&core).await;
    assert!(same["display"] == json!({"slot":"main","otherItems":2,"days":null}));
    for (i, path) in p.iter().enumerate() {
        fs::write(path, payload(i, &["2026-12-31T01:00:00Z"])).unwrap();
    }
    let changed = expanded(&core).await;
    assert!(changed["review"]["state"] == "consumed" && changed["review"]["canRestore"] == false);
    assert!(changed["display"] == json!({"slot":"main","otherItems":5,"days":null}));
    assert!(
        act(&core, &same["review"], "discard")
            .await
            .is_err_and(|e| e.status == 409)
    );
    assert!(p.iter().all(|f| f.exists()));
    core.close().await;
}
