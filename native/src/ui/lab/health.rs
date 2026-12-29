//! 点击定位只认本机快照内的真实来源。短码可作可见文字筛选，但不能作为唯一定位键。
use super::*;
use std::{borrow::Cow, sync::Weak};

const PAGE: usize = 10;
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
enum Source<'a> {
    Group(u64),
    Provider(Cow<'a, str>),
}

fn source(row: &Value) -> Option<Source<'_>> {
    if !usage::model_request(row) || usage::outcome(row) == usage::Outcome::Unsent {
        return None;
    }
    if let Some(id) = row["phuketGroupId"].as_u64().filter(|&v| v > 0) {
        return Some(Source::Group(id));
    }
    let id = s(row, "providerId");
    (!id.trim().is_empty()).then_some(Source::Provider(Cow::Borrowed(id)))
}

impl Source<'_> {
    fn owned(self) -> Source<'static> {
        match self {
            Self::Group(id) => Source::Group(id),
            Self::Provider(id) => Source::Provider(Cow::Owned(id.into_owned())),
        }
    }
    fn caption(&self) -> String {
        match self {
            Self::Group(id) => format!("分组 [{}]", usage::labels::code(&format!("group:{id}"))),
            Self::Provider(id) => format!("供应商 [{}]", usage::labels::code(id)),
        }
    }
}

// 只在构造日志搜索索引时暂存来源。复用健康统计的可见标题与参与条件，重名或撞码全部保留。
#[derive(Default)]
pub(in crate::ui) struct Badges<'a>(HashMap<Source<'a>, String>);

impl<'a> Badges<'a> {
    pub(in crate::ui) fn for_row(&mut self, row: &'a Value) -> Option<String> {
        Some(
            self.0
                .entry(source(row)?)
                .or_insert_with_key(Source::caption)
                .clone(),
        )
    }
}

#[derive(Clone)]
pub(in crate::ui) struct Scope {
    source: Source<'static>,
    pub(in crate::ui) caption: String,
}
impl Scope {
    // 只复用健康列表的来源类型和短码，不能从同名标题或日志行内的供应商码猜测。
    pub(in crate::ui) fn badge(&self) -> String {
        self.source.caption()
    }
    pub(in crate::ui) fn grouped(&self) -> bool {
        matches!(self.source, Source::Group(_))
    }
    pub(in crate::ui) fn includes(&self, row: &Value) -> bool {
        source(row).is_some_and(|key| key == self.source)
    }
}

fn total(v: &Value) -> Option<u64> {
    match v.as_str() {
        Some(s) if !s.is_empty() && s.len() <= 20 && s.bytes().all(|c| c.is_ascii_digit()) => {
            s.parse().ok()
        }
        _ => v.as_u64(),
    }
}

fn ratio(read: u64, input: u64) -> String {
    if read > 0 && (read as u128) * 10_000 < input as u128 {
        "<0.01%".into()
    } else if read < input && ((input - read) as u128) * 10_000 < input as u128 {
        ">99.99%".into()
    } else {
        usage::pair_label(Some((read, input)))
    }
}

fn cache(g: &Value) -> (String, String, String) {
    let pairs = g["cachePairs"].as_u64();
    if let (Some(n), Some(read), Some(input)) = (
        pairs,
        total(&g["cacheReadTokens"]),
        total(&g["cacheInputTokens"]),
    ) && (1..=crate::db::LOG_CAPACITY as u64).contains(&n)
        && g["completed"].as_u64().is_some_and(|count| n <= count)
        && input >= n
        && input <= 9_007_199_254_740_991 * n
        && read <= input
    {
        let detail = format!("{} / {}", usage::number(read), usage::number(input));
        return (
            format!("{} · {n} 对", ratio(read, input)),
            detail.clone(),
            format!("配对读取 / 输入：{detail} 词元，共 {n} 对。"),
        );
    }
    if ["cachePairs", "cacheReadTokens", "cacheInputTokens"]
        .iter()
        .all(|k| g.get(k).is_none())
        && let Some(pct) = g["cachePct"].as_f64().filter(|v| (0.0..=100.0).contains(v))
    {
        return (
            format!("约 {pct}%"),
            "旧版 · 精度有限".into(),
            "旧版仅有舍入后的比例，无法确认是否为真零或全中。".into(),
        );
    }
    (
        "—".into(),
        if pairs == Some(0) {
            "0 对"
        } else {
            "配对不足"
        }
        .into(),
        "缺少完整的配对读取量和输入量。".into(),
    )
}

fn fraction(g: &Value, part: &str, whole: &str) -> (String, String) {
    match g[part].as_u64().zip(g[whole].as_u64()) {
        Some((a, b)) if b > 0 && a <= b => (ratio(a, b), format!("{a} / {b}")),
        Some((0, 0)) => ("—".into(), "无有效分母".into()),
        _ => ("—".into(), "未上报".into()),
    }
}

struct Group {
    sample: Option<usize>,
    name: String,
    badge: String,
    size: Option<u64>,
    success: (String, String),
    first: (String, String),
    streams: (String, String),
    cache: (String, String, String),
    cancelled: String,
    unknown: String,
}

impl Group {
    fn new(g: &Value, rows: &[Value]) -> Self {
        let sample = g["sampleIndex"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&i| {
                rows.get(i)
                    .and_then(source)
                    .is_some_and(|key| g["grouped"] == matches!(key, Source::Group(_)))
            });
        let raw = s(g, "name").trim();
        let name = if let Some(i) = sample {
            let row = &rows[i];
            let id = s(row, "providerId");
            if !providers::find::safe(raw, false)
                || usage::labels::contains_group_id(row, raw)
                || raw == id
                || id.len() >= 8 && raw.contains(id)
                || raw.to_ascii_lowercase().contains("fb1-")
            {
                "名称已隐藏"
            } else {
                raw
            }
        } else {
            "来源未核实"
        }
        .to_owned();
        let badge = sample
            .and_then(|i| source(&rows[i]))
            .map(|src| src.caption())
            .unwrap_or_else(|| "仅统计 · 无法定位".into());
        let size = ["count", "cancelled", "unknown"]
            .into_iter()
            .try_fold(0u64, |a, k| a.checked_add(g[k].as_u64()?))
            .filter(|&n| n <= rows.len() as u64);
        let first = match g["firstTokenCount"].as_u64() {
            Some(n) if n > 0 => (ms(&g["firstToken"]), format!("{n} 次上报")),
            _ => ("—".into(), "无有效上报".into()),
        };
        Self {
            sample,
            name,
            badge,
            size,
            success: fraction(g, "completed", "count"),
            first,
            streams: fraction(g, "interrupted", "streams"),
            cache: cache(g),
            cancelled: g["cancelled"]
                .as_u64()
                .map_or_else(|| "—".into(), |v| v.to_string()),
            unknown: g["unknown"]
                .as_u64()
                .map_or_else(|| "—".into(), |v| v.to_string()),
        }
    }

    fn scope(&self, rows: &[Value]) -> Option<Scope> {
        let key = source(rows.get(self.sample?)?)?;
        Some(Scope {
            source: key.owned(),
            caption: format!("{} · {}", self.name, self.badge),
        })
    }

    fn link(&self, ui: &mut Ui, snapshot: Id) -> bool {
        let p = palette(ui);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.), Sense::hover());
        let enabled = self.sample.is_some();
        let id = ui.id().with((snapshot, self.sample, &self.badge));
        let response = ui.interact(
            rect,
            id,
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let ink = if enabled { p.accent } else { p.muted };
        let name =
            connection::Source::plain(&self.name).layout(ui, rect.width(), heading(13.), ink);
        let size = self.size.map_or_else(String::new, |n| format!(" · {n} 条"));
        let detail = format!("{}{size}", self.badge);
        let note = connection::Source::plain(&detail).layout(
            ui,
            rect.width(),
            FontId::proportional(11.5),
            p.muted,
        );
        if enabled && (response.hovered() || response.has_focus()) {
            ui.painter().rect_filled(rect.expand(2.), 4., p.soft);
        }
        ui.painter().galley(rect.min, name, ink);
        ui.painter()
            .galley(rect.left_top() + vec2(0., 19.), note, p.muted);
        if !enabled {
            response.on_hover_text("旧版或无效样本缺少可核对的来源，不能按名称猜测。");
            return false;
        }
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                ui.is_enabled(),
                format!("查看 {} {detail} 的请求日志", self.name),
            )
        });
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(format!(
                "{} · {detail}\n查看此来源的本机日志，包含取消和未知，不含文件与未发送。",
                self.name
            ))
            .clicked()
    }
}

#[derive(Default)]
pub(super) struct Board {
    snapshot: Weak<Value>,
    groups: Vec<Group>,
    page: usize,
    count: Option<u64>,
    pub(super) target: Option<Scope>,
}

impl Board {
    pub(super) fn update(&mut self, logs: &Arc<Value>) {
        let weak = Arc::downgrade(logs);
        if logs.is_null() || self.snapshot.ptr_eq(&weak) {
            return;
        }
        let rows = arr(&logs["items"]);
        self.groups = arr(&crate::diagnostics::health(rows))
            .iter()
            .map(|g| Group::new(g, rows))
            .collect();
        self.count = self.groups.iter().map(|g| g.size).sum();
        self.snapshot = weak;
    }

    pub(super) fn counts(&self, ui: &mut Ui) {
        let n = self.groups.len();
        let label = self.count.map_or_else(
            || format!("{n} 个来源"),
            |total| format!("{n} 个来源 · {total} 条"),
        );
        chip(ui, &label, palette(ui).muted);
    }

    pub(super) fn show(&mut self, ui: &mut Ui, logs: &Arc<Value>) -> Option<Scope> {
        if !self.snapshot.ptr_eq(&Arc::downgrade(logs)) {
            return None;
        }
        let rows = arr(&logs["items"]);
        let mut open = None;
        let target = self.target.take().and_then(|scope| {
            self.groups
                .iter()
                .position(|g| g.sample.is_some_and(|i| scope.includes(&rows[i])))
        });
        if let Some(index) = target {
            self.page = index / PAGE;
        }
        if self.groups.is_empty() {
            if rows.is_empty() {
                empty(
                    ui,
                    "尚无本地代理记录",
                    "开启请求日志后，可按最终分组或供应商查看已发出的模型请求。",
                );
            } else {
                empty(
                    ui,
                    "暂无可归组的模型请求",
                    "文件、未发送、非模型及无法识别来源的记录不参与分组。",
                );
            }
            return None;
        }
        let range = channels::page_range(ui, &mut self.page, self.groups.len(), PAGE);
        // 按下与释放之间快照若已更换，同一位置的后继行不得接到前一行的点击。
        let snapshot = Id::new(Arc::as_ptr(logs));
        card(ui, |ui| {
            let p = palette(ui);
            ui.spacing_mut().item_spacing.y = 3.;
            let widths = [2.55, 1.32, 1.36, 1.32, 2.32, 1.28];
            table_header(
                ui,
                &widths,
                &[
                    "来源 · 查看日志",
                    "成功率",
                    "首字中位",
                    "断流率",
                    "缓存读取率",
                    "取消 / 未知",
                ],
            );
            for i in range {
                let g = &self.groups[i];
                ui.separator();
                let top = ui.cursor().top();
                table_row(ui, &widths, |ui, col| {
                    let stat = |ui: &mut Ui, value: &str, detail: &str, tone: Color32| {
                        ui.add(Label::new(RichText::new(value).size(13.).color(tone)).truncate())
                            .on_hover_text(value);
                        ui.add(
                            Label::new(RichText::new(detail).size(11.5).color(p.muted)).truncate(),
                        )
                        .on_hover_text(detail);
                    };
                    match col {
                        0 => {
                            if g.link(ui, snapshot) {
                                open = g.scope(rows);
                            }
                        }
                        1 => stat(
                            ui,
                            &g.success.0,
                            &g.success.1,
                            match g.success.0.as_str() {
                                "100%" => p.good,
                                "—" => p.muted,
                                _ => p.warn,
                            },
                        ),
                        2 => stat(ui, &g.first.0, &g.first.1, p.text),
                        3 => stat(ui, &g.streams.0, &g.streams.1, p.text),
                        4 => {
                            ui.scope(|ui| stat(ui, &g.cache.0, &g.cache.1, p.text))
                                .response
                                .on_hover_text(&g.cache.2);
                        }
                        _ => stat(
                            ui,
                            &format!("取消 {}", g.cancelled),
                            &format!("未知 {}", g.unknown),
                            p.secondary(),
                        ),
                    }
                });
                if Some(i) == target {
                    let rect = Rect::from_min_max(
                        pos2(ui.max_rect().left(), top),
                        pos2(ui.max_rect().right(), ui.cursor().top()),
                    );
                    if !ui.clip_rect().contains_rect(rect) {
                        ui.scroll_to_rect_animation(
                            rect,
                            Some(Align::Center),
                            egui::style::ScrollAnimation::none(),
                        );
                    }
                }
            }
        });
        quiet_group(ui, |ui| {
            ui.label(RichText::new("只计已发出的模型请求。成功率不含取消和未知，断流率只计可识别的流；缓存按成功配对的读取 / 输入词元加权。").size(12.).color(palette(ui).muted));
        });
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_invalid_samples_are_read_only_including_legacy_rates() {
        let rows = [
            json!({"model":"sample","providerId":"private-key","phuketGroupId":44}),
            json!({"model":"sample","providerId":"x","phuketGroupId":44,"attempts":0}),
            json!({"model":"sample","providerId":"x","fileAction":"upload"}),
            json!({"model":"sample","providerId":"  "}),
        ];
        let mut g = json!({"key":"group-44","name":"合成","grouped":true,"count":1,"completed":1,"cachePct":0});
        for old in [0, 100] {
            g["cachePct"] = json!(old);
            let item = Group::new(&g, &rows);
            assert!(item.scope(&rows).is_none() && item.size.is_none());
            assert!(item.cache.0.starts_with("约") && !item.cache.1.contains("对"));
        }
        for index in [
            json!(-1),
            json!(1),
            json!(2),
            json!(3),
            json!(4),
            json!(0.5),
            json!("0"),
            Value::Null,
        ] {
            g["sampleIndex"] = index;
            assert!(Group::new(&g, &rows).scope(&rows).is_none());
        }
        g["sampleIndex"] = json!(0);
        g["grouped"] = json!(false);
        assert!(Group::new(&g, &rows).scope(&rows).is_none());
        g["grouped"] = json!(true);
        assert!(Group::new(&g, &rows).scope(&rows).is_some());
    }

    #[test]
    fn exact_sums_and_unreported_denominators_do_not_use_rounded_percentages() {
        for (read, input, expected) in [
            (0u64, 10u64, "0%"),
            (10, 10, "100%"),
            (1, 50000, "<0.01%"),
            (750, 1500, "50%"),
            (
                9_007_199_254_740_990_999,
                9_007_199_254_740_991_000,
                ">99.99%",
            ),
        ] {
            let n = if input > 9_007_199_254_740_991 {
                1000
            } else {
                1
            };
            for (read_value, input_value) in [
                (json!(read), json!(input)),
                (json!(read.to_string()), json!(input.to_string())),
            ] {
                let row = json!({"completed":n,"cachePairs":n,"cachePct":37.,"cacheReadTokens":read_value,"cacheInputTokens":input_value});
                let stats = cache(&row);
                assert_eq!(stats.0, format!("{expected} · {n} 对"));
                assert_eq!(
                    stats.1,
                    format!("{} / {}", usage::number(read), usage::number(input))
                );
            }
        }
        for bad in [
            Value::Null,
            json!(0),
            json!("1e5"),
            json!("+5"),
            json!("9999999999999999999999"),
            json!(1.5),
        ] {
            let row = json!({"cacheReadTokens":2,"cacheInputTokens":bad,"cachePairs":1,"cachePct":0,"completed":1});
            assert_eq!(cache(&row).0, "—");
        }
    }

    #[test]
    fn provider_identity_keeps_original_whitespace_and_never_consumes_a_group() {
        let a = json!({"providerId":" 123 ","model":"sample"});
        let b = json!({"providerId":"123","model":"sample"});
        let c = json!({"providerId":" 123 ","phuketGroupId":123,"model":"sample"});
        assert_ne!(source(&a), source(&b));
        assert_ne!(source(&a), source(&c));
        assert!(source(&json!({"model":"sample","phuketGroupId":-7})).is_none());
        assert_eq!(
            source(&b),
            source(&json!({"providerId":"123","phuketGroupId":"123","model":"sample"}))
        );
    }
}
