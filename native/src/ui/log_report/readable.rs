//! 只识别内核 v1 的固定九列表。这里不执行 Markdown，也不从原始请求补字段。
use super::*;

const COLUMNS: &str = "| 时间 | 客户端与通道 | 会话 / 模型 | 连接 | 档位 | 结果 | 发送次数 | 重试与回退 | 总耗时 / 首字（ms） |";
const RULE: &str = "| --- | --- | --- | --- | --- | --- | ---: | --- | ---: |";

pub(super) struct Table {
    title: String,
    generated: String,
    note: String,
    rows: Vec<[String; 9]>,
}

impl Table {
    // 回执只解析一次。任意未识别的章节、列、行或额外字符均保留整段原文展示。
    pub(super) fn parse(body: &str, scope: Scope, matched: usize) -> Option<Self> {
        let (title, rest) = body.split_once("\n\n")?;
        let title = title.strip_prefix("# ")?;
        let (generated, rest) = rest.split_once("\n\n")?;
        let (summary, rest) = rest.split_once("\n\n")?;
        let (count, note) = summary.split_once('\n')?;
        let included = matched.min(LIMIT);
        let limit = if matched > LIMIT {
            "，仅含最近 100 条"
        } else {
            ""
        };
        if title != format!("Phuket Switch 故障报告 · {}", scope.title())
            || !generated.starts_with("生成于 ")
            || !generated.contains(" UTC，版本 ")
            || generated.contains('\n')
            || count != format!("命中 {matched} 条，实际收录 {included} 条{limit}。")
            || !note.starts_with("所有时间为 UTC。")
            || note.contains('\n')
        {
            return None;
        }
        let mut lines = rest.strip_prefix("## 请求记录\n\n")?.lines();
        if lines.next()? != COLUMNS || lines.next()? != RULE {
            return None;
        }
        let mut rows = Vec::with_capacity(included);
        for _ in 0..included {
            let line = lines.next()?.strip_prefix("| ")?.strip_suffix(" |")?;
            let fields: Vec<_> = line.split(" | ").collect();
            let fields: [&str; 9] = fields.try_into().ok()?;
            if fields.iter().any(|s| s.is_empty() || s.contains('|')) {
                return None;
            }
            rows.push(fields.map(str::to_owned));
        }
        if lines.next().is_some() {
            return None;
        }
        Some(Self {
            title: title.into(),
            generated: generated.into(),
            note: note.into(),
            rows,
        })
    }

    pub(super) fn show(&self, ui: &mut Ui) {
        let p = palette(ui);
        ui.spacing_mut().interact_size.y = 20.;
        ui.spacing_mut().item_spacing.y = 4.;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(&self.title).font(heading(13.6)));
            trailing(
                ui,
                egui::text::LayoutJob::simple_singleline(
                    self.generated.clone(),
                    FontId::proportional(12.5),
                    p.muted,
                ),
            );
        });
        ui.label(RichText::new(&self.note).size(12.2).color(p.muted));
        for (i, fields) in self.rows.iter().enumerate() {
            ui.add_space(5.);
            ui.separator();
            ui.add_space(4.);
            record(ui, i + 1, fields);
        }
        ui.add_space(4.);
    }
}

fn pair(ui: &Ui, name: &str, value: &str) -> egui::text::LayoutJob {
    let p = palette(ui);
    let mut line = egui::text::LayoutJob::default();
    line.append(
        name,
        0.,
        egui::TextFormat::simple(FontId::proportional(12.2), p.muted),
    );
    line.append(
        value,
        7.,
        egui::TextFormat::simple(FontId::proportional(13.), p.text),
    );
    line
}

// 先量字再分配右侧空间，窄窗放不下就换行，不按每条的剩余宽度累加边距。
fn trailing(ui: &mut Ui, line: egui::text::LayoutJob) {
    let galley = ui.painter().layout_job(line.clone());
    if ui.available_width() >= galley.size().x + 12. {
        right(ui, |ui| {
            let (r, response) = ui.allocate_exact_size(galley.size(), Sense::hover());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Label, true, galley.text())
            });
            ui.painter().galley(r.min, galley, palette(ui).text);
        });
    } else {
        ui.add(Label::new(line).selectable(false).wrap());
    }
}

fn field(ui: &mut Ui, name: &str, value: &str) {
    let job = pair(ui, name, value);
    // 同一字段连同标题整体换行，超长重试链则占满可用宽度后自然折行。
    let together = ui.layout().main_wrap()
        && ui.painter().layout_job(job.clone()).size().x <= ui.max_rect().width();
    let label = Label::new(job).selectable(false);
    ui.add(if together {
        label.extend()
    } else {
        label.wrap()
    });
}

fn record(ui: &mut Ui, number: usize, row: &[String; 9]) {
    let [
        time,
        channel,
        model,
        wire,
        tier,
        result,
        attempts,
        retry,
        timing,
    ] = row;
    let p = palette(ui);
    let tone = match result.split_whitespace().nth(1) {
        Some("完成") => p.good,
        Some("失败" | "流中断" | "未完成") => p.bad,
        Some("已取消" | "未发送") => p.warn,
        _ => p.text,
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!("#{number:02}"))
                .size(12.)
                .monospace()
                .color(p.muted),
        );
        ui.label(RichText::new(time).monospace().size(13.).color(p.text));
        ui.add_space(5.);
        Frame::new()
            .fill(
                p.panel
                    .lerp_to_gamma(tone, if ui.visuals().dark_mode { 0.14 } else { 0.08 }),
            )
            .inner_margin(Margin::symmetric(7, 2))
            .corner_radius(5)
            .show(ui, |ui| {
                ui.label(RichText::new(result).font(heading(13.)).color(tone));
            });
        trailing(ui, pair(ui, "总耗时 / 首字（ms）", timing));
    });
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 22.;
        field(ui, "客户端与通道", channel);
        field(ui, "会话 / 模型", model);
        field(ui, "连接", wire);
        field(ui, "发送次数", attempts);
    });
    if ui.available_width() >= 620. && retry.chars().count() <= 20 {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 22.;
            field(ui, "档位", tier);
            field(ui, "重试与回退", retry);
        });
    } else {
        field(ui, "档位", tier);
        field(ui, "重试与回退", retry);
    }
}
