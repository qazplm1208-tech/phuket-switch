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
        assert!(
            texts(&first)
                .iter()
                .any(|(t, _)| t.starts_with("点击柱形可筛选对应会话。"))
        );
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
        assert!(has(&narrowed, "匹配 1 条 / 最近 2 条"));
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

#[tokio::test]
async fn network_shortcuts_land_at_the_requested_section_without_switching_policy() {
    let mut w = Window::open();
    let raw = json!({"status":"idle","routing":{"config":{"mode":"inherit"},"active":"inherit","reason":"沿用原设置"}});
    let cfg = json!({"config":{"mode":"physical-nic","enabled":false}});
    w.state.put("network", raw.clone());
    w.state.put("网络.直连", cfg.clone());
    for size in [vec2(920., 620.), vec2(1140., 760.)] {
        w.size = size;
        w.state.goto(Page::Proxy);
        w.press_text("→  详细设置");
        assert_eq!((w.state.page, w.state.tab), (Page::Settings, 0));
        let out = w.idle();
        let top = label(&out, "网络直连（绕过代理）");
        let enable = label(&out, "启用绕过代理直连");
        assert!(
            top.top() > 45. && top.top() < 200. && enable.bottom() < size.y,
            "{size:?}，直连标题：{top:?}，开关：{enable:?}"
        );
        assert_eq!(w.state.data("network").as_ref(), &raw);
        assert_eq!(w.state.data("网络.直连").as_ref(), &cfg);
        assert!(w.state.modal.is_none());
        w.key(Key::K, Modifiers::COMMAND);
        w.run(vec![Event::Text("网络优化".into())]);
        w.idle();
        w.key(Key::Enter, Modifiers::NONE);
        let overview = label(&w.idle(), "网络优化");
        assert!(
            overview.top() > 45. && overview.top() < 200.,
            "{size:?} 网络优化应滚动到上方，实际 {overview:?}"
        );
    }
    w.state.core.close().await;
}

#[tokio::test]
async fn catalog_compares_two_suppliers_and_keeps_the_action_visible_when_prices_expand() {
    let mut w = Window::open();
    w.state.goto(Page::Groups);
    for dark in [false, true] {
        w.state.apply_theme(if dark { "dark" } else { "light" });
        for width in [920., 922., 1140.] {
            w.size = vec2(width, 620.);
            w.press_text("全部可用");
            let unfiltered = w.idle();
            let initial = label(&unfiltered, "Only Astra");
            w.press_text("GPT");
            let matched = w.idle();
            let a = label(&matched, "Only Astra");
            let b = label(&matched, "Pro 500");
            assert_eq!(a.top(), initial.top());
            assert_eq!(a.top(), b.top());
            assert!(a.right() < b.left() && has(&matched, "匹配 2 个分组"));
            let controls: Vec<_> = texts(&matched)
                .into_iter()
                .filter(|(name, _)| name == "添加为供应商")
                .collect();
            assert_eq!(controls.len(), 2);
            assert!(
                controls
                    .iter()
                    .all(|(_, r)| r.bottom() < w.size.y && r.right() < w.size.x)
            );
            let trigger = label(&matched, "模型与价格  ·  1 个");
            assert!(trigger.right() < controls[0].1.left());
            w.click(trigger.center().x, trigger.center().y);
            for _ in 0..10 {
                w.idle();
            }
            let expanded = w.idle();
            assert!(has(&expanded, "gpt-6.3-astra"));
            assert_eq!(label(&expanded, "添加为供应商"), controls[0].1);
            w.click(trigger.center().x, trigger.center().y);
            for _ in 0..10 {
                w.idle();
            }
        }
    }
    w.state.core.close().await;
}

#[tokio::test]
async fn anonymous_usage_is_not_clickable_and_empty_filter_can_reset() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.state.go_tab(Page::Usage, 2);
    let out = w.idle();
    assert!(
        texts(&out)
            .iter()
            .any(|(t, _)| t.starts_with("这些请求未标记会话"))
    );
    let chart = label(&out, "缓存命中趋势");
    let ticks = texts(&out)
        .into_iter()
        .find(|(n, r)| n == "50%" && r.top() > chart.bottom())
        .unwrap()
        .1;
    w.click(w.size.x - 50., ticks.center().y);
    assert!(has(&w.idle(), "全部会话"));
    w.press_text("全部上游连接");
    w.press_text("WebSocket");
    let empty = w.idle();
    assert!(has(&empty, "匹配 0 条 / 最近 22 条"));
    assert!(!has(&empty, "缓存命中趋势"));
    assert!(has(&empty, "没有符合筛选条件的请求"));
    assert!(!has(&empty, "首字中位数"));
    assert!(!has(&empty, "暂无代理模型用量"));
    w.press_text("清除筛选");
    assert!(has(&w.idle(), "缓存命中趋势"));
    w.state.core.close().await;
}
