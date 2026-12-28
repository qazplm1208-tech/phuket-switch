//! 经典界面仅在临时工作区内接收 egui 事件，不发起测速或实际写入。
use super::*;

fn has(out: &egui::FullOutput, name: &str) -> bool {
    texts(out).iter().any(|(text, _)| text == name)
}

#[tokio::test]
async fn classic_title_opens_appearance_directly_without_changing_section() {
    let mut w = Window::open();
    w.state.goto(Page::Settings);
    for size in [vec2(920., 620.), vec2(1140., 760.), vec2(1460., 948.)] {
        w.size = size;
        let out = w.idle();
        let entry = label(&out, "外观与壁纸");
        assert!(entry.top() < 105. && entry.right() < size.x);
        assert!(entry.left() > label(&out, "Preferences").right());
        w.click(entry.center().x, entry.center().y);
        assert!(w.state.appearance.is_open());
        assert!(has(&w.idle(), "磨砂玻璃"));
        w.key(Key::Escape, Modifiers::NONE);
        assert!(!w.state.appearance.is_open());
        assert_eq!((w.state.page, w.state.tab), (Page::Settings, 1));
    }
    w.state.core.close().await;
}

#[tokio::test]
async fn idle_network_has_one_diagnosis_path_and_keeps_the_report_when_measured() {
    let mut w = Window::open();
    w.state.go_tab(Page::Settings, 0);
    let routing = json!({"config":{"mode":"inherit"},"active":"inherit","reason":"沿用原设置"});
    w.state
        .put("network", json!({"status":"idle","routing":routing}));
    w.size = vec2(920., 620.);
    let idle = w.idle();
    assert!(label(&idle, "一键诊断").bottom() < w.size.y);
    for name in [
        "待检测",
        "未测",
        "等待检测结果",
        "复制脱敏报告",
        "应用",
        "应用出口",
    ] {
        assert!(!has(&idle, name), "未检测的占位没有收起：{name}");
    }
    assert!(has(&idle, "DNS 预选与连接预热"));
    w.state.put("network",json!({"status":"completed","routing":routing,"report":"本地样例",
        "direct":{"ok":true,"label":"测试直连","api":[{"ok":true,"latencyMs":142},{"ok":true,"latencyMs":36,"reused":true}]},
        "proxy":{"skipped":true,"error":"未配置测试代理"}}));
    w.size = vec2(1140., 940.);
    let ready = w.idle();
    assert!(has(&ready, "复制脱敏报告"));
    assert!(has(&ready, "142 ms") && has(&ready, "36 ms"));
    assert!(has(&ready, "未配置测试代理"));
    let copy = label(&ready, "复制脱敏报告");
    let check = label(&ready, "一键诊断");
    assert!(
        copy.right() < check.left() && (copy.center().y - check.center().y).abs() < 2.,
        "{copy:?} {check:?}"
    );
    w.state.core.close().await;
}

#[tokio::test]
async fn local_usage_chart_filters_and_resets_without_moving() {
    let mut w = Window::open();
    w.state.go_tab(Page::Usage, 2);
    w.state.put("logs", json!({"items":[
        {"id":"a","model":"样例一","appType":"codex","outcome":"completed","inputTokens":40,"cachedTokens":10,"conversationTag":"会话甲","attempts":1,"statusCode":200},
        {"id":"b","model":"样例二","appType":"codex","outcome":"completed","inputTokens":40,"cachedTokens":30,"conversationTag":"会话乙","attempts":1,"statusCode":200}
    ],"total":2}));
    for size in [vec2(920., 620.), vec2(1140., 760.), vec2(1460., 948.)] {
        w.size = size;
        let first = w.idle();
        let chart = label(&first, "缓存命中趋势");
        let reset = label(&first, "清除筛选");
        let last = label(&first, "全部上游连接");
        assert!(last.right() < reset.left() && reset.right() < size.x);
        assert!(has(&first, "2 / 2"));
        let ticks = texts(&first)
            .into_iter()
            .find(|(name, r)| name == "50%" && r.top() > chart.bottom())
            .unwrap()
            .1;
        assert!(ticks.bottom() < size.y);
        let x = egui::lerp(ticks.right()..=reset.right(), 0.75);
        w.click(x, ticks.center().y);
        let narrowed = w.idle();
        assert!(has(&narrowed, "1 / 1") && has(&narrowed, "会话甲"));
        assert_eq!(label(&narrowed, "缓存命中趋势").top(), chart.top());
        w.press_text("清除筛选");
        let reset = w.idle();
        assert!(has(&reset, "2 / 2") && has(&reset, "全部会话"));
        assert_eq!(
            label(&reset, "缓存命中趋势").top(),
            chart.top(),
            "清除筛选后不应触发主区拖动：{size:?}"
        );
    }
    w.state.core.close().await;
}

#[test]
fn both_classic_modes_keep_titles_separate_from_links_and_paint_opaque_backgrounds() {
    for dark in [false, true] {
        let ctx = egui::Context::default();
        set_style(&ctx, dark);
        let visual = &ctx.style().visuals;
        assert_eq!(visual.panel_fill, colors(dark).bg);
        assert_eq!(visual.panel_fill.a(), 255);
        assert_eq!(visual.strong_text_color(), colors(dark).text);
        assert_ne!(visual.strong_text_color(), visual.hyperlink_color);
    }
}
