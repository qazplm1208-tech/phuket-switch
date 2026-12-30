//! 所有位置都在临时目录，使用同状态、同条数、不同归属的合成批次。
use super::*;
use std::{fs, path::PathBuf};

const PATH: &str = "/api/desktop/logs/recovery";

pub(super) fn fixture() -> (tempfile::TempDir, Core, [PathBuf; 3]) {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::isolated(dir.path()).unwrap();
    let names = [
        "native-pending-logs.jsonl",
        "native-pending-logs-2.batch",
        "native-pending-logs-3.batch",
    ];
    let paths = names.map(|name| core.data.join(name));
    (dir, core, paths)
}

pub(super) fn payload(index: usize, dates: &[&str]) -> Vec<u8> {
    let mut text = format!("{{\"phuketSwitchPendingLogs\":{}}}\n", index + 1);
    for (n, day) in dates.iter().enumerate() {
        let row = json!({"id":format!("模拟-{index}-{n}"),"createdAt":day,"_billingOwner":index+2,
            "requestBody":"不得输出","statusCode":200});
        text.push_str(&row.to_string());
        text.push('\n');
    }
    text.into_bytes()
}

pub(super) fn batch(index: usize) -> Vec<u8> {
    payload(index, &["2026-12-30T08:00:00Z"; 2])
}

pub(super) async fn read(core: &Core) -> Value {
    let v = core.call("GET", PATH, json!({})).await.unwrap();
    assert!(v.as_object().is_some_and(|o| o.len() == 8) && v["version"] == 1);
    assert!(!v.to_string().contains("模拟-") && !v.to_string().contains("不得输出"));
    v
}

pub(super) async fn act(core: &Core, receipt: &Value, action: &str) -> Result<Value> {
    core.call(
        "POST",
        PATH,
        json!({"action":action,"confirm":true,"revision":receipt["revision"]}),
    )
    .await
}

#[tokio::test]
async fn truncated_second_does_not_hide_third_or_authorize_damaged_data() {
    let (_temp, core, p) = fixture();
    let mut damaged = batch(1);
    damaged.truncate(damaged.len() - 6);
    fs::write(&p[1], &damaged).unwrap();
    fs::write(&p[2], batch(2)).unwrap();
    let choice = read(&core).await;
    assert!(choice["canRestore"] == true && choice["count"] == 2);
    let done = act(&core, &choice, "restore").await.unwrap();
    assert!(done.as_object().is_some_and(|o| o.len() == 3) && done["pendingRecoveryError"] == true);
    assert!(core.db.billing_logs(3).unwrap().is_empty());
    assert_eq!(core.db.billing_logs(4).unwrap().len(), 2);
    assert!(fs::read(&p[1]).unwrap() == damaged && !p[2].exists());
    let refused = read(&core).await;
    assert!(
        refused["state"] == "damaged"
            && refused["canRestore"] == false
            && refused["canDiscard"] == false
    );
    assert!(
        act(&core, &choice, "discard")
            .await
            .is_err_and(|e| e.status == 409)
    );
    core.close().await;
}

#[tokio::test]
async fn stale_choice_or_changed_contents_never_retarget_the_post() {
    for cause in 0..3 {
        let (_temp, core, p) = fixture();
        let mut broken = batch(1);
        broken.truncate(broken.len() - 6);
        fs::write(&p[1], broken).unwrap();
        fs::write(&p[2], batch(2)).unwrap();
        let old = read(&core).await;
        assert!(old["canRestore"] == true);
        match cause {
            0 => fs::write(&p[1], batch(1)).unwrap(),
            1 => fs::write(&p[2], payload(2, &["2026-12-30T08:00:01Z"; 2])).unwrap(),
            _ => fs::write(&p[0], batch(0)).unwrap(),
        }
        let prior = p.each_ref().map(|file| fs::read(file).ok());
        for verb in ["restore", "discard"] {
            assert!(act(&core, &old, verb).await.is_err_and(|e| e.status == 409));
        }
        assert!(prior == p.each_ref().map(|file| fs::read(file).ok()));
        assert_eq!(core.db.logs(None, 10).unwrap()["total"], 0);
        let next = read(&core).await;
        assert!(next["revision"] != old["revision"]);
        act(&core, &next, "restore").await.unwrap();
        assert_eq!(core.db.billing_logs([3, 4, 2][cause]).unwrap().len(), 2);
        core.close().await;
    }
}

#[tokio::test]
async fn conflict_stays_discard_only_even_when_another_batch_can_be_restored() {
    let (_temp, core, p) = fixture();
    core.db
        .add_log(&json!({"id":"模拟-0-0","statusCode":503}), Some(7))
        .unwrap();
    fs::write(&p[0], batch(0)).unwrap();
    let conflict = read(&core).await;
    assert!(conflict["state"] == "conflict" && conflict["canRestore"] == false);
    fs::write(&p[1], batch(1)).unwrap();
    assert!(
        act(&core, &conflict, "discard")
            .await
            .is_err_and(|e| e.status == 409)
    );
    let healthy = read(&core).await;
    assert!(healthy["canRestore"] == true);
    assert!(act(&core, &healthy, "restore").await.unwrap()["pendingRecoveryError"] == true);
    let left = read(&core).await;
    assert!(left["state"] == "conflict" && left["count"] == 2 && left["canDiscard"] == true);
    assert!(
        act(&core, &left, "restore")
            .await
            .is_err_and(|e| e.status == 403)
    );
    assert_eq!(core.db.billing_logs(3).unwrap().len(), 2);
    assert_eq!(core.db.billing_logs(7).unwrap().len(), 1);
    assert!(act(&core, &left, "discard").await.unwrap()["pendingRecoveryError"] == false);
    core.close().await;
}

#[cfg(windows)]
#[tokio::test]
async fn locked_cleanup_stays_visible_after_each_healthy_batch_is_decided() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    for first in 0..=1 {
        let (_temp, core, p) = fixture();
        for (i, file) in p.iter().enumerate().skip(first) {
            fs::write(file, batch(i)).unwrap();
        }
        let guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&p[first])
            .unwrap();
        let before = read(&core).await;
        let committed = act(&core, &before, "restore").await.unwrap();
        assert!(committed["ok"] == true && committed["pendingRecoveryError"] == true);
        for i in first + 1..3 {
            let v = read(&core).await;
            assert!(v["canRestore"] == true && v["count"] == 2);
            assert!(act(&core, &v, "restore").await.unwrap()["pendingRecoveryError"] == true);
            assert_eq!(core.db.billing_logs((i + 2) as i64).unwrap().len(), 2);
            assert!(
                act(&core, &v, "discard")
                    .await
                    .is_err_and(|e| e.status == 409)
            );
        }
        let old = read(&core).await;
        assert!(old["state"] == "consumed" && old["count"] == 0 && old["canRestore"] == false);
        assert!(act(&core, &old, "discard").await.is_err());
        assert!(p[first].is_file() && read(&core).await["state"] == "consumed");
        assert!(core.db.logs(None, 10).unwrap()["pendingRecoveryError"] == true);
        drop(guard);
        let done = act(&core, &read(&core).await, "discard").await.unwrap();
        assert!(done["pendingRecoveryError"] == false && !p[first].exists());
        assert_eq!(core.db.logs(None, 10).unwrap()["total"], (3 - first) * 2);
        core.close().await;
    }
}
