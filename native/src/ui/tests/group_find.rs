//! 使用合成目录，只投递 egui 事件；不得为了搜索发请求、修改客户端或创建密钥。
use super::*;

fn locate(w: &mut Window, text: &str) -> Rect {
    let frame = texts(&w.idle());
    let rect = frame
        .iter()
        .rev()
        .find(|(s, _)| s == text)
        .or_else(|| frame.iter().rev().find(|(s, _)| s.contains(text)))
        .unwrap_or_else(|| panic!("找不到控件：{text}"))
        .1;
    assert!(
        Rect::from_min_size(Pos2::ZERO, w.size).contains_rect(rect),
        "控件不在窗口内：{text} {rect:?}"
    );
    rect
}

fn click(w: &mut Window, text: &str) {
    let pos = locate(w, text).center();
    w.click(pos.x, pos.y);
}

fn open(w: &mut Window, text: &str) {
    w.key(Key::K, Modifiers::COMMAND);
    assert!(w.state.search.is_some());
    w.run(vec![Event::Text(text.to_owned())]);
    w.idle();
}

fn verify(w: &Window, base: &Value, start: u64) {
    assert_eq!(w.state.data_epoch, start, "只读查找不应派发请求");
    assert_eq!(w.state.data("providers").as_ref(), base);
    assert!(w.state.core.db.snapshot().unwrap().is_empty());
    assert!(w.state.core.db.providers(None).unwrap().is_empty());
    assert!(!w.state.core.home.join(".codex/config.toml").exists());
    assert_eq!(w.state.client, "codex");
    assert!(w.state.modal.is_none() && !w.state.connection.open());
    assert!(!w.state.groups.protects_draft(w.state.tab));
    assert!(!w.state.cache.contains_key("分组.添加供应商"));
    assert!(!w.state.cache.contains_key("分组.新建密钥"));
}

fn demo(id: i64, title: &str, model: &str) -> Value {
    crate::cloud::example_group(json!({
        "id":id,"name":title,"status":"active","platform":"openai",
        "models":[{"name":model},{"name":model}]
    }))
}

#[tokio::test]
async fn image_group_numbers_and_catalog_entry_navigate_without_creating_anything() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.idle();
    let start = w.state.data_epoch;
    let before = w.state.data("providers");
    for (query, id, title) in [
        ("生图-image", 32, "生图-image"),
        ("Gpt-image-2", 32, "生图-image"),
        ("#155", 155, "Only Astra"),
        ("155", 155, "Only Astra"),
        ("＃32", 32, "生图-image"),
        ("＃３２", 32, "生图-image"),
        ("#32   gpt-image", 32, "生图-image"),
    ] {
        open(&mut w, query);
        let target = format!("分组 #{id}");
        locate(&mut w, &target);
        assert_eq!(
            texts(&w.idle())
                .iter()
                .filter(|(s, _)| s == &target)
                .count(),
            1
        );
        if query == "生图-image" {
            click(&mut w, &target);
        } else {
            w.key(Key::Enter, Modifiers::NONE);
        }
        assert_eq!((w.state.page, w.state.tab), (Page::Groups, 0));
        locate(&mut w, "已定位");
        locate(&mut w, title);
        let num = locate(&mut w, &format!("#{id}"));
        assert!(num.top() > 45.);
        if id == 32 {
            locate(&mut w, "配置原生生图");
        }
        if query == "Gpt-image-2" {
            locate(&mut w, "目录模型 · gpt-image-2");
        }
        verify(&w, &before, start);
        click(&mut w, "退出定位");
        locate(&mut w, "查找分组、编号或模型");
    }
    open(&mut w, "分组广场");
    locate(&mut w, "1 / 1");
    w.key(Key::Enter, Modifiers::NONE);
    locate(&mut w, "分组目录");
    verify(&w, &before, start);
    w.state.core.close().await;
}

#[tokio::test]
async fn editing_and_shortcuts_preserve_identity_on_refresh_and_reorder() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    let mut data = json!({"groups": [
        demo(8201,"同名测试","lab-common"),
        demo(8202,"同名测试","lab-common"),
        demo(8203,"同名测试","lab-common")
    ]});
    w.state.put("groups", data.clone());
    w.idle();
    let start = w.state.data_epoch;
    let before = w.state.data("providers");
    open(&mut w, "lab-common");
    w.key(Key::ArrowDown, Modifiers::NONE);
    locate(&mut w, "2 / 3");
    let old_focus = w.state.ctx.memory(|m| m.focused());
    data["groups"].as_array_mut().unwrap().swap(0, 1);
    w.state.put("groups", data.clone());
    locate(&mut w, "1 / 3");
    assert_eq!(w.state.ctx.memory(|m| m.focused()), old_focus);
    // 内容相同的新快照不能吞掉同帧回车。
    w.state.put("providers", (*before).clone());
    w.state.put("groups", data.clone());
    w.key(Key::Enter, Modifiers::NONE);
    locate(&mut w, "#8202");
    locate(&mut w, "已定位");
    assert!(!texts(&w.idle()).iter().any(|(s, _)| s == "#8201"));
    data["groups"][0]["models"] = json!([]);
    w.state.put("groups", data.clone());
    locate(&mut w, "原分组或模型已变化");
    assert!(!texts(&w.idle()).iter().any(|(s, _)| s == "添加为供应商"));
    click(&mut w, "退出定位");
    open(&mut w, "同名测试");
    w.key(Key::ArrowDown, Modifiers::NONE);
    data["groups"].as_array_mut().unwrap().remove(1);
    w.state.put("groups", data);
    w.key(Key::Enter, Modifiers::NONE);
    locate(&mut w, "结果已变化");
    assert!(w.state.search.is_some());
    w.key(Key::Escape, Modifiers::NONE);
    verify(&w, &before, start);
    w.state.core.close().await;
}

fn key_press(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

#[tokio::test]
async fn cold_start_and_late_directory_do_not_assume_data_or_send_requests() {
    let mut w = Window::open();
    w.idle();
    w.state.invalidate("groups");
    w.state.invalidate("account");
    let before = w.state.data("providers");
    let start = w.state.data_epoch;
    open(&mut w, "gpt-image-2");
    locate(&mut w, "分组目录尚未读取");
    w.key(Key::Enter, Modifiers::NONE);
    assert!(w.state.search.is_some());
    assert!(!w.state.cache.contains_key("groups"));
    click(&mut w, "前往分组广场");
    locate(&mut w, "加载分组目录");
    assert!(!w.state.cache.contains_key("groups") && !w.state.cache.contains_key("account"));
    assert!(!texts(&w.idle()).iter().any(|(s, _)| s == "没有匹配的分组"));
    w.state.cache.entry("groups".into()).or_default().busy = true;
    open(&mut w, "gpt-image-2");
    locate(&mut w, "分组目录正在读取");
    w.state.put(
        "groups",
        json!({"groups":[demo(32,"生图-image","gpt-image-2")]}),
    );
    w.key(Key::Enter, Modifiers::NONE);
    assert!(
        w.state.search.is_some(),
        "刚到达的结果不能替用户执行此前的回车"
    );
    locate(&mut w, "结果已变化");
    w.key(Key::ArrowDown, Modifiers::NONE);
    w.key(Key::Enter, Modifiers::NONE);
    locate(&mut w, "已定位");
    locate(&mut w, "目录模型 · gpt-image-2");
    verify(&w, &before, start);
    w.state.core.close().await;
}

#[tokio::test]
async fn ime_composition_is_not_navigation_and_the_catalog_uses_the_same_filter() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.idle();
    let before = w.state.data("providers");
    let start = w.state.data_epoch;
    w.key(Key::K, Modifiers::COMMAND);
    w.run(vec![
        Event::Ime(egui::ImeEvent::Enabled),
        Event::Ime(egui::ImeEvent::Preedit("生图".into())),
    ]);
    w.key(Key::ArrowDown, Modifiers::NONE);
    w.key(Key::Enter, Modifiers::NONE);
    assert!(w.state.search.is_some());
    w.run(vec![
        Event::Ime(egui::ImeEvent::Commit("生图".into())),
        key_press(Key::Enter),
    ]);
    w.run(vec![Event::Ime(egui::ImeEvent::Disabled)]);
    assert!(w.state.search.is_some());
    let first = locate(&mut w, "生图适配");
    let second = locate(&mut w, "分组 #32");
    assert!(first.top() < second.top(), "快捷指令仍优先于同等级的分组");
    w.run(vec![Event::Text(" gPt-image-2".into())]);
    assert!(w.state.search.is_some());
    locate(&mut w, "1 / 1");
    w.key(Key::Enter, Modifiers::NONE);
    locate(&mut w, "目录模型 · gpt-image-2");
    w.key(Key::Escape, Modifiers::NONE);
    click(&mut w, "查找分组、编号或模型");
    w.run(vec![Event::Text("#32 gPt-image".into())]);
    locate(&mut w, "匹配 1 个分组");
    locate(&mut w, "配置原生生图");
    click(&mut w, "清空筛选");
    locate(&mut w, "查找分组、编号或模型");
    verify(&w, &before, start);
    w.state.core.close().await;
}

#[tokio::test]
async fn unavailable_models_and_private_or_ambiguous_directory_fields_are_not_actions() {
    let mut w = Window::open();
    w.state.goto(Page::Lab);
    let mut row = demo(8210, "测试空间", "quota-offline");
    row["models"] = json!([
        {"name":"quota-offline","operating_access":{"allowed":false}},
        {"name":"quota-offline","operating_access":{"allowed":false}},
        {"name":"https://private.invalid/key"},{"name":"Bearer invented"},
        {"name":"example@invalid.net"},{"name":"C:\\Users\\private"}
    ]);
    row["description"] = json!("private-note");
    row["operating_access"] = json!({"allowed":false,"reason":"private-reason"});
    let data = json!({"authenticated":true,"groups":[
        row,demo(8211,"https://private.invalid","blocked-source"),
        demo(8212,"相同编号甲","blocked-source"), demo(8212,"相同编号乙","blocked-source"),
        demo(129,"暂未开放","blocked-source")
    ]});
    w.state
        .put("auth", json!({"authenticated":true,"account":{"id":7}}));
    w.state.put("groups", data.clone());
    w.state.invalidate("account");
    w.idle();
    let before = w.state.data("providers");
    let start = w.state.data_epoch;
    let mut matches = groups::catalog::find::Matches::default();
    for term in [
        "private",
        "blocked-source",
        "invented",
        "invalid.net",
        "相同编号",
        "暂未开放",
    ] {
        matches.update(&w.state, term);
        assert!(
            matches.rows.is_empty(),
            "不可用或非展示字段不应构成查找目标"
        );
    }
    open(&mut w, "quota-offline");
    locate(&mut w, "1 / 1");
    locate(&mut w, "目录模型 · quota-offline · 受限");
    assert!(!texts(&w.idle()).iter().any(|(s, _)| s.contains("private-")));
    w.state
        .put("auth", json!({"authenticated":true,"account":{"id":8}}));
    w.key(Key::Enter, Modifiers::NONE);
    assert!(w.state.search.is_some());
    locate(&mut w, "登录状态已变化");
    assert!(!texts(&w.idle()).iter().any(|(s, _)| s == "分组 #8210"));
    w.state.put("auth", json!({"authenticated":false}));
    w.key(Key::Enter, Modifiers::NONE);
    locate(&mut w, "登录状态已变化");
    assert!(!texts(&w.idle()).iter().any(|(s, _)| s == "分组 #8210"));
    w.key(Key::Escape, Modifiers::NONE);
    w.state
        .put("auth", json!({"authenticated":true,"account":{"id":9}}));
    w.state.put("groups", data);
    open(&mut w, "#8210");
    w.key(Key::Enter, Modifiers::NONE);
    locate(&mut w, "账号受限");
    assert!(
        !w.state.cache.contains_key("account"),
        "查看已加载分组不应请求账户"
    );
    verify(&w, &before, start);
    w.state.core.close().await;
}

#[tokio::test]
async fn provider_binding_is_never_abandoned_by_quick_navigation() {
    let mut w = Window::open();
    w.state.put(
        "groups",
        json!({"groups":[demo(9101,"草稿分组","sample-a")]}),
    );
    w.state.goto(Page::Groups);
    w.idle();
    let before = w.state.data("providers");
    let start = w.state.data_epoch;
    click(&mut w, "添加为供应商");
    locate(&mut w, "返回");
    assert!(w.state.groups.protects_draft(0));
    w.key(Key::K, Modifiers::COMMAND);
    w.run(vec![Event::Text("配置备份".into()), key_press(Key::Enter)]);
    assert!(w.state.search.is_none() && w.state.groups.protects_draft(0));
    assert_eq!(w.state.page, Page::Groups);
    click(&mut w, "返回");
    verify(&w, &before, start);
    w.state.core.close().await;
}

#[tokio::test]
async fn deep_list_same_names_cached_filters_and_category_do_not_hide_the_selected_card() {
    let mut w = Window::open();
    w.size = vec2(920., 620.);
    w.state.apply_theme("dark");
    let data = json!({"groups":(0..225).map(|n|
        demo(9000+n,"相同名称的远端组",&format!("sample-gpt-{n:03}"))
    ).collect::<Vec<_>>()});
    w.state.put("groups", data.clone());
    w.state.goto(Page::Groups);
    w.idle();
    let start = w.state.data_epoch;
    let before = w.state.data("providers");
    click(&mut w, "生图适配");
    click(&mut w, "查找分组、编号或模型");
    w.run(vec![Event::Text("先前筛选".into())]);
    locate(&mut w, "没有匹配的分组");
    open(&mut w, "相同名称");
    w.run((0..197).map(|_| key_press(Key::ArrowDown)).collect());
    let selected = locate(&mut w, "分组 #9197");
    let count = locate(&mut w, "198 / 225");
    assert!(selected.bottom() < count.top());
    assert!(
        texts(&w.idle())
            .iter()
            .filter(|(s, _)| s.starts_with("分组 #"))
            .count()
            <= 10
    );
    w.state.put("groups", data);
    w.key(Key::Enter, Modifiers::NONE);
    locate(&mut w, "#9197");
    locate(&mut w, "已定位");
    locate(&mut w, "添加为供应商");
    assert_eq!(
        texts(&w.idle())
            .iter()
            .filter(|(s, _)| s == "添加为供应商")
            .count(),
        1
    );
    verify(&w, &before, start);
    w.state.core.close().await;
}
