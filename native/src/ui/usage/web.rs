//! 网站用量的只读口径。兼容旧内核的十进制文本，不处理标识、支付或本机对账。
use super::{data, number};
use serde_json::Value;
use std::{
    cmp::Reverse,
    fmt,
    sync::{Arc, LazyLock, Weak},
};

const MAX: u64 = 9_007_199_254_740_991;
const SCALE: f64 = 100_000_000.;

// 余额可为负，额度不可为负。仅核对展示值，不参与编辑、支付和实扣汇总。
// 与连接诊断一致：对仍有十进制原文的数值核实有效位和位置，防止下溢成零或近似为上限。
pub(in crate::ui) fn account_number(value: &Value) -> Option<f64> {
    fn decimal(text: &str) -> Option<(u64, i64)> {
        let (base, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
        let frac = base.split_once('.').map_or(0, |(_, part)| part.len());
        let digits = base.trim_start_matches(['-', '+']).replace('.', "");
        let significant = digits.trim_end_matches('0');
        if significant.is_empty() {
            return Some((0, 0));
        }
        let power = i64::from(exponent.parse::<i32>().ok()?)
            + (digits.len() - significant.len()) as i64
            - frac as i64;
        Some((significant.parse().ok()?, power))
    }
    if value.as_str().is_some_and(|s| s.len() > 512) {
        return None;
    }
    let n = data::numeric(value)?;
    if value.is_f64() {
        return Some(n);
    }
    let raw;
    let text = if let Some(text) = value.as_str() {
        text.trim()
    } else {
        raw = value.to_string();
        &raw
    };
    (decimal(text)? == decimal(&n.to_string())?).then_some(n)
}

pub(in crate::ui) fn compact_amount(n: f64) -> String {
    if n == 0. {
        "0".into()
    } else if !(1e-8..1e15).contains(&n.abs()) {
        format!("{n:e}")
    } else {
        n.to_string()
    }
}

pub(in crate::ui) fn account_value(value: &Value) -> String {
    let Some(n) = account_number(value) else {
        return "—".into();
    };
    let usual = super::money(value);
    if n.abs() < 1e15 && usual.parse::<f64>() == Ok(n) {
        usual
    } else {
        compact_amount(n)
    }
}

// 从原文移动小数点，不展开大指数；计数不能靠浮点舍入凑成整数。
// 金额每笔按亿分之一点取整，保留有效微量原值供趋势与零值区分。
fn read(value: &Value, cost: bool) -> Option<(f64, u64)> {
    static DECIMAL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?$")
            .expect("网站统计数字规则无效")
    });
    let owned;
    let (text, n) = if let Some(text) = value.as_str() {
        if text.len() > 512 || !DECIMAL.is_match(text) {
            return None;
        }
        (text, text.parse::<f64>().ok()?)
    } else {
        if !cost {
            let n = data::counter(value)?;
            return Some((n as f64, n));
        }
        let n = value.as_f64()?;
        owned = value.to_string();
        (owned.as_str(), n)
    };
    if !(0.0..=MAX as f64).contains(&n) || cost && (n * SCALE).round() > MAX as f64 {
        return None;
    }
    let (base, power) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    if n == 0. {
        return (!base.bytes().any(|b| matches!(b, b'1'..=b'9'))).then_some((0., 0));
    }
    let (whole, frac) = base.split_once('.').unwrap_or((base, ""));
    let point =
        whole.len() as i64 + i64::from(power.parse::<i32>().ok()?) + if cost { 8 } else { 0 };
    let mut units = 0_u64;
    for (i, d) in whole.bytes().chain(frac.bytes()).enumerate() {
        if (i as i64) < point {
            units = units * 10 + u64::from(d - b'0');
            if units > MAX {
                return None;
            }
        } else if cost {
            units += u64::from(i as i64 == point && d >= b'5');
            break;
        } else if d != b'0' {
            return None;
        }
    }
    let extra = point - (whole.len() + frac.len()) as i64;
    if extra > 0 && units > 0 {
        units = units.checked_mul(10u64.checked_pow(extra as u32)?)?;
    }
    (units <= MAX).then_some((n, units))
}

pub(in crate::ui) fn count(value: &Value) -> Option<u64> {
    read(value, false).map(|(_, v)| v)
}
pub(in crate::ui) fn count_text(value: &Value) -> String {
    count(value).map(number).unwrap_or_else(|| "—".into())
}

#[derive(Clone, Copy)]
pub(in crate::ui) struct Cost {
    units: u128,
    raw: f64,
}
impl Cost {
    pub(in crate::ui) fn points(self) -> f64 {
        self.raw
    }
    fn plus(self, other: Self) -> Self {
        Self {
            units: self.units + other.units,
            raw: self.raw + other.raw,
        }
    }
}

impl fmt::Display for Cost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.units == 0 && self.raw > 0. {
            // 多笔不足半单位的实扣逐笔舍入后也可能合计超过一个单位。
            return f.write_str(if self.raw < 1.0 / SCALE {
                "<0.00000001"
            } else {
                "微量实扣"
            });
        }
        data::Money(self.units as i128).fmt(f)
    }
}

pub(in crate::ui) fn price(value: &Value) -> Option<Cost> {
    read(value, true).map(|(raw, units)| Cost {
        raw,
        units: units.into(),
    })
}

pub(in crate::ui) fn credits(amount: Option<Cost>) -> String {
    match amount {
        None => "—".into(),
        Some(c) if c.units == 0 && c.raw >= 1. / SCALE => c.to_string(),
        Some(c) => format!("{c} 点"),
    }
}

/// 只把能核实的日历日期与本次查询比对，不截取时间戳的前十位，也不换算时区。
pub(in crate::ui) struct Timeline<'a> {
    pub rows: Vec<&'a Value>,
    pub first: Option<chrono::NaiveDate>,
    pub gaps: usize,
    detail: String,
    duplicate: Option<String>,
    coverage: Option<usize>,
    snapshot: Option<&'a Arc<Value>>,
    outside: usize,
    query: Option<(chrono::NaiveDate, chrono::NaiveDate)>,
}

// 每张图只缓存一份尺寸。弱引用用于识别同一批回包，既不持有旧数据，也不保存读数原文。
#[derive(Clone)]
struct FooterSize {
    snapshot: Weak<Value>,
    layout: egui::Id,
    height: f32,
}

fn day(row: &Value) -> Option<chrono::NaiveDate> {
    let text = row["date"].as_str()?;
    if text.len() != 10
        || ["hour", "time", "timestamp"]
            .iter()
            .any(|key| !row[*key].is_null())
    {
        return None;
    }
    let date = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
    (date.to_string() == text).then_some(date)
}

impl<'a> Timeline<'a> {
    pub fn dashboard(data: &'a Arc<Value>, days: u64, end: chrono::NaiveDate) -> Self {
        let mut timeline = Self::new(super::arr(&data["dashboard"]["trend"]), days, Some(end));
        timeline.snapshot = Some(data);
        timeline
    }

    pub fn new(rows: &'a [Value], days: u64, end: Option<chrono::NaiveDate>) -> Self {
        let range = end.and_then(|to| {
            Some((
                to.checked_sub_days(chrono::Days::new(days.checked_sub(1)?))?,
                to,
            ))
        });
        let mut dates = std::collections::BTreeMap::new();
        let mut kept = Vec::with_capacity(rows.len());
        let mut bounds: Option<(chrono::NaiveDate, chrono::NaiveDate)> = None;
        let mut duplicate = false;
        let mut mixed = false;
        for row in rows {
            if let Some(d) = day(row) {
                let (lo, hi) = bounds.get_or_insert((d, d));
                *lo = (*lo).min(d);
                *hi = (*hi).max(d);
                if range.is_some_and(|(a, b)| d < a || d > b) {
                    continue;
                }
                duplicate |= dates.insert(d, row).is_some();
            } else {
                mixed = true;
            }
            kept.push(row);
        }
        let outside = rows.len() - kept.len();
        let mut detail = String::new();
        if let (Some((start, end)), Some((lo, hi))) = (range, bounds) {
            use chrono::Datelike;
            let show = |date: chrono::NaiveDate| {
                if date.year() == end.year() && start.year() == end.year() && lo.year() == hi.year()
                {
                    date.format("%m-%d").to_string()
                } else {
                    date.to_string()
                }
            };
            if outside > 0 {
                let returned = if mixed { "可核日期" } else { "返回" };
                detail = format!(
                    "查询 {}～{} · {returned} {}～{}",
                    show(start),
                    show(end),
                    show(lo),
                    show(hi)
                );
            } else if !mixed && !duplicate && (lo > start || hi < end) {
                detail = format!(
                    "查询 {}～{} · 实际返回 {} 天",
                    show(start),
                    show(end),
                    dates.len()
                );
            }
        }
        // 只数查询内能确认的不同日期：同日多笔不合并，小时或未知粒度不标日数。
        let coverage =
            (!mixed && !dates.is_empty() && (duplicate || outside > 0)).then_some(dates.len());
        let repeated = duplicate.then(|| {
            let label = if mixed { "显示" } else { "范围内" };
            format!("{label} {} 条 · 同日多条未合并", kept.len())
        });
        let mut result = Self {
            rows: kept,
            first: None,
            gaps: 0,
            detail,
            duplicate: repeated,
            coverage,
            snapshot: None,
            outside,
            query: range,
        };
        // 出现重日或非日条目时原序逐条保留，不将其合并为一天，也不按天数裁掉开头。
        if !mixed
            && !duplicate
            && days <= 30
            && let (Some((&first, _)), Some((&last, _))) =
                (dates.first_key_value(), dates.last_key_value())
        {
            let span = (last - first).num_days() as u64 + 1;
            if span <= days {
                result.first = Some(first);
                result.gaps = span as usize - dates.len();
                result.rows = vec![&Value::Null; span as usize];
                for (d, row) in dates {
                    result.rows[(d - first).num_days() as usize] = row;
                }
            }
        }
        result
    }

    pub fn date(&self, index: usize) -> Option<chrono::NaiveDate> {
        self.first?
            .checked_add_days(chrono::Days::new(index as u64))
    }

    pub fn note(&self) -> Option<String> {
        if self.rows.is_empty() {
            None
        } else if self.first.is_none() {
            Some("按返回顺序".into())
        } else if self.gaps > 0 {
            Some(format!("缺 {} 天", self.gaps))
        } else {
            None
        }
    }

    // 图上的悬停位置不拿来推算日期或数值。只有已核实日历中的空位才有合成日期。
    fn reading(&self, index: usize) -> (String, String) {
        let row = self.rows[index];
        if row.is_null()
            && let Some(date) = self.date(index)
        {
            return (date.to_string(), "当日未返回数据".to_owned());
        }
        let field = |key: &str| match &row[key] {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        let date = field("date").or_else(|| field("day"));
        let time = field("time")
            .or_else(|| field("hour").map(|v| format!("小时 {v}")))
            .or_else(|| field("timestamp").map(|v| format!("时间戳 {v}")));
        let when = match (date, time) {
            (Some(date), Some(time)) if date != time => format!("{date} {time}"),
            (Some(date), _) | (_, Some(date)) => date,
            _ => "时间未上报".to_owned(),
        };
        let ordinal = if self.first.is_none() {
            format!("#{}  ", index + 1)
        } else {
            String::new()
        };
        let charge = price(&row["actual_cost"])
            .map_or_else(|| "实扣未上报".to_owned(), |c| format!("{c} 点"));
        let requests = count(&row["requests"])
            .map_or_else(|| "次数未上报".to_owned(), |n| format!("{} 次", number(n)));
        (format!("{ordinal}{when}"), format!("{charge}　{requests}"))
    }

    // 宽度、字体度量、显示缩放或日期范围变化需要重测，鼠标在不同点之间移动则无需重测。
    fn cached_height(&self, ui: &egui::Ui, layout: egui::Id, measure: impl FnOnce() -> f32) -> f32 {
        let Some(data) = self.snapshot else {
            return measure();
        };
        let key = ui.id().with("用量趋势.读数栏高度");
        let snapshot = Arc::downgrade(data);
        if let Some(last) = ui.data(|d| d.get_temp::<FooterSize>(key))
            && last.layout == layout
            && last.snapshot.ptr_eq(&snapshot)
        {
            return last.height;
        }
        let height = measure();
        ui.data_mut(|d| {
            d.insert_temp(
                key,
                FooterSize {
                    snapshot,
                    layout,
                    height,
                },
            )
        });
        height
    }

    // 用图内读数栏代替指针下方的浮层。给查询范围与当前读数分别排版，宽度不够时整段换行。
    pub fn footer(&self, ui: &mut egui::Ui, hovered: Option<usize>) {
        use chrono::Datelike;
        let Some((start, end)) = self.query else {
            return;
        };
        let p = super::palette(ui);
        let width = ui.available_width();
        let (start, end, label) = match (self.first, self.date(self.rows.len().saturating_sub(1))) {
            (Some(a), Some(b)) if (a, b) != (start, end) => (a, b, "图示日期"),
            _ => (start, end, "查询范围"),
        };
        let span = if start == end {
            start.to_string()
        } else if width < 520. && start.year() == end.year() {
            format!("{}～{}", start.format("%m-%d"), end.format("%m-%d"))
        } else {
            format!("{start} 至 {end}")
        };
        let range = format!("{label}：{span}");
        let ink = egui::FontId::proportional(12.5);
        let range = ui.painter().layout(range, ink.clone(), p.muted, width);
        let row_height = 17_f32.max(ui.fonts_mut(|f| f.row_height(&ink)));
        let first_height = row_height.max(range.size().y);
        let room = width - range.size().x - ui.spacing().item_spacing.x;
        let gap = 2.;
        // 测量和绘制使用相同的换行规则。只测实际存在的点，不按字符数量猜测。
        let lines = |ui: &egui::Ui, i| {
            let (when, values) = self.reading(i);
            let layout = |s| ui.painter().layout_no_wrap(s, ink.clone(), p.text);
            let line = layout(format!("{when}　{values}"));
            if line.size().x <= room {
                return (Some(line), None);
            }
            let stamp = layout(when);
            let (inline, text) = if stamp.size().x <= room {
                (Some(stamp), values)
            } else {
                (None, line.text().to_owned())
            };
            (
                inline,
                Some(ui.painter().layout(text, ink.clone(), p.text, width)),
            )
        };
        let signature = egui::Id::new((
            self.query,
            width.to_bits(),
            room.to_bits(),
            first_height.to_bits(),
            ui.ctx().pixels_per_point().to_bits(),
        ));
        let height = self.cached_height(ui, signature, || {
            #[cfg(test)]
            tests::SCANS.set(tests::SCANS.get() + 1);
            (0..self.rows.len())
                .map(|i| {
                    let (first, next) = lines(ui, i);
                    first.map_or(first_height, |r| r.size().y.max(first_height))
                        + next.map_or(0., |r| gap + r.size().y.max(row_height))
                })
                .fold(first_height, f32::max)
        });
        // 一次分配整栏；悬停只改矩形内的字，不改变滚动范围和后续按钮位置。
        let (area, response) =
            ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
        if !ui.is_rect_visible(area) {
            return;
        }
        let first_y = area.top() + first_height * 0.5;
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, range.text()));
        ui.painter().galley(
            egui::pos2(area.left(), first_y - range.size().y * 0.5),
            range,
            p.muted,
        );
        if let Some(i) = hovered {
            let (inline, below) = lines(ui, i);
            let draw = |line: Arc<egui::Galley>, y| {
                let pos = egui::pos2(area.right() - line.size().x, y - line.size().y * 0.5);
                ui.painter().galley(pos, line, p.text);
            };
            if let Some(line) = inline {
                draw(line, first_y);
            }
            if let Some(line) = below {
                let y = area.top() + first_height + gap + row_height.max(line.size().y) * 0.5;
                draw(line, y);
            }
        }
    }

    // 提示固定在图上方，悬停首项时仍能核对查询边界；占用的是原图表的高度。
    pub fn show_range(&self, ui: &mut egui::Ui) -> f32 {
        if self.detail.is_empty() && self.duplicate.is_none() {
            return 0.;
        }
        let top = ui.cursor().top();
        let p = super::palette(ui);
        let width = ui.available_width();
        let line = |text: String, ink| {
            ui.painter()
                .layout_no_wrap(text, egui::FontId::proportional(12.), ink)
        };
        let range = (!self.detail.is_empty()).then(|| line(self.detail.clone(), p.secondary()));
        let notices = [
            self.duplicate
                .as_ref()
                .map(|s| line(s.clone(), p.secondary())),
            self.coverage
                .map(|n| line(format!("实际覆盖 {n} 天"), p.secondary())),
            (self.outside > 0).then(|| line(format!("范围外 {} 条未绘制", self.outside), p.warn)),
        ];
        ui.scope(|ui| {
            ui.spacing_mut().interact_size.y = 16.;
            ui.spacing_mut().item_spacing.y = 3.;
            let needed = notices
                .iter()
                .flatten()
                .map(|t| t.size().x + ui.spacing().item_spacing.x)
                .sum::<f32>();
            // 尽量同排；放不下时优先将区间单独成行，覆盖天数、重日和越界说明各自保持整段。
            let mut range = range;
            if range.as_ref().is_some_and(|t| t.size().x + needed > width)
                && let Some(text) = range.take()
            {
                ui.add(egui::Label::new(text).selectable(false));
            }
            ui.horizontal_wrapped(|ui| {
                for text in range.into_iter().chain(notices.into_iter().flatten()) {
                    ui.add(egui::Label::new(text).extend().selectable(false));
                }
            });
        });
        if self.rows.is_empty() {
            super::hint(ui, "没有可绘制的范围内记录。");
        }
        ui.cursor().top() - top
    }
}

pub(in crate::ui) fn model_order(rows: &[Value]) -> Vec<usize> {
    let mut order: Vec<_> = (0..rows.len()).collect();
    // 非负有限值的位序与数值顺序相同；缺项始终排在真零之后，同额稳定保序。
    order.sort_by_cached_key(|&i| Reverse(price(&rows[i]["actual_cost"]).map(|v| v.raw.to_bits())));
    order
}

#[derive(Default)]
pub(in crate::ui) struct AccountCosts {
    pub today: Option<Cost>,
    pub total: Option<Cost>,
    pub today_note: Option<String>,
    pub total_note: Option<String>,
    pub fallback: bool,
}

impl AccountCosts {
    pub(in crate::ui) fn from_dashboard(dashboard: &Value) -> Self {
        let charge = |key: &str| {
            if let Some(direct) = price(&dashboard["stats"][key]) {
                return (Some(direct), None);
            }
            let rows = super::arr(&dashboard["keyUsageFallback"]);
            let mut valid = 0;
            let amount = rows
                .iter()
                .filter_map(|v| price(&v[key]))
                .inspect(|_| valid += 1)
                .reduce(Cost::plus);
            let note =
                (!rows.is_empty()).then(|| format!("密钥部分汇总 · {valid}/{} 项有值", rows.len()));
            (amount, note)
        };
        let (today, today_note) = charge("today_actual_cost");
        let (total, total_note) = charge("total_actual_cost");
        let fallback =
            today.is_some() && today_note.is_some() || total.is_some() && total_note.is_some();
        Self {
            today,
            total,
            today_note,
            total_note,
            fallback,
        }
    }
}

pub(in crate::ui) fn cache_share(stats: &Value) -> String {
    let Some(read) = count(&stats["total_cache_read_tokens"]) else {
        return "输入明细不全 · 缺读取量".into();
    };
    let Some(input) = count(&stats["total_input_tokens"]) else {
        return "输入明细不全 · 缺普通输入".into();
    };
    let Some(write) = count(&stats["total_cache_creation_tokens"]) else {
        return "输入明细不全 · 缺写入量".into();
    };
    // 网站的普通输入、缓存写入、读取互斥；本机 Responses 输入已含读取，不能共用分母。
    let total = input + write + read;
    if total == 0 {
        return "分母为 0 · 无有效输入".into();
    }
    let rate = if read > 0 && read as u128 * 10000 < total as u128 {
        "<0.01%".into()
    } else if read < total && (total - read) as u128 * 10000 < total as u128 {
        ">99.99%".into()
    } else {
        data::pair_label(Some((read, total)))
    };
    format!("占输入 {}（含写入）· {rate}", number(total))
}

#[cfg(test)]
mod tests {
    use super::*;
    thread_local! {
        pub(super) static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn footer_measures_the_longest_row_once_and_drops_old_snapshots() {
        SCANS.set(0);
        let ctx = egui::Context::default();
        crate::ui::theme::load_fonts(&ctx);
        let end = chrono::NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let small = json!({"date":"2026-12-25","requests":1,"actual_cost":0.3});
        let long = json!({"date":"2026-12-25","time":"09:15:30","requests":9007199254740991_u64,"actual_cost":"12345678.12345678"});
        let batch = Arc::new(json!({"dashboard":{"trend":[small,long]}}));
        let draw = |data: &Arc<Value>, width: f32, hover: Option<usize>, day| {
            let mut height = 0.;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 180.),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| {
                            assert!((ui.available_width() - width).abs() < 1.);
                            let top = ui.cursor().top();
                            Timeline::dashboard(data, 7, day).footer(ui, hover);
                            height = ui.cursor().top() - top;
                        });
                },
            );
            height
        };
        let tall = draw(&batch, 380., None, end);
        for i in 0..60 {
            assert_eq!(
                draw(&batch, 380., [None, Some(0), Some(1)][i % 3], end),
                tall
            );
        }
        assert_eq!(SCANS.get(), 1, "同一批不能逐帧重排全部读数");
        let compact = draw(&batch, 950., Some(1), end);
        assert!(
            tall > compact + 10.,
            "窄栏 {tall}，宽栏 {compact}，全批测量次数 {}",
            SCANS.get()
        );
        assert_eq!(SCANS.get(), 2);
        assert_eq!(draw(&batch, 380., Some(1), end), tall);
        let old = Arc::downgrade(&batch);
        drop(batch);
        assert!(old.upgrade().is_none(), "高度缓存不能持有原用量");
        let replacement = Arc::new(json!({"dashboard":{"trend":[small,small]}}));
        assert_eq!(draw(&replacement, 380., None, end), compact);
        assert_eq!(SCANS.get(), 4);
        let _ = draw(&replacement, 380., None, end.succ_opt().unwrap());
        assert_eq!(SCANS.get(), 5);
        println!(
            "同快照、同列宽 61 帧：整批测量 1 次；两行 {tall:.1}，一行 {compact:.1}。变宽、变窄、换批、换日期后共 5 次。"
        );
    }

    #[test]
    fn coverage_counts_distinct_in_range_dates_only_when_every_row_is_daily() {
        let end = chrono::NaiveDate::from_ymd_opt(2027, 1, 2).unwrap();
        let rows = [
            json!({"date":"2026-12-26"}),
            json!({"date":"2026-12-28"}),
            json!({"date":"2026-12-28"}),
            json!({"date":"2027-01-01"}),
        ];
        let series = Timeline::new(&rows, 7, Some(end));
        assert_eq!(
            (series.rows.len(), series.coverage, series.outside),
            (3, Some(2), 1)
        );
        assert!(
            series.detail.contains("2026-12-27～2027-01-02")
                && series.detail.contains("2026-12-26～2027-01-01")
        );
        for extra in [
            json!({"date":"2027-01-02","hour":3}),
            json!({"date":"2026-12-28T23:30:00Z"}),
            Value::Null,
        ] {
            let mut mix = rows.to_vec();
            mix.push(extra);
            let series = Timeline::new(&mix, 7, Some(end));
            assert_eq!(
                (series.rows.len(), series.coverage, series.outside),
                (4, None, 1)
            );
            assert!(series.duplicate.is_some());
        }
    }
    use serde_json::json;

    #[test]
    fn balances_preserve_signed_microvalues_and_reject_false_zero_or_rounding() {
        for (value, text) in [
            (json!(0), "0.00"),
            (json!(" 4e-5 "), "0.00004"),
            (json!(-0.00004), "-0.00004"),
            (json!("0.00000001"), "0.00000001"),
            (json!("1e-10"), "1e-10"),
            (json!("-1e-10"), "-1e-10"),
            (json!("2.499999999"), "2.499999999"),
            (json!("0e-900"), "0.00"),
        ] {
            assert_eq!(account_value(&value), text);
        }
        for raw in [
            json!("1e-900"),
            json!("-1e-900"),
            json!("2.49999999999999999999"),
            json!("9007199254740993"),
            json!("NaN"),
            json!("1 点"),
            json!(true),
            Value::Null,
        ] {
            assert_eq!(account_value(&raw), "—");
        }
    }

    #[test]
    fn only_verified_daily_rows_gain_internal_slots_without_inventing_zeros() {
        let rows = [
            json!({"date":"2024-03-01","actual_cost":0}),
            json!({"date":"2024-02-28","requests":1}),
        ];
        let chart = Timeline::new(&rows, 7, None);
        assert_eq!(chart.note().as_deref(), Some("缺 1 天"));
        assert_eq!(chart.date(1).unwrap().to_string(), "2024-02-29");
        assert_eq!(chart.rows, [&rows[1], &Value::Null, &rows[0]]);
        assert!(price(&chart.rows[0]["actual_cost"]).is_none());
        assert_eq!(price(&chart.rows[2]["actual_cost"]).unwrap().points(), 0.);
        assert_eq!(Timeline::new(&rows[..1], 7, None).rows.len(), 1);
        for other in [
            json!({"date":"2024-03-01"}),
            json!({"date":"2024-02-30"}),
            json!({"date":"2024-02-28","hour":0}),
            json!({"date":"2024-02-28T23:30:00Z"}),
            json!({"time": 0}),
            json!({"date":"2024-02-28","timestamp":1234}),
            json!({"date":"1900-01-02"}),
            Value::Null,
        ] {
            let source = [rows[0].clone(), other];
            let chart = Timeline::new(&source, 7, None);
            assert_eq!(chart.rows, [&source[0], &source[1]]);
            assert!(chart.first.is_none());
            assert_eq!(chart.gaps, 0);
        }
    }

    #[test]
    fn trend_range_excludes_only_proven_outliers_before_spacing_or_duplicate_checks() {
        let end = chrono::NaiveDate::from_ymd_opt(2027, 1, 3).unwrap();
        let rows = [
            json!({"date":"2026-12-27","actual_cost":999}),
            json!({"date":"2026-12-28","actual_cost":0.23}),
            json!({"date":"2026-12-29","actual_cost":0.70}),
            json!({"date":"2027-01-03","requests":2}),
            json!({"date":"2027-01-04","actual_cost":888}),
        ];
        let band = Timeline::new(&rows, 7, Some(end));
        assert_eq!((band.outside, band.rows.len(), band.gaps), (2, 7, 4));
        assert_eq!(band.rows[0], &rows[1]);
        assert_eq!(band.rows[6], &rows[3]);
        assert_eq!(band.date(4).unwrap().to_string(), "2027-01-01");
        assert!(band.detail.contains("2026-12-27") && band.detail.contains("01-04"));
        let none = Timeline::new(&rows[..1], 7, Some(end));
        assert!(none.rows.is_empty() && none.outside == 1);
        let mut repeated = rows.to_vec();
        repeated.insert(3, json!({"date":"2026-12-29","actual_cost":0.30}));
        let band = Timeline::new(&repeated, 7, Some(end));
        assert_eq!(band.rows, repeated[1..5].iter().collect::<Vec<_>>());
        assert!(
            band.first.is_none()
                && band
                    .duplicate
                    .as_deref()
                    .is_some_and(|label| label.contains("同日多条未合并"))
        );
        for extra in [
            json!({"date":"2026-12-27T23:59:59Z"}),
            json!({"date":"2026-12-27","hour":2}),
            json!({"date":"无日期"}),
            Value::Null,
        ] {
            let raw = [rows[0].clone(), extra, rows[2].clone()];
            let band = Timeline::new(&raw, 7, Some(end));
            assert_eq!(band.rows, [&raw[1], &raw[2]]);
            assert_eq!(band.outside, 1);
            assert!(band.first.is_none() && band.gaps == 0);
        }
    }

    #[test]
    fn hover_preserves_reported_time_and_distinguishes_a_gap_from_missing_fields() {
        let end = chrono::NaiveDate::from_ymd_opt(2027, 1, 2).unwrap();
        let rows = [
            json!({"date":"2026-12-31","actual_cost":0,"requests":0}),
            json!({"date":"2027-01-02","requests":1}),
        ];
        let read = |timeline: &Timeline<'_>, i| {
            let (when, values) = timeline.reading(i);
            format!("{when}　{values}")
        };
        let daily = Timeline::new(&rows, 7, Some(end));
        assert_eq!(read(&daily, 0), "2026-12-31　0.00 点　0 次");
        assert_eq!(read(&daily, 1), "2027-01-01　当日未返回数据");
        assert_eq!(read(&daily, 2), "2027-01-02　实扣未上报　1 次");
        let mixed = [
            json!({"date":"2026-12-31T23:50:13+09:00","actual_cost":"1e-11"}),
            json!({"date":"2027-01-01","time":"08:12:41","requests":7}),
            json!({"date":"2027-01-01","hour":0,"actual_cost":"12345678.12345678"}),
            json!({"date":"2026-12-20","actual_cost":123}),
            Value::Null,
        ];
        let series = Timeline::new(&mixed, 7, Some(end));
        assert_eq!(series.rows.len(), 4);
        assert_eq!(
            read(&series, 0),
            "#1  2026-12-31T23:50:13+09:00　<0.00000001 点　次数未上报"
        );
        assert_eq!(
            read(&series, 1),
            "#2  2027-01-01 08:12:41　实扣未上报　7 次"
        );
        assert_eq!(
            read(&series, 2),
            "#3  2027-01-01 小时 0　12345678.12345678 点　次数未上报"
        );
        assert_eq!(read(&series, 3), "#4  时间未上报　实扣未上报　次数未上报");
    }

    #[test]
    fn website_costs_are_nonnegative_and_rounded_once_per_charge() {
        for (value, expected) in [
            (json!("0"), "0.00"),
            (json!(0.25), "0.25"),
            (json!("0.25000000"), "0.25"),
            (json!("2.50E-1"), "0.25"),
            (json!(0.00004), "0.00004"),
            (json!("0.000000005"), "0.00000001"),
            (json!(1e-12), "<0.00000001"),
            (json!("1.234567895"), "1.2345679"),
            (json!("1e-12"), "<0.00000001"),
        ] {
            assert_eq!(price(&value).unwrap().to_string(), expected);
        }
        for value in [
            json!(-0.01),
            json!("1e999"),
            json!("1e-999"),
            json!("+0.25"),
            json!("-0"),
            json!(" 1"),
            json!("2."),
            json!(".5"),
            json!("2 点"),
            json!("NaN"),
            json!("inf"),
            json!(""),
            Value::Null,
            json!(true),
            json!([]),
            json!({}),
            json!("90071992.54740992"),
        ] {
            assert!(price(&value).is_none(), "无效费用不能成为实扣");
        }
        let summary = AccountCosts::from_dashboard(
            &json!({"stats":{"today_actual_cost":"0","total_cost":42},
            "keyUsageFallback":[{"today_actual_cost":"8","total_actual_cost":"5e-9"},{"total_actual_cost":5e-9},{}]}),
        );
        assert_eq!(summary.today.unwrap().to_string(), "0.00");
        assert!(summary.today_note.is_none());
        assert_eq!(summary.total.unwrap().to_string(), "0.00000002");
        assert!(
            summary
                .total_note
                .as_deref()
                .unwrap()
                .contains("2/3 项有值")
        );
        let summary = AccountCosts::from_dashboard(&json!({"stats":{"total_actual_cost":"8e-1"},
            "keyUsageFallback":[{"today_actual_cost":0.25},{"today_actual_cost":"0.25"}]}));
        assert_eq!(summary.today.unwrap().to_string(), "0.50");
        assert_eq!(summary.total.unwrap().to_string(), "0.80");
        assert!(summary.today_note.unwrap().contains("2/2") && summary.total_note.is_none());
    }

    #[test]
    fn counts_require_exact_integer_input_and_cache_share_requires_three_components() {
        for (value, expected) in [
            (json!("1.230E+2"), 123),
            (json!("5600e-2"), 56),
            (json!("00.00"), 0),
            (json!("0e-50"), 0),
            (json!("9007199254740991"), MAX),
            (json!(0.0), 0),
        ] {
            assert_eq!(count(&value), Some(expected));
        }
        for value in [
            json!(-1),
            json!(1.25),
            json!("1.0000000000000000001"),
            json!("9.9999999999999999999e-1"),
            json!("1e-999"),
            json!(9007199254740992_u64),
            json!("9007199254740992"),
            json!("N/A"),
            json!("2 次"),
            json!("+1"),
            Value::Null,
        ] {
            assert!(count(&value).is_none());
        }
        let share = |a: Value, b: Value, c: Value| {
            cache_share(
                &json!({"total_input_tokens":a,"total_cache_creation_tokens":b,"total_cache_read_tokens":c}),
            )
        };
        for (ordinary, write, read, expected) in [
            (75, 25, 900, "90%"),
            (75, 825, 900, "50%"),
            (75, 0, 900, "92.31%"),
            (9999999, 0, 1, "<0.01%"),
            (1, 0, 9999999, ">99.99%"),
            (0, 0, 99, "100%"),
            (0, 1, 0, "0%"),
            (0, 0, 0, "无有效输入"),
        ] {
            let shown = share(json!(ordinary), json!(write), json!(read));
            assert_eq!(shown.split_whitespace().last().unwrap(), expected);
        }
        assert_eq!(
            share(json!("7.5e1"), json!("25.00"), json!("9e2")),
            "占输入 1,000（含写入）· 90%"
        );
        for value in [Value::Null, json!(-1), json!(1.5)] {
            assert!(!share(value.clone(), json!(0), json!(10)).contains('%'));
            assert!(!share(json!(0), value.clone(), json!(10)).contains('%'));
            assert!(!share(json!(0), json!(25), value).contains('%'));
        }
        assert!(share(json!(MAX), json!(MAX), json!(MAX)).ends_with("33.33%"));
    }

    #[test]
    fn model_ranking_keeps_missing_after_zero_and_never_uses_list_price() {
        let rows = json!([{"cost":4},{"actual_cost":"0"},{"actual_cost":"1e-12"},{"actual_cost":"-1"},
            {"actual_cost":0.25},{"actual_cost":"0.25"},{"actual_cost":0}]);
        assert_eq!(model_order(rows.as_array().unwrap()), [4, 5, 2, 1, 6, 0, 3]);
    }
}
