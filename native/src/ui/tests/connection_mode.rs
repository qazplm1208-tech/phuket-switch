//! 真正向 egui 投递鼠标和键盘事件。所有写入均在隔离测试目录，不发送模型请求。
use super::*;

const CODEX: &str = "连接模式.codex";
const SAVE: &str = "应用连接模式";
const RELOAD: &str = "若 /model 未更新，请完全退出并重新打开 Codex，再选择模型。";
const PREVIEW: &str = "预览聚合目录";

fn locate(w: &mut Window, text: &str) -> Pos2 {
    let rect = texts(&w.idle())
        .into_iter()
        .rev()
        .filter(|(t, _)| t == text)
        .min_by_key(|(_, pos)| {
            if text.starts_with('#') {
                pos.left() as i32
            } else {
                0
            }
        })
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

fn seen(w: &mut Window, text: &str) -> bool {
    texts(&w.idle()).iter().any(|(t, _)| t.contains(text))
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
        w.click(help.x, help.y);
        w.run(vec![Event::PointerMoved(pos2(10., 10.))]);
        assert!(seen(&mut w, "连接模式有什么区别"));
        w.key(Key::Escape, Modifiers::NONE);
        click(&mut w, "聚合");
        assert!(seen(&mut w, "模型预览 · 5 个"));
        assert!(seen(&mut w, "已选 2 / 3 家"));
        click(&mut w, "Only Astra");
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
        click(&mut w, "返回编辑");
        click(&mut w, "刷新");
        assert!(seen(&mut w, "模型预览 · 5 个"));
        click(&mut w, "下一步");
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
    assert!(seen(&mut w, "#1  重复名称") && seen(&mut w, "#2  重复名称"));
    click(&mut w, "可选来源");
    w.settle(PREVIEW).await;
    assert!(seen(&mut w, "模型预览 · 3 个"));
    assert!(!seen(&mut w, "synthetic-ui-local"));
    click(&mut w, "下一步");
    assert!(seen(&mut w, "3 家供应商 · 3 个模型"));
    assert_eq!(c.proxy_status().unwrap()["running"], false);
    assert!(!c.home.join(".codex/config.toml").exists());
    apply(&mut w, "aggregate").await;
    assert_eq!(
        db.get("connectionAggregates").unwrap()["codex"],
        json!([a["id"], b["id"], other["id"]])
    );
    assert_eq!(c.proxy_status().unwrap()["running"], true);
    assert_eq!(c.proxy_status().unwrap()["takeover"]["claude"], false);
    assert!(c.home.join(".codex/config.toml").is_file());
    click(&mut w, "聚合");
    click(&mut w, "#2  重复名称");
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
    assert!(seen(&mut w, "将移除聚合专用模型"));
    apply(&mut w, "route").await;
    assert!(
        db.get("connectionAggregates")
            .unwrap()
            .get("codex")
            .is_none()
    );
    click(&mut w, "直连");
    apply(&mut w, "direct").await;
    assert_eq!(c.proxy_status().unwrap()["takeover"]["codex"], false);
    assert_eq!(c.proxy_status().unwrap()["requestCount"], 0);
    assert_eq!(db.get("modelRoutes").unwrap(), json!([]));
    println!("同名成员隔离、跨来源、编辑成员、旧接管入口、聚合→路由→直连通过；回环代理请求数 0。");
    c.close().await;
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
