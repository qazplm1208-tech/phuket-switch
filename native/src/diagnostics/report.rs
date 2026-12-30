//! 故障报告采用字段白名单。任何自由文本（包括上游错误、网址、模型名和用户标签）都不拼接到报告。
use super::{
    array,
    insights::{Kind, Outcome, Reading, counter, tier_trace},
    s, timestamp,
};
use crate::{Core, Error, Result, VERSION};
use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::collections::HashMap;

const REPORT_LIMIT: usize = 100;
const PRIVACY_NOTE: &str =
    "所有时间为 UTC。代号只在本报告内有效。未包含账号、地址、密钥、对话正文及原始错误文本。";
const ATTEMPT_NOTE: &str =
    "发送次数按尝试计，不代表送达或扣费。502 描述末次尝试，首字耗时可能来自此前的尝试。";

fn report_note(prefix: &'static str, has_gateway: bool) -> String {
    let extra = if has_gateway { ATTEMPT_NOTE } else { "" };
    format!("{prefix}{PRIVACY_NOTE}{extra}\n")
}

/// 仅读取最近的检测快照及一百条本地日志，绝不触发复测或查询网站账单。
pub fn report(core: &Core) -> Result<String> {
    let logs = core.db.logs(None, REPORT_LIMIT)?;
    let proxy = core.proxy_status().unwrap_or_default();
    // GET 分支同步返回缓存。这里不启动运行时，也不阻塞界面等网络。
    let network = crate::network::handle(core, "GET", "/api/network/startup-check", json!({}))
        .now_or_never()
        .and_then(Result::ok)
        .unwrap_or_default();
    Ok(render(array(&logs["items"]), &network, &proxy))
}

/// 只渲染桌面传来的有序快照，不按可能重复的旧编号回查，也不补取其他记录。
pub(crate) fn selection(params: &Value) -> Result<Value> {
    super::fields(params, &["scope", "matched", "items"])?;
    let matched = params["matched"]
        .as_u64()
        .filter(|n| (1..=crate::db::LOG_CAPACITY as u64).contains(n))
        .ok_or_else(|| Error::bad("报告命中条数无效。"))? as usize;
    let scope = s(params, "scope");
    let title = match scope {
        "single" if matched == 1 => "单条请求",
        "filtered" => "当前匹配",
        "recent" => "最近记录",
        _ => return Err(Error::bad("报告范围与命中条数不符。")),
    };
    let rows = array(&params["items"]);
    if rows.len() != matched.min(REPORT_LIMIT)
        || rows
            .iter()
            .any(|r| r.as_object().is_none_or(|m| m.is_empty()))
    {
        return Err(Error::bad("报告记录不完整或格式不正确。"));
    }

    receipt(scope, title, matched, rows.iter(), Utc::now())
        .ok_or_else(|| Error::bad("报告缺少请求记录。"))
}

// 体检范围仅由内核生成，不加入 selection 的可选参数。空范围不是可复制的报告。
pub(crate) fn inspection(
    rows: &[Value],
    pending: &[usize],
    unknown: usize,
    sampled_at: DateTime<Utc>,
) -> Value {
    if rows.len() > super::INSPECTION_LIMIT
        || rows
            .iter()
            .any(|r| r.as_object().is_none_or(|row| row.is_empty()))
        || unknown.saturating_add(pending.len()) > rows.len()
        || pending.iter().any(|&i| i >= rows.len())
        || pending.windows(2).any(|p| p[0] >= p[1])
    {
        return Value::Null;
    }
    let all = receipt(
        "inspection",
        "本次体检",
        rows.len(),
        rows.iter(),
        sampled_at,
    );
    let unresolved = receipt(
        "unresolved",
        "待核实失败",
        pending.len(),
        pending.iter().map(|&i| &rows[i]),
        sampled_at,
    );
    json!({"version":1,"sampledAt":sampled_at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi,true),
        "inspected":rows.len(),"pending":pending.len(),"unknown":unknown,"all":all,"unresolved":unresolved})
}

fn receipt<'a>(
    scope: &str,
    title: &str,
    matched: usize,
    rows: impl ExactSizeIterator<Item = &'a Value>,
    at: DateTime<Utc>,
) -> Option<Value> {
    let included = rows.len();
    if included == 0 {
        return None;
    }
    let limit = if matched > REPORT_LIMIT {
        format!("，仅含最近 {REPORT_LIMIT} 条")
    } else {
        String::new()
    };
    let mut lines = vec![
        format!("# Phuket Switch 故障报告 · {title}\n"),
        generated(at),
        format!("命中 {matched} 条，实际收录 {included} 条{limit}。"),
    ];
    let note = lines.len();
    lines.push(String::new());
    let has_gateway = log_table(&mut lines, rows.map(Reading::new));
    lines[note] = report_note("", has_gateway);
    Some(json!({
        "version":1, "scope":scope, "matched":matched, "included":included,
        "report":lines.join("\n") + "\n"
    }))
}

fn generated(at: DateTime<Utc>) -> String {
    format!(
        "生成于 {} UTC，版本 {VERSION}\n",
        at.format("%Y-%m-%d %H:%M:%S")
    )
}

fn numeric(value: &Value) -> String {
    value
        .as_f64()
        .filter(|v| (0.0..1e9).contains(v))
        .map(|v| (v.round() as u64).to_string())
        .unwrap_or_else(|| "—".into())
}

fn stamp(value: &Value) -> String {
    timestamp(value)
        .map(|v| v.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "未记录".into())
}

fn transport(raw: &str) -> &'static str {
    match raw {
        "websocket" => "WS",
        "http" => "HTTP",
        _ => "未知",
    }
}

fn route(raw: &str) -> &'static str {
    match raw {
        "direct" => "应用直连",
        "proxy" => "已有代理",
        "inherit" => "跟随原设置",
        "blocked" => "无允许线路",
        "auto" => "自动择优",
        _ => "未知",
    }
}

fn probe(lines: &mut Vec<String>, name: &str, result: &Value) {
    if result["configured"] != true || result["skipped"] == true {
        lines.push(format!("- {name}未测或未配置"));
        return;
    }
    let state = if result["ok"] == true {
        "可达"
    } else {
        "未通过"
    };
    lines.push(format!(
        "- {name}{state}，状态 {}，耗时 {} ms",
        numeric(&result["statusCode"]),
        numeric(&result["latencyMs"])
    ));
    let api = array(&result["api"])
        .iter()
        .take(2)
        .enumerate()
        .map(|(i, m)| (format!("API {}", i + 1), m));
    let web = result
        .get("website")
        .filter(|v| v.is_object())
        .map(|m| ("网页".to_owned(), m));
    for (label, step) in api.chain(web) {
        let reuse = if step["reused"] == true {
            "复用连接"
        } else {
            "新连接"
        };
        let mut line = format!(
            "  - {label} {reuse}，状态 {}，建连 {}，TLS {}，等待 {} ms",
            numeric(&step["statusCode"]),
            numeric(&step["connectMs"]),
            numeric(&step["tlsMs"]),
            numeric(&step["waitMs"])
        );
        if step["ok"] != true {
            line.push_str("，失败阶段 ");
            line.push_str(match s(step, "failedAt") {
                "dns" => "DNS",
                "connect" => "建连",
                "tunnel" => "隧道",
                "tls" => "TLS",
                "response" => "等待响应",
                "read" => "读取",
                _ => "未知",
            });
        }
        lines.push(line);
    }
}

fn small(v: &Value) -> Option<u64> {
    v.as_u64().filter(|&n| n <= 1_000_000)
}

fn resolver(id: &Value) -> &'static str {
    match id.as_u64() {
        Some(0) => "原有解析",
        Some(1) => "阿里 DNS",
        Some(2) => "腾讯 DNSPod",
        Some(3) => "Cloudflare",
        Some(4) => "Google",
        _ if id.is_null() => "未选择",
        _ => "未知",
    }
}

fn path_info(lines: &mut Vec<String>, info: &Value) {
    if !info.is_object() {
        return;
    }
    let route = match s(info, "route") {
        "proxy" => "代理",
        "physical" => "物理网卡",
        _ => "直连",
    };
    let endpoints = array(&info["endpoints"]);
    let sources = array(&info["resolvers"]);
    let selected = &info["selectedResolver"];
    let summary = match s(info, "state") {
        "ready" if small(&info["winner"]).is_some() => {
            let mut line = format!(
                "{route}已缓存 {} 的入口 {}",
                resolver(selected),
                numeric(&info["winner"])
            );
            let latency = endpoints
                .iter()
                .find(|v| v["id"] == info["winner"])
                .and_then(|p| small(&p["latencyMs"]));
            let dns = sources
                .iter()
                .find(|v| &v["resolver"] == selected)
                .and_then(|p| small(&p["dnsMs"]))
                .unwrap_or_default();
            if let Some(ms) = latency {
                line.push_str(&format!("，首次响应合计 {} ms", ms + dns))
            }
            line + "。"
        }
        "checking" => format!("正在预选{route}入口，当前请求无需等待。"),
        "expired" => format!("{route}缓存已失效，下一次使用时重新检测。"),
        _ => match s(info, "reason") {
            "policy" => format!("当前出口策略不使用{route}缓存。"),
            "tunnel" => "发现隧道或虚拟地址，跳过系统直连预选。".into(),
            "dns" => "当前解析无法确认是公网入口，未缓存。".into(),
            _ => format!("暂未验证可用的{route}入口，保留原连接方式。"),
        },
    };
    lines.push(format!("- {summary}"));
    for source in sources.iter().take(5) {
        let proxy_dns = info["route"] == "proxy" && source["resolver"] == 0;
        let label = if proxy_dns {
            "代理原有解析"
        } else {
            resolver(&source["resolver"])
        };
        let dns = small(&source["dnsMs"]);
        let dns_text = match dns {
            Some(ms) => format!("{ms} ms"),
            None if proxy_dns => "含在隧道内".into(),
            None => "未知".into(),
        };
        let entries = array(&source["entries"]);
        let mut candidates = endpoints.iter().filter(|p| entries.contains(&p["id"]));
        let best = candidates
            .clone()
            .filter(|p| p["ok"] == true && small(&p["latencyMs"]).is_some())
            .min_by_key(|p| small(&p["latencyMs"]));
        let entry = if let Some(p) = best
            && let Some(id) = small(&p["id"])
        {
            let family = match p["family"].as_u64() {
                Some(4) => " · IPv4",
                Some(6) => " · IPv6",
                _ => "",
            };
            format!("入口 {id}{family}")
        } else {
            match s(source, "result") {
                "timeout" => "超时",
                "unsafe" => "非公网，跳过",
                _ if candidates.any(|p| p["cutoff"] == true) => "超出等待时间",
                "ok" => "未确认",
                _ => "无记录",
            }
            .to_owned()
        };
        let api = best.and_then(|p| small(&p["latencyMs"])).map_or_else(
            || "—".to_owned(),
            |ms| format!("{ms} ms · 合计 {} ms", ms + dns.unwrap_or_default()),
        );
        let hops = if let Some(n) = best
            .and_then(|p| small(&p["hops"]))
            .filter(|n| (1..=30).contains(n))
        {
            format!("{n} 跳")
        } else if let Some(n) = best
            .and_then(|p| small(&p["upperBound"]))
            .filter(|n| (1..=30).contains(n))
        {
            format!("≤ {n} 跳")
        } else if info["measuringHops"] == true && best.is_some() {
            "检测中".into()
        } else {
            "未知".into()
        };
        let mark = if info["state"] == "ready" && &source["resolver"] == selected {
            " · 已选"
        } else {
            ""
        };
        lines.push(format!(
            "  - {label} · 解析 {dns_text} · {entry} · API {api} · {hops}{mark}"
        ));
    }
}

fn network_info(lines: &mut Vec<String>, network: &Value) {
    if !network.is_object() {
        lines.push("尚未取得网络检测结果。".into());
        return;
    }
    let routing = &network["routing"];
    let required = if routing["proxyRequired"] == true {
        "，强制代理"
    } else {
        ""
    };
    lines.push(format!(
        "选路模式 {}，当前出口 {}{required}。应用直连可能仍经过系统隧道。",
        route(s(&routing["config"], "mode")),
        route(s(routing, "active"))
    ));
    let dns = &network["dns"];
    let kind = match s(dns, "kind") {
        "public" => "公网记录",
        "virtual" => "虚拟地址",
        "nonpublic" => "非公网地址",
        "mixed" => "混合地址",
        "no-record" => "无记录",
        "timeout" => "超时",
        "failed" => "解析失败",
        "skipped" => "未检测",
        _ => "未测",
    };
    let tunnel = if dns["tunnelHint"] == true {
        "，存在隧道迹象"
    } else {
        ""
    };
    lines.push(format!(
        "\n完成时间 {}，DNS {kind}{tunnel}\n",
        stamp(&network["finishedAt"])
    ));
    probe(lines, "应用直连", &network["direct"]);
    probe(lines, "已有代理", &network["proxy"]);
    path_info(lines, &routing["directPath"]);
    path_info(lines, &routing["proxyPath"]);
}

fn retry_trace(entry: Reading<'_>) -> String {
    if entry.outcome == Outcome::Unsent {
        return "—".into();
    }
    let row = entry.row;
    let mut events = Vec::new();
    for event in array(&row["retryEvents"]).iter().take(32) {
        let label = match s(event, "reason") {
            "fast" => "Fast 回退",
            "failover" => "切换供应商",
            "retry" => "同供应商重试",
            "cache" => "缓存参数回退",
            "media" => "媒体兼容回退",
            "continuation" => "补全续接历史",
            "ws" => "WS 转 HTTP",
            _ => "未知",
        };
        events.push(if counter(&event["status"]).is_some_and(|v| v > 0) {
            format!("{} {label}", numeric(&event["status"]))
        } else {
            label.to_owned()
        });
    }
    if events.is_empty() && counter(&row["retryCount"]).is_some_and(|v| v > 0) {
        events.push(format!("重试 {} 次", numeric(&row["retryCount"])));
    }
    if let Some(reason) = row["fallbackReason"].as_str() {
        events.push(
            match reason {
                "ws_no_account" => "WS 无可用账号",
                "ws_unavailable" => "WS 握手未成功",
                "ws_interrupted" => "WS 中断后临时回退",
                "protocol" => "协议转换",
                "disabled" => "WS 已关闭",
                _ => "未知",
            }
            .into(),
        );
    }
    if let Some(reason) = row["retryBlocked"].as_str() {
        events.push(
            match reason {
                "result" => "已有输出或用量，或已触发工具调用，不自动重发",
                "uncertain" => "结果不确定，不自动重发",
                _ => "未知",
            }
            .into(),
        );
    }
    if !row["retryAfterMs"].is_null() {
        events.push(format!("限流等待 {} ms", numeric(&row["retryAfterMs"])));
    }
    if matches!(entry.status, Some(400 | 422)) && row["nativeCache"].is_object() {
        let cache = &row["nativeCache"];
        let diagnostic = match s(cache, "diagnostic") {
            "sent" => Some("自动对照"),
            "client" => Some("客户端对照"),
            "rejected" => Some("对照被拒"),
            _ => None,
        };
        let point = match s(cache, "breakpoint") {
            "added" => Some("自动断点"),
            "client" => Some("客户端断点"),
            "rejected" => Some("断点被拒"),
            _ => None,
        };
        let extensions = [diagnostic, point]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("、");
        events.push(if extensions.is_empty() {
            "未附加缓存扩展".into()
        } else {
            extensions
        });
    }
    if events.is_empty() {
        "—".into()
    } else {
        events.join(" → ")
    }
}

// 沿用报告的数字上限。日志计数不能通过四舍五入伪造合法的状态码或发送次数。
fn logged(n: Option<u64>) -> String {
    n.filter(|v| *v < 1_000_000_000)
        .map(|v| v.to_string())
        .unwrap_or_else(|| "—".into())
}

fn outcome(entry: Reading<'_>) -> String {
    let status = logged(entry.status);
    let label = match entry.outcome {
        Outcome::Unsent => return format!("{status} 未发送"),
        Outcome::Cancelled => "已取消",
        Outcome::Interrupted => "流中断",
        Outcome::Incomplete => "未完成",
        Outcome::Unknown => return "— 结果未知".into(),
        Outcome::Completed => "完成",
        Outcome::Failed => "失败",
    };
    let reason = match entry.status {
        Some(400) => "参数被拒",
        Some(401) => "认证失败",
        Some(402) => "余额或额度",
        Some(403) => "无权访问",
        Some(408) => "请求超时",
        Some(409) => "冲突",
        Some(429) => "限流",
        Some(499) => "客户端断开",
        Some(500) => "服务内部错误",
        Some(502) => entry
            .gateway_failure()
            .map_or("网关或响应异常", |stage| stage.phrase()),
        Some(503) => "暂不可用",
        Some(504) => "网关超时",
        Some(529) => "服务繁忙",
        _ => "",
    };
    format!("{status} {label} {reason}").trim_end().to_owned()
}

// 只在写入结果列时判断是否需要说明。此前的重试码、网络检测和未收录行都不算。
fn log_table<'a>(lines: &mut Vec<String>, rows: impl IntoIterator<Item = Reading<'a>>) -> bool {
    lines.extend([
        "## 请求记录\n".into(),
        "| 时间 | 客户端与通道 | 会话 / 模型 | 连接 | 档位 | 结果 | 发送次数 | 重试与回退 | 总耗时 / 首字（ms） |".into(),
        "| --- | --- | --- | --- | --- | --- | ---: | --- | ---: |".into(),
    ]);
    let mut aliases = HashMap::<char, HashMap<String, usize>>::new();
    let mut alias = |prefix: char, v: &Value| {
        let value = match v {
            Value::String(raw) if !raw.is_empty() => raw.to_owned(),
            Value::Number(n) if n.as_u64().is_some_and(|v| v > 0) => n.to_string(),
            _ => return "—".to_owned(),
        };
        let group = aliases.entry(prefix).or_default();
        let next = group.len() + 1;
        format!("{prefix}{}", group.entry(value).or_insert(next))
    };
    let mut has_gateway = false;
    for entry in rows {
        has_gateway |= entry.status == Some(502)
            && matches!(entry.outcome, Outcome::Failed | Outcome::Interrupted);
        let row = entry.row;
        let category = match entry.kind {
            Kind::Model => "",
            Kind::File => "（文件）",
            Kind::Other => "（非模型或未识别）",
        };
        let client = match s(row, "appType") {
            "codex" => "Codex",
            "claude" => "Claude Code",
            "claude-desktop" => "Claude 桌面端",
            "gpt-native" => "OpenAI",
            "gemini" => "Gemini",
            "antigravity" => "Antigravity",
            "deepseek-harness" => "DeepSeek Harness",
            _ => "未知",
        };
        let model = if s(row, "effectiveModel").is_empty() {
            &row["model"]
        } else {
            &row["effectiveModel"]
        };
        let upstream = if entry.outcome == Outcome::Unsent {
            "未发送"
        } else {
            transport(s(row, "upstreamTransport"))
        };
        let tier = if ["clientServiceTier", "serviceTier", "actualServiceTier"]
            .iter()
            .any(|&k| !s(row, k).is_empty())
        {
            tier_trace(row)
        } else {
            "未记录".to_owned()
        };
        lines.push(format!(
            "| {} | {client}{category} {} {} | {} / {} | {} → {upstream} | {tier} | {} | {} | {} | {} / {} |",
            stamp(&row["createdAt"]),
            alias('P', &row["providerId"]),
            alias('G', &row["phuketGroupId"]),
            alias('C', &row["conversationTag"]),
            alias('M', model),
            transport(s(row, "transport")),
            outcome(entry),
            if entry.outcome == Outcome::Unsent { "0".into() } else { logged(entry.attempts) },
            retry_trace(entry),
            logged(counter(&row["latencyMs"])),
            logged(counter(&row["firstTokenMs"]))
        ));
    }
    has_gateway
}

pub(super) fn render(rows: &[Value], network: &Value, proxy: &Value) -> String {
    let rows = &rows[..rows.len().min(REPORT_LIMIT)];
    let entries: Vec<_> = rows.iter().map(Reading::new).collect();
    let (mut completed, mut cancelled, mut unsent, mut legacy, mut other) = (0, 0, 0, 0, 0);
    let mut unknown = 0;
    let mut failed = Vec::new();
    for entry in &entries {
        if entry.kind != Kind::Model {
            other += 1;
            continue;
        }
        match entry.outcome {
            Outcome::Unknown => unknown += 1,
            Outcome::Completed => completed += 1,
            Outcome::Cancelled => cancelled += 1,
            Outcome::Unsent => {
                unsent += 1;
                if entry.row["outcome"] == "not_sent" {
                    legacy += 1;
                }
            }
            _ => failed.push(entry),
        }
    }
    let mut extra = if legacy > 0 {
        format!("（其中旧版未发送 {legacy}）")
    } else {
        String::new()
    };
    if unknown > 0 {
        extra.push_str(&format!("，结果未知 {unknown}"));
    }
    let status = if proxy.is_object() {
        let indicator = if proxy["running"] == true {
            "运行中"
        } else {
            "未启动"
        };
        let settings = &proxy["settings"];
        let ws = if settings["openaiWebSocket"] == true {
            "已开启"
        } else {
            "已关闭"
        };
        let retries = if settings["autoRetryCount"].is_null() {
            "2".to_string()
        } else {
            numeric(&settings["autoRetryCount"])
        };
        format!("{indicator}，WS {ws}，同供应商重试上限 {retries}")
    } else {
        "未取得代理状态".into()
    };
    let mut lines = vec!["# Phuket Switch 故障报告\n".into(), generated(Utc::now())];
    let note = lines.len();
    lines.push(String::new());
    lines.extend([
        "## 本地代理\n".into(),status,
        format!("\n共 {} 条。模型请求：成功 {completed}，异常或未完成 {}，取消 {cancelled}，未发送 {unsent}{extra}；非模型或未识别 {other} 条。\n",rows.len(),failed.len()),
        "## 最近网络检测\n".into(),
    ]);
    network_info(&mut lines, network);
    lines.push("\n入口可达不代表模型推理成功。导出期间没有执行新测试。\n".into());
    let has_gateway = log_table(&mut lines, entries.iter().copied());
    lines[note] = report_note("仅含本机最近的请求概要，", has_gateway);
    lines.push("\n## 排查建议\n".into());
    let before = lines.len();
    if rows
        .iter()
        .any(|r| s(r, "fallbackReason").starts_with("ws_"))
        || failed
            .iter()
            .any(|r| r.row["upstreamTransport"] == "websocket")
    {
        lines.push(
            "- 临时切换到 HTTP 后，请用同一分组及模型后续的 WS → WS 完成记录确认恢复。".into(),
        );
    }
    if rows.iter().any(|r| r["retryBlocked"].is_string()) {
        lines.push("- 先核对上次请求和实扣明细，避免重复提交。".into());
    }
    if failed.iter().any(|r| matches!(r.status, Some(402 | 403))) {
        lines.push("- 核查账户余额、分组权限及密钥状态。".into());
    }
    if failed.iter().any(|r| matches!(r.status, Some(400 | 422))) {
        lines.push("- 核对分组、模型和请求参数。如果只有续聊失败，请注明是否刚压缩上下文、切换模型或添加附件。缓存字段记录仅说明发送情况。".into());
    }
    if failed.iter().any(|r| r.status == Some(429)) {
        lines.push("- 等待限流窗口结束，检查并发请求。".into());
    }
    if failed.iter().any(|r| matches!(r.status, Some(502..=504))) {
        lines.push("- 对照通道健康度与网络检测，确认失败集中在哪个分组或连接方式。".into());
    }
    if lines.len() == before {
        lines.push("- 当前记录未指向特定故障。请保留故障时的时间和操作步骤。".into());
    }
    lines.join("\n") + "\n"
}
