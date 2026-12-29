//! 使用离线合成日志驱动真实控件，不读取账户或调用外部服务。
use super::*;

fn sample(id: &str) -> Value {
    json!({
        "id":id,"createdAt":"2026-12-29T11:45:00.000Z","model":"qa-orchid","appType":"codex",
        "providerId":"原始供应商编号甲","providerName":"同名服务","conversationTag":"ca11aabb0011",
        "statusCode":200,"outcome":"completed","attempts":1,"inputTokens":100,"cachedTokens":50,
        "cacheHitRatePct":99,"outputTokens":3,"latencyMs":87,"upstreamTransport":"http","transport":"http"
    })
}

fn contains(w: &mut Window, needle: &str) -> bool {
    texts(&w.idle()).iter().any(|(s, _)| s.contains(needle))
}

#[tokio::test]
async fn log_badges_and_real_cache_filter_require_the_same_valid_successful_pair() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.state.go_tab(Page::Proxy, 5);
    for (i, (patch, outcome, rate)) in [
        (json!({}), "完成", "50%"),
        (json!({"cachedTokens":0}), "完成", "0%"),
        (json!({"cachedTokens":null}), "完成", "—"),
        (json!({"cachedTokens":101}), "完成", "—"),
        (json!({"statusCode":502,"outcome":"failed"}), "失败", "—"),
        (
            json!({"statusCode":499,"outcome":"cancelled"}),
            "已取消",
            "—",
        ),
        (
            json!({"outcome":"truncated","streamInterrupted":true}),
            "流中断",
            "—",
        ),
        (
            json!({"inference":false,"fileAction":"content"}),
            "代理已读完",
            "—",
        ),
        (json!({"attempts":0}), "未发送", "—"),
        (
            json!({"inputTokens":100000,"cachedTokens":1,"cacheHitRatePct":0}),
            "完成",
            "<0.01%",
        ),
        (json!({"cachedTokens":8,"cacheHitRatePct":72}), "完成", "8%"),
        (
            json!({"inputTokens":100.0,"cachedTokens":1.0,"cacheHitRatePct":null}),
            "完成",
            "1%",
        ),
        (json!({"streamInterrupted":true}), "流中断", "—"),
        (
            json!({"inputTokens":40,"cachedTokens":10,"cacheHitRatePct":null}),
            "完成",
            "25%",
        ),
        (json!({"outcome":"incomplete"}), "未完成", "—"),
        (json!({"inference":false}), "完成", "—"),
        (json!({"effectiveModel":"files:content"}), "代理已读完", "—"),
        (json!({"statusCode":403,"outcome":"completed"}), "失败", "—"),
        (json!({"attempts":-1}), "失败", "—"),
        (json!({"error":"合成失败"}), "失败", "—"),
        (json!({"outcome":"not_sent","attempts":1}), "未发送", "—"),
        (json!({"statusCode":499}), "已取消", "—"),
        (json!({"attempts":null,"outcome":null}), "完成", "50%"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = sample(&i.to_string());
        row.as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert_eq!(proxy::status(&row).0, outcome);
        assert_eq!(usage::pair_label(usage::cache_pair(&row)), rate);
        w.state.proxy.all_logs();
        let data = json!({"items":[row],"total":1});
        w.state.put("logs", data.clone());
        let shown = texts(&w.idle());
        assert!(
            shown
                .iter()
                .any(|(s, _)| s.ends_with(&format!(" · {outcome}"))),
            "状态错误：{i}"
        );
        let badges = shown
            .iter()
            .filter(|(s, _)| s.starts_with("缓存 "))
            .collect::<Vec<_>>();
        if outcome == "完成" && usage::model_request(&row) {
            assert_eq!(badges.len(), 1);
            assert_eq!(badges[0].0, format!("缓存 {rate}"));
        } else {
            assert!(badges.is_empty(), "异常或非推理请求不显示缓存命中：{i}");
        }
        w.press_text("命中缓存");
        assert_eq!(
            contains(&mut w, "qa-orchid"),
            !matches!(rate, "—" | "0%"),
            "筛选错误：{i}"
        );
        assert_eq!(w.state.data("logs").as_ref(), &data);
    }
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn forwarding_details_hide_unpaired_counters_anonymous_tags_and_file_receipt() {
    let mut w = Window::open();
    w.state.go_tab(Page::Proxy, 5);
    let mut row = sample("bad-count");
    row["cachedTokens"] = json!(101);
    row["nativeCache"] = json!({"continuity":"anonymous"});
    w.state.put("logs", json!({"items":[row],"total":1}));
    w.press_text("用量与转发详情");
    for _ in 0..10 {
        w.idle();
    }
    assert!(contains(&mut w, "缓存读取 —"));
    assert!(!contains(&mut w, "ca11aabb0011"));
    assert!(!contains(&mut w, "缓存 99"));
    let file = json!({"id":"file-record","statusCode":200,"outcome":"completed","model":"files:content",
        "attempts":1,"inputTokens":20,"cachedTokens":12,"cacheHitRatePct":60});
    w.state.put("logs", json!({"items":[file],"total":1}));
    w.press_text("文件");
    assert!(contains(&mut w, "代理已读完"));
    assert!(contains(&mut w, "不计入模型成功率和用量"));
    w.press_text("用量与转发详情");
    for _ in 0..10 {
        w.idle();
    }
    assert!(contains(&mut w, "无法确认客户端是否收齐或已保存文件"));
    assert!(!contains(&mut w, "缓存读取 12"));
    w.state.core.close().await;
}

#[tokio::test]
async fn local_time_suffix_same_name_and_zero_point_stay_selectable_in_small_window() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.density = Some(1.5);
    if std::env::var("PHUKET_QA_GLASS").as_deref() == Ok("dragon") {
        w.state.appearance = glass::Appearance::new(&w.state.ctx, w._profile.path(), true);
        tokio::time::timeout(Duration::from_secs(10), async {
            while !w.state.appearance.ready_to_capture() {
                w.idle();
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("磨砂预览加载失败");
    }
    let a = sample("a");
    let mut b = sample("b");
    b["conversationTag"] = json!("ca11aabb0022");
    b["providerId"] = json!("原始供应商编号乙");
    b["cachedTokens"] = json!(0);
    w.state.go_tab(Page::Usage, 2);
    let logs = json!({"items":[a,b],"total":2});
    w.state.put("logs", logs.clone());
    let time = time_label("2026-12-29T11:45:00.000Z");
    let local = &time[..11];
    for dark in [false, true] {
        w.state.apply_theme(if dark { "dark" } else { "light" });
        let first = w.idle();
        let chart = label(&first, "缓存命中趋势");
        let point = texts(&first)
            .into_iter()
            .find(|(s, r)| s == "0%" && r.top() > chart.bottom() && r.left() > chart.left() + 60.)
            .expect("未绘制可辨认的零读取标记")
            .1;
        assert!(point.bottom() < w.size.y);
        w.click(point.center().x, point.center().y);
        assert!(contains(&mut w, "匹配 1 条 / 最近 2 条"));
        assert!(contains(&mut w, "0022") && contains(&mut w, "读取 0 / 输入 100"));
        w.press_text("清除筛选");
        w.press_text("全部会话");
        let option = format!("{local} · ca11aabb0011");
        assert!(contains(&mut w, &format!("{local} · ca11aabb0022")));
        w.press_text(&option);
        let frame = w.idle();
        assert!(texts(&frame).iter().any(|(s, _)| s == &time));
        let (selected, box_rect) = texts(&frame)
            .into_iter()
            .find(|(s, r)| s.contains("0011") && r.bottom() < chart.top())
            .expect("闭合筛选缺少会话尾码");
        assert!(box_rect.right() < label(&frame, "全部模型").left());
        assert!(
            selected.contains(&local[6..]) && !selected.contains("……"),
            "闭合态时间或省略号不正确：{selected}"
        );
        assert_eq!(label(&frame, "缓存命中趋势").top(), chart.top());
        w.press_text("清除筛选");
        w.press_text("全部供应商");
        let choices = texts(&w.idle())
            .into_iter()
            .filter(|(s, _)| s.starts_with("同名服务 ["))
            .collect::<Vec<_>>();
        assert_eq!(choices.len(), 2);
        assert_ne!(choices[0].0, choices[1].0);
        assert!(!contains(&mut w, "原始供应商编号"));
        w.press_text(&choices[1].0);
        let alias = choices[1].0.split_once('[').unwrap().1;
        assert!(contains(&mut w, alias) && contains(&mut w, "读取 0 / 输入 100"));
        println!(
            "本地时间 {time}，闭合会话 {selected}；已选同名第二家。深色={dark}，磨砂={}",
            glass::skin(&w.state.ctx).is_some()
        );
        w.press_text("清除筛选");
    }
    assert_eq!(*w.state.data("logs"), logs);
    w.state.core.close().await;
}

#[tokio::test]
async fn weighted_summary_details_and_forwarding_share_the_paired_denominator() {
    let mut w = Window::open();
    w.density = Some(1.5);
    let mut a = sample("read");
    a["inputTokens"] = json!(1000);
    a["cachedTokens"] = json!(900);
    a["cacheHitRatePct"] = json!(5);
    let mut b = sample("failed");
    b["statusCode"] = json!(429);
    b["outcome"] = json!("failed");
    b["cachedTokens"] = json!(99);
    b["createdAt"] = json!("2026-12-29T11:43:00.000Z");
    let mut c = sample("zero");
    c["inputTokens"] = json!(500);
    c["cachedTokens"] = json!(0);
    c["createdAt"] = json!("2026-12-29T11:42:00.000Z");
    let mut d = sample("missing");
    d["inputTokens"] = json!(400);
    d["cachedTokens"] = Value::Null;
    d["createdAt"] = json!("2026-12-29T11:41:00.000Z");
    let mut rows: Vec<_> = (0..39)
        .map(|i| {
            let mut row = sample(&format!("other-{i}"));
            row["model"] = json!("qa-cedar");
            row["conversationTag"] = json!("fe2211449988");
            row
        })
        .collect();
    rows[1]["model"] = json!("qa-orchid");
    rows[1]["conversationTag"] = json!("ca11aabb0022");
    rows[28] = a.clone();
    rows[36] = b;
    rows[37] = c;
    rows[38] = d;
    let logs = json!({"items":rows,"total":39});
    w.state.put("logs", logs.clone());
    w.state.go_tab(Page::Usage, 2);
    w.press_text("全部模型");
    w.press_text("qa-orchid");
    assert!(contains(&mut w, "匹配 5 条 / 最近 39 条"));
    w.press_text("全部会话");
    let local = time_label(s(&a, "createdAt"));
    w.press_text(&format!("{} · ca11aabb0011", &local[..11]));
    for expected in [
        "匹配 4 条 / 最近 39 条",
        "读取 900 / 输入 1,500",
        "2 / 3",
        "60%",
        "90%",
        "命中率不是节省金额",
    ] {
        assert!(contains(&mut w, expected), "首屏缺少 {expected}");
    }
    w.run(vec![
        Event::PointerMoved(pos2(708., 600.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -2000.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        w.idle();
    }
    let shown = texts(&w.idle());
    for expected in [
        "成功输入",
        "1,900",
        "配对读取 / 配对输入",
        "900 / 1,500",
        "60%",
        "900 / 1,000\n90%",
        "0 / 500\n0%",
    ] {
        assert!(
            shown.iter().any(|(s, _)| s == expected),
            "汇总或明细缺少 {expected}"
        );
    }
    println!("实测：成功输入 1,900，配对读取 900 / 配对输入 1,500；加权 60%，最新有效 90%。");
    let when = time_label(s(&a, "createdAt"));
    w.press_text(&format!("{when}\nca11aabb0011"));
    // 详情仍沿用当前表后展开方式，继续滚到该段再核对数字。
    w.run(vec![
        Event::PointerMoved(pos2(708., 600.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -660.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        w.idle();
    }
    assert!(contains(&mut w, "配对命中率：90%"));
    w.press_text("用量与转发详情");
    for _ in 0..10 {
        w.idle();
    }
    w.run(vec![
        Event::PointerMoved(pos2(708., 600.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -660.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        w.idle();
    }
    assert!(contains(&mut w, "输入 1000　缓存读取 900"));
    assert!(!contains(&mut w, "缓存 5%"));
    assert_eq!(w.state.data("logs").as_ref(), &logs);
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn stale_selection_and_legacy_metadata_never_echo_private_identifiers() {
    let mut w = Window::open();
    let mut row = sample("privacy");
    row["providerId"] = json!("old-provider-private-id");
    row["providerName"] = json!("合成用户@example.invalid");
    row["conversationTag"] = json!("sk-raw-session-private");
    row["model"] = json!("https://model.invalid/path");
    row["nativeCache"] =
        json!({"diagnostic":"sk-fake-diagnostic","result":{"type":"private-result-field"}});
    row["retryEvents"] = json!([{"status":"private-retry-value"}]);
    w.state.go_tab(Page::Usage, 2);
    w.state.put("logs", json!({"items":[row],"total":1}));
    let clean = |w: &mut Window| {
        assert!(
            !texts(&w.idle()).iter().any(|(s, _)| [
                "old-provider-private",
                "@example.invalid",
                "sk-raw-",
                "model.invalid",
                "sk-fake-",
                "private-result-field",
                "private-retry-value"
            ]
            .iter()
            .any(|p| s.contains(p))),
            "发现未经允许的明文字段"
        );
    };
    w.press_text("全部会话");
    clean(&mut w);
    w.key(Key::Escape, Modifiers::NONE);
    w.press_text("全部供应商");
    clean(&mut w);
    w.press_text("供应商已隐藏");
    w.state
        .put("logs", json!({"items":[sample("another")],"total":1}));
    assert!(contains(&mut w, "原选项已失效"));
    clean(&mut w);
    w.state.go_tab(Page::Proxy, 5);
    w.state.put("logs", json!({"items":[row],"total":1}));
    w.press_text("用量与转发详情");
    for _ in 0..10 {
        w.idle();
    }
    clean(&mut w);
    assert!(contains(&mut w, "缓存 50%"));
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    w.state.core.close().await;
}

#[tokio::test]
async fn near_zero_and_near_full_do_not_round_to_the_endpoints_in_any_view() {
    let mut w = Window::open();
    w.size = vec2(1140., 1120.);
    for (read, rate) in [
        (0, "0%"),
        (1, "<0.01%"),
        (9_999_999, ">99.99%"),
        (10_000_000, "100%"),
    ] {
        let mut row = sample("edge");
        row["inputTokens"] = json!(10_000_000);
        row["cachedTokens"] = json!(read);
        row["cacheHitRatePct"] = json!(if read > 1 { 100 } else { 0 });
        w.state.put("logs", json!({"items":[row],"total":1}));
        w.state.go_tab(Page::Usage, 2);
        let frame = w.idle();
        let chart = label(&frame, "缓存命中趋势");
        let summary = label(&frame, "按模型与客户端汇总");
        let items = texts(&frame);
        assert_eq!(
            items
                .iter()
                .filter(|(s, r)| s == rate && r.bottom() < chart.top())
                .count(),
            2,
            "加权和最新命中率：{rate}"
        );
        assert!(
            items
                .iter()
                .any(|(s, r)| s == rate && r.top() > summary.bottom()),
            "模型小计：{rate}"
        );
        w.state.go_tab(Page::Proxy, 5);
        assert!(
            contains(&mut w, &format!("缓存 {rate}")),
            "日志徽标：{rate}"
        );
        println!("读取 {read} / 10000000，范围、最新、模型小计、日志均为 {rate}");
    }
    w.state.core.close().await;
}
