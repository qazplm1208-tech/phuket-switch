//! 用量页的纯数据逻辑。只保留源快照的弱引用及行号，不把日志正文复制到页面状态。
use super::labels;
use serde_json::Value;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fmt,
    sync::{Arc, Weak},
};

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub(super) fn numeric(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}

/// 与网站实扣口径一致：逐笔转换成亿分之一点，再进行整数加总。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Money(i128);

impl Money {
    fn parse(v: &Value) -> Option<Self> {
        let units = (numeric(v)? * 100_000_000.).round();
        (units.abs() < 1e30).then_some(Self(units as i128))
    }
    fn cost(v: &Value) -> Option<Self> {
        let value = v.as_f64()?;
        if value < 0. || (value * 100_000_000.).round() > MAX_COUNTER {
            return None;
        }
        Self::parse(v)
    }
    fn plus(self, other: Self) -> Self {
        Self(self.0.saturating_add(other.0))
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let magnitude = self.0.unsigned_abs();
        let mut decimals = format!("{:08}", magnitude % 100_000_000);
        while decimals.len() > 2 && decimals.ends_with('0') {
            decimals.pop();
        }
        write!(
            f,
            "{}{}.{decimals}",
            if self.0 < 0 { "-" } else { "" },
            magnitude / 100_000_000
        )
    }
}

pub(super) fn amount(v: Option<Money>) -> String {
    v.map(|v| v.to_string()).unwrap_or_else(|| "—".into())
}
pub(super) fn money(v: &Value) -> String {
    amount(Money::parse(v))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Period {
    Day,
    #[default]
    Week,
    Month,
}
impl Period {
    pub fn days(self) -> u64 {
        match self {
            Self::Day => 1,
            Self::Week => 7,
            Self::Month => 30,
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Self::Day => "今天",
            Self::Week => "近 7 天",
            Self::Month => "近 30 天",
        }
    }
}

#[derive(Default)]
pub(super) struct AccountCosts {
    pub today: Option<Money>,
    pub total: Option<Money>,
    pub fallback: bool,
}

impl AccountCosts {
    pub fn from_dashboard(dashboard: &Value) -> Self {
        let stats = &dashboard["stats"];
        let mut fallback = false;
        let mut charge = |k: &str| {
            Money::cost(&stats[k]).or_else(|| {
                let sum = rows(&dashboard["keyUsageFallback"])
                    .iter()
                    .filter_map(|key| Money::cost(&key[k]))
                    .reduce(Money::plus);
                fallback |= sum.is_some();
                sum
            })
        };
        Self {
            today: charge("today_actual_cost"),
            total: charge("total_actual_cost"),
            fallback,
        }
    }
}

fn number_id(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|id| *id > 0)
}

/// 账单、密钥名称分别按源快照缓存。只保留显示名，不复制密钥记录或用户信息。
#[derive(Default)]
pub(super) struct OnlineCache {
    usage: Option<Weak<Value>>,
    keys: Option<Weak<Value>>,
    pub costs: AccountCosts,
    pub model_order: Vec<usize>,
    names: HashMap<u64, String>,
}

fn changed(previous: &mut Option<Weak<Value>>, next: Option<&Arc<Value>>) -> bool {
    let next = next.filter(|v| !v.is_null());
    match (previous.as_ref(), next) {
        (None, None) => false,
        (Some(old), Some(current)) if old.ptr_eq(&Arc::downgrade(current)) => false,
        _ => {
            *previous = next.map(Arc::downgrade);
            true
        }
    }
}

impl OnlineCache {
    pub fn update(&mut self, usage: &Arc<Value>, keys: &Arc<Value>) {
        if changed(&mut self.usage, Some(usage)) {
            let dashboard = &usage["dashboard"];
            self.costs = AccountCosts::from_dashboard(dashboard);
            let list = rows(&dashboard["models"]);
            self.model_order = (0..list.len()).collect();
            self.model_order
                .sort_by_cached_key(|&i| Reverse(Money::cost(&list[i]["actual_cost"])));
        }
        if changed(&mut self.keys, Some(keys)) {
            self.names.clear();
            for key in rows(&keys["items"]) {
                let name = text(key, "name").trim();
                if key["status"] == "active"
                    && !name.is_empty()
                    && let Some(id) = number_id(&key["id"])
                {
                    self.names.insert(id, name.to_owned());
                }
            }
        }
    }
    pub fn key_label(&self, raw: &Value) -> String {
        match number_id(raw) {
            Some(id) => self
                .names
                .get(&id)
                .cloned()
                .unwrap_or_else(|| format!("#{id}")),
            None => "—".into(),
        }
    }
}

pub(super) fn model(row: &Value) -> &str {
    [text(row, "effectiveModel"), text(row, "model")]
        .into_iter()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or("—")
}

// 1.x 与原生版使用相同的非负安全整数范围，异常读数不能被截成零。
const MAX_COUNTER: f64 = 9_007_199_254_740_991.;
pub(super) const UNASSIGNED: &str = "__unassigned__";
pub(in crate::ui) fn counter(value: &Value) -> Option<u64> {
    let n = value.as_f64()?;
    (n.fract() == 0. && (0.0..=MAX_COUNTER).contains(&n)).then_some(n as u64)
}

pub(in crate::ui) fn total_tokens(row: &Value) -> Option<u64> {
    let input = counter(&row["inputTokens"]);
    let output = counter(&row["outputTokens"]);
    let sum = input.unwrap_or_default() + output.unwrap_or_default();
    counter(&row["totalTokens"])
        .filter(|&v| v >= sum)
        .or_else(|| {
            (input.is_some() && output.is_some() && sum <= MAX_COUNTER as u64).then_some(sum)
        })
}

pub(in crate::ui) fn file_request(row: &Value) -> bool {
    row["fileAction"].is_string()
        || ["model", "effectiveModel"]
            .iter()
            .any(|key| text(row, key).trim_start().starts_with("files:"))
}

pub(in crate::ui) fn model_request(row: &Value) -> bool {
    // 老日志可能还没有 inference。缺标记时至少要有模型名，明确标为非推理的记录不能回退。
    (row["inference"] == true || row["inference"].is_null() && model(row) != "—")
        && row["fileAction"].is_null()
        && !file_request(row)
}
pub(in crate::ui) fn conversation(row: &Value) -> &str {
    // 匿名请求即便从旧共享缓存键得到过标记，也不能据此认定属于同一会话。
    if row["nativeCache"]["continuity"] == "anonymous"
        || row["nativeCache"]["diagnostic"] == "anonymous"
    {
        ""
    } else {
        text(row, "conversationTag").trim()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Outcome {
    Unsent,
    Cancelled,
    Completed,
    Incomplete,
    Interrupted,
    Unknown,
    Failed,
}
impl Outcome {
    pub(in crate::ui) fn label(self) -> &'static str {
        match self {
            Self::Unsent => "未发送",
            Self::Cancelled => "已取消",
            Self::Completed => "完成",
            Self::Incomplete => "未完成",
            Self::Interrupted => "流中断",
            Self::Unknown => "结果未知",
            Self::Failed => "失败",
        }
    }
}

// 与内核 Reading::new 保持同一优先级；两端用同一组合成记录交叉验证。
pub(in crate::ui) fn outcome(row: &Value) -> Outcome {
    let status = counter(&row["statusCode"]);
    let attempts = counter(&row["attempts"]);
    let state = &row["outcome"];
    let interrupted = &row["streamInterrupted"];
    if state == "not_sent" || attempts == Some(0) {
        Outcome::Unsent
    } else if state == "cancelled" || status == Some(499) {
        Outcome::Cancelled
    } else if interrupted == true || state == "truncated" {
        Outcome::Interrupted
    } else if state == "incomplete" {
        Outcome::Incomplete
    } else if !matches!(status, Some(200..=599))
        && state != "failed"
        && (row["error"].is_null() || row["error"].as_str().is_some_and(|s| s.trim().is_empty()))
    {
        Outcome::Unknown
    } else if matches!(status, Some(200..=299))
        && (row["error"].is_null() || row["error"] == "")
        && (interrupted.is_null() || interrupted == false)
        && (row["attempts"].is_null() || attempts.is_some())
        && (state.is_null() || state == "completed")
    {
        Outcome::Completed
    } else {
        Outcome::Failed
    }
}

// 配对资格与无读数原因同源。缺失、无效、真实 0 不能互相替代。
pub(in crate::ui) fn cache_reading(row: &Value) -> Result<(u64, u64), &'static str> {
    if !model_request(row) {
        return Err("非模型请求，不计入缓存配对");
    }
    match outcome(row) {
        Outcome::Unknown => return Err("缺少可靠终态，不计入成功率或缓存配对"),
        Outcome::Unsent => return Err("请求未发送，不计入缓存配对"),
        Outcome::Cancelled => return Err("请求已取消，不计入缓存配对"),
        Outcome::Interrupted | Outcome::Incomplete => return Err("请求未完成，不计入缓存配对"),
        Outcome::Failed => return Err("请求失败，不计入缓存配对"),
        Outcome::Completed => {}
    }
    let (input, read) = (&row["inputTokens"], &row["cachedTokens"]);
    if input.is_null() {
        return Err(if read.is_null() {
            "未上报输入量和缓存读取量"
        } else {
            "未上报输入量"
        });
    }
    let input = counter(input).ok_or("输入量无效")?;
    if input == 0 {
        return Err("输入为 0，无法计算命中率");
    }
    if read.is_null() {
        return Err("未上报缓存读取量");
    }
    let read = counter(read).ok_or("缓存读取量无效")?;
    if read > input {
        return Err("缓存读取量超过输入量");
    }
    Ok((read, input))
}
pub(in crate::ui) fn cache_pair(row: &Value) -> Option<(u64, u64)> {
    cache_reading(row).ok()
}
fn rounded_rate(read: u128, input: u128) -> Option<f64> {
    (input > 0 && read <= input).then(|| ((read * 10_000 + input / 2) / input) as f64 / 100.)
}
fn rate_label(rate: Option<f64>, read: u128, input: u128) -> String {
    // 是否真的未读或全中以原始整数为准，不从四舍五入后的百分比反推。
    match rate {
        None => "—".into(),
        Some(0.) if read > 0 => "<0.01%".into(),
        Some(100.) if read < input => ">99.99%".into(),
        Some(rate) => format!("{rate}%"),
    }
}
pub(super) fn cache_label(row: &Value) -> String {
    pair_label(cache_pair(row))
}
pub(in crate::ui) fn pair_label(pair: Option<(u64, u64)>) -> String {
    pair.map_or_else(
        || "—".into(),
        |(read, input)| {
            rate_label(
                rounded_rate(read.into(), input.into()),
                read.into(),
                input.into(),
            )
        },
    )
}

#[derive(Default, Clone, PartialEq, Eq)]
pub(super) struct Filters {
    pub conversation: String,
    pub provider: String,
    pub model: String,
    pub wire: String,
}
impl Filters {
    pub(super) fn includes(&self, row: &Value) -> bool {
        model_request(row)
            && (self.conversation.is_empty()
                || if self.conversation == UNASSIGNED {
                    conversation(row).is_empty()
                } else {
                    self.conversation == conversation(row)
                })
            && (self.provider.is_empty() || self.provider == text(row, "providerId"))
            && (self.model.is_empty() || self.model == model(row))
            && (self.wire.is_empty() || self.wire == text(row, "upstreamTransport"))
    }
}

#[derive(Default)]
pub(super) struct Options {
    pub tags: Vec<(String, String)>,
    pub providers: Vec<(String, String)>,
    pub sources: labels::Sources,
    pub models: Vec<(String, String)>,
}
impl Options {
    fn collect(rows: &[Value]) -> Self {
        let mut options = Self {
            tags: vec![(String::new(), "全部会话".into())],
            providers: vec![(String::new(), "全部供应商".into())],
            sources: labels::Sources::collect(rows),
            models: vec![(String::new(), "全部模型".into())],
        };
        let (mut tags, mut providers, mut models) =
            (HashSet::new(), HashSet::new(), HashSet::new());
        for row in rows.iter().filter(|r| model_request(r)) {
            let tag = conversation(row);
            if tag.is_empty() && tags.insert(tag) {
                options
                    .tags
                    .push((UNASSIGNED.into(), "未归属（含匿名）".into()));
            } else if !tag.is_empty() && tags.insert(tag) {
                options
                    .tags
                    .push((tag.into(), labels::session_option(row, tag)));
            }
            let id = text(row, "providerId");
            if !id.is_empty() && providers.insert(id) {
                options
                    .providers
                    .push((id.into(), options.sources.provider(row, 36)));
            }
            let label = model(row);
            if models.insert(label) {
                options
                    .models
                    .push((label.into(), options.sources.model(label).into()));
            }
        }
        options
    }
}

#[derive(Default)]
pub(super) struct Counters {
    pub requests: usize,
    pub successful: usize,
    pub input: Option<u64>,
    pub read: Option<u64>,
    pub output: Option<u64>,
    pub total: Option<u64>,
    pub cache_reports: usize,
    pub paired_input: u128,
    pub paired_read: u128,
    latency: u128,
    latency_samples: usize,
}

fn add(slot: &mut Option<u64>, value: Option<u64>) {
    if let Some(value) = value {
        *slot = Some(slot.unwrap_or_default().saturating_add(value));
    }
}

impl Counters {
    fn observe(&mut self, row: &Value, ok: bool, pair: Option<(u64, u64)>) {
        self.requests += 1;
        self.successful += usize::from(ok);
        if let Some(ms) = counter(&row["latencyMs"]) {
            self.latency += u128::from(ms);
            self.latency_samples += 1;
        }
        if !ok {
            return;
        }
        add(&mut self.input, counter(&row["inputTokens"]));
        add(&mut self.output, counter(&row["outputTokens"]));
        add(&mut self.total, total_tokens(row));
        if let Some((c, i)) = pair {
            add(&mut self.read, Some(c));
            self.paired_input += u128::from(i);
            self.paired_read += u128::from(c);
            self.cache_reports += 1;
        }
    }
    pub fn cache_rate(&self) -> Option<f64> {
        rounded_rate(self.paired_read, self.paired_input)
    }
    pub fn cache_label(&self) -> String {
        rate_label(self.cache_rate(), self.paired_read, self.paired_input)
    }
    pub fn average(&self) -> Option<f64> {
        (self.latency_samples > 0).then(|| self.latency as f64 / self.latency_samples as f64)
    }
}

pub(super) struct ModelGroup {
    pub model: String,
    pub client: String,
    pub stats: Counters,
}

#[derive(Default)]
pub(super) struct Report {
    pub indices: Vec<usize>,
    pub cancelled: usize,
    pub unsent: usize,
    pub unknown: usize,
    pub stats: Counters,
    pub groups: Vec<ModelGroup>,
    pub clients: Vec<(String, usize)>,
    pub trend: Vec<usize>,
    pub cold: bool,
    pub median_latency: Option<f64>,
    pub median_first: Option<f64>,
    pub average_first: Option<f64>,
}

fn median(values: &mut [u64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    Some((values[values.len() / 2] as f64 + values[(values.len() - 1) / 2] as f64) / 2.)
}
impl Report {
    fn build(history: &[Value], filter: &Filters) -> Self {
        let mut report = Self::default();
        let (mut groups, mut clients) = (HashMap::new(), HashMap::new());
        let (mut latency, mut firsts) = (Vec::new(), Vec::new());
        for (index, row) in history
            .iter()
            .enumerate()
            .filter(|(_, v)| filter.includes(v))
        {
            report.indices.push(index);
            let ok = match outcome(row) {
                Outcome::Cancelled => {
                    report.cancelled += 1;
                    continue;
                }
                Outcome::Unsent => {
                    report.unsent += 1;
                    continue;
                }
                Outcome::Unknown => {
                    // 仍在筛选结果、明细和账单核对内，但不进入任何已知终态统计。
                    report.unknown += 1;
                    continue;
                }
                Outcome::Completed => true,
                _ => false,
            };
            let pair = cache_pair(row);
            let client = text(row, "appType");
            let name = model(row);
            let group = *groups.entry((name, client)).or_insert_with(|| {
                report.groups.push(ModelGroup {
                    model: name.into(),
                    client: client.into(),
                    stats: Default::default(),
                });
                report.groups.len() - 1
            });
            report.groups[group].stats.observe(row, ok, pair);
            report.stats.observe(row, ok, pair);
            let slot = *clients.entry(client).or_insert_with(|| {
                report.clients.push((client.to_owned(), 0));
                report.clients.len() - 1
            });
            report.clients[slot].1 += 1;
            if !ok {
                continue;
            }
            if let Some(ms) = counter(&row["latencyMs"]) {
                latency.push(ms);
            }
            if let Some(ms) = counter(&row["firstTokenMs"]) {
                firsts.push(ms);
            }
            if report.trend.len() < 20 && pair.is_some() {
                report.trend.push(index);
            }
        }
        report.cold = !filter.conversation.is_empty()
            && filter.conversation != UNASSIGNED
            && report.trend.len() >= 3
            && report.trend.iter().take(3).all(|&i| {
                cache_pair(&history[i])
                    .is_some_and(|(read, input)| input >= 50_000 && read * 10 < input)
            });
        report.trend.reverse();
        report.median_latency = median(&mut latency);
        report.median_first = median(&mut firsts);
        report.average_first = (!firsts.is_empty())
            .then(|| firsts.iter().map(|n| *n as f64).sum::<f64>() / firsts.len() as f64);
        report.groups.sort_by_key(|g| Reverse(g.stats.requests));
        report.clients.sort_by_key(|v| Reverse(v.1));
        report
    }
}

fn tier(raw: &str) -> &'static str {
    match raw {
        "standard" | "default" => "标准",
        "priority" | "fast" => "Fast",
        "ultrafast" => "UltraFast",
        "auto" => "自动",
        "flex" => "Flex",
        "unspecified" => "未指定",
        "other" => "其他",
        _ => "未知",
    }
}

#[derive(Clone, Copy)]
pub(super) struct Charge {
    pub actual: Money,
    pub read: Option<Money>,
    pub write: Option<Money>,
    pub tier: &'static str,
}

#[derive(Clone, Copy)]
pub(super) enum Entry {
    Pending,
    Ambiguous,
    Matched(Charge),
}

#[derive(Default)]
pub(super) struct Ledger(HashMap<String, Entry>);

impl Ledger {
    fn index(bills: &Value) -> Self {
        let mut index = Self::default();
        for id in rows(&bills["eligible"])
            .iter()
            .filter_map(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            index.0.insert(id.into(), Entry::Pending);
        }
        let mut seen = HashSet::new();
        for record in rows(&bills["items"]) {
            let id = text(record, "logId");
            let Some(slot) = index.0.get_mut(id) else {
                continue;
            };
            if !seen.insert(id) {
                *slot = Entry::Ambiguous;
                continue;
            }
            let Some(actual) = Money::cost(&record["actualCost"]) else {
                continue;
            };
            let (read, write) = match (
                Money::cost(&record["cacheReadCost"]),
                Money::cost(&record["cacheWriteCost"]),
            ) {
                (Some(r), Some(w)) if r.plus(w) <= actual => (Some(r), Some(w)),
                _ => (None, None),
            };
            *slot = Entry::Matched(Charge {
                actual,
                read,
                write,
                tier: tier(text(record, "billedTier")),
            });
        }
        for id in rows(&bills["ambiguous"]).iter().filter_map(Value::as_str) {
            if let Some(slot) = index.0.get_mut(id) {
                *slot = Entry::Ambiguous;
            }
        }
        index
    }
    pub fn entry(&self, row: &Value) -> Option<Entry> {
        if !model_request(row) || outcome(row) == Outcome::Unsent {
            return None;
        }
        self.0.get(text(row, "id")).copied()
    }
}

#[derive(Default)]
pub(super) struct Charges {
    pub count: usize,
    pub matched: usize,
    pub ambiguous: usize,
    pub other: usize,
    pub other_cost: Money,
    pub actual: Option<Money>,
    pub read: Option<Money>,
    pub write: Option<Money>,
    pub tiers: Vec<&'static str>,
}
impl Charges {
    fn observe(&mut self, entry: Entry, completed: bool) {
        self.count += 1;
        match entry {
            Entry::Ambiguous => self.ambiguous += 1,
            Entry::Pending => {}
            Entry::Matched(charge) => {
                self.actual = Some(self.actual.unwrap_or_default().plus(charge.actual));
                if !completed {
                    self.other += 1;
                    self.other_cost = self.other_cost.plus(charge.actual);
                }
                // 只有所有已匹配费用均具备读、写两个分项，才显示分项合计。分项已在实扣内。
                if (self.matched == 0 || self.read.is_some())
                    && let (Some(read), Some(write)) = (charge.read, charge.write)
                {
                    self.read = Some(self.read.unwrap_or_default().plus(read));
                    self.write = Some(self.write.unwrap_or_default().plus(write));
                } else {
                    self.read = None;
                    self.write = None;
                }
                self.matched += 1;
                if !self.tiers.contains(&charge.tier) {
                    self.tiers.push(charge.tier);
                }
            }
        }
    }
    pub fn pending(&self) -> usize {
        self.count - self.matched
    }
    pub fn tier_names(&self) -> String {
        if self.tiers.is_empty() {
            "—".into()
        } else {
            self.tiers.join(" / ")
        }
    }
}

pub(super) struct Conversation {
    pub tag: String,
    pub latest: usize,
    pub charges: Charges,
}

#[derive(Default)]
pub(super) struct Reconciliation {
    pub summary: Charges,
    pub conversations: Vec<Conversation>,
}

impl Reconciliation {
    fn build(rows: &[Value], indices: &[usize], ledger: &Ledger) -> Self {
        let mut result = Self::default();
        let mut positions = HashMap::new();
        let mut seen = HashSet::new();
        for &i in indices {
            let row = &rows[i];
            let Some(entry) = ledger.entry(row) else {
                continue;
            };
            if !seen.insert(text(row, "id")) {
                continue;
            }
            let tag = conversation(row);
            let pos = *positions.entry(tag).or_insert_with(|| {
                result.conversations.push(Conversation {
                    tag: tag.into(),
                    latest: i,
                    charges: Charges::default(),
                });
                result.conversations.len() - 1
            });
            let completed = outcome(row) == Outcome::Completed;
            result.summary.observe(entry, completed);
            result.conversations[pos].charges.observe(entry, completed);
        }
        result
    }
}

#[derive(Default)]
pub(super) struct LocalCache {
    logs_snapshot: Option<Weak<Value>>,
    bill_snapshot: Option<Weak<Value>>,
    previous: Option<Filters>,
    dirty: bool,
    pub options: Options,
    pub report: Report,
    pub ledger: Ledger,
    pub charges: Reconciliation,
    #[cfg(test)]
    pub builds: [usize; 4],
}

impl LocalCache {
    /// 快照仅用弱引用判等；账单刷新不应重算本地分布，筛选变化也不应重建账单索引。
    pub fn observe(&mut self, logs: &Arc<Value>, bills: Option<&Arc<Value>>) {
        if changed(&mut self.logs_snapshot, Some(logs)) {
            self.options = Options::collect(rows(&logs["items"]));
            self.previous = None;
            #[cfg(test)]
            {
                self.builds[0] += 1;
            }
        }
        if changed(&mut self.bill_snapshot, bills) {
            self.ledger = bills.map(|v| Ledger::index(v)).unwrap_or_default();
            self.dirty = true;
            #[cfg(test)]
            {
                self.builds[1] += 1;
            }
        }
    }

    pub fn summarize(&mut self, logs: &Value, filter: &Filters) -> bool {
        let list = rows(&logs["items"]);
        let filtered = self.previous.as_ref() != Some(filter);
        if filtered {
            self.previous = Some(filter.clone());
            self.report = Report::build(list, filter);
            self.dirty = true;
            #[cfg(test)]
            {
                self.builds[2] += 1;
            }
        }
        if self.dirty {
            self.charges = if self.bill_snapshot.is_some() {
                Reconciliation::build(list, &self.report.indices, &self.ledger)
            } else {
                Reconciliation::default()
            };
            self.dirty = false;
            #[cfg(test)]
            {
                self.builds[3] += 1;
            }
        }
        filtered
    }
}

/// 只按内核错误标识区分取消，不用可翻译的错误消息推断操作结果。
pub(super) fn login_cancelled(status: u16, code: &str) -> bool {
    status == 499 && code == "CODEX_ACCOUNT_CANCELLED"
}

pub(super) fn page_range(page: &mut usize, total: usize, size: usize) -> std::ops::Range<usize> {
    let pages = total.div_ceil(size).max(1);
    *page = (*page).min(pages - 1);
    let start = *page * size;
    start..(start + size).min(total)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "proxy_usage_tests.rs"]
mod proxy_usage_tests;
