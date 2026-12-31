//! 用真实的原生状态机接收鼠标、键盘事件。只跑隔离数据和本地视图，不访问真实账号。
use super::*;
use eframe::App;
use egui::{Event, Key, Modifiers, PointerButton};

mod appearance;
mod classic;
mod connection_mode;
mod group_find;
mod health;
mod inspection;
mod log_report;
mod log_snapshot;
mod log_view;
mod newapi_login;
mod quick_find;
mod recovery;
mod speed;
mod thread_focus;
mod thread_status;
#[cfg(windows)]
mod tray_lifecycle;
mod usage_link;
mod usage_log;
mod usage_state;
mod web_costs;

struct Window {
    state: Studio,
    frame: eframe::Frame,
    size: Vec2,
    density: Option<f32>,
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
            density: None,
            tick: 0,
        }
    }
    fn run(&mut self, events: Vec<Event>) -> egui::FullOutput {
        self.tick += 1;
        let mut input = egui::RawInput {
            time: Some(self.tick as f64 / 60.),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            events,
            focused: true,
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = self.density;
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
        self.release_key(key, modifiers);
        self.idle();
    }
    fn release_key(&mut self, key: Key, modifiers: Modifiers) {
        self.run(vec![Event::Key {
            key,
            physical_key: Some(key),
            pressed: false,
            repeat: false,
            modifiers,
        }]);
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

impl Window {
    fn press_text(&mut self, item: &str) {
        let point = label(&self.idle(), item).center();
        self.click(point.x, point.y);
    }
    async fn settle(&mut self, key: &str) {
        tokio::time::timeout(Duration::from_secs(6), async {
            self.idle();
            for _ in 0..100 {
                if !self.state.busy(key) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(6)).await;
                self.idle();
            }
        })
        .await
        .expect("页面未按时完成");
        assert!(!self.state.busy(key), "任务未完成：{key}");
        assert!(
            self.state.error(key).is_none(),
            "{key}：{:?}",
            self.state.error(key)
        );
    }
}

#[tokio::test]
async fn preview_search_and_tutorial_land_in_backups_and_refresh_latest() {
    let mut w = Window::open();
    w.idle();
    w.key(Key::K, Modifiers::COMMAND);
    w.run(vec![Event::Text("备份".into())]);
    let result = w.idle();
    assert!(texts(&result).iter().any(|(s, _)| s == "配置备份"));
    w.key(Key::Enter, Modifiers::NONE);
    assert_eq!(
        (w.state.page, w.state.tab, w.state.extensions.tab),
        (Page::Settings, 1, 5)
    );
    w.state.goto(Page::Providers);
    w.state.tutorial = true;
    w.state.guide = 1;
    w.press_text("前往页面");
    assert!(!w.state.tutorial);
    assert_eq!(
        (w.state.page, w.state.tab, w.state.extensions.tab),
        (Page::Settings, 1, 5)
    );
    w.state.launch.demo = false;
    w.state.goto(Page::Providers);
    w.idle();
    let next = |n| {
        json!({"id":format!("sample{n}"),"appType":"codex",
        "createdAt":"2026-12-27T10:00:00Z","reason":"写入供应商配置","files":[]})
    };
    let go = |window: &mut Window| {
        window.state.extensions.tab = 5;
        window.state.go_tab(Page::Settings, 1);
    };
    for i in 1..=7 {
        w.state.core.db.add_backup(&next(i)).unwrap();
    }
    go(&mut w);
    w.settle(extensions::BACKUPS).await;
    assert_eq!(arr(&w.state.data(extensions::BACKUPS)).len(), 7);
    let buttons = texts(&w.idle())
        .into_iter()
        .filter(|(name, rect)| name == "恢复" && rect.bottom() <= 760.)
        .collect::<Vec<_>>();
    assert!(
        buttons.len() >= 5,
        "默认窗口应至少显示五个备份操作，实际为 {buttons:?}"
    );
    assert!(buttons.iter().all(|(_, r)| r.right() < 1140.));
    w.state.goto(Page::Providers);
    w.idle();
    w.state.core.db.add_backup(&next(8)).unwrap();
    go(&mut w);
    w.settle(extensions::BACKUPS).await;
    assert_eq!(w.state.data(extensions::BACKUPS)[0]["id"], "sample8");
    w.state.core.close().await;
}

#[tokio::test]
async fn preview_full_retained_log_window_filter_and_refresh() {
    let mut w = Window::open();
    w.state.launch.demo = false;
    for index in 0..147 {
        let status = if index == 4 { 502 } else { 200 };
        w.state
            .core
            .db
            .add_log(
                &json!({"appType":"codex","statusCode":status,
            "model":format!("样本{index}"),"id":format!("test-{index}")}),
                None,
            )
            .unwrap();
    }
    w.state.go_tab(Page::Proxy, 5);
    w.settle("logs").await;
    assert_eq!(arr(&w.state.data("logs")["items"]).len(), 147);
    w.press_text("失败或断流");
    let screen = texts(&w.idle());
    assert!(
        screen.iter().any(|(t, _)| t == "样本4"),
        "第 143 条失败应能从界面检索"
    );
    assert!(!screen.iter().any(|(t, _)| t == "样本146"));
    w.state.last_poll = Instant::now() - Duration::from_secs(5);
    w.settle("logs").await;
    assert_eq!(arr(&w.state.data("logs")["items"]).len(), 147);
    assert!(texts(&w.idle()).iter().any(|(t, _)| t == "样本4"));
    w.state.core.close().await;
}

#[tokio::test]
async fn preview_demo_providers_and_image_prerequisites_are_consistent() {
    let mut w = Window::open();
    for (client, models) in [("claude", "demo3"), ("codex", "demo1"), ("gemini", "demo4")] {
        w.state.client = client.to_string();
        w.state.request(
            "预览差异",
            "GET",
            &format!("/api/providers/{models}/preview-diff"),
            json!({}),
        );
        w.settle("预览差异").await;
        let value = w.state.data("预览差异");
        assert!(!arr(&value["files"]).is_empty(), "{client}");
        assert!(!value.to_string().contains("demo-preview-placeholder"));
    }
    w.state.reload("providers", "/api/providers");
    assert_eq!(arr(&w.state.data("providers")).len(), 4);
    w.state.extensions.tab = 4;
    w.state.go_tab(Page::Settings, 1);
    w.settle("扩展.生图").await;
    let screen = texts(&w.idle());
    assert!(screen.iter().any(|(t, _)| t.contains("示例对话线路")));
    assert!(!screen.iter().any(|(t, _)| t.contains("激活 Codex")));
    assert!(w.state.core.db.providers(None).unwrap().is_empty());
    assert!(!w.state.core.home.join(".codex/config.toml").exists());
    w.state.core.close().await;
}

#[tokio::test]
async fn preview_new_users_see_creation_and_safe_next_steps_first() {
    let mut w = Window::open();
    w.state.put("providers", json!([]));
    let frame = w.idle();
    assert!(label(&frame, "为 Codex 添加第一条线路").bottom() < 608.);
    assert!(!texts(&frame).iter().any(|(v, _)| v == "500K"));
    let sample = json!({"id":"new-local","appType":"codex","name":"本地新线路","model":"test-alpha","isCurrent":false});
    w.state.put("providers", json!([sample]));
    w.state.providers.saved(&sample);
    let frame = w.idle();
    let preview = label(&frame, "预览配置");
    assert!(preview.bottom() < 684.);
    let activate = label(&frame, "切换启用");
    assert!(activate.bottom() < 684.);
    w.click(activate.center().x, activate.center().y);
    assert_eq!(
        w.state.modal.as_ref().unwrap().query.path,
        "/api/providers/new-local/activate"
    );
    assert!(!w.state.core.home.join(".codex/config.toml").exists());
    w.state.core.close().await;
}

#[tokio::test]
async fn preview_compact_route_has_actions_and_presets_use_vertical_space() {
    let mut w = Window::open();
    w.state.put("路由.列表",json!([{"id":"row","sourceClient":"claude","enabled":true,"sourceModel":"alternate-test","targetProviderId":"demo1","targetModel":"gpt-6.3-astra"}]));
    w.state.go_tab(Page::Proxy, 2);
    for width in [1140., 920., 900., 870., 810., 760., 720., 670., 590., 1800.] {
        w.size = vec2(width, 940.);
        let frame = w.idle();
        let refresh = label(&frame, "刷新");
        assert!(
            refresh.height() < 23. && refresh.right() <= width - 10.,
            "刷新按钮折行或越界 {width}: {refresh:?}"
        );
        assert!(label(&frame, "编辑").right() < label(&frame, "删除").left());
        for name in ["编辑", "删除"] {
            let button = label(&frame, name);
            assert!(
                button.right() <= width && button.left() > 180.,
                "{width} · {name}: {button:?}"
            );
        }
    }
    w.size = vec2(1140., 760.);
    w.state.put("路由.列表",json!([{"id":"row","sourceClient":"claude","enabled":true,"sourceModel":"alternate-test","targetProviderId":"demo2","targetModel":"gpt-6.3-astra"}]));
    assert!(
        texts(&w.idle())
            .iter()
            .any(|(t, _)| t.contains("非当前 · Pro 500"))
    );
    w.state.put(
        "扩展.提示词",
        json!([{"appType":"claude","name":"预设一","id":"preset1","content":"示例一"},
        {"appType":"codex","name":"预设二","id":"preset2","content":"示例二"}]),
    );
    w.state.extensions.tab = 1;
    w.state.go_tab(Page::Settings, 1);
    let frame = w.idle();
    assert!(label(&frame, "预设二").bottom() < 480.);
    w.press_text("预设二");
    assert!(texts(&w.idle()).iter().any(|(t, _)| t == "示例二"));
    w.state.core.close().await;
}

#[tokio::test]
async fn preview_scaled_header_never_overlaps_fixed_controls() {
    let mut w = Window::open();
    for auth in [
        json!({"authenticated":false}),
        json!({"authenticated":true,"account":{"username":"模拟用户名字非常长以测试自适应","balance":1234567890}}),
    ] {
        w.state.put("auth", auth);
        for width in [
            630., 720., 760., 790., 825., 870., 902., 920., 975., 1040., 1089., 1140., 1400.,
        ] {
            w.size = vec2(width, 640.);
            w.state.put("fast", json!({"speedMode":"ultrafast"}));
            let frame = w.idle();
            let right = width
                - if cfg!(target_os = "windows") {
                    108.
                } else {
                    0.
                }
                - if width < 1089. { 94. } else { 140. };
            for (t, r) in texts(&frame) {
                if r.bottom() <= 49. && r.left() >= 182. && !t.is_empty() && !t.ends_with("+K") {
                    assert!(
                        r.right() <= right + 3.,
                        "宽度 {width} 顶部控件越界：{t} {r:?} 可用至 {right}"
                    );
                }
            }
        }
    }
    w.state.core.close().await;
}

#[tokio::test]
async fn zoomed_backups_keep_both_actions_and_filter_by_the_displayed_title() {
    let mut w = Window::open();
    w.state.extensions.tab = 5;
    w.state.go_tab(Page::Settings, 1);
    let rows=(0..51).map(|n|json!({"id":format!("older-{n:06}"),"reason":if n==0 {"Disable proxy takeover"}else{"Apply prompt preset"},
        "appType":if n==0 {"codex"}else{"claude"},"createdAt":"2026-12-27T10:00:00Z","files":[]})).collect::<Vec<_>>();
    w.state.put(extensions::BACKUPS, json!(rows));
    for width in [
        1140., 920., 812., 760., 713., 672., 632., 600., 570., 500., 449.,
    ] {
        w.size = vec2(width, 938.);
        let view = w.idle();
        let buttons = texts(&view)
            .into_iter()
            .filter(|(name, rect)| name == "恢复" && rect.bottom() < 938.)
            .collect::<Vec<_>>();
        assert!(buttons.len() >= 2, "{width} 没有保留恢复入口 {buttons:?}");
        for (_, r) in buttons {
            assert!(
                r.right() <= width - 8. && r.height() < 28.,
                "{width}：操作越界或折行 {r:?}"
            );
        }
        let filter = label(&view, "全部客户端");
        assert!(filter.right() < width - 8., "{width}：筛选器越界");
        assert!(texts(&view).iter().any(|(s, _)| s.contains("#000001")));
        assert!(texts(&view).iter().any(|(s, _)| s.contains("#000002")));
    }
    w.size = vec2(1140., 760.);
    w.press_text("搜索名称、编号或文件名");
    w.run(vec![Event::Text("解除代理接管前".into())]);
    let screen = w.idle();
    assert_eq!(
        texts(&screen).iter().filter(|(s, _)| s == "恢复").count(),
        1
    );
    assert!(label(&screen, "解除代理接管前").right() <= 1140.);
    w.run(vec![Event::Text("不存在".into())]);
    assert!(label(&w.idle(), "没有符合筛选的备份").right() <= 1140.);
    w.press_text("清除筛选");
    assert!(texts(&w.idle()).iter().any(|(s, _)| s.contains("#000002")));
    w.state.core.close().await;
}

#[tokio::test]
async fn demo_image_group_opens_the_same_configuration_and_mcp_save_stays_in_view() {
    let mut w = Window::open();
    w.state.goto(Page::Groups);
    w.press_text("生图适配");
    let screen = w.idle();
    assert!(label(&screen, "生图-image").bottom() < 700.);
    w.press_text("配置原生生图");
    assert_eq!(w.state.extensions.tab, 4);
    w.settle("扩展.生图").await;
    assert!(
        texts(&w.idle())
            .iter()
            .any(|(t, _)| t.contains("生图-image · #32"))
    );
    w.state.goto(Page::Assistant);
    w.settle("助手.状态").await;
    w.press_text("配置 Claude + 跨协议路由");
    let text = texts(&w.idle());
    assert!(
        text.iter()
            .any(|(label, _)| label.contains("仅改动 Claude") && !label.contains("Codex"))
    );
    w.state.goto(Page::Settings);
    w.settle("扩展.MCP").await;
    w.press_text("添加服务器");
    for size in [
        vec2(1140., 760.),
        vec2(760., 506.),
        vec2(670., 448.),
        vec2(570., 380.),
    ] {
        w.size = size;
        let modal = w.idle();
        assert!(label(&modal, "保存配置").bottom() < size.y - 5.);
        assert!(label(&modal, "取消").bottom() < size.y - 5.);
    }
    w.press_text("取消");
    w.state.core.close().await;
}

#[tokio::test]
async fn preview_same_model_review_only_applies_after_confirm_and_preserves_cancel() {
    let mut w = Window::open();
    w.state.put("路由.列表", json!([]));
    w.state.go_tab(Page::Proxy, 2);
    w.press_text("一键填充全部跨协议路由");
    for size in [
        vec2(1140., 760.),
        vec2(760., 507.),
        vec2(630., 435.),
        vec2(544., 365.),
    ] {
        w.size = size;
        let frame = w.idle();
        assert!(label(&frame, "确认同名模型的目标线路").top() > 0.);
        assert!(
            texts(&frame)
                .iter()
                .any(|(t, _)| t.starts_with("推荐：Only Astra"))
        );
        let apply = label(&frame, "确认填充");
        assert!(
            apply.bottom() < size.y && apply.right() < size.x,
            "{size:?}: {apply:?}"
        );
    }
    w.press_text("取消");
    assert!(!texts(&w.idle()).iter().any(|(t, _)| t == "确认填充"));
    assert_eq!(w.state.core.db.get("modelRoutes").unwrap(), json!([]));
    assert!(!w.state.core.home.join(".codex").exists());
    w.state.core.close().await;
}

#[tokio::test]
async fn manual_candidate_picker_commits_selected_target_from_the_native_window() {
    let mut w = Window::open();
    w.state.launch.demo = false;
    let db = w.state.core.db.clone();
    let create = |name: &str, port: u16, priority: u32| {
        db.create_provider(&json!({"appType":"codex","protocol":"openai-responses","baseUrl":format!("http://127.0.0.1:{port}/v1"),"name":name,"model":"lab-alpha","apiKey":"test-entry-local","priority":priority})).unwrap()
    };
    let a = create("一号", 48501, 100);
    let b = create("二号", 48502, 5);
    db.set_current("codex", s(&a, "id")).unwrap();
    w.state.invalidate("providers");
    w.state.invalidate("status");
    w.state.invalidate("路由.列表");
    w.state.go_tab(Page::Proxy, 2);
    for key in ["providers", "status", "路由.列表"] {
        w.settle(key).await;
    }
    w.press_text("一键填充全部跨协议路由");
    let find_option = |w: &mut Window, title: &str| {
        let (label, rect) = texts(&w.idle())
            .into_iter()
            .find(|(t, _)| t.starts_with(title) && t.contains("优先级"))
            .expect("未在原生弹窗找到候选分组");
        assert!(rect.bottom() < w.size.y && !label.contains("test-entry-local"));
        w.click(rect.center().x, rect.center().y);
    };
    find_option(&mut w, "一号");
    find_option(&mut w, "二号");
    assert!(
        texts(&w.idle())
            .iter()
            .any(|(t, _)| t.starts_with("二号") && t.contains("优先级"))
    );
    assert_eq!(db.get("modelRoutes").unwrap(), json!([]));
    w.press_text("确认填充");
    w.settle("路由.自动生成").await;
    // 写入和刷新是不同的异步请求，等界面取得实际列表再断言。
    w.settle("路由.列表").await;
    let rules = db.get("modelRoutes").unwrap();
    assert_eq!(rules[0]["targetProviderId"], b["id"]);
    assert_eq!(db.current("codex").unwrap().unwrap()["id"], a["id"]);
    assert_eq!(rules[0]["sourceClient"], "claude");
    assert_eq!(rules[0]["sourceModel"], "lab-alpha");
    assert!(
        texts(&w.idle())
            .iter()
            .any(|(t, _)| t.contains("非当前 · 二号"))
    );
    w.state.core.close().await;
}

#[tokio::test]
async fn unsynced_model_is_explicit_and_keeps_local_file_until_confirmation() {
    let mut w = Window::open();
    w.state.launch.demo = false;
    let core = w.state.core.clone();
    let row = core.db.create_provider(&json!({"appType":"codex","protocol":"openai-responses","baseUrl":"http://127.0.0.1:47922/v1",
        "name":"测试线路","apiKey":"native-only-placeholder","model":"lab-alpha","availableModels":["lab-alpha","lab-gamma"]})).unwrap();
    let id = s(&row, "id");
    core.call(
        "POST",
        &format!("/api/providers/{id}/activate"),
        json!({"applyToSystem":true}),
    )
    .await
    .unwrap();
    let saved = core
        .db
        .update_provider(id, &json!({"model":"lab-gamma"}))
        .unwrap();
    w.state.client = "codex".to_string();
    w.state.providers.saved(&saved);
    for k in ["providers", "status", "overview"] {
        w.state.invalidate(k);
    }
    w.state.goto(Page::Providers);
    for k in ["providers", "status", "overview"] {
        w.settle(k).await;
    }
    let f = core.home.join(".codex/config.toml");
    let original = std::fs::read_to_string(&f).unwrap();
    // 等待保存后滚动到操作栏的动画结束，再给链接发按下和松开事件。
    for _ in 0..18 {
        w.idle();
    }
    let pos = label(&w.idle(), "稍后处理").center();
    assert!(
        pos.y > 56. && pos.y < w.size.y,
        "收起按钮应在可视区域内 {pos:?}"
    );
    w.click(pos.x, pos.y);
    assert!(
        !texts(&w.idle()).iter().any(|(v, _)| v == "稍后处理"),
        "点击后仍有保存提示，坐标 {pos:?}，交互层 {:?}",
        w.state.ctx.layer_id_at(pos)
    );
    let has_notice = |w: &mut Window| {
        texts(&w.idle())
            .iter()
            .any(|(t, _)| t.contains("客户端文件：lab-alpha") && t.contains("同步后：lab-gamma"))
    };
    assert!(has_notice(&mut w));
    w.press_text("同步到客户端");
    assert!(w.state.modal.is_some());
    w.press_text("取消");
    assert!(w.state.modal.is_none());
    assert_eq!(original, std::fs::read_to_string(&f).unwrap());
    w.press_text("同步到客户端");
    w.press_text("确认");
    for k in ["启用服务", "providers", "overview"] {
        w.settle(k).await;
    }
    assert!(!has_notice(&mut w));
    assert!(std::fs::read_to_string(f).unwrap().contains("lab-gamma"));
    core.close().await;
}

#[test]
fn file_status_does_not_claim_downstream_receipt() {
    let mut v =
        json!({"statusCode":200,"inference":false,"fileAction":"list","outcome":"completed"});
    assert_eq!(proxy::status(&v), ("代理已读完", true));
    v["statusCode"] = json!(499);
    v["outcome"] = json!("cancelled");
    assert_eq!(proxy::status(&v), ("已取消", false));
    assert_eq!(
        proxy::status(&json!({"statusCode":200,"inference":true,"outcome":"completed"})),
        ("完成", true)
    );
}

#[tokio::test]
async fn thread_copy_controls_confirm_and_clear_sensitive_preview_on_navigation() {
    let mut w = Window::open();
    w.state.go_tab(Page::Usage, 1);
    w.idle();
    w.state.usage.threads.open = true;
    w.state.put("对话列表",json!({"target":"openai","items":[{"ticket":crate::id(),"title":"回归检查","updatedAt":1711111111,"busy":false,"shortId":"01234567"}]}));
    for width in [1140., 920.] {
        w.size.x = width;
        let output = w.idle();
        let a = label(&output, "接续对话");
        let b = label(&output, "仅文字");
        assert!(
            a.right() < width
                && a.left() > b.right()
                && b.left() > label(&output, "回归检查").right()
        );
        assert!(a.bottom() < w.size.y);
    }
    w.press_text("接续对话");
    let popup = w.state.modal.take().expect("接续需要确认");
    assert!(popup.body.contains("官方订阅"));
    assert_eq!(popup.query.path, "/api/desktop/accounts/continue");
    assert!(!w.state.busy("接续对话"));
    w.idle();
    w.press_text("仅文字");
    assert_eq!(
        w.state.modal.take().unwrap().query.path,
        "/api/desktop/accounts/transcript"
    );
    w.state
        .put("文字预览", json!({"text":"界面专用文字","partial":false}));
    assert!(texts(&w.idle()).iter().any(|(s, _)| s == "界面专用文字"));
    w.state.go_tab(Page::Usage, 2);
    assert!(w.state.data("文字预览").is_null() && w.state.data("对话列表").is_null());
    w.state.core.close().await;
}

#[tokio::test]
async fn thread_entry_never_opens_history_and_identifies_the_actual_selected_row() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    let entry = texts(&w.idle())
        .into_iter()
        .find(|(text, _)| text.trim() == "接续 Codex 对话")
        .expect("供应商首屏应有接续入口")
        .1;
    assert!(entry.right() < w.size.x && entry.bottom() < w.size.y);
    w.click(entry.center().x, entry.center().y);
    assert_eq!((w.state.page, w.state.tab), (Page::Usage, 1));
    assert!(!w.state.usage.threads.open && w.state.data("对话列表").is_null());
    assert!(
        texts(&w.idle())
            .iter()
            .any(|(s, _)| s.contains("演示模式不读取"))
    );
    let title = format!("{}核对结尾", "同名".repeat(34));
    w.state.usage.threads.open = true;
    w.state.put("对话列表", json!({"target":"custom","items":[
        {"ticket":"qa-one","title":title,"shortId":"aaaabbbb","updatedAt":1711111111,"busy":false},
        {"ticket":"qa-two","title":title,"shortId":"ccccdddd","updatedAt":1711111111,"busy":false}
    ]}));
    for (action, path) in [("接续对话", "continue"), ("仅文字", "transcript")] {
        let labels = texts(&w.idle());
        let buttons: Vec<_> = labels.iter().filter(|(s, _)| s == action).collect();
        assert_eq!(buttons.len(), 2);
        let target = buttons[1].1;
        assert!(target.right() < w.size.x && target.bottom() < w.size.y);
        w.click(target.center().x, target.center().y);
        let modal = w.state.modal.take().expect("两种操作都必须先核对");
        assert!(modal.body.contains(&title) && modal.body.contains("短 ID ccccdddd"));
        assert!(modal.body.contains("目标：当前 API 供应商") && !modal.body.contains("aaaabbbb"));
        assert!(modal.query.path.ends_with(path));
        assert_eq!(modal.query.params["ticket"], "qa-two");
        assert!(!w.state.busy("接续对话") && !w.state.busy("文字预览"));
        w.idle();
    }
    w.state.core.close().await;
}

#[tokio::test]
async fn thread_preview_and_branch_receipt_never_cross_between_similar_titles() {
    let prefix = "针对跨端切换后的工作区设置，核对所有配置的版本、路径、分组和恢复办法，然后按照用户要求保存最终报告：测试项目";
    for size in [vec2(920., 620.), vec2(1140., 760.)] {
        let mut w = Window::open();
        w.size = size;
        w.state.go_tab(Page::Usage, 1);
        w.idle();
        w.state.usage.threads.open = true;
        w.state.put("对话列表", json!({"target":"openai","items":[
            {"ticket":"qa-a","title":format!("{prefix}甲"),"shortId":"a1b2c3d4","updatedAt":1798355000},
            {"ticket":"qa-b","title":format!("{prefix}乙"),"shortId":"b1c2d3e4","updatedAt":1798354000}
        ]}));
        // 走真实行选择和确认框；截下待提交操作，注入合成回包，不启动 Codex 或访问剪贴板。
        for preview in [true, false, true] {
            let (action, index, ticket, short_id, suffix) = if preview {
                ("仅文字", 0, "qa-a", "a1b2c3d4", "测试项目甲")
            } else {
                ("接续对话", 1, "qa-b", "b1c2d3e4", "测试项目乙")
            };
            let visible = texts(&w.idle());
            let target = visible
                .iter()
                .filter(|(text, _)| text == action)
                .nth(index)
                .unwrap_or_else(|| {
                    let rows: Vec<_> = visible
                        .iter()
                        .filter(|(text, _)| {
                            text.contains("短 ID") || text == "仅文字" || text == "接续对话"
                        })
                        .collect();
                    panic!("{size:?} · 找不到{action}第 {} 行：{rows:?}", index + 1)
                })
                .1;
            assert!(
                target.bottom() < size.y,
                "{size:?} · {action}超出窗口：{target:?}"
            );
            w.click(target.center().x, target.center().y);
            let modal = w.state.modal.take().expect("缺少对话核对框");
            assert_eq!(modal.query.params["ticket"], ticket);
            assert!(modal.body.contains(short_id) && modal.body.contains(suffix));
            assert!(modal.body.contains("目标：官方订阅"));
            assert!(w.state.data("文字预览").is_null() && w.state.data("接续对话").is_null());
            if preview {
                w.state.put(
                    "文字预览",
                    json!({"text":"合成甲的可见文字","partial":false}),
                );
            } else {
                w.state.put(
                    "接续对话",
                    json!({"id":"77778888-7777-4444-8111-000000000011","existing":false}),
                );
            }
            let frame = texts(&w.idle());
            assert!(
                frame
                    .iter()
                    .any(|(s, _)| s.contains(short_id) && s.contains(suffix))
            );
            assert_eq!(frame.iter().any(|(s, _)| s == "复制新对话链接"), !preview);
            assert_eq!(frame.iter().any(|(s, _)| s == "复制文字"), preview);
            assert_eq!(
                frame.iter().any(|(s, _)| s.contains("合成甲的可见文字")),
                preview
            );
        }
        w.state.core.close().await;
    }
}

#[tokio::test]
async fn thread_filter_removes_preview_and_blocks_indistinguishable_rows() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.state.go_tab(Page::Usage, 1);
    w.idle();
    w.state.usage.threads.open = true;
    w.state.put("对话列表", json!({"target":"openai","items":[
        {"ticket":"qa-a","title":"未命名对话 · aabbccdd","shortId":"aabbccdd","updatedAt":1711111111},
        {"ticket":"qa-b","title":"","shortId":"aabbccdd","updatedAt":1711111111},
        {"ticket":"qa-c","title":"正在进行","shortId":"1234abcd","updatedAt":1711111112,"busy":true}
    ]}));
    let labels = texts(&w.idle());
    assert!(
        labels
            .iter()
            .any(|(s, _)| s.contains("同名且短 ID 和时间相同"))
    );
    assert!(
        !labels
            .iter()
            .any(|(s, _)| matches!(s.as_str(), "接续对话" | "仅文字"))
    );
    w.state.put(
        "文字预览",
        json!({"text":"仅本机合成的旧文字","partial":false}),
    );
    w.press_text("标题、Codex 对话链接或完整 ID");
    w.run(vec![Event::Paste("codex://threads/无效".into())]);
    let edited = texts(&w.idle());
    assert!(edited.iter().any(|(s, _)| s.contains("链接或 ID 格式不对")));
    assert!(w.state.data("文字预览").is_null() && w.state.data("对话列表").is_null());
    assert!(!edited.iter().any(|(s, _)| s.contains("仅本机合成的旧文字")));
    w.key(Key::Enter, Modifiers::NONE);
    assert!(!w.state.busy("对话列表"));
    w.press_text("收起");
    assert!(!w.state.usage.threads.open);
    w.state.core.close().await;
}

#[tokio::test]
async fn thread_compact_width_keeps_long_titles_and_both_actions_in_bounds() {
    let mut w = Window::open();
    let title = format!("{}结尾", "X".repeat(70));
    for width in [920., 736., 614., 520.] {
        w.size = vec2(width, 760.);
        w.state.goto(Page::Providers);
        let header = texts(&w.idle());
        for name in ["接续 Codex 对话", "跨协议路由"] {
            let rect = header
                .iter()
                .find(|(text, _)| text.trim() == name)
                .unwrap()
                .1;
            assert!(
                rect.right() <= width && rect.left() > 180.,
                "{width} · {name}：{rect:?}"
            );
        }
        w.state.go_tab(Page::Usage, 1);
        w.state.usage.threads.open = true;
        w.state.put("对话列表", json!({"target":"openai","items":[
            {"ticket":"qa-long","title":title,"shortId":"abcd1234","updatedAt":1711111111,"busy":false}
        ]}));
        let frame = w.idle();
        let name = label(&frame, &title);
        for action in ["仅文字", "接续对话", "查询 / 刷新"] {
            assert!(
                texts(&frame).iter().any(|(text, _)| text == action),
                "{width} · 未显示操作：{action}"
            );
        }
        let view = label(&frame, "仅文字");
        let fork = label(&frame, "接续对话");
        for rect in [name, view, fork] {
            assert!(
                rect.left() > 180. && rect.right() <= width && rect.bottom() < w.size.y,
                "{width} · 对话控件位置异常：{rect:?}"
            );
        }
        assert!(!name.intersects(view) && !name.intersects(fork) && !view.intersects(fork));
    }
    w.state.core.close().await;
}

#[tokio::test]
async fn feedback_opens_locally_and_exports_only_the_selected_preview() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.idle();
    w.state.launch.demo = false;
    w.press_text("反馈与建议");
    let frame = w.idle();
    assert!(w.state.feedback_box.visible);
    assert!(texts(&frame).iter().any(|(s, _)| s == "仅本机 · 未发送"));
    assert!(!w.state.core.home.join("Downloads").exists());
    for name in [
        "版本与系统",
        "请求表现",
        "缓存与用量",
        "更新状态",
        "保存草稿",
        "生成脱敏预览",
    ] {
        let r = label(&frame, name);
        assert!(
            r.right() < w.size.x && r.bottom() < w.size.y,
            "控件越界：{name}"
        );
    }
    let field = texts(&frame)
        .into_iter()
        .find(|(label, _)| label.starts_with("例如：切换到官方订阅"))
        .unwrap()
        .1;
    w.click(field.center().x, field.center().y);
    w.run(vec![Event::Text(
        "模拟错误 qa@example.invalid，切线后消息不可见".into(),
    )]);
    w.press_text("版本与系统");
    w.press_text("生成脱敏预览");
    w.settle("反馈.预览").await;
    let frame = w.idle();
    let text = texts(&frame);
    assert!(
        text.iter()
            .any(|(s, _)| s.contains("模拟错误") && s.contains("版本环境"))
    );
    assert!(
        !text
            .iter()
            .any(|(s, _)| s.contains("qa@example.invalid") || s.contains("近期模型请求记录"))
    );
    assert!(!w.state.core.home.join("Downloads").exists());
    // 预览切页后再核对实际按钮，点击不应引发提交。
    w.idle();
    w.press_text("导出 Markdown");
    w.settle("反馈.导出").await;
    let output = w.state.core.home.join("Downloads");
    let files = std::fs::read_dir(output)
        .unwrap()
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 1);
    let md = std::fs::read_to_string(files[0].path()).unwrap();
    assert!(md.contains("模拟错误") && md.contains("版本环境") && !md.contains("example.invalid"));
    let frame = w.idle();
    assert!(texts(&frame).iter().all(|(s, _)| s != "导出 Markdown"));
    w.press_text("返回修改");
    w.idle();
    w.press_text("关闭");
    w.press_text("放弃并关闭");
    assert!(!w.state.feedback_box.visible);
    assert!(w.state.data("反馈.预览").is_null());
    w.state.core.close().await;
}

#[tokio::test]
async fn sidebar_update_entry_keeps_actions_above_network_and_names_the_installer() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.state.go_tab(Page::Settings, 2);
    w.state.put("updates",json!({"status":"available","mode":"nsis","latestVersion":"2.0.6","readyVersion":"2.0.5","error":"测试网络出错","partialBytes":5000000}));
    let frame = w.idle();
    let header = label(&frame, "软件更新");
    assert!(header.top() > 0. && header.top() < w.size.y * 0.55);
    assert!(label(&frame, "发现新版本 v2.0.6").top() < w.size.y);
    assert!(label(&frame, "退出并安装 v2.0.5").bottom() < w.size.y);
    w.press_text("反馈更新问题");
    assert!(w.state.feedback_box.visible);
    assert!(texts(&w.idle()).iter().any(|(s, _)| s == "仅本机 · 未发送"));
    w.state.core.close().await;
}
