use super::*;
use receipt::Sample;

fn short_field(ui: &mut Ui, text: &str, font: FontId, ink: Color32) {
    let line = connection::Source::plain(text).layout(ui, ui.available_width(), font, ink);
    // 滚动后指针可能正好停在某个读数上；内容完整时不再弹出同文浮层遮住下一行。
    let shortened = line.text() != text;
    let field = ui.add(Label::new(line).selectable(false));
    if shortened {
        field.on_hover_text(text);
    }
}

const WEIGHTS: [f32; 3] = [0.88, 1., 1.];

fn row(ui: &mut Ui, label: &str, pair: &[Sample; 2], value: impl Fn(&Sample) -> String) {
    table_row(ui, &WEIGHTS, |ui, i| {
        if i == 0 {
            hint(ui, label);
        } else {
            let text = value(&pair[i - 1]);
            short_field(ui, &text, FontId::proportional(13.), palette(ui).text);
        }
    });
}

// 映射可以证明来自同一计划，不能证明两种发出名代表相同型号；自报也不能替代发出证据。
fn model_issue([a, b]: &[Sample; 2]) -> Option<&'static str> {
    if a.model.is_none() || b.model.is_none() {
        Some("发出型号未记录，无法核对")
    } else if a.model != b.model {
        Some("映射后两档发出型号不同，仅并列展示")
    } else if a.reported.is_none() || b.reported.is_none() {
        Some("上游型号未报告，无法核对")
    } else if a.reported != b.reported {
        Some("两档上游自报型号不同，不比较快慢")
    } else if a.reported != a.model {
        Some("上游自报与发出型号不同，不比较快慢")
    } else {
        None
    }
}

fn observation(pair: &[Sample; 2]) -> String {
    let [a, b] = pair;
    if !a.ok || !b.ok {
        return "本轮未同时成功，不比较耗时。".into();
    }
    let mut issues = vec![];
    if b.actual == "标准" {
        issues.push("Fast 按标准档返回");
    } else if b.actual == "未上报" || a.actual == "未上报" {
        issues.push("档位未上报");
    } else if b.actual != "Fast" || a.actual != "标准" {
        issues.push("上游档位与请求不符");
    }
    if b.fallback.is_some() {
        issues.push("耗时含回退");
    } else if a.attempts.is_none() || b.attempts.is_none() {
        issues.push("实际次数未记录");
    } else if a.attempts != Some(1) || b.attempts != Some(1) {
        issues.push("包含额外尝试");
    }
    if a.output.is_none() || b.output.is_none() {
        issues.push("输出量未知");
    } else if a.output != b.output {
        issues.push("输出量不同");
    } else if a.output == Some(0) {
        issues.push("没有有效输出");
    }
    if a.pair().is_none() || b.pair().is_none() {
        issues.push("缓存证据不足");
    } else if a.pair() != b.pair() {
        issues.push(if a.input == b.input {
            "缓存不同"
        } else {
            "输入量不同"
        });
    }
    if let Some(reason) = model_issue(pair) {
        issues.push(reason);
    }
    if !issues.is_empty() {
        return issues.join(" · ");
    }
    if let Some((x, y)) = a.total.zip(b.total).filter(|&(x, y)| x > 0 && y > 0) {
        let ratio = x as f64 / y as f64;
        let display = if ratio < 0.01 {
            "<0.01".into()
        } else {
            format!("{ratio:.2}")
        };
        let delta = match x.cmp(&y) {
            std::cmp::Ordering::Greater => format!("Fast 少用 {} ms", x - y),
            std::cmp::Ordering::Less => format!("Fast 多用 {} ms", y - x),
            std::cmp::Ordering::Equal => "耗时相同".into(),
        };
        return format!("本轮耗时比（标准 / Fast）{display}× · {delta}");
    }
    "总耗时不足以计算比值。".into()
}

fn detail(ui: &mut Ui, r: &Receipt) -> f32 {
    let pair = &r.rounds[r.round];
    let plan = &r.plan;
    let selected = if plan.default_model {
        "默认型号"
    } else {
        "选择型号"
    };
    hint(
        ui,
        &format!(
            "第 {} 轮 · {} · 每次上限 {} 词元",
            r.round + 1,
            plan.strategy,
            plan.limit
        ),
    );
    ui.label(format!(
        "{selected}：{}\n基础型号：{}",
        plan.model,
        r.base.as_deref().unwrap_or("未记录")
    ));
    table_row(ui, &WEIGHTS, |ui, i| {
        ui.strong(["请求", "标准", "Fast"][i]);
    });
    row(ui, "最终发出", pair, |s| {
        s.model.as_deref().unwrap_or("—").into()
    });
    row(ui, "上游报告", pair, |s| {
        s.reported.as_deref().unwrap_or("未报告").into()
    });
    row(ui, "请求档位", pair, |s| s.requested.into());
    // 以整行（含左右读数）排版后的下沿为准，窗口底边落在两行之间，不露出下一行的半截字。
    let first_readings = ui.min_rect().bottom() + ui.spacing().item_spacing.y * 0.5;
    row(ui, "上游档位", pair, |s| s.actual.into());
    row(ui, "实际发起", pair, |s| {
        s.attempts
            .map_or_else(|| "未记录".into(), |n| format!("{n} 次"))
    });
    if pair.iter().any(|s| s.fallback.is_some()) {
        row(ui, "回退原因", pair, |s| {
            s.fallback
                .map_or_else(|| "—".into(), |n| format!("首发 {n}"))
        });
    }
    row(ui, "最近 HTTP", pair, |s| {
        s.status.map_or_else(|| "—".into(), |n| n.to_string())
    });
    row(ui, "结果", pair, Sample::state);
    let number = |value: Option<u64>| value.map_or_else(|| "—".into(), |n| n.to_string());
    row(ui, "读取 / 输入", pair, |s| {
        format!("{} / {}", number(s.read), number(s.input))
    });
    let speed = |n: Option<f64>| n.map_or_else(|| "—".into(), |v| format!("{v:.1} 词元/秒"));
    row(ui, "全程速度", pair, |s| speed(s.speed));
    row(ui, "解码估计", pair, |s| speed(s.decode));
    hint(
        ui,
        "实际发起包含超时和回退，不是连接数或扣费笔数。上游报告不代表型号验证；解码速度按文本流首末时间估算。",
    );
    first_readings
}

fn rounds(ui: &mut Ui, r: &mut Receipt) {
    let p = palette(ui);
    table_row(ui, &WEIGHTS, |ui, i| {
        if i == 0 {
            hint(ui, "请求成功");
        } else {
            let success = r.successes(i - 1);
            let n = r.rounds.len();
            let text = format!("{}   {success}/{n}", ["标准", "Fast"][i - 1]);
            ui.label(
                RichText::new(text)
                    .font(heading(14.))
                    .color(if success < n { p.warn } else { p.text }),
            );
        }
    });
    table_row(ui, &WEIGHTS, |ui, i| {
        if i == 0 {
            if r.rounds.len() == 1 {
                hint(ui, "第 1 轮");
            } else {
                ComboBox::from_id_salt("测速.查看轮次")
                    .icon(combo_indicator)
                    .width(ui.available_width().min(102.))
                    .selected_text(format!("第 {} 轮", r.round + 1))
                    .show_ui(ui, |ui| {
                        for (n, [a, b]) in r.rounds.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.selectable_value(&mut r.round, n, format!("第 {} 轮", n + 1));
                                hint(ui, &format!("标准 {} · Fast {}", a.state(), b.state()));
                            });
                        }
                    });
            }
        } else {
            let s = &r.rounds[r.round][i - 1];
            if r.rounds.len() > 1 {
                ui.add_space(5.);
            }
            ui.label(
                RichText::new(s.state())
                    .size(12.5)
                    .color(if s.ok { p.muted } else { p.bad }),
            );
        }
    });
    let pair = &r.rounds[r.round];
    let issue = model_issue(pair);
    if pair
        .iter()
        .any(|s| s.model.as_ref().is_some_and(|m| *m != r.plan.model) || (s.ok && issue.is_some()))
    {
        row(ui, "发出型号", pair, |s| {
            if s.attempts == Some(0) {
                "未发送".into()
            } else {
                s.model.as_deref().unwrap_or("未记录").into()
            }
        });
    }
    for (name, first) in [("首字延迟", true), ("总耗时", false)] {
        let measured = |s: &Sample| if first { s.first } else { s.total };
        let scale = measured(&pair[0])
            .zip(measured(&pair[1]))
            .filter(|_| issue.is_none() && pair.iter().all(|s| s.ok))
            .map(|(a, b)| a.max(b))
            .filter(|&n| n > 0);
        table_row(ui, &WEIGHTS, |ui, i| {
            if i == 0 {
                hint(ui, name);
            } else {
                let s = &pair[i - 1];
                let time = measured(s);
                let text = time.map_or_else(|| "—".into(), |n| format!("{n} ms"));
                short_field(ui, &text, heading(15.), if s.ok { p.text } else { p.muted });
                // 仅在同轮均有读数时绘等比例短线。同一行共用刻度和颜色，不用颜色暗示胜负。
                if let Some((v, max)) = time.zip(scale) {
                    let (bar, response) =
                        ui.allocate_exact_size(vec2(ui.available_width() - 6., 2.), Sense::hover());
                    ui.painter().rect_filled(bar, 1., p.strong_border());
                    let used = bar.width() * (v as f32 / max as f32);
                    ui.painter().rect_filled(
                        Rect::from_min_size(bar.min, vec2(used, bar.height())),
                        1.,
                        p.accent.gamma_multiply(0.7),
                    );
                    response.on_hover_text("同一行按耗时比例显示，越短等待越少。");
                }
            }
        });
    }
    row(ui, "上游档位", pair, |s| s.actual.into());
    row(ui, "输出词元", pair, |s| {
        s.output.map_or_else(|| "—".into(), |n| n.to_string())
    });
    row(ui, "缓存命中", pair, Sample::cache);
    let mut note = observation(pair);
    if r.rounds
        .iter()
        .flatten()
        .all(|s| !s.ok && s.attempts.is_some_and(|n| n > 0))
    {
        note.push_str("全部请求失败，回执已保留。");
    }
    ui.label(
        RichText::new(note)
            .size(12.5)
            .color(if pair[1].ok && pair[1].actual == "标准" {
                p.warn
            } else {
                p.secondary()
            }),
    );
    if pair.iter().any(|s| s.legacy.is_some()) {
        hint(ui, "旧版仅有百分比，精度不足以判断是否全中或为零。");
    }
    let details = ui.collapsing("请求明细", |ui| detail(ui, r));
    // 等展开动画完成再露出这一轮的型号证据，只响应本次点开，不能持续把用户滚动拉回来。
    if details.header_response.clicked() {
        r.reveal_models =
            egui::collapsing_header::CollapsingState::load(ui.ctx(), details.header_response.id)
                .is_some_and(|state| state.is_open());
    }
    if r.reveal_models && ui.input(|i| i.raw_scroll_delta.y != 0.) {
        r.reveal_models = false;
    }
    if details.fully_open()
        && std::mem::take(&mut r.reveal_models)
        && let Some(bottom) = details.body_returned
    {
        let edge = ui.clip_rect().intersect(ui.ctx().content_rect()).bottom();
        if bottom > edge {
            ui.scroll_with_delta(vec2(0., edge - bottom));
        }
    }
}

// 先尝试单行，放不下时按标准和 Fast 分行。更窄时也只在完整的错误原因之间换行。
fn problem_text(ui: &Ui, problem: receipt::Problems) -> String {
    let fits = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.into(), FontId::proportional(12.5), palette(ui).warn)
            .size()
            .x
            .ceil()
            <= ui.available_width()
    };
    let mut lines = Vec::new();
    for (label, reasons) in problem.sides {
        let line = format!("{label}{}", reasons.join("、"));
        if fits(&line) {
            lines.push(line);
        } else {
            let mut row = label;
            for (i, reason) in reasons.into_iter().enumerate() {
                let joined = format!("{row}{}{reason}", if i == 0 { "" } else { "、" });
                if fits(&joined) {
                    row = joined;
                } else {
                    lines.push(row);
                    row = reason;
                }
            }
            lines.push(row);
        }
    }
    let one_line = format!("{} · {}", lines.join("；"), problem.help);
    if fits(&one_line) {
        return one_line;
    }
    let Some(last) = lines.last_mut() else {
        return problem.help.into();
    };
    let guided = format!("{last} · {}", problem.help);
    if fits(&guided) {
        *last = guided;
    } else {
        lines.push(problem.help.into());
    }
    lines.join("\n")
}

fn summary(ui: &mut Ui, r: &mut Receipt) {
    let p = palette(ui);
    let plan = &r.plan;
    let choice = if plan.default_model {
        "默认"
    } else {
        "选择"
    };
    let title = format!("{choice} {}", plan.model);
    let tip = format!(
        "{} · {} · {} 轮 · 每次上限 {} 词元",
        plan.provider, plan.model, plan.runs, plan.limit
    );
    ui.horizontal(|ui| {
        let time = format!("{} 轮 · {}", plan.runs, r.finished);
        let width = ui
            .painter()
            .layout_no_wrap(time.clone(), FontId::proportional(12.), p.muted)
            .size()
            .x;
        let room = (ui.available_width() - width - ui.spacing().item_spacing.x * 2.).max(50.);
        let font = heading(13.5);
        let supplier = connection::Source::plain(&plan.provider).layout(
            ui,
            room * 0.43,
            FontId::proportional(12.5),
            p.secondary(),
        );
        let model =
            connection::Source::plain(&title).layout(ui, room - supplier.size().x, font, p.text);
        ui.add(Label::new(model).selectable(false))
            .on_hover_text(&tip);
        ui.add(Label::new(supplier).selectable(false))
            .on_hover_text(&tip);
        right(ui, |ui| {
            ui.label(RichText::new(time).size(12.).color(p.muted));
        });
    });
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(r.attempts_label())
                .size(12.5)
                .color(p.secondary()),
        )
        .on_hover_text("实际发起包括超时和回退，不代表连接数或扣费笔数。");
        if plan.runs > 1 {
            chip(
                ui,
                &format!("同轮成功 {}/{}", r.paired(), plan.runs),
                p.muted,
            );
        }
    });
    if let Some(message) = r.problem() {
        ui.label(
            RichText::new(problem_text(ui, message))
                .size(12.5)
                .color(p.warn),
        );
    }
    if let Some(tiers) = r.mixed_tiers() {
        ui.label(RichText::new(tiers).size(12.5).color(p.warn));
    }
    ui.separator();
    rounds(ui, r);
}

fn clear_action(history: &mut History, ui: &mut Ui) {
    let p = palette(ui);
    let action = |ui: &mut Ui, title: &str| {
        ui.add(
            Button::new(RichText::new(title).size(12.5).color(p.muted))
                .min_size(vec2(76., 24.))
                .frame(false),
        )
    };
    let count = history.receipts.len();
    if count == 0 {
        if action(ui, "关闭提示").clicked() {
            history.failure = None;
        }
        return;
    }
    if !history.confirm_clear {
        let label = if count == 2 {
            "清空两份"
        } else {
            "清空结果"
        };
        if action(ui, label)
            .on_hover_text("仅清除此窗口内的测速结果，不改变测试参数。")
            .clicked()
        {
            history.confirm_clear = true;
        }
        return;
    }
    // 右对齐布局先放取消，第二次点同一位置只会取消，不会把连点当成清空确认。
    let cancel = action(ui, "取消");
    let label = if count == 2 {
        "确认清空两份"
    } else {
        "确认清空这份"
    };
    let confirm = ui.add(Button::new(RichText::new(label).size(12.5).color(p.bad)));
    if cancel.clicked() || confirm.clicked_elsewhere() {
        history.confirm_clear = false;
    } else if confirm.clicked() {
        history.clear_results();
    }
}

// 名称来自原计划对应的本机白名单。短名与标题同排，长名独占完整行宽，不将冒号挤到行首。
fn expected_model(ui: &mut Ui, name: &str) {
    let title = "提交时本机预期基础型号";
    let font = egui::TextStyle::Body.resolve(ui.style());
    let ink = palette(ui).text;
    let width = ui.available_width();
    let line = ui
        .painter()
        .layout_no_wrap(format!("{title}：{name}"), font.clone(), ink);
    if line.size().x.ceil() <= width {
        ui.add(Label::new(line).selectable(false));
        return;
    }
    hint(ui, title);
    let layout = |w| ui.painter().layout(name.to_owned(), font.clone(), ink, w);
    let mut model = layout(width);
    if model.rows.len() > 1 {
        // 保持原行数，按实测字宽收紧排版。仍由 egui 优先在连字符等词界折行，不改型号文本。
        let mut low = model.rows.iter().map(|r| r.size.x).sum::<f32>() / model.rows.len() as f32;
        let mut high = width;
        for _ in 0..6 {
            if high - low <= 1.0 {
                break;
            }
            let mid = (low + high) * 0.5;
            let trial = layout(mid);
            if trial.rows.len() > model.rows.len() {
                low = mid;
            } else {
                high = mid;
                model = trial;
            }
        }
    }
    ui.add(Label::new(model).selectable(false));
}

fn account_notice(ui: &mut Ui, notice: AccountNotice, busy: bool) {
    let (title, test) = match notice {
        AccountNotice::Checking(_, test) => ("账户状态待确认", test),
        AccountNotice::Switched(test) => ("已切换账户", test),
        AccountNotice::SignedOut(test) => ("当前未登录", test),
    };
    match test {
        PriorTest::History => ui.strong(title),
        PriorTest::Unconfirmed => ui.strong(format!("{title} · 刚才的测试未提交")),
        PriorTest::Submitted => ui.strong(format!("{title} · 刚才的测试已提交")),
    };
    hint(
        ui,
        if matches!(notice, AccountNotice::Checking(..)) {
            "暂不显示此前的测速记录。"
        } else {
            "本页不显示原账户的测速记录。"
        },
    );
    if matches!(test, PriorTest::Unconfirmed) {
        hint(ui, "如需开始新测试，请重新确认参数。");
        return;
    }
    hint(ui, "不能据此判断已发请求是否终止或扣费。");
    hint(
        ui,
        if busy {
            "仍在等待回执，暂时不能开始新测试。"
        } else {
            "重测前，请先核对原账户的结果和账单。"
        },
    );
}

pub(super) fn show(
    history: &mut History,
    ui: &mut Ui,
    height: f32,
    busy: bool,
    expected: Option<&str>,
) {
    card(ui, |ui| {
        let p = palette(ui);
        ui.set_min_height(height.min(406.));
        ui.spacing_mut().item_spacing.y = 5.;
        ui.horizontal_wrapped(|ui| {
            section(ui, "对比结果");
            if history.receipts.len() == 2 {
                for (i, label) in ["最新", "上一份"].iter().enumerate() {
                    let r = &history.receipts[i];
                    ui.selectable_value(&mut history.selected, i, *label)
                        .on_hover_text(format!(
                            "{} · {}\n{} 轮 · {}",
                            r.plan.model, r.plan.provider, r.plan.runs, r.finished
                        ));
                }
            }
            if !busy && (!history.receipts.is_empty() || history.failure.is_some()) {
                right(ui, |ui| clear_action(history, ui));
            }
        });
        let waiting_here = busy && history.notice.is_none() && !history.detached;
        if waiting_here {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                hint(ui, "正在等待测速结果，不会重复提交。");
            });
        } else if let Some(notice) = history.failure {
            ui.colored_label(p.warn, notice.text);
            if notice.mapping.is_some() {
                if let Some(name) = expected {
                    expected_model(ui, name);
                }
                if expected.is_none() {
                    hint(ui, "提交时的预期型号已隐藏或不可用。");
                }
            }
            hint(ui, notice.advice);
        }
        if let Some(r) = history.receipts.get_mut(history.selected) {
            let label = if history.failure.is_some() {
                "历史结果"
            } else {
                "上次结果"
            };
            if let Some(change) = history.differences[history.selected] {
                chip(ui, &format!("参数已改 · {change} · 以下为{label}"), p.warn);
            } else if history.failure.is_some() || busy {
                chip(ui, label, p.muted);
            }
            summary(ui, r);
        } else if !waiting_here && history.failure.is_none() {
            ui.add_space((height * 0.26).max(54.));
            ui.vertical_centered(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(40., 40.), Sense::hover());
                ui.painter().circle_filled(rect.center(), 20., p.soft);
                draw_icon(ui, rect.center(), 18., Icon::Chart, p.accent);
                ui.add_space(6.);
                if let Some(notice) = history.notice {
                    account_notice(ui, notice, busy);
                    return;
                }
                if history.detached {
                    ui.strong("本页暂无可显示的结果");
                    hint(ui, "测速记录仅限当前窗口和账户。");
                    hint(ui, "切换账户后，旧记录不会恢复。");
                    if busy {
                        hint(ui, "仍在等待回执，暂时不能开始新测试。");
                    }
                    return;
                }
                ui.strong("尚未开始测试");
                hint(ui, "每轮先标准、再 Fast，确认后才会发出请求。");
                hint(ui, "窗口内最多保留两份，复测优先保留另一组条件。");
                hint(ui, "结果不保存提示词和回答。");
            });
        }
    });
}
