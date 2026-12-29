use super::*;

pub(super) mod inspection;
mod model;
mod preview;
mod rescue;

const STATUS: &str = "助手.状态";
const STATUS_PATH: &str = "/api/assistant/status";
const CHAT: &str = "助手.会话";
const SAVE: &str = "助手.保存";
pub(super) const RESCUE: &str = "助手.救急";
pub(super) const BACKUPS: &str = "助手.备份";
const DIRECT: &str = "助手.直连";
const REPORT: &str = log_report::inspection::GLOBAL;

const PROMPTS: [(&str, &str, &str); 6] = [
    (
        "一键配好 Codex + Only astra",
        "configure",
        "帮我把 Codex 配好，绑定 Only astra 分组并开启本地代理接管。",
    ),
    (
        "Codex 上下文设 500K",
        "configure",
        "帮我把 Codex 的上下文窗口设为 500000，自动压缩阈值设为 450000 并立即生效。",
    ),
    (
        "配置 Claude + 跨协议路由",
        "configure",
        "帮我检查并配置好 Claude Code，只补齐来源为 Claude 的跨协议路由，保留已有规则。仅改动 Claude，不同步其他客户端目录。",
    ),
    (
        "连不上 / 504 故障救急",
        "rescue",
        "现在请求报错或者连不上了，帮我查一下最近的代理错误日志和网络状态，能修就直接帮我修好。",
    ),
    (
        "开启 Codex 原生生图 + 直连测网",
        "configure",
        "帮我开启 Codex 原生生图功能，顺便测一下直连和代理哪个更稳。",
    ),
    (
        "推荐最划算的分组",
        "auto",
        "帮我看看现在账号下有哪些可用分组、倍率最划算的是哪个，给我推荐一下。",
    ),
];

struct Message {
    user: bool,
    text: String,
    scope: String,
    stamp: String,
    meta: Value,
}

struct Approval {
    id: String,
    preview: String,
    steps: Vec<Value>,
    since: Instant,
}

pub(super) struct State {
    mode: String,
    draft: String,
    history: Vec<Message>,
    approval: Option<Approval>,
    form: Option<model::Form>,
    rescue: rescue::Panel,
    inspection: inspection::Inspection,
    #[cfg(test)]
    pub(super) rescue_requests: Option<mpsc::Sender<Query>>,
    account: Option<i64>,
    scope: String,
    started: Option<Instant>,
    composing: bool,
    highlight_rescue: bool,
    focus: bool,
    notice: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            mode: "auto".into(),
            draft: String::new(),
            history: vec![],
            approval: None,
            form: None,
            rescue: Default::default(),
            inspection: Default::default(),
            #[cfg(test)]
            rescue_requests: None,
            account: None,
            scope: String::new(),
            started: None,
            composing: false,
            highlight_rescue: false,
            focus: false,
            notice: None,
        }
    }
}

impl State {
    pub(super) fn clear_sensitive(&mut self) {
        self.form = None;
        self.composing = false;
        self.draft = crate::redact(&self.draft);
    }

    fn push(&mut self, user: bool, text: String, meta: Value) {
        if self.history.len() >= 30 {
            self.history.remove(0);
        }
        self.history.push(Message {
            user,
            text,
            scope: self.scope.clone(),
            stamp: crate::now(),
            meta,
        });
    }
}

fn choices(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(id, label)| (id.to_string(), label.to_string()))
        .collect()
}

fn refresh(app: &mut Studio, result: &Value) {
    for topic in arr(&result["refreshTopics"])
        .iter()
        .filter_map(Value::as_str)
    {
        let keys: &[&str] = match topic {
            "proxy" => &["status", "overview", "logs"],
            "fast" => &["fast", "settings", "providers"],
            "providers" => &["providers", "overview"],
            "keys" => &["keys", "groups", "auth"],
            "directBypass" => &[DIRECT, "network"],
            "startupNetwork" => &["network"],
            "routes" => &["路由.列表", "overview"],
            "backups" => &[
                BACKUPS,
                extensions::BACKUPS,
                extensions::PROMPTS,
                "overview",
            ],
            "imagePrompt" => &["扩展.生图", "overview", "status"],
            "overview" => &["overview"],
            _ => &[],
        };
        for key in keys {
            app.invalidate(key);
        }
    }
    if result["changed"] == true {
        app.invalidate(extensions::BACKUPS);
        app.invalidate(BACKUPS);
        if arr(&result["refreshTopics"]).iter().any(|v| v == "fast") {
            app.providers.reset_context();
            app.proxy.reset_speed();
        }
    }
    if result["changed"] == true || !arr(&result["refreshTopics"]).is_empty() {
        app.invalidate(STATUS);
    }
}

fn receive(app: &mut Studio) {
    if let Some(done) = app.take_result(CHAT) {
        app.assistant.started = None;
        app.assistant.approval = None;
        match done {
            Err(e) => {
                app.assistant.highlight_rescue = true;
                app.assistant.push(
                    false,
                    format!(
                        "本轮未继续：{}\n可检查已有步骤，或打开离线救急。",
                        crate::redact(&e.message)
                    ),
                    json!({"rescueSuggested":true,"errorCode":"LOCAL_ERROR"}),
                );
            }
            Ok(mut value) => {
                refresh(app, &value);
                if let Some(approval) = value["approval"].as_object() {
                    let get = |name: &str| {
                        approval
                            .get(name)
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned()
                    };
                    app.assistant.approval = Some(Approval {
                        id: get("id"),
                        preview: get("preview"),
                        steps: arr(&value["steps"]).to_vec(),
                        since: Instant::now(),
                    });
                } else {
                    app.assistant.highlight_rescue = value["rescueSuggested"] == true;
                    let text = value["reply"]
                        .take()
                        .as_str()
                        .unwrap_or("未收到回复。")
                        .to_owned();
                    app.assistant.push(false, text, value);
                }
            }
        }
        app.invalidate(CHAT);
    }
    if let Some(done) = app.take_result(SAVE) {
        if let Some(form) = app.assistant.form.as_mut() {
            form.clear_secret();
        }
        match done {
            Ok(_) => {
                app.assistant.form = None;
                app.invalidate(STATUS);
                app.invalidate("keys");
            }
            Err(e) => app.warn(e.message),
        }
    }
    if let Some(done) = app.take_result(RESCUE) {
        match done {
            Ok(result) => {
                app.assistant.highlight_rescue = false;
                refresh(app, &result);
                if result["ok"] != true {
                    app.warn(s(&result, "summary").to_owned());
                } else if result["action"] != "restore_latest_backup" {
                    app.notice(s(&result, "summary").to_owned());
                }
            }
            Err(e) => app.warn(e.message),
        }
    }
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    if app.assistant.account != app.account_owner {
        // 登录身份变化时不把上一账号的对话、预览和诊断报告带入新账号。
        app.assistant.history.clear();
        app.assistant.approval = None;
        app.assistant.draft.clear();
        app.assistant.scope.clear();
        inspection::clear(app);
        for key in [CHAT, REPORT, SAVE] {
            app.invalidate(key);
        }
        app.assistant.account = app.account_owner;
        app.assistant.clear_sensitive();
        app.assistant.form = None;
        app.invalidate(STATUS);
    }
    receive(app);
    app.load(STATUS, STATUS_PATH);
    let status = app.data(STATUS);
    let target = &status["resolved"];
    if !status.is_null() {
        let scope = format!(
            "{}|{}|{}",
            s(target, "baseUrl"),
            s(target, "providerId"),
            s(target, "wireApi")
        );
        if !app.assistant.scope.is_empty()
            && scope != app.assistant.scope
            && !app.assistant.history.is_empty()
        {
            app.assistant.notice = Some("助手来源已改变，此前的消息不会自动发给新来源。".into());
        }
        app.assistant.scope = scope;
    }
    top_bar(app, ui, &status);
    // 与 1.5.13 的 316px 工具栏、14px 间距和 980px 窄屏断点保持一致。
    let viewport = ui.ctx().content_rect();
    let width = ui.available_width();
    // 让编辑区在普通窗口直接可见，短窗口仅滚动历史列表。
    let height = (viewport.bottom() - ui.cursor().top() - 25.).max(338.);
    if viewport.width() > 980. && width >= 702. {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 14.;
            ui.vertical(|ui| {
                ui.set_width(width - 330.);
                ui.spacing_mut().item_spacing.x = 8.;
                conversation(app, ui, &status, height);
            });
            ui.vertical(|ui| {
                ui.set_width(316.);
                ui.spacing_mut().item_spacing.x = 8.;
                rescue::show(app, ui);
            });
        });
    } else if app.assistant.inspection.open {
        rescue::show(app, ui);
    } else {
        conversation(app, ui, &status, height);
    }
    if app.proxy.report.is_some() && app.page == Page::Assistant {
        log_report::show_single(app, ui);
    } else if app.modal.is_none() {
        if app.assistant.approval.is_some() {
            approval(app, ui);
        } else if app.assistant.form.is_some() && !status.is_null() {
            model::show(app, ui, &status);
        }
    }
}

fn top_bar(app: &mut Studio, ui: &mut Ui, status: &Value) {
    let target = &status["resolved"];
    let p = palette(ui);
    let locked = app.busy(CHAT) || app.busy(SAVE) || app.assistant.approval.is_some();
    let has_history = !app.assistant.history.is_empty();
    let (name, color) = if status.is_null() {
        if app.busy(STATUS) {
            ("加载中", p.muted)
        } else {
            ("读取失败", p.bad)
        }
    } else if target["ready"] == true {
        ("已就绪", p.good)
    } else if target["canAutoBindPhuketKey"] == true {
        ("待确认绑定", p.warn)
    } else {
        ("需配置模型", p.warn)
    };
    content_frame(ui)
        .inner_margin(Margin::symmetric(14, 11))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(1.));
            let compact =
                ui.ctx().content_rect().width() <= 980. || ui.available_width() + 28. < 702.;
            let info_width = (ui.available_width()
                - if has_history { 240. } else { 150. }
                - if compact { 118. } else { 0. })
            .max(90.);
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    vec2(info_width, 33.),
                    Layout::left_to_right(Align::Center).with_main_wrap(true),
                    |ui| {
                        ui.set_width(info_width);
                        ui.spacing_mut().item_spacing = vec2(8., 5.);
                        chip(ui, name, color);
                        ui.label(RichText::new("内置轻量 Harness").color(p.muted).size(11.5));
                        if !status.is_null() {
                            let name =
                                format!("{} · {}", s(target, "sourceLabel"), s(target, "model"));
                            ui.label(RichText::new(short(&name, 54)).font(heading(13.)))
                                .on_hover_text(format!(
                                    "{name}\n{}",
                                    protocol_name(s(target, "wireApi"))
                                ));
                            if !s(target, "maskedKey").is_empty() {
                                ui.label(
                                    RichText::new(s(target, "maskedKey"))
                                        .monospace()
                                        .size(11.5)
                                        .color(p.muted),
                                );
                            }
                        } else {
                            app.feedback(ui, STATUS);
                        }
                    },
                );
                right(ui, |ui| {
                    if compact {
                        let heading = if app.assistant.inspection.open {
                            "返回对话"
                        } else if app.assistant.inspection.last.is_some() {
                            "查看上次体检"
                        } else {
                            "离线救急"
                        };
                        if soft_action(ui, heading).clicked() {
                            app.assistant.inspection.open = !app.assistant.inspection.open;
                        }
                    }
                    if has_history
                        && ui
                            .add_enabled_ui(!locked, |ui| button(ui, "清空对话"))
                            .inner
                            .clicked()
                    {
                        app.assistant.history.clear();
                        app.assistant.highlight_rescue = false;
                        app.assistant.notice = None;
                    }
                    if status.is_null() && !app.busy(STATUS) {
                        if button(ui, "重新读取").clicked() {
                            app.reload(STATUS, STATUS_PATH);
                        }
                    } else if ui
                        .add_enabled_ui(!locked && !status.is_null(), |ui| {
                            button(ui, "切换模型 / 分组")
                        })
                        .inner
                        .clicked()
                    {
                        app.assistant.form = Some(model::Form::from_status(status));
                    }
                });
            });
        });
    ui.add_space(6.);
    if !s(target, "warning").is_empty() {
        Frame::new()
            .fill(
                p.panel
                    .lerp_to_gamma(p.warn, if ui.visuals().dark_mode { 0.12 } else { 0.07 }),
            )
            .corner_radius(8.)
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width().max(1.));
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(s(target, "warning")).size(13.).color(p.warn));
                    if target["ready"] != true
                        && app.account_owner.is_none()
                        && button(ui, "登录 PhuketAI").clicked()
                    {
                        app.go_tab(Page::Groups, 2);
                    }
                });
            });
        ui.add_space(6.);
    }
}

fn conversation(app: &mut Studio, ui: &mut Ui, status: &Value, height: f32) {
    let busy = app.busy(CHAT);
    let pending = app.assistant.approval.is_some();
    let enabled = !busy
        && !pending
        && !app.busy(SAVE)
        && !app.busy(RESCUE)
        && !status.is_null()
        && app.assistant.form.is_none()
        && app.modal.is_none()
        && app.proxy.report.is_none();
    card(ui, |ui| {
        let wrap_modes = ui.available_width() < 455.;
        let messages = (height - if wrap_modes { 177. } else { 151. }).max(198.);
        let mut action = None;
        ScrollArea::vertical()
            .id_salt("助手.历史列表")
            .min_scrolled_height(198.)
            .max_height(messages)
            .stick_to_bottom(!app.assistant.history.is_empty())
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if app.assistant.history.is_empty() {
                    if app.busy(STATUS) && status.is_null() {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            hint(ui, "正在读取助手状态…");
                        });
                    } else {
                        ui.add_enabled_ui(enabled, |ui| welcome(app, ui, messages));
                    }
                } else {
                    for (index, item) in app.assistant.history.iter().enumerate() {
                        ui.push_id((&item.stamp, index), |ui| {
                            if let Some(clicked) = message(ui, item, enabled) {
                                action = Some(clicked);
                            }
                            ui.add_space(4.);
                        });
                    }
                }
                if busy {
                    ui.horizontal_wrapped(|ui| {
                        ui.spinner();
                        let seconds = app
                            .assistant
                            .started
                            .map(|t| t.elapsed().as_secs())
                            .unwrap_or_default();
                        hint(
                            ui,
                            &format!("内置轻量引擎正在检查配置并执行工具…  {seconds} 秒"),
                        );
                    });
                    ui.ctx().request_repaint_after(Duration::from_secs(1));
                }
            });
        match action {
            Some("settings") => app.assistant.form = Some(model::Form::from_status(status)),
            Some(name) => rescue::trigger(app, name, "", ""),
            None => {}
        }
        ui.separator();
        ui.add_enabled_ui(enabled, |ui| composer(app, ui, enabled));
        if let Some(note) = &app.assistant.notice {
            ui.colored_label(palette(ui).warn, note);
        }
    });
}

fn welcome(app: &mut Studio, ui: &mut Ui, height: f32) {
    let p = palette(ui);
    let columns = if ui.ctx().content_rect().width() <= 680. {
        1
    } else {
        2
    };
    let narrow = ui.available_width() < 490.;
    let row_height = if narrow && columns == 2 {
        50.
    } else if height <= 225. {
        35.
    } else {
        42.
    };
    let estimated =
        if narrow { 98. } else { 74. } + (row_height + 8.) * (PROMPTS.len() / columns) as f32;
    ui.add_space(((height - estimated) / 2.).max(6.));
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(38., 38.), Sense::hover());
        ui.painter().rect_filled(rect, 9., p.soft);
        draw_icon(ui, rect.center(), 19., Icon::Wand, p.accent);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 4.;
            ui.label(RichText::new("用大白话直接说，我帮你配好").font(heading(15.5)));
            hint(ui, "查询直接执行。改配置或创建密钥前，我会先请你确认。");
        });
    });
    ui.add_space(8.);
    for (row, items) in PROMPTS.chunks(columns).enumerate() {
        ui.push_id(row, |ui| {
            ui.columns(columns, |cells| {
                for (cell, &(label, mode, prompt)) in cells.iter_mut().zip(items) {
                    let response = cell.add_sized(
                        vec2(cell.available_width(), row_height),
                        Button::new(RichText::new(label).size(12.5))
                            .fill(p.faint)
                            .stroke(Stroke::NONE)
                            .corner_radius(9.)
                            .wrap(),
                    );
                    if response.hovered() || response.has_focus() {
                        cell.painter().rect_filled(
                            response.rect,
                            9.,
                            p.accent.gamma_multiply(0.06),
                        );
                        if response.has_focus() {
                            cell.painter().rect_stroke(
                                response.rect,
                                9.,
                                Stroke::new(1.2_f32, p.accent),
                                egui::StrokeKind::Inside,
                            );
                        }
                    }
                    if response
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(format!("{prompt}\n填入草稿，确认发送后才会调用模型。"))
                        .clicked()
                    {
                        app.assistant.draft = prompt.into();
                        app.assistant.mode = mode.into();
                        app.assistant.focus = true;
                    }
                }
            });
        });
    }
}

fn composer(app: &mut Studio, ui: &mut Ui, enabled: bool) {
    let p = palette(ui);
    ui.horizontal_wrapped(|ui| {
        Frame::new()
            .fill(p.faint)
            .inner_margin(3.)
            .corner_radius(8.)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.;
                    ui.spacing_mut().button_padding = vec2(9., 5.);
                    ui.spacing_mut().interact_size.y = 25.;
                    for (id, title) in [
                        ("auto", "智能"),
                        ("configure", "自动配置"),
                        ("rescue", "故障救急"),
                    ] {
                        ui.selectable_value(&mut app.assistant.mode, id.to_owned(), title);
                    }
                });
            });
        let hint_text = RichText::new("Enter 发送 · Shift+Enter 换行")
            .size(11.5)
            .color(p.muted);
        if ui.available_width() > 165. {
            right(ui, |ui| {
                ui.label(hint_text);
            });
        } else {
            ui.label(hint_text);
        }
    });
    let mut submit = false;
    ui.horizontal(|ui|{
        let width=(ui.available_width()-79.).max(80.);
        let mut enter=false;
        let editor=ui.allocate_ui_with_layout(vec2(width,50.),Layout::top_down(Align::Min),|ui|{
            ui.set_width(width);
            ScrollArea::vertical().id_salt("助手.草稿滚动").max_height(150.).min_scrolled_height(50.).show(ui,|ui|{
                let response=ui.add(TextEdit::multiline(&mut app.assistant.draft).id_salt("助手.输入").desired_rows(2)
                    .desired_width(f32::INFINITY).margin(Margin::symmetric(10,8))
                    .return_key(egui::KeyboardShortcut::new(egui::Modifiers::SHIFT,egui::Key::Enter))
                    .hint_text("直接描述需求，例如「把 Codex 切到 Only astra，上下文设 500K」或「连不上 504 了，帮我救急」…"));
                if app.assistant.focus{response.request_focus();app.assistant.focus=false;}
                if enabled&&response.has_focus(){
                    // 中文输入法选词时也可能出现回车，不能把尚未确认的候选词直接发出。
                    ui.input(|i|{
                        let mut ime=app.assistant.composing;
                        for event in &i.events{
                            match event{
                                egui::Event::Ime(egui::ImeEvent::Preedit(text))=>{
                                    app.assistant.composing = !text.is_empty();ime|=app.assistant.composing;
                                }
                                egui::Event::Ime(egui::ImeEvent::Commit(_))=>{app.assistant.composing=false;ime=true;}
                                egui::Event::Ime(egui::ImeEvent::Disabled)=>app.assistant.composing=false,
                                _=>{}
                            }
                        }
                        enter=!ime&&!i.modifiers.shift&&i.key_pressed(egui::Key::Enter);
                    });
                }else{app.assistant.composing=false;}
                response
            }).inner
        }).inner;
        let valid=enabled&&!app.assistant.draft.trim().is_empty() && app.assistant.draft.encode_utf16().count()<=32000;
        let send_clicked=ui.add_enabled_ui(valid,|ui|primary(ui,"发送")).inner
            .on_hover_text("发送给当前助手模型，包含最近 20 条同来源的消息。请勿粘贴密钥。").clicked();
        submit=valid&&(enter||send_clicked);
        if submit{editor.request_focus();}
    });
    if app.assistant.draft.encode_utf16().count() > 32000 {
        ui.colored_label(p.bad, "消息超过 32000 字符，请缩短后再发。");
    }
    if submit {
        send(app);
    }
}

fn send(app: &mut Studio) {
    let text = crate::redact(app.assistant.draft.trim());
    if text.is_empty() || app.busy(CHAT) || app.assistant.approval.is_some() {
        return;
    }
    app.assistant.draft.clear();
    app.assistant.notice = None;
    app.assistant.push(true, text, Value::Null);
    let items = &app.assistant.history;
    let start = items
        .iter()
        .rposition(|item| item.scope != app.assistant.scope)
        .map_or(0, |i| i + 1)
        .max(items.len().saturating_sub(20));
    let messages:Vec<_>=items[start..].iter().filter(|entry|!entry.meta["errorCode"].is_string())
        .map(|entry|json!({"role":if entry.user{"user"}else{"assistant"},"content":short(&entry.text,32000)})).collect();
    app.assistant.started = Some(Instant::now());
    app.request(
        CHAT,
        "POST",
        "/api/assistant/chat",
        json!({"mode":app.assistant.mode,"messages":messages,"autoBindKey":true}),
    );
}

fn message(ui: &mut Ui, item: &Message, enabled: bool) -> Option<&'static str> {
    let p = palette(ui);
    let mut action = None;
    let shown = short(&item.text, 12000);
    if item.user {
        let width = (ui.available_width() * 0.86).min(560.);
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            Frame::new()
                .fill(p.primary)
                .inner_margin(Margin::symmetric(14, 11))
                .corner_radius(11.)
                .show(ui, |ui| {
                    ui.set_max_width((width - 28.).max(72.));
                    ui.add(
                        Label::new(RichText::new(&shown).color(p.contrast()))
                            .selectable(true)
                            .wrap(),
                    )
                    .on_hover_text(time_label(&item.stamp));
                });
        });
        return None;
    }
    Frame::new()
        .fill(p.faint)
        .inner_margin(Margin::symmetric(14, 11))
        .stroke(Stroke::new(1_f32, p.border))
        .corner_radius(11.)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(1.));
            steps(ui, arr(&item.meta["steps"]));
            let mut job = egui::text::LayoutJob::default();
            for (n, bold) in shown.split("**").enumerate() {
                for (k, part) in bold.split('\x60').enumerate() {
                    if part.is_empty() {
                        continue;
                    }
                    let code = k % 2 == 1;
                    let strong = n % 2 == 1;
                    job.append(
                        part,
                        0.,
                        egui::TextFormat {
                            font_id: if code {
                                FontId::monospace(13.)
                            } else {
                                FontId::proportional(if strong { 14.5 } else { 14. })
                            },
                            color: if code || strong { p.accent } else { p.text },
                            background: if code { p.soft } else { Color32::TRANSPARENT },
                            ..Default::default()
                        },
                    );
                }
            }
            ui.add(Label::new(job).selectable(true).wrap());
            if shown.len() < item.text.len() {
                hint(ui, "长回复已折叠，复制可获取完整内容。");
            }
            ui.horizontal_wrapped(|ui| {
                let model = s(&item.meta, "modelUsed");
                let title = if model.is_empty() {
                    "本地引擎".to_string()
                } else {
                    format!("{} · {}", model, s(&item.meta, "sourceLabel"))
                };
                ui.label(RichText::new(short(&title, 48)).size(11.5).color(p.muted))
                    .on_hover_text(time_label(&item.stamp));
                if item.meta["changed"] == true {
                    chip(ui, "已同步配置", p.good);
                }
                if ui.small_button("复制").clicked() {
                    ui.ctx().copy_text(item.text.clone());
                }
            });
            let usage = &item.meta["usage"];
            if usage.is_object() {
                hint(
                    ui,
                    &format!(
                        "令牌用量 · 输入 {} · 输出 {}",
                        display(&usage["inputTokens"]),
                        display(&usage["outputTokens"])
                    ),
                );
            }
            if item.meta["rescueSuggested"] == true {
                ui.add_enabled_ui(enabled, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (name, title) in [
                            ("diagnose_all", "一键全面体检"),
                            ("run_network_check", "双路测网与 DNS 检查"),
                            ("settings", "切换其他模型"),
                        ] {
                            if button(ui, title).clicked() {
                                action = Some(name);
                            }
                        }
                    })
                });
            }
        });
    action
}

fn steps(ui: &mut Ui, rows: &[Value]) {
    if rows.is_empty() {
        return;
    }
    let p = palette(ui);
    let changed = rows.iter().filter(|r| r["mutated"] == true).count();
    let failed = rows.iter().filter(|r| r["ok"] == false).count();
    egui::CollapsingHeader::new(format!(
        "执行 {} 步 · 修改 {changed} 项 · 异常 {failed} 项",
        rows.len()
    ))
    .id_salt(s(&rows[0], "id"))
    .default_open(failed > 0 || changed > 0)
    .show(ui, |ui| {
        for row in rows {
            ui.push_id(s(row, "id"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    let (name, color) = if row["ok"] != true {
                        ("失败", p.bad)
                    } else if row["mutated"] == true {
                        ("已变更", p.accent)
                    } else {
                        ("完成", p.good)
                    };
                    chip(ui, name, color);
                    ui.strong(s(row, "label"));
                    hint(ui, &format!("{} 毫秒", display(&row["durationMs"])));
                });
                ui.label(s(row, "summary"));
            });
        }
    });
}

fn approval(app: &mut Studio, ui: &mut Ui) {
    let Some(plan) = app.assistant.approval.as_ref() else {
        return;
    };
    let remaining = 120u64.saturating_sub(plan.since.elapsed().as_secs());
    let p = palette(ui);
    let mut choice = None;
    let modal = egui::Modal::new(Id::new("助手.变更审批")).show(ui.ctx(), |ui| {
        ui.set_width((ui.ctx().content_rect().width() - 70.).clamp(290., 510.));
        ui.horizontal_wrapped(|ui| {
            section(ui, "确认助手操作");
            chip(
                ui,
                &format!("剩余 {remaining} 秒"),
                if remaining <= 15 { p.bad } else { p.warn },
            );
        });
        hint(
            ui,
            "下面是本轮将执行的操作。取消不会撤销此前已经确认的步骤。",
        );
        ScrollArea::vertical()
            .id_salt("助手.预览")
            .max_height((ui.ctx().content_rect().height() - 260.).clamp(120., 360.))
            .show(ui, |ui| {
                steps(ui, &plan.steps);
                preview::show(ui, &plan.preview);
            });
        if remaining == 0 {
            ui.colored_label(p.bad, "确认已超时，请重新发送请求。");
        }
        ui.horizontal(|ui| {
            right(ui, |ui| {
                ui.add_enabled_ui(remaining > 0 && !app.busy(RESCUE), |ui| {
                    if primary(ui, "确认执行").clicked() {
                        choice = Some(true);
                    }
                });
                if button(
                    ui,
                    if remaining == 0 {
                        "关闭预览"
                    } else {
                        "取消本轮"
                    },
                )
                .clicked()
                {
                    choice = Some(false);
                }
            })
        });
    });
    if modal.should_close() && choice.is_none() {
        choice = Some(false);
    }
    if remaining > 0 {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
    if let Some(approved) = choice {
        let id = plan.id.clone();
        app.assistant.approval = None;
        if remaining > 0 {
            app.assistant.started = Some(Instant::now());
            app.request(
                CHAT,
                "POST",
                "/api/assistant/decision",
                json!({"id":id,"approved":approved}),
            );
        } else {
            app.assistant.notice = Some("本轮未执行，可重新发送请求。".into());
        }
    }
}
