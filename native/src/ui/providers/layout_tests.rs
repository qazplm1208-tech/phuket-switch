//! 只用内存窗口和临时工作台点击真实控件。同步停在确认页，不写入用户配置。
use super::*;
use eframe::App;
use egui::{Event, Modifiers, PointerButton};

struct Panel {
    app: Studio,
    size: Vec2,
    frame: eframe::Frame,
    tick: u32,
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
        out.shapes
            .into_iter()
            .filter_map(|s| {
                if let egui::Shape::Text(t) = s.shape {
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
