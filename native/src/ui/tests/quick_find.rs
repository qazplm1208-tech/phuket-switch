//! 用原生按键和鼠标事件驱动隔离窗口，不接入用户配置或网络。
use super::*;

fn batch(n: usize, models: usize) -> Value {
    Value::Array(
        (0..n)
            .map(|i| {
                let extra = (0..models)
                    .map(|m| format!("variant-{m:02}-{i:04}"))
                    .collect::<Vec<_>>();
                json!({
                    "id":format!("source-{i}"),"appType":"codex",
                    "name":format!("样本来源-{i:04}"),"phuketGroupName":format!("区域-{}",i%4),
                    "protocol":"openai-responses","model":format!("default-{i:04}"),
                    "availableModels":extra,"isCurrent":i==1
                })
            })
            .collect(),
    )
}

fn press(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

#[tokio::test]
async fn batch_measurements() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.state.goto(Page::Monitor);
    let data = batch(600, 24);
    w.state.put("providers", data.clone());
    w.idle();
    w.key(Key::K, Modifiers::COMMAND);
    let begin = Instant::now();
    let out = w.run(vec![Event::Text("样本来源".into())]);
    let first = begin.elapsed();
    let labels = texts(&out).len();
    w.idle();
    let mut timings = Vec::new();
    for i in 0..51 {
        let start = Instant::now();
        let _ = w.run(vec![press(if i % 3 == 2 {
            Key::ArrowUp
        } else {
            Key::ArrowDown
        })]);
        timings.push(start.elapsed().as_micros());
    }
    timings.sort_unstable();
    println!(
        "920×620，600 家 × 24 个非默认模型；首帧 {} μs，文本图元 {}；51 帧方向键中位数 {} μs，P95 {} μs。",
        first.as_micros(),
        labels,
        timings[25],
        timings[48]
    );
    w.key(Key::Escape, Modifiers::NONE);
    assert_eq!(w.state.page, Page::Monitor);
    assert_eq!(*w.state.data("providers"), data);
    assert!(!w.state.core.home.join(".codex/config.toml").exists());
    w.state.core.close().await;
}

fn find_text(w: &mut Window, part: &str) -> Rect {
    let labels = texts(&w.idle());
    let result = labels
        .iter()
        .rev()
        .find(|(s, _)| s == part)
        .or_else(|| labels.iter().rev().find(|(s, _)| s.contains(part)))
        .unwrap_or_else(|| panic!("没有绘制目标：{part}"))
        .1;
    assert!(
        Rect::from_min_size(Pos2::ZERO, w.size).contains_rect(result),
        "目标不在视口中：{part} {result:?}"
    );
    result
}

fn click_text(w: &mut Window, part: &str) {
    let at = find_text(w, part).center();
    w.click(at.x, at.y);
}

fn search(w: &mut Window, text: &str) {
    w.key(Key::K, Modifiers::COMMAND);
    w.run(vec![Event::Text(text.into())]);
    w.idle();
    assert_eq!(
        w.state.ctx.memory(|m| m.focused()),
        Some(Id::new("快速切换输入"))
    );
}

fn unchanged(w: &Window, providers: &Value) {
    assert_eq!(w.state.data("providers").as_ref(), providers);
    assert!(w.state.modal.is_none() && !w.state.connection.open());
    assert!(w.state.core.db.providers(None).unwrap().is_empty());
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    assert_eq!(w.state.core.proxy_status().unwrap()["running"], false);
    assert!(!w.state.core.home.join(".codex/config.toml").exists());
    for action in [
        "启用服务",
        "保存供应商",
        "切换默认模型",
        "调整备用",
        "应用连接模式",
        "探测供应商",
        "刷新模型",
    ] {
        assert!(
            !w.state.cache.contains_key(action),
            "查找时不应发起：{action}"
        );
    }
}

#[tokio::test]
async fn focus_clear_cancel_and_filter_two_providers_without_touching_routes() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    let before = w.state.data("providers");
    click_text(&mut w, "筛选名称、模型或分组");
    w.run(vec![Event::Text("gpt-6-astra".into())]);
    find_text(&mut w, "可用模型 · gpt-6-astra");
    let local = w.state.ctx.memory(|m| m.focused());
    assert!(local.is_some());

    // 原输入框仍在底层；组合键同一批次到达的文本只能落入快速切换。
    w.run(vec![
        Event::Key {
            key: Key::K,
            physical_key: Some(Key::K),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        },
        Event::Text("没有这种虚构服务".into()),
    ]);
    find_text(&mut w, "没有找到匹配项");
    assert_ne!(w.state.ctx.memory(|m| m.focused()), local);
    w.key(Key::Enter, Modifiers::NONE);
    assert!(w.state.search.is_some());
    click_text(&mut w, "清空");
    find_text(&mut w, "搜索页面、客户端");
    w.run(vec![Event::Text("仅 Astra".into())]);
    find_text(&mut w, "分组 · 仅 Astra");
    w.key(Key::Escape, Modifiers::NONE);
    assert!(w.state.search.is_none());
    find_text(&mut w, "可用模型 · gpt-6-astra");
    search(&mut w, "gpt-6.3-astra");
    // 两个已配置来源加一个独立的广场分组；第二行仍然是可用模型来源。
    find_text(&mut w, "1 / 3");
    find_text(&mut w, "分组 #155");
    w.key(Key::ArrowDown, Modifiers::NONE);
    find_text(&mut w, "2 / 3");
    w.key(Key::ArrowUp, Modifiers::NONE);
    find_text(&mut w, "1 / 3");
    w.key(Key::ArrowDown, Modifiers::NONE);
    w.key(Key::Enter, Modifiers::NONE);
    assert!(w.state.search.is_none());
    let alt = find_text(&mut w, "可用模型 · gpt-6.3-astra");
    let mark = find_text(&mut w, "退出定位");
    assert!(mark.top() >= alt.bottom() && mark.center().y - alt.center().y < 60.);
    click_text(&mut w, "退出定位");
    find_text(&mut w, "可用模型 · gpt-6-astra");
    click_text(&mut w, "清空筛选");
    find_text(&mut w, "筛选名称、模型或分组");
    search(&mut w, "Claude");
    click_text(&mut w, "取消");
    assert_eq!(w.state.client, "codex");
    assert!(w.state.search.is_none());
    unchanged(&w, &before);
    w.state.core.close().await;
}

#[tokio::test]
async fn many_pages_arrows_scroll_and_reveal_the_right_available_model_after_resize() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.state.goto(Page::Monitor);
    let data = batch(150, 24);
    w.state.put("providers", data.clone());
    search(&mut w, "VARIANT-23-");
    w.run((0..88).map(|_| press(Key::ArrowDown)).collect());
    let selected = find_text(&mut w, "可用模型 · variant-23-0088");
    let end = find_text(&mut w, "89 / 150");
    assert!(selected.bottom() <= end.top());
    let rows = texts(&w.idle())
        .into_iter()
        .filter(|(s, _)| s.starts_with("样本来源"))
        .count();
    assert!((4..=10).contains(&rows), "滚动时不应布局全部 {rows} 行");
    w.key(Key::ArrowUp, Modifiers::NONE);
    find_text(&mut w, "88 / 150");
    w.key(Key::Enter, Modifiers::NONE);
    assert_eq!(w.state.page, Page::Providers);
    assert_eq!(w.state.client, "codex");
    for size in [vec2(920., 620.), vec2(1280., 820.)] {
        w.size = size;
        w.idle();
        let model = find_text(&mut w, "可用模型 · variant-23-0087");
        let button = find_text(&mut w, "退出定位");
        assert!(button.top() >= model.bottom() && button.center().y - model.center().y < 60.);
        assert_eq!(
            texts(&w.idle())
                .iter()
                .filter(|(s, _)| s == "退出定位")
                .count(),
            1
        );
    }
    w.key(Key::Escape, Modifiers::NONE);
    assert!(!texts(&w.idle()).iter().any(|(s, _)| s == "退出定位"));
    unchanged(&w, &data);
    w.state.core.close().await;
}

#[tokio::test]
async fn changed_rows_never_retarget_enter_or_a_pointer_release() {
    let mut w = Window::open();
    w.state.goto(Page::Monitor);
    let mut data = batch(3, 1);
    data[0]["name"] = json!("相同名称");
    data[1]["name"] = json!("相同名称");
    w.state.put("providers", data.clone());
    search(&mut w, "相同名称");
    let visible = texts(&w.idle())
        .into_iter()
        .filter(|(s, _)| s.starts_with("相同名称 [#"))
        .collect::<Vec<_>>();
    assert_eq!(visible.len(), 2);
    assert_ne!(visible[0].0, visible[1].0);
    w.key(Key::ArrowDown, Modifiers::NONE);
    let pos = visible[1].1.center();
    let pointer = |pressed| {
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
    w.run(pointer(true));
    data[0]["id"] = json!("替换后的来源");
    w.state.put("providers", data.clone());
    w.run(pointer(false));
    w.key(Key::Enter, Modifiers::NONE);
    assert_eq!(w.state.page, Page::Monitor);
    find_text(&mut w, "结果已变化");
    w.key(Key::ArrowDown, Modifiers::NONE);
    find_text(&mut w, "1 / 2");
    w.key(Key::Enter, Modifiers::NONE);
    assert_eq!(w.state.page, Page::Providers);
    find_text(&mut w, "退出定位");
    data[1]["model"] = json!("改名后的模型");
    w.state.put("providers", data.clone());
    assert!(!texts(&w.idle()).iter().any(|(s, _)| s == "退出定位"));
    assert!(
        w.state
            .message
            .as_ref()
            .is_some_and(|(msg, _, _)| msg.contains("已取消定位"))
    );
    unchanged(&w, &data);
    w.state.core.close().await;
}

async fn preview_material(w: &mut Window) {
    let material = std::env::var("PHUKET_QA_GLASS").unwrap_or_default();
    if matches!(material.as_str(), "mist" | "dragon") {
        w.state.appearance = glass::Appearance::new(&w.state.ctx, w._profile.path(), true);
        tokio::time::timeout(Duration::from_secs(12), async {
            while !w.state.appearance.ready_to_capture() {
                w.idle();
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("磨砂演示预览加载超时");
    }
}

#[tokio::test]
async fn long_names_shared_codes_model_fragments_and_reopening_keep_their_space() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    preview_material(&mut w).await;
    w.state.goto(Page::Monitor);
    let title = format!(
        "海风 · {}联合评审{} · 南岸",
        "多来源".repeat(18),
        "长名称".repeat(18)
    );
    let model = format!("{}experimental-south", "text-next-".repeat(16));
    let data = json!([
        {"id":"a","appType":"codex","name":title,"model":model,"phuketGroupName":"南岸","phuketGroupId":155},
        {"id":"b","appType":"codex","name":title,"model":model,"phuketGroupName":"北岸","phuketGroupId":156}
    ]);
    w.state.put("providers", data.clone());
    w.state.put(
        "连接模式.codex",
        json!({
            "mode":"direct", "version":"test", "running":false, "official":false,"appType":"codex",
            "providers":[{"id":"a","appType":"codex","name":title,"sourceTag":"abc00123"},
                         {"id":"b","appType":"codex","name":title,"sourceTag":"abc00456"}]
        }),
    );
    for theme in ["light", "dark"] {
        w.state.apply_theme(theme);
        search(&mut w, "");
        let before = find_text(&mut w, "Enter 前往");
        let head = find_text(&mut w, "搜索页面、客户端");
        assert!(before.top() - head.bottom() > 300.);
        let clear = find_text(&mut w, "清空");
        let cancel = find_text(&mut w, "取消");
        w.run(vec![Event::Text("abc00123".into())]);
        let single = find_text(&mut w, "1 / 1");
        assert!(
            single.top() - head.bottom() < 110.,
            "单条结果底部不应留出整屏空位"
        );
        assert!(clear.center().distance(find_text(&mut w, "清空").center()) < 1.);
        assert!(cancel.center().distance(find_text(&mut w, "取消").center()) < 1.);
        println!(
            "快速查找 {theme}：输入下沿 {:.1}，满列表页脚 {:.1}，单条页脚 {:.1}",
            head.bottom(),
            before.top(),
            single.top()
        );
        w.key(Key::Escape, Modifiers::NONE);
        search(&mut w, "");
        let after = find_text(&mut w, "Enter 前往");
        assert!((before.top() - after.top()).abs() < 2.);
        w.run(vec![Event::Text("不存在的分组名".into())]);
        find_text(&mut w, "没有找到匹配项");
        let empty = find_text(&mut w, "0 / 0");
        assert!(empty.top() - head.bottom() < 150.);
        assert!(clear.center().distance(find_text(&mut w, "清空").center()) < 1.);
        click_text(&mut w, "清空");
        assert!((before.top() - find_text(&mut w, "Enter 前往").top()).abs() < 2.);
        w.run(vec![Event::Text("experimental-south".into())]);
        let result = texts(&w.idle());
        let names = result
            .iter()
            .filter(|(s, _)| s.starts_with("海风") && s.contains('…'))
            .collect::<Vec<_>>();
        assert_eq!(names.len(), 2);
        assert!(names[0].0.ends_with("[abc00123]") && names[1].0.ends_with("[abc00456]"));
        assert_eq!(
            result
                .iter()
                .filter(|(s, _)| s.contains("默认模型") && s.contains("experimental-south"))
                .count(),
            2
        );
        for (_, rect) in names {
            let category = result
                .iter()
                .find(|(s, r)| s.contains("Codex") && (r.center().y - rect.center().y).abs() < 16.)
                .unwrap()
                .1;
            assert!(rect.right() + 2. < category.left());
        }
        w.key(Key::Escape, Modifiers::NONE);
        search(&mut w, "联合评审");
        assert_eq!(
            texts(&w.idle())
                .iter()
                .filter(|(s, _)| s.contains("联合评审") && s.contains("[abc00"))
                .count(),
            2
        );
        click_text(&mut w, "[abc00456]");
        let marked = find_text(&mut w, "退出定位");
        let title = find_text(&mut w, "[abc00456]");
        assert!(marked.top() > title.bottom() && marked.center().y - title.center().y < 80.);
        w.state.goto(Page::Monitor);
    }
    println!(
        "小窗浅深色、长名、同名、重开与单击复验，磨砂：{}",
        glass::skin(&w.state.ctx).is_some()
    );
    unchanged(&w, &data);
    w.state.core.close().await;
}

#[tokio::test]
async fn private_fields_malformed_ids_and_unsafe_labels_never_become_targets() {
    let mut w = Window::open();
    // 监控页本来就绘制端点名称。改用无端点列表的匿名页面，检查整帧而非仅截取弹层。
    w.state.goto(Page::Lab);
    let data = json!([
        {"id":"secret-id-0001","appType":"codex","name":"公开名称甲","model":"text-demo",
            "baseUrl":"https://endpoint.invalid","apiKey":"demo-hidden-value","maskedKey":"demo...mask",
            "notes":"only-note","account":"not-indexed","phuketGroupName":"someone@example.invalid",
            "availableModels":["text-demo","text-demo","sk-fake-private","C:\\users\\path","/Users/path",
               "opaque-token-value","vendor/normal-model","https://model.invalid","Bearer synthetic"]},
        {"id":"secret-id-0002","appType":"claude","name":"https://host.invalid","model":"text-demo",
            "phuketGroupName":"邮件账号数据"},
        {"id":"duplicate","appType":"codex","name":"重复编号1","model":"text-demo"},
        {"id":"duplicate","appType":"codex","name":"重复编号2","model":"text-demo"},
        {"id":"","appType":"codex","name":"编号缺失","model":"text-demo"},
        {"id":"unknown","appType":"其他","name":"未知客户端","model":"text-demo"}
    ]);
    w.state.put("providers", data.clone());
    search(&mut w, "text-demo");
    find_text(&mut w, "1 / 2");
    let printed = texts(&w.idle());
    let mut matches = providers::find::Matches::default();
    for q in [
        "secret-id",
        "endpoint",
        "hidden-value",
        "mask",
        "only-note",
        "not-indexed",
        "someone",
        "private",
        "path",
        "token-value",
        "model.invalid",
        "synthetic",
        "host.invalid",
        "账号数据",
        "重复编号",
        "编号缺失",
        "未知客户端",
    ] {
        matches.update(&w.state, q);
        assert!(matches.rows.is_empty(), "非展示字段不能被反查");
        assert!(
            !printed.iter().any(|(s, _)| s.to_lowercase().contains(q)),
            "不应画出非展示字段"
        );
    }
    matches.update(&w.state, "vendor/normal-model");
    assert_eq!(matches.rows.len(), 1);
    assert!(!matches.update(&w.state, "vendor/normal-model"));
    assert!(matches.rows[0].detail.contains("可用模型"));
    w.key(Key::Escape, Modifiers::NONE);
    unchanged(&w, &data);
    w.state.core.close().await;
}

#[tokio::test]
async fn exact_model_group_numbers_and_client_take_priority_without_replaying_an_entry() {
    let mut w = Window::open();
    w.state.goto(Page::Lab);
    let mut data = (*w.state.data("providers")).clone();
    data[0]["availableModels"]
        .as_array_mut()
        .unwrap()
        .push(json!("gpt-6.3-astra"));
    data[2]["availableModels"] = json!(["gpt-6.3-astra-plus", "gpt-6.3-astra-plus"]);
    w.state.put("providers", data.clone());
    for term in ["#155", "155", "仅 Astra"] {
        search(&mut w, term);
        if term == "仅 Astra" {
            find_text(&mut w, "1 / 1");
        } else {
            find_text(&mut w, "1 / 2");
            find_text(&mut w, "分组 #155");
        }
        find_text(&mut w, "分组 · 仅 Astra #155");
        w.key(Key::Escape, Modifiers::NONE);
    }
    search(&mut w, "gpt-6.3-astra");
    find_text(&mut w, "1 / 4");
    find_text(&mut w, "分组 #155");
    let primary = find_text(&mut w, "默认模型 · gpt-6.3-astra");
    let alt = find_text(&mut w, "可用模型 · gpt-6.3-astra   ·");
    let later = find_text(&mut w, "可用模型 · gpt-6.3-astra-plus");
    assert!(primary.bottom() < alt.top() && alt.bottom() < later.top());
    w.run(vec![
        egui::Event::Ime(egui::ImeEvent::Commit(String::new())),
        press(Key::Enter),
    ]);
    assert!(w.state.search.is_some(), "输入法确认不应跳转");
    w.run(vec![press(Key::Enter)]);
    assert!(w.state.search.is_some(), "候选确认的按键连发不能误跳");
    w.release_key(Key::Enter, Modifiers::NONE);
    click_text(&mut w, "可用模型 · gpt-6.3-astra-plus");
    assert_eq!(
        (w.state.page, w.state.client.as_str()),
        (Page::Providers, "claude")
    );
    find_text(&mut w, "退出定位");
    click_text(&mut w, "清空筛选");
    find_text(&mut w, "筛选名称、模型或分组");
    search(&mut w, "codex");
    w.key(Key::Enter, Modifiers::NONE);
    assert_eq!(w.state.client, "codex");
    unchanged(&w, &data);
    w.state.core.close().await;
}

#[tokio::test]
async fn wheel_changes_the_visible_cursor_and_query_resets_it_to_the_top() {
    let mut w = Window::open();
    let data = batch(120, 2);
    w.state.goto(Page::Lab);
    w.state.put("providers", data.clone());
    search(&mut w, "样本来源");
    let pos = find_text(&mut w, "样本来源-0003").center();
    w.run(vec![
        Event::PointerMoved(pos),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -760.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..32 {
        w.idle();
    }
    let labels = texts(&w.idle());
    let current = labels
        .iter()
        .find_map(|(s, _)| s.strip_suffix(" / 120"))
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!(current > 1, "滚动后不应仍选中屏幕外的第一行");
    let mark = find_text(&mut w, &format!("样本来源-{:04}", current - 1));
    let header = find_text(&mut w, "清空");
    assert!(mark.top() > header.bottom());
    w.run(vec![Event::Text("-0119".into())]);
    let only = find_text(&mut w, "样本来源-0119");
    find_text(&mut w, "1 / 1");
    assert!(only.top() >= header.bottom());
    w.key(Key::Enter, Modifiers::NONE);
    find_text(&mut w, "退出定位");
    unchanged(&w, &data);
    w.state.core.close().await;
}

#[tokio::test]
async fn same_frame_text_uses_fresh_results_and_escape_only_cancels_preedit() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.state.goto(Page::Lab);
    w.idle();
    let before = w.state.data("providers");
    search(&mut w, "Pro");
    w.run(vec![
        Event::Ime(egui::ImeEvent::Enabled),
        Event::Ime(egui::ImeEvent::Preedit("haifeng".into())),
    ]);
    w.key(Key::Escape, Modifiers::NONE);
    assert!(w.state.search.is_some(), "第一次 Esc 只撤销输入法选词");
    assert!(texts(&w.idle()).iter().any(|(s, _)| s == "Pro"));
    assert!(!texts(&w.idle()).iter().any(|(s, _)| s.contains("haifeng")));
    w.run(vec![Event::Text(" 50".into())]);
    w.run(vec![Event::Text("0".into()), press(Key::Enter)]);
    w.release_key(Key::Enter, Modifiers::NONE);
    assert_eq!(w.state.page, Page::Providers);
    assert!(w.state.search.is_none());
    find_text(&mut w, "退出定位");
    find_text(&mut w, "默认模型 · gpt-6.2-sol");
    w.key(Key::Escape, Modifiers::NONE);

    search(&mut w, "Pro");
    w.run(vec![
        Event::Ime(egui::ImeEvent::Enabled),
        Event::Ime(egui::ImeEvent::Preedit("pin".into())),
    ]);
    w.run(vec![
        Event::Ime(egui::ImeEvent::Preedit(String::new())),
        Event::Ime(egui::ImeEvent::Disabled),
        press(Key::Escape),
    ]);
    assert!(w.state.search.is_some());
    assert!(texts(&w.idle()).iter().any(|(s, _)| s == "Pro"));
    w.key(Key::Escape, Modifiers::NONE);
    assert!(w.state.search.is_none());

    w.state.goto(Page::Lab);
    for change in ["目录", "账户", "供应商", "模型"] {
        search(&mut w, "Pro 50");
        let mut rows = (*before).clone();
        match change {
            "目录" => w.state.put("groups", json!({"groups":[]})),
            "账户" => w
                .state
                .put("auth", json!({"authenticated":false,"changed":true})),
            "供应商" => {
                rows[1]["id"] = json!("替代项");
                w.state.put("providers", rows);
            }
            _ => {
                rows[1]["model"] = json!("alternate-variant");
                w.state.put("providers", rows);
            }
        };
        w.run(vec![Event::Text("0".into()), press(Key::Enter)]);
        w.release_key(Key::Enter, Modifiers::NONE);
        assert!(w.state.search.is_some(), "{change}变化时不能按原索引跳转");
        assert_eq!(w.state.page, Page::Lab);
        w.key(Key::Escape, Modifiers::NONE);
        w.state.put("providers", (*before).clone());
    }
    unchanged(&w, &before);
    w.state.core.close().await;
}

#[tokio::test]
async fn provider_lookup_returns_to_the_previous_client_filter_page_and_bottom() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.density = Some(1.5);
    let mut data = batch(32, 2);
    data.as_array_mut().unwrap().push(json!({
        "id":"other-provider","appType":"claude","name":"跨端测试来源","model":"target-claude",
        "protocol":"anthropic-messages"
    }));
    w.state.put("providers", data.clone());
    click_text(&mut w, "筛选名称、模型或分组");
    w.run(vec![Event::Text("样本来源".into())]);
    click_text(&mut w, "下一页");
    find_text(&mut w, "第 2 / 3 页");
    w.run(vec![
        Event::PointerMoved(pos2(651., 520.)),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -4000.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..35 {
        w.idle();
    }
    let bottom = find_text(&mut w, "样本来源-0023");
    for by_mouse in [true, false] {
        search(&mut w, "跨端测试来源");
        w.key(Key::Enter, Modifiers::NONE);
        assert_eq!(w.state.client, "claude");
        find_text(&mut w, "退出定位");
        if by_mouse {
            click_text(&mut w, "退出定位");
        } else {
            w.key(Key::Escape, Modifiers::NONE);
        }
        assert_eq!(w.state.client, "codex");
        let restored = find_text(&mut w, "样本来源-0023");
        assert!(
            restored.center().distance(bottom.center()) < 2.,
            "返回前后卡片位置：{bottom:?} → {restored:?}"
        );
        println!("供应商第 2 页底部，鼠标退出={by_mouse}，原位置 {bottom:?}，返回 {restored:?}");
    }
    // 主动清空只作用于当前查看的客户端，不恢复之前的筛选。
    search(&mut w, "跨端测试来源");
    w.key(Key::Enter, Modifiers::NONE);
    click_text(&mut w, "清空筛选");
    assert_eq!(w.state.client, "claude");
    find_text(&mut w, "筛选名称、模型或分组");
    assert!(!texts(&w.idle()).iter().any(|(s, _)| s == "退出定位"));
    unchanged(&w, &data);
    w.state.core.close().await;
}

#[tokio::test]
async fn slash_in_human_labels_preserves_both_long_names_but_not_paths_or_private_ids() {
    let mut w = Window::open();
    let data = json!([
        {"id":"review-03","appType":"codex","name":"长线 · 多语种文案审阅与跨地区协作测试 / 华东节点 / 周末备用 · 甲",
            "model":"demo-long-text-completion-multilingual-draft-experimental-north"},
        {"id":"review-04","appType":"codex","name":"长线 · 多语种文案审阅与跨地区协作测试 / 华东节点 / 周末备用 · 乙",
            "model":"demo-long-text-completion-multilingual-draft-experimental-south"},
        {"id":"review-05","appType":"codex","name":"海岛/东区","model":"lake-arch"}
    ]);
    w.state.put("providers", data.clone());
    w.state.goto(Page::Lab);
    search(&mut w, "长线");
    find_text(&mut w, "1 / 2");
    let frame = texts(&w.idle());
    for ending in ['甲', '乙'] {
        assert!(
            frame
                .iter()
                .any(|(s, _)| s.starts_with("长线") && s.ends_with(ending))
        );
    }
    assert!(!frame.iter().any(|(s, _)| s.contains("review-")));
    w.key(Key::Escape, Modifiers::NONE);
    search(&mut w, "海岛/东区");
    w.key(Key::Enter, Modifiers::NONE);
    find_text(&mut w, "海岛/东区");
    find_text(&mut w, "默认模型 · lake-arch");
    w.key(Key::Escape, Modifiers::NONE);
    click_text(&mut w, "筛选名称、模型或分组");
    w.run(vec![Event::Text("华东节点".into())]);
    assert_eq!(
        texts(&w.idle())
            .iter()
            .filter(|(s, _)| s.starts_with("长线") && s.contains("华东节点"))
            .count(),
        2
    );
    for s in [
        "C:/用户/东区",
        "/用户/东区",
        "~/桌面",
        "海岛/文件.json",
        "海岛/..",
        "用户/东区",
        "https://host.invalid/path",
        "海岛/东区@host.invalid",
        "海岛/东区 sk-fake",
        "海岛/token=sample",
        "海岛//东区",
        "海岛/东区/文件",
        "12345678-1234-4321-8765-1234567890ab",
    ] {
        assert!(!providers::find::safe(s, false), "敏感字段不能显示或搜索");
    }
    assert!(!providers::find::safe("etc/passwd", true));
    assert!(!providers::find::safe("project/config.toml", true));
    assert!(providers::find::safe("vendor/model", true));
    unchanged(&w, &data);
    w.state.core.close().await;
}

#[tokio::test]
async fn disappearing_target_defers_return_until_the_active_editor_has_closed() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    click_text(&mut w, "筛选名称、模型或分组");
    w.run(vec![Event::Text("Pro 500".into())]);
    search(&mut w, "Only Astra");
    w.key(Key::Enter, Modifiers::NONE);
    find_text(&mut w, "退出定位");
    click_text(&mut w, "编辑");
    click_text(&mut w, "Only Astra");
    w.key(Key::A, Modifiers::COMMAND);
    w.run(vec![Event::Text("尚未保存的新名称".into())]);
    let mut next = (*w.state.data("providers")).clone();
    next.as_array_mut().unwrap().remove(0);
    w.state.put("providers", next.clone());
    find_text(&mut w, "尚未保存的新名称");
    assert!(
        w.state.message.is_none(),
        "编辑过程中不应产生遮挡操作的过期提示"
    );
    w.key(Key::Escape, Modifiers::NONE);
    find_text(&mut w, "要放弃未保存的修改吗");
    w.key(Key::Escape, Modifiers::NONE);
    find_text(&mut w, "尚未保存的新名称");
    click_text(&mut w, "放弃修改");
    find_text(&mut w, "默认模型 · gpt-6.2-sol");
    assert!(
        w.state
            .message
            .as_ref()
            .is_some_and(|(text, _, _)| text.contains("已取消定位"))
    );
    assert!(!texts(&w.idle()).iter().any(|(s, _)| s == "退出定位"));
    unchanged(&w, &next);
    w.state.core.close().await;
}

#[tokio::test]
async fn provider_scan_cost_is_bounded_and_unchanged_snapshots_do_not_rescan() {
    use providers::find::{MODEL_VISITS, Matches};
    let mut w = Window::open();
    let mut data = batch(600, 24);
    for (i, row) in data.as_array_mut().unwrap().iter_mut().enumerate() {
        row["phuketGroupId"] = json!(8100 + i % 4);
    }
    w.state.put("providers", data);
    for (term, expected, max_visits) in [
        ("样本来源", 600, 14400),
        ("variant-23", 600, 14400),
        ("default-0034", 1, 14400),
        ("样本来源 区域-2 variant-23", 150, 14400),
        ("样本来源 #8102 variant-23", 150, 3600),
        ("样本来源 #9999 variant-23", 0, 0),
        ("variant-12 variant-23", 0, 14400),
        ("variant 23 0002", 1, 14400),
    ] {
        let mut timings = Vec::new();
        let mut matches = Matches::default();
        for _ in 0..5 {
            matches = Matches::default();
            MODEL_VISITS.set(0);
            let start = Instant::now();
            matches.update(&w.state, term);
            timings.push(start.elapsed().as_micros());
            assert!(
                MODEL_VISITS.get() <= max_visits,
                "同一词不应重扫模型或遍历明确不匹配的组：{term}"
            );
            assert_eq!(matches.rows.len(), expected, "命中数量错误：{term}");
        }
        timings.sort_unstable();
        let visited = MODEL_VISITS.get();
        for _ in 0..51 {
            assert!(!matches.update(&w.state, term));
        }
        assert_eq!(MODEL_VISITS.get(), visited, "未变的快照不应重扫");
        println!(
            "查词 {term:?}：命中 {}，模型访问 {visited}，五次中位数 {} μs，后续 51 帧访问 0",
            matches.rows.len(),
            timings[2]
        );
    }
    w.state.core.close().await;
}

// 复现终评同名、同默认模型的两条来源。北岸故意使用与南岸组号同前缀的短码。
fn coastal_fixture(w: &mut Window) -> Value {
    let mut data = (*w.state.data("providers")).clone();
    let mut groups = (*w.state.data("groups")).clone();
    let mut catalog = Vec::new();
    for (id, group, name, extra, code) in [
        ("review-01", 8101, "北岸", "sample-north", "8102abcd"),
        ("review-02", 8102, "南岸", "sample-south", "456688ee"),
    ] {
        data.as_array_mut().unwrap().push(json!({
            "id":id,"appType":"codex","name":"海风","model":"sample-shared",
            "protocol":"openai-responses","availableModels":["sample-shared",extra,extra],
            "phuketGroupId":group,"phuketGroupName":name
        }));
        catalog.push(json!({"id":id,"appType":"codex","name":"海风","sourceTag":code}));
        groups["groups"].as_array_mut().unwrap().push(crate::cloud::example_group(json!({
            "id":group,"name":name,"status":"active","platform":"openai","models":[{"name":"sample-shared"}]
        })));
    }
    w.state.put("providers", data.clone());
    w.state.put("groups", groups);
    w.state.put(
        "连接模式.codex",
        json!({
            "mode":"direct", "version":"test", "running":false, "official":false, "appType":"codex",
            "providers":catalog
        }),
    );
    data
}

#[tokio::test]
async fn provider_combinations_open_the_right_card_with_model_and_group() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.density = Some(1.5);
    let data = coastal_fixture(&mut w);
    w.idle();
    let start = w.state.data_epoch;
    let south = ("南岸 #8102", "海风 [456688ee]");
    let north = ("北岸 #8101", "海风 [8102abcd]");
    let astra = ("仅 Astra #155", "Only Astra");
    let main = "默认模型 · sample-shared";
    let alt = "可用模型 · sample-south";
    for (term, count, label, (binding, source)) in [
        ("海风 南岸", 1, main, south),
        ("海风 sample-shared", 2, main, south),
        ("海风 sample-south", 1, alt, south),
        ("  SAMPLE-SOUTH   海风  ", 1, alt, south),
        ("南岸 sample-shared", 1, main, south),
        (
            "Only Astra gpt-6.3-astra",
            1,
            "默认模型 · gpt-6.3-astra",
            astra,
        ),
        (
            "gpt-6.2-astra 仅 Astra",
            1,
            "可用模型 · gpt-6.2-astra",
            astra,
        ),
        ("海风 #8102", 1, main, south),
        ("8102 海风 SAMPLE", 1, main, south),
        ("海风　＃８１０２　sample-south", 1, alt, south),
        ("[456688ee] sample-south", 1, alt, south),
        (
            "sample-north #8101 海风",
            1,
            "可用模型 · sample-north",
            north,
        ),
        ("南岸 sample south", 1, alt, south),
        ("#8102", 1, main, south),
        ("8102", 1, main, south),
        ("＃８１０２", 1, main, south),
    ] {
        search(&mut w, term);
        let frame = texts(&w.idle());
        let labels = &frame[frame.iter().position(|(s, _)| s == "清空").unwrap()..];
        assert_eq!(
            labels
                .iter()
                .filter(|(text, _)| text == "供应商 · Codex")
                .count(),
            count,
            "全局查找：{term}"
        );
        if matches!(term, "8102" | "#8102" | "＃８１０２") {
            let group = find_text(&mut w, "分组 #8102");
            let provider = find_text(&mut w, "供应商 · Codex");
            assert!(group.bottom() < provider.top(), "编号仍须优先展示独立分组");
            assert!(!labels.iter().any(|(s, _)| s.contains("8102abcd")));
        }
        let matched = |text: &str| text.contains(label) && text.contains(binding);
        let at = labels
            .iter()
            .rev()
            .find(|(s, _)| matched(s))
            .unwrap_or_else(|| panic!("结果缺少命中模型或分组：{term}"))
            .1
            .center();
        if term == "海风 sample-shared" {
            w.key(Key::ArrowDown, Modifiers::NONE);
            w.key(Key::Enter, Modifiers::NONE);
        } else if term == "海风 sample-south" || term == "海风 南岸" {
            w.key(Key::Enter, Modifiers::NONE);
        } else {
            w.click(at.x, at.y);
        }
        assert_eq!(w.state.page, Page::Providers);
        assert!(w.state.search.is_none());
        let target = find_text(&mut w, "退出定位");
        let frame = texts(&w.idle());
        let line = frame
            .iter()
            .find(|(s, _)| matched(s))
            .unwrap_or_else(|| panic!("实际卡片缺少命中原因：{term}"));
        assert!(
            line.1.bottom() <= target.top()
                && line.1.center().y + 60. > target.center().y
                && line.1.left() <= target.center().x
                && line.1.right() >= target.center().x,
            "退出按钮不在预期卡片：{term}"
        );
        assert!(
            frame.iter().any(|(s, r)| s == source
                && (r.left() - line.1.left()).abs() < 3.
                && r.bottom() <= line.1.top()
                && r.bottom() + 32. > line.1.top()),
            "卡片来源不符：{term}"
        );
        w.key(Key::Escape, Modifiers::NONE);
        click_text(&mut w, "筛选名称、模型或分组");
        w.run(vec![Event::Text(term.into())]);
        let local = texts(&w.idle());
        assert_eq!(
            local
                .iter()
                .filter(|(s, _)| s.contains("默认模型 · ") || s.contains("可用模型 · "))
                .count(),
            count,
            "页内查找：{term}"
        );
        assert!(local.iter().any(|(s, _)| matched(s)) && local.iter().any(|(s, _)| s == source));
        println!("两个入口：{term:?} → {count} 家；实际卡片：{source}，{label}，{binding}");
        click_text(&mut w, "清空筛选");
    }
    assert_eq!(w.state.data_epoch, start);
    unchanged(&w, &data);
    w.state.core.close().await;
}

#[tokio::test]
async fn combined_terms_never_join_sources_models_or_hidden_values() {
    let mut w = Window::open();
    let mut data = coastal_fixture(&mut w);
    data.as_array_mut().unwrap().push(json!({
        "id":"record-id-hidden","name":"自定义别名","appType":"codex","model":"alpha-main",
        "availableModels":["extra-light","extra-heavy","sk-fake-hidden","https://host.invalid/secret",
                           "C:\\Users\\local-hidden","someone@example.invalid","record-id-hidden"],
        "phuketGroupId":8301,"phuketGroupName":"account-id@example.invalid",
        "apiKey":"invented-key","maskedKey":"masked-only","notes":"notes-only",
        "baseUrl":"https://test-only.invalid","account":{"email":"contact@example.invalid"}
    }));
    w.state.put("providers", data.clone());
    let mut result = providers::find::Matches::default();
    for term in [
        "海风 sample-north sample-south",
        "海风 sample-shared sample-south",
        "海风 北岸 sample-south",
        "南岸 sample-north",
        "海风 #8101 #8102",
        "海风 #8102 sample-north",
        "海风 +8102",
        "海风 -8102",
        "海风 #+8102",
        "海风 ＃－８１０２",
        "海风 810",
        "海风 #810",
        "海风 0",
        "海风 ＃０",
        "海风 #9223372036854775808",
        "海风 [8102abcd] sample-south",
        "自定义别名 light heavy",
        "自定义别名 main heavy",
        "自定义别名 sample-south",
        "自定义别名 fake-hidden",
        "自定义别名 local-hidden",
        "自定义别名 host.invalid",
        "自定义别名 someone",
        "自定义别名 record-id-hidden",
        "自定义别名 account-id",
        "自定义别名 invented-key",
        "自定义别名 masked-only",
        "自定义别名 notes-only",
        "自定义别名 test-only",
        "自定义别名 contact",
    ] {
        result.update(&w.state, term);
        assert!(result.rows.is_empty(), "组合不应命中：{term}");
    }
    result.update(&w.state, &format!("{}缺失尾词", "海风 ".repeat(200)));
    assert!(result.rows.is_empty(), "不能截掉无法匹配的尾词");
    search(&mut w, "自定义别名 extra-heavy");
    find_text(&mut w, "1 / 1");
    w.key(Key::Enter, Modifiers::NONE);
    assert_eq!(w.state.page, Page::Providers);
    let label = find_text(&mut w, "可用模型 · extra-heavy");
    let target = find_text(&mut w, "退出定位");
    assert!(label.bottom() < target.top());
    assert!(
        texts(&w.idle())
            .iter()
            .any(|(s, _)| s.contains("可用模型 · extra-heavy") && s.contains("分组 · #8301"))
    );
    assert!(
        !texts(&w.idle())
            .iter()
            .any(|(s, _)| s.contains("account-id") || s.contains("record-id-hidden"))
    );
    unchanged(&w, &data);
    w.state.core.close().await;
}

#[tokio::test]
async fn whole_phrases_beat_combined_hits_even_when_the_phrase_is_an_available_model() {
    let mut w = Window::open();
    let mut data = coastal_fixture(&mut w);
    data.as_array_mut().unwrap().extend([
        json!({"id":"phrase","appType":"codex","name":"海风 南岸 工作室","model":"fixture-plain"}),
        json!({"id":"literal-model","appType":"codex","name":"同词模型","model":"南岸",
            "availableModels":["海风","海风 南岸"],"phuketGroupName":"海风"}),
    ]);
    w.state.put("providers", data.clone());
    let mut found = providers::find::Matches::default();
    found.update(&w.state, "海风    南岸");
    assert_eq!(found.rows.len(), 3);
    assert_eq!(found.rows[0].title().full(), "同词模型");
    assert!(found.rows[0].detail.starts_with("可用模型 · 海风 南岸"));
    assert_eq!(found.rows[1].title().full(), "海风 南岸 工作室");
    assert!(found.rows[2].detail.contains("南岸 #8102"));
    unchanged(&w, &data);
    w.state.core.close().await;
}

#[tokio::test]
async fn narrow_model_match_keeps_both_the_query_and_the_distinguishing_suffix() {
    let mut w = Window::open();
    let term = "长线 multilingual-draft";
    w.state.put(
        "providers",
        json!([{"id":"coastal","appType":"codex","name":"长线",
            "model":"demo-long-text-completion-multilingual-draft-experimental-south",
            "phuketGroupName":"远洋乙","phuketGroupId":8104}]),
    );
    let mut matches = providers::find::Matches::default();
    matches.update(&w.state, term);
    assert_eq!(matches.rows.len(), 1);
    let hit = &matches.rows[0];
    for density in [1., 1.5, 2.] {
        let mut input = egui::RawInput::default();
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(density);
        let _ = w.state.ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let ink = ui.visuals().text_color();
                // 按当前平台字形确定临界宽度，不假设西文和中文字体等宽。
                let sample = "默认模型 · …multilingual-draft…south · 分组 · 远洋乙 #8104";
                let limit = ui
                    .painter()
                    .layout_no_wrap(sample.into(), FontId::proportional(11.5), ink)
                    .size()
                    .x;
                for width in [limit, limit + 4., limit + 16.] {
                    let line = hit.detail_layout(ui, width, FontId::proportional(12.5), ink, term);
                    assert!(line.size().x <= width && !line.elided && line.rows.len() == 1);
                    for token in [
                        "默认模型",
                        "multilingual-draft",
                        "south",
                        "分组 · 远洋乙 #8104",
                    ] {
                        assert!(
                            line.text().contains(token),
                            "缩放 {density}、宽度 {width}：{}",
                            line.text()
                        );
                    }
                }
            });
        });
    }
    w.state.core.close().await;
}

#[tokio::test]
async fn provider_detail_keeps_model_role_group_number_and_full_hover_in_small_window() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.density = Some(1.5);
    preview_material(&mut w).await;
    let model = "demo-long-text-completion-multilingual-draft-experimental-south";
    // İ 小写后多出一个字节，命中范围仍须指向原始模型中的完整片段。
    let variant = format!("İ-variant-{model}");
    let long_group = format!("海岛{}北岸", "多语种联合调度".repeat(8));
    let data = json!([
        {"id":"review-04","appType":"codex","name":"长线 · 多语种文案审阅与跨地区协作测试 / 华东节点 / 周末备用 · 乙",
            "model":model,"availableModels":[variant],"phuketGroupName":"远洋乙","phuketGroupId":8104},
        {"id":"review-05","appType":"codex","name":"北岭","model":"m-base","availableModels":[model],
            "phuketGroupName":long_group,"phuketGroupId":8105},
        {"id":"review-06","appType":"codex","name":"海湾","model":"m-small",
            "phuketGroupName":"日常","phuketGroupId":8106}
    ]);
    w.state.put("providers", data.clone());
    for theme in ["light", "dark"] {
        w.state.apply_theme(theme);
        for (query, role, group, id, full) in [
            (
                "长线 远洋乙",
                "默认模型",
                "远洋乙",
                "#8104",
                format!("分组 · 远洋乙 #8104   ·   默认模型 · {model}"),
            ),
            (
                "长线 multilingual-draft",
                "默认模型",
                "远洋乙",
                "#8104",
                format!("默认模型 · {model}   ·   分组 · 远洋乙 #8104"),
            ),
            (
                "长线 variant multilingual-draft",
                "可用模型",
                "远洋乙",
                "#8104",
                format!("可用模型 · {variant}   ·   分组 · 远洋乙 #8104"),
            ),
            (
                "北岭 experimental-south",
                "可用模型",
                "北岸",
                "#8105",
                format!("可用模型 · {model}   ·   分组 · {long_group} #8105"),
            ),
            (
                "海湾",
                "默认模型",
                "日常",
                "#8106",
                "默认模型 · m-small   ·   分组 · 日常 #8106".into(),
            ),
        ] {
            search(&mut w, query);
            for surface in ["全局", "已定位", "页内"] {
                let labels = texts(&w.idle());
                let (line, rect) = labels
                    .iter()
                    .rev()
                    .find(|(s, _)| s.contains(id) && s.contains("分组 · "))
                    .unwrap_or_else(|| panic!("{surface}分组标记缺失：{query}"));
                assert!(
                    line.contains(role) && line.contains(group),
                    "{surface}缺少身份：{line}"
                );
                if query.ends_with("multilingual-draft") {
                    assert!(
                        line.contains("multilingual-draft"),
                        "{surface}丢失模型中段：{line}"
                    );
                }
                if id == "#8106" {
                    assert_eq!(line, &full, "短内容不得省略或重排");
                } else {
                    assert!(
                        line.contains('…') && line.contains("south"),
                        "{surface}应在字段内部缩短：{line}"
                    );
                }
                let edge = if surface == "全局" {
                    labels
                        .iter()
                        .rev()
                        .find(|(s, _)| s == "供应商 · Codex")
                        .unwrap()
                        .1
                        .left()
                } else {
                    labels
                        .iter()
                        .rev()
                        .find(|(s, _)| s == "未测速")
                        .unwrap()
                        .1
                        .right()
                };
                assert!(
                    rect.right() <= edge + 1.,
                    "{surface}越界：{rect:?}，边界 {edge}"
                );
                println!(
                    "{theme} {surface} 白龙磨砂={}：{line}",
                    glass::skin(&w.state.ctx).is_some()
                );
                if id == "#8104" && surface != "已定位" {
                    w.run(vec![Event::PointerMoved(rect.center())]);
                    for _ in 0..25 {
                        w.idle();
                    }
                    assert!(
                        texts(&w.idle()).iter().any(|(s, _)| s.contains(&full)),
                        "{surface}悬停未显示全文"
                    );
                    w.run(vec![Event::PointerGone]);
                }
                match surface {
                    "全局" => w.key(Key::Enter, Modifiers::NONE),
                    "已定位" => {
                        click_text(&mut w, "退出定位");
                        click_text(&mut w, "筛选名称、模型或分组");
                        w.run(vec![Event::Text(query.into())]);
                    }
                    _ => click_text(&mut w, "清空筛选"),
                }
            }
        }
    }
    unchanged(&w, &data);
    w.state.core.close().await;
}
