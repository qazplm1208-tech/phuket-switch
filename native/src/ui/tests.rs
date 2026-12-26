//! 用真实的原生状态机接收鼠标、键盘事件。只跑隔离数据和本地视图，不访问真实账号。
use super::*;
use eframe::App;
use egui::{Event, Key, Modifiers, PointerButton};

struct Window {
    state: Studio,
    frame: eframe::Frame,
    size: Vec2,
    tick: u64,
    _profile: tempfile::TempDir,
}
impl Window {
    fn open() -> Self {
        let exe = std::env::current_exe().unwrap();
        let profile = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let core = Core::isolated(profile.path()).unwrap();
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let preview = Launch {
            demo: true,
            isolated: true,
            ..Launch::default()
        };
        let state = Studio::new(&cc, core, preview);
        Self {
            _profile: profile,
            state,
            frame: eframe::Frame::_new_kittest(),
            size: vec2(1140., 760.),
            tick: 0,
        }
    }
    fn run(&mut self, events: Vec<Event>) -> egui::FullOutput {
        self.tick += 1;
        let input = egui::RawInput {
            time: Some(self.tick as f64 / 60.),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            events,
            focused: true,
            ..Default::default()
        };
        let ctx = self.state.ctx.clone();
        ctx.run(input, |ctx| self.state.update(ctx, &mut self.frame))
    }
    fn idle(&mut self) -> egui::FullOutput {
        self.run(vec![]);
        self.run(vec![])
    }
    fn click(&mut self, x: f32, y: f32) {
        let pos = pos2(x, y);
        for pressed in [true, false] {
            self.run(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
        self.idle();
    }
    fn key(&mut self, key: Key, modifiers: Modifiers) {
        self.run(vec![Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        }]);
        self.run(vec![Event::Key {
            key,
            physical_key: Some(key),
            pressed: false,
            repeat: false,
            modifiers,
        }]);
        self.idle();
    }
}
fn texts(frame: &egui::FullOutput) -> Vec<(String, Rect)> {
    fn scan(shape: &egui::Shape, labels: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Text(t) => labels.push((
                t.galley.text().to_owned(),
                Rect::from_min_size(t.pos, t.galley.size()),
            )),
            egui::Shape::Vec(shapes) => {
                for s in shapes {
                    scan(s, labels);
                }
            }
            _ => {}
        }
    }
    let mut labels = Vec::new();
    for clipped in &frame.shapes {
        scan(&clipped.shape, &mut labels);
    }
    labels
}
fn label(frame: &egui::FullOutput, text: &str) -> Rect {
    texts(frame)
        .into_iter()
        .find(|(t, _)| t == text)
        .unwrap_or_else(|| panic!("首屏未找到控件：{text}"))
        .1
}

#[tokio::test]
async fn click_through_navigation_cards_theme_and_groups_uses_legacy_locations() {
    let mut w = Window::open();
    let initial = w.idle();
    let first = label(&initial, "Claude Code");
    let codex = label(&initial, "Codex");
    assert!(first.left() < codex.left() && first.center().y == codex.center().y);
    assert_eq!(w.state.client, "codex");
    w.click(first.center().x, first.center().y);
    assert_eq!(w.state.client, "claude");
    w.click(codex.center().x, codex.center().y);
    assert_eq!(w.state.client, "codex");
    let button = label(&w.idle(), "500K");
    w.click(button.center().x, button.center().y);
    assert!(!w.state.core.home.join(".codex/config.toml").exists());
    let theme = w.state.dark;
    // macOS 使用系统窗口按钮，主题切换位于最右侧；Windows 使用旧版自绘标题栏。
    w.click(
        if cfg!(target_os = "windows") {
            1006.
        } else {
            w.size.x - 29.
        },
        24.,
    );
    assert_ne!(w.state.dark, theme);
    for (i, (target, _, _, _)) in PAGES.into_iter().enumerate() {
        let inset = if cfg!(target_os = "macos") { 21. } else { 0. };
        w.click(81., inset + 120. + 38. * i as f32);
        assert_eq!(w.state.page, target);
        let frame = w.idle();
        assert!(label(&frame, target.section()).top() < 100.);
        if target == Page::Groups {
            assert!(label(&frame, "分组目录").top() < 242.);
            let keys = label(&frame, "我的密钥").center();
            w.click(keys.x, keys.y);
            assert_eq!(w.state.tab, 1);
        }
    }
    assert_eq!(w.state.tab, 1);
    assert_eq!(w.state.extensions.tab, 0);
    let pref = label(&w.idle(), "偏好设置").center();
    w.click(pref.x, pref.y);
    assert_eq!(w.state.tab, 0);
    w.click(68., 696.);
    assert!(w.state.tutorial);
    let skip = label(&w.idle(), "跳过").center();
    w.click(skip.x, skip.y);
    assert!(!w.state.tutorial);
    w.state.core.close().await;
}

#[tokio::test]
async fn compact_layout_all_subpages_and_key_input_work_without_state_writes() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.idle();
    w.key(Key::K, Modifiers::COMMAND);
    assert!(w.state.search.is_some());
    w.key(Key::Escape, Modifiers::NONE);
    assert!(w.state.search.is_none());
    let mut overflow = vec![];
    for (page, tabs) in [
        (Page::Providers, 1),
        (Page::Assistant, 1),
        (Page::Groups, 4),
        (Page::Usage, 3),
        (Page::Monitor, 1),
        (Page::Proxy, 6),
        (Page::Lab, 3),
        (Page::Settings, 9),
    ] {
        for tab in 0..tabs {
            if page == Page::Settings && tab < 7 {
                w.state.extensions.tab = tab;
                w.state.go_tab(page, 1);
            } else if page == Page::Settings {
                w.state.go_tab(page, if tab == 7 { 0 } else { 2 });
            } else {
                w.state.go_tab(page, tab);
            }
            w.idle();
            tokio::task::yield_now().await;
            let out = w.idle();
            for (text, rect) in texts(&out) {
                if rect.top() < w.size.y - 8.
                    && rect.bottom() > 0.
                    && rect.left() > w.size.x + 1.
                    && !text.trim().is_empty()
                {
                    overflow.push(format!(
                        "{page:?}/{tab}：{} ({})",
                        short(&text, 18),
                        rect.left().round()
                    ));
                }
                assert!(
                    !text.contains("ID clash"),
                    "{page:?} 第 {tab} 页控件标识重复"
                );
            }
        }
    }
    assert!(overflow.is_empty(), "小窗口有控件完全越界：{overflow:?}");
    assert_eq!(w.state.core.db.providers(None).unwrap().len(), 0);
    assert!(!w.state.core.home.join(".codex/config.toml").exists());
    w.state.core.close().await;
}

#[tokio::test]
async fn messages_are_latest_only_and_keep_original_cancellation_code() {
    let mut w = Window::open();
    w.state.put("分页", json!({"index":9}));
    w.state.cache.get_mut("分页").unwrap().generation = 12;
    for generation in [9, 11] {
        w.state
            .tx
            .send(Reply {
                key: "分页".into(),
                path: "/api/providers".into(),
                generation,
                done: Ok(json!({"index":generation})),
                success: String::new(),
                refresh: Vec::new(),
            })
            .unwrap();
    }
    w.state.drain();
    assert_eq!(w.state.data("分页")["index"], 9);
    w.state
        .tx
        .send(Reply {
            key: "分页".into(),
            path: "/api/desktop/accounts/add".into(),
            generation: 12,
            done: Err(crate::Error::new(
                499,
                "CODEX_ACCOUNT_CANCELLED",
                "登录已取消。",
            )),
            success: "新增账号".into(),
            refresh: Vec::new(),
        })
        .unwrap();
    w.state.drain();
    let error = w.state.take_result("分页").unwrap().unwrap_err();
    assert_eq!(error.status, 499);
    assert_eq!(error.code, "CODEX_ACCOUNT_CANCELLED");
    assert!(w.state.message.is_none());
    assert!(w.state.take_result("分页").is_none());
    w.state.core.close().await;
}
