use super::*;

#[derive(Default)]
pub(super) struct Panel {
    app: String,
    backup_id: String,
}

fn label(action: &str) -> &'static str {
    match action {
        "diagnose_all" => "一键全面体检",
        "run_network_check" => "双路测网与 DNS 检查",
        "switch_to_http" => "改用 HTTP 流式连接",
        "enable_direct_bypass" => "开启网络直连（绕过代理）",
        "disable_direct_bypass" => "关闭直连 · 改走系统代理",
        "restart_proxy" => "重启本地代理",
        "disable_broken_takeover" => "紧急解除代理接管",
        "restore_latest_backup" => "恢复最近配置备份",
        _ => "未知操作",
    }
}

pub(super) fn trigger(app: &mut Studio, action: &str, target: &str, backup: &str) {
    let mut data = json!({"action":action});
    let client = if target.is_empty() {
        "所有接管中的客户端"
    } else {
        app_name(target)
    };
    let info=match action{
        "diagnose_all"=>"读取本地配置警告和最近 25 条代理日志，并发起直连、已有代理和 DNS 检测。只检测入口，不发送模型请求，不写入配置。".into(),
        "run_network_check"=>"向当前服务的非计费入口发起直连和已有代理检测，并检查 DNS。不会发送推理请求。".into(),
        "restart_proxy"=>"将先停止再启动本地代理。已有连接可能中断，请先等待其他任务完成。".into(),
        "switch_to_http"=>"将关闭本地代理的 OpenAI WebSocket 并同步 Codex 配置，现有连接可能断开。分组、密钥和速度档位保持不变。".into(),
        "enable_direct_bypass"=>"仅调整本程序的网络直连设置，并重新检测服务入口。不会改动系统代理或系统 DNS。".into(),
        "disable_direct_bypass"=>"关闭本程序的网络直连，恢复系统路由并重新检测服务入口。".into(),
        "disable_broken_takeover"=>{
            if !target.is_empty(){data["appType"]=json!(target);}
            format!("将解除 {client} 的代理接管并恢复直连上游的配置。请先等待相关任务结束。")
        }
        "restore_latest_backup"=>{
            extensions::check_restore(app,backup,target,true);
            return;
        }
        _=>return
    };
    app.confirm(
        label(action),
        &info,
        RESCUE,
        "POST",
        "/api/assistant/rescue",
        data,
        "",
        &[],
    );
}

fn wide_button(ui: &mut Ui, title: &str, icon: Icon, main: bool) -> Response {
    let p = palette(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 32.), Sense::click());
    let r = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let active = r.hovered() || r.has_focus();
    let ink = if main {
        p.contrast()
    } else if active {
        p.accent
    } else {
        p.text
    };
    if main || active {
        let bg = match (main, active) {
            (true, true) => p.primary.lerp_to_gamma(Color32::BLACK, 0.09),
            (true, false) => p.primary,
            _ => p.faint,
        };
        ui.painter().rect_filled(rect, 8., bg);
    }
    if r.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.5),
            9.,
            Stroke::new(1.2_f32, p.accent),
            egui::StrokeKind::Inside,
        );
    }
    draw_icon(
        ui,
        rect.left_center() + vec2(17., 0.),
        15.,
        icon,
        if main || active { ink } else { p.muted },
    );
    ui.painter().text(
        rect.left_center() + vec2(33., 0.),
        Align2::LEFT_CENTER,
        title,
        if main {
            heading(12.8)
        } else {
            FontId::proportional(12.8)
        },
        ink,
    );
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), title));
    r
}

fn pulse(ui: &mut Ui, proxy: &Value, direct: &Value) {
    let p = palette(ui);
    Frame::new()
        .fill(p.faint)
        .corner_radius(9.)
        .inner_margin(Margin::symmetric(10, 9))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(1.));
            ui.columns(2, |cols| {
                let service = if proxy.is_null() {
                    "读取中…".into()
                } else if proxy["running"] == true {
                    format!("运行中 :{}", display(&proxy["settings"]["port"]))
                } else {
                    "未启动".into()
                };
                let enabled = if direct.is_null() {
                    "读取中…"
                } else if direct["config"]["enabled"] == true {
                    "已开启"
                } else {
                    "未开启"
                };
                for (col, (name, value)) in cols
                    .iter_mut()
                    .zip([("本地代理", service.as_str()), ("网络直连", enabled)])
                {
                    col.spacing_mut().item_spacing.y = 2.;
                    col.label(RichText::new(name).size(11.5).color(p.muted));
                    col.label(RichText::new(value).font(heading(12.5)));
                }
            });
        });
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    app.load("status", "/api/proxy/status");
    app.load_with(
        DIRECT,
        "/api/network/direct-bypass",
        json!({"refreshAdapters":false}),
    );
    let proxy = app.data("status");
    let direct = app.data(DIRECT);
    let result = app.data(RESCUE);
    let busy = app.busy(RESCUE)
        || app.busy(extensions::RESCUE_PREVIEW)
        || app.busy(SAVE)
        || app.assistant.approval.is_some()
        || app.assistant.form.is_some();
    let p = palette(ui);
    let mut frame = content_frame(ui);
    if app.assistant.highlight_rescue {
        frame = frame.stroke(Stroke::new(1.2_f32, p.warn));
    }
    frame.inner_margin(14.).show(ui, |ui| {
        ui.set_min_width(ui.available_width().max(1.));
        ui.spacing_mut().item_spacing.y = 10.;
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(17., 17.), Sense::hover());
            draw_icon(
                ui,
                rect.center(),
                16.,
                Icon::Shield,
                if app.assistant.highlight_rescue {
                    p.warn
                } else {
                    p.accent
                },
            );
            ui.label(RichText::new("离线救急工具箱").font(heading(14.5)));
            right(ui, |ui| chip(ui, "无需 AI", p.muted));
        });
        ui.label(
            RichText::new("检查代理、最近的请求和网络入口。修复后发条消息，确认模型能回复。")
                .size(12.5)
                .color(p.muted),
        );
        pulse(ui, &proxy, &direct);
        for key in ["status", DIRECT, RESCUE, REPORT] {
            app.feedback(ui, key);
        }
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 6.;
            let bypass = if direct["config"]["enabled"] == true {
                "disable_direct_bypass"
            } else {
                "enable_direct_bypass"
            };
            for (action, icon) in [
                ("diagnose_all", Icon::Shield),
                ("run_network_check", Icon::Pulse),
                (bypass, Icon::Routes),
                ("restart_proxy", Icon::Refresh),
                ("disable_broken_takeover", Icon::Plug),
                ("restore_latest_backup", Icon::Settings),
            ] {
                let readonly = matches!(action, "diagnose_all" | "run_network_check");
                let enabled = !busy
                    && (!app.busy(CHAT) || readonly)
                    && (action != bypass || !direct.is_null());
                let row = ui
                    .add_enabled_ui(enabled, |ui| {
                        wide_button(ui, label(action), icon, action == "diagnose_all")
                    })
                    .inner;
                if row.clicked() {
                    trigger(app, action, "", "");
                }
            }
            if ui
                .add_enabled_ui(!app.busy(REPORT), |ui| {
                    wide_button(ui, "导出脱敏报告", Icon::Update, false)
                })
                .inner
                .on_hover_text(
                    "导出最近 100 条请求概要和已有网络检测结果，复制为 Markdown，不含对话或密钥。",
                )
                .clicked()
            {
                app.reload(REPORT, "/api/desktop/report");
            }
        });
        if let Some(done) = app.take_result(REPORT) {
            match done {
                Ok(v) if v.is_string() => {
                    ui.ctx()
                        .copy_text(v.as_str().unwrap_or_default().to_owned());
                    app.notice("已将脱敏报告以 Markdown 格式复制到剪贴板。");
                }
                Ok(_) => app.warn("未生成有效的脱敏报告。"),
                Err(e) => app.warn(e.message),
            }
        }
        if !result.is_null() && app.error(RESCUE).is_none() {
            ui.separator();
            ui.strong(s(&result, "summary"));
            if result["action"] == "restore_latest_backup" {
                if let Some(detail) = result["findings"][0]["detail"]
                    .as_str()
                    .filter(|v| *v != s(&result, "summary"))
                {
                    ui.collapsing("查看恢复详情", |ui| {
                        ui.add(Label::new(detail).selectable(true).wrap());
                    });
                }
            } else {
                for (index, item) in arr(&result["findings"]).iter().enumerate() {
                    ui.push_id((s(item, "id"), index), |ui| {
                        let color = match s(item, "severity") {
                            "error" => p.bad,
                            "warn" => p.warn,
                            _ => p.good,
                        };
                        let panel = Frame::new()
                            .fill(p.bg)
                            .stroke(Stroke::new(1_f32, p.border))
                            .corner_radius(7.)
                            .inner_margin(9.)
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width().max(1.));
                                ui.spacing_mut().item_spacing.y = 5.;
                                ui.label(RichText::new(s(item, "title")).size(13.).strong());
                                hint(ui, s(item, "detail"));
                                let action = s(item, "recommendedAction");
                                if !action.is_empty()
                                    && ui
                                        .add_enabled_ui(!busy && !app.busy(CHAT), |ui| {
                                            button(ui, label(action))
                                        })
                                        .inner
                                        .clicked()
                                {
                                    trigger(app, action, s(item, "recommendedAppType"), "");
                                }
                            })
                            .response
                            .rect;
                        ui.painter().vline(
                            panel.left() + 1.,
                            (panel.top() + 5.)..=(panel.bottom() - 5.),
                            Stroke::new(2_f32, color),
                        );
                    });
                }
                steps(ui, arr(&result["steps"]));
            }
        }
        ui.collapsing("指定客户端、备份与连接方式", |ui| {
            ui.add_enabled_ui(!busy && !app.busy(CHAT), |ui| advanced(app, ui, &proxy));
        });
        if let Some(text) = app
            .data(REPORT)
            .as_str()
            .filter(|_| app.error(REPORT).is_none())
        {
            ui.collapsing("查看已导出的脱敏报告", |ui| {
                if button(ui, "再次复制").clicked() {
                    ui.ctx().copy_text(text.into());
                }
                ScrollArea::vertical()
                    .id_salt("助手.报告内容")
                    .max_height(220.)
                    .show(ui, |ui| {
                        ui.add(Label::new(text).selectable(true).wrap());
                    });
            });
        }
    });
}

fn advanced(app: &mut Studio, ui: &mut Ui, proxy: &Value) {
    app.load(BACKUPS, "/api/backups");
    let backups = app.data(BACKUPS);
    let mut apps = choices(&[("", "全部客户端")]);
    apps.extend(
        APPS.iter()
            .map(|&id| (id.to_owned(), app_name(id).to_owned())),
    );
    if select(
        ui,
        "助手.救急客户端",
        &mut app.assistant.rescue.app,
        &apps,
        "全部客户端",
    ) {
        app.assistant.rescue.backup_id.clear();
    }
    let target = app.assistant.rescue.app.clone();
    let active = if target.is_empty() {
        APPS.iter().any(|&a| proxy["takeover"][a] == true)
    } else {
        proxy["takeover"][&target] == true
    };
    if ui
        .add_enabled_ui(active, |ui| button(ui, "解除所选接管"))
        .inner
        .clicked()
    {
        trigger(app, "disable_broken_takeover", &target, "");
    }
    let mut options = choices(&[("", "所选范围的最近一份备份")]);
    options.extend(
        arr(&backups)
            .iter()
            .filter(|b| target.is_empty() || crate::canonical(s(b, "appType")) == target)
            .take(80)
            .map(|b| {
                (
                    s(b, "id").to_owned(),
                    format!(
                        "{} · {} · {} · {}",
                        extensions::backup_tag(s(b, "id")),
                        time_label(s(b, "createdAt")),
                        app_name(crate::canonical(s(b, "appType"))),
                        short(&extensions::backup_title(b), 36)
                    ),
                )
            }),
    );
    app.feedback(ui, BACKUPS);
    if !options
        .iter()
        .any(|(id, _)| *id == app.assistant.rescue.backup_id)
    {
        app.assistant.rescue.backup_id.clear();
    }
    if options.len() > 1 {
        select(
            ui,
            "助手.救急备份",
            &mut app.assistant.rescue.backup_id,
            &options,
            "选择备份",
        );
        let id = app.assistant.rescue.backup_id.clone();
        if button(ui, "恢复所选备份").clicked() {
            trigger(app, "restore_latest_backup", &target, &id);
        }
    } else if !app.busy(BACKUPS) {
        hint(ui, "没有可恢复的本地配置备份。");
    }
    ui.separator();
    let ws = proxy["settings"]["openaiWebSocket"] == true && proxy["takeover"]["codex"] == true;
    if ui
        .add_enabled_ui(ws, |ui| button(ui, label("switch_to_http")))
        .inner
        .clicked()
    {
        trigger(app, "switch_to_http", "", "");
    }
    ui.horizontal_wrapped(|ui| {
        if button(ui, "查看请求日志").clicked() {
            app.go_tab(Page::Proxy, 5);
        }
        if button(ui, "刷新状态").clicked() {
            for key in [DIRECT, "status", BACKUPS] {
                app.invalidate(key);
            }
        }
    });
}
