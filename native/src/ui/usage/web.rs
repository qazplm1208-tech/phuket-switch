//! 网站用量的只读口径。兼容旧内核的十进制文本，不处理标识、支付或本机对账。
use super::{data, number};
use serde_json::Value;
use std::{cmp::Reverse, fmt, sync::LazyLock};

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

/// 只在已返回的两个日历日期之间补空位。绝不把所选时段边缘、小时或未知时区推算成缺日。
pub(in crate::ui) struct Timeline<'a> {
    pub rows: Vec<&'a Value>,
    pub first: Option<chrono::NaiveDate>,
    pub gaps: usize,
}

impl<'a> Timeline<'a> {
    pub fn new(rows: &'a [Value], days: u64) -> Self {
        Self::daily(rows, days).unwrap_or_else(|| Self {
            rows: rows.iter().collect(),
            first: None,
            gaps: 0,
        })
    }

    fn daily(rows: &'a [Value], days: u64) -> Option<Self> {
        if days > 30 || rows.len() as u64 > days {
            return None;
        }
        let mut dates = std::collections::BTreeMap::new();
        for row in rows {
            let text = row["date"].as_str()?;
            if text.len() != 10
                || ["hour", "time", "timestamp"]
                    .iter()
                    .any(|key| !row[*key].is_null())
            {
                return None;
            }
            let date = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
            if date.to_string() != text || dates.insert(date, row).is_some() {
                return None;
            }
        }
        let first = *dates.first_key_value()?.0;
        let last = *dates.last_key_value()?.0;
        let span = (last - first).num_days() as u64 + 1;
        if span > days {
            return None;
        }
        let mut slots = vec![&Value::Null; span as usize];
        for (date, row) in dates {
            slots[(date - first).num_days() as usize] = row;
        }
        Some(Self {
            gaps: slots.len() - rows.len(),
            rows: slots,
            first: Some(first),
        })
    }

    pub fn date(&self, index: usize) -> Option<chrono::NaiveDate> {
        self.first?
            .checked_add_days(chrono::Days::new(index as u64))
    }

    pub fn note(&self) -> Option<String> {
        if self.first.is_none() {
            Some("按返回顺序".into())
        } else if self.gaps > 0 {
            Some(format!("缺 {} 天", self.gaps))
        } else {
            None
        }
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
        let chart = Timeline::new(&rows, 7);
        assert_eq!(chart.note().as_deref(), Some("缺 1 天"));
        assert_eq!(chart.date(1).unwrap().to_string(), "2024-02-29");
        assert_eq!(chart.rows, [&rows[1], &Value::Null, &rows[0]]);
        assert!(price(&chart.rows[0]["actual_cost"]).is_none());
        assert_eq!(price(&chart.rows[2]["actual_cost"]).unwrap().points(), 0.);
        assert_eq!(Timeline::new(&rows[..1], 7).rows.len(), 1);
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
            let chart = Timeline::new(&source, 7);
            assert_eq!(chart.rows, [&source[0], &source[1]]);
            assert!(chart.first.is_none());
            assert_eq!(chart.gaps, 0);
        }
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
