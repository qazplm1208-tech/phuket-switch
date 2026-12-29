use super::*;

#[derive(Default)]
pub(super) struct Panel {
    app: String,
    backup_id: String,
}

pub(super) fn label(action: &str) -> &'static str {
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
    if action == "diagnose_all" {
        inspection::confirm(app, false);
        return;
    }
    let mut data = json!({"action":action});
    let client = if target.is_empty() {
        "所有接管中的客户端"
    } else {
        app_name(target)
    };
    let info=match action{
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
        inspection::OLD,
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
                    .zip([("当前监听", service.as_str()), ("网络直连", enabled)])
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
        || app.assistant.form.is_some()
        || app.proxy.report.is_some()
        || app.busy("清空日志");
    let p = palette(ui);
    let mut frame = content_frame(ui);
    if app.assistant.highlight_rescue {
        frame = frame.stroke(Stroke::new(1.2_f32, p.warn));
    }
    frame.inner_margin(14.).show(ui, |ui| {
        ui.set_min_width(ui.available_width().max(1.));
        ui.spacing_mut().item_spacing.y = 7.;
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
        pulse(ui, &proxy, &direct);
        for key in ["status", DIRECT, RESCUE] {
            app.feedback(ui, key);
        }
        if let Some(err) = app.assistant.inspection.error {
            ui.colored_label(p.warn, err);
        }
        if app.assistant.inspection.legacy
            && ui
                .add_enabled_ui(!busy, |ui| button(ui, "使用旧版体检"))
                .inner
                .clicked()
        {
            inspection::confirm(app, true);
        }
        if !result.is_null() && !app.busy(RESCUE) && app.error(RESCUE).is_none() {
            ui.label(
                RichText::new(s(&result, "summary"))
                    .size(12.5)
                    .color(p.secondary()),
            );
        }
        if let Some(summary) = app.assistant.inspection.last.take() {
            summary.show(app, ui, busy);
            app.assistant.inspection.last = Some(summary);
        } else if !app.busy(RESCUE) {
            hint(
                ui,
                "检查本机配置、最近 25 条请求及网络入口，不测试模型回复。",
            );
        }
        if ui
            .add_enabled_ui(!busy && !app.busy(CHAT), |ui| {
                wide_button(ui, "预览最近记录与网络状态", Icon::Update, false)
            })
            .inner
            .on_hover_text("独立报告：最近最多 100 条与已有网络检测结果。仅预览，不发起新检测。")
            .clicked()
        {
            log_report::inspection::global(app);
        }
        ui.separator();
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
        });
        ui.collapsing("指定客户端、备份与连接方式", |ui| {
            ui.add_enabled_ui(!busy && !app.busy(CHAT), |ui| advanced(app, ui, &proxy));
        });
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

impl inspection::Summary {
    fn show(&self, app: &mut Studio, ui: &mut Ui, busy: bool) {
        let p = palette(ui);
        let errors = self
            .findings
            .iter()
            .filter(|f| f.severity == "error")
            .count();
        let warnings = self
            .findings
            .iter()
            .filter(|f| f.severity == "warn")
            .count();
        let n = self.steps.len();
        let done = self.steps.iter().filter(|s| s.ok).count();
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            section(ui, "上次体检");
            chip(
                ui,
                &format!("异常 {errors} 项 · 提醒 {warnings} 项"),
                if errors > 0 {
                    p.bad
                } else if warnings > 0 {
                    p.warn
                } else {
                    p.muted
                },
            );
        });
        if let Some(b) = &self.batch {
            ui.label(
                RichText::new(format!("日志采样 {} UTC", b.sampled))
                    .size(12.)
                    .color(p.muted),
            );
            ui.label(RichText::new(format!("检查 {} 条 · 待核实 {} 条 · 证据不足 {} 条",b.inspected,b.pending,b.unknown)).size(12.5))
                .on_hover_text("证据不足包含结果未知以及缺少时间或来源、不能用于确认恢复的完成记录，并不等于失败。");
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled_ui(!busy && b.pending > 0, |ui| {
                        soft_action(ui, format!("查看待核实 {} 条", b.pending))
                    })
                    .inner
                    .clicked()
                {
                    b.open(app, true);
                }
                if ui
                    .add_enabled_ui(!busy && b.inspected > 0, |ui| {
                        button(ui, format!("本次全部 {} 条", b.inspected))
                    })
                    .inner
                    .clicked()
                {
                    b.open(app, false);
                }
            });
        } else {
            ui.colored_label(p.warn, self.reason);
        }
        let steps = format!("检查步骤 {done}/{n} 完成 · 未修改配置");
        egui::CollapsingHeader::new(steps)
            .id_salt("救急.本次步骤")
            .show(ui, |ui| {
                for step in &self.steps {
                    ui.horizontal_wrapped(|ui| {
                        chip(
                            ui,
                            if step.ok { "完成" } else { "失败" },
                            if step.ok { p.muted } else { p.bad },
                        );
                        ui.label(step.name);
                        if let Some(ms) = step.duration {
                            hint(ui, &format!("{ms} 毫秒"));
                        }
                    });
                }
            });
        if errors + warnings > 0 {
            for problem in self.findings.iter().filter(|v| v.severity != "ok") {
                ui.horizontal_wrapped(|ui| {
                    let text = if problem.client.is_empty() {
                        problem.title.to_owned()
                    } else {
                        format!("{} · {}", app_name(problem.client), problem.title)
                    };
                    let ink = if problem.severity == "error" {
                        p.bad
                    } else {
                        p.warn
                    };
                    if problem.pending
                        && let Some(batch) = &self.batch
                        && batch.pending > 0
                    {
                        if ui
                            .add_enabled(
                                !busy,
                                egui::Link::new(RichText::new(text).size(12.5).color(ink)),
                            )
                            .on_hover_text("查看本次待核实记录")
                            .clicked()
                        {
                            batch.open(app, true);
                        }
                    } else {
                        ui.label(RichText::new(text).size(12.5).color(ink));
                    }
                    if let Some(action) = problem.action
                        && ui
                            .add_enabled_ui(!busy && !app.busy(CHAT), |ui| {
                                button(ui, label(action))
                            })
                            .inner
                            .clicked()
                    {
                        trigger(app, action, problem.client, "");
                    }
                });
            }
        }
        ui.label(
            RichText::new("入口可达或监听恢复，不代表模型已回复。")
                .size(12.)
                .color(p.muted),
        );
    }
}
