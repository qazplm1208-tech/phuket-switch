use super::{Session, fields, id_number, malformed, page, path_id, text, views};
use crate::{BASE_URL, Core, Error, Result};
use serde_json::{Value, json};
use url::Url;

fn safe_link(value: &Value) -> Option<String> {
    let raw = value.as_str()?;
    let (scheme, rest) = raw.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if !scheme.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.contains(['@', '%'])
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.port() != Some(0))
    .then(|| url.to_string())
}

fn order(row: &Value) -> Result<Value> {
    let id = if row["order_id"].is_null() {
        &row["id"]
    } else {
        &row["order_id"]
    };
    let id = views::integer(id)
        .filter(|n| *n > 0)
        .ok_or_else(malformed)?;
    let status = row["status"].as_str().ok_or_else(malformed)?;
    if !row["out_trade_no"].is_string() {
        return Err(malformed());
    }
    let mut out = views::pick(
        row,
        "out_trade_no amount pay_amount payment_type payment_mode currency qr_code expires_at created_at",
    );
    out["id"] = json!(id);
    out["order_id"] = json!(id);
    out["status"] = json!(status.to_ascii_uppercase());
    out["pay_url"] = json!(safe_link(&row["pay_url"]));
    Ok(out)
}

// 套餐和赠送阶梯在不同版本的字段不同，只移除凭据和内部字段。
fn public_details(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = json!({});
            for (name, v) in map {
                let key = name.to_ascii_lowercase();
                if [
                    "secret",
                    "password",
                    "token",
                    "cookie",
                    "authorization",
                    "credential",
                    "api_key",
                    "apikey",
                    "private",
                    "merchant_key",
                ]
                .iter()
                .any(|s| key.contains(s))
                    || matches!(key.as_str(), "key" | "request_body" | "response_body")
                {
                    continue;
                }
                out[name] = public_details(v);
            }
            out
        }
        Value::Array(items) => Value::Array(items.iter().map(public_details).collect()),
        _ => value.clone(),
    }
}

fn checkout(data: &Value) -> Result<Value> {
    let methods = data["methods"].as_object().ok_or_else(malformed)?;
    if !data["recharge_fee_rate"].is_number() {
        return Err(malformed());
    }
    let mut out = views::pick(
        data,
        "global_min global_max balance_disabled balance_recharge_multiplier recharge_fee_rate recharge_bonus_mode recharge_bonus_notice help_text alipay_force_qrcode",
    );
    for name in ["plans", "recharge_bonus_tiers"] {
        if data[name].is_array() {
            out[name] = public_details(&data[name]);
        }
    }
    out["methods"] = json!({});
    for (name, method) in methods {
        out["methods"][name] = views::pick(
            method,
            "payment_type currency fee_rate daily_limit single_min single_max",
        );
    }
    Ok(out)
}

fn query(p: &Value, orders: bool) -> Result<Value> {
    if orders {
        fields(p, &["page", "page_size", "status"])?;
    } else {
        fields(p, &["page", "page_size"])?;
    }
    let (page, size) = page(p, "page_size")?;
    let mut q = json!({"page":page,"page_size":size});
    if let Some(status) = p.get("status") {
        if !matches!(
            status.as_str(),
            Some(
                "PENDING" | "PAID" | "COMPLETED" | "FAILED" | "REFUNDED" | "CANCELLED" | "EXPIRED"
            )
        ) {
            return Err(Error::bad("订单状态无效。"));
        }
        q["status"] = status.clone();
    }
    Ok(q)
}

fn create_body(p: &Value) -> Result<Value> {
    fields(p, &["amount", "payment_type", "order_type", "plan_id"])?;
    if p["amount"].as_f64().is_none_or(|v| v <= 0.0) {
        return Err(Error::bad("充值金额必须大于零。"));
    }
    if !matches!(p["order_type"].as_str(), Some("balance" | "subscription")) {
        return Err(Error::bad("订单类型应为余额充值或订阅。"));
    }
    if let Some(id) = p.get("plan_id") {
        id_number(id)?;
    }
    let mut body = p.clone();
    body["payment_type"] = json!(text(&p["payment_type"], 512, "支付方式")?);
    body["is_mobile"] = json!(false);
    body["payment_source"] = json!("hosted_redirect");
    body["return_url"] = json!(format!("{BASE_URL}/payment/result"));
    Ok(body)
}

fn history(data: &Value) -> Result<Value> {
    if !data["items"].is_array() {
        return Err(malformed());
    }
    let mut out = views::pick(data, "total");
    out["items"] = Value::Array(
        views::rows(data, "")
            .into_iter()
            .map(|row| {
                let mut item = views::pick(
                    row,
                    "id type value status used_at created_at group_id validity_days",
                );
                if let Some(code) = row["code"].as_str() {
                    let suffix: String = if code.chars().count() > 8 {
                        code.chars()
                            .rev()
                            .take(4)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect()
                    } else {
                        String::new()
                    };
                    item["code"] = json!(format!("••••{suffix}"));
                }
                item
            })
            .collect(),
    );
    Ok(out)
}

pub(super) async fn handle(core: &Core, method: &str, path: &[&str], p: &Value) -> Result<Value> {
    match (method, path) {
        ("GET", ["payment", "checkout-info"]) => {
            fields(p, &[])?;
            checkout(
                &Session::required(core)?
                    .get("payment/checkout-info", &Value::Null)
                    .await?,
            )
        }
        ("POST", ["payment", "orders"]) => {
            let body = create_body(p)?;
            order(
                &Session::required(core)?
                    .request("POST", "payment/orders", &body, true)
                    .await?,
            )
        }
        ("GET", ["payment", "orders"]) => {
            let query = query(p, true)?;
            let data = Session::required(core)?
                .get("payment/orders/my", &query)
                .await?;
            if !data["items"].is_array() {
                return Err(malformed());
            }
            let mut out = views::pick(&data, "total page page_size pages");
            out["items"] = Value::Array(
                views::rows(&data, "")
                    .into_iter()
                    .map(order)
                    .collect::<Result<_>>()?,
            );
            Ok(out)
        }
        ("GET", ["payment", "orders", id]) => {
            fields(p, &[])?;
            let id = path_id(id)?;
            let raw = Session::required(core)?
                .get(&format!("payment/orders/{id}"), &Value::Null)
                .await?;
            let value = order(&raw)?;
            if value["order_id"] != id {
                return Err(malformed());
            }
            Ok(value)
        }
        ("POST", ["payment", "orders", id, "cancel"]) => {
            fields(p, &[])?;
            let id = path_id(id)?;
            Session::required(core)?
                .request(
                    "POST",
                    &format!("payment/orders/{id}/cancel"),
                    &Value::Null,
                    true,
                )
                .await?;
            Ok(json!({"ok":true}))
        }
        ("POST", ["payment", "orders", "verify"]) => {
            fields(p, &["out_trade_no"])?;
            let body = json!({"out_trade_no":text(&p["out_trade_no"],512,"订单编号")?});
            let result = order(
                &Session::required(core)?
                    .request("POST", "payment/orders/verify", &body, true)
                    .await?,
            )?;
            if result["out_trade_no"] != body["out_trade_no"] {
                return Err(malformed());
            }
            Ok(result)
        }
        ("POST", ["redeem"]) => {
            fields(p, &["code"])?;
            let body = json!({"code":text(&p["code"],512,"兑换码")?});
            let result = Session::required(core)?
                .request("POST", "redeem", &body, true)
                .await?;
            let mut out = json!({"ok":true});
            if result["type"].is_string() {
                out["type"] = result["type"].clone();
            }
            if result["value"].is_number() {
                out["value"] = result["value"].clone();
            }
            Ok(out)
        }
        ("GET", ["redeem", "history"]) => {
            let query = query(p, false)?;
            history(
                &Session::required(core)?
                    .get("redeem/history", &query)
                    .await?,
            )
        }
        _ => Err(Error::missing("未找到指定的支付或兑换接口。")),
    }
}
