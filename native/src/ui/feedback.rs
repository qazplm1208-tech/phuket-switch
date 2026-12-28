//! 编辑时不读日志。复制、导出和主动提交使用同一份预览，查询码默认隐藏。
use super::*;
mod progress;
use progress::{DeliveryState, Submission, code_valid};
#[cfg(test)]
mod tests;
const LOAD: &str = "反馈.读取";
const SAVE: &str = "反馈.保存";
const CLEAR: &str = "反馈.清除";
const PREVIEW: &str = "反馈.预览";
const EXPORT: &str = "反馈.导出";
const SUBMIT: &str = "反馈.提交";
const STATUS: &str = "反馈.查询";
const RESULT: &str = "反馈.回应";
const RECEIPTS: &str = "反馈.凭条";
const REOPEN: &str = "反馈.重开";
const KEYS: [&str; 10] = [
    LOAD, SAVE, CLEAR, PREVIEW, EXPORT, SUBMIT, STATUS, RESULT, RECEIPTS, REOPEN,
];
const TYPES: [(&str, &str); 8] = [
    ("other", "其他"),
    ("bug", "使用故障"),
    ("config", "配置与切换"),
    ("network", "网络与代理"),
    ("usage", "缓存与用量"),
    ("performance", "性能与连接"),
    ("interface", "更新与安装"),
    ("feature", "功能建议"),
];

#[derive(Default)]
pub(super) struct State {
    pub visible: bool,
    body: String,
    kind: String,
    fields: [bool; 4],
    dirty: bool,
    ask: Option<&'static str>,
    message: Option<(String, bool)>,
    preview: Option<(String, String)>,
    exported: Option<String>,
    tracking: bool,
    pending_retry: bool,
    code: String,
    revealed: bool,
    receipt: Value,
    submission: Option<Submission>,
    failed_check: Option<&'static str>,
    updating: Option<(String, &'static str)>,
    stored: Option<Value>,
    cursor: usize,
}
impl State {
    pub fn open(&mut self, kind: &str) {
        if !self.visible {
            *self = Self {
                visible: true,
                kind: kind.into(),
                ..Default::default()
            };
        }
    }
    fn input(&self) -> Value {
        let [version, performance, usage, update] = self.fields;
        json!({"body":self.body,"kind":self.kind,"version":version,"performance":performance,"usage":usage,"update":update})
    }
    fn edited(&mut self) {
        self.dirty = true;
        self.submission = None;
        self.pending_retry = false;
        self.ask = None;
        self.message = None;
        self.preview = None;
        self.exported = None;
    }
    fn note(&mut self, text: &str) {
        self.message = Some((text.into(), false));
    }
    fn receive(&mut self, app: &mut Studio) {
        for key in KEYS {
            let Some(reply) = app.take_result(key) else {
                continue;
            };
            app.invalidate(key);
            let result = match reply {
                Ok(v) => v,
                Err(e) => {
                    if matches!(key, STATUS | RESULT) {
                        self.failed(key);
                    }
                    self.message = Some((progress::safe_message(&e.message), true));
                    continue;
                }
            };
            match key {
                LOAD => {
                    let d = &result["draft"];
                    if d.is_null() {
                        self.note("本机没有已保存的反馈草稿。");
                        continue;
                    }
                    let kind = s(d, "kind");
                    if !TYPES.iter().any(|(code, _)| *code == kind) || !d["body"].is_string() {
                        self.message = Some(("这份草稿无法读取，未替换编辑内容。".into(), true));
                        continue;
                    }
                    self.body = s(d, "body").to_owned();
                    self.kind = kind.to_owned();
                    self.fields = [false; 4];
                    self.edited();
                    self.dirty = false;
                    self.note("已读取本机草稿，诊断选项已全部关闭。");
                }
                SAVE if result["saved"] == true => {
                    self.dirty = false;
                    self.note("草稿已在本机加密保存。");
                }
                CLEAR if result["cleared"] == true => {
                    self.dirty = !self.body.trim().is_empty();
                    self.note("已删除本机草稿。编辑框内容仍在。");
                }
                PREVIEW | REOPEN
                    if !s(&result, "ticket").is_empty() && !s(&result, "markdown").is_empty() =>
                {
                    self.preview =
                        Some((s(&result, "ticket").into(), s(&result, "markdown").into()));
                    self.exported = None;
                    self.tracking = false;
                    self.pending_retry = key == REOPEN;
                    self.message = None;
                }
                SUBMIT | STATUS | RESULT => self.delivered(key, result),
                RECEIPTS if result["items"].is_array() => {
                    self.stored = Some(result);
                    self.cursor = 0;
                    self.message = None;
                }
                EXPORT if !s(&result, "path").is_empty() => {
                    self.exported = Some(s(&result, "path").into());
                    self.note("已导出到本机。");
                }
                _ => self.message = Some(("未收到有效操作结果，请重试。".into(), true)),
            }
        }
    }
    fn close_requested(&mut self) {
        if self.dirty && !self.body.trim().is_empty() {
            self.ask = Some("关闭");
        } else {
            self.visible = false;
        }
    }
    fn editor(&mut self, app: &mut Studio, ui: &mut Ui) {
        let p = palette(ui);
        let mut changed = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("遇到了什么问题？").font(heading(14.)));
            let options = TYPES
                .iter()
                .map(|(id, name)| (id.to_string(), name.to_string()))
                .collect::<Vec<_>>();
            changed = select_width(ui, "反馈分类", &mut self.kind, &options, "分类", 150.);
        });
        let edit = TextEdit::multiline(&mut self.body)
            .hint_text("例如：切换到官方订阅后，在侧栏找不到原来的 API 对话。")
            .desired_rows(3)
            .desired_width(f32::INFINITY)
            .margin(Margin::symmetric(10, 9));
        changed |= groups::protect_editor(ui.add(edit)).changed();
        let count = self.body.chars().count();
        ui.horizontal(|ui| {
            hint(ui, "只需一句话。不要填写密码、密钥或聊天原文。");
            right(ui, |ui| {
                ui.label(
                    RichText::new(format!("{count} / 4000"))
                        .monospace()
                        .size(12.)
                        .color(if count > 4000 { p.bad } else { p.muted }),
                );
            });
        });
        ui.add_space(3.);
        ui.label(RichText::new("可选诊断").font(heading(14.)));
        ui.horizontal_wrapped(|ui| {
            if glass::skin(ui.ctx()).is_some() {
                let idle = &mut ui.visuals_mut().widgets.inactive;
                idle.bg_stroke = Stroke::new(1.3_f32, p.panel.lerp_to_gamma(p.text, 0.64));
                idle.bg_fill = p.panel.lerp_to_gamma(p.text, 0.07);
            }
            for (i, label) in ["版本与系统", "请求表现", "缓存与用量", "更新状态"]
                .into_iter()
                .enumerate()
            {
                changed |= ui.checkbox(&mut self.fields[i], label).changed();
            }
        });
        hint(
            ui,
            "仅在生成预览时读取所选摘要。不会附加对话、账号、截图或原始日志。",
        );
        if changed {
            self.edited();
        }
        ui.separator();
        let valid = count <= 4000 && !self.body.trim().is_empty();
        ui.horizontal_wrapped(|ui| {
            if primary_enabled(ui, valid, "生成脱敏预览") {
                app.request(
                    PREVIEW,
                    "POST",
                    "/api/desktop/feedback/preview",
                    self.input(),
                );
            }
            if app.launch.demo {
                hint(ui, "演示模式只提供预览。");
                ui.add_space(6.);
                return;
            }
            if ui
                .add_enabled_ui(valid, |ui| button(ui, "保存草稿"))
                .inner
                .clicked()
            {
                app.request(SAVE, "POST", "/api/desktop/feedback/save", self.input());
            }
            if button(ui, "读取草稿").clicked() {
                if self.dirty && !self.body.trim().is_empty() {
                    self.ask = Some(LOAD);
                } else {
                    app.request(LOAD, "POST", "/api/desktop/feedback/load", json!({}));
                }
            }
            if button(ui, "删除草稿").clicked() {
                self.ask = Some(CLEAR);
            }
        });
        if !app.launch.demo {
            hint(ui, "草稿在本机加密保存，每次保存会替换此版本上次的草稿。");
        }
    }
    fn review(&mut self, app: &mut Studio, ui: &mut Ui) {
        let can_submit = self.can_submit();
        let Some((ticket, markdown)) = self.preview.as_ref() else {
            return;
        };
        let p = palette(ui);
        ui.label(
            RichText::new(if self.pending_retry {
                "核对上次提交的脱敏副本"
            } else {
                "核对反馈内容"
            })
            .font(heading(14.)),
        );
        hint(
            ui,
            "确认后只会发送以下分类、标题和正文。可先复制或导出 Markdown，导出文件为明文。",
        );
        // 外层弹窗的可用高度可能小于窗口高度。先给操作行和状态留位，长正文单独滚动。
        let reserve = if ui.available_width() < 440. {
            154.
        } else {
            112.
        };
        let preview_height = (ui.available_height() - reserve).clamp(80., 268.);
        Frame::new()
            .inner_margin(12.)
            .corner_radius(7.)
            .fill(p.faint)
            .stroke(Stroke::new(1_f32, p.border))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt(("反馈预览", ticket))
                    .max_height(preview_height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.add(
                            Label::new(RichText::new(markdown).monospace().size(12.8))
                                .selectable(true)
                                .wrap(),
                        );
                    });
            });
        let mut back = false;
        let mut copied = false;
        ui.horizontal_wrapped(|ui| {
            if !app.launch.demo
                && primary_enabled(
                    ui,
                    can_submit,
                    if self.pending_retry {
                        "准备同码重试"
                    } else {
                        "提交反馈"
                    },
                )
            {
                self.ask = Some(SUBMIT);
            }
            if !app.launch.demo && self.exported.is_none() && button(ui, "导出 Markdown").clicked()
            {
                app.request(
                    EXPORT,
                    "POST",
                    "/api/desktop/feedback/export",
                    json!({"ticket":ticket,"confirm":true}),
                );
            }
            if button(ui, "复制预览").clicked() {
                ui.ctx().copy_text(markdown.clone());
                copied = true;
            }
            if button(
                ui,
                if self.pending_retry {
                    "返回查询"
                } else {
                    "返回修改"
                },
            )
            .clicked()
            {
                back = true;
            }
        });
        if copied {
            self.note("已复制脱敏预览。");
        }
        if let Some(path) = &self.exported {
            ui.horizontal_wrapped(|ui| {
                chip(ui, "已导出", p.accent);
                if button(ui, "复制文件路径").clicked() {
                    ui.ctx().copy_text(path.clone());
                }
            });
            ui.add(Label::new(path).wrap().selectable(true));
        }
        if back {
            if self.pending_retry {
                self.tracking = true;
            }
            self.pending_retry = false;
            self.preview = None;
            self.exported = None;
            self.message = None;
        }
    }
    fn question(&mut self, app: &mut Studio, ui: &mut Ui, op: &str) {
        let (desc, yes) = match op {
            SUBMIT => (
                "将上一步核对的脱敏内容发送到 Phuket Switch 维护者私有收件箱（与 Codex Studio 共站）。无需登录，不会公开到 GitHub。查询码保存在本机加密存储，服务端保留 90 天。",
                if self.pending_retry {
                    "确认同码重试"
                } else {
                    "确认提交"
                },
            ),
            "resolved" => (
                "确定将这条反馈标为已解决？维护者会看到你的选择。",
                "确认已解决",
            ),
            "open" => (
                "确定告知维护者问题仍然存在？这会沿用原反馈编号。",
                "确认仍有问题",
            ),
            LOAD => ("读取后会替换当前编辑内容，是否继续？", "读取并替换"),
            CLEAR => (
                "删除本机加密草稿？编辑框和已导出的文件不受影响。",
                "确认删除",
            ),
            _ => (
                "编辑内容尚未保存为草稿。关闭后将丢弃未保存的内容。",
                "放弃并关闭",
            ),
        };
        ui.separator();
        ui.label(desc);
        if op == SUBMIT {
            hint(
                ui,
                "收件站：codex-studio-feedback.infinitenacre257.chatgpt.site",
            );
            if let Some((_, text)) = &self.preview {
                ScrollArea::vertical()
                    .max_height(165.)
                    .id_salt("确认反馈")
                    .show(ui, |ui| {
                        ui.add(Label::new(text).wrap().selectable(true));
                    });
            }
        } else if matches!(op, "resolved" | "open") {
            hint(ui, s(&self.receipt["receipt"], "id"));
        }
        ui.horizontal_wrapped(|ui| {
            if button(ui, "取消").clicked() {
                self.ask = None;
            }
            let confirm = if matches!(op, CLEAR | "关闭") {
                danger(ui, yes)
            } else {
                primary(ui, yes)
            };
            if confirm.clicked() {
                self.ask = None;
                match op {
                    SUBMIT if !app.launch.demo && self.can_submit() => {
                        if let Some((ticket, _)) = &self.preview {
                            let ticket = ticket.clone();
                            self.forget_authorization();
                            self.message = None;
                            app.request(
                                SUBMIT,
                                "POST",
                                "/api/desktop/feedback/submit",
                                json!({"ticket":ticket,"confirm":true}),
                            );
                        }
                    }
                    "resolved" | "open" if !app.launch.demo => {
                        let choice = if op == "open" { "open" } else { "resolved" };
                        if let Some(params) = self.confirm_result(choice) {
                            app.request(RESULT, "POST", "/api/desktop/feedback/result", params);
                        } else {
                            self.failed(RESULT);
                        }
                    }
                    SUBMIT => self.message = Some(("请先重新核对预览与送达状态。".into(), true)),
                    LOAD => app.request(LOAD, "POST", "/api/desktop/feedback/load", json!({})),
                    CLEAR => app.request(CLEAR, "POST", "/api/desktop/feedback/clear", json!({})),
                    _ => self.visible = false,
                }
            }
        });
    }
}

impl State {
    fn tracking_view(&mut self, app: &mut Studio, ui: &mut Ui) {
        let p = palette(ui);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("反馈查询码").font(heading(14.)));
            if button(
                ui,
                if self.stored.is_some() {
                    "收起凭条"
                } else {
                    "本机凭条"
                },
            )
            .clicked()
            {
                if self.stored.is_some() {
                    self.stored = None;
                } else {
                    self.forget_authorization();
                    app.request(
                        RECEIPTS,
                        "POST",
                        "/api/desktop/feedback/receipts",
                        json!({}),
                    );
                }
            }
        });
        if let Some(list) = self.stored.as_ref() {
            let items = arr(&list["items"]);
            if items.is_empty() {
                hint(ui, "没有本机凭条。可以粘贴其他设备上的查询码。");
            } else {
                let mut selection = None;
                const SIZE: usize = 4;
                for (i, row) in items.iter().enumerate().skip(self.cursor * SIZE).take(SIZE) {
                    ui.push_id(i, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let title = s(row, "id");
                            let when = row["createdAt"]
                                .as_i64()
                                .and_then(chrono::DateTime::from_timestamp_millis)
                                .map(|t| {
                                    t.with_timezone(&chrono::Local)
                                        .format("%m-%d %H:%M")
                                        .to_string()
                                })
                                .unwrap_or_default();
                            if button(ui, "填入").clicked() {
                                selection = Some(s(row, "code").to_owned());
                            }
                            hint(ui, &when);
                            ui.label(if !progress::valid_id(title) {
                                "待核对送达情况"
                            } else {
                                title
                            });
                        })
                    });
                }
                let pages = items.len().div_ceil(SIZE);
                if pages > 1 {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(self.cursor > 0, Button::new("上一页"))
                            .clicked()
                        {
                            self.cursor = self.cursor.saturating_sub(1);
                        }
                        hint(ui, &format!("{} / {pages}", self.cursor + 1));
                        if ui
                            .add_enabled(self.cursor + 1 < pages, Button::new("下一页"))
                            .clicked()
                        {
                            self.cursor += 1;
                        }
                    });
                }
                if let Some(code) = selection {
                    self.code = code;
                    self.forget_authorization();
                    self.note("已填入本机凭条。点击查询进度才会联网。");
                }
            }
        }
        ui.horizontal_wrapped(|ui| {
            let edit = TextEdit::singleline(&mut self.code)
                .password(!self.revealed)
                .hint_text("请输入 FB1- 开头的完整查询码")
                .desired_width((ui.available_width() - 100.).max(135.))
                .font(egui::TextStyle::Monospace)
                .char_limit(96);
            if groups::protect_editor(ui.add(edit)).changed() {
                self.code = self.code.trim().to_owned();
                self.forget_authorization();
            }
            if icon_button(
                ui,
                if self.revealed {
                    Icon::EyeOff
                } else {
                    Icon::Eye
                },
                if self.revealed {
                    "隐藏查询码"
                } else {
                    "显示查询码"
                },
            )
            .clicked()
            {
                self.revealed = !self.revealed;
            }
        });
        let valid = code_valid(&self.code);
        ui.horizontal_wrapped(|ui| {
            if primary_enabled(ui, valid, "查询进度") {
                self.forget_authorization();
                app.request(
                    STATUS,
                    "POST",
                    "/api/desktop/feedback/status",
                    json!({"code":self.code}),
                );
            }
            if ui
                .add_enabled_ui(valid, |ui| button(ui, "复制查询码"))
                .inner
                .clicked()
            {
                ui.ctx().copy_text(self.code.clone());
                self.note("已复制查询码，请妥善保管。");
            }
        });
        hint(
            ui,
            "持码者可查看进度和回应结果，请勿公开。凭条保留 90 天，打开窗口不会自动查询。",
        );
        let r = &self.receipt["receipt"];
        let state = s(&self.receipt, "state");
        if self.has_progress() {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                chip(
                    ui,
                    match s(r, "status") {
                        "received" => "已收到",
                        "reviewing" => "审核中",
                        "working" => "处理中",
                        "resolved" => "已解决",
                        "open" => "仍有问题",
                        "closed" => "已关闭",
                        _ => "待核实",
                    },
                    p.accent,
                );
                ui.label(RichText::new(s(r, "id")).monospace());
                if let Some(ts) = r["updatedAt"]
                    .as_i64()
                    .and_then(chrono::DateTime::from_timestamp_millis)
                {
                    hint(
                        ui,
                        &format!(
                            "{} 更新",
                            ts.with_timezone(&chrono::Local).format("%m-%d %H:%M")
                        ),
                    );
                }
            });
            if !s(r, "message").is_empty() {
                ui.add(Label::new(s(r, "message")).selectable(true).wrap());
            }
            if !s(r, "issueUrl").is_empty() && ui.link("查看关联的公开 GitHub Issue").clicked()
            {
                app.open_url(s(r, "issueUrl"));
            }
            ui.horizontal_wrapped(|ui| {
                for (action, label) in [("resolved", "已解决"), ("open", "仍有问题")] {
                    if s(r, "status") != action && button(ui, label).clicked() {
                        self.ask = Some(action);
                    }
                }
            });
        }
        if state == "known" && progress::valid_id(s(&self.receipt, "id")) {
            ui.monospace(s(&self.receipt, "id"));
        }
        if !s(&self.receipt, "notice").is_empty() {
            ui.colored_label(p.warn, progress::safe_message(s(&self.receipt, "notice")));
        }
        if self.can_reopen() && button(ui, "核对原内容并同码重试").clicked() {
            app.request(
                REOPEN,
                "POST",
                "/api/desktop/feedback/reopen",
                json!({"code":self.code}),
            );
        }
    }
}

fn primary_enabled(ui: &mut Ui, enabled: bool, label: &str) -> bool {
    ui.add_enabled_ui(enabled, |ui| primary(ui, label))
        .inner
        .clicked()
}
pub(super) fn show(app: &mut Studio, ctx: &egui::Context) {
    let mut state = std::mem::take(&mut app.feedback_box);
    state.receive(app);
    let busy = KEYS.iter().any(|k| app.busy(k));
    let modal = egui::Modal::new(Id::new("反馈与建议")).show(ctx, |ui| {
        let p = palette(ui);
        ui.set_width((ctx.content_rect().width() - 72.).clamp(212., 610.));
        ui.spacing_mut().item_spacing.y = 6.;
        ui.horizontal_wrapped(|ui| {
            section(ui, "反馈与建议");
            if app.busy(SUBMIT) {
                chip(ui, "提交中", p.muted);
            } else if state.tracking {
                chip(
                    ui,
                    if state.failed_check.is_some() {
                        "进度待核实"
                    } else {
                        "凭码查询"
                    },
                    p.accent,
                );
            } else {
                chip(ui, state.writer_label(), p.muted);
            }
            if !app.launch.demo
                && state.ask.is_none()
                && ui
                    .add_enabled_ui(!busy, |ui| {
                        button(
                            ui,
                            if state.tracking {
                                "返回反馈"
                            } else {
                                "查询进度"
                            },
                        )
                    })
                    .inner
                    .clicked()
            {
                state.switch_tab();
            }
            right(ui, |ui| {
                if ui
                    .add_enabled_ui(!busy, |ui| button(ui, "关闭"))
                    .inner
                    .clicked()
                {
                    state.close_requested();
                }
            });
        });
        hint(
            ui,
            if app.launch.demo {
                "演示模式仅在本机预览，不保存、不联网。"
            } else if state.tracking && state.failed_check == Some(RESULT) {
                "处理结果尚未确认，请用原码手动查询进度。"
            } else if state.tracking && state.failed_check == Some(STATUS) {
                "最新进度未核实。查询码仍保留，请手动查询进度。"
            } else if state.tracking && state.receipt["state"] == "pending" {
                "尚未确认送达。请先用原码查询进度，不要重复提交。"
            } else if state.tracking {
                "无需登录。使用提交后获得的查询码查看处理进度。"
            } else if state.pending_retry {
                "请核对完整脱敏副本，确认后才会使用原查询码重试。"
            } else if let Some(previous) = &state.submission {
                match previous.state {
                    DeliveryState::Pending => {
                        "尚未确认送达。请先凭原码手动查询进度，不要重复提交。"
                    }
                    DeliveryState::Known => "已有回执。最新处理状态请用原码查询进度。",
                    DeliveryState::Missing => {
                        "原码未查到记录，请在查询进度中核对原内容后再决定是否重试。"
                    }
                }
            } else {
                "预览和导出都在本机完成。只有确认提交后才会发给维护者，不公开到 GitHub。"
            },
        );
        ui.separator();
        ScrollArea::vertical()
            .max_height((ctx.content_rect().height() - 135.).clamp(130., 462.))
            .auto_shrink([false, false])
            .min_scrolled_height(120.)
            .id_salt((
                "反馈内容",
                state.preview.is_some(),
                state.tracking,
                state.ask,
            ))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                if let Some(op) = state.ask {
                    state.question(app, ui, op);
                    return;
                }
                ui.add_enabled_ui(!busy, |ui| {
                    if state.tracking {
                        state.tracking_view(app, ui)
                    } else if state.preview.is_none() {
                        state.editor(app, ui)
                    } else {
                        state.review(app, ui)
                    }
                });
                if busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        hint(
                            ui,
                            if app.busy(SUBMIT) || app.busy(STATUS) || app.busy(RESULT) {
                                "正在联系反馈站…"
                            } else {
                                "正在本机处理…"
                            },
                        );
                    });
                } else if let Some((note, err)) = &state.message {
                    ui.colored_label(if *err { p.bad } else { p.accent }, note);
                }
                ui.add_space(20.);
            });
    });
    if !busy && modal.should_close() {
        if state.ask.is_some() {
            state.ask = None;
        } else {
            state.close_requested();
        }
    }
    if state.visible {
        app.feedback_box = state;
    } else {
        for k in KEYS {
            app.invalidate(k);
        }
    }
}
