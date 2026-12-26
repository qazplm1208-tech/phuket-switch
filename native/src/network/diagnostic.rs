//! 探测只发首页 HEAD 和模型入口 GET。报告从白名单字段生成，不拼接底层错误。
use super::{
    Core,
    dns::Endpoint,
    dns::Evidence,
    paths::{self, Selection, View},
    policy::{self, Lane, Mode, Policy},
    transport::{Measurement, Pool, Route},
};
use crate::now;
use serde::Serialize;
use serde_json::{Value, json};
use std::time::Instant;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Outcome {
    pub ok: bool,
    pub configured: bool,
    pub skipped: bool,
    pub label: String,
    pub status_code: Option<u16>,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
    pub tested_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub api: Vec<Measurement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub website: Option<Measurement>,
}
impl Outcome {
    pub fn skipped(label: &str, reason: &str, configured: bool) -> Self {
        Self {
            ok: false,
            configured,
            skipped: true,
            label: label.to_owned(),
            status_code: None,
            latency_ms: None,
            error: Some(reason.to_owned()),
            tested_at: now(),
            mode: None,
            api: vec![],
            website: None,
        }
    }
    pub fn score(&self) -> Option<u64> {
        if !self.ok {
            return None;
        }
        let (total, count) = self
            .api
            .iter()
            .filter(|s| s.ok)
            .filter_map(|s| s.latency_ms)
            .fold((0u64, 0u64), |(sum, n), ms| (sum.saturating_add(ms), n + 1));
        total
            .saturating_add(count / 2)
            .checked_div(count)
            .or(self.latency_ms)
    }
}
pub(super) async fn check_path(
    core: &Core,
    policy: &Policy,
    route: &Route,
    evidence: Option<&Evidence>,
    deadline: Instant,
) -> (Outcome, Selection) {
    let target = &policy.target;
    let web = async {
        if let Some(pool) = Pool::build(core, target, route, &Endpoint::Default, true) {
            pool.measure(target, false, false, deadline).await
        } else {
            Measurement::failure("connect", "无法创建首页检测连接。")
        }
    };
    let api = async {
        let mut selection = if policy.preselection_enabled() {
            paths::preselect(core, policy, route, evidence, deadline).await
        } else {
            Selection::default()
        };
        if selection.measurements.is_empty() {
            if let Some(pool) = Pool::build(core, target, route, &Endpoint::Default, true) {
                let first = pool.measure(target, true, false, deadline).await;
                let repeat = first.ok;
                selection.measurements.push(first);
                if repeat {
                    selection
                        .measurements
                        .push(pool.measure(target, true, false, deadline).await);
                }
            } else {
                selection
                    .measurements
                    .push(Measurement::failure("connect", "无法创建 API 检测连接。"));
            }
        }
        selection
    };
    let (website, mut selection) = tokio::join!(web, api);
    let measurements = std::mem::take(&mut selection.measurements);
    let failed = measurements.iter().find(|m| !m.ok);
    let first = failed.or(measurements.first());
    let (label, mode) = match route {
        Route::Direct => ("系统路由直连（可能经过 TUN）", Some("skip-proxy")),
        Route::Physical(_) => ("物理网卡直连（绑定网卡与 DNS）", Some("physical-nic")),
        Route::Proxy(_) => (policy.exit.label.as_deref().unwrap_or("已有代理"), None),
    };
    let out = Outcome {
        ok: failed.is_none() && measurements.len() == 2,
        configured: true,
        skipped: false,
        label: label.to_owned(),
        mode,
        status_code: first.and_then(|m| m.status_code),
        latency_ms: first.and_then(|m| m.latency_ms),
        error: failed.and_then(|m| m.error.clone()),
        tested_at: now(),
        website: Some(website),
        api: measurements,
    };
    (out, selection)
}

#[derive(Default)]
pub(super) struct Check {
    pub started: Option<String>,
    pub finished: Option<String>,
    pub dns: Option<Evidence>,
    pub direct: Option<Outcome>,
    pub proxy: Option<Outcome>,
    pub interrupted: bool,
}
impl Check {
    pub fn running(&self) -> bool {
        self.started.is_some() && self.finished.is_none()
    }
    fn recommend(&self, policy: &Policy, routing: &Value) -> Value {
        if self.finished.is_none() {
            return Value::Null;
        }
        let problem = |summary: &str| {
            json!({"kind":"all_failed","title":"当前网络需要检查","summary":summary,
            "suggestedDirectBypassEnabled":null,"needsAttention":true})
        };
        let reason = routing["reason"].as_str().unwrap_or_default();
        if routing["active"] == "blocked" {
            return problem(reason);
        }
        let (Some(d), Some(p)) = (&self.direct, &self.proxy) else {
            return if self.interrupted {
                problem("检测超时或网络环境发生变化，请稍后复测。未修改系统设置。")
            } else {
                Value::Null
            };
        };
        let restricted = !policy.direct_allowed();
        if !d.ok && !p.ok {
            return problem(if restricted {
                "API 入口未通过检测。请检查代理及访问策略，未改走直连。"
            } else if self
                .dns
                .as_ref()
                .is_some_and(|d| matches!(d.kind, "timeout" | "no-record" | "failed"))
            {
                "API 入口未通过检测。请检查系统解析与网络连接，未更改 DNS。"
            } else if [d, p]
                .iter()
                .any(|v| v.website.as_ref().is_some_and(|w| w.ok))
            {
                "首页可达，API 入口未通过检测。请检查接口路径、访问策略或服务状态。"
            } else {
                "API 入口未通过检测。请检查网络、证书或服务状态，未更改系统设置。"
            });
        }
        let current = policy.bypass.enabled;
        let (best, why) = policy::choose(
            d.score(),
            p.score(),
            if current { Lane::Direct } else { Lane::Proxy },
            false,
        );
        let direct = best == Lane::Direct;
        let mode = policy.config.mode;
        let mismatch = matches!(mode, Mode::Direct | Mode::Proxy)
            && !(if routing["active"] == "direct" {
                d.ok
            } else {
                p.ok
            });
        let altered = mode == Mode::Auto && policy.config.proxy_id != policy.exit.id;
        let allowed = mode == Mode::Inherit && !restricted && p.configured;
        let suggest = allowed && current != direct;
        let title = if altered {
            "代理配置已变化"
        } else if mismatch {
            "指定出口未通过检测"
        } else if suggest && direct {
            "建议使用直连路径"
        } else if suggest {
            "建议使用已有代理"
        } else {
            "网络诊断已完成"
        };
        let mut summary = if mode == Mode::Auto {
            reason.to_owned()
        } else if mismatch {
            "当前指定出口不可用，可手动切换或恢复原设置。".into()
        } else if restricted {
            "仅测试指定代理，未尝试直连。".into()
        } else {
            why
        };
        if suggest {
            summary.push_str(if direct {
                "建议选择直连路径。"
            } else {
                "建议选择已有代理。"
            });
        }
        if [d, p]
            .iter()
            .any(|s| s.ok && s.website.as_ref().is_some_and(|w| !w.ok))
        {
            summary.push_str("首页探测异常，网页与 API 的访问结果不同。");
        } else if !p.configured {
            summary.push_str("未测代理，无法得出两条线路的速度差。");
        }
        let kind = match (direct, suggest) {
            (true, true) => "use_direct",
            (true, false) => "keep_direct",
            (false, true) => "use_proxy",
            _ => "keep_proxy",
        };
        json!({"kind":kind,"title":title,"summary":summary,"needsAttention":suggest||altered||mismatch,
            "suggestedDirectBypassEnabled":allowed.then_some(direct)})
    }
    pub fn json(&self, policy: &Policy, mut routing: Value, paths: [Option<&View>; 2]) -> Value {
        for (field, view) in ["directPath", "proxyPath"].into_iter().zip(paths) {
            if let Some(view) = view {
                routing[field] = json!(view);
            }
        }
        let rec = self.recommend(policy, &routing);
        let status = if self.finished.is_some() {
            "completed"
        } else if self.running() {
            "running"
        } else {
            "idle"
        };
        let address = policy::origin(&policy.target);
        let service = if address == crate::BASE_URL {
            address.as_str()
        } else {
            "当前自定义服务（已隐藏地址）"
        };
        let report = self.report(service, &routing, &rec, paths);
        json!({"status":status,"targetUrl":address,"startedAt":self.started,"finishedAt":self.finished,
            "direct":self.direct,"proxy":self.proxy,"dns":self.dns,"routing":routing,"initialDirect":null,
            "initialProxy":null,"dnsFlush":null,"recheckedAfterFlush":false,"recommendation":rec,"report":report})
    }
    fn report(
        &self,
        address: &str,
        routing: &Value,
        rec: &Value,
        paths: [Option<&View>; 2],
    ) -> String {
        fn label(mode: &Value) -> &'static str {
            match mode.as_str() {
                Some("direct") => "直连路径",
                Some("proxy") => "已有代理",
                Some("auto") => "自动择优",
                Some("blocked") => "无可用的已授权出口",
                _ => "沿用原设置",
            }
        }
        let reason = routing["reason"].as_str().unwrap_or_default();
        let mut lines = vec![
            "Phuket Switch 网络诊断".to_string(),
            format!(
                "检测时间：{}",
                self.finished.as_deref().unwrap_or("尚未完成")
            ),
            format!("服务：{address}"),
            format!(
                "策略：{}，当前：{}",
                label(&routing["config"]["mode"]),
                label(&routing["active"])
            ),
            format!("依据：{reason}"),
        ];
        if let Some(d) = &self.dns {
            lines.push(format!(
                "DNS：{}（IPv4 {} / IPv6 {}，{}）",
                d.detail,
                d.ipv4,
                d.ipv6,
                ms(d.duration_ms)
            ));
            if d.tunnel_hint {
                lines.push("检测到隧道网卡迹象，未证明指定流量经由该网卡。".into());
            }
        } else {
            lines.push("DNS：未测".into());
        }
        for (name, probe) in [("直连", &self.direct), ("代理", &self.proxy)] {
            let Some(p) = probe else {
                lines.push(format!("{name}：未测"));
                continue;
            };
            lines.push(format!("{name}：{}", p.label));
            if p.skipped {
                lines.push(format!(
                    "  未测：{}",
                    p.error.as_deref().unwrap_or("无测量数据")
                ));
                continue;
            }
            for (label, item) in [
                ("API 初次", p.api.first()),
                ("API 再次", p.api.get(1)),
                ("首页 HEAD", p.website.as_ref()),
            ] {
                lines.push(format!("  {label}：{}", measurement_text(item)));
            }
        }
        for view in paths.into_iter().flatten() {
            path_report(view, &mut lines);
        }
        let advice = rec["summary"].as_str().unwrap_or("等待检测完成。");
        lines.push(format!(
            "建议：{}",
            if reason == advice && routing["active"] != "blocked" {
                "保持当前策略，出现异常时重新诊断。"
            } else {
                advice
            }
        ));
        lines.push("说明：401 表示已到达需要鉴权的 API 入口。复用时无需重新建连或 TLS。未测登录、付费推理、模型速度及网页静态资源。".into());
        lines.join("\n")
    }
}
fn ms(v: Option<u64>) -> String {
    v.map_or_else(|| "未测".to_owned(), |n| format!("{n} ms"))
}
fn measurement_text(item: Option<&Measurement>) -> String {
    let Some(m) = item else {
        return "未测".into();
    };
    let mut parts = Vec::new();
    if let Some(code) = m.status_code {
        parts.push(format!("HTTP {code}"));
    }
    if let Some(e) = &m.error
        && !parts.contains(e)
    {
        parts.push(e.clone());
    }
    parts.push(
        if m.reused {
            "复用连接"
        } else {
            "新连接"
        }
        .into(),
    );
    parts.push(format!(
        "{} {}",
        if m.status_code.is_some() {
            "至响应头"
        } else {
            "已等待"
        },
        ms(m.latency_ms)
    ));
    if m.dns_ms.is_some() {
        parts.push(format!("解析 {}", ms(m.dns_ms)));
    }
    if !m.reused {
        parts.push(format!("建连 {}", ms(m.connect_ms)));
    }
    if m.tunnel_ms.is_some() {
        parts.push(format!("隧道 {}", ms(m.tunnel_ms)));
    }
    if !m.reused {
        parts.push(format!("TLS {}", ms(m.tls_ms)));
    }
    parts.push(format!("等响应 {}", ms(m.wait_ms)));
    parts.join(" · ")
}
fn path_report(view: &View, lines: &mut Vec<String>) {
    let label = match view.route {
        "proxy" => "代理",
        "physical" => "物理网卡",
        _ => "直连",
    };
    let status = match (view.state, view.reason) {
        ("ready", _) => format!("已缓存入口 {}。", view.winner.unwrap_or_default()),
        ("expired", _) => "缓存已失效，下一次使用时重新检测。".into(),
        ("checking", _) => "正在预选入口，当前请求无需等待。".into(),
        (_, Some("policy")) => "当前策略不使用此出口缓存。".into(),
        (_, Some("tunnel")) => "发现隧道或虚拟地址，跳过系统直连预选。".into(),
        (_, Some("dns")) => "无法确认公网入口，未缓存。".into(),
        _ => "暂未验证可用入口，保留原连接方式。".into(),
    };
    lines.push(format!("{label}：{status}"));
    for s in &view.resolvers {
        let name = match s.resolver {
            0 if view.route == "proxy" => "代理原有解析",
            0 => "原有解析",
            1 => "阿里 DNS",
            2 => "腾讯 DNSPod",
            3 => "Cloudflare",
            4 => "Google",
            _ => "未知",
        };
        let dns = if view.route == "proxy" && s.resolver == 0 {
            "含在隧道内".to_owned()
        } else {
            ms(s.dns_ms)
        };
        let best = view
            .endpoints
            .iter()
            .filter(|p| p.ok && s.entries.contains(&p.id))
            .min_by_key(|p| p.latency_ms);
        let point = if let Some(p) = best {
            let hops = if let Some(n) = p.hops {
                format!("{n} 跳")
            } else if let Some(n) = p.upper_bound {
                format!("≤ {n} 跳")
            } else if view.measuring_hops {
                "检测中".into()
            } else {
                "跳数未知".into()
            };
            let version = p.family.map(|f| format!(" · IPv{f}")).unwrap_or_default();
            format!(
                "入口 {}{version} · API {} · 合计 {} · {hops}",
                p.id,
                ms(p.latency_ms),
                ms(p.latency_ms.map(|v| v + s.dns_ms.unwrap_or(0)))
            )
        } else {
            match s.result {
                "timeout" => "超时",
                "unsafe" => "非公网，跳过",
                "ok" => "未确认",
                _ => "无记录",
            }
            .to_owned()
        };
        let mark = if view.selected_resolver == Some(s.resolver) {
            " · 已选"
        } else {
            ""
        };
        lines.push(format!("  {name} · 解析 {dns} · {point}{mark}"));
    }
}
