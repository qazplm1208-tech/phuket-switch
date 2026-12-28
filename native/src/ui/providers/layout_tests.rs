//! 只用内存窗口和临时工作台点击真实控件。同步停在确认页，不写入用户配置。
use super::*;
use eframe::App;
use egui::{Event, Modifiers, PointerButton};

#[path = "editor_tests.rs"]
mod editor_tests;

struct Panel {
    app: Studio,
    size: Vec2,
    frame: eframe::Frame,
    tick: u32,
    long_inputs: Vec<Rect>,
    _dir: tempfile::TempDir,
}

impl Panel {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::isolated(dir.path()).unwrap();
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        let app = Studio::new(
            &cc,
            core,
            Launch {
                demo: true,
                isolated: true,
                ..Launch::default()
            },
        );
        Self {
            app,
            size: vec2(920., 620.),
            frame: eframe::Frame::_new_kittest(),
            tick: 0,
            long_inputs: Vec::new(),
            _dir: dir,
        }
    }
    fn render(&mut self, events: Vec<Event>) -> Vec<(String, Rect)> {
        self.tick += 1;
        let raw = egui::RawInput {
            time: Some(self.tick as f64 / 60.),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            events,
            focused: true,
            ..Default::default()
        };
        let ctx = self.app.ctx.clone();
        let out = ctx.run(raw, |ctx| self.app.update(ctx, &mut self.frame));
        self.long_inputs.clear();
        out.shapes
            .into_iter()
            .filter_map(|s| {
                if let egui::Shape::Text(t) = s.shape {
                    if t.galley.text().len() >= 40
                        && t.galley.text().bytes().all(|b| b.is_ascii_digit())
                    {
                        self.long_inputs
                            .push(t.visual_bounding_rect().intersect(s.clip_rect));
                    }
                    Some((
                        t.galley.text().to_string(),
                        Rect::from_min_size(t.pos, t.galley.size()),
                    ))
                } else {
                    None
                }
            })
            .collect()
    }
    fn idle(&mut self) -> Vec<(String, Rect)> {
        self.render(Vec::new());
        self.render(Vec::new())
    }
    fn click(&mut self, label: &str) {
        let pos = target(&self.idle(), label).center();
        assert!(
            Rect::from_min_size(Pos2::ZERO, self.size).contains(pos),
            "控件不在窗口内：{label} {pos:?}"
        );
        self.press_at(pos);
    }
    fn press_at(&mut self, pos: Pos2) {
        for pressed in [true, false] {
            self.render(vec![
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
}

#[tokio::test]
async fn custom_fields_clip_long_numbers_and_compact_actions_stay_visible() {
    let mut w = Panel::new();
    w.click("自定义");
    target(&w.idle(), "自动压缩阈值");
    target(&w.idle(), "单位：tokens");
    w.click("留空跟随模型默认");
    w.render(vec![Event::Text("7".repeat(64))]);
    w.click("留空默认约 90%");
    w.render(vec![Event::Text("6".repeat(60))]);
    for size in [
        vec2(920., 620.),
        vec2(960., 660.),
        vec2(1075., 695.),
        vec2(1140., 760.),
        vec2(1460., 948.),
    ] {
        w.size = size;
        let displayed = w.idle();
        assert_eq!(w.long_inputs.len(), 2);
        for (i, label) in ["自动压缩阈值", "撤销修改"].iter().enumerate() {
            let ink = w.long_inputs[i];
            assert!(
                ink.is_positive() && !ink.intersects(target(&displayed, label)),
                "{size:?} 数字挤到相邻控件：{label} {ink:?}"
            );
        }
        for text in ["保存并同步到 Codex", "撤销修改", "测速", "切换启用"] {
            assert!(
                Rect::from_min_size(Pos2::ZERO, size).contains_rect(target(&displayed, text)),
                "自定义展开后首屏找不到 {text}：{size:?}"
            );
        }
    }
    w.size = vec2(920., 620.);
    w.click("自定义");
    let collapsed = w.idle();
    assert!(w.long_inputs.is_empty() && w.app.providers.context.is_some());
    target(&collapsed, "撤销修改");
    w.click("撤销修改");
    assert!(w.app.providers.context.is_none());
    let before = w.idle();
    w.click("500K");
    let frame = w.idle();
    assert!(!frame.iter().any(|(label, _)| label == "自动压缩阈值"));
    for label in ["500K", "自定义", "切换启用", "测速"] {
        assert!(
            (target(&frame, label).center().y - target(&before, label).center().y).abs() < 0.6,
            "修改普通预设不应移动 {label}"
        );
    }
    target(&frame, "重启后生效");
    let bottom = target(&frame, "切换启用").bottom();
    assert!(bottom <= 620. && target(&frame, "测速").bottom() <= 620.);
    w.click("撤销修改");
    let action = target(&w.idle(), "同步写入");
    let point = action.right_center() + vec2(20., 0.);
    w.press_at(point);
    assert_eq!(w.app.providers.options.as_deref(), Some("demo1"));
    w.press_at(point);
    assert!(w.app.providers.options.is_none());
    assert!(!w.app.core.home.join(".codex/config.toml").exists());
    w.app.core.close().await;
}

#[tokio::test]
async fn presets_do_not_open_fields_or_shift_buttons_and_manual_typing_keeps_focus() {
    let mut w = Panel::new();
    for size in [
        vec2(920., 620.),
        vec2(1000., 680.),
        vec2(1075., 695.),
        vec2(1140., 760.),
        vec2(1460., 948.),
    ] {
        w.size = size;
        let initial = w.idle();
        let row = target(&initial, "切换启用");
        for preset in ["500K", "272K", "1.05M"] {
            w.click(preset);
            let changed = w.idle();
            assert_eq!(target(&changed, "切换启用"), row);
            assert!(!changed.iter().any(|(t, _)| t == "上下文窗口"));
            let undo = target(&changed, "撤销修改");
            let save = target(&changed, "保存并同步到 Codex");
            assert!(undo.right() < save.left() && save.right() < size.x);
            assert!(
                changed
                    .iter()
                    .any(|(t, _)| t.contains("重启") && t.contains("生效"))
            );
        }
        w.click("撤销修改");
    }
    w.size = vec2(920., 620.);
    w.click("自定义");
    w.click("留空跟随模型默认");
    for c in ["4", "8", "00", "00"] {
        w.render(vec![Event::Text(c.to_owned())]);
        w.idle();
    }
    assert_eq!(w.app.providers.context.as_ref().unwrap().0, "480000");
    w.click("自定义");
    w.click("自定义");
    target(&w.idle(), "480000");
    w.click("撤销修改");
    assert!(w.app.providers.context.is_none());
    w.app.core.close().await;
}

#[tokio::test]
async fn preview_close_does_not_move_when_loading_completes_between_press_and_release() {
    let mut w = Panel::new();
    for (size, theme) in [
        (vec2(920., 620.), "light"),
        (vec2(920., 620.), "dark"),
        (vec2(1140., 760.), "light"),
    ] {
        w.size = size;
        w.app.apply_theme(theme);
        w.click("预览");
        assert_eq!(w.app.providers.preview.as_deref(), Some("demo1"));
        w.click("关闭预览");
        assert!(w.app.providers.preview.is_none());
        // 在鼠标按住期间替换异步内容，复现预览刚打开时的加载与重排。
        w.app.providers.preview = Some("demo1".into());
        w.app.cache.entry("预览差异".into()).or_default().busy = true;
        let button = target(&w.idle(), "关闭预览");
        let pos = button.center();
        let buttons = |pressed| {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]
        };
        w.render(buttons(true));
        let names = "长路径片段/".repeat(36);
        let files:Vec<_>=(0..9).map(|n|json!({"path":format!("{names}配置-{n}.toml"),"before":"已隐藏\n".repeat(17),"after":"模拟数据\n".repeat(28)})).collect();
        w.app.put(
            "预览差异",
            json!({"warnings":["仅供本地预览"],"files":files}),
        );
        assert_eq!(
            target(&w.idle(), "关闭预览"),
            button,
            "长路径和滚动正文改变了按钮位置"
        );
        w.render(buttons(false));
        assert!(
            w.app.providers.preview.is_none(),
            "等待结束后第一次松开鼠标应关闭弹窗"
        );
        assert!(w.app.data("预览差异").is_null());
        w.idle();
    }
    assert!(!w.app.core.home.join(".codex/config.toml").exists());
    w.app.core.close().await;
}
fn target(rows: &[(String, Rect)], label: &str) -> Rect {
    rows.iter()
        .find(|(text, _)| text.trim() == label)
        .unwrap_or_else(|| panic!("未显示 {label}"))
        .1
}

#[tokio::test]
async fn compact_first_screen_keeps_source_actions_and_presets_reachable() {
    let mut w = Panel::new();
    for size in [vec2(920., 620.), vec2(1140., 760.), vec2(1520., 920.)] {
        w.size = size;
        let frame = w.idle();
        let bounds = Rect::from_min_size(Pos2::ZERO, size);
        for label in [
            "客户端总览",
            "Claude Code",
            "Codex",
            "GPT Native",
            "Gemini CLI",
            "Antigravity CLI",
            "DeepSeek Harness",
            "跨协议路由",
            "接续 Codex 对话",
            "账号与对话",
            "保存并同步到 Codex",
            "500K",
            "从分组添加",
            "Only Astra",
            "Pro 500",
            "同步写入",
            "切换启用",
        ] {
            let rect = target(&frame, label);
            assert!(
                bounds.contains_rect(rect),
                "{size:?}：{label} 不在首屏 {rect:?}"
            );
        }
        assert_eq!(
            frame.iter().filter(|(text, _)| text == "跟随默认").count(),
            1
        );
        assert!(
            !frame
                .iter()
                .any(|(text, _)| text.contains("model_context_window") || text == "自动压缩阈值")
        );
        for pair in [
            ["500K", "保存并同步到 Codex"],
            ["跨协议路由", "接续 Codex 对话"],
            ["同步写入", "测速"],
        ] {
            assert!(!target(&frame, pair[0]).intersects(target(&frame, pair[1])));
        }
    }
    w.size = vec2(920., 620.);
    w.click("切换启用");
    assert_eq!(
        w.app.modal.as_ref().unwrap().query.path,
        "/api/providers/demo2/activate"
    );
    w.click("取消");
    w.click("Claude Code");
    assert_eq!(w.app.client, "claude");
    assert!(!w.idle().iter().any(|(text, _)| text == "500K"));
    w.app.core.close().await;
}

#[tokio::test]
async fn custom_context_survives_navigation_and_undo_respects_stored_values() {
    let mut w = Panel::new();
    let mut fast = (*w.app.data("fast")).clone();
    fast["codexContextWindow"] = json!(475000);
    fast["codexAutoCompactTokenLimit"] = json!(410000);
    w.app.put("fast", fast.clone());
    let view = w.idle();
    target(&view, "475000");
    target(&view, "410000");
    w.click("500K");
    assert_eq!(
        w.app.providers.context,
        Some(("500000".into(), String::new()))
    );
    w.click("设为 90%");
    assert_eq!(
        w.app.providers.context,
        Some(("500000".into(), "450000".into()))
    );
    w.click("Gemini CLI");
    w.click("Codex");
    target(&w.idle(), "450000");
    w.click("撤销修改");
    assert!(w.app.providers.context.is_none());
    target(&w.idle(), "410000");
    w.click("跟随默认");
    w.click("留空跟随模型默认");
    w.render(vec![Event::Text("480000".into())]);
    w.click("设为 90%");
    w.app.put("settings", json!({"backupBeforeSwitch":false}));
    w.click("保存并同步到 Codex");
    let query = &w.app.modal.as_ref().unwrap().query;
    assert_eq!(query.path, "/api/fast-mode");
    assert_eq!(query.method, "PUT");
    assert_eq!(query.params["applyToCodex"], true);
    fast["codexContextWindow"] = json!(480000);
    fast["codexAutoCompactTokenLimit"] = json!(432000);
    assert_eq!(query.params["config"], fast);
    assert!(!w.app.core.home.join(".codex/config.toml").exists());
    w.app.core.close().await;
}
