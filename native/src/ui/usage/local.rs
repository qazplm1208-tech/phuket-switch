use super::*;
use data::{Entry, Filters, LocalCache, Report};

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
    selected: Option<usize>,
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
        ui.columns(2, |cols| {
            changed |= select(
                &mut cols[0],
                "会话",
                &mut self.filters.conversation,
                &options.tags,
                "全部会话",
            );
            changed |= select(
                &mut cols[0],
                "供应商",
                &mut self.filters.provider,
                &options.providers,
                "全部供应商",
            );
            changed |= select(
                &mut cols[1],
                "模型",
                &mut self.filters.model,
                &options.models,
                "全部模型",
            );
            changed |= select(
                &mut cols[1],
                "连接",
                &mut self.filters.wire,
                &wire,
                "全部上游连接",
            );
        });
        if self.filters != Filters::default() && button(ui, "清除筛选").clicked() {
            self.filters = Filters::default();
            changed = true;
        }
        if changed {
            self.first_page();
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
        ui.horizontal_wrapped(|ui| {
            chip(
                ui,
                &format!("已匹配 {} / {} 笔", summary.matched, summary.count),
                p.accent,
            );
            hint(
                ui,
                &format!("核对时间 {}", time_label(s(bills, "checkedAt"))),
            );
        });
        ui.columns(4, |columns| {
            metric(
                &mut columns[0],
                "确认实扣（点）",
                &amount(summary.actual),
                "仅含唯一匹配的账单",
            );
            metric(
                &mut columns[1],
                "缓存读取费",
                &amount(summary.read),
                "已包含在实扣中",
            );
            metric(
                &mut columns[2],
                "缓存写入费",
                &amount(summary.write),
                "已包含在实扣中",
            );
            let note = if summary.ambiguous > 0 {
                format!("其中 {} 笔有歧义", summary.ambiguous)
            } else {
                "未计入实扣".into()
            };
            metric(
                &mut columns[3],
                "待核对",
                &summary.pending().to_string(),
                &note,
            );
        });
        if bills["partial"] == true {
            ui.colored_label(p.warn, "网站仅返回部分账单，合计只包含已确认的消费。");
        }
        let groups = &result.conversations;
        if groups.is_empty() {
            hint(ui, "当前筛选范围没有可核对的 PhuketAI 请求。");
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
                                    ui.label(format!("无会话标记（合计）\n{time}"));
                                } else if ui
                                    .link(format!("{}\n{time}", short(&group.tag, 12)))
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
                "按当前筛选核对网站账单。缓存费用已含在实扣内；缺少分项不按零计，计费档位不从客户端或上游档位推断。",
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
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                section(ui, "缓存命中趋势");
                if let Some(&i) = report.trend.last() {
                    hint(
                        ui,
                        &format!(
                            "最近 {} 次有缓存上报的成功请求，最新 {}",
                            report.trend.len(),
                            pct(n(&items[i]["cacheHitRatePct"]))
                        ),
                    );
                }
            });
            let (bounds, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), 72.), Sense::hover());
            let width = bounds.width() / report.trend.len() as f32;
            for (slot, &index) in report.trend.iter().enumerate() {
                let row = &items[index];
                let value = n(&row["cacheHitRatePct"]).unwrap_or_default();
                let tag = s(row, "conversationTag");
                let x = bounds.left() + slot as f32 * width;
                let hit = Rect::from_min_size(pos2(x, bounds.top()), vec2(width, bounds.height()));
                let response = ui.interact(
                    hit,
                    ui.id().with(("缓存趋势", index)),
                    if tag.is_empty() {
                        Sense::hover()
                    } else {
                        Sense::click()
                    },
                );
                if response.clicked() && !tag.is_empty() {
                    selected = Some(tag);
                }
                let w = (width * 0.70).clamp(2., 40.);
                let height = bounds.height() * (value as f32 / 100.).clamp(0.03, 1.);
                let rect = Rect::from_min_size(
                    pos2(hit.center().x - w / 2., bounds.bottom() - height),
                    vec2(w, height),
                );
                ui.painter().rect_filled(
                    rect,
                    3.,
                    if response.hovered() {
                        p.accent
                    } else {
                        p.primary.gamma_multiply(0.8)
                    },
                );
                response.on_hover_text(format!(
                    "{} · {} · {} · {} · {value:.1}%",
                    time_label(s(row, "createdAt")),
                    display(&row["providerName"]),
                    data::model(row),
                    display(&row["upstreamTransport"])
                ));
            }
            hint(
                ui,
                "从左到右依次为较早到最新请求。点击带会话标记的柱形即可筛选。",
            );
            if report.cold {
                ui.colored_label(p.warn,"本会话最近三次长输入命中率均低于 10%，可检查供应商切换、上下文压缩和前缀是否变化。");
            }
        });
        if let Some(tag) = selected {
            self.select_conversation(tag, ui);
        }
    }

    fn details(&mut self, ui: &mut Ui, history: &[Value]) {
        let mut expanded = !self.collapse_requests;
        let indices = &self.cache.report.indices;
        ui.horizontal_wrapped(|ui| {
            toggle(ui, &mut expanded, "显示请求明细");
            hint(ui, &format!("共 {} 条", indices.len()));
        });
        self.collapse_requests = !expanded;
        if !expanded || indices.is_empty() {
            return;
        }
        let shown = data::page_range(&mut self.requests, indices.len(), ROWS_PER_PAGE);
        let visible = &indices[shown];
        if self.selected.is_some_and(|i| !visible.contains(&i)) {
            self.selected = None;
        }
        let p = palette(ui);
        card(ui, |ui| {
            ScrollArea::horizontal().id_salt("用量.请求明细").auto_shrink([false,true]).show(ui,|ui|{
                Grid::new("用量.逐项实扣").num_columns(10).striped(true).spacing(vec2(13.,10.)).show(ui,|ui|{
                    for label in ["时间 · 详情","客户端","模型 · 供应商","状态","网站实扣 / 计费档位","输入","缓存","输出","总词元","耗时"]{
                        hint(ui,label);
                    }
                    ui.end_row();
                    for &idx in visible {
                        let row=&history[idx];
                        let tag=s(row,"conversationTag");
                        let mut when=time_label(s(row,"createdAt"));
                        if !tag.is_empty(){when.push_str(&format!("\n{}",short(tag,10)));}
                        if ui.link(when).on_hover_text("查看或收起转发详情").clicked() {
                            self.selected=if self.selected==Some(idx){None}else{Some(idx)};
                        }
                        ui.label(client(s(row,"appType")));
                        let name=data::model(row);
                        let provider=s(row,"providerName");
                        let wire=match s(row,"upstreamTransport"){"http"=>"HTTP","websocket"=>"WS",_=>"—"};
                        ui.label(format!("{}\n{} · {wire}",short(name,22),short(provider,16)))
                            .on_hover_text(format!("{name}\n{provider}\n客户端 {} → 发出 {} → 上游 {}",
                                proxy::tier(s(row,"clientServiceTier")),proxy::tier(s(row,"serviceTier")),proxy::tier(s(row,"actualServiceTier"))));
                        let (status,ok)=proxy::status(row);
                        let tone=if ok{p.good}else if row["attempts"]==0 || row["statusCode"]==499 || row["outcome"]=="cancelled"{p.warn}else{p.bad};
                        ui.colored_label(tone,format!("{}\n{status}",display(&row["statusCode"])));
                        match self.cache.ledger.entry(row) {
                            Some(Entry::Matched(charge))=>{
                                ui.label(RichText::new(format!("{} 点\n{}",charge.actual,charge.tier)).strong())
                                    .on_hover_text(format!("网站计费档位：{}\n缓存读费：{} 点\n缓存写费：{} 点\n分项已含在实扣内。",
                                        charge.tier,amount(charge.read),amount(charge.write)));
                            }
                            entry=>{
                                let reason=match entry {Some(Entry::Ambiguous)=>"有歧义，不计入实扣",Some(Entry::Pending)=>"待核对，尚无唯一匹配",_=>"暂无可核实的网站账单"};
                                ui.label("—").on_hover_text(reason);
                            }
                        }
                        ui.label(count(&row["inputTokens"]));
                        ui.label(count(&row["cachedTokens"])).on_hover_text(format!("缓存命中率 {}",proxy::pct(&row["cacheHitRatePct"])));
                        ui.label(count(&row["outputTokens"]));
                        ui.label(tokens(data::total_tokens(row)));
                        ui.label(proxy::elapsed(&row["latencyMs"]));
                        ui.end_row();
                    }
                });
            });
            if let Some(idx) = self.selected {
                ui.separator();
                ui.push_id(("用量.请求展开", idx), |ui| {
                    if s(&history[idx], "effectiveModel").is_empty() {
                        hint(ui, &format!("请求模型：{}", data::model(&history[idx])));
                    }
                    proxy::log_item(ui, &history[idx]);
                });
            }
            pages(ui, &mut self.requests, indices.len(), ROWS_PER_PAGE);
        });
    }
}

fn metrics(ui: &mut Ui, report: &Report) {
    let stats = &report.stats;
    ui.columns(4, |cols| {
        metric(
            &mut cols[0],
            "成功率",
            &ratio(stats.successful, stats.requests),
            &format!("{} / {} 次", stats.successful, stats.requests),
        );
        metric(
            &mut cols[1],
            "缓存读取率",
            &pct(stats.cache_rate()),
            &format!("配对上报 {} 次", stats.cache_reports),
        );
        metric(
            &mut cols[2],
            "首字中位数",
            &ms(report.median_first),
            &format!("总耗时中位数 {}", ms(report.median_latency)),
        );
        metric(
            &mut cols[3],
            "总词元",
            &tokens(stats.total),
            &format!(
                "输入 {} · 输出 {}",
                tokens(stats.input),
                tokens(stats.output)
            ),
        );
    });
    hint(
        ui,
        &format!(
            "有效 {} 次，取消或未发送 {} 次。平均耗时 {}，成功请求平均首字 {}。缓存命中按成功请求的配对输入词元加权。",
            stats.requests,
            report.indices.len().saturating_sub(stats.requests),
            ms(stats.average()),
            ms(report.average_first)
        ),
    );
}

fn model_summary(ui: &mut Ui, report: &Report, page: &mut usize) {
    if report.groups.is_empty() {
        empty(
            ui,
            "暂无代理模型用量",
            "没有符合当前筛选条件的已发送模型请求。",
        );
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
                            "输入",
                            "缓存",
                            "输出",
                            "总词元",
                            "命中率",
                            "平均耗时",
                        ] {
                            hint(ui, title);
                        }
                        ui.end_row();
                        for group in &report.groups[shown] {
                            let c = &group.stats;
                            ui.monospace(short(&group.model, 24))
                                .on_hover_text(&group.model);
                            ui.label(client(&group.client));
                            ui.label(c.requests.to_string());
                            ui.label(c.successful.to_string());
                            for v in [c.input, c.read, c.output, c.total] {
                                ui.label(tokens(v));
                            }
                            ui.label(pct(c.cache_rate()));
                            ui.label(ms(c.average()));
                            ui.end_row();
                        }
                    });
            });
        pages(ui, page, report.groups.len(), ROWS_PER_PAGE);
    });
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    app.load_with(
        "logs",
        "/api/proxy/logs",
        json!({"limit":crate::db::LOG_CAPACITY}),
    );
    let log = app.data("logs");
    let history = arr(&log["items"]);
    ui.horizontal_wrapped(|ui| {
        section(ui, "本机请求分析");
        chip(ui, &format!("最近 {} 条", history.len()), palette(ui).muted);
        right(ui, |ui| {
            if button(ui, "刷新记录").clicked() {
                app.invalidate("logs");
                app.invalidate("billing");
            }
            if button(ui, "查看请求日志").clicked() {
                app.proxy.all_logs();
                app.go_tab(Page::Proxy, 5);
            }
        });
    });
    app.feedback(ui, "logs");
    proxy::log_save_status(ui, &log);
    if history.is_empty() {
        app.usage.local.cache = Default::default();
        if !app.busy("logs") && app.error("logs").is_none() {
            empty(
                ui,
                "暂无本地代理记录",
                "开启接管且启用请求记录后，本页将显示成功率、延迟和缓存数据。",
            );
        }
        return;
    }
    let files = history
        .iter()
        .filter(|v| v["fileAction"].is_string() || s(v, "model").starts_with("files:"))
        .count();
    if files > 0 {
        hint(
            ui,
            &format!("{files} 条文件操作仅计入请求日志，不计入模型成功率、缓存和词元。"),
        );
    }
    let logged = app.data("auth")["authenticated"] == true;
    if logged {
        app.load("billing", "/api/proxy/billing");
    }
    let billing = logged.then(|| app.data("billing")).filter(|v| !v.is_null());
    let view = &mut app.usage.local;
    view.cache.observe(&log, billing.as_ref());
    view.filters(ui);
    if view.cache.summarize(&log, &view.filters) {
        view.first_page();
    }
    ui.add_space(6.);
    metrics(ui, &view.cache.report);
    if logged {
        ui.horizontal_wrapped(|ui| {
            section(ui, "会话实扣");
            if ui
                .add_enabled_ui(!app.busy("billing"), |ui| button(ui, "重新核对账单"))
                .inner
                .clicked()
            {
                app.invalidate("billing");
            }
        });
        app.feedback(ui, "billing");
        if let Some(bills) = billing {
            app.usage.local.reconcile(ui, history, &bills);
        }
    } else {
        hint(ui, "登录 PhuketAI 后可核对网站实扣。本地统计无需登录。");
    }
    let view = &mut app.usage.local;
    view.trend(ui, history);
    model_summary(ui, &view.cache.report, &mut view.models);
    view.details(ui, history);
}
