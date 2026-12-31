//! 与旧版共享类型对应的白名单投影，避免把上游正文、授权字段或内部记录交给界面。
use super::{MAX_ID, malformed};
use crate::{Result, mask};
use serde_json::{Value, json};

/// 即使上游把凭据拼进名称、备注等展示字段，也不把原文返回给界面。
pub(super) fn hide_echo(value: &mut Value, secret: &str) {
    if secret.is_empty() {
        return;
    }
    match value {
        Value::String(text) if text == secret || (secret.len() >= 6 && text.contains(secret)) => {
            *text = text.replace(secret, "[已隐藏]");
        }
        Value::Array(items) => {
            for item in items {
                hide_echo(item, secret);
            }
        }
        Value::Object(map) => {
            // 新站的分组和价格用名称作对象键。意外回显也不能当成可展示的组名。
            map.retain(|k, _| k != secret && (secret.len() < 6 || !k.contains(secret)));
            for item in map.values_mut() {
                hide_echo(item, secret);
            }
        }
        _ => {}
    }
}

pub(super) fn rows<'a>(v: &'a Value, keys: &str) -> Vec<&'a Value> {
    v.as_array()
        .or_else(|| {
            keys.split_whitespace()
                .chain(["items", "list", "data"])
                .find_map(|k| v[k].as_array())
        })
        .into_iter()
        .flatten()
        .filter(|row| row.is_object())
        .collect()
}

pub(super) fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}

pub(super) fn integer(v: &Value) -> Option<i64> {
    number(v)
        .filter(|n| n.fract() == 0.0 && n.abs() <= MAX_ID as f64)
        .map(|n| n as i64)
}

pub(super) fn numeric(v: &Value) -> Option<Value> {
    if let Some(n) = integer(v) {
        Some(json!(n))
    } else {
        number(v).map(|n| json!(n))
    }
}

pub(super) fn pick(row: &Value, keys: &str) -> Value {
    let mut value = json!({});
    extend(&mut value, row, keys);
    value
}

pub(super) fn extend(out: &mut Value, row: &Value, keys: &str) {
    for key in keys.split_whitespace() {
        let Some(value) = row.get(key) else { continue };
        out[key] = match value {
            Value::Object(map)
                if matches!(key, "video_prices" | "reasoning_effort_multipliers") =>
            {
                let mut rates = json!({});
                for (name, n) in map {
                    if n.is_number() {
                        rates[name] = n.clone();
                    }
                }
                rates
            }
            Value::Array(values) if key == "allowed_groups" => Value::Array(
                values
                    .iter()
                    .filter_map(integer)
                    .filter(|n| *n > 0)
                    .map(Value::from)
                    .collect(),
            ),
            Value::Array(values)
                if matches!(
                    key,
                    "ip_whitelist" | "ip_blacklist" | "allowed_models" | "denied_models"
                ) =>
            {
                Value::Array(values.iter().filter(|v| v.is_string()).cloned().collect())
            }
            Value::Object(_) | Value::Array(_) => continue,
            _ => value.clone(),
        };
    }
}

pub(super) fn account(row: &Value) -> Option<Value> {
    let email = row["email"].as_str().unwrap_or_default().trim();
    let username = row["username"].as_str().unwrap_or_default().trim();
    if email.is_empty() && username.is_empty() {
        return None;
    }
    let balance = ["balance", "credits", "quota", "remain_quota"]
        .iter()
        .find_map(|key| numeric(&row[*key]))
        .unwrap_or(json!(0));
    let mut out = json!({"id":integer(&row["id"]).unwrap_or_default(),"email":email,"username":username,
        "role":"","status":"","balance":balance,"frozen_balance":0,"total_recharged":0,
        "concurrency":0,"rpm_limit":0,"allowed_groups":null,"created_at":""});
    extend(
        &mut out,
        row,
        "role status frozen_balance total_recharged concurrency rpm_limit allowed_groups avatar_url last_active_at created_at",
    );
    Some(out)
}

fn access(v: &Value) -> Value {
    if !v.is_object() {
        return Value::Null;
    }
    let mut out = json!({"allowed":v["allowed"] == true,"reason":"","model_restrictions":false,
        "allowed_models":null,"denied_models":null});
    extend(
        &mut out,
        v,
        "reason model_restrictions allowed_models denied_models",
    );
    out
}

const PRICES: &str = "input_price output_price cache_write_price cache_write_1h_price cache_write_12h_price cache_read_price";

fn pricing(v: &Value, official: bool) -> Value {
    if !v.is_object() {
        return Value::Null;
    }
    let mut out = pick(v, PRICES);
    if !official {
        extend(
            &mut out,
            v,
            "billing_mode image_input_price image_output_price per_request_price reasoning_effort_multipliers",
        );
    }
    if !official || v["intervals"].is_array() {
        out["intervals"] = Value::Array(rows(&v["intervals"], "").into_iter().map(|i| {
            let mut item = pick(i, PRICES);
            extend(&mut item, i, "min_tokens max_tokens tier_label input_multiplier output_multiplier cache_write_multiplier cache_read_multiplier per_request_price");
            item
        }).collect());
    }
    out
}

pub(super) fn group_model(v: &Value) -> Value {
    let mut out = pick(v, "name platform long_context_basis video_prices");
    out["operating_access"] = access(&v["operating_access"]);
    out["pricing"] = pricing(&v["pricing"], false);
    out["official_pricing"] = pricing(&v["official_pricing"], true);
    out
}

pub(super) fn metadata(row: &Value) -> Value {
    let mut out = json!({"id":integer(&row["id"]),"name":row["name"].as_str().unwrap_or_default().trim(),
        "platform":"","description":"","status":"unknown","is_exclusive":false,"rate_multiplier":1});
    extend(
        &mut out,
        row,
        "platform description status is_exclusive claude_code_only rate_multiplier standard_rate_multiplier",
    );
    if let Some(value) = row.get("operating_access") {
        out["operating_access"] = access(value);
    }
    if let Some(value) = row.get("pricing_offer") {
        out["pricing_offer"] = if value.is_object() {
            pick(
                value,
                "group_id group_name standard_rate sale_rate enabled starts_at ends_at revision server_time",
            )
        } else {
            Value::Null
        };
    }
    out
}

pub(super) fn key_view(v: &Value, usage: Option<&Value>) -> Value {
    let mut out = pick(
        v,
        "id user_id name managed_trial group_id status ip_whitelist ip_blacklist last_used_at last_used_ip current_concurrency quota quota_used expires_at rate_limit_5h rate_limit_1d rate_limit_7d usage_5h usage_1d usage_7d window_5h_start window_1d_start window_7d_start reset_5h_at reset_1d_at reset_7d_at created_at updated_at today_actual_cost total_actual_cost",
    );
    for key in ["id", "user_id", "group_id"] {
        if let Some(n) = integer(&v[key]) {
            out[key] = json!(n);
        }
    }
    if let Some(group) = v.get("group") {
        out["group"] = if group.is_object() {
            metadata(group)
        } else {
            Value::Null
        };
    }
    if let Some(usage) = usage {
        extend(&mut out, usage, "today_actual_cost total_actual_cost");
    }
    let display = v["key_display"].as_str().unwrap_or_default();
    let masked = if let Some(raw) = v["key"].as_str().filter(|s| !s.is_empty()) {
        hide_echo(&mut out, raw);
        mask(raw)
    } else if display.len() <= 32
        && (display.contains("...") || display.contains("***") || display.contains('…'))
    {
        display.to_owned()
    } else {
        hide_echo(&mut out, display);
        mask(display)
    };
    out["key_display"] = json!(if masked.is_empty() { "****" } else { &masked });
    out
}

pub(super) fn key_costs(v: &Value) -> Vec<Value> {
    let source = ["usage", "usages"]
        .iter()
        .find_map(|k| v.get(*k).filter(|v| !v.is_null()))
        .unwrap_or(v);
    let list = rows(source, "api_keys stats");
    let project = |row: &Value, id: Option<i64>| {
        let mut out = pick(row, "today_actual_cost total_actual_cost");
        out["api_key_id"] = json!(integer(&row["api_key_id"]).or(id));
        out
    };
    if !list.is_empty() {
        return list.into_iter().map(|row| project(row, None)).collect();
    }
    source
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| {
            let id = k.parse::<i64>().ok()?;
            (v.is_object() && id > 0).then(|| project(v, Some(id)))
        })
        .collect()
}

pub(super) fn snapshot(row: &Value) -> Result<Value> {
    if !row.is_object() {
        return Err(malformed());
    }
    let first = |fields: &[&Value]| fields.iter().find_map(|v| numeric(v));
    let plan = if row["subscription"].is_object() {
        &row["subscription"]
    } else {
        &row["plan"]
    };
    let plan_name = [
        &row["planName"],
        &row["plan_name"],
        &plan["plan_name"],
        &plan["name"],
        &row["plan"],
    ]
    .iter()
    .find_map(|v| v.as_str());
    let mut out = json!({"balance":numeric(&row["balance"]),
        "remaining":first(&[&row["remaining"],&row["remaining_quota"],&row["balance"]]),
        "unit":row["unit"].as_str().unwrap_or("USD"),"planName":plan_name});
    let usage = if row["usage"].is_object() {
        &row["usage"]
    } else {
        &row["stats"]
    };
    for period in ["today", "total"] {
        let source = if usage[period].is_object() {
            &usage[period]
        } else {
            &row[period]
        };
        for (name, suffix) in [
            ("requests", "Requests"),
            ("tokens", "Tokens"),
            ("actual_cost", "ActualCost"),
        ] {
            let key = format!("{period}{suffix}");
            let value = first(&[
                &source[name],
                &source[format!("total_{name}")],
                &row[format!("{period}_{name}")],
                &row[&key],
            ]);
            out[key] = json!(value);
        }
    }
    Ok(out)
}

pub(super) fn project_rows(row: &Value, keys: &str, fields: &str) -> Value {
    Value::Array(
        rows(row, keys)
            .into_iter()
            .map(|v| pick(v, fields))
            .collect(),
    )
}

const MONITOR: &str = "id name provider group_id group_name";

pub(super) fn monitors(v: &Value) -> Value {
    Value::Array(rows(v,"monitors channels").into_iter().map(|row| {
        let mut out = pick(row, MONITOR);
        extend(&mut out,row,"group_rate_multiplier primary_model primary_status primary_latency_ms primary_ping_latency_ms availability_7d");
        out["extra_models"] = project_rows(&row["extra_models"], "", "model status latency_ms");
        out["timeline"] = project_rows(&row["timeline"], "", "checked_at status latency_ms ping_latency_ms");
        out
    }).collect())
}

pub(super) fn monitor_detail(v: &Value) -> Value {
    let mut out = pick(v, MONITOR);
    out["models"] = project_rows(
        &v["models"],
        "",
        "model latest_status latest_latency_ms availability_7d availability_15d availability_30d avg_latency_7d_ms",
    );
    out
}
