//! 用请求开始时间和实际供应商、分组、模型判断是否恢复，不能拿其他通道成功或探测首页代替。
use super::*;
use chrono::{DateTime, Utc};

fn time(r: &Value) -> i64 {
    DateTime::parse_from_rfc3339(s(r, "createdAt"))
        .map(|t| t.timestamp_millis())
        .unwrap_or(0)
}
fn code(r: &Value) -> i64 {
    r["statusCode"].as_i64().unwrap_or(0)
}
fn model(r: &Value) -> &str {
    first(&[s(r, "effectiveModel"), s(r, "model")])
}
fn cancelled(r: &Value) -> bool {
    code(r) == 499 || r["outcome"] == "cancelled"
}
pub(super) fn failed(r: &Value) -> bool {
    r["outcome"] != "not_sent"
        && !cancelled(r)
        && (code(r) >= 400
            || !s(r, "error").is_empty()
            || matches!(s(r, "outcome"), "failed" | "truncated"))
}
fn success(r: &Value) -> bool {
    r["inference"] != false
        && (200..300).contains(&code(r))
        && s(r, "error").is_empty()
        && (r["outcome"] == "completed"
            || (r["outcome"].is_null() && r["outputTokens"].is_number()))
}
fn same_route(a: &Value, b: &Value) -> bool {
    !s(a, "providerId").is_empty()
        && a["providerId"] == b["providerId"]
        && (a["phuketGroupId"].is_null()
            || b["phuketGroupId"].is_null()
            || a["phuketGroupId"] == b["phuketGroupId"])
        && a["appType"] == b["appType"]
        && a["protocol"] == b["protocol"]
        && !model(a).is_empty()
        && model(a) == model(b)
}
fn ws(r: &Value) -> bool {
    code(r) == 502 && r["transport"] == "websocket" && r["upstreamTransport"] == "websocket"
}
fn label(row: &Value) -> String {
    format!(
        "{} / {}",
        s(row, "appType"),
        first(&[model(row), "未记录模型"])
    )
}

pub(super) fn category(row: &Value) -> &'static str {
    let msg = s(row, "error").to_ascii_lowercase();
    if code(row) == 402
        || ["balance", "insufficient", "余额"]
            .iter()
            .any(|v| msg.contains(v))
    {
        return "余额或配额不足";
    }
    if ws(row) {
        return "WebSocket 转发失败";
    }
    match code(row) {
        400 | 422 => "请求格式、附件或模型不兼容",
        401 | 403 => "鉴权或分组权限问题",
        408 | 504 => "请求超时",
        429 => "上游限流",
        500..=599 => "上游或网络服务异常",
        _ if row["outcome"] == "truncated" => "流式回复未完整结束",
        _ => "转发错误",
    }
}

pub(super) fn finding(rows: &[Value], status: &Value) -> Option<Value> {
    let now = Utc::now().timestamp_millis();
    let recent = |r: &Value| now.saturating_sub(time(r)) <= 30 * 60 * 1000;
    let used = rows
        .iter()
        .filter(|row| row["outcome"] != "not_sent")
        .count();
    if used == 0 {
        return None;
    }
    let mut errors: Vec<_> = rows.iter().filter(|r| failed(r)).collect();
    errors.sort_by_key(|r| std::cmp::Reverse(time(r)));
    let cancelled = rows.iter().filter(|r| cancelled(r)).count();
    let note = if cancelled == 0 {
        String::new()
    } else {
        format!("另有 {cancelled} 次客户端取消或断开，未计为上游故障。")
    };
    let successes: Vec<_> = rows.iter().filter(|r| success(r)).collect();
    let pending: Vec<_> = errors
        .iter()
        .copied()
        .filter(|r| {
            recent(r)
                && !successes
                    .iter()
                    .any(|ok| same_route(ok, r) && time(ok) > time(r))
        })
        .collect();
    let enabled = status["settings"]["openaiWebSocket"] == true;
    let recommend = |r: &Value| {
        enabled
            && status["running"] == true
            && status["takeover"]["codex"] == true
            && r["appType"] == "codex"
    };
    if enabled && pending.is_empty() {
        let fallback = errors
            .iter()
            .copied()
            .filter(|r| ws(r))
            .chain(successes.iter().copied().filter(|r| {
                r["transport"] == "websocket"
                    && r["upstreamTransport"] == "http"
                    && s(r, "fallbackReason").starts_with("ws_")
            }))
            .filter(|r| {
                recent(r)
                    && !successes.iter().any(|ok| {
                        same_route(ok, r)
                            && ok["upstreamTransport"] == "websocket"
                            && time(ok) > time(r)
                    })
            })
            .max_by_key(|r| time(r));
        if let Some(r) = fallback {
            let mut out = json!({"id":"recent-proxy-fallback","severity":"warn","title":"HTTP 已回复，WS 恢复情况待确认",
                "detail":format!("{} 已通过 HTTP 完成请求。尚未看到该通道后续的 WS → WS 成功记录。{note}",label(r))});
            if recommend(r) {
                out["recommendedAction"] = json!("switch_to_http");
            }
            return Some(out);
        }
    }
    if errors.is_empty() {
        return Some(
            json!({"id":"recent-proxy-ok","severity":"ok","title":format!("近 {used} 条记录未发现转发错误"),
            "detail":if note.is_empty(){"未发现异常报错。"}else{&note}}),
        );
    }
    let Some(&latest) = pending.first() else {
        let text = if errors.iter().any(|r| recent(r)) {
            "近期失败的同一供应商和模型之后已有成功请求。"
        } else {
            "这些失败已超过 30 分钟，不能代表当前状态。"
        };
        return Some(
            json!({"id":"recent-proxy-history","severity":"ok","title":format!("有 {} 条历史错误",errors.len()),"detail":format!("{text}{note}")}),
        );
    };
    let mut counts = Vec::<(i64, usize)>::new();
    for r in &pending {
        if let Some((_, n)) = counts.iter_mut().find(|(c, _)| *c == code(r)) {
            *n += 1;
        } else {
            counts.push((code(r), 1));
        }
    }
    let breakdown = counts
        .iter()
        .map(|(c, n)| format!("{c} × {n}"))
        .collect::<Vec<_>>()
        .join("、");
    let mut out = json!({"id":"recent-proxy-errors","severity":if pending.len()>=3{"error"}else{"warn"},
        "title":format!("近 30 分钟内仍待核实的失败 {} 次（{breakdown}）",pending.len())});
    let status_code = code(latest);
    let reason = if latest["appType"] == "codex" && matches!(status_code, 400 | 422) {
        let cache = &latest["nativeCache"];
        let advice = if cache["diagnostic"] == "sent" || cache["breakpoint"] == "added" {
            "请求带有代理添加的缓存扩展，请对照同一模型的首轮和续聊记录。"
        } else {
            "请核对分组、模型、附件类型和压缩前后的续聊情况。"
        };
        format!("请求被拒（{status_code}）。{advice}可在请求日志导出脱敏报告。")
    } else if status_code == 429 {
        let waited = now
            .saturating_sub(time(latest))
            .saturating_sub(latest["latencyMs"].as_i64().unwrap_or(0))
            .max(0);
        let delay = latest["retryAfterMs"]
            .as_i64()
            .unwrap_or(0)
            .saturating_sub(waited);
        let wait = if delay > 0 {
            format!("预计还需等待约 {} 秒。", (delay as u64).div_ceil(1000))
        } else {
            "请降低并发，等待上游限流解除。".into()
        };
        format!(
            "上游返回 429。{wait}{}",
            if latest["retryBlocked"] == true {
                "上一条已有输出或执行状态不明，重试前请核对用量。"
            } else {
                ""
            }
        )
    } else if ws(latest) {
        let http = successes
            .iter()
            .any(|r| same_route(r, latest) && r["upstreamTransport"] == "http" && recent(r));
        let only_ws = !pending
            .iter()
            .any(|r| same_route(r, latest) && r["upstreamTransport"] == "http");
        if only_ws && recommend(latest) {
            out["recommendedAction"] = json!("switch_to_http");
        }
        if !enabled && pending.iter().all(|r| ws(r)) {
            out["severity"] = json!("warn");
        }
        let info = if http {
            "同一供应商和模型有 HTTP 成功记录。"
        } else {
            "尚未看到同一供应商和模型的 HTTP 成功记录。"
        };
        let action = if !enabled {
            "当前已关闭 WS，请完全退出并重开客户端，用短消息确认新日志为 HTTP → HTTP 且状态为 200。"
        } else if only_ws {
            "建议改用 HTTP 流式连接。入口测网不能验证 WebSocket 推理。"
        } else {
            "HTTP 也有失败，请检查该分组和模型的通道状态。"
        };
        format!("最近一次失败是 WS → WS 502。{info}{action}")
    } else {
        let help = if category(latest) == "余额或配额不足" {
            "请检查分组余额和配额。"
        } else if matches!(status_code, 408 | 502 | 503 | 504) {
            "入口测网不能验证模型回复。请到「测速实验 → 连接检测」对照在线和本地结果，检测可能计费。"
        } else {
            "请在「本地代理 → 请求日志」查看失败详情。"
        };
        format!(
            "最近一次失败返回 {status_code}。{}{help}",
            if latest["upstreamTransport"] == "http" {
                "上游使用 HTTP。"
            } else {
                ""
            }
        )
    };
    out["detail"] = json!(format!("{} {reason}{note}", label(latest)));
    Some(out)
}
