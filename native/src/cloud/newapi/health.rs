//! 新站只读会员分组快照。质量检查、请求成功率和旧站多日可用率是三种不同指标。
use super::catalog::{group_id, is_group_id};
use crate::cloud::{Session, id_number, malformed, views};
use crate::{Error, Result, redact};
use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

#[cfg(test)]
mod tests;

const QUALITY: &str = "phuket/health/quality";
const PERFORMANCE: &str = "phuket/health/performance";
const DAY: i64 = 86_400;

fn owner(session: &Session<'_>) -> Result<i64> {
    if !session.signed_in {
        return Err(Error::new(
            401,
            "LOGIN_REQUIRED",
            "请先登录再查看分组监控。",
        ));
    }
    if !session.is_newapi() {
        return Err(Error::conflict("监控与当前登录站点不符，请刷新页面。"));
    }
    session.with_current(|v| {
        id_number(&v["account"]["id"]).map_err(|_| Error::conflict("无法确认监控所属账号。"))
    })
}

fn permission(error: Error) -> Error {
    match error.status {
        403 => Error::new(403, "ACCESS_DENIED", "当前登录会话没有查看分组监控的权限。"),
        _ => error,
    }
}

pub(in crate::cloud) async fn monitors(session: &Session<'_>) -> Result<Value> {
    read(session, None).await
}

pub(in crate::cloud) async fn detail(session: &Session<'_>, id: i64) -> Result<Value> {
    if !is_group_id(id) {
        return Err(Error::conflict("监控编号与当前站点不符，请重新选择。"));
    }
    read(session, Some(id)).await
}

async fn read(session: &Session<'_>, selected: Option<i64>) -> Result<Value> {
    let account = owner(session)?;
    session.require_dashboard()?;
    let quality = session
        .panel("GET", QUALITY, &Value::Null)
        .await
        .map_err(permission)?;
    // 明细只需重新核对该账号的质量快照，不逐模型请求，也不把本机编号发给上游。
    let performance =
        if selected.is_none() && quality["groups"].as_array().is_some_and(|a| !a.is_empty()) {
            match session.panel("GET", PERFORMANCE, &Value::Null).await {
                Ok(data) => data,
                // 统计服务暂不可用时，仍可查看独立的质量检查；鉴权和会话变更绝不能降级。
                Err(e) if (500..=599).contains(&e.status) => Value::Null,
                Err(e) => return Err(permission(e)),
            }
        } else {
            Value::Null
        };
    let result = project(&quality, &performance, selected)?;
    if owner(session)? != account {
        return Err(Error::conflict("登录账号已变更，请刷新分组监控。"));
    }
    Ok(result)
}

// 统计窗口是当前小时和之前 23 个整点桶。顶层汇总和模型排行都不能归到某一组。
fn summaries(data: &Value) -> HashMap<&str, &Value> {
    let mut result = HashMap::new();
    let window = data["window_start"]
        .as_i64()
        .zip(data["window_end"].as_i64());
    if !window.is_some_and(|(start, end)| {
        start > 0 && (23 * 3600..=DAY).contains(&end.saturating_sub(start))
    }) {
        return result;
    }
    for row in data["groups"].as_array().into_iter().flatten() {
        if let Some(name) = row["group"].as_str() {
            // 重复的组名无法判断应采用哪一份汇总。
            result
                .entry(name)
                .and_modify(|v| *v = &Value::Null)
                .or_insert(&row["summary"]);
        }
    }
    result
}

#[derive(Clone, Copy)]
struct Check {
    status: &'static str,
    ms: Option<i64>,
}

const UNKNOWN: Check = Check {
    status: "unknown",
    ms: None,
};

impl Check {
    fn from_point(kind: &str, point: &Value) -> Self {
        let status = match (kind, point["verdict"].as_str()) {
            (_, Some("passed")) => "operational",
            ("answer" | "probe", Some("suspect")) | ("sub2api", Some("degraded")) => "degraded",
            (_, Some("error")) => "error",
            _ => return UNKNOWN,
        };
        Self {
            status,
            ms: point["ms"]
                .as_i64()
                .filter(|n| (1..=DAY * 1000).contains(n)),
        }
    }

    fn merge(&mut self, other: Self) {
        // 同一公开模型可能有多个来源或强度，秒级时间戳不能用数组顺序打破平局。
        if self.status != other.status {
            *self = UNKNOWN;
        } else if self.ms != other.ms {
            self.ms = None;
        }
    }
}

type Checks<'a> = BTreeMap<&'a str, BTreeMap<i64, Check>>;

fn checks(group: &Value, now: i64) -> Checks<'_> {
    let mut models = Checks::new();
    for row in group["series"].as_array().into_iter().flatten() {
        // 被动连续性变化不等于模型异常；不向界面透传来源、检测方法或内部路径。
        let Some(kind @ ("answer" | "probe" | "sub2api")) = row["kind"].as_str() else {
            continue;
        };
        let Some(model) = row["model"].as_str().filter(|&name| {
            crate::cloud::groups::valid_model(name)
                && name.trim() == name
                && !name.contains("://")
                && redact(name) == name
        }) else {
            continue;
        };
        let Some(points) = row["points"].as_array() else {
            continue;
        };
        let timestamp = |point: &Value| {
            point["ts"]
                .as_i64()
                .filter(|&ts| ts > 0 && (now - DAY..=now).contains(&ts))
        };
        let latest = points.iter().filter_map(timestamp).max();
        let uncertain = row.get("latest_uncertain").is_some_and(|v| v != false);
        for point in points {
            let Some(ts) = timestamp(point) else {
                continue;
            };
            let check = if uncertain && Some(ts) == latest {
                UNKNOWN
            } else {
                Check::from_point(kind, point)
            };
            models
                .entry(model)
                .or_default()
                .entry(ts)
                .and_modify(|previous| previous.merge(check))
                .or_insert(check);
        }
    }
    models
}

fn snapshot<'a>(data: &Value, group: &'a Value) -> (&'static str, Checks<'a>) {
    if group["enabled"] == false
        || matches!(group["state"].as_str(), Some("disabled" | "pool_disabled"))
    {
        return ("检测已停用", Checks::new());
    }
    if group["state"] == "partial" || group.get("limited").is_some_and(|v| v != false) {
        return ("检测记录不完整", Checks::new());
    }
    let now = data["as_of"]
        .as_i64()
        .filter(|&ts| ts > 0 && DateTime::from_timestamp(ts, 0).is_some());
    if data["connection"] != "ready" || group["enabled"] != true || group["state"] != "ready" {
        return ("暂无检测结果", Checks::new());
    }
    let models = now.map(|ts| checks(group, ts)).unwrap_or_default();
    let state = if models.is_empty() {
        "暂无检测记录"
    } else {
        "近 24 小时质量检测"
    };
    (state, models)
}

fn project(quality: &Value, performance: &Value, selected: Option<i64>) -> Result<Value> {
    let groups = quality["groups"].as_array().ok_or_else(malformed)?;
    let stats = summaries(performance);
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for group in groups {
        let name = group["group"].as_str().ok_or_else(malformed)?;
        if matches!(name, "" | "auto" | "all") {
            continue;
        }
        let id = group_id(name)?;
        if !seen.insert(id) {
            return Err(Error::conflict("监控分组编号冲突，请刷新分组目录。"));
        }
        if selected.is_some_and(|wanted| wanted != id) {
            continue;
        }
        let (state, checks) = snapshot(quality, group);
        let mut row = json!({"id":id,"name":name,"group_id":id,"group_name":name,"provider":state});
        let mut models: Vec<_> = checks
            .iter()
            .filter_map(|(&model, points)| {
                let (&ts, &check) = points.last_key_value()?;
                Some((ts, model, check))
            })
            .collect();
        models.sort_by_key(|&(ts, model, _)| (std::cmp::Reverse(ts), model));
        if selected.is_some() {
            row["models"] = Value::Array(models.iter().map(|&(_, model, check)| {
                json!({"model":model,"latest_status":check.status,"latest_latency_ms":check.ms})
            }).collect());
            rows.push(views::monitor_detail(&row));
            continue;
        }

        // 只展示有明确顺序的最近一次检测，不用分组成功率推断单个模型的状态。
        let primary = models.first().copied().filter(|&(ts, _, check)| {
            !models
                .iter()
                .any(|&(time, _, other)| time == ts && other.status != check.status)
        });
        let model = primary.map(|(_, name, _)| name);
        let check = primary.map(|(_, _, check)| check).unwrap_or(UNKNOWN);
        row["primary_model"] = json!(model);
        row["primary_status"] = json!(check.status);
        row["primary_latency_ms"] = json!(check.ms);
        row["extra_models"] = Value::Array(models.iter()
            .filter(|&&(_, name, _)| Some(name) != model)
            .map(|&(_, name, check)| json!({"model":name,"status":check.status,"latency_ms":check.ms}))
            .collect());
        row["timeline"] = Value::Array(
            model
                .and_then(|name| checks.get(name))
                .into_iter()
                .flat_map(|points| points.iter().skip(points.len().saturating_sub(60)))
                .filter_map(|(&ts, check)| {
                    let at =
                        DateTime::from_timestamp(ts, 0)?.to_rfc3339_opts(SecondsFormat::Secs, true);
                    Some(json!({"checked_at":at,"status":check.status,"latency_ms":check.ms}))
                })
                .collect(),
        );
        let summary = stats.get(name).copied().unwrap_or(&Value::Null);
        let state = if !models.is_empty() && check.status == "unknown" {
            "检测结果待确认"
        } else {
            state
        };
        row["newapi_health"] = json!({
            "state":state,
            "success_rate_24h":summary["success_rate"].as_f64().filter(|n| (0.0..=100.0).contains(n)),
            "avg_latency_24h_ms":summary["avg_latency_ms"].as_i64().filter(|n| *n > 0),
        });
        rows.push(row);
    }
    if selected.is_some() {
        rows.pop()
            .ok_or_else(|| Error::missing("当前监控列表中没有该分组，请刷新后重试。"))
    } else {
        Ok(Value::Array(rows))
    }
}
