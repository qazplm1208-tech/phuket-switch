//! 只识别内核 v1 的固定九列表。这里不执行 Markdown，也不从原始请求补字段。
use super::*;

pub(super) const COLUMNS: &str = "| 时间 | 客户端与通道 | 会话 / 模型 | 连接 | 档位 | 结果 | 发送次数 | 重试与回退 | 总耗时 / 首字（ms） |";
pub(super) const RULE: &str = "| --- | --- | --- | --- | --- | --- | ---: | --- | ---: |";

pub(super) struct Table {
    title: String,
    generated: String,
    note: String,
    rows: Vec<[String; 9]>,
    position: Position,
}

#[derive(Default)]
struct Position {
    scrollable: bool,
    top: bool,
    end: bool,
    first: usize,
    selected: Option<usize>,
}

#[derive(Clone, Copy)]
pub(super) enum Jump {
    Top,
    Row(usize),
}

// 只解释固定的限流等待字段，不能把耗时、首字、重试次数或状态码换算为等待时间。
fn wait_seconds(retry: &str) -> Option<String> {
    let (head, wait) = retry.split_once("限流等待 ")?;
    let (digits, tail) = wait.split_once(" ms")?;
    if !(head.is_empty() || head.ends_with(" → "))
        || !(tail.is_empty() || tail.starts_with(" → "))
        || !digits.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let ms = digits.parse::<u64>().ok()?;
    if ms < 1000 {
        return None;
    }
    let value = format!("{}.{:03}", ms / 1000, ms % 1000);
    let seconds = value.trim_end_matches('0').trim_end_matches('.');
    Some(format!("{head}限流等待 {digits} ms（{seconds} 秒）{tail}"))
}

pub(super) fn abnormal(result: &str) -> bool {
    matches!(
        result.split_whitespace().nth(1),
        Some("失败" | "流中断" | "未完成")
    )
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
            let mut display = fields.map(str::to_owned);
            if let Some(retry) = wait_seconds(fields[7]) {
                display[7] = retry;
            }
            rows.push(display);
        }
        if lines.next().is_some() {
            return None;
        }
        Some(Self {
            title: title.into(),
            generated: generated.into(),
            note: note.into(),
            rows,
            position: Position::default(),
        })
    }

    fn current(&self) -> usize {
        let pos = &self.position;
        pos.selected.unwrap_or(if pos.end && !pos.top {
            self.rows.len() - 1
        } else {
            pos.first
        })
    }

    pub(super) fn index_label(&self) -> Option<String> {
        (self.rows.len() > 1).then(|| format!("第 {} / {} 条", self.current() + 1, self.rows.len()))
    }

    pub(super) fn separate_controls(&self, ui: &Ui) -> bool {
        self.rows.len() > 1 && self.position.scrollable && ui.available_size_before_wrap().x < 180.
    }

    pub(super) fn controls(&self, ui: &mut Ui, switched: bool) -> Option<Jump> {
        let pos = &self.position;
        if self.rows.len() <= 1 {
            return None;
        }
        let last = self.rows.len() - 1;
        let mut jump = switched.then_some(match pos.selected {
            Some(index) => Jump::Row(index),
            None if pos.top => Jump::Top,
            None if pos.end => Jump::Row(last),
            None => Jump::Row(pos.first),
        });
        let room = ui.available_size_before_wrap().x;
        if !pos.scrollable || room < 164. {
            return jump;
        }
        let current = self.current();
        let next = (current + 1..self.rows.len())
            .chain(0..=current)
            .find(|&i| abnormal(&self.rows[i][5]));
        let small = room < 255.;
        right(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.;
            let mut action = |label: &str, tip: &str, destination: Jump| {
                if ui
                    .selectable_label(
                        false,
                        RichText::new(label).size(12.5).color(palette(ui).accent),
                    )
                    .on_hover_text(tip)
                    .clicked()
                {
                    jump = Some(destination);
                }
            };
            action(
                if small { "末条" } else { "到末条" },
                "定位到本报告最后一条收录记录",
                Jump::Row(last),
            );
            action(
                if small { "顶部" } else { "回顶部" },
                "返回报告开头",
                Jump::Top,
            );
            if let Some(i) = next {
                action(
                    if small {
                        "下个异常"
                    } else {
                        "下一条异常"
                    },
                    &format!(
                        "下一条为第 {} 条。只定位失败、流中断或未完成，末尾从头继续。",
                        i + 1
                    ),
                    Jump::Row(i),
                );
            }
        });
        jump
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        viewport: Rect,
        original: Option<&str>,
        jump: Option<Jump>,
    ) {
        let start = ui.cursor().min;
        let view = viewport.translate(start.to_vec2());
        let paint = ui.painter().add(egui::Shape::Noop);
        let spans = if let Some(text) = original {
            raw_rows(ui, text, self.rows.len())
        } else {
            self.cards(ui)
        };
        if spans.len() != self.rows.len() {
            self.position = Position::default();
            return;
        }
        let pos = &mut self.position;
        let bottom = ui.min_rect().bottom();
        pos.scrollable = bottom - start.y > viewport.height() + 1.;
        pos.top = viewport.top() < 1.;
        pos.end = bottom <= view.bottom() + 1.;
        // 上一条只露出尾行时，以首个完整标题为准；只给像素对齐留半点容差。
        pos.first = spans
            .partition_point(|r| r.top() < view.top() - 0.5)
            .min(spans.len() - 1);
        if let Some(target) = jump {
            let rect = match target {
                Jump::Top => {
                    pos.selected = None;
                    Rect::from_min_size(start, Vec2::splat(1.))
                }
                Jump::Row(i) => {
                    pos.selected = Some(i);
                    spans[i]
                }
            };
            ui.scroll_to_rect_animation(
                rect,
                Some(Align::Min),
                egui::style::ScrollAnimation::none(),
            );
        } else if ui.input(|i| {
            i.raw_scroll_delta.y != 0.
                || i.pointer.is_decidedly_dragging()
                || i.pointer.any_pressed()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|p| view.expand(12.).contains(p) && p.x >= view.right() - 12.)
        }) {
            // 定位本身的滚动可能延后一帧，只有手动滚动或操作滚动条才放弃定位行。
            pos.selected = None;
        }
        if let Some(i) = pos.selected {
            let p = palette(ui);
            ui.painter().set(
                paint,
                egui::Shape::rect_filled(spans[i].expand(2.), 5., p.accent.gamma_multiply(0.10)),
            );
        }
    }

    fn cards(&self, ui: &mut Ui) -> Vec<Rect> {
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
        let mut spans = Vec::with_capacity(self.rows.len());
        for (i, fields) in self.rows.iter().enumerate() {
            ui.add_space(5.);
            ui.separator();
            ui.add_space(4.);
            let top = ui.cursor().min;
            record(ui, i + 1, fields);
            spans.push(Rect::from_min_max(top, ui.min_rect().max));
        }
        ui.add_space(4.);
        spans
    }
}

// 原文始终是同一整段。按排版后的真实换行聚合逻辑行，长重试链可能跨多行。
fn raw_rows(ui: &mut Ui, body: &str, count: usize) -> Vec<Rect> {
    let galley = ui.painter().layout(
        body.to_owned(),
        FontId::monospace(12.8),
        palette(ui).text,
        ui.available_width(),
    );
    let rect = ui.add(Label::new(galley.clone()).selectable(false)).rect;
    let skip = body.lines().count().saturating_sub(count);
    let mut spans = Vec::with_capacity(count);
    let mut top = rect.top();
    let mut line = 0;
    for (i, row) in galley.rows.iter().enumerate() {
        if row.ends_with_newline || i + 1 == galley.rows.len() {
            let bottom = rect.top() + row.rect().bottom();
            if line >= skip && spans.len() < count {
                spans.push(Rect::from_min_max(
                    pos2(rect.left(), top),
                    pos2(rect.right(), bottom),
                ));
            }
            top = bottom;
            line += 1;
        }
    }
    spans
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
    // 自动换行布局的 available_width 是整行宽度，必须量当前行才能避免盖住标题或结果。
    if ui.available_size_before_wrap().x >= galley.size().x + 12. {
        right(ui, |ui| {
            let (r, response) = ui.allocate_exact_size(galley.size(), Sense::hover());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Label, true, galley.text())
            });
            ui.painter().galley(r.min, galley, palette(ui).text);
        });
    } else if galley.size().x <= ui.max_rect().width() {
        ui.add(Label::new(galley).selectable(false).extend());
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
        _ if abnormal(result) => p.bad,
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
