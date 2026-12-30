//! 只解释已读到的请求。恢复需要更晚开始、同一通道且有可靠完成证据的模型请求。
use super::*;
use crate::diagnostics::insights::{GatewayFailure, Kind, Outcome, Reading, counter};
use chrono::{DateTime, Utc};

#[cfg(test)]
#[path = "health_tests.rs"]
mod recovery_tests;

fn model(r: &Value) -> &str {
    first(&[s(r, "effectiveModel"), s(r, "model")])
}

pub(super) fn failed(r: &Value) -> bool {
    matches!(
        Reading::new(r).outcome,
        Outcome::Failed | Outcome::Interrupted | Outcome::Incomplete
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Route<'a> {
    provider: &'a str,
    client: &'a str,
    protocol: &'a str,
    model: &'a str,
    group: Option<u64>,
}

fn route(row: &Value) -> Option<Route<'_>> {
    let provider = s(row, "providerId");
    let client = s(row, "appType");
    let protocol = s(row, "protocol");
    let model = model(row);
    if [provider, client, protocol, model].iter().any(|v| {
        matches!(v.trim(), "" | "—") || v.contains("[已隐藏]") || v.chars().any(char::is_control)
    }) || !row["effectiveModel"].is_null() && !row["effectiveModel"].is_string()
    {
        return None;
    }
    // 同名不是同组；有分组标签却缺少编号时也不能推断为未分组。
    let group = if row["phuketGroupId"].is_null() {
        if !row["phuketGroupName"].is_null() && row["phuketGroupName"] != "" {
            return None;
        }
        None
    } else {
        Some(counter(&row["phuketGroupId"]).filter(|&n| n > 0)?)
    };
    Some(Route {
        provider,
        client,
        protocol,
        model,
        group,
    })
}

#[derive(Clone, Copy)]
struct Record<'a> {
    index: usize,
    entry: Reading<'a>,
    start: Option<DateTime<Utc>>,
    route: Option<Route<'a>>,
}

impl<'a> Record<'a> {
    fn new(index: usize, row: &'a Value, now: DateTime<Utc>) -> Self {
        let entry = Reading::new(row);
        let start = DateTime::parse_from_rfc3339(s(row, "createdAt"))
            .ok()
            .map(|v| v.with_timezone(&Utc))
            .filter(|t| *t <= now);
        Self {
            index,
            entry,
            start,
            route: if entry.kind == Kind::Model {
                route(row)
            } else {
                None
            },
        }
    }

    fn confirms_completion(self) -> bool {
        let row = self.entry.row;
        // 老记录缺终态时还需要实际输出计数。明确的零不是缺失。
        let confirmed = row["outcome"] == "completed" || counter(&row["outputTokens"]).is_some();
        self.entry.outcome == Outcome::Completed
            && self.route.is_some()
            && self.start.is_some()
            && (row["latencyMs"].is_null() || counter(&row["latencyMs"]).is_some())
            && confirmed
    }

    fn same_route(self, other: Self) -> bool {
        self.route.is_some() && self.route == other.route
    }

    fn after(self, other: Self) -> bool {
        self.same_route(other) && matches!((self.start, other.start), (Some(a), Some(b)) if a > b)
    }

    fn ws(self) -> bool {
        self.entry.row["transport"] == "websocket"
            && self.entry.row["upstreamTransport"] == "websocket"
    }

    fn http(self) -> bool {
        matches!(s(self.entry.row, "transport"), "http" | "websocket")
            && self.entry.row["upstreamTransport"] == "http"
    }

    fn ws_error(self) -> bool {
        self.entry.status == Some(502) && self.ws() && self.entry.kind == Kind::Model
    }
}

fn label(row: &Value) -> String {
    // 阶段诊断不透出请求中的客户端字符串、模型名或其他标识。
    if counter(&row["statusCode"]) == Some(502) {
        return "该通道".into();
    }
    format!(
        "{} / {}",
        s(row, "appType"),
        first(&[model(row), "未记录模型"])
    )
}

pub(super) fn category(row: &Value) -> &'static str {
    let r = Reading::new(row);
    if let Some(stage) = r.gateway_failure() {
        return stage.phrase();
    }
    if r.outcome == Outcome::Interrupted {
        return "流中断，回复未完整结束";
    }
    if r.outcome == Outcome::Incomplete {
        return "回复未完成";
    }
    if r.status == Some(429) {
        return "上游限流";
    }
    // 本地 502 不能被错误原文诱导成余额问题；其他状态保留原判据。
    if r.status == Some(402)
        || r.status != Some(502) && {
            let msg = s(row, "error").to_ascii_lowercase();
            ["balance", "insufficient", "余额"]
                .iter()
                .any(|v| msg.contains(v))
        }
    {
        return "余额或配额不足";
    }
    match r.status {
        Some(502) if row["transport"] == "websocket" && row["upstreamTransport"] == "websocket" => {
            "WebSocket 转发失败"
        }
        Some(400 | 422) => "请求格式、附件或模型不兼容",
        Some(401 | 403) => "鉴权或分组权限问题",
        Some(408 | 504) => "请求超时",
        Some(500..=599) => "上游或网络服务异常",
        _ if r.kind == Kind::File => "文件操作失败",
        _ => "转发错误",
    }
}

fn breakdown(pending: &[Record<'_>]) -> String {
    let mut counts = Vec::<(String, usize)>::new();
    for entry in pending {
        let reason = match entry.entry.status {
            Some(code @ 400..=599) => code.to_string(),
            _ => category(entry.entry.row).to_owned(),
        };
        if let Some((_, n)) = counts.iter_mut().find(|(s, _)| *s == reason) {
            *n += 1;
        } else {
            counts.push((reason, 1));
        }
    }
    counts
        .into_iter()
        .map(|(label, n)| format!("{label} × {n}"))
        .collect::<Vec<_>>()
        .join("、")
}

fn limit_reason(record: Record<'_>, now: DateTime<Utc>) -> String {
    let row = record.entry.row;
    let delay = counter(&row["retryAfterMs"]).unwrap_or(0);
    let wait = match record.start {
        None if delay > 0 => format!(
            "记录的等待时间约为 {} 秒，无法估算还需等待多久。",
            delay.div_ceil(1000)
        ),
        Some(t) if delay > 0 => {
            let elapsed = (now - t).num_milliseconds() as u64;
            let waited = elapsed.saturating_sub(counter(&row["latencyMs"]).unwrap_or(0));
            let left = delay.saturating_sub(waited);
            if left > 0 {
                format!("预计还需等待约 {} 秒。", left.div_ceil(1000))
            } else {
                "记录的等待时间已过，不代表限流已解除。".into()
            }
        }
        _ => "请降低并发，等待上游限流解除。".into(),
    };
    let blocked =
        row["retryBlocked"] == true || matches!(s(row, "retryBlocked"), "result" | "uncertain");
    let advice = if blocked {
        "上一条已有输出或执行状态不明，请停止重试，先核对用量。"
    } else {
        ""
    };
    format!("上游返回 429，触发限流。{wait}{advice}")
}

pub(super) fn finding(rows: &[Value], status: &Value) -> Option<Value> {
    assess(rows, status, Utc::now()).finding
}

#[derive(Default)]
pub(super) struct Assessment {
    pub finding: Option<Value>,
    pub pending: Vec<usize>,
    pub unknown: usize,
}

pub(super) fn assess(rows: &[Value], status: &Value, now: DateTime<Utc>) -> Assessment {
    let cutoff = now - chrono::Duration::minutes(30);
    let recent = |r: Record<'_>| r.start.is_some_and(|t| t >= cutoff);
    let mut errors = Vec::new();
    let mut successes = Vec::new();
    let (mut cancelled, mut unknown, mut used) = (0, 0, 0);
    for (index, row) in rows.iter().enumerate() {
        let r = Record::new(index, row, now);
        match r.entry.outcome {
            Outcome::Unsent => continue,
            Outcome::Cancelled => cancelled += 1,
            Outcome::Failed | Outcome::Interrupted | Outcome::Incomplete => errors.push(r),
            Outcome::Completed if r.confirms_completion() => successes.push(r),
            Outcome::Unknown | Outcome::Completed if r.entry.kind == Kind::Model => unknown += 1,
            _ => (),
        }
        used += 1;
    }
    if used == 0 {
        return Assessment::default();
    }
    let mut note = String::new();
    if cancelled > 0 {
        note.push_str(&format!(
            "有 {cancelled} 次客户端取消或断开，未计为上游故障。"
        ));
    }
    if unknown > 0 {
        note.push_str(&format!(
            "有 {unknown} 条记录的结果、来源或时间证据不足，无法据此判断是否恢复或计费。"
        ));
    }
    errors.sort_by_key(|r| std::cmp::Reverse(r.start));
    // 不能用无效日期代替很久以前；只有真实早于窗口的记录可直接移到历史。
    let pending: Vec<_> = errors
        .iter()
        .copied()
        .filter(|&r| {
            r.start.is_none_or(|t| t >= cutoff)
                && !successes
                    .iter()
                    .any(|ok| ok.after(r) && (!r.ws_error() || ok.http() || ok.ws()))
        })
        .collect();
    // 文案按请求开始时间挑选证据，报告按原快照顺序呈现。编号、时间和名称都可能重复。
    let finish = |item: Value| {
        let mut indices = pending.iter().map(|r| r.index).collect::<Vec<_>>();
        indices.sort_unstable();
        Assessment {
            finding: Some(item),
            pending: indices,
            unknown,
        }
    };
    let enabled = status["settings"]["openaiWebSocket"] == true;
    let recommend = |r: Record<'_>| {
        enabled
            && recent(r)
            && r.route.is_some()
            && unknown == 0
            && status["running"] == true
            && status["takeover"]["codex"] == true
            && r.entry.row["appType"] == "codex"
    };
    if enabled && pending.is_empty() {
        // 已证实 WS 故障后仅有 HTTP 完成，或客户端 WS 实际经 HTTP 完成。
        let fallback = errors
            .iter()
            .copied()
            .filter(|r| r.ws_error() && successes.iter().any(|ok| ok.http() && ok.after(*r)))
            .chain(successes.iter().copied().filter(|r| {
                r.entry.row["transport"] == "websocket"
                    && r.http()
                    && matches!(
                        s(r.entry.row, "fallbackReason"),
                        "ws_interrupted" | "ws_unavailable" | "ws_no_account"
                    )
            }))
            .filter(|&r| recent(r) && !successes.iter().any(|ok| ok.ws() && ok.after(r)))
            .max_by_key(|r| r.start);
        if let Some(r) = fallback {
            let mut out = json!({"id":"recent-proxy-fallback","severity":"warn","title":"HTTP 已回复，WS 恢复情况待确认",
                "detail":format!("{} 已通过 HTTP 完成请求。尚未看到该通道后续的 WS → WS 成功记录。{note}",label(r.entry.row))});
            if recommend(r) {
                out["recommendedAction"] = json!("switch_to_http");
            }
            return finish(out);
        }
    }
    if errors.is_empty() {
        if unknown > 0 || successes.is_empty() {
            return finish(
                json!({"id":"recent-proxy-unknown","severity":"warn","title":"现有记录不足以判断模型请求状态",
                "detail":format!("{note}请核对请求日志中的终态与用量。")}),
            );
        }
        return finish(
            json!({"id":"recent-proxy-ok","severity":"ok","title":format!("所查 {used} 条记录未发现转发错误"),
            "detail":format!("有 {} 条可核实的模型完成记录。{note}",successes.len())}),
        );
    }
    let Some(&latest) = pending.first() else {
        let text = if errors.iter().copied().any(recent) {
            "所查的近期失败之后，同一客户端、协议、供应商、分组和实际模型已有完成记录。"
        } else {
            "这些失败已超过 30 分钟，不能代表当前状态。"
        };
        return finish(
            json!({"id":"recent-proxy-history","severity":if unknown>0{"warn"}else{"ok"},
            "title":format!("有 {} 条历史错误",errors.len()),"detail":format!("{text}{note}")}),
        );
    };
    let undated = pending.iter().filter(|r| r.start.is_none()).count();
    let scope = if undated == 0 {
        "所查记录中近 30 分钟内"
    } else {
        note.push_str(&format!(
            "其中 {undated} 条开始时间缺失或异常，无法确认先后。"
        ));
        "所查记录中"
    };
    let mut out = json!({"id":"recent-proxy-errors","severity":if pending.len()>=3{"error"}else{"warn"},
        "title":format!("{scope}仍待核实的失败 {} 次（{}）",pending.len(),breakdown(&pending))});
    let r = latest.entry.row;
    let status_code = latest.entry.status;
    if let Some(stage) = latest.entry.gateway_failure() {
        let attempt = if matches!(stage, GatewayFailure::ConnectFailed)
            || latest.entry.attempts.is_some_and(|n| n > 1)
        {
            "最后一次尝试："
        } else {
            ""
        };
        let hint = match stage {
            GatewayFailure::ConnectFailed => {
                "请检查网络、代理或 TLS 连接。不能据此判断此前的请求是否扣费。"
            }
            GatewayFailure::BeforeHeaders => "这是本地代理生成的 502，不能据此判断密钥失效。",
            GatewayFailure::Upstream502 => "可对照通道健康度与网络检测。",
            GatewayFailure::PartialOutput => "请保留已收到的内容。",
            GatewayFailure::Response200 => "收到响应不代表模型已完成请求。",
        };
        out["detail"] = json!(format!(
            "{attempt}{}。{hint}请先核对请求和实际用量，不要重复提交。{note}",
            stage.phrase()
        ));
        return finish(out);
    }
    let reason = if status_code == Some(429) {
        limit_reason(latest, now)
    } else if matches!(
        latest.entry.outcome,
        Outcome::Interrupted | Outcome::Incomplete
    ) {
        format!(
            "{}。请先核对已收到的内容和用量，不要重复提交。",
            category(r)
        )
    } else if let Some(code @ (400 | 422)) = status_code
        && r["appType"] == "codex"
    {
        let cache = &r["nativeCache"];
        let advice = if cache["diagnostic"] == "sent" || cache["breakpoint"] == "added" {
            "请求带有代理添加的缓存扩展，请对照同一模型的首轮和续聊记录。"
        } else {
            "请核对分组、模型、附件类型和压缩前后的续聊情况。"
        };
        format!("请求被拒（{code}）。{advice}可在请求日志导出脱敏报告。")
    } else if latest.ws_error() {
        let http = successes
            .iter()
            .any(|ok| ok.same_route(latest) && ok.http() && recent(*ok));
        let only_ws = pending
            .iter()
            .all(|r| r.ws_error() && recent(*r) && r.same_route(latest));
        if http && only_ws && recommend(latest) {
            out["recommendedAction"] = json!("switch_to_http");
        }
        if !enabled && only_ws {
            out["severity"] = json!("warn");
        }
        let info = if http {
            "同一通道有 HTTP 成功记录，WS 仍待确认。"
        } else {
            "尚无可信的同通道 HTTP 完成记录。"
        };
        let action = if !enabled {
            "当前已关闭 WS。"
        } else if out["recommendedAction"].is_string() {
            "可考虑改用 HTTP 流式连接。"
        } else {
            "请先核对该通道的请求记录。"
        };
        format!("WS → WS 转发返回 502。{info}{action}")
    } else {
        let reason = category(r);
        let help = if reason == "余额或配额不足" {
            "请检查分组余额和配额。"
        } else {
            "请在「本地代理 → 请求日志」查看失败详情。"
        };
        format!("{reason}。{help}")
    };
    let task = if latest.entry.kind == Kind::File {
        "文件操作："
    } else {
        ""
    };
    out["detail"] = json!(format!("{} {task}{reason}{note}", label(r)));
    finish(out)
}
