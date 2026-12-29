//! 同一份合成请求经过界面判定与正式报告内核。只截获原生绘制结果。
use super::usage_log::{sample, small_window};
use super::*;

fn visible(w: &mut Window, needle: &str) -> Rect {
    let screen = Rect::from_min_size(Pos2::ZERO, w.size);
    texts(&w.idle())
        .into_iter()
        .find(|(text, rect)| text.contains(needle) && screen.contains_rect(*rect))
        .unwrap_or_else(|| panic!("当前视口缺少：{needle}"))
        .1
}

fn missing() -> Value {
    json!({"id":"missing","createdAt":"2026-12-29T11:45:00.000Z","appType":"codex","model":"qa-orchid","inputTokens":1000,"cachedTokens":999})
}

#[tokio::test]
async fn ui_and_report_agree_on_missing_conflicting_and_explicit_terminals() {
    let w = Window::open();
    let mut rows = vec![];
    let mut expected = vec![];
    for status in [
        Value::Null,
        json!(0),
        json!(-1),
        json!(103),
        json!(199),
        json!(600),
        json!(200.5),
        json!("200"),
    ] {
        let mut row = missing();
        row["statusCode"] = status;
        row["outcome"] = json!("completed");
        rows.push(row);
        expected.push("结果未知");
    }
    for (patch, label) in [
        (json!({"error":"   "}), "结果未知"),
        (json!({"outcome":"waiting"}), "结果未知"),
        (json!({"outcome":"failed"}), "失败"),
        (json!({"error":"合成原因"}), "失败"),
        (json!({"statusCode":504}), "失败"),
        (json!({"statusCode":302}), "失败"),
        (json!({"statusCode":200,"attempts":"1"}), "失败"),
        (json!({"statusCode":200,"error":"冲突"}), "失败"),
        (json!({"streamInterrupted":true}), "流中断"),
        (json!({"outcome":"truncated"}), "流中断"),
        (json!({"outcome":"incomplete"}), "未完成"),
        (json!({"outcome":"cancelled"}), "已取消"),
        (json!({"statusCode":499,"streamInterrupted":true}), "已取消"),
        (json!({"statusCode":499,"attempts":0}), "未发送"),
        (json!({"outcome":"not_sent"}), "未发送"),
        (json!({"statusCode":200.0,"attempts":1}), "完成"),
    ] {
        let mut row = missing();
        row.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        rows.push(row);
        expected.push(label);
    }
    let response = w
        .state
        .core
        .call(
            "GET",
            "/api/desktop/report/selection",
            json!({"scope":"filtered","matched":rows.len(),"items":rows}),
        )
        .await
        .unwrap();
    let body = s(&response, "report");
    let cells: Vec<_> = body
        .lines()
        .filter(|line| line.starts_with("| 2026-"))
        .map(|line| line.split('|').nth(6).unwrap())
        .collect();
    assert_eq!(cells.len(), rows.len());
    for (index, (row, expect)) in rows.iter().zip(&expected).enumerate() {
        assert_eq!(usage::outcome(row).label(), *expect);
        assert_eq!(proxy::status(row).0, *expect);
        assert_eq!(usage::cache_pair(row).is_some(), *expect == "完成");
        assert!(cells[index].contains(expect), "第 {index} 条的内核结果不同");
    }
    assert!(!body.contains("合成原因"));
    println!(
        "同一组 {} 条合成记录，界面和正式范围报告的终态一致。",
        rows.len()
    );
    w.state.core.close().await;
}

#[tokio::test]
async fn unknown_stays_visible_but_only_504_is_a_failure_and_zero_is_real() {
    let mut w = small_window().await;
    let mut zero = sample("zero");
    zero["firstTokenMs"] = json!(0);
    zero["latencyMs"] = json!(0);
    zero["cachedTokens"] = json!(0);
    let mut timeout = sample("timeout");
    timeout["statusCode"] = json!(504);
    timeout["outcome"] = json!("failed");
    w.state
        .put("logs", json!({"items":[missing(),zero,timeout],"total":3}));
    w.state.go_tab(Page::Usage, 2);
    for needle in [
        "结果未知 1 条",
        "50.0%",
        "成功 1 · 失败或未完成 1",
        "读取 0 / 输入 100",
        "1 / 1",
    ] {
        visible(&mut w, needle);
    }
    w.press_text("查看请求日志");
    for needle in [
        "结果未知",
        "200 · 完成",
        "首字 0 ms",
        "缓存 0%",
        "全部状态",
        "共 3 条",
    ] {
        visible(&mut w, needle);
    }
    assert!(
        !texts(&w.idle())
            .iter()
            .any(|(s, _)| s == "下一页" || s == "上一页")
    );
    w.press_text("失败或断流");
    visible(&mut w, "共 1 条");
    visible(&mut w, "504 · 失败");
    // 失败列表的记录仍只能是 504；唯一的“结果未知”是固定筛选按钮。
    let frame = w.idle();
    let filters = label(&frame, "失败或断流");
    let unknown: Vec<_> = texts(&frame)
        .into_iter()
        .filter(|(s, _)| s.contains("结果未知"))
        .collect();
    assert_eq!(unknown.len(), 1);
    assert!(unknown[0].1.y_range().intersects(filters.y_range()));
    w.press_text("全部状态");
    w.press_text("命中缓存");
    visible(&mut w, "没有符合条件的请求");
    w.press_text("重置日志筛选");
    visible(&mut w, "用量范围 3 条");
    visible(&mut w, "共 3 条");
    w.press_text("返回用量");
    w.state.put("logs", json!({"items":[missing()],"total":1}));
    visible(&mut w, "结果未知");
    let labels = texts(&w.idle());
    assert!(
        !labels
            .iter()
            .any(|(s, _)| matches!(s.as_str(), "0.0%" | "0%" | "0 / 0" | "缓存命中趋势"))
    );
    assert!(labels.iter().filter(|(s, _)| s == "—").count() >= 2);
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn four_filters_stay_legible_and_the_two_reset_actions_keep_their_own_scope() {
    let mut w = small_window().await;
    let mut a = sample("north");
    a["providerName"] = json!("演示供应商跨区域文字生成专线长名称测试北");
    let mut b = sample("south");
    b["providerName"] = json!("演示供应商跨区域文字生成专线长名称测试南");
    b["providerId"] = json!("内部来源乙");
    b["upstreamTransport"] = json!("websocket");
    b["conversationTag"] = json!("ca11aabb0022");
    w.state.go_tab(Page::Usage, 2);
    w.state.put("logs", json!({"items":[a,b],"total":2}));
    w.press_text("全部模型");
    w.press_text("qa-orchid");
    w.press_text("全部会话");
    let when = time_label(s(&a, "createdAt"));
    w.press_text(&format!("{} · ca11aabb0011", &when[..11]));
    w.press_text("全部供应商");
    w.press_text(s(&a, "providerName"));
    w.press_text("全部上游连接");
    w.press_text("HTTP");
    visible(&mut w, "测试北");
    w.press_text("查看请求日志");
    let title = visible(&mut w, "用量范围 1 条 / 最近 2 条");
    let wire = label(&w.idle(), "HTTP");
    let back = visible(&mut w, "查看全部日志");
    assert!(title.right() < wire.left() && wire.right() < back.left());
    for text in [
        "会话 ca11aabb0011",
        "模型 qa-orchid",
        "供应商 演示供应商跨区域文字生成专线长名称测试北",
    ] {
        let r = visible(&mut w, text);
        assert!(r.top() >= title.bottom(), "范围条件与标题重叠");
    }
    w.press_text("失败或断流");
    visible(&mut w, "没有符合条件的请求");
    w.press_text("全部状态");
    visible(&mut w, "用量范围 1 条");
    w.press_text("查看全部日志");
    visible(&mut w, "已解除用量范围");
    visible(&mut w, "共 2 条");
    w.state.core.close().await;
}

#[tokio::test]
async fn one_pair_remains_clickable_and_zero_is_not_a_tiny_or_unknown_rate() {
    let mut w = small_window().await;
    w.state.go_tab(Page::Usage, 2);
    let mut a = sample("edge");
    a["inputTokens"] = json!(10000000);
    let mut b = sample("other");
    b["cachedTokens"] = Value::Null;
    b["conversationTag"] = json!("ca11aabb0022");
    for (read, rate) in [
        (0, "0%"),
        (1, "<0.01%"),
        (9999999, ">99.99%"),
        (10000000, "100%"),
    ] {
        a["cachedTokens"] = json!(read);
        w.state.put("logs", json!({"items":[a,b],"total":2}));
        let chart = visible(&mut w, "缓存命中趋势");
        let frame = texts(&w.idle());
        let rect = frame
            .into_iter()
            .find(|(v, r)| {
                v == rate
                    && r.left() > chart.right()
                    && (r.center().y - chart.center().y).abs() < 8.
            })
            .unwrap_or_else(|| panic!("单次比例不可见：{rate}"))
            .1;
        w.click(rect.center().x, rect.center().y);
        visible(&mut w, "匹配 1 条 / 最近 2 条");
        w.press_text("清除筛选");
    }
    w.state.core.close().await;
}

#[tokio::test]
async fn reasons_precede_transport_without_duplicate_wait_or_unpaired_badges() {
    let mut w = small_window().await;
    let mut row = sample("failed");
    row["outcome"] = json!("failed");
    row["statusCode"] = json!(429);
    row["retryAfterMs"] = json!(30000);
    row["error"] = json!("该组每分钟请求数超限，请在 30 秒后重试。");
    w.state.go_tab(Page::Proxy, 5);
    w.state.put("logs", json!({"items":[row],"total":1}));
    let reason = visible(&mut w, "每分钟请求数超限");
    let wait = visible(&mut w, "上游建议等待 30.00 s");
    assert!(reason.bottom() < visible(&mut w, "HTTP → HTTP").top() && reason.right() < wait.left());
    assert!(
        !texts(&w.idle())
            .iter()
            .any(|(s, _)| s.contains("30 秒后重试") || s.starts_with("缓存 "))
    );
    row["error"] = json!("连接等待 30 秒后中断。");
    w.state.put("logs", json!({"items":[row],"total":1}));
    visible(&mut w, "连接等待 30 秒后中断。");
    visible(&mut w, "上游建议等待 30.00 s");
    for (input, read, note) in [
        (json!(100), Value::Null, "未上报缓存读取量"),
        (Value::Null, json!(1), "未上报输入量"),
        (json!(0), json!(0), "输入为 0，无法计算命中率"),
        (json!(100), json!(120), "缓存读取量超过输入量"),
    ] {
        let mut r = sample("no-rate");
        r["inputTokens"] = input;
        r["cachedTokens"] = read;
        w.state.put("logs", json!({"items":[r],"total":1}));
        visible(&mut w, note);
        visible(&mut w, "缓存 —");
    }
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn unknown_shortcut_and_search_do_not_broaden_the_usage_scope() {
    let mut w = small_window().await;
    let mut outside = missing();
    outside["model"] = json!("qa-cedar");
    outside["id"] = json!("other");
    let mut failed = sample("failed");
    failed["outcome"] = json!("failed");
    failed["statusCode"] = json!(504);
    failed["providerName"] = json!("未知来源");
    w.state.put(
        "logs",
        json!({"items":[missing(),outside,failed],"total":3}),
    );
    w.state.go_tab(Page::Proxy, 5);
    w.press_text("失败或断流");
    w.state.go_tab(Page::Usage, 2);
    w.press_text("全部模型");
    w.press_text("qa-orchid");
    w.press_text("结果未知 1 条");
    visible(&mut w, "用量范围 2 条 / 最近 3 条");
    visible(&mut w, "共 1 条");
    assert!(
        !texts(&w.idle())
            .iter()
            .any(|(s, _)| s.contains("qa-cedar") || s.contains("504 · 失败"))
    );
    w.press_text("全部状态");
    w.press_text("搜索模型、分组、会话、来源或状态码");
    w.run(vec![Event::Text("未知".into())]);
    visible(&mut w, "共 1 条");
    assert!(
        !texts(&w.idle())
            .iter()
            .any(|(s, _)| s.contains("504 · 失败"))
    );
    w.press_text("返回用量");
    visible(&mut w, "匹配 2 条 / 最近 3 条");
    w.state.go_tab(Page::Proxy, 5);
    visible(&mut w, "504 · 失败");
    visible(&mut w, "共 1 条");
    w.state.core.close().await;
}

#[tokio::test]
async fn signed_out_request_table_shows_critical_values_before_horizontal_scrolling() {
    let mut w = small_window().await;
    let mut row = sample("narrow");
    row["providerName"] = json!("合成的超长分组和供应商名称用于验证窄窗口不会挤走关键数字");
    row["latencyMs"] = json!(1750);
    w.state.put("logs", json!({"items":[row],"total":1}));
    w.state.go_tab(Page::Usage, 2);
    w.idle();
    w.run(vec![
        Event::PointerMoved(pos2(660., 480.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -2400.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        w.idle();
    }
    let frame = texts(&w.idle());
    let screen = Rect::from_min_size(Pos2::ZERO, w.size);
    let x = |name: &str| {
        frame
            .iter()
            .rfind(|(s, r)| s == name && screen.contains_rect(*r))
            .unwrap_or_else(|| panic!("窄窗未显示 {name}"))
            .1
            .center()
            .x
    };
    let values = ["200\n完成", "1.75 s", "103", "50 / 100\n50%"].map(x);
    assert!(values.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(!frame.iter().any(|(s, _)| s == "网站实扣 / 计费档位"));
    println!("未登录小窗，状态、耗时、总词元、配对分母横坐标：{values:?}");
    w.state.core.close().await;
}
