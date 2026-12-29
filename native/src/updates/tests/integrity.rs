//! 只在本机回环和全新数据目录中测试静默下载门；不启动安装器。
use super::super::integrity::PAUSED;
use super::*;

fn marker(c: &Core) -> PathBuf {
    c.data.join("native-updates/integrity-v1.bin")
}

fn settings(c: &Core, check: bool, silent: bool) {
    let mut prefs = c.db.get("settings").unwrap();
    prefs["autoCheckUpdates"] = json!(check);
    prefs["autoSilentUpdate"] = json!(silent);
    c.db.set("settings", &prefs).unwrap();
    c.updates.preferences_changed();
}

async fn until(condition: impl Fn() -> bool) {
    timeout(Duration::from_secs(4), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

fn broken() -> Reply {
    Reply::new(200, vec![0; PAYLOAD.len()])
}

#[tokio::test]
async fn one_failed_attempt_can_recover_on_the_normal_timer() {
    let bad = AtomicBool::new(true);
    let server = Server::listen(move |r| {
        if r.path.ends_with(".exe") && bad.swap(false, Ordering::AcqRel) {
            return broken();
        }
        plain(r)
    })
    .await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    settings(&c, true, true);
    let original = c.db.get("settings").unwrap();
    // 当前断点自身已损坏，内部回退与最终失败合起来也只能记一次。
    seed(&c, &[0; PAYLOAD.len()]);
    let worker = c.clone();
    let timer = tokio::spawn(async move { startup(&worker).await });
    until(|| c.updates.0.scheduled.load(Ordering::Acquire)).await;
    call(&c, CHECK).await;
    until(|| c.updates.0.state.lock().retry.is_some() && marker(&c).is_file()).await;
    assert_eq!(fs::metadata(marker(&c)).unwrap().len(), 33);
    assert_eq!(fs::read(marker(&c)).unwrap()[0], 1);
    assert_eq!(read(&c)["retryOperation"], "download");
    {
        let mut state = c.updates.0.state.lock();
        let retry = state.retry.as_mut().unwrap();
        assert!(retry.refresh && retry.due.duration_since(Instant::now()).as_secs() >= 898);
        retry.due = Instant::now();
    }
    c.updates.preferences_changed();
    until(|| read(&c)["status"] == "downloaded" && !marker(&c).exists()).await;
    assert!(read(&c).get("error").is_none());
    assert_eq!(server.transfers().len(), 2);
    assert_eq!(fs::read(package(&c)).unwrap(), PAYLOAD);
    assert_eq!(original, c.db.get("settings").unwrap());
    c.shutdown.cancel();
    timer.await.unwrap();
}

#[tokio::test]
async fn paused_target_survives_restart_reconnect_toggle_and_manual_check() {
    let bad = Arc::new(AtomicBool::new(true));
    let serve = bad.clone();
    let server = Server::listen(move |r| {
        if r.path.ends_with(".exe") && serve.load(Ordering::Acquire) {
            return broken();
        }
        plain(r)
    })
    .await;
    let dir = temp();
    // 第一次失败后重开，不应把正在退避的正常首错当成永久禁用。
    let c = server.core(dir.path(), platform());
    call(&c, CHECK).await;
    let first = call(&c, DOWNLOAD).await;
    assert_ne!(first["error"], PAUSED);
    drop(c);
    let c = server.core(dir.path(), platform());
    assert!(call(&c, CHECK).await.get("error").is_none());
    settings(&c, true, true);
    c.updates.0.scheduled.store(true, Ordering::Release);
    let second = download(&c, true, true).await.unwrap();
    assert_eq!(second["error"], PAUSED);
    assert_eq!(second["retryOperation"], "check");
    assert_eq!(server.transfers().len(), 2);
    let saved = fs::read(marker(&c)).unwrap();
    assert_eq!(saved.len(), 33);
    assert_eq!(saved[0], 2);
    drop(c);
    let c = server.core(dir.path(), platform());
    settings(&c, true, true);
    let worker = c.clone();
    let timer = tokio::spawn(async move { startup(&worker).await });
    until(|| c.updates.0.scheduled.load(Ordering::Acquire)).await;
    assert_eq!(call(&c, CHECK).await["error"], PAUSED);
    assert_eq!(check(&c, true).await.unwrap()["error"], PAUSED);
    // 注入一条重连后已经到期的旧下载任务，不能从定时器旁路重新拉包。
    let now = Instant::now();
    let mut retry = Retry {
        op: Operation::Download,
        due: now + Duration::from_secs(300),
        not_before: now,
        offline: true,
        refresh: false,
    };
    assert!(retry.ready(now, Some(true)));
    retry.due = now;
    c.updates.0.state.lock().retry = Some(retry);
    c.updates.preferences_changed();
    until(|| c.updates.0.state.lock().retry.is_none()).await;
    // 先用待处理条目确认调度器观察到关闭，再开启静默下载。
    c.updates.0.state.lock().retry = Some(Retry {
        due: now + Duration::from_secs(300),
        ..retry
    });
    settings(&c, true, false);
    until(|| c.updates.0.state.lock().retry.is_none()).await;
    settings(&c, true, true);
    tokio::task::yield_now().await;
    assert_eq!(download(&c, true, false).await.unwrap()["error"], PAUSED);
    assert_eq!(download(&c, true, true).await.unwrap()["error"], PAUSED);
    assert_eq!(server.transfers().len(), 2);
    assert_eq!(fs::read(marker(&c)).unwrap(), saved);
    let manual = call(&c, DOWNLOAD).await;
    assert_eq!(manual["status"], "available");
    assert_eq!(manual["error"], PAUSED);
    assert_eq!(server.transfers().len(), 3);
    bad.store(false, Ordering::Release);
    let ok = call(&c, DOWNLOAD).await;
    assert_eq!(ok["status"], "downloaded");
    assert!(ok.get("error").is_none());
    assert!(!marker(&c).exists());
    assert_eq!(server.transfers().len(), 4);
    c.shutdown.cancel();
    timer.await.unwrap();
}

#[tokio::test]
async fn only_a_different_install_target_restarts_silent_download() {
    for version_changed in [false, true] {
        let replace = Arc::new(AtomicBool::new(false));
        let changed = replace.clone();
        let server = Server::listen(move |r| {
            if !changed.load(Ordering::Acquire) {
                if r.path.ends_with(".exe") {
                    return broken();
                }
                return plain(r);
            }
            if version_changed {
                if r.path.ends_with("/latest") || r.path.ends_with("/native-latest.yml") {
                    let data = if r.path.ends_with("/latest") {
                        metadata()
                    } else {
                        manifest()
                    };
                    return Reply::new(200, data.to_string().replace(NEXT, "2.0.2"));
                }
            } else if r.path.ends_with("/native-latest.yml") {
                let mut info = manifest();
                let digest = STANDARD.encode(Sha512::digest(vec![9; PAYLOAD.len()]));
                info["sha512"] = json!(digest);
                info["files"][0]["sha512"] = json!(digest);
                return Reply::json(info);
            } else if r.path.ends_with(".exe") {
                return Reply::new(200, vec![9; PAYLOAD.len()]);
            }
            plain(r)
        })
        .await;
        let dir = temp();
        let c = server.core(dir.path(), platform());
        call(&c, CHECK).await;
        call(&c, DOWNLOAD).await;
        assert_eq!(call(&c, DOWNLOAD).await["error"], PAUSED);
        replace.store(true, Ordering::Release);
        settings(&c, true, true);
        assert!(check(&c, true).await.unwrap().get("error").is_none());
        until(|| read(&c)["status"] == "downloaded").await;
        assert!(!marker(&c).exists());
        assert!(read(&c).get("error").is_none());
        assert_eq!(server.transfers().len(), 3);
    }
}

#[tokio::test]
async fn failed_newer_target_never_confiscates_a_ready_package_or_approval() {
    let changed = Arc::new(AtomicBool::new(false));
    let publish = changed.clone();
    let server = Server::listen(move |r| {
        if publish.load(Ordering::Acquire) {
            if r.path.ends_with("/latest") || r.path.ends_with("/native-latest.yml") {
                let info = if r.path.ends_with("/latest") {
                    metadata()
                } else {
                    manifest()
                };
                return Reply::new(200, info.to_string().replace(NEXT, "2.0.2"));
            }
            if r.path.ends_with(".exe") {
                return broken();
            }
        }
        plain(r)
    })
    .await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    call(&c, CHECK).await;
    call(&c, DOWNLOAD).await;
    changed.store(true, Ordering::Release);
    call(&c, CHECK).await;
    call(&c, DOWNLOAD).await;
    let paused = call(&c, DOWNLOAD).await;
    assert_eq!(paused["error"], PAUSED);
    assert_eq!(paused["readyVersion"], NEXT);
    assert_eq!(fs::read(package(&c)).unwrap(), PAYLOAD);
    handle(&c, "POST", INSTALL, json!({"version":NEXT,"confirm":true}))
        .await
        .unwrap();
    settings(&c, true, true);
    let preserved = call(&c, CHECK).await;
    assert_eq!(preserved["status"], "downloaded");
    assert!(preserved.get("error").is_none());
    assert_eq!(
        c.updates.0.state.lock().permission(&platform(), false),
        Some(Permission::Explicit)
    );
    assert_eq!(server.transfers().len(), 3);
}

#[tokio::test]
async fn rate_limits_keep_the_original_retry_without_an_integrity_strike() {
    let server = Server::listen(|r| {
        if r.path.ends_with(".exe") || r.path.ends_with("/assets/17") {
            return Reply::new(429, []).header("Retry-After: 91");
        }
        plain(r)
    })
    .await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    call(&c, CHECK).await;
    settings(&c, true, true);
    c.updates.0.scheduled.store(true, Ordering::Release);
    let blocked = call(&c, DOWNLOAD).await;
    assert!(blocked["error"].as_str().unwrap().contains("限流"));
    assert_eq!(blocked["retryOperation"], "download");
    let mut retry = c.updates.0.state.lock().retry.unwrap();
    assert!(!retry.refresh);
    let now = Instant::now();
    assert!(!retry.ready(now, Some(false)));
    assert!(!retry.ready(now + Duration::from_secs(60), Some(true)));
    assert!(retry.ready(now + Duration::from_secs(100), Some(true)));
    assert!(!marker(&c).exists());
}

#[tokio::test]
async fn marker_never_follows_an_alias_and_memory_guard_still_works() {
    let server = Server::listen(|r| {
        if r.path.ends_with(".exe") {
            broken()
        } else {
            plain(r)
        }
    })
    .await;
    let dir = temp();
    let c = server.core(dir.path(), platform());
    let outside = dir.path().join("独立文件");
    fs::write(&outside, [2; 33]).unwrap();
    fs::create_dir_all(marker(&c).parent().unwrap()).unwrap();
    fs::hard_link(&outside, marker(&c)).unwrap();
    call(&c, CHECK).await;
    call(&c, DOWNLOAD).await;
    let last = call(&c, DOWNLOAD).await;
    assert_eq!(last["error"], PAUSED);
    assert!(
        !last
            .to_string()
            .contains(&STANDARD.encode(Sha512::digest(PAYLOAD)))
    );
    settings(&c, true, true);
    assert_eq!(download(&c, true, true).await.unwrap()["error"], PAUSED);
    assert_eq!(fs::read(&outside).unwrap(), [2; 33]);
    assert_eq!(fs::read(marker(&c)).unwrap(), [2; 33]);
    assert_eq!(server.transfers().len(), 2);
}
