//! 合成日志驱动原生控件，核对用量与日志的范围和请求身份。
use super::usage_log::{sample, small_window};
use super::*;

fn failed() -> Value {
    let mut row = sample("target");
    row["createdAt"] = json!("2026-12-29T11:26:24.000Z");
    row["outcome"] = json!("failed");
    row["statusCode"] = json!(429);
    row["error"] = json!("该组每分钟请求数超限，请在 30 秒后重试。");
    row["retryAfterMs"] = json!(30000);
    row
}

fn visible(w: &mut Window, keys: &[&str]) {
    let screen = Rect::from_min_size(Pos2::ZERO, w.size);
    let frame = texts(&w.idle());
    for key in keys {
        assert!(
            frame
                .iter()
                .any(|(s, r)| s.contains(key) && screen.contains_rect(*r)),
            "当前视区缺少「{key}」：{frame:?}"
        );
    }
}

fn absent(w: &mut Window, keys: &[&str]) {
    for (s, _) in texts(&w.idle()) {
        assert!(!keys.iter().any(|key| s.contains(key)), "不应出现：{s}");
    }
}

#[tokio::test]
async fn scope_is_the_intersection_not_a_search_or_a_position() {
    let mut w = small_window().await;
    let mut rows = vec![failed()];
    // 每个对照仅偏离一个条件，另有一条请求名不同但实际模型相同。
    for (field, value) in [
        ("providerId", "原始供应商编号乙"),
        ("conversationTag", "ca11aabb0022"),
        ("upstreamTransport", "websocket"),
        ("effectiveModel", "qa-orchid-other"),
        ("model", "requested"),
    ] {
        let mut other = sample(field);
        other[field] = json!(value);
        if field == "model" {
            other["effectiveModel"] = json!("qa-orchid");
        } else {
            other["outcome"] = json!("failed");
            other["statusCode"] = json!(502);
        }
        rows.push(other);
    }
    let logs = json!({"items":rows,"total":6});
    w.state.put("logs", logs.clone());
    w.state.go_tab(Page::Usage, 2);
    w.press_text("全部会话");
    let clock = time_label(s(&rows[0], "createdAt"));
    w.press_text(&format!("{} · ca11aabb0011", &clock[..11]));
    w.press_text("全部模型");
    w.press_text("qa-orchid");
    w.press_text("全部供应商");
    let first = texts(&w.idle())
        .into_iter()
        .find(|(s, _)| s.starts_with("同名服务 ["))
        .unwrap()
        .0;
    w.press_text(&first);
    w.press_text("全部上游连接");
    w.press_text("HTTP");
    visible(&mut w, &["匹配 2 条 / 最近 6 条"]);
    w.press_text("查看请求日志");
    visible(
        &mut w,
        &[
            "用量范围 2 条 / 最近 6 条",
            "ca11aabb0011",
            "qa-orchid",
            &first,
            "HTTP",
            "共 2 条 · 第 1 / 1 页",
            "返回用量",
            "查看全部日志",
        ],
    );
    absent(&mut w, &["原始供应商编号", "502 ·"]);
    w.press_text("失败或断流");
    visible(
        &mut w,
        &[
            "用量范围 2 条",
            "共 1 条 · 第 1 / 1 页",
            &clock,
            "429 · 失败",
            "每分钟请求数超限",
            "上游建议等待 30.00 s",
        ],
    );
    w.press_text("全部");
    visible(&mut w, &["共 2 条 · 第 1 / 1 页"]);
    w.press_text("返回用量");
    assert!(w.state.page == Page::Usage && w.state.tab == 2);
    visible(&mut w, &["匹配 2 条 / 最近 6 条", "0011"]);
    w.press_text("查看请求日志");
    w.press_text("失败或断流");
    w.key(Key::K, Modifiers::COMMAND);
    w.run(vec![Event::Text("请求日志".into())]);
    w.key(Key::Enter, Modifiers::NONE);
    visible(&mut w, &["共 6 条 · 第 1 / 1 页"]);
    absent(&mut w, &["返回用量", "用量范围"]);
    assert_eq!(*w.state.data("logs"), logs);
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn anonymous_scope_holds_during_paging_and_search_until_explicit_release() {
    let mut w = small_window().await;
    let mut rows: Vec<_> = (0..19)
        .map(|i| {
            let mut row = sample(&format!("row-{i}"));
            row["model"] = json!(format!("model-{i}"));
            if i == 0 {
                row["conversationTag"] = Value::Null;
            } else {
                row["nativeCache"] = json!({"continuity":"anonymous"});
            }
            row
        })
        .collect();
    let mut named = sample("named");
    named["model"] = json!("model-18");
    rows.push(named);
    let mut file = sample("file");
    file["fileAction"] = json!("list");
    rows.push(file);
    w.state.put("logs", json!({"items":rows,"total":21}));
    w.state.go_tab(Page::Usage, 2);
    w.press_text("全部会话");
    w.press_text("未归属（含匿名）");
    w.press_text("查看请求日志");
    visible(
        &mut w,
        &[
            "用量范围 19 条",
            "未归属（含匿名）",
            "共 19 条 · 第 1 / 2 页",
        ],
    );
    w.press_text("下一页");
    visible(&mut w, &["共 19 条 · 第 2 / 2 页", "model-18"]);
    w.press_text("搜索模型、分组、会话、来源或状态码");
    w.run(vec![Event::Text("model-18".into())]);
    visible(&mut w, &["用量范围 19 条", "共 1 条 · 第 1 / 1 页"]);
    w.press_text("文件");
    visible(&mut w, &["没有符合条件的请求", "用量范围 19 条"]);
    w.press_text("查看全部日志");
    visible(
        &mut w,
        &[
            "已解除用量范围",
            "共 21 条 · 第 1 / 2 页",
            "返回用量",
            "搜索模型、分组、会话、来源或状态码",
        ],
    );
    w.press_text("返回用量");
    visible(&mut w, &["匹配 19 条 / 最近 21 条"]);
    w.press_text("清除筛选");
    w.press_text("查看请求日志");
    visible(
        &mut w,
        &[
            "用量范围 20 条 / 最近 21 条",
            "仅模型请求",
            "共 20 条 · 第 1 / 2 页",
        ],
    );
    w.press_text("代理与接管");
    w.press_text("请求日志");
    visible(&mut w, &["共 21 条 · 第 1 / 2 页"]);
    absent(&mut w, &["返回用量", "用量范围"]);
    w.state.core.close().await;
}

#[tokio::test]
async fn stale_scope_never_broadens_or_reveals_hidden_keys() {
    let mut w = Window::open();
    let mut row = sample("private");
    row["providerId"] = json!("private-provider-1234");
    row["providerName"] = json!("private-provider-1234");
    row["conversationTag"] = json!("person@example.invalid");
    let log = json!({"items":[row],"total":1});
    w.state.put("auth", json!({"authenticated":false}));
    w.state.go_tab(Page::Usage, 2);
    w.state.put("logs", log.clone());
    w.press_text("全部供应商");
    w.press_text("供应商已隐藏");
    w.press_text("查看请求日志");
    visible(&mut w, &["用量范围 1 条", "供应商已隐藏"]);
    absent(&mut w, &["private-provider", "@example.invalid"]);
    w.state.put("logs", json!({"items":[],"total":0}));
    visible(&mut w, &["用量范围 0 条", "返回用量"]);
    w.state
        .put("logs", json!({"items":[sample("another")],"total":1}));
    visible(
        &mut w,
        &[
            "用量范围 0 条",
            "没有符合条件的请求",
            "返回用量",
            "查看全部日志",
        ],
    );
    absent(&mut w, &["共 1 条", "qa-orchid", "private-provider"]);
    w.press_text("返回用量");
    visible(&mut w, &["原选项已失效", "匹配 0 条 / 最近 1 条"]);
    w.press_text("查看请求日志");
    absent(&mut w, &["private-provider", "@example.invalid"]);
    w.state.put("logs", log.clone());
    visible(&mut w, &["共 1 条 · 第 1 / 1 页"]);
    w.state
        .put("auth", json!({"authenticated":true,"account":{"id":7}}));
    w.state.put("billing", json!({}));
    visible(&mut w, &["用量范围已失效"]);
    absent(&mut w, &["共 1 条", "qa-orchid", "private-provider"]);
    w.press_text("返回用量");
    visible(&mut w, &["全部供应商"]);
    w.press_text("查看请求日志");
    w.press_text("搜索模型、分组、会话、来源或状态码");
    w.run(vec![Event::Text("旧查询".into())]);
    w.state
        .put("auth", json!({"authenticated":true,"account":{"id":8}}));
    visible(&mut w, &["用量范围已失效"]);
    w.press_text("查看全部日志");
    w.press_text("搜索模型、分组、会话、来源或状态码");
    w.key(Key::Z, Modifiers::COMMAND);
    absent(&mut w, &["旧查询"]);
    w.state.hidden = true;
    w.idle();
    w.state.hidden = false;
    visible(&mut w, &["用量范围已失效"]);
    w.press_text("查看全部日志");
    visible(&mut w, &["共 1 条 · 第 1 / 1 页"]);
    w.state.core.close().await;
}

#[tokio::test]
async fn failed_detail_is_in_view_and_follows_only_the_same_record() {
    let mut w = small_window().await;
    let failure = failed();
    let clock = time_label(s(&failure, "createdAt"));
    let when = format!("{clock}\nca11aabb0011");
    let other = sample("other");
    w.state.go_tab(Page::Usage, 2);
    w.state
        .put("logs", json!({"items":[failure,other],"total":2}));
    for dark in [false, true] {
        w.state.apply_theme(if dark { "dark" } else { "light" });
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
        w.press_text(&when);
        visible(
            &mut w,
            &[
                "本次请求",
                &clock,
                "429 · 失败",
                "每分钟请求数超限",
                "上游建议等待 30.00 s",
                "关闭",
            ],
        );
        if dark {
            w.press_text("关闭");
        } else {
            w.key(Key::Escape, Modifiers::NONE);
        }
        absent(&mut w, &["本次请求", "每分钟请求数超限"]);
        visible(&mut w, &[&when]);
    }
    // 按下和松开之间换位，不应点开同位置的新请求。
    let pos = label(&w.idle(), &when).center();
    for pressed in [true, false] {
        if !pressed {
            w.state
                .put("logs", json!({"items":[other,failure],"total":2}));
        }
        w.run(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]);
    }
    absent(&mut w, &["本次请求"]);
    w.press_text(&when);
    w.state
        .put("logs", json!({"items":[failure,other],"total":2}));
    visible(&mut w, &["本次请求", "429 · 失败", "每分钟请求数超限"]);
    w.state.put(
        "logs",
        json!({"items":[sample("replacement"),other],"total":2}),
    );
    absent(&mut w, &["本次请求", "每分钟请求数超限"]);
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn log_search_uses_only_visible_session_aliases_and_keeps_exact_ties() {
    let mut w = small_window().await;
    let tag = "synthetic-session-not-for-screen@example.invalid";
    let alias = usage::labels::session(tag);
    let suffix = alias.strip_prefix("会话-").unwrap();
    let mut first = sample("a");
    first["conversationTag"] = json!(tag);
    let mut second = first.clone();
    second["id"] = json!("b");
    let mut other = failed();
    other["model"] = json!(format!("model-{suffix}"));
    let mut same_tail = sample("c");
    same_tail["conversationTag"] = json!("de22aabb0011");
    let mut anonymous = sample("d");
    anonymous["conversationTag"] = json!("ba55ba55cc44");
    anonymous["nativeCache"] = json!({"diagnostic":"anonymous"});
    anonymous["providerName"] = json!("qa-person@example.invalid");
    anonymous["phuketGroupName"] = json!("https://private-group.invalid");
    anonymous["model"] = json!("sk-synthetic-hidden-model");
    let logs = json!({"items":[first,other,second,same_tail,anonymous],"total":5});
    w.state.go_tab(Page::Proxy, 5);
    w.state.put("logs", logs.clone());
    w.press_text("用量与转发详情");
    for _ in 0..12 {
        w.idle();
    }
    visible(&mut w, &[&format!("会话  {alias}")]);
    let query = |w: &mut Window, q: &str| {
        w.state.proxy.all_logs(&w.state.ctx);
        w.press_text("搜索模型、分组、会话、来源或状态码");
        w.run(vec![Event::Text(q.to_owned())]);
    };
    for q in [&alias, &suffix.to_uppercase(), &format!("会话  {alias}")] {
        query(&mut w, q);
        visible(&mut w, &["共 2 条 · 第 1 / 1 页"]);
        absent(&mut w, &["429 · 失败", tag]);
        w.press_text("失败或断流");
        visible(&mut w, &["没有符合条件的请求"]);
    }
    query(&mut w, "aabb0011");
    visible(&mut w, &["共 2 条 · 第 1 / 1 页"]);
    for q in ["ca11aabb0011", "de22aabb0011"] {
        query(&mut w, q);
        visible(&mut w, &["共 1 条 · 第 1 / 1 页"]);
    }
    for q in [
        tag,
        "not-for-screen",
        "ba55ba55cc44",
        "qa-person",
        "private-group",
        "hidden-model",
    ] {
        query(&mut w, q);
        visible(&mut w, &["没有符合条件的请求"]);
    }
    query(&mut w, &alias);
    w.state.put("logs", json!({"items":[same_tail],"total":1}));
    visible(&mut w, &["没有符合条件的请求"]);
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[test]
fn session_index_is_reused_per_snapshot_without_holding_raw_logs() {
    let mut sources = usage::labels::Sources::default();
    let logs = Arc::new(json!({"items":(0..1000).map(|n| json!({
        "conversationTag":format!("synthetic-private-tag-{n}"), "model":"qa-orchid"
    })).collect::<Vec<_>>()}));
    let terms = sources.log_terms(&logs);
    assert_eq!(terms.len(), 1000);
    assert!(
        terms
            .iter()
            .all(|term| !term.text.contains("synthetic-private"))
    );
    let buffer = terms.as_ptr();
    assert_eq!(sources.log_terms(&logs).as_ptr(), buffer);
    assert_eq!(Arc::strong_count(&logs), 1);
    let empty = Arc::new(json!({"items":[]}));
    assert!(sources.log_terms(&empty).is_empty());
}
