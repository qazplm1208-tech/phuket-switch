//! 错误条件的键盘修正只走 egui 输入事件，不读取系统剪贴板。
use super::*;

fn replace_query(window: &mut Window, value: &str) {
    window.key(Key::A, Modifiers::COMMAND);
    window.run(vec![Event::Text(value.to_owned())]);
}

#[tokio::test]
async fn invalid_thread_search_keeps_focus_for_keyboard_correction_without_trapping_tab() {
    for size in [vec2(920., 620.), vec2(1140., 760.), vec2(580., 620.)] {
        let mut w = Window::open();
        w.size = size;
        w.state.go_tab(Page::Usage, 1);
        w.idle();
        w.state.usage.threads.open = true;
        w.press_text("标题、Codex 对话链接或完整 ID");
        let field = w.state.ctx.memory(|m| m.focused()).expect("应能进入搜索框");
        for (query, reason) in [
            ("1234abcd", "短 ID 只能用于核对"),
            ("https://example.invalid/wrong", "链接或 ID 格式不对"),
            ("00000000-0000-0000-0000-000000000000", "链接或 ID 格式不对"),
            (&"测".repeat(101), "不超过 100 字"),
        ] {
            replace_query(&mut w, query);
            w.key(Key::Enter, Modifiers::NONE);
            assert_eq!(
                w.state.ctx.memory(|m| m.focused()),
                Some(field),
                "{size:?} · 提交非法条件后应留在输入框：{reason}"
            );
            assert!(texts(&w.idle()).iter().any(|(t, _)| t.contains(reason)));
            assert!(!w.state.cache.contains_key("对话列表"));
            replace_query(&mut w, "改正后的标题");
            let labels = texts(&w.idle());
            assert!(labels.iter().any(|(t, _)| t == "改正后的标题"));
            assert!(!labels.iter().any(|(t, _)| t.contains(reason)));
        }
        replace_query(&mut w, "1234abcd");
        w.key(Key::Tab, Modifiers::NONE);
        assert_ne!(w.state.ctx.memory(|m| m.focused()), Some(field));
        w.press_text("查询 / 刷新");
        assert_eq!(w.state.ctx.memory(|m| m.focused()), Some(field));
        assert!(!w.state.cache.contains_key("对话列表"));
        replace_query(&mut w, "合成标题");
        w.key(Key::Enter, Modifiers::NONE);
        assert!(w.state.cache.contains_key("对话列表"));
        w.state.core.close().await;
    }
}
