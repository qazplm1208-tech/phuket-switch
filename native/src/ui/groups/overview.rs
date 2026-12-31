use super::*;
use crate::ui::usage::web;

fn summary_day(
    saved: &mut Option<chrono::NaiveDate>,
    cached: bool,
    today: chrono::NaiveDate,
) -> chrono::NaiveDate {
    if !cached {
        *saved = Some(today);
    }
    *saved.get_or_insert(today)
}

pub(super) fn load(app: &mut Studio) -> chrono::NaiveDate {
    let cached = app.cache.contains_key(SUMMARY);
    let today = if app.data("auth")["backend"] == "newapi" {
        (chrono::Utc::now() + chrono::Duration::hours(8)).date_naive()
    } else {
        chrono::Local::now().date_naive()
    };
    let end = summary_day(&mut app.groups.summary_end, cached, today);
    let start = end - chrono::Days::new(6);
    app.load_with(
        SUMMARY,
        "/api/phuket/usage",
        json!({"from":start.to_string(),"to":end.to_string()}),
    );
    end
}

fn daily(dashboard: &Value) -> web::AccountCosts {
    web::AccountCosts::from_dashboard(dashboard)
}

fn account_totals(account: &Value, dashboard: &Value, newapi: bool) -> [(&'static str, String); 2] {
    if newapi {
        // 账户接口已按站点的 quotaUnit 换算。累计消耗不是充值额，也不能再次折算。
        [
            ("累计消耗", credits(&account["usedQuota"])),
            ("累计请求", web::count_text(&account["requests"])),
        ]
    } else {
        [
            ("累计充值", credits(&account["total_recharged"])),
            (
                "今日请求",
                web::count_text(&dashboard["stats"]["today_requests"]),
            ),
        ]
    }
}

fn strip(ui: &mut Ui, account: &Value, dashboard: &Value, newapi: bool) {
    let costs = daily(dashboard);
    let [amount, requests] = account_totals(account, dashboard, newapi);
    let cells = [
        ("可用余额", credits(&account["balance"])),
        amount,
        ("今日消耗", web::credits(costs.today)),
        requests,
    ];
    let p = palette(ui);
    card(ui, |ui| {
        ui.columns(4, |columns| {
            for (i, (column, (label, value))) in columns.iter_mut().zip(cells).enumerate() {
                let top = column.cursor().top();
                if i > 0 {
                    let left = column.cursor().left() - 5.;
                    column
                        .painter()
                        .vline(left, top..=top + 42., Stroke::new(1.0_f32, p.border));
                }
                column.horizontal(|ui| {
                    if i > 0 {
                        ui.add_space(6.);
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.;
                        hint(ui, label);
                        ui.label(
                            RichText::new(&value)
                                .strong()
                                .monospace()
                                .size(if value.chars().count() > 12 { 14. } else { 17. })
                                .color(p.text),
                        );
                        if i == 2
                            && let Some(note) = &costs.today_note
                        {
                            ui.label(RichText::new(note).size(11.5).color(p.muted));
                        }
                    });
                });
            }
        });
        let stats = &dashboard["stats"];
        if newapi && web::count(&stats["today_requests"]).is_some() {
            hint(
                ui,
                &format!("今日请求 {}", web::count_text(&stats["today_requests"])),
            );
        }
        if stats.get("total_cache_read_tokens").is_some() {
            hint(
                ui,
                &format!(
                    "缓存读取 {} · {}",
                    web::count_text(&stats["total_cache_read_tokens"]),
                    web::cache_share(stats)
                ),
            );
        }
    });
}

fn reading(row: &Value, field: &str) -> Option<f64> {
    match field {
        "actual_cost" => web::price(&row[field]).map(web::Cost::points),
        "requests" => web::count(&row[field]).map(|n| n as f64),
        _ => None,
    }
}

fn series(
    ui: &Ui,
    rect: Rect,
    timeline: &web::Timeline<'_>,
    field: &str,
    max: f64,
    style: (Color32, bool),
    hover: Option<usize>,
) {
    let points = &timeline.rows;
    let (colour, area) = style;
    let width = rect.width() / points.len().saturating_sub(1).max(1) as f32;
    let at = |i: usize, n: f64| {
        let x = if points.len() == 1 {
            rect.center().x
        } else {
            rect.left() + i as f32 * width
        };
        let share = if max > 0. {
            (n / max).clamp(0., 1.)
        } else {
            0.
        };
        let height = share as f32 * rect.height();
        pos2(x, rect.bottom() - if n > 0. { height.max(2.) } else { 0. })
    };
    let painter = ui.painter();
    let mut before: Option<Pos2> = None;
    for (i, point) in points.iter().enumerate() {
        let Some(value) = reading(point, field) else {
            before = None;
            continue;
        };
        let current = at(i, value);
        if let Some(last) = before {
            // 每段只在相邻实测值之间平滑，不跨越缺项或制造额外峰值。
            let line: Vec<_> = (0..=12)
                .map(|step| {
                    let t = step as f32 / 12.;
                    pos2(
                        last.x + (current.x - last.x) * t,
                        last.y + (current.y - last.y) * (t * t * (3. - 2. * t)),
                    )
                })
                .collect();
            if area {
                let mut fill = egui::Mesh::default();
                for (index, p) in line.iter().copied().enumerate() {
                    fill.colored_vertex(p, colour.gamma_multiply(0.18));
                    fill.colored_vertex(pos2(p.x, rect.bottom()), colour.gamma_multiply(0.04));
                    let top = (index * 2) as u32;
                    if index > 0 {
                        fill.add_triangle(top - 2, top - 1, top);
                        fill.add_triangle(top, top - 1, top + 1);
                    }
                }
                painter.add(egui::Shape::mesh(fill));
                painter.add(egui::Shape::line(line, Stroke::new(2.0_f32, colour)));
            } else {
                painter.extend(egui::Shape::dashed_line(
                    &line,
                    Stroke::new(1.7_f32, colour),
                    4.,
                    3.,
                ));
            }
        }
        if hover == Some(i) || points.len() == 1 || before.is_none() {
            painter.circle_filled(current, if hover == Some(i) { 4. } else { 2.4 }, colour);
        }
        before = timeline.first.map(|_| current);
    }
}

fn chart(ui: &mut Ui, timeline: &web::Timeline<'_>) {
    let points = &timeline.rows;
    let p = palette(ui);
    ui.horizontal(|ui| {
        for (text, color) in [("消耗", p.accent), ("请求", p.muted)] {
            let (r, _) = ui.allocate_exact_size(vec2(9., 12.), Sense::hover());
            ui.painter().circle_filled(r.center(), 3.5, color);
            hint(ui, text);
        }
        if let Some(note) = timeline.note() {
            hint(ui, &note);
        }
    });
    let extra = timeline.show_range(ui);
    if points.is_empty() {
        return;
    }
    let (bounds, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), (134. - extra).max(86.)),
        Sense::hover(),
    );
    if !ui.is_rect_visible(bounds) {
        timeline.footer(ui, None);
        return;
    }
    let cost_known = points.iter().any(|v| reading(v, "actual_cost").is_some());
    let plot = Rect::from_min_max(
        bounds.left_top() + vec2(54., 9.),
        bounds.right_bottom() - vec2(17., 24.),
    );
    if plot.width() <= 0. {
        return;
    }
    let font = FontId::proportional(11.);
    let max = |field: &str| {
        points
            .iter()
            .filter_map(|v| reading(v, field))
            .fold(0.0_f64, f64::max)
    };
    let cost = max("actual_cost");
    let requests = max("requests");
    let dx = plot.width() / points.len().saturating_sub(1).max(1) as f32;
    let x = |i: usize| {
        if points.len() == 1 {
            plot.center().x
        } else {
            plot.left() + dx * i as f32
        }
    };
    let painter = ui.painter();
    for level in 0..=4 {
        let y = plot.bottom() - plot.height() * level as f32 / 4.;
        painter.extend(egui::Shape::dashed_line(
            &[pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0_f32, p.border),
            2.,
            4.,
        ));
        if cost_known && (level == 0 || cost > 0.) {
            let value = cost * level as f64 / 4.;
            let tick = if value > 0. && value < 0.0001 {
                format!("{value:.1e}")
            } else if value >= 1000. {
                format!("{}千", decimal(value / 1000., 1))
            } else {
                decimal(value, if cost < 1.0 { 4 } else { 2 })
            };
            painter.text(
                pos2(plot.left() - 6., y),
                Align2::RIGHT_CENTER,
                tick,
                font.clone(),
                p.muted,
            );
        }
    }
    // 只稀疏刻度，所有点仍按原位置绘制，悬停可逐个核对。
    let step = (38. / dx).ceil().max(1.) as usize;
    for i in 0..points.len() {
        if i != 0 && i + 1 != points.len() && (i % step != 0 || points.len() - 1 - i < step) {
            continue;
        }
        let date = timeline
            .date(i)
            .map_or_else(|| format!("#{}", i + 1), |d| d.format("%m-%d").to_string());
        painter.text(
            pos2(x(i), plot.bottom() + 8.),
            Align2::CENTER_TOP,
            date,
            font.clone(),
            p.muted,
        );
    }
    let hovered = response
        .hover_pos()
        .map(|pos| (((pos.x - plot.left()) / dx).round().max(0.) as usize).min(points.len() - 1));
    if let Some(index) = hovered {
        painter.vline(x(index), plot.y_range(), Stroke::new(1.0_f32, p.border));
    }
    series(
        ui,
        plot,
        timeline,
        "actual_cost",
        cost,
        (p.accent, true),
        hovered,
    );
    series(
        ui,
        plot,
        timeline,
        "requests",
        requests,
        (p.muted, false),
        hovered,
    );
    timeline.footer(ui, hovered);
}

fn trend(ui: &mut Ui, data: &Arc<Value>, end: chrono::NaiveDate) {
    if end == chrono::Local::now().date_naive() {
        section(ui, "近 7 天趋势");
    } else {
        section(ui, &format!("7 天趋势 · 截至 {end}"));
    }
    if arr(&data["dashboard"]["trend"]).is_empty() {
        empty(ui, "暂无趋势数据", "网站未返回每日明细。");
        return;
    }
    let timeline = web::Timeline::dashboard(data, 7, end);
    card(ui, |ui| chart(ui, &timeline));
}

fn model_list(ui: &mut Ui, models: &[Value]) {
    section(ui, "模型消耗");
    if models.is_empty() {
        empty(ui, "暂无模型明细", "到账单产生后可查看各模型消耗。");
        return;
    }
    let sorted = web::model_order(models);
    let highest = reading(&models[sorted[0]], "actual_cost").unwrap_or_default();
    card(ui, |ui| {
        let p = palette(ui);
        ScrollArea::vertical()
            .auto_shrink([false, true])
            .min_scrolled_height(186.)
            .max_height(186.)
            .id_salt("分组.模型消耗")
            .show_rows(ui, 42., sorted.len(), |ui, range| {
                for i in range {
                    let item = &models[sorted[i]];
                    let label = s(item, "model");
                    let cost = web::price(&item["actual_cost"]);
                    let consumed = web::credits(cost);
                    let width = ui.available_width();
                    let max = ((width - consumed.chars().count() as f32 * 9. - 18.) / 8.).max(8.)
                        as usize;
                    ui.horizontal(|ui| {
                        ui.monospace(short(label, max)).on_hover_text(label);
                        right(ui, |ui| {
                            ui.label(RichText::new(consumed).strong().size(12.5));
                        });
                    });
                    let Some(cost) = cost else {
                        // 虚拟滚动要求等高。缺项保留行高，不能画成费用为零的进度条。
                        ui.allocate_space(vec2(width, 6.));
                        continue;
                    };
                    let share = if highest > 0. {
                        (cost.points() / highest).clamp(0., 1.)
                    } else {
                        0.
                    };
                    ui.add(
                        egui::ProgressBar::new(share as f32)
                            .desired_height(6.)
                            // 原生进度条即使为零也会画一个圆点。零值只保留空轨道。
                            .fill(if share == 0. {
                                Color32::TRANSPARENT
                            } else {
                                p.accent
                            }),
                    );
                }
            });
    });
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui, account: &Value, newapi: bool) {
    let end = load(app);
    let data = app.data(SUMMARY);
    let dashboard = &data["dashboard"];
    feedback(app, ui, SUMMARY);
    strip(ui, account, dashboard, newapi);
    if dashboard.is_null() {
        return;
    }
    let models = arr(&dashboard["models"]);
    let width = ui.available_width();
    if width >= 690. {
        let left = (width - 16.) * 7. / 12.;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 16.;
            ui.allocate_ui_with_layout(vec2(left, 0.), Layout::top_down(Align::Min), |ui| {
                ui.set_width(left);
                trend(ui, &data, end);
            });
            let right = (width - left - 16.).max(150.);
            ui.allocate_ui_with_layout(vec2(right, 0.), Layout::top_down(Align::Min), |ui| {
                ui.set_width(right);
                model_list(ui, models);
            });
        });
    } else {
        trend(ui, &data, end);
        model_list(ui, models);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn newapi_totals_are_already_converted_and_never_stand_in_for_recharges() {
        let account =
            json!({"quotaUnit":500000,"usedQuota":0.00004,"requests":1234,"total_recharged":9.25});
        let daily = json!({"stats":{"today_requests":3}});
        assert_eq!(
            account_totals(&account, &daily, true),
            [
                ("累计消耗", "0.00004 点".into()),
                ("累计请求", "1,234".into())
            ]
        );
        assert_eq!(
            account_totals(&account, &daily, false),
            [("累计充值", "9.25 点".into()), ("今日请求", "3".into())]
        );
        let missing = account_totals(&json!({"total_recharged":0}), &daily, true);
        assert!(missing.iter().all(|(_, value)| value == "—"));
    }

    #[test]
    fn cached_summary_keeps_its_request_day_across_midnight() {
        let mut end = None;
        let old = chrono::NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
        let next = old.succ_opt().unwrap();
        assert_eq!(summary_day(&mut end, false, old), old);
        assert_eq!(summary_day(&mut end, true, next), old);
        assert_eq!(summary_day(&mut end, false, next), next);
        assert_eq!(summary_day(&mut end, true, next), next);
    }
    #[test]
    fn daily_spending_prefers_stats_and_never_invents_usage() {
        let daily = |v: &Value| super::daily(v).today.map(web::Cost::points);
        assert_eq!(daily(&json!({})), None);
        let mut dashboard =
            json!({"keyUsageFallback":[{"today_actual_cost":1.25},{"today_actual_cost":2.0}]});
        assert_eq!(daily(&dashboard), Some(3.25));
        dashboard["stats"] = json!({"today_actual_cost":0});
        assert_eq!(daily(&dashboard), Some(0.));
    }
}
