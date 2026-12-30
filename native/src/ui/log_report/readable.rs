//! 只识别内核 v1 的固定九列表。这里不执行 Markdown，也不从原始请求补字段。
use super::*;

pub(super) const COLUMNS: &str = "| 时间 | 客户端与通道 | 会话 / 模型 | 连接 | 档位 | 结果 | 发送次数 | 重试与回退 | 总耗时 / 首字（ms） |";
pub(super) const RULE: &str = "| --- | --- | --- | --- | --- | --- | ---: | --- | ---: |";

pub(super) struct Table {
    title: String,
    generated: String,
    note: String,
    rows: Vec<[String; 9]>,
    sections: Option<Box<Sections>>,
    position: Position,
}

// 全局报告的网络和建议也需要在两种排版间定位。行号来自同一份已核验正文，不重算请求顺序。
struct Sections {
    lines: Vec<(usize, String)>,
    first_row: usize,
    advice: usize,
}

impl Sections {
    fn paint(&self, ui: &mut Ui, range: std::ops::Range<usize>, marks: &mut Vec<Rect>) {
        let p = palette(ui);
        for (_, line) in &self.lines[range] {
            let text = if let Some(title) = line.strip_prefix("## ") {
                ui.add_space(5.);
                RichText::new(title).font(heading(13.5)).color(p.text)
            } else if let Some(detail) = line.strip_prefix("  - ") {
                RichText::new(format!("　· {detail}"))
                    .size(12.5)
                    .color(p.secondary())
            } else if let Some(item) = line.strip_prefix("- ") {
                RichText::new(format!("• {item}")).size(13.).color(p.text)
            } else {
                RichText::new(line).size(13.).color(p.secondary())
            };
            marks.push(ui.add(Label::new(text).selectable(false).wrap()).rect);
        }
    }
}

#[derive(Default)]
struct Position {
    scrollable: bool,
    top: bool,
    end: bool,
    first: usize,
    selected: Option<usize>,
    // 非表格段落按原文逻辑行及该行内偏移保持位置，避免每次切换都退到上一段。
    section: Option<(usize, f32)>,
    before_records: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Jump {
    Top,
    Row(usize),
    Section(usize, f32),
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

// 只看已核验的结果格，不借重试链中的状态码或首字推断末次送达。
fn uncertain_delivery(result: &str) -> bool {
    matches!(
        result,
        "502 失败 未建立上游连接"
            | "502 失败 未取到响应头，送达未知"
            | "502 失败 网关或响应异常"
            | "502 流中断 网关或响应异常"
            | "502 失败"
            | "502 流中断"
    )
}

fn stopped_result(result: &str) -> Option<(&str, &str)> {
    let (code, rest) = result.split_once(' ')?;
    let state = rest.split(' ').next()?;
    matches!(state, "已取消" | "未发送").then_some((code, state))
}

fn display_row(fields: [&str; 9]) -> [String; 9] {
    let mut display = fields.map(str::to_owned);
    if stopped_result(fields[5]).is_some() || uncertain_delivery(fields[5]) {
        // 仅改易读副本，九列原文中的“发出”和计数仍按回执原样保留。
        display[4] = fields[4].replacen("发出 ", "本机目标档位 ", 1);
    }
    if let Some(retry) = wait_seconds(fields[7]) {
        display[7] = retry;
    }
    display
}

impl Table {
    // 表格字段已在全局收据白名单中逐项核验。这里只取得行号和显示用副本，不从日志补字段。
    pub(super) fn global(body: &str, rows: Vec<[&str; 9]>) -> Option<Self> {
        let mut lines = body.lines().enumerate().filter(|(_, s)| !s.is_empty());
        let title = lines.next()?.1.strip_prefix("# ")?;
        let generated = lines.next()?.1;
        let note = lines.next()?.1;
        let mut sections = Vec::new();
        for (n, line) in lines.by_ref() {
            if line == COLUMNS {
                break;
            }
            sections.push((n, line.to_owned()));
        }
        let (rule, value) = lines.next()?;
        if value != RULE || sections.last()?.1 != "## 请求记录" {
            return None;
        }
        let advice = sections.len();
        sections.extend(lines.skip(rows.len()).map(|(n, line)| (n, line.to_owned())));
        if sections.get(advice)?.1 != "## 排查建议" {
            return None;
        }
        Some(Self {
            title: title.into(),
            generated: generated.into(),
            note: note.into(),
            rows: rows.into_iter().map(display_row).collect(),
            sections: Some(Box::new(Sections {
                lines: sections,
                first_row: rule + 1,
                advice,
            })),
            position: Position::default(),
        })
    }

    pub(super) fn row_count(&self) -> usize {
        self.rows.len()
    }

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
            rows.push(display_row(fields));
        }
        if lines.next().is_some() {
            return None;
        }
        Some(Self {
            title: title.into(),
            generated: generated.into(),
            note: note.into(),
            rows,
            sections: None,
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
        (self.rows.len() > 1 || self.sections.is_some())
            && self.position.scrollable
            && ui.available_size_before_wrap().x < if self.sections.is_some() { 270. } else { 180. }
    }

    pub(super) fn controls(&self, ui: &mut Ui, switched: bool) -> Option<Jump> {
        let pos = &self.position;
        if self.rows.is_empty() || (self.rows.len() == 1 && self.sections.is_none()) {
            return None;
        }
        let last = self.rows.len() - 1;
        let mut jump = switched.then_some(match (pos.selected, pos.section) {
            (Some(index), _) => Jump::Row(index),
            _ if pos.top => Jump::Top,
            (_, Some((section, offset))) => Jump::Section(section, offset),
            _ if pos.end => Jump::Row(last),
            _ => Jump::Row(pos.first),
        });
        let room = ui.available_size_before_wrap().x;
        if !pos.scrollable || room < 164. {
            return jump;
        }
        let current = if pos.before_records && pos.selected.is_none() {
            last
        } else {
            self.current()
        };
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
            if let Some(extra) = &self.sections {
                action(
                    "看建议",
                    "定位到本报告的排查建议",
                    Jump::Section(extra.advice, 0.),
                );
            }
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
            if self.rows.len() > 1
                && let Some(i) = next
            {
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
        let mut marks = Vec::new();
        let spans = if let Some(text) = original {
            raw_rows(
                ui,
                text,
                self.rows.len(),
                self.sections.as_deref(),
                &mut marks,
            )
        } else {
            self.cards(ui, &mut marks)
        };
        if spans.is_empty()
            || spans.len() != self.rows.len()
            || self
                .sections
                .as_ref()
                .is_some_and(|s| marks.len() != s.lines.len())
        {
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
        pos.before_records = self.sections.is_some()
            && spans[0].top() + ui.spacing().interact_size.y > view.bottom();
        // 首页可长于一屏，表后还有建议。分别锚定对应段落，不能把这些行当成请求。
        pos.section = if pos.end {
            marks.len().checked_sub(1).map(|i| (i, 0.))
        } else if view.top() < spans[0].top() || view.top() >= spans.last().unwrap().bottom() {
            marks
                .iter()
                .enumerate()
                .find(|(_, r)| r.bottom() > view.top() + 0.5 && r.top() < view.bottom())
                .map(|(i, r)| (i, view.top() - r.top()))
        } else {
            None
        };
        if let Some(target) = jump {
            let rect = match target {
                Jump::Top => {
                    pos.selected = None;
                    Rect::from_min_size(start, Vec2::splat(1.))
                }
                Jump::Section(i, offset) => {
                    pos.selected = None;
                    let r = marks[i];
                    // Align::Min 会额外预留控件间距；在两种排版中都抵消它，避免多次切换逐行偏移。
                    let shift = ui.spacing().item_spacing.y + offset.min(r.height() - 1.);
                    r.translate(vec2(0., shift))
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

    fn cards(&self, ui: &mut Ui, marks: &mut Vec<Rect>) -> Vec<Rect> {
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
        // 只为易读卡片分组排版，原文里的两段仍在同一行。不能把“扣费”拆在行尾。
        const ATTEMPTS: &str =
            "发送次数按尝试计，不代表送达或扣费。502 描述末次尝试，首字耗时可能来自此前的尝试。";
        let privacy = self.note.strip_suffix(ATTEMPTS);
        ui.label(
            RichText::new(privacy.unwrap_or(&self.note))
                .size(12.2)
                .color(p.muted),
        );
        if privacy.is_some() {
            // 档位词只在带附注且原表确有“发出”这一项时解释。拆成整组，窄窗各自折行。
            let target = self.rows.iter().any(|row| {
                row[4]
                    .split(" → ")
                    .any(|part| part.starts_with("发出 ") || part.starts_with("本机目标档位 "))
            });
            let width = ui.available_width();
            ui.horizontal_wrapped(|ui| {
                for text in std::iter::once(ATTEMPTS)
                    .chain(target.then_some("原文“发出”指目标档位，不代表送达。"))
                {
                    let line = ui.painter().layout(
                        text.to_owned(),
                        FontId::proportional(12.5),
                        p.secondary(),
                        width,
                    );
                    ui.add(Label::new(line).selectable(false));
                }
            });
        }
        if let Some(extra) = &self.sections {
            extra.paint(ui, 0..extra.advice, marks);
        }
        let mut spans = Vec::with_capacity(self.rows.len());
        // 单条卡片与顶部说明同屏；列表仍需在跳转到具体异常时看得见末次提示。
        // 只在无需滚动的短表中去重。长表和有网络章节的报告仍随异常行带上说明。
        // 三条也可能整表同屏；可滚动时始终保留行内说明，不随滚动位置改变行高。
        let explained = privacy.is_some()
            && self.sections.is_none()
            && self.rows.len() <= 3
            && !self.position.scrollable;
        for (i, fields) in self.rows.iter().enumerate() {
            ui.add_space(5.);
            ui.separator();
            ui.add_space(4.);
            let top = ui.cursor().min;
            record(ui, i + 1, fields, explained);
            spans.push(Rect::from_min_max(top, ui.min_rect().max));
        }
        if let Some(extra) = &self.sections {
            ui.separator();
            extra.paint(ui, extra.advice..extra.lines.len(), marks);
        }
        ui.add_space(4.);
        spans
    }
}

// 原文始终是同一整段。按排版后的真实换行聚合逻辑行，长重试链可能跨多行。
fn raw_rows(
    ui: &mut Ui,
    body: &str,
    count: usize,
    sections: Option<&Sections>,
    marks: &mut Vec<Rect>,
) -> Vec<Rect> {
    let galley = ui.painter().layout(
        body.to_owned(),
        FontId::monospace(12.8),
        palette(ui).text,
        ui.available_width(),
    );
    let rect = ui.add(Label::new(galley.clone()).selectable(false)).rect;
    let skip = sections.map_or_else(
        || body.lines().count().saturating_sub(count),
        |s| s.first_row,
    );
    let mut spans = Vec::with_capacity(count);
    let mut top = rect.top();
    let mut line = 0;
    for (i, row) in galley.rows.iter().enumerate() {
        if row.ends_with_newline || i + 1 == galley.rows.len() {
            let bottom = rect.top() + row.rect().bottom();
            let range = Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), bottom));
            if line >= skip && spans.len() < count {
                spans.push(range);
            } else if sections.is_some_and(|s| {
                s.lines
                    .get(marks.len())
                    .is_some_and(|(idx, _)| *idx == line)
            }) {
                marks.push(range);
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

// 已核验的第二列是「客户端（类别） 供应商代号 分组代号」。从右侧剥离两个代号，
// 保留带空格的客户端名。只替换易读徽标，不改九列、异常定位和复制原文。
fn result_badge(row: &[String; 9]) -> String {
    let result = &row[5];
    if let Some(code) = result.strip_suffix(" 完成")
        && matches!(code.as_bytes(), [b'2', b'0'..=b'9', b'0'..=b'9'])
        && row[1]
            .rsplitn(3, ' ')
            .nth(2)
            .is_some_and(|s| s.ends_with("（文件）"))
        && !row[3].ends_with("未发送")
        && !row[4].ends_with("未发出")
        && (row[6] == "—" || row[6].parse::<u32>().is_ok_and(|n| n > 0))
    {
        return format!("{code} 代理已读完");
    }
    result.clone()
}

fn record(ui: &mut Ui, number: usize, row: &[String; 9], explained: bool) {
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
    let stop = stopped_result(result);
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
                // 记录码携带的尾句不是取消原因。只改徽标，异常定位继续使用完整的原结果格。
                let badge = match stop {
                    Some((code, state)) => format!("{code} {state}"),
                    None => result_badge(row),
                };
                ui.label(RichText::new(badge).font(heading(13.)).color(tone));
            });
        trailing(ui, pair(ui, "总耗时 / 首字（ms）", timing));
    });
    let uncertain = uncertain_delivery(result);
    // 多次发送时，结果是末次的状态；这条请求的首字计时未必来自同一次发送。
    if stop.is_none()
        && !explained
        && result.starts_with("502 ")
        && attempts.parse::<u64>().is_ok_and(|n| n > 1)
    {
        let note = if timing
            .split_once(" / ")
            .is_some_and(|(_, first)| first != "—")
        {
            if uncertain {
                "502 仅指末次尝试，首字耗时可能来自此前的尝试。"
            } else {
                "502 仅指末次尝试，首字耗时可能来自此前的发送。"
            }
        } else {
            "502 仅指末次尝试。"
        };
        ui.add(
            Label::new(RichText::new(note).size(12.5).color(p.secondary()))
                .selectable(false)
                .wrap(),
        );
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 22.;
        field(ui, "客户端与通道", channel);
        field(ui, "会话 / 模型", model);
        field(ui, "连接", wire);
        field(
            ui,
            // 未发送行的第七格是发出数，不能据此推断原日志记录了几次尝试。
            match stop {
                Some((_, "未发送")) => "发出次数",
                Some(_) => "尝试记录",
                None if uncertain => "尝试次数",
                None => "发送次数",
            },
            attempts,
        );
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
