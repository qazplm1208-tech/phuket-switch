//! 普通日志与临时范围之间的隔离。只用内存合成请求驱动原生控件。
use super::usage_log::{sample, small_window};
use super::*;

const SEARCH: &str = "搜索模型、分组、会话、来源或状态码";
// 单条报告已移出折叠区，以仅在展开后可见的会话行核对真实状态。
const DETAIL: &str = "会话  ca11aabb0011";

fn rows() -> Vec<Value> {
    (0..39)
        .map(|i| {
            let mut row = sample(&format!("row-{i}"));
            if i < 36 {
                row["model"] = json!("qa-cedar");
            }
            if [0, 3, 36].contains(&i) {
                row["statusCode"] = json!(if i == 0 { 503 } else { 429 });
                row["outcome"] = json!("failed");
            }
            row
        })
        .collect()
}

fn put(w: &mut Window, items: &[Value]) {
    w.state
        .put("logs", json!({"items":items,"total":items.len()}));
}

fn shown(w: &mut Window, key: &str) -> bool {
    let screen = Rect::from_min_size(Pos2::ZERO, w.size);
    texts(&w.idle())
        .into_iter()
        .any(|(t, r)| t == key && screen.contains_rect(r))
}

fn type_query(w: &mut Window, q: &str) {
    w.press_text(SEARCH);
    w.run(vec![Event::Text(q.to_string())]);
    w.idle();
}

fn open_third(w: &mut Window) {
    w.state.go_tab(Page::Proxy, 5);
    w.press_text("下一页");
    w.press_text("下一页");
    w.press_text("用量与转发详情");
    for _ in 0..12 {
        w.idle();
    }
    assert!(shown(w, DETAIL));
}

fn from_usage(w: &mut Window) {
    w.state.go_tab(Page::Usage, 2);
    w.press_text("查看请求日志");
    assert!(shown(w, "返回用量"));
}

fn ordinary(w: &mut Window) {
    w.state.go_tab(Page::Proxy, 0);
    w.press_text("请求日志");
    for _ in 0..10 {
        w.idle();
    }
    assert!(!shown(w, "返回用量"));
}

#[tokio::test]
async fn temporary_scope_preserves_the_ordinary_page_and_expanded_row() {
    let mut w = small_window().await;
    let data = rows();
    put(&mut w, &data);
    open_third(&mut w);
    from_usage(&mut w);
    assert!(shown(&mut w, "共 39 条 · 第 1 / 3 页"));
    w.press_text("下一页");
    w.press_text("下一页");
    assert!(!shown(&mut w, DETAIL));
    w.press_text("返回用量");
    ordinary(&mut w);
    assert!(shown(&mut w, "共 39 条 · 第 3 / 3 页"));
    assert!(shown(&mut w, DETAIL) && shown(&mut w, "429 · 失败"));
    w.press_text("预览单条报告");
    assert!(w.state.proxy.report.is_some());
    w.key(Key::Escape, Modifiers::NONE);
    assert!(w.state.proxy.report.is_none());
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn ordinary_search_and_status_survive_until_the_user_requests_every_log() {
    let mut w = small_window().await;
    put(&mut w, &rows());
    w.state.go_tab(Page::Proxy, 5);
    type_query(&mut w, "qa-cedar");
    w.press_text("失败或断流");
    assert!(shown(&mut w, "共 2 条"));
    from_usage(&mut w);
    type_query(&mut w, "qa-orchid");
    w.press_text("完成");
    assert!(shown(&mut w, "共 2 条"));
    w.press_text("全部状态");
    assert!(shown(&mut w, "共 3 条"));
    w.press_text("返回用量");
    ordinary(&mut w);
    assert!(shown(&mut w, "共 2 条"));
    assert!(shown(&mut w, "503 · 失败") && shown(&mut w, "429 · 失败"));
    from_usage(&mut w);
    w.press_text("查看全部日志");
    assert!(shown(&mut w, "共 39 条 · 第 1 / 3 页") && shown(&mut w, SEARCH));
    w.press_text("返回用量");
    ordinary(&mut w);
    assert!(shown(&mut w, SEARCH) && shown(&mut w, "共 39 条 · 第 1 / 3 页"));
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn moved_or_removed_rows_and_stale_data_cannot_select_a_neighbor() {
    let mut w = Window::open();
    let initial = rows();
    put(&mut w, &initial);
    open_third(&mut w);
    from_usage(&mut w);
    // 移除前 18 条，展开目标仍在，位置变成第 2 页第一条。
    put(&mut w, &initial[18..]);
    w.idle();
    w.press_text("返回用量");
    ordinary(&mut w);
    assert!(shown(&mut w, "共 21 条 · 第 2 / 2 页") && shown(&mut w, DETAIL));
    from_usage(&mut w);
    let mut changed = initial[18..].to_vec();
    // 原行号、旧编号和时间没有变化，但内容已是另一条。
    changed[18]["statusCode"] = json!(502);
    put(&mut w, &changed);
    w.idle();
    put(&mut w, &initial[18..]);
    w.idle();
    w.press_text("返回用量");
    ordinary(&mut w);
    assert!(shown(&mut w, "429 · 失败") && !shown(&mut w, DETAIL));
    w.press_text("用量与转发详情");
    for _ in 0..10 {
        w.idle();
    }
    assert!(shown(&mut w, DETAIL));
    from_usage(&mut w);
    w.state.cache.get_mut("logs").unwrap().failure = Some(crate::Error::bad("合成读取错误"));
    w.idle();
    w.press_text("返回用量");
    ordinary(&mut w);
    assert!(shown(&mut w, "合成读取错误") && !shown(&mut w, DETAIL));
    put(&mut w, &initial[18..]);
    assert!(!shown(&mut w, DETAIL));
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn search_help_leaves_the_filter_clickable_and_the_editor_focused() {
    let mut w = small_window().await;
    put(&mut w, &rows()[..2]);
    w.state.go_tab(Page::Proxy, 5);
    let input = label(&w.idle(), SEARCH);
    let hover = |w: &mut Window, point| {
        w.run(vec![Event::PointerMoved(point)]);
        w.tick += 72;
        let frame = w.idle();
        let (text, help) = texts(&frame)
            .into_iter()
            .find(|(t, _)| t.contains("短码"))
            .expect("搜索行应有简短示例");
        assert!(
            text.contains('搜')
                && text.contains("502")
                && text.contains("未知")
                && !text.contains('\n')
        );
        assert!(w.state.ctx.memory(|m| {
            !m.layer_ids()
                .any(|id| id.order == egui::Order::Tooltip && m.areas().is_visible(&id))
        }));
        // 提示整行留在预览与刷新之间，不得挤到上下两排。清空按钮前还要留出刷新热区。
        assert!((help.center().y - input.center().y).abs() < 3.);
        assert!(help.left() > label(&frame, "预览脱敏报告").right() + 6.);
        assert!(help.right() < label(&frame, "清空").left() - 50.);
        for name in [
            "代理与接管",
            "跨协议路由",
            "请求日志",
            "失败或断流",
            "文件",
            "结果未知",
        ] {
            assert!(!help.intersects(label(&frame, name)), "不得盖住{name}");
        }
    };
    hover(&mut w, input.center());
    w.press_text("失败或断流");
    assert!(shown(&mut w, "共 1 条"));
    type_query(&mut w, "失");
    let focus = w.state.ctx.memory(|m| m.focused()).expect("搜索框应有焦点");
    w.tick += 12;
    hover(&mut w, input.left_center() + vec2(8., 0.));
    assert_eq!(w.state.ctx.memory(|m| m.focused()), Some(focus));
    w.run(vec![Event::Text("败".into())]);
    assert!(shown(&mut w, "失败") && shown(&mut w, "共 1 条"));
    w.state.core.close().await;
}

#[tokio::test]
async fn search_help_stays_inside_the_toolbar_and_clears_on_blur() {
    let mut w = small_window().await;
    let mut items = rows();
    items[0]["statusCode"] = json!(502);
    put(&mut w, &items[..2]);
    w.state.put("路由.列表", json!([]));
    w.state.go_tab(Page::Proxy, 5);
    let initial = w.idle();
    let input = label(&initial, SEARCH);
    let filter = label(&initial, "失败或断流");
    type_query(&mut w, "502");
    let point = input.center();
    w.run(vec![Event::PointerMoved(point)]);
    w.tick += 72;
    let hovered = w.idle();
    assert_eq!(label(&hovered, "失败或断流"), filter);
    assert!(texts(&hovered).iter().any(|(t, _)| t.contains("短码")));

    // 不移动指针，单独让合成窗口失焦；输入内容和筛选都要保留。
    w.tick += 168;
    let mut raw = egui::RawInput {
        time: Some(w.tick as f64 / 60.),
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, w.size)),
        focused: false,
        events: vec![Event::WindowFocused(false)],
        ..Default::default()
    };
    raw.viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .native_pixels_per_point = w.density;
    let ctx = w.state.ctx.clone();
    let blurred = ctx.run(raw, |ctx| w.state.update(ctx, &mut w.frame));
    assert!(ctx.input(|i| !i.focused && i.pointer.hover_pos() == Some(point)));
    assert!(texts(&blurred).iter().all(|(t, _)| !t.contains("短码")));
    assert_eq!(label(&blurred, "失败或断流"), filter);
    w.press_text("跨协议路由");
    assert_eq!(w.state.tab, 2);
    assert!(texts(&w.idle()).iter().all(|(t, _)| !t.contains("短码")));
    w.press_text("请求日志");
    assert!(shown(&mut w, "502") && shown(&mut w, "共 1 条"));
    w.state.core.close().await;
}

#[tokio::test]
async fn hidden_owner_delete_and_global_entry_forget_the_displaced_search() {
    let mut w = small_window().await;
    let data = rows();
    put(&mut w, &data);
    w.state.put("auth", json!({"authenticated":false}));
    for action in 0..4 {
        w.state.go_tab(Page::Proxy, 5);
        type_query(&mut w, "qa-cedar");
        w.press_text("失败或断流");
        assert!(shown(&mut w, "共 2 条"));
        from_usage(&mut w);
        type_query(&mut w, "qa-orchid");
        match action {
            0 => {
                w.state.hidden = true;
                w.idle();
                w.state.hidden = false;
            }
            1 => {
                w.state
                    .put("auth", json!({"authenticated":true,"account":{"id":42}}));
                w.state.put("billing", json!({}));
            }
            2 => {
                let (tx, rx) = mpsc::channel();
                w.state.log_snapshot.clear_requests = Some(tx);
                w.press_text("清空");
                w.press_text(crate::ui::log_snapshot::CONFIRM);
                let job = rx.try_recv().expect("应明确确认清空全部");
                w.state
                    .tx
                    .send(Reply {
                        key: job.key,
                        path: job.path,
                        generation: job.generation,
                        done: Ok(Value::Null),
                        success: String::new(),
                        refresh: vec![],
                    })
                    .unwrap();
                w.idle();
                // 旧范围须经成功回执失效，再给下一次普通访问提供同样的合成记录。
                put(&mut w, &data);
            }
            _ => {
                w.key(Key::K, Modifiers::COMMAND);
                w.run(vec![Event::Text("请求日志".into())]);
                w.key(Key::Enter, Modifiers::NONE);
            }
        }
        if action < 3 {
            let expected = if action == 2 {
                "本机日志已清空，原用量范围不再适用。"
            } else {
                "用量范围已失效，请返回重新选择。"
            };
            assert!(texts(&w.idle()).iter().any(|(s, _)| s == expected));
            ordinary(&mut w);
        }
        assert!(shown(&mut w, SEARCH) && shown(&mut w, "共 39 条 · 第 1 / 3 页"));
        w.press_text(SEARCH);
        w.key(Key::Z, Modifiers::COMMAND);
        assert!(shown(&mut w, SEARCH));
    }
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn both_visible_source_names_and_colliding_codes_are_searchable() {
    let mut w = small_window().await;
    let mut a = sample("west");
    a["providerName"] = json!("演示同名渠道");
    a["phuketGroupName"] = json!("西岸甲");
    let mut b = sample("east");
    b["providerId"] = json!("原始供应商编号乙");
    b["providerName"] = json!("演示同名渠道");
    b["phuketGroupName"] = json!("东岸乙");
    b["cachedTokens"] = json!(0);
    put(&mut w, &[a.clone(), b.clone()]);
    w.state.go_tab(Page::Usage, 2);
    w.press_text("全部供应商");
    let label = texts(&w.idle())
        .into_iter()
        .filter(|(s, _)| s.starts_with("演示同名渠道 ["))
        .nth(1)
        .unwrap()
        .0;
    let code = label.split_once('[').unwrap().1.trim_end_matches(']');
    w.press_text(&label);
    w.press_text("查看请求日志");
    assert!(texts(&w.idle()).iter().any(|(s, _)| s.contains(&label)));
    let group = format!("东岸乙 [{code}]");
    assert!(shown(&mut w, &group));
    let mut same = sample("same-code");
    same["conversationTag"] = json!(format!("abcd{code}"));
    put(&mut w, &[a.clone(), b.clone(), same]);
    for q in [
        &label,
        &format!("供应商 {label}"),
        &group,
        &format!("东岸乙  {code}"),
    ] {
        w.state.proxy.all_logs(&w.state.ctx);
        type_query(&mut w, q);
        assert!(shown(&mut w, "共 1 条") && shown(&mut w, "缓存 0%"));
    }
    w.state.proxy.all_logs(&w.state.ctx);
    type_query(&mut w, &code.to_uppercase());
    assert!(shown(&mut w, "共 2 条"));
    a["providerName"] = json!("西岸");
    b["providerName"] = json!("东岸");
    a["phuketGroupName"] = json!("合成同名组");
    b["phuketGroupName"] = json!("合成同名组");
    put(&mut w, &[a, b]);
    w.state.proxy.all_logs(&w.state.ctx);
    type_query(&mut w, &format!("合成同名组 [{code}]"));
    assert!(shown(&mut w, "共 1 条") && shown(&mut w, "缓存 0%"));
    assert!(
        !texts(&w.idle())
            .iter()
            .any(|(s, _)| s.contains("原始供应商编号"))
    );
    w.state.core.close().await;
}

#[test]
fn hidden_source_fields_never_become_search_terms() {
    let mut row = sample("private");
    row["providerId"] = json!("technical-private-id");
    row["providerName"] = row["providerId"].clone();
    row["phuketGroupName"] = json!("分组 technical-private-id");
    row["model"] = json!(format!("FB1-{}x", "a-b".repeat(14)));
    row["error"] = json!("错误原文");
    row["body"] = json!("请求正文");
    let logs = Arc::new(json!({"items":[row]}));
    let mut labels = usage::labels::Sources::default();
    let term = &labels.log_terms(&logs)[0].text;
    assert!(
        !["technical-private", "fb1-", "错误原文", "请求正文"]
            .iter()
            .any(|q| term.contains(q))
    );
    assert_eq!(Arc::strong_count(&logs), 1);
}

#[tokio::test]
async fn log_search_matches_the_visible_terminal_not_raw_outcome_or_error() {
    let mut w = small_window().await;
    let rows: Vec<_> = [
        json!({"statusCode":499,"attempts":0,"outcome":"cancelled"}),
        json!({"statusCode":null,"outcome":"not_sent"}),
        json!({"statusCode":499,"outcome":"cancelled"}),
        json!({}),
        json!({"outcome":"incomplete"}),
        json!({"streamInterrupted":true}),
        json!({"statusCode":503,"outcome":"failed","error":"仅原文含未发送与取消"}),
        json!({"fileAction":"content","inference":false}),
        json!({"outcome":null,"statusCode":null}),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, patch)| {
        let mut row = sample(&format!("private-row-{i}"));
        row.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        row
    })
    .collect();
    put(&mut w, &rows);
    w.state.go_tab(Page::Proxy, 5);
    let (tx, rx) = mpsc::channel();
    w.state.log_snapshot.recovery.requests = Some(tx);
    for (query, n) in [
        ("未发送", 2),
        ("取消", 1),
        (" 已取消 ", 1),
        ("499", 2),
        ("完成", 1),
        ("未完成", 1),
        ("流中断", 1),
        ("断流", 1),
        ("失败或断流", 3),
        ("499 · 未发送", 1),
        ("499 未发送", 1),
        ("499·已取消", 1),
        ("200  断流", 1),
        ("200 · 代理已读完", 1),
        ("200 未完成", 1),
        ("499 完成", 0),
        ("+499 未发送", 0),
        ("499 · 未发送 其他", 0),
        ("完成 ca11aabb", 0),
        ("失败", 1),
        ("代理已读完", 1),
        ("未知", 1),
        ("结果未知", 1),
        ("未发", 0),
        ("cancelled", 0),
        ("private-row", 0),
        ("仅原文", 0),
    ] {
        w.state.proxy.all_logs(&w.state.ctx);
        type_query(&mut w, query);
        assert!(shown(&mut w, &format!("共 {n} 条")), "终态查询：{query}");
    }
    w.state.proxy.all_logs(&w.state.ctx);
    type_query(&mut w, "未发送");
    assert!(shown(&mut w, "499 · 未发送"));
    w.press_text("取消");
    assert!(shown(&mut w, "共 0 条"));
    w.press_text("全部状态");
    put(&mut w, &rows[2..]);
    assert!(shown(&mut w, "共 0 条"));
    assert!(rx.try_recv().is_err() && w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn terminal_search_respects_exact_names_before_applying_the_partition() {
    let mut w = small_window().await;
    let mut cancelled = sample("cancelled");
    cancelled["statusCode"] = json!(499);
    let mut names = vec![];
    for key in ["model", "providerName", "phuketGroupName"] {
        let mut named = sample(key);
        named[key] = json!("已取消");
        names.push(named);
    }
    names.push(cancelled.clone());
    put(&mut w, &names);
    w.state.go_tab(Page::Proxy, 5);
    type_query(&mut w, "已取消");
    assert!(shown(&mut w, "共 3 条"));
    w.press_text("取消");
    assert!(shown(&mut w, "共 0 条"));
    // 精确同名项在用量范围外时，不能压掉范围内真正的取消记录。
    put(&mut w, &[names[0].clone(), cancelled]);
    w.state.go_tab(Page::Usage, 2);
    w.press_text("全部模型");
    w.press_text("qa-orchid");
    w.press_text("查看请求日志");
    type_query(&mut w, "已取消");
    assert!(shown(&mut w, "共 1 条") && shown(&mut w, "499 · 已取消"));
    w.press_text("完成");
    assert!(shown(&mut w, "共 0 条"));
    w.state.core.close().await;
}

#[tokio::test]
async fn prefixed_badge_query_requires_the_visible_prefix() {
    let mut w = small_window().await;
    let mut local = sample("local");
    local["statusCode"] = json!(502);
    local["outcome"] = json!("failed");
    local["attempts"] = json!(2);
    local["failureStage"] = json!("before_headers");
    let mut upstream = local.clone();
    upstream["failureStage"] = json!("upstream_status");
    upstream["upstreamStatus"] = json!(502);
    upstream["error"] = json!("本机 502 · 失败");
    let mut cancelled = local.clone();
    cancelled["outcome"] = json!("cancelled");
    let mut unsent = cancelled.clone();
    unsent["attempts"] = json!(0);
    let mut file = local.clone();
    file["inference"] = json!(false);
    file["fileAction"] = json!("content");
    put(&mut w, &[local, upstream, file, cancelled, unsent]);
    w.state.go_tab(Page::Proxy, 5);
    for query in [
        "本机 502 · 失败",
        "记录码 502 · 已取消",
        "记录码 502 · 未发送",
    ] {
        w.state.proxy.all_logs(&w.state.ctx);
        type_query(&mut w, query);
        assert!(shown(&mut w, "共 1 条") && shown(&mut w, query), "{query}");
    }
    for query in [
        "记录码 502 · 失败",
        "本机 502 · 已取消",
        "本机 502 · 未发送",
    ] {
        w.state.proxy.all_logs(&w.state.ctx);
        type_query(&mut w, query);
        assert!(shown(&mut w, "共 0 条"), "{query}");
    }
    w.state.proxy.all_logs(&w.state.ctx);
    type_query(&mut w, "502 · 失败");
    assert!(shown(&mut w, "共 3 条"));
    w.press_text("文件");
    assert!(shown(&mut w, "共 1 条") && shown(&mut w, "502 · 失败"));
    w.state.core.close().await;
}

#[tokio::test]
async fn log_badge_search_keeps_plain_model_words_and_intersects_visible_filters() {
    let mut w = small_window().await;
    let completed = sample("model-ok");
    let mut named = sample("model-failed");
    named["model"] = json!("海风未完成样机");
    named["statusCode"] = json!(504);
    named["outcome"] = json!("failed");
    let mut interrupted = sample("file-stream");
    interrupted["fileAction"] = json!("content");
    interrupted["streamInterrupted"] = json!(true);
    let mut unsent = sample("unsent");
    unsent["attempts"] = json!(0);
    unsent["statusCode"] = json!(499);
    unsent["outcome"] = json!("cancelled");
    put(&mut w, &[completed, named, interrupted, unsent]);
    w.state.go_tab(Page::Proxy, 5);

    w.press_text(SEARCH);
    assert!(shown(&mut w, "可搜状态、状态码，如 499 · 未发送"));
    w.run(vec![Event::Text("完成".into())]);
    assert!(shown(&mut w, "共 2 条"));
    w.press_text("失败或断流");
    assert!(shown(&mut w, "504 · 失败"));
    w.state.proxy.all_logs(&w.state.ctx);
    type_query(&mut w, "200 · 完成");
    assert!(shown(&mut w, "共 1 条") && shown(&mut w, "200 · 完成"));

    w.state.proxy.all_logs(&w.state.ctx);
    type_query(&mut w, "失败或断流");
    assert!(shown(&mut w, "共 2 条"));
    w.press_text("文件");
    assert!(shown(&mut w, "共 1 条") && shown(&mut w, "200 · 流中断"));

    from_usage(&mut w);
    type_query(&mut w, "断流");
    assert!(shown(&mut w, "共 0 条"));
    w.press_text("重置日志筛选");
    type_query(&mut w, "499 · 未发送");
    assert!(shown(&mut w, "共 1 条") && shown(&mut w, "499 · 未发送"));
    w.press_text("取消");
    assert!(shown(&mut w, "共 0 条"));
    w.state.core.close().await;
}
