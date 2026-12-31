//! 合成演示数据和内存窗口：点选、键入和滚动均走真实 egui 控件，不执行保存。
use super::*;

// 同名文字有时同时出现在背后的供应商页，弹窗和菜单最后绘制。
fn visible(rows: &[(String, Rect)], label: &str) -> Rect {
    rows.iter()
        .rev()
        .find(|(text, _)| text.trim() == label)
        .unwrap_or_else(|| panic!("弹窗中未找到 {label}"))
        .1
}

fn hit(w: &mut Panel, label: &str) {
    let pos = visible(&w.idle(), label).center();
    assert!(
        Rect::from_min_size(Pos2::ZERO, w.size).contains(pos),
        "弹窗控件超出窗口：{label}"
    );
    w.press_at(pos);
}

fn type_in(w: &mut Panel, label: &str, text: &str) {
    hit(w, label);
    w.render(vec![Event::Text(text.to_owned())]);
}

// 直接找该名称右边实际绘出的独立叉号，不以整个列表项中心替代移除动作。
fn remove_mark(rows: &[(String, Rect)], label: &str) -> Option<Rect> {
    let name = visible(rows, label);
    rows.iter().find_map(|(text, rect)| {
        (text == "×"
            && (rect.center().y - name.center().y).abs() < 2.
            && (0. ..32.).contains(&(rect.center().x - name.right())))
        .then_some(*rect)
    })
}

fn key(w: &mut Panel, key: egui::Key) {
    for pressed in [true, false] {
        w.render(vec![Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
    }
    w.idle();
}

fn focus_at(w: &Panel, pos: Pos2) -> bool {
    w.app
        .ctx
        .memory(|m| m.focused())
        .and_then(|id| w.app.ctx.read_response(id))
        .is_some_and(|r| r.rect.contains(pos))
}

#[tokio::test]
async fn add_form_aligns_fits_and_keeps_manual_credentials_private() {
    let mut w = Panel::new();
    w.click("＋  添加配置");
    for size in [vec2(920., 620.), vec2(1140., 760.), vec2(1460., 948.)] {
        w.size = size;
        let rows = w.idle();
        let close = visible(&rows, "关闭");
        let save = visible(&rows, "保存配置");
        assert!(close.top() > 0. && save.bottom() < size.y);
        let mut last = close.bottom();
        let left = visible(&rows, "配置来源").left();
        for label in [
            "配置来源",
            "显示名称",
            "服务地址",
            "API 密钥",
            "默认模型",
            "备注",
            "请求速度",
            "备用线路",
        ] {
            let rect = visible(&rows, label);
            assert!(
                (rect.left() - left).abs() < 1.
                    && rect.top() > last
                    && rect.bottom() + 12. < save.top(),
                "{size:?} {label} 排版异常：{rect:?}"
            );
            last = rect.bottom();
        }
        let x = visible(&rows, "例如：日常开发").left();
        for entry in [
            "https://example.com/v1",
            "请输入与服务地址匹配的密钥",
            "输入模型 ID 或留空跟随客户端",
            "可选",
        ] {
            assert!((visible(&rows, entry).left() - x).abs() < 1.);
        }
        assert!(!rows.iter().any(|(text, _)| text == "向下滚动查看更多选项"));
    }
    w.size = vec2(920., 620.);
    type_in(&mut w, "例如：日常开发", "本地合成");
    type_in(
        &mut w,
        "https://example.com/v1",
        "https://example.invalid/v1",
    );
    assert!(
        !w.app
            .providers
            .editor
            .as_ref()
            .unwrap()
            .save_enabled(None, false)
    );
    let fake = "仅测试密码遮罩";
    type_in(&mut w, "请输入与服务地址匹配的密钥", fake);
    assert!(!w.idle().iter().any(|(text, _)| text.contains(fake)));
    type_in(&mut w, "可选", "临时备注");
    hit(&mut w, "单独设置该供应商速度");
    hit(&mut w, "UltraFast");
    hit(&mut w, "参与故障转移");
    type_in(&mut w, "输入模型 ID 或留空跟随客户端", "demo-small");
    hit(&mut w, "加入列表");
    let draft = w.app.providers.editor.as_ref().unwrap();
    assert!(draft.save_enabled(None, false));
    let body = draft.form(None);
    assert!(body["apiKey"] == fake);
    assert_eq!(body["model"], "demo-small");
    assert_eq!(body["availableModels"], json!(["demo-small"]));
    assert_eq!(body["notes"], "临时备注");
    assert_eq!(body["inFailoverQueue"], true);
    assert_eq!(body["codexFastConfig"]["speedMode"], "ultrafast");
    hit(&mut w, "放弃修改");
    assert!(w.app.providers.editor.is_none());
    w.app.core.close().await;
}

#[tokio::test]
async fn edit_uses_a_single_default_model_and_preserves_the_saved_key() {
    let mut w = Panel::new();
    w.click("编辑");
    let rows = w.idle();
    assert!(
        !rows
            .iter()
            .any(|(label, _)| label == "向下滚动查看更多选项" || label.contains("下方还有选项"))
    );
    for label in [
        "配置来源",
        "备注",
        "已全部加入",
        "刷新模型",
        "留空保留已保存的密钥",
        "优先级",
    ] {
        visible(&rows, label);
    }
    hit(&mut w, "选择模型");
    hit(&mut w, "gpt-6.2-astra");
    let state = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(state.model, "gpt-6.2-astra");
    assert!(state.save_enabled(None, false));
    assert!(state.form(None).get("apiKey").is_none());
    hit(&mut w, "可用模型 · 3");
    let before = w.app.providers.editor.as_ref().unwrap().models.clone();
    assert_eq!(before.len(), 3);
    hit(&mut w, "gpt-6.2-astra");
    let state = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(state.models, before, "点当前模型的文字不能移除");
    assert_eq!(state.model, "gpt-6.2-astra");
    let rows = w.idle();
    assert!(remove_mark(&rows, "gpt-6.2-astra").is_none());
    let previous_cross = remove_mark(&rows, "gpt-6-astra").unwrap().center();
    hit(&mut w, "gpt-6-astra");
    assert_eq!(
        w.app.providers.editor.as_ref().unwrap().model,
        "gpt-6-astra"
    );
    let rows = w.idle();
    assert!(remove_mark(&rows, "gpt-6-astra").is_none());
    w.press_at(previous_cross);
    let state = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(state.models, before, "切成默认后原叉号位置必须受保护");
    assert_eq!(state.model, "gpt-6-astra");
    hit(&mut w, "gpt-6.2-astra");
    let cross = remove_mark(&w.idle(), "gpt-6-astra").unwrap().center();
    assert!(cross.distance(previous_cross) < 1.);
    w.press_at(cross);
    let draft = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(draft.models.len(), 2);
    assert_eq!(draft.models, ["gpt-6.3-astra", "gpt-6.2-astra"]);
    assert_eq!(draft.form(None)["model"], "gpt-6.2-astra");
    hit(&mut w, "关闭");
    visible(&w.idle(), DISCARD);
    key(&mut w, egui::Key::Escape);
    let retained = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(retained.model, "gpt-6.2-astra");
    assert_eq!(retained.models, ["gpt-6.3-astra", "gpt-6.2-astra"]);
    hit(&mut w, "关闭");
    hit(&mut w, "放弃并关闭");
    assert!(w.app.providers.editor.is_none());
    w.click("编辑");
    assert_eq!(w.app.providers.editor.as_ref().unwrap().models, before);
    assert_eq!(
        w.app.providers.editor.as_ref().unwrap().model,
        "gpt-6.3-astra"
    );
    w.app.core.close().await;
}

#[tokio::test]
async fn keyboard_selects_independently_and_skips_removing_the_default() {
    let mut w = Panel::new();
    w.click("编辑");
    hit(&mut w, "可用模型 · 3");
    let rows = w.idle();
    let name = visible(&rows, "gpt-6.2-astra").center();
    let next = visible(&rows, "gpt-6-astra").center();
    let remove = remove_mark(&rows, "gpt-6-astra").unwrap().center();
    for _ in 0..25 {
        if focus_at(&w, name) {
            break;
        }
        key(&mut w, egui::Key::Tab);
    }
    assert!(focus_at(&w, name), "Tab 必须可以独立聚焦名称");
    key(&mut w, egui::Key::Enter);
    key(&mut w, egui::Key::Space);
    let state = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(state.model, "gpt-6.2-astra");
    assert_eq!(state.models.len(), 3);
    key(&mut w, egui::Key::Tab);
    assert!(focus_at(&w, next), "默认项的勾不能是删除按钮");
    key(&mut w, egui::Key::Tab);
    assert!(focus_at(&w, remove), "非默认项的叉号可以单独聚焦");
    key(&mut w, egui::Key::Space);
    let state = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(state.model, "gpt-6.2-astra");
    assert_eq!(state.models, ["gpt-6.3-astra", "gpt-6.2-astra"]);
    w.app.core.close().await;
}

#[tokio::test]
async fn model_actions_trim_input_keep_similar_ids_distinct_and_fit_short_window() {
    let mut w = Panel::new();
    w.app.edit_provider(None);
    hit(&mut w, "加入列表");
    assert!(w.app.providers.editor.as_ref().unwrap().models.is_empty());
    type_in(&mut w, "输入模型 ID 或留空跟随客户端", "  tiny  ");
    hit(&mut w, "加入列表");
    hit(&mut w, "加入列表");
    let state = w.app.providers.editor.as_mut().unwrap();
    assert_eq!(state.models, ["tiny"]);
    let shared = "family".repeat(24);
    let ending = "version".repeat(20);
    let a = format!("{shared}a{ending}");
    let b = format!("{shared}b{ending}");
    let c = format!("{shared}-hangzhou");
    state.models.extend([a.clone(), b.clone(), c.clone()]);
    hit(&mut w, "选择模型");
    let menu = w.idle();
    let (title, rect) = menu
        .iter()
        .find(|(t, _)| t.ends_with("hangzhou") && t.contains('…'))
        .expect("菜单中应保留模型末尾");
    assert!(title.starts_with("family") && rect.width() < 270.);
    w.press_at(rect.center());
    assert_eq!(w.app.providers.editor.as_ref().unwrap().model, c);
    hit(&mut w, "可用模型 · 4");
    let rows = w.idle();
    let right = visible(&rows, "加入列表").right() + 7.;
    let mut marks = Vec::new();
    for suffix in ["#2", "#3"] {
        let (name, rect) = rows
            .iter()
            .find(|(t, _)| t.ends_with(suffix) && t.contains('…'))
            .expect("缩写相同的模型需可区分");
        let mark = remove_mark(&rows, name).expect("叉号不能换到下一行");
        assert!(name.starts_with("family") && name.contains("version"));
        assert!(rect.right() < mark.left() && mark.right() <= right);
        marks.push(mark.center());
    }
    assert!(marks[0].y < marks[1].y);
    w.press_at(marks[1]);
    let state = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(state.models, ["tiny".to_owned(), a, c.clone()]);
    assert_eq!(state.model, c);
    hit(&mut w, "可用模型 · 3");
    assert!(!w.app.providers.editor.as_ref().unwrap().models_open);
    w.app.core.close().await;
}

#[tokio::test]
async fn long_model_list_scrolls_without_hiding_actions_or_reopening_at_bottom() {
    let mut w = Panel::new();
    w.app.edit_provider(None);
    let state = w.app.providers.editor.as_mut().unwrap();
    state.models = (0..40)
        .map(|i| format!("合成模型-{i:02}-{}", "长线路".repeat(8)))
        .collect();
    hit(&mut w, "可用模型 · 40");
    let rows = w.idle();
    visible(&rows, "请填写显示名称  ·  下方还有选项");
    let footer = visible(&rows, "保存配置");
    let close = visible(&rows, "关闭");
    let pointer = pos2(460., 315.);
    w.render(vec![
        Event::PointerMoved(pointer),
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -2600.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..24 {
        w.idle();
    }
    let after = w.idle();
    assert!(
        !after
            .iter()
            .any(|(label, _)| label == "向下滚动查看更多选项" || label.contains("下方还有选项"))
    );
    assert!(
        visible(&after, "保存配置")
            .center()
            .distance(footer.center())
            < 1.
    );
    assert!(visible(&after, "关闭").center().distance(close.center()) < 1.);
    assert!(visible(&after, "备注").bottom() < footer.top());
    type_in(&mut w, "可选", "末尾可输入");
    assert_eq!(w.app.providers.editor.as_ref().unwrap().notes, "末尾可输入");
    hit(&mut w, "放弃修改");
    w.app.edit_provider(None);
    let rows = w.idle();
    assert!(visible(&rows, "配置来源").top() > visible(&rows, "关闭").bottom());
    assert!(w.app.providers.editor.as_ref().unwrap().notes.is_empty());
    hit(&mut w, "浏览分组广场");
    assert!(w.app.providers.editor.is_none() && w.app.page == Page::Groups);
    w.app.core.close().await;
}

#[tokio::test]
async fn switching_client_preserves_protocol_picker_and_claude_mapping() {
    let mut w = Panel::new();
    w.app.edit_provider(None);
    let client = visible(&w.idle(), "客户端");
    w.press_at(client.right_center() + vec2(36., 0.));
    let option = visible(&w.idle(), "DeepSeek Harness");
    assert!(
        option.left() > client.right() && option.top() > client.bottom(),
        "下拉菜单没有展开：{option:?}"
    );
    hit(&mut w, "DeepSeek Harness");
    assert_eq!(
        w.app.providers.editor.as_ref().unwrap().app,
        "deepseek-harness"
    );
    let name = protocol_name(&w.app.providers.editor.as_ref().unwrap().protocol);
    hit(&mut w, name);
    hit(&mut w, "Gemini 原生");
    assert_eq!(
        w.app.providers.editor.as_ref().unwrap().protocol,
        "gemini-native"
    );
    let client = visible(&w.idle(), "客户端");
    w.press_at(client.right_center() + vec2(36., 0.));
    hit(&mut w, "Claude Code");
    assert_eq!(w.app.providers.editor.as_ref().unwrap().app, "claude");
    hit(&mut w, "自动匹配全部");
    let rows = w.idle();
    for key in ["默认", "Opus", "Sonnet", "Haiku"] {
        let cell = visible(&rows, key);
        assert!(
            cell.top() > visible(&rows, "备注").bottom()
                && cell.bottom() < visible(&rows, "保存配置").top()
        );
    }
    assert_eq!(
        w.app.providers.editor.as_ref().unwrap().form(None)["protocol"],
        "anthropic-messages"
    );
    w.app.core.close().await;
}

#[tokio::test]
async fn panel_key_limits_narrow_the_prefilled_group_without_asking_for_secrets() {
    let mut w = Panel::new();
    let gid = crate::cloud::newapi::catalog::group_id("用户名下分组").unwrap();
    let id = crate::cloud::newapi::keys::key_id(7).unwrap();
    let group = json!({"id":gid,"name":"用户名下分组","platform":"openai","status":"active",
        "protocol":"openai-responses","supportedAppTypes":["codex"],"models":[{"name":"gpt-a"},{"name":"gpt-b"}]});
    w.app.put(
        "auth",
        json!({"authenticated":true,"backend":"newapi","account":{"id":1}}),
    );
    w.app.put("groups", json!({"groups":[group]}));
    w.app.put("keys",json!({"items":[{"id":id,"group_id":gid,"status":"active","name":"受限测试","key_display":"掩码","allowed_models":["gpt-b"]}]}));
    w.app.edit_provider(None);
    hit(&mut w, "自定义供应商");
    hit(&mut w, "用户名下分组");
    let state = w.app.providers.editor.as_ref().unwrap();
    let body = state.form(Some(&group));
    assert_eq!(body["phuketKeyId"], id);
    assert_eq!(body["model"], "gpt-b");
    assert_eq!(body["availableModels"], json!(["gpt-b"]));
    assert!(state.key.is_empty() && body.get("apiKey").is_none());
    assert!(w.app.core.db.snapshot().unwrap().is_empty());
    w.app.core.close().await;
}

#[tokio::test]
async fn group_menu_rebinds_only_active_credentials_and_manual_entry_is_cleared() {
    let mut w = Panel::new();
    let group = json!({"id":711,"name":"示例分组","platform":"openai","status":"active","protocol":"openai-responses","supportedAppTypes":["codex"],"models":[{"name":"tiny"}]});
    w.app.put("auth", json!({"authenticated":true}));
    w.app.put("groups", json!({"groups":[group]}));
    w.app.put(
        "keys",
        json!({"items":[
            {"id":1,"group_id":712,"status":"active","name":"其他分组"},
            {"id":2,"group_id":711,"status":"disabled","name":"不可用"},
            {"id":3,"group_id":711,"status":"active","name":"测试绑定","key_display":"已隐藏"}
        ]}),
    );
    w.app.edit_provider(None);
    type_in(&mut w, "请输入与服务地址匹配的密钥", "仅做遮罩测试");
    hit(&mut w, "自定义供应商");
    hit(&mut w, "示例分组");
    let state = w.app.providers.editor.as_ref().unwrap();
    assert!(state.key.is_empty() && state.binding == "3");
    assert!(state.save_enabled(Some(&group), true));
    let body = state.form(Some(&group));
    assert!(body.get("apiKey").is_none());
    assert_eq!(body["phuketKeyId"], 3);
    assert_eq!(body["phuketGroupId"], 711);
    hit(&mut w, "测试绑定 · 已隐藏");
    hit(&mut w, "新建同组密钥");
    visible(&w.idle(), "新建密钥并保存");
    let draft = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(draft.form(Some(&group))["autoCreatePhuketKey"], true);
    hit(&mut w, "新建同组密钥");
    hit(&mut w, "手动填写密钥");
    assert!(
        !w.app
            .providers
            .editor
            .as_ref()
            .unwrap()
            .save_enabled(Some(&group), true)
    );
    hit(&mut w, "放弃修改");
    assert!(w.app.providers.editor.is_none());
    w.app.core.close().await;
}

#[tokio::test]
async fn catalog_navigation_protects_drafts_and_cancel_never_copies_the_secret() {
    let mut w = Panel::new();
    w.app.edit_provider(None);
    let rows = w.idle();
    visible(&rows, "请填写显示名称");
    type_in(&mut w, "例如：日常开发", "表单示例");
    visible(&w.idle(), "请选择分组或填写服务地址");
    type_in(
        &mut w,
        "https://example.com/v1",
        "https://example.invalid/v1",
    );
    visible(&w.idle(), "请填写 API 密钥");
    let fake = "预览草稿示例";
    type_in(&mut w, "请输入与服务地址匹配的密钥", fake);
    hit(&mut w, "浏览分组广场");
    let leaving = w.idle();
    visible(&leaving, "要离开这份配置吗？");
    assert!(!leaving.iter().any(|(label, _)| label.contains(fake)));
    hit(&mut w, "继续填写");
    let draft = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(draft.name, "表单示例");
    assert_eq!(draft.key, fake);
    assert!(draft.save_enabled(None, false));
    assert_eq!(w.app.page, Page::Providers);
    hit(&mut w, "浏览分组广场");
    key(&mut w, egui::Key::Escape);
    assert_eq!(w.app.providers.editor.as_ref().unwrap().leaving, None);
    hit(&mut w, "浏览分组广场");
    hit(&mut w, "放弃并前往");
    assert!(w.app.providers.editor.is_none());
    assert_eq!(w.app.page, Page::Groups);
    assert!(w.app.core.db.snapshot().unwrap().is_empty());
    w.app.goto(Page::Providers);
    w.app.edit_provider(None);
    let rows = w.idle();
    assert!(
        !rows
            .iter()
            .any(|(s, _)| s.contains(fake) || s == "表单示例")
    );
    hit(&mut w, "浏览分组广场");
    assert_eq!(w.app.page, Page::Groups);
    w.app.core.close().await;
}
#[tokio::test]
async fn choosing_a_group_is_a_draft_and_unchanged_editor_keeps_local_binding() {
    let mut w = Panel::new();
    w.app.edit_provider(None);
    hit(&mut w, "自定义供应商");
    hit(&mut w, "Only Astra · 0.08×");
    hit(&mut w, "浏览分组广场");
    hit(&mut w, "继续填写");
    let draft = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(draft.group, Some(155));
    assert_eq!(draft.model, "gpt-6.3-astra");
    assert_eq!(draft.save_issue(None, false), Some("请重新选择可用分组"));
    hit(&mut w, "放弃修改");
    w.click("编辑");
    let state = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(state.save_issue(None, false), None);
    assert!(state.key.is_empty());
    assert!(state.form(None).get("apiKey").is_none());
    w.app.core.close().await;
}

#[tokio::test]
async fn group_bulk_add_reports_completion_and_keeps_refresh_stationary() {
    let mut w = Panel::new();
    w.app.put(
        "groups",
        json!({"groups":[{
        "id":155,"name":"测试来源","protocol":"openai-responses","platform":"openai",
        "supportedAppTypes":["codex"],"status":"active",
        "models":[{"name":"gpt-6.3-astra"},{"name":"extra-one"},{"name":"extra-two"}]}]}),
    );
    w.click("编辑");
    let before = w.idle();
    let refresh = visible(&before, "刷新模型");
    let default_before = w.app.providers.editor.as_ref().unwrap().model.clone();
    hit(&mut w, "加入分组全部模型");
    let after = w.idle();
    let now = visible(&after, "刷新模型");
    assert!(
        now.center().distance(refresh.center()) < 1.0,
        "合并后刷新按钮移动：{refresh:?} → {now:?}"
    );
    assert!(visible(&after, "已全部加入").left() > now.right());
    let draft = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(draft.models.len(), 5);
    assert_eq!(draft.model, default_before);
    let models = draft.models.clone();
    hit(&mut w, "已全部加入");
    assert_eq!(w.app.providers.editor.as_ref().unwrap().models, models);
    hit(&mut w, "可用模型 · 5");
    let remove = remove_mark(&w.idle(), "extra-two").unwrap().center();
    w.press_at(remove);
    visible(&w.idle(), "加入分组全部模型");
    hit(&mut w, "加入分组全部模型");
    visible(&w.idle(), "已全部加入");
    assert_eq!(w.app.providers.editor.as_ref().unwrap().models, models);
    hit(&mut w, "放弃修改");
    w.app.core.close().await;
}

fn command_key(w: &mut Panel, key: egui::Key) {
    for pressed in [true, false] {
        w.render(vec![Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: Modifiers::COMMAND,
        }]);
    }
}

#[tokio::test]
async fn quick_find_never_discards_new_or_edited_provider_drafts() {
    fn try_shortcut(w: &mut Panel) {
        command_key(w, egui::Key::K);
        w.render(vec![Event::Text("分组".into())]);
        key(w, egui::Key::Enter);
        assert!(w.app.search.is_none());
        assert!(w.app.providers.editing());
        assert_eq!(w.app.page, Page::Providers);
    }
    let mut w = Panel::new();
    w.size = vec2(1140., 760.);
    let key_name = if cfg!(target_os = "macos") {
        "⌘+K"
    } else {
        "Ctrl+K"
    };
    let icon = visible(&w.idle(), key_name).center();
    w.app.edit_provider(None);
    hit(&mut w, "自定义供应商");
    hit(&mut w, "Only Astra · 0.08×");
    try_shortcut(&mut w);
    w.press_at(icon);
    visible(&w.idle(), "要放弃未保存的修改吗？");
    key(&mut w, egui::Key::Escape);
    let draft = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(draft.group, Some(155));
    assert_eq!(draft.model, "gpt-6.3-astra");
    hit(&mut w, "浏览分组广场");
    try_shortcut(&mut w);
    assert_eq!(
        w.app.providers.editor.as_ref().unwrap().leaving,
        Some(Leave::Browse)
    );
    hit(&mut w, "继续填写");
    assert_eq!(w.app.providers.editor.as_ref().unwrap().group, Some(155));
    hit(&mut w, "放弃修改");

    w.click("编辑");
    hit(&mut w, "Only Astra");
    command_key(&mut w, egui::Key::A);
    w.render(vec![Event::Text("审阅草稿".into())]);
    assert_eq!(w.app.providers.editor.as_ref().unwrap().name, "审阅草稿");
    command_key(&mut w, egui::Key::K);
    key(&mut w, egui::Key::Escape);
    visible(&w.idle(), DISCARD);
    key(&mut w, egui::Key::Escape);
    assert_eq!(w.app.providers.editor.as_ref().unwrap().name, "审阅草稿");
    try_shortcut(&mut w);
    w.press_at(icon);
    visible(&w.idle(), "要放弃未保存的修改吗？");
    hit(&mut w, "继续填写");
    assert_eq!(w.app.providers.editor.as_ref().unwrap().name, "审阅草稿");
    hit(&mut w, "放弃修改");
    w.press_at(icon);
    assert!(w.app.search.is_some());
    assert!(!w.app.cache.contains_key("保存供应商"));
    assert!(w.app.core.db.snapshot().unwrap().is_empty());
    w.app.core.close().await;
}

const DISCARD: &str = "要放弃未保存的修改吗？";
const SEARCH_TIP: &str = "请先保存或关闭表单，再使用快速查找";

fn assert_editor_did_not_write(w: &Panel) {
    assert!(w.app.core.db.snapshot().unwrap().is_empty());
    assert!(w.app.core.db.providers(None).unwrap().is_empty());
    assert!(!w.app.core.home.join(".codex/config.toml").exists());
    assert!(!w.app.cache.contains_key("保存供应商") && !w.app.cache.contains_key("启用服务"));
    assert!(w.app.search.is_none() && w.app.modal.is_none());
}

#[tokio::test]
async fn blocked_search_then_escape_keeps_typed_inputs_and_the_footer_unobstructed() {
    let mut w = Panel::new();
    let fixture = "仅用于验证遮罩的合成内容";
    for (size, theme) in [
        (vec2(920., 620.), "light"),
        (vec2(920., 620.), "dark"),
        (vec2(1140., 760.), "light"),
    ] {
        w.size = size;
        w.app.apply_theme(theme);
        w.app.edit_provider(None);
        type_in(&mut w, "例如：日常开发", "待填草稿");
        type_in(&mut w, "https://example.com/v1", "https://draft.invalid/v1");
        type_in(&mut w, "请输入与服务地址匹配的密钥", fixture);
        let before = w.idle();
        command_key(&mut w, egui::Key::K);
        w.render(vec![Event::Text("分组".to_owned())]);
        key(&mut w, egui::Key::Enter);
        let after = w.idle();
        let tip = visible(&after, SEARCH_TIP);
        println!(
            "尺寸 {size:?}，深色={}，提示 {tip:?}，放弃 {:?}，保存 {:?}",
            w.app.dark,
            visible(&after, "放弃修改"),
            visible(&after, "保存配置")
        );
        for action in ["保存配置", "放弃修改"] {
            let rect = visible(&after, action);
            assert!(
                !rect.intersects(tip) && tip.right() < rect.left(),
                "查找提示遮挡了{action}"
            );
            assert!(rect.center().distance(visible(&before, action).center()) < 1.);
            assert!(Rect::from_min_size(Pos2::ZERO, size).contains_rect(rect));
        }
        assert!(w.app.message.is_none(), "不应再产生遮挡表单的全局提示");
        assert!(w.app.providers.editor.as_ref().unwrap().key == fixture);
        key(&mut w, egui::Key::Escape);
        let confirmation = w.idle();
        visible(&confirmation, DISCARD);
        assert!(!confirmation.iter().any(|(s, _)| s.contains(fixture)
            || s.contains("待填草稿")
            || s.contains("draft.invalid")
            || s.contains(SEARCH_TIP)));
        key(&mut w, egui::Key::Escape);
        let form = w.app.providers.editor.as_ref().unwrap();
        assert_eq!(form.leaving, None);
        assert_eq!(form.name, "待填草稿");
        assert_eq!(form.base, "https://draft.invalid/v1");
        assert!(form.key == fixture);
        assert!(
            !w.idle()
                .iter()
                .any(|(s, _)| s.contains(fixture) || s == SEARCH_TIP)
        );
        w.press_at(pos2(12., 72.));
        visible(&w.idle(), DISCARD);
        hit(&mut w, "继续填写");
        assert!(w.app.providers.editor.as_ref().unwrap().key == fixture);
        hit(&mut w, "放弃修改");
        assert!(!w.app.providers.editing(), "明确放弃仍然只需一次点击");
        assert_editor_did_not_write(&w);
    }
    w.app.core.close().await;
}

#[tokio::test]
async fn escape_distinguishes_unchanged_form_and_nested_menus_from_a_modified_model() {
    let mut w = Panel::new();
    w.app.edit_provider(None);
    visible(&w.idle(), "取消");
    key(&mut w, egui::Key::Escape);
    assert!(!w.app.providers.editing());
    w.app.edit_provider(None);
    hit(&mut w, "关闭");
    assert!(!w.app.providers.editing(), "未改动的表单无需放弃确认");
    w.app.edit_provider(None);
    hit(&mut w, "取消");
    assert!(!w.app.providers.editing());
    w.click("编辑");
    hit(&mut w, "可用模型 · 3");
    key(&mut w, egui::Key::Escape);
    assert!(!w.app.providers.editing(), "只展开列表不是修改");
    w.click("编辑");
    hit(&mut w, "选择模型");
    hit(&mut w, "gpt-6.2-astra");
    hit(&mut w, "选择模型");
    assert!(egui::Popup::is_any_open(&w.app.ctx));
    key(&mut w, egui::Key::Escape);
    assert!(!egui::Popup::is_any_open(&w.app.ctx));
    assert_eq!(
        w.app.providers.editor.as_ref().unwrap().leaving,
        None,
        "第一次 Esc 只关菜单"
    );
    key(&mut w, egui::Key::Escape);
    visible(&w.idle(), DISCARD);
    w.press_at(pos2(12., 72.));
    let draft = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(draft.model, "gpt-6.2-astra");
    assert_eq!(draft.leaving, None);
    hit(&mut w, "选择模型");
    hit(&mut w, "gpt-6.3-astra");
    visible(&w.idle(), "取消");
    key(&mut w, egui::Key::Escape);
    assert!(!w.app.providers.editing(), "已还原到初值后不再询问");
    assert_editor_did_not_write(&w);
    w.app.core.close().await;
}

#[tokio::test]
async fn editing_just_a_credential_or_group_survives_escape_and_explicit_discard_never_saves() {
    let mut w = Panel::new();
    w.click("编辑");
    let fixture = "仅供测试的占位内容";
    type_in(&mut w, "留空保留已保存的密钥", fixture);
    key(&mut w, egui::Key::Escape);
    let confirm = w.idle();
    visible(&confirm, DISCARD);
    assert!(!confirm.iter().any(|(s, _)| s.contains(fixture)));
    hit(&mut w, "继续填写");
    assert!(w.app.providers.editor.as_ref().unwrap().key == fixture);
    key(&mut w, egui::Key::Escape);
    hit(&mut w, "放弃并关闭");
    assert_eq!(w.app.page, Page::Providers);
    assert!(!w.app.providers.editing());
    w.click("编辑");
    assert!(w.app.providers.editor.as_ref().unwrap().key.is_empty());
    hit(&mut w, "Only Astra · 0.08×");
    hit(&mut w, "Pro 500 · 0.18×");
    key(&mut w, egui::Key::Escape);
    visible(&w.idle(), DISCARD);
    key(&mut w, egui::Key::Escape);
    let draft = w.app.providers.editor.as_ref().unwrap();
    assert_eq!(draft.group, Some(49));
    assert_eq!(draft.model, "gpt-6.2-sol");
    hit(&mut w, "放弃修改");
    assert!(!w.app.providers.editing());
    assert_editor_did_not_write(&w);
    w.app.core.close().await;
}

#[tokio::test]
async fn first_provider_keeps_name_after_blocked_search_and_can_explicitly_discard() {
    let mut w = Panel::new();
    w.app.put("providers", json!([]));
    w.click("自定义服务地址");
    type_in(&mut w, "例如：日常开发", "第一份未保存输入");
    hit(&mut w, "关闭");
    visible(&w.idle(), DISCARD);
    hit(&mut w, "继续填写");
    assert_eq!(
        w.app.providers.editor.as_ref().unwrap().name,
        "第一份未保存输入"
    );
    command_key(&mut w, egui::Key::K);
    key(&mut w, egui::Key::Escape);
    let confirmation = w.idle();
    visible(&confirmation, DISCARD);
    assert!(
        !confirmation
            .iter()
            .any(|(s, _)| s == "第一份未保存输入" || s == SEARCH_TIP)
    );
    key(&mut w, egui::Key::Escape);
    assert_eq!(
        w.app.providers.editor.as_ref().unwrap().name,
        "第一份未保存输入"
    );
    hit(&mut w, "浏览分组广场");
    visible(&w.idle(), "放弃并前往");
    key(&mut w, egui::Key::Escape);
    assert_eq!(
        w.app.providers.editor.as_ref().unwrap().name,
        "第一份未保存输入"
    );
    w.press_at(pos2(12., 72.));
    hit(&mut w, "放弃并关闭");
    assert!(!w.app.providers.editing());
    w.click("自定义服务地址");
    assert!(w.app.providers.editor.as_ref().unwrap().name.is_empty());
    key(&mut w, egui::Key::Escape);
    assert!(!w.app.providers.editing());
    assert_editor_did_not_write(&w);
    w.app.core.close().await;
}
