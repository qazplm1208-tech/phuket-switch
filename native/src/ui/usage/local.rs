use super::*;
use data::{Entry, Filters, LocalCache, Outcome, Report};

const SESSIONS_PER_PAGE: usize = 6;
const ROWS_PER_PAGE: usize = 20;

#[derive(Default)]
pub(super) struct View {
    filters: Filters,
    cache: LocalCache,
    sessions: usize,
    models: usize,
    requests: usize,
    collapse_requests: bool,
    selected: Option<Selection>,
}

// 筛选键只用于精确比较。标题取自现有脱敏显示名，不能用键兜底。
pub(in crate::ui) struct LogScope {
    filters: Filters,
    pub(in crate::ui) labels: Vec<String>,
    pub(in crate::ui) wire: &'static str,
}

impl LogScope {
    pub(in crate::ui) fn includes(&self, row: &Value) -> bool {
        self.filters.includes(row)
    }
}

struct Selection {
    index: usize,
    key: Id,
}

fn request_key(row: &Value) -> Id {
    Id::new((
        s(row, "id"),
        s(row, "createdAt"),
        s(row, "appType"),
        s(row, "providerId"),
        data::conversation(row),
        data::model(row),
        s(row, "upstreamTransport"),
    ))
}

fn client(key: &str) -> &str {
    match key {
        "claude-desktop" => "Claude Desktop",
        "" => "未记录",
        _ => app_name(key),
    }
}
fn tokens(raw: Option<u64>) -> String {
    raw.map(number).unwrap_or_else(|| "—".to_owned())
}
fn pct(value: Option<f64>) -> String {
    value
        .map(|n| format!("{n:.1}%"))
        .unwrap_or_else(|| "—".to_owned())
}
fn ratio(a: usize, b: usize) -> String {
    pct((b != 0).then(|| 100. * a as f64 / b as f64))
}
fn ms(time: Option<f64>) -> String {
    time.map(|n| proxy::elapsed(&json!(n)))
        .unwrap_or_else(|| "—".to_owned())
}

impl View {
    fn log_scope(&self) -> LogScope {
        let filters = &self.filters;
        let options = &self.cache.options;
        let mut parts = Vec::new();
        match filters.conversation.as_str() {
            "" => {}
            data::UNASSIGNED => parts.push("未归属（含匿名）".into()),
            tag => {
                let name = labels::session(tag);
                parts.push(if name.starts_with("会话") {
                    name
                } else {
                    format!("会话 {name}")
                });
            }
        }
        for (name, key, labels) in [
            ("模型", &filters.model, &options.models),
            ("供应商", &filters.provider, &options.providers),
        ] {
            if !key.is_empty() {
                let label = labels
                    .iter()
                    .find(|(k, _)| k == key)
                    .map_or("原选项已失效", |(_, label)| label.as_str());
                parts.push(format!("{name} {label}"));
            }
        }
        LogScope {
            filters: filters.clone(),
            labels: parts,
            wire: match filters.wire.as_str() {
                "http" => "HTTP",
                "websocket" => "WebSocket",
                _ => "",
            },
        }
    }

    pub(super) fn close_detail(&mut self) {
        self.selected = None;
    }

    fn first_page(&mut self) {
        self.sessions = 0;
        self.models = 0;
        self.requests = 0;
        self.selected = None;
    }

    fn filters(&mut self, ui: &mut Ui) {
        let options = &self.cache.options;
        let wire = [
            ("".into(), "全部上游连接".into()),
            ("http".into(), "HTTP".into()),
            ("websocket".into(), "WebSocket".into()),
        ];
        let mut changed = false;
        // 窄窗保持两列，给来源全名和可反查的短码留出同一行空间。
        let count = if ui.available_width() >= 818. {
            4
        } else if ui.available_width() >= 320. {
            2
        } else {
            1
        };
        // 预留重置位置，筛选后下方的趋势图不因新增一行按钮而移动。
        let has_space = ui.available_width() >= 410.;
        let field_width = ui.available_width() - if has_space { 98. } else { 0. };
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(field_width);
                ui.columns(count, |cols| {
                    let fields = [
                        (
                            "会话",
                            &mut self.filters.conversation,
                            options.tags.as_slice(),
                            "全部会话",
                        ),
                        (
                            "模型",
                            &mut self.filters.model,
                            options.models.as_slice(),
                            "全部模型",
                        ),
                        (
                            "供应商",
                            &mut self.filters.provider,
                            options.providers.as_slice(),
                            "全部供应商",
                        ),
                        (
                            "连接",
                            &mut self.filters.wire,
                            wire.as_slice(),
                            "全部上游连接",
                        ),
                    ];
                    for (i, (name, value, choices, placeholder)) in fields.into_iter().enumerate() {
                        let col = &mut cols[i % count];
                        changed |= options
                            .sources
                            .filter(col, name, value, choices, placeholder);
                    }
                });
                if !has_space
                    && self.filters != Filters::default()
                    && button(ui, "清除筛选").clicked()
                {
                    self.filters = Filters::default();
                    changed = true;
                }
            });
            if has_space
                && ui
                    .add_enabled_ui(self.filters != Filters::default(), |ui| {
                        button(ui, "清除筛选")
                    })
                    .inner
                    .clicked()
            {
                self.filters = Filters::default();
                changed = true;
            }
        });
        if changed {
            self.first_page();
            ui.ctx().request_repaint();
        }
    }

    fn select_conversation(&mut self, tag: &str, ui: &Ui) {
        if tag.is_empty() || tag == self.filters.conversation {
            return;
        }
        self.filters.conversation = tag.to_owned();
        self.first_page();
        ui.ctx().request_repaint();
    }

    fn reconcile(&mut self, ui: &mut Ui, history: &[Value], bills: &Value) {
        let p = palette(ui);
        let result = &self.cache.charges;
        let summary = &result.summary;
        let mut selected = None;
        let details = if summary.read.is_some() {
            "已含在实扣内"
        } else {
            "分项不全或未上报"
        };
        four_metrics(
            ui,
            [
                (
                    "已核实扣费（点）",
                    amount(summary.actual),
                    format!("唯一匹配 {} 笔", summary.matched),
                ),
                ("缓存读取费", amount(summary.read), details.into()),
                ("缓存写入费", amount(summary.write), details.into()),
                (
                    "待核对",
                    summary.pending().to_string(),
                    if summary.ambiguous > 0 {
                        format!("其中 {} 笔有歧义", summary.ambiguous)
                    } else {
                        "未计入实扣".into()
                    },
                ),
            ],
        );
        let groups = &result.conversations;
        quiet_group(ui, |ui| {
            if bills["partial"] == true {
                ui.colored_label(
                    p.warn,
                    "网站仅返回部分账单。已核实金额不是全部消费，未查到的费用不按零计。",
                );
            }
            if summary.other > 0 {
                hint(
                    ui,
                    &format!(
                        "已核实金额中有 {} 笔来自失败、未完成、取消或结果未知的请求，共 {} 点。这些请求不参与缓存命中率。",
                        summary.other, summary.other_cost
                    ),
                );
            }
            hint(
                ui,
                "缓存读写费已包含在实扣中，不另加。任一笔缺分项则不合计分项。— 不代表免费，命中率不能换算为省下的金额。",
            );
            if groups.is_empty() {
                hint(ui, "当前筛选范围没有可核对的 PhuketAI 请求。");
            }
        });
        if groups.is_empty() {
            return;
        }
        let visible = data::page_range(&mut self.sessions, groups.len(), SESSIONS_PER_PAGE);
        card(ui, |ui| {
            ScrollArea::horizontal()
                .id_salt("用量.会话对账")
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    Grid::new("用量.会话账单")
                        .num_columns(6)
                        .striped(true)
                        .spacing(vec2(14., 10.))
                        .show(ui, |ui| {
                            for heading in [
                                "会话 · 最近请求",
                                "匹配 / 可核对",
                                "实扣（点）",
                                "缓存读费",
                                "缓存写费",
                                "计费档位",
                            ] {
                                hint(ui, heading);
                            }
                            ui.end_row();
                            for group in &groups[visible] {
                                let costs = &group.charges;
                                let time = time_label(s(&history[group.latest], "createdAt"));
                                if group.tag.is_empty() {
                                    ui.label(format!("未归属合计（非单一会话）\n{time}"));
                                } else if ui
                                    .link(format!("{}\n{time}", labels::session(&group.tag)))
                                    .on_hover_text("仅查看此会话")
                                    .clicked()
                                {
                                    selected = Some(group.tag.clone());
                                }
                                chip(
                                    ui,
                                    &format!("{} / {}", costs.matched, costs.count),
                                    if costs.matched == costs.count {
                                        p.good
                                    } else {
                                        p.warn
                                    },
                                );
                                ui.monospace(amount(costs.actual));
                                ui.monospace(amount(costs.read));
                                ui.monospace(amount(costs.write));
                                ui.label(costs.tier_names());
                                ui.end_row();
                            }
                        });
                });
            pages(ui, &mut self.sessions, groups.len(), SESSIONS_PER_PAGE);
            hint(
                ui,
                "只核对有完整用量的 PhuketAI 请求。计费档位以网站账单为准，匿名记录不按共享缓存键归为同一会话。",
            );
        });
        if let Some(tag) = selected {
            self.select_conversation(&tag, ui);
        }
    }

    fn trend(&mut self, ui: &mut Ui, items: &[Value]) {
        let report = &self.cache.report;
        if report.trend.is_empty() {
            return;
        }
        let p = palette(ui);
        let mut selected = None;
        let count = report.trend.len();
        let tags = report
            .trend
            .iter()
            .filter(|&&i| !data::conversation(&items[i]).is_empty())
            .count();
        let zero = report
            .trend
            .iter()
            .any(|&i| data::counter(&items[i]["cachedTokens"]) == Some(0));
        let guide = if tags == 0 {
            "这些请求未标记会话，悬停可查看明细。"
        } else if tags < count {
            "仅带会话标记的记录可点击筛选。"
        } else if zero {
            "空心点表示 0%，点击整列筛选会话。"
        } else {
            "点击柱形可筛选对应会话。"
        };
        card(ui, |ui| {
            // 单次上报不足以构成趋势；保留可点击刻度，不铺满一张空图。
            let single = count == 1 && ui.available_width() >= 475.;
            let strip = ui
                .horizontal_wrapped(|ui| {
                    section(ui, "缓存命中趋势");
                    if single {
                        hint(ui, "仅 1 次有效配对");
                        Some(
                            ui.allocate_exact_size(
                                vec2((ui.available_size_before_wrap().x - 4.).max(1.), 30.),
                                Sense::hover(),
                            )
                            .0,
                        )
                    } else {
                        hint(ui, &format!("最近 {count} 个配对 · 右端最新"));
                        ui.label(RichText::new(guide).size(12.).color(p.muted));
                        None
                    }
                })
                .inner;
            let height = if count <= 2 { 42. } else { 64. };
            let bounds = strip.unwrap_or_else(|| {
                ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover())
                    .0
            });
            // 保留整列命中区。最右一列是最近一次上报，横线是固定刻度而不是另一项统计。
            let axis = if !single && bounds.width() > 390. {
                39.
            } else {
                0.
            };
            let mut plot = bounds;
            plot.min.x += axis;
            for (rate, label) in [(1., "100%"), (0.5, "50%"), (0., "0%")] {
                let y = plot.bottom() - plot.height() * rate;
                if !single && (rate != 0.5 || count > 4) {
                    ui.painter()
                        .hline(plot.x_range(), y, Stroke::new(0.75_f32, p.border));
                }
                if axis > 0. {
                    ui.painter().text(
                        pos2(plot.left() - 7., y),
                        Align2::RIGHT_CENTER,
                        label,
                        FontId::proportional(10.5),
                        p.muted,
                    );
                }
            }
            let width = plot.width() / report.trend.len() as f32;
            let inline = !single && width >= 120.;
            for (slot, &index) in report.trend.iter().enumerate() {
                let row = &items[index];
                let Some((read, input)) = data::cache_pair(row) else {
                    continue;
                };
                let tag = data::conversation(row);
                let x = plot.left() + slot as f32 * width;
                let hit = Rect::from_min_size(pos2(x, bounds.top()), vec2(width, bounds.height()));
                let response = ui.interact(
                    hit,
                    ui.id().with(("缓存趋势", index, tag)),
                    if tag.is_empty() {
                        Sense::hover()
                    } else {
                        Sense::click()
                    },
                );
                if response.clicked() && !tag.is_empty() {
                    selected = Some(tag);
                }
                let w = (width * 0.52).clamp(2., if inline { 16. } else { 24. });
                let center_x = hit.center().x - if inline { 30. } else { 0. };
                let response = if tag.is_empty() {
                    response
                } else {
                    response.on_hover_cursor(egui::CursorIcon::PointingHand)
                };
                let label = data::pair_label(Some((read, input)));
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        if tag.is_empty() {
                            egui::WidgetType::Label
                        } else {
                            egui::WidgetType::Button
                        },
                        true,
                        format!("第 {} 条，缓存命中率 {}", slot + 1, label),
                    )
                });
                let highlight = response.hovered() || response.has_focus();
                if inline {
                    let x = center_x + w / 2. + 9.;
                    ui.painter().text(
                        pos2(x, hit.center().y - 7.),
                        Align2::LEFT_CENTER,
                        &label,
                        heading(13.),
                        if highlight { p.accent } else { p.text },
                    );
                    let time = time_label(s(row, "createdAt"));
                    ui.painter().text(
                        pos2(x, hit.center().y + 9.),
                        Align2::LEFT_CENTER,
                        time.get(6..).unwrap_or("—"),
                        FontId::monospace(11.5),
                        p.muted,
                    );
                }
                if single {
                    pair_strip(ui, hit, (read, input), &label, highlight, !tag.is_empty());
                } else if read == 0 {
                    // 零值在基线上画空心点，不把最小可见高度算作命中。点击仍用上面的整列。
                    let radius = (width * 0.18).clamp(2.5, 4.5);
                    let center = pos2(center_x, bounds.bottom() - radius);
                    let ink = if highlight { p.accent } else { p.primary };
                    ui.painter().circle(
                        center,
                        radius,
                        p.panel,
                        Stroke::new(if highlight { 2.5_f32 } else { 1.8_f32 }, ink),
                    );
                    if !inline && width >= 44. {
                        ui.painter().text(
                            center - vec2(0., radius + 4.),
                            Align2::CENTER_BOTTOM,
                            "0%",
                            FontId::proportional(11.5),
                            ink,
                        );
                    }
                } else {
                    let height = (bounds.height() * read as f32 / input as f32).max(2.);
                    let rect = Rect::from_min_size(
                        pos2(center_x - w / 2., bounds.bottom() - height),
                        vec2(w, height),
                    );
                    chart_column(ui, rect, highlight, slot + 1 == report.trend.len());
                }
                response.on_hover_ui(|ui| {
                    let sources = &self.cache.options.sources;
                    ui.label(format!(
                        "{} · {} · {} · {} · {}\n读取 {} / 输入 {} · {}",
                        time_label(s(row, "createdAt")),
                        sources.provider(row, 36),
                        sources.model(data::model(row)),
                        proxy::transport(s(row, "upstreamTransport")),
                        label,
                        number(read),
                        number(input),
                        if tag.is_empty() {
                            "未归属，不能按会话筛选"
                        } else {
                            "点击筛选此会话"
                        }
                    ));
                });
            }
            if !single {
                ui.add_space(2.);
            }
            if report.cold {
                ui.colored_label(p.warn,"此会话最近 3 个有效配对的输入均不少于 5 万词元，命中率均低于 10%。可检查切源、上下文压缩和前缀变化。");
            }
        });
        if let Some(tag) = selected {
            self.select_conversation(tag, ui);
        }
    }

    // 仅换快照时重找已打开的请求。无稳定编号、消失或重号都不沿用旧行号。
    fn refresh_detail(&mut self, history: &[Value]) {
        let previous = self.selected.take();
        self.first_page();
        let Some(mut selected) = previous else { return };
        let mut matches = self
            .cache
            .report
            .indices
            .iter()
            .enumerate()
            .filter(|&(_, &idx)| {
                !s(&history[idx], "id").is_empty() && request_key(&history[idx]) == selected.key
            });
        if let Some((pos, &idx)) = matches.next()
            && matches.next().is_none()
        {
            self.requests = pos / ROWS_PER_PAGE;
            selected.index = idx;
            self.selected = Some(selected);
        }
    }

    fn details<'a>(
        &mut self,
        ui: &mut Ui,
        history: &'a [Value],
        reporting: bool,
        logged: bool,
        stale: bool,
    ) -> Option<&'a Value> {
        let mut expanded = !self.collapse_requests;
        let indices = &self.cache.report.indices;
        ui.horizontal_wrapped(|ui| {
            toggle(ui, &mut expanded, "显示请求明细");
            hint(ui, &format!("共 {} 条", indices.len()));
        });
        self.collapse_requests = !expanded;
        if !expanded || indices.is_empty() {
            return None;
        }
        let shown = data::page_range(&mut self.requests, indices.len(), ROWS_PER_PAGE);
        let visible = &indices[shown];
        let mut opened = false;
        let p = palette(ui);
        card(ui, |ui| {
            ScrollArea::horizontal().id_salt("用量.请求明细").auto_shrink([false,true]).show(ui,|ui|{
                Grid::new(("用量.逐项实扣",logged)).num_columns(if logged{10}else{9}).striped(true).spacing(vec2(13.,10.)).show(ui,|ui|{
                    for label in ["时间 · 详情","状态","耗时","总词元","配对读取 / 配对输入","模型 · 供应商","客户端","输入","输出"]{
                        hint(ui,label);
                    }
                    if logged {hint(ui,"网站实扣 / 计费档位");}
                    ui.end_row();
                    for &idx in visible {
                        let row=&history[idx];
                        let tag=data::conversation(row);
                        let mut when=time_label(s(row,"createdAt"));
                        when.push_str(&format!("\n{}",labels::session(tag)));
                        let key = request_key(row);
                        if ui.push_id((key, idx), |ui| ui.link(when)).inner.on_hover_text("查看转发详情").clicked() {
                            self.selected = Some(Selection { index: idx, key });
                            opened = true;
                        }
                        let status=data::outcome(row);
                        let tone=match status {
                            Outcome::Completed=>p.good,Outcome::Cancelled|Outcome::Unsent=>p.warn,
                            Outcome::Unknown=>p.muted,_=>p.bad,
                        };
                        let code=if status==Outcome::Unknown {None} else {data::counter(&row["statusCode"])};
                        ui.colored_label(tone,format!("{}\n{}",tokens(code),status.label()));
                        ui.label(ms(data::counter(&row["latencyMs"]).map(|v|v as f64)));
                        ui.label(tokens(data::total_tokens(row)));
                        ui.label(if let Some((read,input))=data::cache_pair(row) {
                            format!("{} / {}\n{}",number(read),number(input),data::pair_label(Some((read,input))))
                        } else { "—".to_owned() });
                        let name=self.cache.options.sources.model(data::model(row));
                        let provider=self.cache.options.sources.provider(row,36);
                        let wire=match s(row,"upstreamTransport"){"http"=>"HTTP","websocket"=>"WS",_=>"—"};
                        ui.label(format!("{}\n{} · {wire}",short(name,22),self.cache.options.sources.provider(row,16)))
                            .on_hover_text(format!("{name}\n{provider}\n客户端 {} → 发出 {} → 上游 {}",
                                proxy::tier(s(row,"clientServiceTier")),proxy::tier(s(row,"serviceTier")),proxy::tier(s(row,"actualServiceTier"))));
                        ui.label(client(s(row,"appType")));
                        ui.label(tokens(data::counter(&row["inputTokens"])));
                        ui.label(tokens(data::counter(&row["outputTokens"])));
                        if logged {
                        match self.cache.ledger.entry(row) {
                            Some(Entry::Matched(charge))=>{
                                ui.label(RichText::new(format!("{} 点\n{}",charge.actual,charge.tier)).strong())
                                    .on_hover_text(format!("网站计费档位：{}\n缓存读费：{} 点\n缓存写费：{} 点\n分项已含在实扣内。",
                                        charge.tier,amount(charge.read),amount(charge.write)));
                            }
                            entry=>{
                                let reason=match entry {Some(Entry::Ambiguous)=>"有歧义，不计入实扣",Some(Entry::Pending)=>"待核对，尚无唯一匹配",_=>"暂无可核实的网站账单"};
                                ui.label(match entry { Some(Entry::Ambiguous)=>"有歧义",Some(Entry::Pending)=>"待核对",_=>"—" }).on_hover_text(reason);
                            }
                        }
                        }
                        ui.end_row();
                    }
                });
            });
            pages(ui, &mut self.requests, indices.len(), ROWS_PER_PAGE);
        });
        if reporting {
            return None;
        }
        let selection = self.selected.as_ref()?;
        let Some(row) = history
            .get(selection.index)
            .filter(|row| visible.contains(&selection.index) && request_key(row) == selection.key)
        else {
            self.close_detail();
            return None;
        };
        let screen = ui.ctx().content_rect();
        let mut close = false;
        let mut request_report = false;
        let frame = Frame::popup(ui.style())
            .inner_margin(Margin::symmetric(18, 14))
            .corner_radius(14);
        let modal = egui::Modal::new(selection.key.with("用量.请求详情"))
            .frame(frame)
            .show(ui.ctx(), |ui| {
                ui.set_width((screen.width() - 82.).clamp(240., 626.));
                // 折叠状态的上帧高度不是滚动上限，展开后按视口重新给出可用空间。
                ui.set_max_height((screen.height() - 72.).max(148.));
                ui.horizontal(|ui| {
                    section(ui, "本次请求");
                    if stale {
                        chip(ui, "刷新失败 · 旧数据", palette(ui).warn);
                    }
                    right(ui, |ui| close = button(ui, "关闭").clicked());
                });
                ui.separator();
                let mut area = ScrollArea::vertical()
                    .scroll_source(egui::scroll_area::ScrollSource {
                        drag: ui.input(|i| i.any_touches()),
                        ..Default::default()
                    })
                    .auto_shrink([false, true])
                    .max_height((screen.height() - 132.).max(96.));
                if opened {
                    area = area.vertical_scroll_offset(0.);
                }
                area.show(ui, |ui| {
                    let sources = &self.cache.options.sources;
                    request_report = matches!(
                        proxy::log_item(ui, row, sources, None),
                        Some(proxy::LogAction::Report)
                    );
                });
            });
        if close || modal.should_close() {
            self.close_detail();
            return None;
        }
        request_report.then_some(row)
    }
}

fn pair_strip(
    ui: &Ui,
    hit: Rect,
    (read, input): (u64, u64),
    label: &str,
    highlight: bool,
    clickable: bool,
) {
    let p = palette(ui);
    let x = hit.left() + 10.;
    let y = hit.center().y;
    let length = (hit.width() - 200.).max(32.);
    let ink = if highlight { p.accent } else { p.primary };
    ui.painter()
        .hline(x..=x + length, y, Stroke::new(4_f32, p.border));
    if read == 0 {
        ui.painter()
            .circle(pos2(x, y), 4.5, p.panel, Stroke::new(2_f32, ink));
    } else {
        let fill = if read == input {
            length
        } else {
            (length * read as f32 / input as f32).clamp(2., length - 2.)
        };
        ui.painter().hline(x..=x + fill, y, Stroke::new(5_f32, ink));
    }
    ui.painter().text(
        pos2(x + length + 12., y),
        Align2::LEFT_CENTER,
        label,
        heading(13.),
        p.text,
    );
    ui.painter().text(
        pos2(hit.right() - 3., y),
        Align2::RIGHT_CENTER,
        if clickable {
            "点击筛选此会话"
        } else {
            "未标记会话"
        },
        FontId::proportional(12.5),
        if clickable { p.accent } else { p.muted },
    );
}

fn four_metrics(ui: &mut Ui, items: [(&str, String, String); 4]) {
    let columns = if ui.available_width() >= 635. { 4 } else { 2 };
    for row in items.chunks(columns) {
        metric_row(ui, row);
    }
}

fn cache_overview(ui: &mut Ui, report: &Report, history: &[Value]) {
    let stats = &report.stats;
    let success = (
        "成功率",
        ratio(stats.successful, stats.requests),
        if stats.requests == 0 {
            "没有可判定的请求".into()
        } else {
            format!(
                "成功 {} · 失败或未完成 {}",
                stats.successful,
                stats.requests - stats.successful
            )
        },
    );
    let mut rates = vec![success];
    if let Some(&last) = report.trend.last() {
        let missing = stats.successful - stats.cache_reports;
        rates.extend([
            (
                "加权命中率",
                stats.cache_label(),
                format!(
                    "读取 {} / 输入 {}",
                    number(stats.paired_read),
                    number(stats.paired_input)
                ),
            ),
            (
                "有效配对 / 成功请求",
                format!("{} / {}", stats.cache_reports, stats.successful),
                if missing == 0 {
                    "成功请求均已配对".into()
                } else {
                    format!("{missing} 次缺项或无效")
                },
            ),
            (
                "最新有效命中率",
                data::cache_label(&history[last]),
                time_label(s(&history[last], "createdAt")),
            ),
        ]);
    } else if let Some(&latest) = report.indices.first() {
        let reason = if report.unknown == report.indices.len() {
            "未确认成功，无法计算命中率".into()
        } else if report.indices.len() == 1 {
            data::cache_reading(&history[latest])
                .err()
                .unwrap_or("没有有效配对")
                .to_owned()
        } else if stats.successful == 0 {
            "没有成功请求".into()
        } else {
            format!("{} 次成功请求未形成有效配对", stats.successful)
        };
        rates.push(("加权命中率", "—".into(), reason));
        rates.push((
            "最近请求",
            time_label(s(&history[latest], "createdAt")),
            data::outcome(&history[latest]).label().into(),
        ));
    }
    let width = ui.available_width();
    if width < 500. {
        card(ui, |ui| {
            ui.spacing_mut().interact_size.y = 20.;
            for (title, value, note) in rates {
                ui.horizontal_wrapped(|ui| {
                    hint(ui, title);
                    ui.strong(value);
                    hint(ui, &note);
                });
            }
        });
    } else if width < 635. && rates.len() == 4 {
        for group in rates.chunks(2) {
            metric_row(ui, group);
        }
    } else {
        metric_row(ui, &rates);
    }
}

fn metrics(ui: &mut Ui, report: &Report) {
    let stats = &report.stats;
    if stats.requests == 0 {
        return;
    }
    quiet_group(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = 22.;
            for (title, value) in [
                ("有效请求数", stats.requests.to_string()),
                ("首字中位数", ms(report.median_first)),
                ("总耗时中位数", ms(report.median_latency)),
                ("成功请求总词元", tokens(stats.total)),
            ] {
                hint(ui, title);
                ui.strong(value);
                ui.add_space(8.);
            }
        });
        hint(
            ui,
            &format!(
                "平均耗时 {}　·　成功请求平均首字 {}　·　成功输入 {} / 输出 {} 词元",
                ms(stats.average()),
                ms(report.average_first),
                tokens(stats.input),
                tokens(stats.output)
            ),
        );
    });
}

fn model_summary(ui: &mut Ui, report: &Report, page: &mut usize, sources: &labels::Sources) {
    if report.groups.is_empty() {
        return;
    }
    let p = palette(ui);
    card(ui, |ui| {
        section(ui, "客户端请求分布");
        for (app, requests) in &report.clients {
            ui.horizontal(|ui| {
                ui.add_sized([136., 22.], Label::new(client(app)).truncate());
                let share = *requests as f32 / report.stats.requests.max(1) as f32;
                ui.add(
                    egui::ProgressBar::new(share)
                        .fill(p.accent)
                        .desired_width((ui.available_width() - 166.).max(65.))
                        .desired_height(7.),
                );
                hint(
                    ui,
                    &format!(
                        "{requests} 次 · {}",
                        ratio(*requests, report.stats.requests)
                    ),
                );
            });
        }
    });
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(ui, "按模型与客户端汇总");
            chip(ui, &report.groups.len().to_string(), p.muted);
        });
        let shown = data::page_range(page, report.groups.len(), ROWS_PER_PAGE);
        ScrollArea::horizontal()
            .id_salt("用量.本地模型")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                Grid::new("用量.客户端性能")
                    .num_columns(10)
                    .striped(true)
                    .spacing(vec2(12., 9.))
                    .show(ui, |ui| {
                        for title in [
                            "模型",
                            "客户端",
                            "请求数",
                            "成功数",
                            "成功输入",
                            "配对读取 / 配对输入",
                            "加权命中率",
                            "成功输出",
                            "总词元",
                            "平均耗时",
                        ] {
                            hint(ui, title);
                        }
                        ui.end_row();
                        for group in &report.groups[shown] {
                            let c = &group.stats;
                            let model = sources.model(&group.model);
                            ui.monospace(short(model, 24)).on_hover_text(model);
                            ui.label(client(&group.client));
                            ui.label(c.requests.to_string());
                            ui.label(c.successful.to_string());
                            ui.label(tokens(c.input));
                            ui.label(if c.cache_reports > 0 {
                                format!("{} / {}", number(c.paired_read), number(c.paired_input))
                            } else {
                                "—".into()
                            });
                            ui.label(c.cache_label());
                            ui.label(tokens(c.output));
                            ui.label(tokens(c.total));
                            ui.label(ms(c.average()));
                            ui.end_row();
                        }
                    });
            });
        pages(ui, page, report.groups.len(), ROWS_PER_PAGE);
    });
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    log_snapshot::load(app);
    let log = app.data("logs");
    let history = arr(&log["items"]);
    // 报告与请求详情互相替换；取消报告回原详情，不把两个弹层叠起来。
    let reporting = app.proxy.report.is_some();
    if reporting {
        log_report::show_single(app, ui);
    }
    let logged = app.data("auth")["authenticated"] == true;
    if logged && !history.is_empty() {
        app.load("billing", "/api/proxy/billing");
    }
    let billing = logged.then(|| app.data("billing")).filter(|v| !v.is_null());
    let view = &mut app.usage.local;
    if !history.is_empty() {
        view.cache.observe(&log, billing.as_ref());
        if view.cache.summarize(&log, &view.filters) {
            view.refresh_detail(history);
        }
    }
    let status = if history.is_empty() || view.filters == Filters::default() {
        format!("最近 {} 条", history.len())
    } else {
        format!(
            "匹配 {} 条 / 最近 {} 条",
            view.cache.report.indices.len(),
            history.len()
        )
    };
    let compact = ui.available_width() < 500.;
    let mut show_unknown = false;
    quiet_group(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(ui, "本机请求分析");
            if !compact && !history.is_empty() {
                let report = &app.usage.local.cache.report;
                chip(ui, &status, palette(ui).muted);
                if report.unknown > 0 {
                    show_unknown = ui
                        .add(
                            Button::new(
                                RichText::new(format!("结果未知 {} 条", report.unknown))
                                    .size(12.)
                                    .color(palette(ui).warn),
                            )
                            .small(),
                        )
                        .on_hover_text("在当前用量范围内查看结果未知的模型请求，不包含已确认失败。")
                        .clicked();
                }
                // 最近请求可能是失败或未上报用量的一次，不冒充最新有效配对。
                if (app.launch.demo || app.usage.local.filters != Filters::default())
                    && let Some(&idx) = report.indices.first()
                    && report.trend.last().is_some_and(|&i| i != idx)
                    && ui.available_size_before_wrap().x > 355.
                {
                    hint(
                        ui,
                        &format!("最近请求 {}", time_label(s(&history[idx], "createdAt"))),
                    );
                }
            }
            right(ui, |ui| {
                if button(ui, "刷新记录").clicked() {
                    log_snapshot::refresh(app);
                    app.invalidate("billing");
                }
                if button(ui, "查看请求日志").clicked() {
                    let scope = app.usage.local.log_scope();
                    app.go_tab(Page::Proxy, 5);
                    app.proxy.usage_logs(&app.ctx, scope);
                }
            });
        });
        log_snapshot::status(app, ui);
        if !show_unknown {
            proxy::log_save_status(ui, &log);
        }
    });
    if show_unknown {
        let scope = app.usage.local.log_scope();
        app.go_tab(Page::Proxy, 5);
        app.proxy.usage_logs(&app.ctx, scope);
        app.proxy.only_unknown();
        return;
    }
    if history.is_empty() {
        app.usage.local.close_detail();
        app.usage.local.cache = Default::default();
        if !log.is_null() && !app.busy("logs") && app.error("logs").is_none() {
            empty(
                ui,
                "暂无本地代理记录",
                "开启接管且启用请求记录后，本页将显示成功率、延迟和缓存数据。",
            );
        }
        return;
    }
    let view = &mut app.usage.local;
    let no_matches = view.filters != Filters::default() && view.cache.report.indices.is_empty();
    if no_matches {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                let p = palette(ui);
                let (r, _) = ui.allocate_exact_size(vec2(42., 68.), Sense::hover());
                ui.painter().circle_filled(r.center(), 19., p.faint);
                draw_icon(ui, r.center(), 18., Icon::Search, p.muted);
                ui.vertical(|ui| {
                    ui.add_space(6.);
                    section(ui, "没有符合筛选条件的请求");
                    hint(ui, "请更换下方条件，或清除筛选查看全部记录。");
                });
            });
        });
    } else if !view.cache.report.indices.is_empty() {
        cache_overview(ui, &view.cache.report, history);
    }
    quiet_group(ui, |ui| {
        if compact {
            hint(ui, &status);
        }
        view.filters(ui);
        let report = &view.cache.report;
        let mut exclusions = Vec::new();
        for (count, reason) in [
            (report.unknown, "结果未知"),
            (report.cancelled, "已取消"),
            (report.unsent, "未发送"),
        ] {
            if count > 0 {
                exclusions.push(format!("{count} 条{reason}"));
            }
        }
        let note = if no_matches || report.indices.is_empty() {
            return;
        } else if report.unknown == report.indices.len() {
            "结果未知不等于免费，实扣以网站账单为准。".into()
        } else if !exclusions.is_empty() {
            format!(
                "{}，不计入成功率。命中率不是节省金额。",
                exclusions.join("、")
            )
        } else {
            "加权命中率按配对输入计算。命中率不是节省金额，实扣以网站账单为准。".into()
        };
        ui.label(RichText::new(note).size(12.).color(palette(ui).muted));
    });
    if no_matches {
        return;
    }
    ui.add_space(4.);
    if logged {
        quiet_group(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                section(ui, "会话实扣");
                if let Some(bills) = &billing {
                    let summary = &app.usage.local.cache.charges.summary;
                    let p = palette(ui);
                    chip(
                        ui,
                        &format!("已匹配 {} / {} 笔", summary.matched, summary.count),
                        p.accent,
                    );
                    if bills["partial"] == true {
                        chip(ui, "部分账单", p.warn);
                    }
                    hint(
                        ui,
                        &format!("核对时间 {}", time_label(s(bills, "checkedAt"))),
                    );
                }
                if ui
                    .add_enabled_ui(!app.busy("billing"), |ui| button(ui, "重新核对账单"))
                    .inner
                    .clicked()
                {
                    app.invalidate("billing");
                }
            });
            app.feedback(ui, "billing");
        });
        if let Some(bills) = billing {
            app.usage.local.reconcile(ui, history, &bills);
        }
    }
    let view = &mut app.usage.local;
    view.trend(ui, history);
    metrics(ui, &view.cache.report);
    let auxiliary = history
        .iter()
        .filter(|row| !data::model_request(row))
        .count();
    if auxiliary > 0 {
        quiet_group(ui, |ui| {
            hint(
                ui,
                &format!("{auxiliary} 条文件等非推理操作仅保留在请求日志，不参与本页统计。"),
            )
        });
    }
    model_summary(
        ui,
        &view.cache.report,
        &mut view.models,
        &view.cache.options.sources,
    );
    let stale = app
        .cache
        .get(log_snapshot::KEY)
        .is_some_and(|c| c.failure.is_some());
    if let Some(row) = view.details(ui, history, reporting, logged, stale) {
        log_report::single(app, row);
    }
}
