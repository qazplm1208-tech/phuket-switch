use super::{array, s};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(super) fn success(row: &Value) -> bool {
    row["statusCode"]
        .as_u64()
        .is_some_and(|v| (200..300).contains(&v))
        && (row["error"].is_null() || row["error"] == "")
        && (row["outcome"].is_null() || row["outcome"] == "completed")
}

pub(super) fn cancelled(row: &Value) -> bool {
    row["outcome"] == "cancelled" || row["statusCode"] == 499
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
    if row["attempts"] == 0 {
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
    count: usize,
    completed: usize,
    cancelled: usize,
    streams: usize,
    interrupted: usize,
    tokens: Vec<u64>,
    input: u128,
    read: u128,
}

impl Group {
    fn add(&mut self, row: &Value) {
        if cancelled(row) {
            self.cancelled += 1;
            return;
        }
        if row["attempts"] == 0 {
            return;
        }
        self.count += 1;
        let truncated = row["outcome"] == "truncated";
        if row["streaming"] == true || row["transport"] == "websocket" || truncated {
            self.streams += 1;
            self.interrupted += usize::from(truncated || row["streamInterrupted"] == true);
        }
        if !success(row) {
            return;
        }
        self.completed += 1;
        if let Some(ms) = row["firstTokenMs"].as_u64() {
            self.tokens.push(ms);
        }
        // 未报告缓存与报告零命中不同。只按可核实的 token 数加权，不能平均每行百分比。
        if let (Some(input), Some(cached)) =
            (row["inputTokens"].as_u64(), row["cachedTokens"].as_u64())
            && input > 0
            && cached <= input
        {
            self.input += u128::from(input);
            self.read += u128::from(cached);
        }
    }

    fn finish(self) -> Value {
        let ratio = |a: usize, b: usize| (b > 0).then(|| 100.0 * a as f64 / b as f64);
        let count = self.tokens.len();
        let first = median(self.tokens).map(|v| v.round() as u64);
        json!({
            "key":self.key,"name":self.name,"grouped":self.grouped,"count":self.count,"completed":self.completed,
            "successPct":ratio(self.completed,self.count),"firstToken":first,"firstTokenCount":count,
            "streams":self.streams,"interrupted":self.interrupted,"interruptionPct":ratio(self.interrupted,self.streams),
            "cachePct":(self.input>0).then(||self.read as f64*100.0/self.input as f64),"cancelled":self.cancelled,
        })
    }
}

/// 按请求最终使用的官网分组或独立供应商统计。数据量相同时按最新日志中的出现顺序返回。
pub fn health(rows: &[Value]) -> Value {
    let mut slots = HashMap::new();
    let mut groups = Vec::<Group>::new();
    for row in rows {
        if row["inference"] == false || row["outcome"] == "not_sent" {
            continue;
        }
        let group = row["phuketGroupId"].as_u64().filter(|&v| v > 0);
        let key = if let Some(id) = group {
            format!("group-{id}")
        } else if !s(row, "providerId").is_empty() {
            format!("provider-{}", s(row, "providerId"))
        } else {
            continue;
        };
        let slot = *slots.entry(key.clone()).or_insert_with(|| {
            let name = [s(row, "phuketGroupName"), s(row, "providerName")]
                .into_iter()
                .find(|name| !name.is_empty())
                .unwrap_or("未命名供应商");
            groups.push(Group {
                key,
                name: crate::redact(name),
                grouped: group.is_some(),
                ..Group::default()
            });
            groups.len() - 1
        });
        groups[slot].add(row);
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.count));
    Value::Array(groups.into_iter().map(Group::finish).collect())
}

fn sum(items: &[&Value]) -> Value {
    let amount = |field: &str| -> Option<f64> {
        if items.is_empty() {
            return None;
        }
        let sum = items.iter().try_fold(0.0, |acc, item| {
            Some(acc + (item[field].as_f64()? * 1e8).round())
        })?;
        Some(sum / 1e8)
    };
    let mut seen = HashSet::new();
    let tiers = items
        .iter()
        .map(|item| tier(s(item, "billedTier")))
        .filter(|v| seen.insert(*v))
        .collect::<Vec<_>>()
        .join(" / ");
    let cache = items
        .iter()
        .all(|v| v["cacheReadCost"].is_number() && v["cacheWriteCost"].is_number());
    json!({"matched":items.len(), "actual":amount("actualCost"),
        "read":if cache {amount("cacheReadCost")} else {None},
        "write":if cache {amount("cacheWriteCost")} else {None},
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
    let (eligible, ambiguous) = (ids("eligible"), ids("ambiguous"));
    let charges: HashMap<_, _> = array(&billing["items"])
        .iter()
        .map(|v| (s(v, "logId"), v))
        .collect();
    let mut slots = HashMap::new();
    let mut groups = Vec::<(&str, &Value, usize, Vec<&Value>)>::new();
    let (mut pending, mut uncertain, mut matched) = (0usize, 0usize, Vec::new());
    for row in rows {
        let id = s(row, "id");
        if !eligible.contains(id) {
            continue;
        }
        let tag = s(row, "conversationTag");
        let slot = *slots.entry(tag).or_insert_with(|| {
            groups.push((tag, &row["createdAt"], 0, Vec::new()));
            groups.len() - 1
        });
        let group = &mut groups[slot];
        group.2 += 1;
        if let Some(&item) = charges.get(id) {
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
