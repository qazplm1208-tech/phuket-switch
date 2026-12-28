//! 真正向 egui 投递鼠标和键盘事件。所有写入均在隔离测试目录，不发送模型请求。
use super::*;

const CODEX: &str = "连接模式.codex";
const SAVE: &str = "应用连接模式";
const RELOAD: &str = "若 /model 未更新，请完全退出并重新打开 Codex，再选择模型。";
const PICK: &str = "应用后在 Codex 的 /model 按来源选模型。";
const PREVIEW: &str = "预览聚合目录";

fn locate(w: &mut Window, text: &str) -> Pos2 {
    let rect = texts(&w.idle())
        .into_iter()
        .rev()
        .find(|(t, _)| t == text)
        .unwrap_or_else(|| panic!("未找到：{text}"))
        .1;
    assert!(
        Rect::from_min_size(Pos2::ZERO, w.size).contains_rect(rect),
        "控件超出屏幕：{text} {rect:?}"
    );
    rect.center()
}

fn click(w: &mut Window, text: &str) {
    let point = locate(w, text);
    w.click(point.x, point.y);
}

fn click_member(w: &mut Window, name: &str) {
    // 同名文字也出现在右侧来源预览，不能把预览当成可勾选项。
    let rect = texts(&w.idle())
        .into_iter()
        .rev()
        .find(|(label, r)| label == name && r.right() < w.size.x / 2.)
        .unwrap_or_else(|| panic!("成员列表中未找到：{name}"))
        .1;
    assert!(Rect::from_min_size(Pos2::ZERO, w.size).contains_rect(rect));
    w.click(rect.center().x, rect.center().y);
}

fn seen(w: &mut Window, text: &str) -> bool {
    texts(&w.idle()).iter().any(|(t, _)| t.contains(text))
}

// 首页也展示聚合短码。只取弹窗标题之后的文本，避免把遮住的卡片当成测试目标。
fn dialog_texts(w: &mut Window) -> Vec<(String, Rect)> {
    let mut labels = texts(&w.idle());
    let title = labels
        .iter()
        .position(|(text, _)| {
            [" · 选择聚合成员", " · 编辑聚合", " · 确认连接方式"]
                .iter()
                .any(|end| text.ends_with(end))
        })
        .expect("找不到连接弹窗标题");
    labels.split_off(title)
}

// 匹配实拍驱动的快速指针位移、按下、释放和离开。先让鼠标停在页面下方，
// 避免只从空指针状态开始操作、漏掉底层拖拽滚动夺走点击的情况。
fn jump_click(w: &mut Window, text: &str) {
    let pos = locate(w, text);
    for pressed in [true, false] {
        let mut events = vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ];
        if !pressed {
            events.push(Event::PointerGone);
        }
        w.run(events);
    }
    for _ in 0..14 {
        w.idle();
    }
}

#[tokio::test]
async fn small_window_can_cancel_reopen_and_switch_clients_with_help_at_the_top() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.idle();
    let y = locate(&mut w, "聚合").y;
    let origin = locate(&mut w, "客户端总览").y;
    let approach = |w: &mut Window| {
        w.run(vec![Event::PointerMoved(pos2(380., 586.))]);
        w.idle();
    };
    approach(&mut w);
    jump_click(&mut w, "聚合");
    assert!(w.state.connection.open());
    jump_click(&mut w, "Claude · 工作区");
    assert!(seen(&mut w, "模型预览 · 6 个"));
    jump_click(&mut w, "取消");
    let frame = w.idle();
    println!(
        "920×620 操作前：入口 {y:.1}，总览 {origin:.1}；取消后：入口 {:.1}，总览 {:.1}",
        label(&frame, "聚合").center().y,
        label(&frame, "客户端总览").center().y
    );
    assert_eq!(locate(&mut w, "聚合").y, y);
    assert_eq!(locate(&mut w, "客户端总览").y, origin);
    jump_click(&mut w, "聚合");
    assert!(seen(&mut w, "模型预览 · 5 个"));
    jump_click(&mut w, "取消");
    approach(&mut w);
    jump_click(&mut w, "Claude Code");
    assert_eq!(w.state.client, "claude");
    assert_eq!(locate(&mut w, "聚合").y, y);
    assert_eq!(locate(&mut w, "客户端总览").y, origin);
    approach(&mut w);
    jump_click(&mut w, "?");
    let bounds = label(&w.idle(), "连接模式有什么区别？");
    assert!(
        bounds.top() >= y + 18. && bounds.right() < w.size.x,
        "帮助层越界：{bounds:?}"
    );
    jump_click(&mut w, "?");
    jump_click(&mut w, "聚合");
    assert!(seen(&mut w, "Claude Code · 选择聚合成员"));
    w.state.core.close().await;
}

#[tokio::test]
async fn segments_help_search_preview_and_demo_never_write() {
    let mut w = Window::open();
    for (size, theme) in [(vec2(920., 620.), "light"), (vec2(1140., 760.), "dark")] {
        w.size = size;
        w.state.apply_theme(theme);
        let direct = locate(&mut w, "直连");
        let route = locate(&mut w, "路由");
        let aggregate = locate(&mut w, "聚合");
        assert!(direct.x < route.x && route.x < aggregate.x && direct.y == aggregate.y);
        assert!(aggregate.y < locate(&mut w, "客户端总览").y);
        assert!(locate(&mut w, "保存并同步到 Codex").y < size.y);
        let help = locate(&mut w, "?");
        w.run(vec![Event::PointerMoved(help)]);
        for _ in 0..25 {
            w.idle();
        }
        assert!(seen(&mut w, "故障转移和格式转换"));
        assert!(label(&w.idle(), "连接模式有什么区别？").top() > help.y + 16.);
        w.click(help.x, help.y);
        w.run(vec![Event::PointerMoved(pos2(10., 10.))]);
        assert!(seen(&mut w, "连接模式有什么区别"));
        w.key(Key::Escape, Modifiers::NONE);
        click(&mut w, "聚合");
        assert!(seen(&mut w, "模型预览 · 5 个"));
        assert!(seen(&mut w, "已选 2 / 3 家"));
        assert!(seen(&mut w, "主线路固定 · 3 个"));
        click_member(&mut w, "Only Astra");
        assert!(seen(&mut w, "已选 2 / 3 家"));
        click(&mut w, "搜索供应商或客户端");
        w.run(vec![Event::Text("Claude".into())]);
        click(&mut w, "Claude · 工作区");
        assert!(seen(&mut w, "模型预览 · 6 个"));
        let origin = locate(&mut w, "Claude · 工作区");
        assert!(origin.y < locate(&mut w, "下一步").y);
        click(&mut w, "搜索模型或来源");
        w.run(vec![Event::Text("sonnet".into())]);
        assert!(seen(&mut w, "claude-sonnet-5-5"));
        click(&mut w, "下一步");
        assert!(seen(&mut w, "3 家供应商 · 6 个模型"));
        assert!(locate(&mut w, PICK).y < locate(&mut w, RELOAD).y);
        let fields = texts(&w.idle());
        let left = |label: &str| {
            fields
                .iter()
                .rev()
                .find(|(name, _)| name == label)
                .unwrap()
                .1
                .left()
        };
        assert_eq!(left("Only Astra"), left("Pro 500"));
        assert_eq!(left("Pro 500"), left("Claude · 工作区"));
        click(&mut w, "返回编辑");
        click(&mut w, "刷新");
        assert!(seen(&mut w, "模型预览 · 6 个"));
        assert!(seen(&mut w, "已保留你的勾选"));
        assert!(seen(&mut w, "claude-sonnet-5-5"));
        click(&mut w, "下一步");
        assert!(seen(&mut w, "3 家供应商 · 6 个模型"));
        click(&mut w, "完成演示");
        assert!(!w.state.connection.open());
        assert!(!w.state.busy(SAVE));
        assert!(!w.state.core.home.join(".codex/config.toml").exists());
        assert_eq!(w.state.core.proxy_status().unwrap()["running"], false);
        assert!(w.state.core.db.providers(None).unwrap().is_empty());
        println!(
            "演示 {size:?}：问号悬停和点击、双搜索、默认 2 家 5 模型、选入 Claude 3 家 6 模型、返回编辑和刷新通过。"
        );
    }
    click(&mut w, "GPT Native");
    assert!(seen(&mut w, "虚拟路由"));
    assert!(!w.state.cache.contains_key("连接模式.gpt-native"));
    click(&mut w, "前往 Codex 聚合");
    assert_eq!(w.state.client, "codex");
    assert!(w.state.connection.open() && seen(&mut w, "Codex · 选择聚合成员"));
    assert!(seen(&mut w, "已选 2 / 3 家"));
    click(&mut w, "取消");
    assert!(!w.state.core.home.join(".codex/config.toml").exists());
    w.state.core.close().await;
}

#[tokio::test]
async fn tutorial_and_command_palette_find_aggregation_at_minimum_size() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.state.tutorial = true;
    click(&mut w, "  03    直连、路由与聚合");
    assert!(seen(&mut w, "勾选成员、预览模型"));
    locate(&mut w, "下一步");
    click(&mut w, "前往页面");
    assert_eq!(w.state.page, Page::Providers);
    println!("教程已打开供应商页");
    click(&mut w, "聚合");
    locate(&mut w, "下一步");
    click(&mut w, "取消");
    w.state.goto(Page::Proxy);
    w.key(Key::K, Modifiers::COMMAND);
    w.run(vec![Event::Text("聚合".into())]);
    click(&mut w, "供应商连接模式");
    assert_eq!(w.state.page, Page::Providers);
    println!("快速搜索已打开供应商页");
    locate(&mut w, "聚合");
    w.state.core.close().await;
}

#[tokio::test]
async fn official_requires_consent_and_stale_version_cannot_be_confirmed() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    let mut overview = (*w.state.data("overview")).clone();
    for v in overview["liveCliStates"].as_array_mut().unwrap() {
        if v["appType"] == "codex" {
            v["codexOfficial"] = json!(true);
        }
    }
    w.state.put("overview", overview);
    w.state.invalidate(CODEX);
    click(&mut w, "直连");
    assert!(seen(&mut w, "不再使用官方订阅额度"));
    click(&mut w, "完成演示");
    assert!(w.state.connection.open());
    click(&mut w, "我确认从官方订阅切到 API");
    click(&mut w, "完成演示");
    assert!(!w.state.connection.open());
    click(&mut w, "聚合");
    click(&mut w, "下一步");
    click(&mut w, "我确认从官方订阅切到 API");
    let mut changed = (*w.state.data(CODEX)).clone();
    changed["version"] = json!("updated");
    w.state.put(CODEX, changed);
    assert!(seen(&mut w, "请刷新后重新确认"));
    click(&mut w, "完成演示");
    assert!(w.state.connection.open());
    click(&mut w, "刷新");
    click(&mut w, "下一步");
    click(&mut w, "完成演示");
    assert!(w.state.connection.open(), "刷新后不得沿用旧版本勾选的授权");
    click(&mut w, "取消");
    assert!(!w.state.connection.open());
    assert_eq!(
        w.state.core.db.get("connectionAggregates").unwrap(),
        json!({})
    );
    w.state.core.close().await;
}

async fn load(w: &mut Window) {
    for key in ["providers", "status", "overview", CODEX] {
        w.settle(key).await;
    }
    w.idle();
}

async fn apply(w: &mut Window, mode: &str) {
    if mode == "aggregate" {
        locate(w, PICK);
        locate(w, RELOAD);
    }
    click(w, "确认应用");
    w.settle(SAVE).await;
    load(w).await;
    assert!(!w.state.connection.open());
    assert_eq!(w.state.data(CODEX)["mode"], mode);
    if mode == "aggregate" {
        assert!(seen(w, RELOAD), "保存后需要显示重新打开 Codex 的提示");
    }
}

#[tokio::test]
async fn refresh_keeps_manual_deselection_and_never_substitutes_a_same_named_member() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    click(&mut w, "聚合");
    let top = locate(&mut w, "Codex · 选择聚合成员").y;
    let bottom = locate(&mut w, "下一步").y;
    click_member(&mut w, "Pro 500");
    assert!(seen(&mut w, "模型预览 · 3 个"));
    assert_eq!(locate(&mut w, "下一步").y, bottom);
    assert_eq!(locate(&mut w, "Codex · 选择聚合成员").y, top);
    click(&mut w, "刷新");
    assert!(seen(&mut w, "模型预览 · 3 个") && seen(&mut w, "已选 1 / 3 家"));
    click(&mut w, "Claude · 工作区");
    click(&mut w, "下一步");
    click(&mut w, "刷新");
    assert!(seen(&mut w, "模型预览 · 4 个") && seen(&mut w, "已选 2 / 3 家"));
    // 名称、模型、协议全部不变，模拟旧配置被删后创建同名的新供应商。
    let mut rows = (*w.state.data("providers")).clone();
    rows[2]["id"] = json!("other-demo-id");
    w.state.put("providers", rows);
    click(&mut w, "刷新");
    assert!(seen(&mut w, "1 家已选供应商不再可用"));
    assert!(seen(&mut w, "已选 1 / 3 家") && seen(&mut w, "模型预览 · 3 个"));
    click(&mut w, "下一步");
    assert!(seen(&mut w, "1 家供应商 · 3 个模型"));
    click(&mut w, "取消");
    assert_eq!(w.state.core.proxy_status().unwrap()["running"], false);
    println!(
        "小窗编辑区（标题至下一步）高度：5 项与 3 项均为 {:.1}；按编号保留勾选、排除同名替换。",
        bottom - top
    );
    w.state.core.close().await;
}

#[tokio::test]
async fn same_name_members_roundtrip_via_private_api_and_old_takeover_control() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.state.launch.demo = false;
    let c = w.state.core.clone();
    let db = &c.db;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut settings = db.get("proxySettings").unwrap();
    settings["port"] = json!(listener.local_addr().unwrap().port());
    db.set("proxySettings", &settings).unwrap();
    drop(listener);
    let create = |app: &str, name: &str, port: u16| {
        db.create_provider(&json!({"appType":app,"protocol":protocol_for(app),
            "baseUrl":format!("http://127.0.0.1:{port}/v1"),"apiKey":"synthetic-ui-local",
            "name":name,"model":"lab-alpha"}))
            .unwrap()
    };
    let a = create("codex", "重复名称", 41001);
    let b = create("codex", "重复名称", 41002);
    let other = create("claude", "可选来源", 41003);
    db.set_current("codex", s(&a, "id")).unwrap();
    db.set_current("claude", s(&other, "id")).unwrap();
    for k in ["providers", "overview", "status"] {
        w.state.invalidate(k);
    }
    load(&mut w).await;
    assert_eq!(w.state.data(CODEX)["mode"], "direct");
    click(&mut w, "聚合");
    let initial = w.state.data(CODEX);
    let tags = arr(&initial["providers"])
        .iter()
        .map(|p| s(p, "sourceTag"))
        .collect::<Vec<_>>();
    assert_eq!((tags[0].len(), tags[1].len(), tags[2].len()), (8, 8, 0));
    assert_ne!(tags[0], tags[1]);
    let main = format!("重复名称 [{}]", tags[0]);
    let other_label = format!("重复名称 [{}]", tags[1]);
    for name in [&main, &other_label] {
        assert_eq!(
            dialog_texts(&mut w)
                .iter()
                .filter(|(t, _)| t == name)
                .count(),
            2,
            "成员和模型预览都应显示同一短码"
        );
    }
    click(&mut w, "可选来源");
    w.settle(PREVIEW).await;
    assert!(seen(&mut w, "模型预览 · 3 个"));
    assert!(!seen(&mut w, "synthetic-ui-local"));
    click(&mut w, "下一步");
    assert!(seen(&mut w, "3 家供应商 · 3 个模型"));
    assert!(seen(&mut w, &main) && seen(&mut w, &other_label));
    assert_eq!(c.proxy_status().unwrap()["running"], false);
    assert!(!c.home.join(".codex/config.toml").exists());
    apply(&mut w, "aggregate").await;
    let overview = w.idle();
    let primary = label(&overview, "Codex · 聚合主线路");
    assert!(texts(&overview).iter().any(|(text, r)| text == &main
        && (r.left() - primary.left()).abs() < 2.
        && (r.center().y - primary.center().y - 23.).abs() < 2.));
    assert_eq!(
        db.get("connectionAggregates").unwrap()["codex"],
        json!([a["id"], b["id"], other["id"]])
    );
    assert_eq!(c.proxy_status().unwrap()["running"], true);
    assert_eq!(c.proxy_status().unwrap()["takeover"]["claude"], false);
    assert!(c.home.join(".codex/config.toml").is_file());
    click(&mut w, "聚合");
    assert!(!seen(&mut w, RELOAD), "上一轮成功提示仍盖住操作区");
    click(&mut w, "下一步");
    assert!(seen(&mut w, "确认连接方式"));
    click(&mut w, "返回编辑");
    click_member(&mut w, &other_label);
    w.settle(PREVIEW).await;
    click(&mut w, "下一步");
    assert!(seen(&mut w, "移出"));
    apply(&mut w, "aggregate").await;
    assert_eq!(
        db.get("connectionAggregates").unwrap()["codex"],
        json!([a["id"], other["id"]])
    );
    w.size = vec2(1280., 1460.);
    w.state.go_tab(Page::Proxy, 0);
    load(&mut w).await;
    click(&mut w, "编辑聚合");
    assert!(seen(&mut w, "已选 2 / 3 家"));
    click(&mut w, "取消");
    w.state.goto(Page::Providers);
    w.size = vec2(920., 620.);
    load(&mut w).await;
    click(&mut w, "路由");
    assert!(seen(&mut w, &main));
    assert!(seen(&mut w, "将移除聚合专用模型"));
    apply(&mut w, "route").await;
    assert!(
        db.get("connectionAggregates")
            .unwrap()
            .get("codex")
            .is_none()
    );
    click(&mut w, "直连");
    assert!(seen(&mut w, &main));
    apply(&mut w, "direct").await;
    assert_eq!(c.proxy_status().unwrap()["takeover"]["codex"], false);
    assert_eq!(c.proxy_status().unwrap()["requestCount"], 0);
    assert_eq!(db.get("modelRoutes").unwrap(), json!([]));
    println!("同名成员隔离、跨来源、编辑成员、旧接管入口、聚合→路由→直连通过；回环代理请求数 0。");
    c.close().await;
}

#[tokio::test]
async fn same_frame_notifications_do_not_cover_the_first_cancel_or_continue() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    for action in ["下一步", "取消"] {
        w.state.notice(format!("已更新目录。{PICK}{RELOAD}"));
        assert!(seen(&mut w, RELOAD));
        click(&mut w, "聚合");
        assert!(w.state.message.is_none());
        click(&mut w, action);
        if action == "下一步" {
            assert!(seen(&mut w, "确认连接方式"));
            click(&mut w, "取消");
        }
        assert!(!w.state.connection.open());
    }
    w.state.warn("合成错误应留在弹窗内");
    click(&mut w, "聚合");
    let err = locate(&mut w, "合成错误应留在弹窗内");
    assert!(err.y < locate(&mut w, "下一步").y);
    click(&mut w, "取消");
    assert!(!w.state.connection.open());
    assert!(seen(&mut w, "合成错误应留在弹窗内"));
    w.state.core.close().await;
}

#[tokio::test]
async fn long_source_codes_stay_visible_searchable_and_match_preview_and_review() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    let mut rows = (*w.state.data("providers")).clone();
    let name = "同名长线路".repeat(14);
    rows[0]["name"] = json!(&name);
    rows[1]["name"] = json!(&name);
    w.state.put("providers", rows);
    click(&mut w, "聚合");
    let initial = w.state.data(CODEX);
    let tags = arr(&initial["providers"])
        .iter()
        .take(2)
        .map(|p| s(p, "sourceTag"))
        .collect::<Vec<_>>();
    let codes = tags.iter().map(|t| format!("[{t}]")).collect::<Vec<_>>();
    assert!(tags.iter().all(|t| t.len() == 8) && tags[0] != tags[1]);
    let preview = dialog_texts(&mut w);
    for (i, code) in codes.iter().enumerate() {
        let matches = preview
            .iter()
            .filter(|(t, _)| t.starts_with("同名") && t.contains('…') && t.ends_with(code))
            .map(|(_, r)| *r)
            .collect::<Vec<_>>();
        assert!(
            matches.iter().any(|r| r.right() < 460.) && matches.iter().any(|r| r.left() > 460.),
            "长名称导致编号隐藏"
        );
        assert!(
            arr(&initial["models"])
                .iter()
                .filter(|m| m["sourceTag"] == tags[i])
                .all(|m| s(m, "displayName").ends_with(code))
        );
    }
    click(&mut w, "搜索供应商或客户端");
    w.run(vec![Event::Text(tags[1].to_uppercase())]);
    let filtered = dialog_texts(&mut w);
    assert!(
        !filtered
            .iter()
            .any(|(t, r)| t.ends_with(&codes[0]) && r.right() < 460.)
    );
    assert!(
        filtered
            .iter()
            .any(|(t, r)| t.ends_with(&codes[1]) && r.right() < 460.)
    );
    click(&mut w, "下一步");
    for code in &codes {
        let fields = dialog_texts(&mut w);
        let (name, bounds) = fields
            .iter()
            .find(|(t, _)| t.ends_with(code))
            .expect("确认页短码不可见");
        assert!(name.starts_with("同名") && name.contains('…'));
        let client = fields
            .iter()
            .find(|(t, r)| t == "Codex" && (r.center().y - bounds.center().y).abs() < 2.)
            .unwrap()
            .1;
        assert!(
            client.left() - bounds.right() >= 16.,
            "确认页短码和客户端名间隔不够：{bounds:?} / {client:?}"
        );
    }
    click(&mut w, "取消");
    click(&mut w, "路由");
    assert!(
        dialog_texts(&mut w)
            .iter()
            .any(|(t, _)| t.starts_with("同名") && t.ends_with(&codes[0]))
    );
    click(&mut w, "取消");
    w.state.core.close().await;
}

#[tokio::test]
async fn long_source_names_remain_distinct_after_scrolling_review_and_theme_changes() {
    let mut w = Window::open();
    let common = format!(
        "白帆 · {} · 联席工作室演示用供应商 · ",
        "跨客户端多模型长名称联合评审".repeat(3)
    );
    let mut rows = (*w.state.data("providers")).clone();
    let equal = format!(
        "海风 · {} · 海岛工作室内部质量检查组",
        "同名数据".repeat(14)
    );
    for provider in &mut rows.as_array_mut().unwrap()[..2] {
        provider["name"] = json!(equal);
    }
    rows[2]["name"] = json!(format!("{common}甲"));
    rows.as_array_mut().unwrap().push(json!({"id":"extra","appType":"gpt-native","protocol":"openai-responses",
        "name":format!("{common}乙"),"model":"extra-alpha","availableModels":["extra-alpha","extra-omega"],"isCurrent":true,"baseUrl":"https://example.invalid/v1"}));
    w.state.put("providers", rows);
    for glass in [false, true] {
        if glass {
            w.size = vec2(1140., 920.);
            tokio::time::timeout(Duration::from_secs(8), async {
                while !w.state.appearance.ready_to_capture() {
                    w.idle();
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            w.state.appearance.open();
            click(&mut w, "磨砂玻璃");
            click(&mut w, "无壁纸");
            click(&mut w, "应用");
            tokio::time::timeout(Duration::from_secs(8), async {
                while !w.state.appearance.ready_to_capture() || w.state.appearance.is_open() {
                    w.idle();
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        }
        for (size, theme) in [(vec2(920., 620.), "light"), (vec2(1140., 920.), "dark")] {
            w.size = size;
            w.state.apply_theme(theme);
            let home = texts(&w.idle());
            assert_eq!(glass::skin(&w.state.ctx).is_some(), glass);
            let matching = |text: &str, ending: char| {
                text.starts_with("白帆") && text.contains('…') && text.ends_with(ending)
            };
            for end in ['甲', '乙'] {
                assert!(home.iter().any(|(t, _)| matching(t, end)));
            }
            let codex = w.state.data(CODEX);
            let tag = format!("[{}]", s(&codex["providers"][0], "sourceTag"));
            assert_eq!(tag.len(), 10);
            assert!(
                home.iter()
                    .filter(|(t, r)| t.starts_with("海风")
                        && t.ends_with(&tag)
                        && t.contains("检查组")
                        && r.bottom() < size.y)
                    .count()
                    >= 2,
                "首页卡片和摘要应使用相同主线短码"
            );
            click(&mut w, "聚合");
            for end in ['甲', '乙'] {
                let (title, _) = dialog_texts(&mut w)
                    .into_iter()
                    .find(|(t, r)| matching(t, end) && r.right() < size.x / 2.)
                    .unwrap();
                click_member(&mut w, &title);
            }
            let point = locate(&mut w, "模型预览 · 8 个 · 可滚动") + vec2(0., 100.);
            w.run(vec![
                Event::PointerMoved(point),
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0., -205.),
                    modifiers: Modifiers::NONE,
                },
            ]);
            for _ in 0..20 {
                w.idle();
            }
            let fields = dialog_texts(&mut w);
            for end in ['甲', '乙'] {
                let found = fields
                    .iter()
                    .find(|(t, r)| matching(t, end) && r.left() > size.x / 2.)
                    .expect("右侧模型来源尾字不可见");
                assert!(found.1.right() <= size.x - 10.);
            }
            // 滚轮的作用点不是悬停目标。字体和缩放会改变标题与行的距离；
            // 取滚动后最后一个模型的实际文字位置，避免鼠标停在行间空隙。
            let last = fields
                .iter()
                .find(|(text, rect)| text == "extra-omega" && rect.left() > size.x / 2.)
                .expect("未找到滚动后的最后一个模型")
                .1;
            let next_button = label(&w.idle(), "下一步");
            assert!(last.bottom() < next_button.top(), "末项应在按钮上方可见");
            w.run(vec![Event::PointerMoved(last.center())]);
            // 等到该模型的详情确实显示后立即按下按钮。不移开指针、不关提示、不补点。
            let (next, detail) = (0..60)
                .find_map(|_| {
                    let frame = w.run(vec![]);
                    let (_, tip) = texts(&frame).into_iter().find(|(t, _)| {
                        t.contains("客户端模型 ID：") && t.contains("extra-omega")
                    })?;
                    Some((label(&frame, "下一步"), tip))
                })
                .expect("长名悬停应能看到完整来源和客户端模型标识");
            assert!(!detail.intersects(next), "说明文字遮住了下一步");
            w.click(next.center().x, next.center().y);
            let review = dialog_texts(&mut w);
            assert_eq!(
                review[0].0, "Codex · 确认连接方式",
                "滚动后的首击未进入确认页"
            );
            for end in ['甲', '乙'] {
                assert!(review.iter().any(|(t, _)| matching(t, end)));
            }
            let gaps = review
                .iter()
                .filter(|(t, _)| t.starts_with("海风") && t.ends_with(']'))
                .map(|(_, r)| {
                    let client = review
                        .iter()
                        .find(|(label, c)| {
                            label == "Codex" && (c.center().y - r.center().y).abs() < 2.
                        })
                        .expect("来源标题和客户端列未对齐")
                        .1;
                    client.left() - r.right()
                })
                .collect::<Vec<_>>();
            assert_eq!(gaps.len(), 2);
            assert!(gaps.iter().all(|g| *g >= 16.));
            click(&mut w, "取消");
        }
    }
    w.state.core.close().await;
}

#[tokio::test]
async fn fixed_member_positions_survive_scroll_empty_filters_wait_and_refresh() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    let mut rows = (*w.state.data("providers")).clone();
    rows.as_array_mut().unwrap().push(json!({"id":"extra","appType":"gpt-native","protocol":"openai-responses","name":"第四家来源","model":"extra-alpha","availableModels":["extra-alpha","extra-omega"],"baseUrl":"https://example.invalid/v1"}));
    w.state.put("providers", rows);
    click(&mut w, "聚合");
    let origin = |w: &mut Window| {
        [
            locate(w, "Codex · 选择聚合成员").y,
            locate(w, "下一步").y,
            locate(w, "取消").y,
        ]
    };
    let before = origin(&mut w);
    let first = locate(&mut w, "第四家来源");
    click_member(&mut w, "Claude · 工作区");
    assert_eq!(locate(&mut w, "第四家来源"), first);
    assert_eq!(origin(&mut w), before);
    click_member(&mut w, "第四家来源");
    assert!(seen(&mut w, "模型预览 · 8 个 · 可滚动"));
    assert_eq!(origin(&mut w), before);
    let wheel_pos = locate(&mut w, "模型预览 · 8 个 · 可滚动") + vec2(0., 100.);
    w.run(vec![
        Event::PointerMoved(wheel_pos),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -210.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        w.idle();
    }
    assert!(locate(&mut w, "extra-omega").y < before[1] - 24.);
    assert_eq!(origin(&mut w), before);
    click(&mut w, "搜索模型或来源");
    w.run(vec![Event::Text("无匹配模型".into())]);
    click(&mut w, "搜索供应商或客户端");
    w.run(vec![Event::Text("无匹配来源".into())]);
    assert_eq!(
        texts(&w.idle())
            .iter()
            .filter(|(t, _)| t == "没有匹配项")
            .count(),
        2
    );
    assert!(!seen(&mut w, "可滚动"), "空结果不应提示仍有隐藏项目");
    assert_eq!(origin(&mut w), before);
    w.state.cache.get_mut(PREVIEW).unwrap().busy = true;
    assert!(seen(&mut w, "正在读取模型"));
    assert_eq!(origin(&mut w), before);
    w.state.cache.get_mut(PREVIEW).unwrap().busy = false;
    click(&mut w, "刷新");
    assert_eq!(origin(&mut w), before);
    click(&mut w, "取消");
    click(&mut w, "Gemini CLI");
    click(&mut w, "聚合");
    assert!(
        locate(&mut w, "下一步").y - locate(&mut w, "Gemini CLI · 选择聚合成员").y
            < before[1] - before[0] - 150.
    );
    println!(
        "920×620 编辑区：标题/下一步/取消 y={before:?}，增减、搜索、异步等待、刷新保持一致，滚轮能到第八项。"
    );
    w.state.core.close().await;
}

#[tokio::test]
async fn rejected_write_stays_open_without_starting_proxy_until_refresh() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.state.launch.demo = false;
    let c = w.state.core.clone();
    let tcp = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut settings = c.db.get("proxySettings").unwrap();
    settings["port"] = json!(tcp.local_addr().unwrap().port());
    c.db.set("proxySettings", &settings).unwrap();
    let row =
        c.db.create_provider(
            &json!({"appType":"codex","protocol":"openai-responses","name":"测试主线路",
        "model":"demo-alpha","baseUrl":"http://127.0.0.1:49650/v1","apiKey":"offline-placeholder"}),
        )
        .unwrap();
    let id = s(&row, "id");
    c.db.set_current("codex", id).unwrap();
    for key in ["status", "providers", "overview"] {
        w.state.invalidate(key);
    }
    load(&mut w).await;
    click(&mut w, "聚合");
    click(&mut w, "下一步");
    c.db.update_provider(id, &json!({"name":"已更名的主线路"}))
        .unwrap();
    click(&mut w, "确认应用");
    tokio::time::timeout(Duration::from_secs(4), async {
        while w.state.busy(SAVE) {
            tokio::time::sleep(Duration::from_millis(4)).await;
            w.idle();
        }
    })
    .await
    .unwrap();
    assert!(seen(&mut w, "未能应用") && seen(&mut w, "刷新"));
    assert!(!seen(&mut w, "offline-placeholder"));
    assert_eq!(c.proxy_status().unwrap()["running"], false);
    assert!(!c.home.join(".codex/config.toml").exists());
    assert!(w.state.connection.open());
    click(&mut w, "刷新");
    w.settle(CODEX).await;
    assert!(seen(&mut w, "已更名的主线路"));
    assert!(!seen(&mut w, "未能应用"));
    click(&mut w, "取消");
    assert_eq!(c.db.get("connectionAggregates").unwrap(), json!({}));
    c.close().await;
}

#[tokio::test]
async fn many_members_stay_searchable_and_do_not_hide_the_last_action() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    let providers=(0..72).map(|n|json!({"appType":"codex","id":format!("fixture-{n}"),
        "name":format!("样本供应商{n:02}・{}","长名称".repeat(22)),"protocol":"openai-responses",
        "isCurrent":n==0,"model":format!("text-example-{n:02}"),"baseUrl":"https://example.invalid/v1"})).collect();
    w.state.put("providers", Value::Array(providers));
    w.state.invalidate(CODEX);
    click(&mut w, "聚合");
    assert!(seen(&mut w, "模型预览 · 72 个"));
    let before = locate(&mut w, "下一步");
    click(&mut w, "搜索供应商或客户端");
    w.run(vec![Event::Text("供应商71".into())]);
    let (name, pos) = texts(&w.idle())
        .into_iter()
        .find(|(s, p)| s.starts_with("样本供应商71") && p.left() < w.size.x / 2.)
        .expect("最后一个成员应当可搜索");
    assert!(name.contains("长名称"));
    w.click(pos.center().x, pos.center().y);
    assert!(seen(&mut w, "模型预览 · 71 个"));
    click(&mut w, "搜索模型或来源");
    w.run(vec![Event::Text("text-example-70".into())]);
    assert!(seen(&mut w, "text-example-70"));
    assert!((locate(&mut w, "下一步").y - before.y).abs() < 3.);
    click(&mut w, "下一步");
    assert!(seen(&mut w, "71 家供应商 · 71 个模型"));
    locate(&mut w, RELOAD);
    click(&mut w, "取消");
    assert!(!w.state.connection.open());
    assert_eq!(w.state.core.proxy_status().unwrap()["running"], false);
    w.state.core.close().await;
}
