//! 用量页的纯数据逻辑。只保留源快照的弱引用及行号，不把日志正文复制到页面状态。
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
        Self::parse(v).filter(|m| m.0 >= 0)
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

pub(super) fn total_tokens(row: &Value) -> Option<u64> {
    row["totalTokens"].as_u64().or_else(|| {
        row["inputTokens"]
            .as_u64()?
            .checked_add(row["outputTokens"].as_u64()?)
    })
}

fn counted(row: &Value) -> bool {
    row["inference"] != false
        && row["attempts"] != 0
        && row["statusCode"] != 499
        && !matches!(text(row, "outcome"), "cancelled" | "not_sent")
}

fn success(row: &Value) -> bool {
    row["statusCode"]
        .as_u64()
        .is_some_and(|code| (200..300).contains(&code))
        && (row["error"].is_null() || row["error"] == "")
        && (row["outcome"].is_null() || row["outcome"] == "completed")
}

#[derive(Default, Clone, PartialEq, Eq)]
pub(super) struct Filters {
    pub conversation: String,
    pub provider: String,
    pub model: String,
    pub wire: String,
}
impl Filters {
    fn includes(&self, row: &Value) -> bool {
        row["inference"] != false
            && (self.conversation.is_empty() || self.conversation == text(row, "conversationTag"))
            && (self.provider.is_empty() || self.provider == text(row, "providerId"))
            && (self.model.is_empty() || self.model == model(row))
            && (self.wire.is_empty() || self.wire == text(row, "upstreamTransport"))
    }
}

#[derive(Default)]
pub(super) struct Options {
    pub tags: Vec<(String, String)>,
    pub providers: Vec<(String, String)>,
    pub models: Vec<(String, String)>,
}
impl Options {
    fn collect(rows: &[Value]) -> Self {
        let mut options = Self {
            tags: vec![(String::new(), "全部会话".into())],
            providers: vec![(String::new(), "全部供应商".into())],
            models: vec![(String::new(), "全部模型".into())],
        };
        let (mut tags, mut providers, mut models) =
            (HashSet::new(), HashSet::new(), HashSet::new());
        for row in rows.iter().filter(|r| r["inference"] != false) {
            let tag = text(row, "conversationTag");
            if !tag.is_empty() && tags.insert(tag) {
                let time = text(row, "createdAt");
                let when = time.get(5..16).unwrap_or(time).replace('T', " ");
                let label = tag.chars().take(8).collect::<String>();
                options.tags.push((
                    tag.into(),
                    if when.is_empty() {
                        label
                    } else {
                        format!("{when} · {label}")
                    },
                ));
            }
            let id = text(row, "providerId");
            if !id.is_empty() && providers.insert(id) {
                let name = text(row, "providerName");
                options.providers.push((
                    id.into(),
                    if name.is_empty() {
                        "未命名供应商".into()
                    } else {
                        name.chars().take(36).collect()
                    },
                ));
            }
            let label = model(row);
            if models.insert(label) {
                options.models.push((label.into(), label.into()));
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
    paired_input: u128,
    paired_read: u128,
    latency: u128,
    latency_samples: usize,
}

fn add(slot: &mut Option<u64>, value: Option<u64>) {
    if let Some(value) = value {
        *slot = Some(slot.unwrap_or_default().saturating_add(value));
    }
}

impl Counters {
    fn observe(&mut self, row: &Value, ok: bool) {
        self.requests += 1;
        self.successful += usize::from(ok);
        let input = row["inputTokens"].as_u64();
        let read = row["cachedTokens"].as_u64();
        add(&mut self.input, input);
        add(&mut self.read, read);
        add(&mut self.output, row["outputTokens"].as_u64());
        add(&mut self.total, total_tokens(row));
        if let Some(ms) = row["latencyMs"].as_u64() {
            self.latency += u128::from(ms);
            self.latency_samples += 1;
        }
        if ok
            && let (Some(i), Some(c)) = (input, read)
            && i > 0
            && c <= i
        {
            self.paired_input += u128::from(i);
            self.paired_read += u128::from(c);
            self.cache_reports += 1;
        }
    }
    pub fn cache_rate(&self) -> Option<f64> {
        (self.paired_input > 0).then(|| 100. * self.paired_read as f64 / self.paired_input as f64)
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
            if !counted(row) {
                continue;
            }
            let ok = success(row);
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
            report.groups[group].stats.observe(row, ok);
            report.stats.observe(row, ok);
            let slot = *clients.entry(client).or_insert_with(|| {
                report.clients.push((client.to_owned(), 0));
                report.clients.len() - 1
            });
            report.clients[slot].1 += 1;
            if !ok {
                continue;
            }
            if let Some(ms) = row["latencyMs"].as_u64() {
                latency.push(ms);
            }
            if let Some(ms) = row["firstTokenMs"].as_u64() {
                firsts.push(ms);
            }
            if report.trend.len() < 20
                && numeric(&row["cacheHitRatePct"]).is_some_and(|n| (0.0..=100.).contains(&n))
            {
                report.trend.push(index);
            }
        }
        report.cold = !filter.conversation.is_empty()
            && report.trend.len() >= 3
            && report.trend.iter().take(3).all(|&i| {
                history[i]["inputTokens"]
                    .as_u64()
                    .is_some_and(|n| n >= 50_000)
                    && numeric(&history[i]["cacheHitRatePct"]).is_some_and(|pct| pct < 10.)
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
        for record in rows(&bills["items"]) {
            let id = text(record, "logId");
            let Some(slot) = index.0.get_mut(id) else {
                continue;
            };
            let Some(actual) = Money::cost(&record["actualCost"]) else {
                continue;
            };
            // 只承认一个唯一对应的金额；重复项和服务端明示的歧义均不计费。
            *slot = if matches!(slot, Entry::Pending) {
                Entry::Matched(Charge {
                    actual,
                    read: Money::cost(&record["cacheReadCost"]),
                    write: Money::cost(&record["cacheWriteCost"]),
                    tier: tier(text(record, "billedTier")),
                })
            } else {
                Entry::Ambiguous
            };
        }
        for id in rows(&bills["ambiguous"]).iter().filter_map(Value::as_str) {
            if let Some(slot) = index.0.get_mut(id) {
                *slot = Entry::Ambiguous;
            }
        }
        index
    }
    pub fn entry(&self, row: &Value) -> Option<Entry> {
        self.0.get(text(row, "id")).copied()
    }
}

#[derive(Default)]
pub(super) struct Charges {
    pub count: usize,
    pub matched: usize,
    pub ambiguous: usize,
    pub actual: Option<Money>,
    pub read: Option<Money>,
    pub write: Option<Money>,
    pub tiers: Vec<&'static str>,
}
impl Charges {
    fn observe(&mut self, entry: Entry) {
        self.count += 1;
        match entry {
            Entry::Ambiguous => self.ambiguous += 1,
            Entry::Pending => {}
            Entry::Matched(charge) => {
                self.actual = Some(self.actual.unwrap_or_default().plus(charge.actual));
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
        for &i in indices {
            let row = &rows[i];
            let Some(entry) = ledger.entry(row) else {
                continue;
            };
            let tag = text(row, "conversationTag");
            let pos = *positions.entry(tag).or_insert_with(|| {
                result.conversations.push(Conversation {
                    tag: tag.into(),
                    latest: i,
                    charges: Charges::default(),
                });
                result.conversations.len() - 1
            });
            result.summary.observe(entry);
            result.conversations[pos].charges.observe(entry);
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
