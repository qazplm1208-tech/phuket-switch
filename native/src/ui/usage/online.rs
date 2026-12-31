use super::web::{count_text as count, price};
use super::*;

pub(super) const NAMES: &str = "用量.密钥名称";
const MODEL_PAGE: usize = 20;

fn summary(ui: &mut Ui, account: &Value, dashboard: &Value, costs: &data::AccountCosts) {
    let stats = &dashboard["stats"];
    let panel = account["quotaUnit"].is_number();
    let share = web::cache_share(stats);
    let today = costs.today_note.clone().unwrap_or_else(|| {
        if panel {
            return if costs.today.is_some() {
                "网站当日用量"
            } else {
                "用量未上报"
            }
            .into();
        }
        if costs.today.is_some() {
            "网站实扣".into()
        } else {
            "实扣未上报".into()
        }
    });
    let lifetime = costs.total_note.clone().unwrap_or_else(|| {
        if panel {
            return if costs.total.is_some() {
                "网站累计用量"
            } else {
                "用量未上报"
            }
            .into();
        }
        if costs.total.is_some() {
            format!(
                "累计充值 {}",
                web::account_value(&account["total_recharged"])
            )
        } else {
            "实扣未上报".into()
        }
    });
    // 累计一栏需说明缺项或部分来源时，把原有充值信息放回余额旁。
    let balance_note = if panel {
        "站点计价单位".to_owned()
    } else if costs.total_note.is_some() || costs.total.is_none() {
        format!(
            "累计充值 {} 点",
            web::account_value(&account["total_recharged"])
        )
    } else {
        "点数".to_owned()
    };
    let metrics = [
        (
            "账户余额",
            web::account_value(&account["balance"]),
            balance_note,
        ),
        ("今日消耗", amount(costs.today), today),
        ("累计消耗", amount(costs.total), lifetime),
        (
            "今日调用",
            count(&stats["today_requests"]),
            format!("总请求 {}", count(&stats["total_requests"])),
        ),
        (
            "今日词元",
            count(&stats["today_tokens"]),
            format!("累计词元 {}", count(&stats["total_tokens"])),
        ),
        ("缓存读取", count(&stats["total_cache_read_tokens"]), share),
    ];
    let columns = if ui.available_width() >= 1060. {
        6
    } else if ui.available_width() >= 500. {
        3
    } else {
        2
    };
    for row in metrics.chunks(columns) {
        metric_row(ui, row);
    }
    if panel {
        hint(
            ui,
            "按站点额度换算，可能包含订阅消耗，不等同于钱包扣款。时间按北京时间统计。",
        );
    }
    if stats.is_null() && !costs.fallback {
        quiet_group(ui, |ui| {
            hint(
                ui,
                "网站未返回汇总数据，缺失费用、请求数和词元数不按零计算。",
            )
        });
    }
}

fn trend(
    ui: &mut Ui,
    data: &Arc<Value>,
    period: Period,
    end: chrono::NaiveDate,
    costs: &data::AccountCosts,
) {
    if arr(&data["dashboard"]["trend"]).is_empty() {
        empty(
            ui,
            "暂无趋势数据",
            "网站未返回此时段趋势，调用明细单独列出。",
        );
        return;
    }
    let p = palette(ui);
    let timeline = web::Timeline::dashboard(data, period.days(), end);
    let points = &timeline.rows;
    card(ui, |ui| {
        let charges = points
            .iter()
            .map(|row| price(&row["actual_cost"]))
            .collect::<Vec<_>>();
        ui.horizontal_wrapped(|ui| {
            section(ui, &format!("{}消耗趋势", period.title()));
            if charges.iter().flatten().any(|v| v.points() == 0.) {
                hint(
                    ui,
                    if data["backend"] == "newapi" {
                        "0 用量为零"
                    } else {
                        "0 实扣为零"
                    },
                );
            }
            if charges.iter().filter(|c| c.is_none()).count() > timeline.gaps {
                hint(ui, "— 未上报");
            }
            if let Some(note) = timeline.note() {
                hint(ui, &note);
            }
            if let Some(total) = costs.total {
                let name = if costs.total_note.is_some() {
                    "密钥累计（部分）"
                } else if data["backend"] == "newapi" {
                    "账户累计消耗"
                } else {
                    "账户累计实扣"
                };
                right(ui, |ui| {
                    hint(ui, &format!("{name} {}", web::credits(Some(total))))
                });
            } else {
                right(ui, |ui| {
                    hint(
                        ui,
                        if data["backend"] == "newapi" {
                            "累计用量未上报"
                        } else {
                            "累计实扣未上报"
                        },
                    )
                });
            }
        });
        let extra = timeline.show_range(ui);
        if points.is_empty() {
            return;
        }
        let max = charges
            .iter()
            .flatten()
            .map(|c| c.points())
            .fold(0.0_f64, f64::max);
        // 在最小窗口与常规高度之间连续调整，避免刚过临界高度时读数贴到窗口下沿。
        let height = (ui.ctx().content_rect().height() - 546.).clamp(74., 128.);
        let (r, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), (height - extra).max(44.)),
            Sense::hover(),
        );
        let span = r.width() / points.len() as f32;
        for y in 0..=3 {
            ui.painter().hline(
                r.x_range(),
                r.bottom() - r.height() * y as f32 / 3.,
                Stroke::new(1_f32, p.border),
            );
        }
        let mut hovered = None;
        for (i, entry) in points.iter().enumerate() {
            let value = charges[i];
            let x = r.left() + span * (i as f32 + 0.5);
            let w = (span * 0.52).clamp(2., 28.);
            let target = Rect::from_min_size(pos2(x - span / 2., r.top()), vec2(span, r.height()));
            let response = ui.interact(target, ui.id().with(("网站消耗", i)), Sense::hover());
            if response.hovered() {
                hovered = Some(i);
            }
            let marker_color = if response.hovered() {
                p.accent
            } else {
                p.muted
            };
            if entry.is_null() && timeline.date(i).is_some() {
                ui.painter().text(
                    pos2(x, r.bottom() - 3.),
                    Align2::CENTER_BOTTOM,
                    "缺",
                    FontId::proportional(11.5),
                    marker_color,
                );
                continue;
            }
            match value.map(web::Cost::points) {
                Some(v) if v > 0. => {
                    let h = (r.height() * (v / max) as f32).max(2.);
                    let bar = Rect::from_min_max(
                        pos2(x - w / 2., r.bottom() - h),
                        pos2(x + w / 2., r.bottom()),
                    );
                    chart_column(ui, bar, response.hovered(), false);
                }
                marker => {
                    let text = if marker.is_some() { "0" } else { "—" };
                    ui.painter().text(
                        pos2(x, r.bottom() - 3.),
                        Align2::CENTER_BOTTOM,
                        text,
                        FontId::proportional(11.5),
                        marker_color,
                    );
                }
            }
        }
        timeline.footer(ui, hovered);
    });
}

fn models(ui: &mut Ui, dashboard: &Value, order: &[usize], page: &mut usize, cost_label: &str) {
    section(ui, "模型消耗");
    let list = arr(&dashboard["models"]);
    if list.is_empty() {
        empty(ui, "没有模型用量", "此时间段内没有返回模型明细。");
        return;
    }
    card(ui, |ui| {
        let range = data::page_range(page, order.len(), MODEL_PAGE);
        ScrollArea::horizontal()
            .id_salt("用量.网站模型")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                Grid::new("用量.模型列")
                    .num_columns(7)
                    .striped(true)
                    .spacing(vec2(14., 10.))
                    .show(ui, |ui| {
                        for name in [
                            "模型",
                            "请求数",
                            "输入词元",
                            "输出词元",
                            "缓存读取",
                            "缓存写入",
                            cost_label,
                        ] {
                            hint(ui, name);
                        }
                        ui.end_row();
                        for &index in &order[range] {
                            let row = &list[index];
                            ui.monospace(short(s(row, "model"), 30))
                                .on_hover_text(s(row, "model"));
                            for field in [
                                "requests",
                                "input_tokens",
                                "output_tokens",
                                "cache_read_tokens",
                                "cache_creation_tokens",
                            ] {
                                ui.label(count(&row[field]));
                            }
                            ui.strong(amount(price(&row["actual_cost"])));
                            ui.end_row();
                        }
                    });
            });
        pages(ui, page, order.len(), MODEL_PAGE);
    });
}

fn recent(ui: &mut Ui, logs: &[Value], cache: &data::OnlineCache, cost_label: &str) {
    ui.horizontal_wrapped(|ui| {
        section(ui, "近期调用明细");
        chip(ui, &logs.len().to_string(), palette(ui).muted);
    });
    if logs.is_empty() {
        empty(ui, "此时段暂无调用记录", "可切换统计时段查看其他记录。");
        return;
    }
    card(ui, |ui| {
        ScrollArea::horizontal()
            .id_salt("用量.近期调用")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                Grid::new("用量.明细列")
                    .num_columns(7)
                    .striped(true)
                    .spacing(vec2(14., 10.))
                    .show(ui, |ui| {
                        for heading in [
                            "时间",
                            "模型",
                            "密钥",
                            "输入词元",
                            "输出词元",
                            "耗时",
                            cost_label,
                        ] {
                            hint(ui, heading);
                        }
                        ui.end_row();
                        for log in logs {
                            ui.monospace(time_label(s(log, "created_at")));
                            ui.label(short(s(log, "model"), 26))
                                .on_hover_text(s(log, "model"));
                            let label = crate::redact(&cache.key_label(&log["api_key_id"]));
                            ui.label(short(&label, 18)).on_hover_text(label);
                            ui.label(count(&log["input_tokens"]));
                            ui.label(count(&log["output_tokens"]));
                            ui.label(proxy::elapsed(&log["duration_ms"]));
                            ui.strong(amount(price(&log["actual_cost"])));
                            ui.end_row();
                        }
                    });
            });
    });
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    let auth = app.data("auth");
    if auth["authenticated"] != true {
        if login_prompt(ui, "登录 PhuketAI 查看账户与调用明细") {
            app.go_tab(Page::Groups, 2)
        }
        return;
    }
    let end = if auth["backend"] == "newapi" {
        (chrono::Utc::now() + chrono::Duration::hours(8)).date_naive()
    } else {
        chrono::Local::now().date_naive()
    };
    if app
        .usage
        .day
        .replace(end)
        .is_some_and(|previous| previous != end)
    {
        app.invalidate("usage");
    }
    ui.horizontal_wrapped(|ui| {
        for period in [Period::Day, Period::Week, Period::Month] {
            if ui
                .selectable_value(&mut app.usage.period, period, period.title())
                .changed()
            {
                app.usage.model_page = 0;
                app.invalidate("usage");
            }
        }
        right(ui, |ui| {
            if button(ui, "刷新用量").clicked() {
                for key in ["usage", "account", NAMES] {
                    app.invalidate(key);
                }
            }
        });
    });
    let period = app.usage.period;
    let start = end - chrono::Days::new(period.days() - 1);
    app.load_with(
        "usage",
        "/api/phuket/usage",
        json!({"from":start.to_string(),"to":end.to_string()}),
    );
    app.load("account", "/api/phuket/account");
    // 不占用其它页面共享的 50 条密钥缓存。名称请求失败时按日志编号显示。
    app.load_with(NAMES, "/api/phuket/keys", json!({"page":1,"pageSize":100}));
    app.feedback(ui, "usage");
    app.feedback(ui, "account");
    let data = app.data("usage");
    let keys = app.data(NAMES);
    app.usage.online.update(&data, &keys);
    if data.is_null() {
        return;
    }
    let owner = app.data("account");
    let account = crate::ui::groups::account::profile(&auth, &owner);
    let dashboard = &data["dashboard"];
    summary(ui, account, dashboard, &app.usage.online.costs);
    if dashboard.is_null() {
        return;
    }
    trend(ui, &data, period, end, &app.usage.online.costs);
    let cost_label = if data["backend"] == "newapi" {
        "站点消耗（点）"
    } else {
        "实际费用（点）"
    };
    models(
        ui,
        dashboard,
        &app.usage.online.model_order,
        &mut app.usage.model_page,
        cost_label,
    );
    if app.error(NAMES).is_some() {
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(
                palette(ui).warn,
                "未能读取密钥名称，调用明细将显示密钥编号。",
            );
            if button(ui, "重试").clicked() {
                app.invalidate(NAMES);
            }
        });
    }
    recent(
        ui,
        arr(&dashboard["recentLogs"]),
        &app.usage.online,
        cost_label,
    );
}
