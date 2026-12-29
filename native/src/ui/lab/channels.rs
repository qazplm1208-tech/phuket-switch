use super::*;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Weak,
};

const MONITORS: &str = "/api/monitors";
const REFRESH: Duration = Duration::from_secs(60);
const MAX_PARALLEL: usize = 3;

#[derive(Default)]
pub(super) struct Monitor {
    owner: i64,
    period: usize,
    hide_gemini: bool,
    channel_page: usize,
    detail: Option<i64>,
    detail_page: usize,
    loaded: HashSet<i64>,
    cloud_due: Option<Instant>,
    local_due: Option<Instant>,
    log_snapshot: Weak<Value>,
    health: Value,
    health_page: usize,
    probes: Probes,
}

fn countdown(ui: &Ui, next: &mut Option<Instant>) -> u64 {
    ui.ctx().request_repaint_after(Duration::from_secs(1));
    next.get_or_insert_with(|| Instant::now() + REFRESH)
        .saturating_duration_since(Instant::now())
        .as_secs_f32()
        .ceil() as u64
}

fn page_range(ui: &mut Ui, page: &mut usize, count: usize, size: usize) -> std::ops::Range<usize> {
    let pages = count.div_ceil(size).max(1);
    *page = (*page).min(pages - 1);
    if pages > 1 {
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled_ui(*page > 0, |ui| button(ui, "上一页"))
                .inner
                .clicked()
            {
                *page = page.saturating_sub(1);
            }
            hint(
                ui,
                &format!("第 {} / {pages} 页 · 共 {count} 项", *page + 1),
            );
            if ui
                .add_enabled_ui(*page + 1 < pages, |ui| button(ui, "下一页"))
                .inner
                .clicked()
            {
                *page += 1;
            }
        });
    }
    let from = *page * size;
    from..(from + size).min(count)
}

fn status(ui: &Ui, raw: &str) -> (&'static str, Color32) {
    let p = palette(ui);
    match raw {
        "operational" => ("正常", p.good),
        "degraded" => ("波动", p.warn),
        "error" | "failed" => ("异常", p.bad),
        _ => ("未知", p.muted),
    }
}

fn timeline(ui: &mut Ui, item: &Value) {
    let mut points = arr(&item["timeline"])
        .iter()
        .filter(|v| v.is_object())
        .collect::<Vec<_>>();
    points.sort_by(|a, b| s(a, "checked_at").cmp(s(b, "checked_at")));
    let last = &points[points.len().saturating_sub(60)..];
    let p = palette(ui);
    let (area, hover) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
    let width = area.width() / 60.0;
    let selected = hover
        .hover_pos()
        .map(|pos| (((pos.x - area.left()) / width).floor() as usize).min(59));
    let id = hover.id.with("时间轴");
    if hover.clicked() {
        hover.request_focus();
    }
    let mut pos = ui.data(|d| d.get_temp::<usize>(id)).unwrap_or(59);
    if hover.has_focus() {
        if ui.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
            pos = pos.saturating_sub(1);
        }
        if ui.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
            pos = (pos + 1).min(59);
        }
    }
    if let Some(index) = selected {
        pos = index;
    }
    ui.data_mut(|d| d.insert_temp(id, pos));
    let focused = hover.has_focus();
    let point = |index: usize| {
        index
            .checked_sub(60 - last.len())
            .and_then(|i| last.get(i).copied())
    };
    for i in 0..60 {
        let color = point(i).map_or(p.border, |v| status(ui, s(v, "status")).1);
        let height = if (selected.is_some() || focused) && pos == i {
            22.0
        } else {
            15.0
        };
        let rect = Rect::from_center_size(
            pos2(area.left() + (i as f32 + 0.5) * width, area.center().y),
            vec2((width - 2.0).max(1.0), height),
        );
        ui.painter().rect_filled(rect, 2.0, color);
    }
    let description = point(pos)
        .map(|v| {
            format!(
                "{} · {} · 对话 {} · Ping {}",
                time_label(s(v, "checked_at")),
                status(ui, s(v, "status")).0,
                ms(&v["latency_ms"]),
                ms(&v["ping_latency_ms"])
            )
        })
        .unwrap_or_else(|| "此节点无记录".into());
    hover.on_hover_text(&description);
    if focused {
        hint(ui, &description);
    } else {
        ui.horizontal(|ui| {
            hint(ui, "60 次检查");
            right(ui, |ui| hint(ui, "最近"));
        });
    }
}

impl Monitor {
    pub(super) fn clear_local_health(&mut self) {
        self.health = Value::Null;
        self.log_snapshot = Weak::new();
        self.health_page = 0;
    }

    pub(super) fn reset_cloud(&mut self, owner: Option<i64>) {
        self.owner = owner.unwrap_or_default();
        self.detail = None;
        self.loaded.clear();
        self.cloud_due = None;
        self.channel_page = 0;
    }

    pub(super) fn show(&mut self, app: &mut Studio, ui: &mut Ui, online: bool) {
        if online {
            self.channels(app, ui);
        }
        ui.add_space(12.0);
        self.group_health(app, ui);
        ui.add_space(12.0);
        self.probes.show(app, ui);
    }

    fn detail_key(&self, id: i64) -> String {
        format!("通道.渠道详情.{}.{id}", self.owner)
    }

    fn ensure_detail(&mut self, app: &mut Studio, id: i64) {
        let key = self.detail_key(id);
        if !app.data(&key).is_null() || app.busy(&key) || app.error(&key).is_some() {
            return;
        }
        if self
            .loaded
            .iter()
            .filter(|&&i| app.busy(&self.detail_key(i)))
            .count()
            >= MAX_PARALLEL
        {
            return;
        }
        self.loaded.insert(id);
        app.load(&key, &format!("/api/monitors/{id}/status"));
    }

    fn channels(&mut self, app: &mut Studio, ui: &mut Ui) {
        let key = format!("通道.实时.{}", self.owner);
        let left = countdown(ui, &mut self.cloud_due);
        app.load(&key, MONITORS);
        let data = app.data(&key);
        let p = palette(ui);
        let channels = arr(&data)
            .iter()
            .filter(|m| {
                !self.hide_gemini
                    || !["name", "provider", "group_name", "primary_model"]
                        .iter()
                        .any(|field| s(m, field).to_ascii_lowercase().contains("gemini"))
            })
            .collect::<Vec<_>>();
        let operational = channels
            .iter()
            .filter(|m| m["primary_status"] == "operational")
            .count();
        let mut refresh = left == 0 && !app.busy(&key);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            for (i, title) in ["7 天", "15 天", "30 天"].iter().enumerate() {
                ui.selectable_value(&mut self.period, i, *title);
            }
            if channels.is_empty() || app.error(&key).is_some() {
                chip(ui, "暂无状态", p.muted);
            } else {
                chip(
                    ui,
                    &format!("正常 {operational} / {}", channels.len()),
                    if operational == channels.len() {
                        p.good
                    } else {
                        p.warn
                    },
                );
            }
            ui.add_space((ui.available_width() - 230.0).max(0.0));
            if toggle(ui, &mut self.hide_gemini, "隐藏 Gemini") {
                self.channel_page = 0;
            }
            hint(ui, &format!("{left}s"));
            if ui
                .add_enabled_ui(!app.busy(&key), |ui| {
                    icon_button(ui, Icon::Refresh, "刷新渠道状态")
                })
                .inner
                .clicked()
            {
                refresh = true;
            }
        });
        ui.separator();
        if refresh {
            self.cloud_due = Some(Instant::now() + REFRESH);
            app.reload(&key, MONITORS);
            for id in std::mem::take(&mut self.loaded) {
                app.invalidate(&self.detail_key(id));
            }
        }
        app.feedback(ui, &key);
        if data.is_null() {
            return;
        }
        if channels.is_empty() {
            empty(ui, "没有匹配的渠道", "可调整筛选条件，或刷新渠道状态。");
            return;
        }
        let range = page_range(ui, &mut self.channel_page, channels.len(), 12);
        let visible = &channels[range];
        if let Some(id) = self.detail {
            self.ensure_detail(app, id);
        }
        if self.period != 0 {
            for item in visible {
                if let Some(id) = item["id"].as_i64().filter(|&v| v > 0) {
                    self.ensure_detail(app, id);
                }
            }
            if visible
                .iter()
                .filter_map(|m| m["id"].as_i64())
                .any(|id| app.error(&self.detail_key(id)).is_some())
            {
                ui.colored_label(p.warn, "部分渠道的可用率暂不可用，请刷新渠道状态。");
            }
        }
        ui.add_space(6.0);
        let columns = if ui.available_width() < 650.0 { 1 } else { 2 };
        for pair in visible.chunks(columns) {
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.columns(columns, |cells| {
                    for (cell, &item) in cells.iter_mut().zip(pair) {
                        cell.spacing_mut().item_spacing.x = 6.0;
                        self.channel_card(app, cell, item);
                    }
                });
            });
        }
        if let Some(id) = self.detail {
            if let Some(item) = channels.iter().find(|m| m["id"] == id) {
                self.detail_modal(app, ui, item, id);
            } else {
                self.detail = None;
            }
        }
    }

    fn channel_card(&mut self, app: &mut Studio, ui: &mut Ui, item: &Value) {
        let Some(id) = item["id"].as_i64().filter(|&n| n > 0) else {
            return;
        };
        let detail = app.data(&self.detail_key(id));
        let days = [7, 15, 30][self.period];
        let model = arr(&detail["models"])
            .iter()
            .find(|m| m["model"] == item["primary_model"]);
        let availability = match self.period {
            0 => &item["availability_7d"],
            1 => model
                .map(|v| &v["availability_15d"])
                .unwrap_or(&Value::Null),
            _ => model
                .map(|v| &v["availability_30d"])
                .unwrap_or(&Value::Null),
        };
        ui.push_id(("通道", id), |ui| {
            let card_area = card(ui, |ui| {
                ui.horizontal(|ui| {
                    let (label, color) = status(ui, s(item, "primary_status"));
                    ui.add_sized(
                        [ui.available_width() - 72.0, 24.0],
                        Label::new(RichText::new(s(item, "name")).strong().size(15.0)).truncate(),
                    )
                    .on_hover_text(s(item, "name"));
                    right(ui, |ui| chip(ui, label, color));
                });
                let model = if s(item, "primary_model").is_empty() {
                    "未知模型"
                } else {
                    s(item, "primary_model")
                };
                let meta = format!("{} · {}", s(item, "provider"), model);
                ui.add(
                    Label::new(RichText::new(&meta).size(12.0).color(palette(ui).muted)).truncate(),
                )
                .on_hover_text(meta);
                ui.add_space(5.0);
                compact_metrics(
                    ui,
                    &[
                        (&format!("{days} 天可用率"), percent(availability)),
                        ("对话延迟", ms(&item["primary_latency_ms"])),
                        ("Ping 延迟", ms(&item["primary_ping_latency_ms"])),
                    ],
                );
                ui.add_space(5.0);
                timeline(ui, item);
                ui.min_rect()
            });
            let response = ui
                .interact(
                    card_area.expand(12.0),
                    ui.id().with("渠道详情"),
                    Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if response.clicked() {
                self.detail = Some(id);
                self.detail_page = 0;
                self.ensure_detail(app, id);
            }
        });
    }

    fn detail_modal(&mut self, app: &mut Studio, ui: &mut Ui, item: &Value, id: i64) {
        let key = self.detail_key(id);
        let detail = app.data(&key);
        let width = (ui.ctx().content_rect().width() - 68.0).clamp(490.0, 920.0);
        let modal = egui::Modal::new(Id::new(("通道.详情", id))).show(ui.ctx(), |ui| {
            ui.set_width(width);
            let close = ui
                .horizontal(|ui| {
                    section(ui, &short(s(item, "name"), 42));
                    right(ui, |ui| button(ui, "关闭").clicked())
                })
                .inner;
            let p = palette(ui);
            ui.horizontal_wrapped(|ui| {
                chip(ui, s(item, "provider"), p.muted);
                if !s(item, "group_name").is_empty() {
                    chip(ui, s(item, "group_name"), p.muted);
                }
            });
            feedback(app, ui, &key);
            let models = arr(&detail["models"]);
            if detail.is_object() && models.is_empty() {
                empty(ui, "暂无模型检查记录", "官网尚未提供该通道的模型明细。");
            } else if !models.is_empty() {
                let visible = page_range(ui, &mut self.detail_page, models.len(), 12);
                ScrollArea::vertical()
                    .id_salt(("通道.模型", id))
                    .max_height(395.0)
                    .show(ui, |ui| {
                        let widths = [2.3, 0.9, 1.0, 1.25, 1.25, 1.25, 1.5];
                        table_header(
                            ui,
                            &widths,
                            &[
                                "模型",
                                "状态",
                                "延迟",
                                "7 天可用率",
                                "15 天可用率",
                                "30 天可用率",
                                "7 天平均延迟",
                            ],
                        );
                        for m in &models[visible] {
                            ui.separator();
                            table_row(ui, &widths, |ui, index| match index {
                                0 => cell(ui, s(m, "model")),
                                1 => {
                                    let (label, color) = status(ui, s(m, "latest_status"));
                                    chip(ui, label, color);
                                }
                                2 => cell(ui, &ms(&m["latest_latency_ms"])),
                                3 => cell(ui, &percent(&m["availability_7d"])),
                                4 => cell(ui, &percent(&m["availability_15d"])),
                                5 => cell(ui, &percent(&m["availability_30d"])),
                                _ => cell(ui, &ms(&m["avg_latency_7d_ms"])),
                            });
                        }
                    });
            } else if !app.busy(&key) && app.error(&key).is_none() {
                hint(ui, "正在等待其他渠道详情加载。");
            }
            close
        });
        if modal.inner || modal.should_close() {
            self.detail = None;
        }
    }

    fn group_health(&mut self, app: &mut Studio, ui: &mut Ui) {
        let left = countdown(ui, &mut self.local_due);
        let mut refresh = left == 0;
        log_snapshot::load(app);
        let logs = app.data("logs");
        if !logs.is_null() && !self.log_snapshot.ptr_eq(&Arc::downgrade(&logs)) {
            self.health = crate::diagnostics::health(arr(&logs["items"]));
            self.log_snapshot = Arc::downgrade(&logs);
        }
        let groups = arr(&self.health);
        let p = palette(ui);
        ui.horizontal(|ui| {
            section(ui, "本机分组健康度");
            if !logs.is_null() {
                chip(ui, &groups.len().to_string(), p.muted);
            }
            right(ui, |ui| {
                if ui
                    .add_enabled_ui(!app.busy("logs"), |ui| {
                        icon_button(ui, Icon::Refresh, "刷新本机分组健康度")
                    })
                    .inner
                    .clicked()
                {
                    refresh = true;
                }
            });
        });
        if refresh && !app.busy("logs") {
            self.local_due = Some(Instant::now() + REFRESH);
            log_snapshot::refresh(app);
        }
        log_snapshot::status(app, ui);
        proxy::log_save_status(ui, &logs);
        if logs.is_null() {
            return;
        }
        if groups.is_empty() {
            empty(
                ui,
                "尚无本地代理记录",
                "开启本地代理的请求日志后，已完成的请求会按最终上游归组。",
            );
        } else {
            let range = page_range(ui, &mut self.health_page, groups.len(), 10);
            card(ui, |ui| {
                let weights = [2.25, 1.45, 1.55, 1.6, 1.45, 0.7];
                table_header(
                    ui,
                    &weights,
                    &[
                        "分组 / 供应商",
                        "成功率",
                        "首字中位数",
                        "断流率",
                        "缓存读取率",
                        "取消",
                    ],
                );
                for g in &groups[range] {
                    ui.separator();
                    table_row(ui, &weights, |ui, i| match i {
                        0 => {
                            ui.add(Label::new(RichText::new(s(g, "name")).strong()).truncate())
                                .on_hover_text(s(g, "name"));
                            if g["grouped"] == false {
                                hint(ui, "按供应商统计");
                            }
                        }
                        1 => {
                            let color = match g["successPct"].as_f64() {
                                Some(v) if v >= 100.0 => p.good,
                                Some(_) => p.warn,
                                None => p.muted,
                            };
                            chip(ui, &percent(&g["successPct"]), color);
                            hint(
                                ui,
                                &format!(
                                    "{} / {} 次",
                                    display(&g["completed"]),
                                    display(&g["count"])
                                ),
                            );
                        }
                        2 => {
                            cell(ui, &ms(&g["firstToken"]));
                            hint(ui, &format!("{} 次上报", display(&g["firstTokenCount"])));
                        }
                        3 => {
                            cell(ui, &percent(&g["interruptionPct"]));
                            hint(
                                ui,
                                &format!(
                                    "{} / {} 次流式",
                                    display(&g["interrupted"]),
                                    display(&g["streams"])
                                ),
                            );
                        }
                        4 => cell(ui, &percent(&g["cachePct"])),
                        _ => cell(ui, &display(&g["cancelled"])),
                    });
                }
            });
        }
        quiet_group(ui, |ui| {
            ui.label(RichText::new("按最终上游汇总最近 1,000 条本机记录。成功率不计取消和未发送；断流率仅计可识别的流。首字和缓存只统计成功且已上报的数据，缓存按输入词元加权。").size(12.).color(p.muted));
        });
    }
}

#[derive(Default)]
struct Probes {
    page: usize,
    confirm: Vec<String>,
    queue: VecDeque<String>,
    active: HashSet<String>,
    results: HashMap<String, Value>,
    total: usize,
    completed: usize,
    passed: usize,
    last_frame: u64,
}

impl Probes {
    fn running(&self) -> bool {
        !self.queue.is_empty() || !self.active.is_empty()
    }

    fn advance(&mut self, app: &mut Studio, providers: &[Value]) {
        for id in std::mem::take(&mut self.active) {
            let key = format!("通道.探活.{id}");
            if app.busy(&key) {
                self.active.insert(id);
                continue;
            }
            let result = match app.take_result(&key) {
                Some(Ok(v)) => v,
                Some(Err(e)) => json!({"ok":false,"error":e.to_string()}),
                None => app.data(&key).as_ref().clone(),
            };
            app.invalidate(&key);
            self.completed += 1;
            self.passed += usize::from(result["ok"] == true);
            self.results.insert(id, result);
        }
        while self.active.len() < MAX_PARALLEL {
            let Some(id) = self.queue.pop_front() else {
                break;
            };
            if !providers.iter().any(|v| v["id"] == id) {
                continue;
            }
            app.request(
                &format!("通道.探活.{id}"),
                "POST",
                PROBE,
                json!({"providerId":id}),
            );
            self.active.insert(id);
        }
        if !self.running() && self.total > 0 {
            app.notice(format!(
                "本地探活完成，{} / {} 个端点正常。",
                self.passed, self.completed
            ));
            self.total = 0;
        }
    }

    fn show(&mut self, app: &mut Studio, ui: &mut Ui) {
        let frame = ui.ctx().cumulative_frame_nr();
        if frame > self.last_frame.saturating_add(1) {
            self.queue.clear();
            self.confirm.clear();
        }
        self.last_frame = frame;
        app.load("providers", PROVIDERS);
        let data = app.data("providers");
        let providers = arr(&data);
        if !data.is_null() {
            self.advance(app, providers);
        }
        let p = palette(ui);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                section(ui, "本地端点探活");
                right(ui, |ui| {
                    if self.running() {
                        if !self.queue.is_empty() && button(ui, "停止后续探活").clicked() {
                            self.queue.clear();
                            self.total = self.completed + self.active.len();
                        }
                        hint(ui, &format!("{} / {}", self.completed, self.total));
                    } else if ui
                        .add_enabled_ui(!providers.is_empty(), |ui| button(ui, "一键探活"))
                        .inner
                        .clicked()
                    {
                        self.confirm = providers.iter().map(|p| s(p, "id").to_owned()).collect();
                    }
                });
            });
            feedback(app, ui, "providers");
            if data.is_null() {
                return;
            }
            if providers.is_empty() {
                empty(ui, "暂无本地端点", "请先保存至少一个供应商。");
                if button(ui, "前往供应商").clicked() {
                    app.goto(Page::Providers);
                }
                return;
            }
            let range = page_range(ui, &mut self.page, providers.len(), 12);
            let widths = [2.3, 1.9, 1.4, 1.05, 1.6];
            table_header(ui, &widths, &["供应商", "协议", "状态", "延迟", "检查时间"]);
            for provider in &providers[range] {
                let id = s(provider, "id");
                let running = self.running();
                let result = self.results.get(id).unwrap_or(&Value::Null);
                let mut single = false;
                ui.separator();
                ui.push_id(id, |ui| {
                    table_row(ui, &widths, |ui, i| match i {
                        0 => {
                            let name = s(provider, "name");
                            if ui
                                .add(
                                    Label::new(RichText::new(name).strong())
                                        .truncate()
                                        .sense(Sense::click()),
                                )
                                .on_hover_text(format!("{name} · 单独探活"))
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                                && !running
                            {
                                single = true;
                            }
                            if !s(result, "error").is_empty() {
                                ui.colored_label(p.bad, s(result, "error"));
                            }
                        }
                        1 => cell(ui, protocol_name(s(provider, "protocol"))),
                        2 => {
                            if self.active.contains(id) {
                                chip(ui, "检测中", p.accent);
                            } else if self.queue.iter().any(|v| v == id) {
                                chip(ui, "等待中", p.muted);
                            } else if result.is_object() {
                                let ok = result["ok"] == true;
                                let mut label = if ok {
                                    "正常".to_owned()
                                } else {
                                    "异常".to_owned()
                                };
                                if result["statusCode"].is_number() {
                                    label.push_str(&format!(
                                        " · {}",
                                        display(&result["statusCode"])
                                    ));
                                }
                                chip(ui, &label, if ok { p.good } else { p.bad });
                            } else {
                                chip(ui, "未探活", p.muted);
                            }
                        }
                        3 => cell(ui, &ms(&result["latencyMs"])),
                        _ => cell(ui, &time_label(s(result, "testedAt"))),
                    });
                });
                if single {
                    self.confirm = vec![id.to_owned()];
                }
            }
        });
        if !self.confirm.is_empty() {
            let n = self.confirm.len();
            let modal=egui::Modal::new(Id::new("通道.确认探活")).show(ui.ctx(),|ui|{
                ui.set_width(390.0);
                section(ui,"确认本地端点探活");
                let label=if n==1{
                    let name=providers.iter().find(|p|p["id"]==self.confirm[0]).map(|p|s(p,"name")).unwrap_or("当前供应商");
                    format!("「{}」",short(name,32))
                }else{format!("{n} 个已保存的供应商")};
                ui.label(format!("将查询{label}的模型列表，使用各自的凭据，每次最多并行 3 个端点。不提交对话或改动配置。"));
                ui.horizontal(|ui|{
                    let confirm=primary(ui,"确认探活").clicked();
                    let cancel=button(ui,"取消").clicked();
                    (confirm,cancel)
                }).inner
            });
            if modal.inner.0 {
                self.total = n;
                self.completed = 0;
                self.passed = 0;
                self.queue = std::mem::take(&mut self.confirm).into();
                for id in &self.queue {
                    self.results.remove(id);
                }
                self.advance(app, providers);
            } else if modal.inner.1 || modal.should_close() {
                self.confirm.clear();
            }
        }
    }
}
