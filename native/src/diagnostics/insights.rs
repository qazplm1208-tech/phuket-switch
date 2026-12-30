use super::{array, billing, s};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
#[path = "health_tests.rs"]
mod health_tests;

/// 旧版日志可能把整数保存为浮点数。文本、负数、小数和不安全的整数都不是读数。
pub(crate) fn counter(value: &Value) -> Option<u64> {
    let n = value.as_f64()?;
    (n.fract() == 0.0 && (0.0..=super::MAX_ID as f64).contains(&n)).then_some(n as u64)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Model,
    File,
    Other,
}

fn kind(row: &Value) -> Kind {
    let model = s(row, "model").trim();
    let effective = s(row, "effectiveModel").trim();
    if row["fileAction"].is_string() || [model, effective].iter().any(|v| v.starts_with("files:")) {
        return Kind::File;
    }
    // 缺推理标记的旧记录至少要有有效的模型名，不能覆盖明确的非推理标记。
    let name = if effective.is_empty() {
        model
    } else {
        effective
    };
    let inference = &row["inference"];
    if row["fileAction"].is_null()
        && (inference == true || inference.is_null() && !matches!(name, "" | "—"))
    {
        Kind::Model
    } else {
        Kind::Other
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Unsent,
    Cancelled,
    Interrupted,
    Incomplete,
    Unknown,
    Completed,
    Failed,
}

pub(crate) const CONNECT_FAILED_LOG: &str = "本机 HTTP 502：末次尝试未建立上游连接。";

/// 只解释最后一次尝试的 502，不参与终态、统计、恢复或重试判断。
#[derive(Clone, Copy)]
pub(crate) enum GatewayFailure {
    ConnectFailed,
    BeforeHeaders,
    Upstream502,
    PartialOutput,
    Response200,
}

impl GatewayFailure {
    pub(crate) fn phrase(self) -> &'static str {
        match self {
            Self::ConnectFailed => "未建立上游连接",
            Self::BeforeHeaders => "未取到响应头，送达未知",
            Self::Upstream502 => "上游返回 HTTP 502",
            Self::PartialOutput => "部分输出后中断",
            Self::Response200 => "上游 HTTP 200，响应异常",
        }
    }
}

fn unsent(row: &Value, attempts: Option<u64>) -> bool {
    row["outcome"] == "not_sent" || attempts == Some(0)
}

/// 状态列、整份报告与通道统计共享同一判定；文件虽有终态，但不是模型用量。
#[derive(Clone, Copy)]
pub(crate) struct Reading<'a> {
    pub row: &'a Value,
    pub kind: Kind,
    pub outcome: Outcome,
    pub status: Option<u64>,
    pub attempts: Option<u64>,
}

impl<'a> Reading<'a> {
    pub fn new(row: &'a Value) -> Self {
        let status = counter(&row["statusCode"]);
        let attempts = counter(&row["attempts"]);
        let state = &row["outcome"];
        let interrupted = &row["streamInterrupted"];
        let outcome = if unsent(row, attempts) {
            Outcome::Unsent
        } else if state == "cancelled" || status == Some(499) {
            Outcome::Cancelled
        } else if interrupted == true || state == "truncated" {
            Outcome::Interrupted
        } else if state == "incomplete" {
            Outcome::Incomplete
        } else if !matches!(status, Some(200..=599))
            && state != "failed"
            && (row["error"].is_null()
                || row["error"].as_str().is_some_and(|s| s.trim().is_empty()))
        {
            // 缺失、非法或仅有 1xx 时，单独的完成声明和用量都不能证明终态。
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
        };
        Self {
            row,
            kind: kind(row),
            outcome,
            status,
            attempts,
        }
    }

    pub(crate) fn gateway_failure(self) -> Option<GatewayFailure> {
        let row = self.row;
        // 新证据只认最后一次实际尝试的精确类型，不从错误、正文或前次重试推断。
        let attempts = row["attempts"].as_u64()?;
        if self.kind != Kind::Model
            || row["statusCode"].as_u64() != Some(502)
            || !(1..1_000_000_000).contains(&attempts)
            || ["streaming", "streamInterrupted"]
                .iter()
                .any(|&k| row.get(k).is_some_and(|v| !v.is_boolean()))
            || row["streamInterrupted"] == true && row["streaming"] != true
            || row
                .get("retryBlocked")
                .is_some_and(|v| !matches!(v.as_str(), Some("result" | "uncertain")))
        {
            return None;
        }
        let http = match (s(row, "transport"), s(row, "upstreamTransport")) {
            ("http" | "websocket", "http") => true,
            ("websocket", "websocket") => false,
            _ => return None,
        };
        // 字段缺省不同于显式 null、错误类型或未知枚举。原生 WS 不能证明收到了 HTTP 状态。
        let stage = match row.get("failureStage") {
            Some(v) => Some(v.as_str()?),
            None => None,
        };
        let status = match row.get("upstreamStatus") {
            Some(v) if http => Some(v.as_u64()?),
            Some(_) => return None,
            None => None,
        };
        let failed = self.outcome == Outcome::Failed && row["outcome"] == "failed";
        let interrupted = self.outcome == Outcome::Interrupted
            && matches!(row["outcome"].as_str(), Some("truncated" | "failed"));
        match (stage, status) {
            (Some(phase @ ("before_headers" | "connect_failed")), None)
                if http && failed && row["retryBlocked"] != "result" =>
            {
                // 单次尝试尚未见头，不应已有首字或用量。多次尝试则整轮指标可能属于前次。
                if attempts == 1
                    && (!row["firstTokenMs"].is_null()
                        || !row["ttftMs"].is_null()
                        || ["inputTokens", "outputTokens", "totalTokens", "cachedTokens"]
                            .iter()
                            .any(|&k| !row[k].is_null() && row[k].as_u64() != Some(0)))
                {
                    return None;
                }
                if phase == "before_headers" {
                    return Some(GatewayFailure::BeforeHeaders);
                }
                // 先核对原始字段；不能把缺证据、冲突的流标记或旧错误文案解释成建连失败。
                if row["inference"] != true
                    || row.get("retryBlocked").is_some()
                    || [
                        "observedOutput",
                        "observedToolRequest",
                        "observedUsage",
                        "transportInterrupted",
                        "terminalBeforeDisconnect",
                    ]
                    .iter()
                    .any(|&k| row.get(k).is_some_and(|v| v != false))
                {
                    return None;
                }
                Some(GatewayFailure::ConnectFailed)
            }
            (Some("upstream_status"), Some(502)) if failed => Some(GatewayFailure::Upstream502),
            // 心跳、首字节和流式参数均不能代替明确的部分输出证据。
            (Some("stream_interrupted"), None | Some(200..=203 | 206..=299))
                if interrupted
                    && row["streamInterrupted"] == true
                    && row["retryBlocked"] != "uncertain" =>
            {
                Some(GatewayFailure::PartialOutput)
            }
            // HTTP 200 也可能是错误事件、空内容或无效响应。
            (None, Some(200)) if failed || interrupted => Some(GatewayFailure::Response200),
            _ => None,
        }
    }

    fn cache_pair(self) -> Option<(u64, u64)> {
        if self.kind != Kind::Model || self.outcome != Outcome::Completed {
            return None;
        }
        let input = counter(&self.row["inputTokens"])?;
        let read = counter(&self.row["cachedTokens"])?;
        (input > 0 && read <= input).then_some((read, input))
    }
}

fn tier(tier: &str) -> &'static str {
    match tier {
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

pub(super) fn tier_trace(row: &Value) -> String {
    let client = s(row, "clientServiceTier");
    let source = if client.is_empty() {
        String::new()
    } else {
        format!("客户端 {} → ", tier(client))
    };
    if unsent(row, counter(&row["attempts"])) {
        return format!("{source}未发出");
    }
    let sent =
        row["serviceTier"]
            .as_str()
            .unwrap_or(if client.is_empty() { "" } else { "unspecified" });
    format!(
        "{source}发出 {} → 上游 {}",
        tier(sent),
        tier(s(row, "actualServiceTier"))
    )
}

pub(super) fn median(mut values: Vec<u64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let mid = values.len() / 2;
    Some((values[mid] as f64 + values[(values.len() - 1) / 2] as f64) / 2.0)
}

#[derive(Default)]
struct Group {
    key: String,
    name: String,
    grouped: bool,
    sample_index: usize,
    count: usize,
    completed: usize,
    cancelled: usize,
    unknown: usize,
    streams: usize,
    interrupted: usize,
    tokens: Vec<u64>,
    input: u128,
    read: u128,
    pairs: usize,
}

// 只保留可准确表示的 JSON 整数。极端总数用十进制文本交给桌面，不转浮点数。
fn total(n: u128) -> Value {
    if n <= super::MAX_ID as u128 {
        Value::from(n as u64)
    } else {
        Value::String(n.to_string())
    }
}

impl Group {
    fn add(&mut self, entry: Reading<'_>) {
        if entry.outcome == Outcome::Cancelled {
            self.cancelled += 1;
            return;
        }
        // 保留通道和原快照下标，但未知项不进入成功率、断流率或缓存率。
        if entry.outcome == Outcome::Unknown {
            self.unknown += 1;
            return;
        }
        self.count += 1;
        let row = entry.row;
        let interrupted = entry.outcome == Outcome::Interrupted;
        if row["streaming"] == true || row["transport"] == "websocket" || interrupted {
            self.streams += 1;
            self.interrupted += usize::from(interrupted);
        }
        if entry.outcome != Outcome::Completed {
            return;
        }
        self.completed += 1;
        if let Some(ms) = counter(&row["firstTokenMs"]) {
            self.tokens.push(ms);
        }
        // 必须成对加入分子和分母；明确零命中也算一次有效上报。
        if let Some((read, input)) = entry.cache_pair() {
            self.pairs += 1;
            self.input += u128::from(input);
            self.read += u128::from(read);
        }
    }

    fn cache_pct(&self) -> Option<f64> {
        if self.input == 0 {
            None
        } else if self.read == self.input {
            Some(100.0)
        } else {
            // 合计超过浮点精度时，相差一个词元的两数可能被舍入为相等。
            Some((self.read as f64 * 100.0 / self.input as f64).min(100.0_f64.next_down()))
        }
    }

    fn finish(self) -> Value {
        let ratio = |a: usize, b: usize| (b > 0).then(|| 100.0 * a as f64 / b as f64);
        let cache = self.cache_pct();
        let count = self.tokens.len();
        let first = median(self.tokens).map(|v| v.round() as u64);
        json!({
            "key":self.key,"name":self.name,"grouped":self.grouped,"sampleIndex":self.sample_index,
            "count":self.count,"completed":self.completed,"unknown":self.unknown,
            "successPct":ratio(self.completed,self.count),"firstToken":first,"firstTokenCount":count,
            "streams":self.streams,"interrupted":self.interrupted,"interruptionPct":ratio(self.interrupted,self.streams),
            "cachePct":cache,"cancelled":self.cancelled,"cachePairs":self.pairs,
            "cacheReadTokens":total(self.read),"cacheInputTokens":total(self.input),
        })
    }
}

// 真实编号只用来聚合，不能出现在返回的键或被误填成名称的字段里。
#[derive(Hash, PartialEq, Eq)]
enum Channel<'a> {
    Group(u64),
    Provider(&'a str),
}

fn channel_name(row: &Value, group: Option<u64>, provider: &str) -> String {
    let name = [s(row, "phuketGroupName"), s(row, "providerName")]
        .into_iter()
        .map(str::trim)
        .find(|name| !name.is_empty())
        .unwrap_or("未命名供应商");
    if name == provider
        || provider.len() >= 8 && name.contains(provider)
        || group.is_some_and(|id| {
            let digits = id.to_string();
            name == digits || digits.len() >= 8 && name.contains(&digits)
        })
        || name.len() > 2048
        || name.chars().any(char::is_control)
        || name.contains(['@', '\\'])
        || name.contains("://")
        || crate::redact(name) != name
    {
        "名称已隐藏".into()
    } else {
        name.to_owned()
    }
}

/// 按请求最终使用的官网分组或独立供应商统计。数据量相同时按最新日志中的出现顺序返回。
/// `key` 只是本次显示的代号；`sampleIndex` 是该组首条纳入统计的记录在本次输入中的零基下标。
/// 只可在同一快照中据此取得内部身份。刷新后不能按代号、名称或下标反查。
pub fn health(rows: &[Value]) -> Value {
    let mut slots = HashMap::new();
    let mut groups = Vec::<Group>::new();
    for (sample_index, row) in rows.iter().enumerate() {
        let entry = Reading::new(row);
        if entry.kind != Kind::Model || entry.outcome == Outcome::Unsent {
            continue;
        }
        let group = row["phuketGroupId"].as_u64().filter(|&v| v > 0);
        let provider = s(row, "providerId");
        let key = if let Some(id) = group {
            Channel::Group(id)
        } else if !provider.trim().is_empty() {
            Channel::Provider(provider)
        } else {
            continue;
        };
        let slot = *slots.entry(key).or_insert_with(|| {
            let index = groups.len();
            let prefix = if group.is_some() { 'G' } else { 'P' };
            groups.push(Group {
                key: format!("{prefix}{}", index + 1),
                name: channel_name(row, group, provider),
                grouped: group.is_some(),
                sample_index,
                ..Group::default()
            });
            index
        });
        groups[slot].add(entry);
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.count));
    Value::Array(groups.into_iter().map(Group::finish).collect())
}

fn sum(items: &[&Value]) -> Value {
    let amount = |field: &str| -> Option<f64> {
        if items.is_empty() {
            return None;
        }
        // 对齐页面的逐笔定点加总。单笔可保留原值；多笔合计若无法精确回读则不报近似值。
        let sum = items.iter().try_fold(0_u128, |acc, item| {
            Some(acc + u128::from(billing::units(item[field].as_f64()?)?))
        })?;
        billing::points(sum).or_else(|| match items {
            [item] => item[field].as_f64(),
            _ => None,
        })
    };
    let mut seen = HashSet::new();
    let tiers = items
        .iter()
        .map(|item| tier(s(item, "billedTier")))
        .filter(|v| seen.insert(*v))
        .collect::<Vec<_>>()
        .join(" / ");
    let actual = amount("actualCost");
    let cache = actual.and_then(|_| amount("cacheReadCost").zip(amount("cacheWriteCost")));
    json!({"matched":items.len(), "actual":actual,
        "read":cache.map(|(read, _)|read),
        "write":cache.map(|(_, write)|write),
        "tiers":if tiers.is_empty() {"—"} else {&tiers}})
}

/// 按本次代理进程生成的匿名会话标签汇总；待匹配或有歧义的请求不参与扣费合计。
pub fn conversation_costs(rows: &[Value], billing: &Value) -> Value {
    let ids = |field: &str| {
        array(&billing[field])
            .iter()
            .filter_map(Value::as_str)
            .collect::<HashSet<_>>()
    };
    let (mut eligible, mut ambiguous) = (ids("eligible"), ids("ambiguous"));
    let mut charges = HashMap::new();
    for item in array(&billing["items"]) {
        let id = s(item, "logId");
        if charges.insert(id, item).is_some() {
            ambiguous.insert(id);
        }
    }
    let mut slots = HashMap::new();
    let mut groups = Vec::<(&str, &Value, usize, Vec<&Value>)>::new();
    let (mut pending, mut uncertain, mut matched) = (0usize, 0usize, Vec::new());
    for row in rows {
        let id = s(row, "id");
        // 与行级对账相同：非模型、未发送的行不能占号；重复展示同一日志只算一笔。
        if id.is_empty() || !billing::possible_request(row) || !eligible.remove(id) {
            continue;
        }
        let tag = s(row, "conversationTag");
        let slot = *slots.entry(tag).or_insert_with(|| {
            groups.push((tag, &row["createdAt"], 0, Vec::new()));
            groups.len() - 1
        });
        let group = &mut groups[slot];
        group.2 += 1;
        if !ambiguous.contains(id)
            && let Some(&item) = charges.get(id)
        {
            matched.push(item);
            group.3.push(item);
        } else {
            pending += 1;
        }
        uncertain += usize::from(ambiguous.contains(id));
    }
    let mut result = sum(&matched);
    result["pending"] = json!(pending);
    result["uncertain"] = json!(uncertain);
    result["groups"] = Value::Array(
        groups
            .into_iter()
            .map(|(tag, time, count, items)| {
                let mut group = sum(&items);
                group["tag"] = json!(tag);
                group["time"] = time.clone();
                group["count"] = json!(count);
                group
            })
            .collect(),
    );
    result
}
