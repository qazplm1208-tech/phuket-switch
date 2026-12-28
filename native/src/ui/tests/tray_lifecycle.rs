//! 直接验证隐藏时的消息处理，不创建桌面窗口，也不依赖系统休眠。
use super::*;
use winit::event_loop::ControlFlow::{Wait, WaitUntil};

#[tokio::test]
async fn tray_waits_for_messages_and_rechecks_deadline_after_resume() {
    let mut w = Window::open();
    let app = &mut w.state;
    let start = app.started;
    assert_eq!(app.tray_wait(start), None);
    app.hidden = true;
    app.ctx.request_repaint();
    assert_eq!(app.tray_wait(start), Some(Wait));
    app.launch.quit_after = Some(30);
    let deadline = start + Duration::from_secs(30);
    for offset in [0, 10, 29] {
        let now = start + Duration::from_secs(offset);
        assert_eq!(app.tray_wait(now), Some(WaitUntil(deadline)));
        assert!(!app.quit);
    }
    // 休眠跨过期限，并非只能在定时器事件中退出。
    let resumed = start + Duration::from_secs(900);
    assert_eq!(app.tray_wait(resumed), Some(WaitUntil(resumed)));
    assert!(app.quit);
    assert_eq!(app.frame_count, 0);
    app.core.close().await;
}

#[tokio::test]
async fn tray_drains_async_results_without_painting_and_scrubs_late_login() {
    let mut w = Window::open();
    let app = &mut w.state;
    app.hidden = true;
    for (key, done) in [
        ("结果", Ok(json!(42))),
        ("分组.登录", Ok(json!({"tempToken":"合成占位"}))),
        (
            "取消",
            Err(crate::Error::new(499, "CODEX_ACCOUNT_CANCELLED", "已取消")),
        ),
    ] {
        app.cache.insert(
            key.into(),
            Cache {
                generation: 5,
                busy: true,
                ..Default::default()
            },
        );
        app.tx
            .send(Reply {
                key: key.into(),
                generation: 5,
                path: "/api/desktop/accounts/add".into(),
                done,
                success: String::new(),
                refresh: vec![],
            })
            .unwrap();
    }
    assert_eq!(app.tray_wait(Instant::now()), Some(Wait));
    assert!(app.hidden && app.message.is_none());
    assert_eq!(app.take_result("结果").unwrap().unwrap(), 42);
    assert!(!app.cache.contains_key("分组.登录"));
    assert_eq!(app.take_result("取消").unwrap().unwrap_err().status, 499);
    assert_eq!(app.tray_wait(Instant::now()), Some(Wait));
    assert!(app.take_result("结果").is_none());
    assert_eq!(app.frame_count, 0);
    app.core.shutdown.cancel();
    let now = Instant::now();
    assert_eq!(app.tray_wait(now), Some(WaitUntil(now)));
    assert!(app.quit);
    app.core.close().await;
}

#[tokio::test]
async fn repeated_instance_wakes_restore_the_root_and_deliver_pending_events() {
    let mut w = Window::open();
    w.idle();
    for _ in 0..3 {
        w.state.hidden = true;
        w.state.message = None;
        w.state.core.events.notify(crate::runtime::Change::Prompt);
        assert_eq!(w.state.tray_wait(Instant::now()), Some(Wait));
        assert!(w.state.message.is_none());
        assert!(wake(&w.state.core.data).await);
        let output = w.run(vec![]);
        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(commands.contains(&egui::ViewportCommand::Visible(true)));
        assert!(commands.contains(&egui::ViewportCommand::Minimized(false)));
        assert!(commands.contains(&egui::ViewportCommand::Focus));
        assert!(w.state.message.is_some());
        assert_eq!(w.state.tray_wait(Instant::now()), None);
        assert!(w.state.core.events.take().is_empty());
    }
    w.state.core.close().await;
}
