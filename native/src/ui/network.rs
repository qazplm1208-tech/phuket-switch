use super::*;
use std::time::{Duration, Instant};

const CHECK: &str = "/api/network/startup-check";
const ROUTE: &str = "/api/network/routing";
const DIRECT: &str = "/api/network/direct-bypass";
const PROBE: &str = "/api/network/direct-bypass/probe";
const STATUS: &str = "网络.直连";
const SCAN: &str = "网络.刷新网卡";
const TEST: &str = "网络.路径探测";
const RECHECK: &str = "网络.复测";
const SAVE: &str = "网络.直连设置";
const CHANGE: &str = "网络.直连开关";
const APPLY: &str = "网络.选路";
const WARM: &str = "网络.预选";

#[derive(Default)]
pub(super) struct State {
    route: Option<String>,
    direct: Option<DirectDraft>,
    url: String,
    next_read: Option<Instant>,
    first_read: Option<Instant>,
    last_frame: u64,
    stale: bool,
    inventory_loaded: bool,
    focus: Option<Focus>,
    highlight: Option<(Focus, Instant)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Focus {
    Overview,
    Bypass,
}

impl State {
    pub(super) fn reveal(&mut self, target: Focus) {
        self.focus = Some(target);
        self.highlight = None;
    }

    fn focus_title(&mut self, ui: &mut Ui, target: Focus, text: &str, size: f32) {
        let p = palette(ui);
        if self.focus == Some(target) {
            self.focus = None;
            self.highlight = Some((target, Instant::now()));
            // 仅定位一次，加载中的状态或定时复查不能夺走用户稍后的滚动。
            let anchor = Rect::from_min_size(ui.cursor().min - vec2(0., 16.), vec2(1., 32.));
            ui.scroll_to_rect_animation(
                anchor,
                Some(Align::Min),
                egui::style::ScrollAnimation::none(),
            );
        }
        let remaining = self
            .highlight
            .filter(|(kind, _)| *kind == target)
            .map(|(_, when)| Duration::from_millis(1800).saturating_sub(when.elapsed()))
            .unwrap_or_default();
        let active = !remaining.is_zero();
        if active {
            ui.ctx().request_repaint_after(remaining);
        }
        let response = ui.label(RichText::new(text).font(heading(size)).color(if active {
            p.accent
        } else {
            p.text
        }));
        if active {
            let pos = response.rect.left_center() - vec2(7., 0.);
            ui.painter()
                .rect_filled(Rect::from_center_size(pos, vec2(2.5, 15.)), 1.25, p.accent);
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct DirectDraft {
    enabled: bool,
    mode: String,
    adapter: String,
    dns: String,
}
impl DirectDraft {
    fn saved(config: &Value) -> Self {
        Self {
            enabled: config["enabled"] == true,
            mode: s(config, "mode").into(),
            adapter: s(config, "interfaceName").into(),
            dns: list(&config["dnsServers"]),
        }
    }
    fn addresses(&self) -> Vec<&str> {
        self.dns
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；'))
            .filter(|s| !s.is_empty())
            .collect()
    }
    fn valid(&self) -> bool {
        let ips = self.addresses();
        ips.len() <= 4
            && ips.iter().all(|ip| ip.parse::<std::net::IpAddr>().is_ok())
            && self.adapter.encode_utf16().count() <= 128
            && !self.adapter.chars().any(char::is_control)
    }
    fn body(&self) -> Value {
        json!({"interfaceName":self.adapter.trim(),"dnsServers":self.addresses()})
    }
}
fn list(values: &Value) -> String {
    arr(values)
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}
fn ms(value: &Value) -> String {
    value
        .as_u64()
        .map(|n| format!("{n} ms"))
        .unwrap_or_else(|| "—".into())
}
fn mode_label(mode: &str) -> &'static str {
    match mode {
        "direct" => "仅直连路径",
        "proxy" => "仅已有代理",
        "auto" => "自动择优",
        "blocked" => "当前出口被阻止",
        _ => "沿用原设置",
    }
}
fn active_label(mode: &str) -> &'static str {
    match mode {
        "direct" => "直连路径",
        "proxy" => "已有代理",
        "blocked" => "已阻止请求",
        _ => "原设置",
    }
}
fn path_label(route: &Value) -> &'static str {
    match s(route, "route") {
        "physical" => "物理网卡",
        "proxy" => "已有代理",
        _ => "系统直连",
    }
}
fn resolver(index: Option<u64>, proxy: bool) -> &'static str {
    match index {
        Some(0) if proxy => "代理原有解析",
        Some(0) => "原有解析",
        Some(1) => "阿里 DNS",
        Some(2) => "腾讯 DNSPod",
        Some(3) => "Cloudflare",
        Some(4) => "Google",
        _ => "未知解析器",
    }
}
fn busy(app: &Studio) -> bool {
    [RECHECK, APPLY, SAVE, TEST, SCAN, WARM, CHANGE]
        .iter()
        .any(|k| app.busy(k))
}
fn feedback(app: &mut Studio, ui: &mut Ui, key: &str) {
    if app.busy(key) || app.error(key).is_some() {
        app.feedback(ui, key);
    }
}
fn complete(app: &mut Studio) {
    if let Some(Ok(_)) = app.take_result(APPLY) {
        app.network.route = None;
        app.network.stale = false;
        app.invalidate(TEST);
    }
    if let Some(Ok(_)) = app.take_result(WARM) {
        app.network.stale = false;
    }
    if let Some(Ok(_)) = app.take_result(RECHECK) {
        app.network.stale = false;
    }
    if let Some(Ok(result)) = app.take_result(CHANGE) {
        app.network.stale = true;
        app.network.inventory_loaded = false;
        app.invalidate(TEST);
        if let Some(message) = result["error"].as_str() {
            app.warn(message.to_owned());
        }
    }
    if let Some(Ok(result)) = app.take_result(SAVE) {
        app.network.direct = None;
        app.network.inventory_loaded = false;
        app.network.stale = true;
        app.invalidate(TEST);
        if let Some(msg) = result["error"].as_str() {
            app.warn(msg.to_owned());
        }
    }
    if let Some(Ok(result)) = app.take_result(SCAN) {
        app.network.inventory_loaded = true;
        if let Some(msg) = result["error"].as_str() {
            app.warn(msg.to_owned());
        }
    }
}
fn poll(app: &mut Studio, ui: &Ui, check: &Value) {
    let routing = &check["routing"];
    let paths = [&routing["directPath"], &routing["proxyPath"]];
    let running = check["status"] == "running"
        || paths
            .iter()
            .any(|p| p["state"] == "checking" || p["measuringHops"] == true);
    let expiry = paths
        .iter()
        .filter_map(|p| chrono::DateTime::parse_from_rfc3339(s(p, "expiresAt")).ok())
        .map(|t| {
            (t.to_utc() - chrono::Utc::now())
                .to_std()
                .unwrap_or_default()
        })
        .min();
    let initial = app
        .network
        .first_read
        .get_or_insert_with(Instant::now)
        .elapsed();
    let every = if running {
        Duration::from_millis(850)
    } else if check["status"] == "idle" && initial < Duration::from_secs(15) {
        Duration::from_secs(2)
    } else if let Some(remaining) = expiry {
        remaining
            .max(Duration::from_secs(1))
            .min(Duration::from_secs(15))
    } else {
        app.network.next_read = None;
        return;
    };
    let now = Instant::now();
    let next = app.network.next_read.get_or_insert(now + every);
    *next = (*next).min(now + every);
    if *next <= now && !app.busy("network") && !busy(app) {
        app.network.next_read = Some(now + every);
        app.reload("network", CHECK);
    }
    ui.ctx().request_repaint_after(
        app.network
            .next_read
            .unwrap_or(now + every)
            .saturating_duration_since(now)
            .max(Duration::from_millis(250)),
    );
}
// 代理页的快捷卡与偏好页共用状态、异步请求和网络优化区，不依赖任何页面的标签序号。
pub(super) fn compact(app: &mut Studio, ui: &mut Ui) {
    render(app, ui, false);
}
pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    render(app, ui, true);
}
fn render(app: &mut Studio, ui: &mut Ui, detailed: bool) {
    let frame = ui.ctx().cumulative_frame_nr();
    if frame > app.network.last_frame.saturating_add(1) && !safe_url(app.network.url.trim()) {
        app.network.url.clear();
    }
    app.network.last_frame = frame;
    complete(app);
    app.load("network", CHECK);
    app.load_with(STATUS, DIRECT, json!({"refreshAdapters":false}));
    let check = app.data("network");
    let bypass = app.data(STATUS);
    // 沿用旧版初次展开时加载候选网卡的行为。演示和隔离窗口不枚举真实设备。
    if detailed
        && !app.launch.isolated
        && !app.launch.demo
        && !app.network.inventory_loaded
        && bypass["config"]["mode"] == "physical-nic"
        && !busy(app)
        && !app.busy(STATUS)
    {
        app.network.inventory_loaded = true;
        if arr(&bypass["adapters"]).is_empty() {
            app.action(
                SCAN,
                "GET",
                DIRECT,
                json!({"refreshAdapters":true}),
                "",
                &[STATUS],
            );
        }
    }
    poll(app, ui, &check);
    let waiting = busy(app) || check["status"] == "running";
    if !detailed {
        app.network.highlight = None;
        card(ui, |ui| shortcut(app, ui, &bypass, waiting));
    }
    card(ui, |ui| {
        overview(app, ui, &check, waiting);
        if check["routing"].is_object() {
            ui.add_space(6.);
            policy(app, ui, &check, waiting);
            dns_card(app, ui, &check, waiting);
        }
        advice(app, ui, &check);
        if check["status"] == "completed" {
            ui.separator();
            egui::CollapsingHeader::new("分段耗时和脱敏报告")
                .id_salt("network-evidence")
                .show(ui, |ui| details(ui, &check));
        }
    });
    if !detailed {
        return;
    }
    card(ui, |ui| {
        bypass_card(app, ui, &bypass, waiting);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.strong("AI 文件直连下载（断点续传 / 并行 / 种子）");
            if button(ui, "前往配置").clicked() {
                app.extensions.tab = 3;
                app.go_tab(Page::Settings, 1);
            }
        });
        hint(ui, "为 AI 客户端配置直连下载规则，文件下载不经过应用代理。");
        ui.separator();
        test_card(app, ui, &check, waiting);
    });
}
fn bypass_summary(status: &Value, loading: bool) -> String {
    let cfg = &status["config"];
    if !cfg.is_object() {
        return if loading {
            "正在读取…"
        } else {
            "状态未知"
        }
        .into();
    }
    if cfg["mode"] == "skip-proxy" {
        return "仅跳过系统代理 · 使用系统路由".into();
    }
    let selected = s(&status["selected"], "name");
    if status["bridgeRunning"] == true && !selected.is_empty() {
        return format!("当前网卡：{}", short(selected, 38));
    }
    let name = s(cfg, "interfaceName");
    format!(
        "物理网卡 · {}",
        if name.is_empty() {
            "自动选择".to_owned()
        } else {
            short(name, 38)
        }
    )
}
fn bypass_badge(ui: &mut Ui, status: &Value) {
    let p = palette(ui);
    let cfg = &status["config"];
    if !cfg.is_object() {
        return;
    }
    let (label, color) = if cfg["enabled"] != true {
        ("未启用", p.muted)
    } else if cfg["mode"] == "skip-proxy" {
        ("绕过系统代理", p.good)
    } else if status["bridgeRunning"] == true {
        ("物理网卡已就绪", p.good)
    } else {
        ("已启用 · 待连接", p.warn)
    };
    chip(ui, label, color);
}
fn bypass_switch(app: &mut Studio, ui: &mut Ui, status: &Value, waiting: bool) {
    let mut enabled = status["config"]["enabled"] == true;
    let ready = status["config"]["enabled"].is_boolean()
        && !app.busy(STATUS)
        && app.error(STATUS).is_none();
    ui.add_enabled_ui(ready && !waiting && !app.launch.demo, |ui| {
        if toggle(ui, &mut enabled, "") {
            confirm_bypass(
                app,
                CHANGE,
                if enabled {
                    "启用绕过代理直连？"
                } else {
                    "停用绕过代理直连？"
                },
                json!({"enabled":enabled}),
            );
        }
    })
    .response
    .on_hover_text("启用绕过代理直连");
}
fn shortcut(app: &mut Studio, ui: &mut Ui, status: &Value, waiting: bool) {
    let summary = bypass_summary(status, app.busy(STATUS));
    let description = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.y = 3.;
        ui.label(RichText::new("网络直连（绕过代理）").font(heading(13.5)));
        hint(ui, &summary);
    };
    let mut controls = |ui: &mut Ui| {
        right(ui, |ui| {
            if ui
                .add(
                    Button::new(RichText::new("→  详细设置").font(heading(12.5)))
                        .frame(false)
                        .min_size(vec2(82., 29.)),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                app.go_tab(Page::Settings, 0);
                app.network.reveal(Focus::Bypass);
            }
            bypass_switch(app, ui, status, waiting);
            bypass_badge(ui, status);
        });
    };
    if ui.available_width() >= 490. {
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 267.).max(165.);
            ui.allocate_ui_with_layout(vec2(width, 33.), Layout::top_down(Align::Min), description);
            controls(ui);
        });
    } else {
        ui.vertical(description);
        controls(ui);
    }
    feedback(app, ui, CHANGE);
    if app.error(STATUS).is_some() {
        feedback(app, ui, STATUS);
        if button(ui, "重新读取").clicked() {
            app.invalidate(STATUS);
        }
    }
    if status["config"]["enabled"] == true
        && status["config"]["mode"] == "physical-nic"
        && let Some(message) = status["error"].as_str().filter(|m| !m.is_empty())
    {
        ui.colored_label(palette(ui).warn, message);
    }
}
fn overview(app: &mut Studio, ui: &mut Ui, check: &Value, waiting: bool) {
    let p = palette(ui);
    let busy = waiting || app.busy("network");
    let ready = check["status"] == "completed";
    let stale = app.network.stale;
    let no_samples = check["direct"].is_null() && check["proxy"].is_null();
    let idle = check["status"] == "idle" && no_samples;
    let title = |app: &mut Studio, ui: &mut Ui| {
        ui.horizontal_wrapped(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(16., 16.), Sense::hover());
            draw_icon(ui, rect.center(), 16., Icon::Pulse, p.text);
            app.network
                .focus_title(ui, Focus::Overview, "网络优化", 13.5);
            if busy {
                ui.spinner();
                chip(ui, "正在更新诊断结果", p.accent);
            } else if stale {
                chip(ui, "设置已变更", p.warn);
            }
        });
        let target = if s(check, "targetUrl").is_empty() {
            "当前服务"
        } else {
            s(check, "targetUrl")
        };
        let date = if !s(check, "finishedAt").is_empty() {
            format!(" · {}", time_label(s(check, "finishedAt")))
        } else {
            String::new()
        };
        let note = if idle && !busy {
            " · 尚未诊断"
        } else {
            ""
        };
        hint(ui, &format!("{}{date}{note}", short(target, 48)));
    };
    let buttons = |app: &mut Studio, ui: &mut Ui| {
        ui.horizontal_wrapped(|ui|{
            ui.add_enabled_ui(!busy,|ui|{
                if soft_action(ui,"一键诊断").clicked(){
                    app.confirm("检测当前服务的网络路径？","仅访问当前服务首页和 /v1/models，对照直连路径与已有代理。不会携带模型密钥、提交推理或修改系统网络。启用预选后还会比较官方域名的入口。",
                        RECHECK,"POST",CHECK,json!({}),"网络诊断已完成。",&["network",STATUS]);
                }
            });
            if ready && !s(check,"report").is_empty() {
                ui.add_enabled_ui(!busy&&!app.network.stale,|ui|{
                    if button(ui,"复制脱敏报告").clicked(){copy_report(app,ui,check);}
                });
            }
        });
    };
    if ui.available_width() >= 585. {
        ui.horizontal(|ui| {
            let reserved = if ready { 234. } else { 118. };
            let left = (ui.available_width() - reserved).max(230.);
            ui.allocate_ui_with_layout(vec2(left, 42.), Layout::top_down(Align::Min), |ui| {
                ui.set_min_width(left);
                title(app, ui);
            });
            right(ui, |ui| buttons(app, ui));
        });
    } else {
        title(app, ui);
        buttons(app, ui);
    }
    feedback(app, ui, "network");
    feedback(app, ui, RECHECK);
    if app.error("network").is_some()
        && !app.busy("network")
        && button(ui, "重新读取本地状态").clicked()
    {
        app.reload("network", CHECK);
    }
    if check.is_null() {
        if !app.busy("network") {
            empty(ui, "未取得线路状态", "请重新读取本地结果。");
        }
        return;
    }
    // 未执行检测不等于两次失败，无实测值时不绘制六个空读数。
    if no_samples {
        return;
    }
    ui.add_space(6.);
    if ui.available_width() >= 565. {
        ui.columns(2, |cols| {
            outcome(&mut cols[0], "直连路径", &check["direct"]);
            outcome(&mut cols[1], "已有代理", &check["proxy"]);
        });
    } else {
        outcome(ui, "直连路径", &check["direct"]);
        ui.add_space(6.);
        outcome(ui, "已有代理", &check["proxy"]);
    }
}
fn advice(app: &Studio, ui: &mut Ui, check: &Value) {
    let info = &check["recommendation"];
    let p = palette(ui);
    if app.network.stale {
        ui.colored_label(
            p.warn,
            "直连设置已变更，以上为上次检测结果。请重新诊断后复制报告。",
        );
    } else if !info.is_null() {
        let summary = s(info, "summary");
        let extra = summary
            .strip_prefix(s(&check["routing"], "reason"))
            .unwrap_or(summary);
        if !extra.is_empty() {
            ui.horizontal_wrapped(|ui| {
                if info["needsAttention"] == true {
                    chip(ui, s(info, "title"), p.warn);
                }
                ui.label(extra);
            });
        }
    }
}
fn outcome(ui: &mut Ui, title: &str, item: &Value) {
    let p = palette(ui);
    let (tag, color) = if item.is_null() {
        ("待检测", p.muted)
    } else if item["skipped"] == true {
        ("未测", p.muted)
    } else if item["ok"] != true {
        ("异常", p.bad)
    } else if item["statusCode"] == 401 {
        ("可达 · 需鉴权", p.good)
    } else {
        ("可达", p.good)
    };
    Frame::new()
        .fill(p.faint)
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.strong(title);
                chip(ui, tag, color);
            });
            let description = if !s(item, "error").is_empty() {
                s(item, "error")
            } else {
                s(item, "label")
            };
            hint(
                ui,
                if description.is_empty() {
                    "暂无路径数据"
                } else {
                    description
                },
            );
            if item.is_null() || item["skipped"] == true {
                return;
            }
            ui.add_space(5.0);
            let first = &item["api"][0];
            let again = &item["api"][1];
            let labels = [
                ("API 初次", first),
                (
                    if again["reused"] == true {
                        "API 复用"
                    } else {
                        "API 再次"
                    },
                    again,
                ),
                ("首页", &item["website"]),
            ];
            ui.columns(3, |columns| {
                for (col, (name, sample)) in columns.iter_mut().zip(labels) {
                    hint(col, name);
                    let (v, c) = if sample.is_null() {
                        ("未测".into(), p.muted)
                    } else if sample["ok"] != true {
                        ("失败".into(), p.bad)
                    } else {
                        (ms(&sample["latencyMs"]), p.text)
                    };
                    let r = col.label(RichText::new(v).size(14.5).strong().color(c));
                    if !s(sample, "error").is_empty() {
                        r.on_hover_text(s(sample, "error"));
                    }
                }
            });
        });
}
fn policy(app: &mut Studio, ui: &mut Ui, check: &Value, waiting: bool) {
    let routing = &check["routing"];
    let cfg = &routing["config"];
    let p = palette(ui);
    let current = s(cfg, "mode");
    let mut selected = app
        .network
        .route
        .clone()
        .unwrap_or_else(|| current.to_owned());
    let proxy_available = routing["proxyId"].as_str().is_some();
    let required = routing["proxyRequired"] == true;
    let blocked = |mode: &str| {
        matches!(mode, "direct" | "auto") && required
            || matches!(mode, "proxy" | "auto") && !proxy_available
    };
    ui.horizontal_wrapped(|ui| {
        ui.strong("服务出口");
        // 选中的偏好和正在使用的出口不一定相同；两者都是默认值时不要重复写三次。
        if current != "inherit"
            || selected != current
            || matches!(s(routing, "active"), "direct" | "proxy" | "blocked")
        {
            chip(
                ui,
                active_label(s(routing, "active")),
                if routing["active"] == "blocked" {
                    p.bad
                } else {
                    p.muted
                },
            );
        }
        if required {
            chip(ui, "强制代理", p.warn);
        }
        if routing["proxyExcluded"] == true {
            chip(ui, "代理例外", p.muted);
        }
        ui.add_enabled_ui(!waiting, |ui| {
            let items: Vec<_> = ["inherit", "direct", "proxy", "auto"]
                .into_iter()
                .filter(|v| !blocked(v) || *v == selected)
                .map(|v| (v.to_owned(), mode_label(v).to_owned()))
                .collect();
            ui.allocate_ui_with_layout(
                vec2(164., 32.),
                Layout::left_to_right(Align::Center),
                |ui| {
                    select(ui, "network-policy", &mut selected, &items, "选择出口");
                },
            );
            let reapprove = matches!(selected.as_str(), "proxy" | "auto")
                && routing["proxyId"] != cfg["proxyId"];
            if selected != current || reapprove {
                ui.add_enabled_ui(!blocked(&selected), |ui| {
                    let label = if reapprove && selected == current {
                        "重新确认出口"
                    } else {
                        "应用出口"
                    };
                    if primary(ui, label).clicked() {
                        confirm_route(
                            app,
                            routing,
                            &route_body(&selected, routing, cfg["preselect"] != false),
                        );
                    }
                });
            }
            if current != "inherit" && button(ui, "恢复原设置").clicked() {
                confirm_route(
                    app,
                    routing,
                    &route_body("inherit", routing, cfg["preselect"] != false),
                );
            }
        });
    });
    let reason = s(routing, "reason");
    if !reason.is_empty() {
        hint(ui, reason.strip_prefix("沿用原设置：").unwrap_or(reason));
    }
    if selected == "auto" {
        hint(
            ui,
            "自动模式仅比较 API，至少相差 80 ms 且达到 20% 才切换，保持 5 分钟，故障除外。",
        );
    }
    if blocked(&selected) {
        ui.colored_label(p.warn, "所选出口未获授权或不可用，请重新诊断或恢复原设置。");
    } else if !s(routing, "proxyLabel").is_empty() {
        let time = if s(routing, "selectedAt").is_empty() {
            String::new()
        } else {
            format!(" · 选择时间 {}", time_label(s(routing, "selectedAt")))
        };
        hint(ui, &format!("{}{time}", s(routing, "proxyLabel")));
    }
    feedback(app, ui, APPLY);
    app.network.route = (selected != current).then_some(selected);
}
fn route_body(mode: &str, route: &Value, preselect: bool) -> Value {
    let proxy = matches!(mode, "proxy" | "auto");
    json!({"mode":mode,"allowDirect":matches!(mode,"direct"|"auto"),"allowProxy":proxy,"preselect":preselect,
        "proxyId":if proxy{route["proxyId"].clone()}else{Value::Null}})
}
fn confirm_route(app: &mut Studio, routing: &Value, body: &Value) {
    let mut allowed = Vec::new();
    if body["allowDirect"] == true {
        allowed.push(s(routing, "directLabel"));
    }
    if body["allowProxy"] == true {
        allowed.push(s(routing, "proxyLabel"));
    }
    let label = mode_label(s(body, "mode"));
    let message = if allowed.is_empty() {
        "恢复原有设置，不覆盖下方直连配置。".into()
    } else {
        format!("允许出口：{}。", allowed.join("、"))
    };
    let preselect = if body["preselect"] == true {
        "开启"
    } else {
        "关闭"
    };
    app.confirm(&format!("确认使用“{label}”？"),
        &format!("{message}\n{preselect} DNS 预选和预热。应用后立即进行无模型凭据的诊断，仅影响当前服务的新请求，不更改其他程序或系统网络。"),
        APPLY,"PUT",ROUTE,body.clone(),"已应用服务选路策略。",&["network",STATUS]);
}
fn copy_report(app: &mut Studio, ui: &Ui, check: &Value) {
    let report = s(check, "report");
    if !report.is_empty() {
        ui.ctx().copy_text(report.to_owned());
        app.notice("已复制脱敏网络报告。");
    }
}

fn dns_card(app: &mut Studio, ui: &mut Ui, check: &Value, waiting: bool) {
    let dns = &check["dns"];
    let p = palette(ui);
    let routing = &check["routing"];
    let cfg = &routing["config"];
    if !dns.is_null() {
        ui.horizontal_wrapped(|ui| {
            let color = match s(dns, "kind") {
                "public" => p.good,
                "virtual" | "mixed" | "nonpublic" | "no-record" => p.warn,
                "timeout" | "failed" => p.bad,
                _ => p.muted,
            };
            ui.label(RichText::new("DNS").strong().color(color));
            hint(ui, s(dns, "detail"));
            if dns["durationMs"].is_number() {
                hint(
                    ui,
                    &format!(
                        "IPv4 {} / IPv6 {} · {}",
                        display(&dns["ipv4"]),
                        display(&dns["ipv6"]),
                        ms(&dns["durationMs"])
                    ),
                );
            }
        });
    }
    if dns["tunnelHint"] == true {
        hint(ui, "发现隧道网卡迹象，无法据此确定实际路径。");
    }
    ui.separator();
    let mut enabled = cfg["preselect"] != false;
    ui.horizontal(|ui| {
        ui.strong("DNS 预选与连接预热");
        right(ui, |ui| {
            ui.add_enabled_ui(!waiting, |ui| {
                if toggle(ui, &mut enabled, "") {
                    let mut config = cfg.clone();
                    config["preselect"] = json!(enabled);
                    let action = if enabled {
                        "开启 DNS 预选与连接预热"
                    } else {
                        "关闭 DNS 预选并清除优选缓存"
                    };
                    app.confirm(
                        &format!("{action}？"),
                        "沿用已保存的服务出口，应用后立即重新检测当前服务，不修改系统 DNS。",
                        WARM,
                        "PUT",
                        ROUTE,
                        config,
                        "已更新 DNS 预选设置。",
                        &["network"],
                    );
                }
            });
        });
    });
    hint(
        ui,
        if cfg["preselect"] == false {
            "已关闭额外 DNS 查询和预热，沿用原有解析。"
        } else {
            "仅查询 Phuket 官方域名。分别缓存已允许出口的优选结果，不修改系统 DNS。"
        },
    );
    feedback(app, ui, WARM);
    for key in ["directPath", "proxyPath"] {
        let info = &routing[key];
        if !info.is_object() {
            continue;
        }
        ui.push_id(key, |ui| {
            ui.add_space(3.);
            let summary = path_summary(info);
            if arr(&info["resolvers"]).is_empty() {
                hint(ui, &summary);
            } else {
                egui::CollapsingHeader::new(format!("{summary}　DNS 对比"))
                    .id_salt("resolver-details")
                    .show(ui, |ui| dns_table(ui, info));
            }
        });
    }
}
fn path_summary(view: &Value) -> String {
    let label = path_label(view);
    let proxy = view["route"] == "proxy";
    let reason = match (s(view, "state"), s(view, "reason")) {
        ("ready", _) => {
            let name = resolver(view["selectedResolver"].as_u64(), proxy);
            let reuse = if view["reused"] == true {
                " · 已复用连接"
            } else {
                ""
            };
            return format!(
                "{label}已缓存 {name} 的入口 {}{reuse}",
                display(&view["winner"])
            );
        }
        ("checking", _) => "正在比较可用入口，不阻塞新请求。",
        ("expired", _) => "缓存已过期，下次使用时重新预选。",
        (_, "tunnel") => "检测到隧道或虚拟地址，跳过系统直连预选。",
        (_, "policy") => "当前选路策略未使用此出口缓存。",
        (_, "dns") => "无法确认是公网入口，未加入缓存。",
        (_, "changed") => "无法确认当前网络，未保留上次入口。",
        _ => "未找到经两次验证的入口，保留原连接方式。",
    };
    format!("{label}：{reason}")
}
fn dns_table(ui: &mut Ui, view: &Value) {
    let p = palette(ui);
    let proxy = view["route"] == "proxy";
    ScrollArea::horizontal()
        .id_salt("dns-grid-scroll")
        .show(ui, |ui| {
            Grid::new("dns-grid")
                .num_columns(6)
                .spacing(vec2(16., 7.))
                .striped(true)
                .show(ui, |ui| {
                    for heading in [
                        "解析器",
                        "解析耗时",
                        "最快可用入口",
                        "API 响应",
                        "合计",
                        "到入口跳数",
                    ] {
                        ui.strong(heading);
                    }
                    ui.end_row();
                    for source in arr(&view["resolvers"]) {
                        let selected = view["state"] == "ready"
                            && view["selectedResolver"] == source["resolver"];
                        let name = resolver(source["resolver"].as_u64(), proxy);
                        let matches = |e: &&Value| arr(&source["entries"]).contains(&e["id"]);
                        let best = arr(&view["endpoints"])
                            .iter()
                            .filter(matches)
                            .filter(|e| e["ok"] == true && e["latencyMs"].is_u64())
                            .min_by_key(|e| e["latencyMs"].as_u64());
                        let color = if selected { p.accent } else { p.text };
                        if selected {
                            ui.label(
                                RichText::new(format!("{name} · 已选"))
                                    .strong()
                                    .color(color),
                            );
                        } else {
                            ui.label(name);
                        }
                        ui.label(if proxy && source["resolver"] == 0 {
                            "含在隧道内".to_owned()
                        } else {
                            ms(&source["dnsMs"])
                        });
                        if let Some(best) = best {
                            let family = best["family"]
                                .as_u64()
                                .map(|f| format!(" · IPv{f}"))
                                .unwrap_or_default();
                            ui.colored_label(
                                color,
                                format!("入口 {}{family}", display(&best["id"])),
                            );
                            ui.label(ms(&best["latencyMs"]));
                            let total = best["latencyMs"]
                                .as_u64()
                                .unwrap_or(0)
                                .saturating_add(source["dnsMs"].as_u64().unwrap_or(0));
                            ui.colored_label(color, format!("{total} ms"));
                            let hops = if let Some(h) = best["hops"].as_u64() {
                                format!("{h} 跳")
                            } else if let Some(h) = best["upperBound"].as_u64() {
                                format!("≤ {h} 跳")
                            } else if view["measuringHops"] == true {
                                "检测中".into()
                            } else {
                                "未知".into()
                            };
                            ui.label(hops);
                        } else {
                            let state = match s(source, "result") {
                                "timeout" => "超时",
                                "unsafe" => "非公网，跳过",
                                "ok" if arr(&view["endpoints"])
                                    .iter()
                                    .filter(matches)
                                    .any(|e| e["cutoff"] == true) =>
                                {
                                    "超出等待时间"
                                }
                                "ok" => "未确认",
                                _ => "无记录",
                            };
                            ui.colored_label(p.muted, state);
                            for _ in 0..3 {
                                ui.label("—");
                            }
                        }
                        ui.end_row();
                    }
                });
        });
    hint(
        ui,
        "按解析与首次响应的合计耗时排名，同一入口的测量结果共用。跳数仅作参考。",
    );
    hint(
        ui,
        match s(view, "route") {
            "proxy" => "原有解析时间包含在代理隧道内，代理内部跳数无法从本机确认。",
            "physical" => "通过已选网卡探测；≤ 仅表示跳数上限，目标未回复时显示未知。",
            _ => "只统计已确认到达目标的最后一跳。切换网络或连接失败时会使缓存失效。",
        },
    );
    if !s(view, "expiresAt").is_empty() {
        hint(ui, &format!("有效至 {}", time_label(s(view, "expiresAt"))));
    }
}

fn confirm_bypass(app: &mut Studio, key: &str, title: &str, body: Value) {
    app.confirm(title,
        "仅调整 Phuket Switch 的直连方式，不修改系统 DNS、代理、路由或已部署的下载规则。已开启官方入口预选时会刷新直连缓存。",
        key,"PUT",DIRECT,body,"已保存直连设置。",&[STATUS,"network"]);
}
fn bypass_card(app: &mut Studio, ui: &mut Ui, status: &Value, waiting: bool) {
    let p = palette(ui);
    let config = &status["config"];
    let saved = DirectDraft::saved(config);
    let running = status["bridgeRunning"] == true;
    let restricted = app.data("network")["routing"]["proxyRequired"] == true;
    ui.horizontal_wrapped(|ui| {
        app.network
            .focus_title(ui, Focus::Bypass, "网络直连（绕过代理）", 15.);
        bypass_badge(ui, status);
        ui.add_enabled_ui(!waiting && !app.busy(STATUS) && !app.launch.demo, |ui| {
            if button(ui, "刷新网卡").clicked() {
                app.action(
                    SCAN,
                    "GET",
                    DIRECT,
                    json!({"refreshAdapters":true}),
                    "已刷新本机网卡信息。",
                    &[STATUS],
                );
            }
        });
    });
    for key in [STATUS, SCAN, SAVE, CHANGE] {
        feedback(app, ui, key);
    }
    if config.is_null() {
        if !app.busy(STATUS) && button(ui, "重新读取直连设置").clicked() {
            app.invalidate(STATUS);
        }
        return;
    }
    if let Some(message) = status["error"].as_str().filter(|v| !v.is_empty()) {
        ui.colored_label(p.warn, message);
        if saved.mode == "physical-nic" {
            hint(ui, "可改用“仅跳过系统代理”，系统路由仍可能经过 TUN。");
        } else {
            hint(ui, "网卡检测不影响“仅跳过系统代理”模式。");
        }
    }
    ui.add_enabled_ui(!waiting, |ui| {
        ui.horizontal(|ui| {
            ui.strong("启用绕过代理直连");
            right(ui, |ui| {
                bypass_switch(app, ui, status, waiting);
            });
        });
        hint(
            ui,
            if restricted {
                "当前服务受强制代理策略约束，不会因开启直连而绕过代理。"
            } else {
                "仅控制本应用原有直连方式。上方服务专用策略优先，系统路由可能经过 TUN。"
            },
        );
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.strong("直连模式");
            for (mode, label) in [
                ("physical-nic", "物理网卡直连（绕过代理 + TUN）"),
                ("skip-proxy", "仅跳过系统代理"),
            ] {
                if ui.selectable_label(saved.mode == mode, label).clicked() && saved.mode != mode {
                    confirm_bypass(
                        app,
                        CHANGE,
                        &format!("切换为“{label}”？"),
                        json!({"mode":mode}),
                    );
                }
            }
        });
    });
    if saved.mode != "physical-nic" {
        return;
    }
    hint(
        ui,
        "在本应用内将 DNS 和连接绑定到所选网卡。所选网卡不可用时，不改走其他直连方式。",
    );
    let mut draft = app.network.direct.clone().unwrap_or_else(|| saved.clone());
    draft.enabled = saved.enabled;
    draft.mode.clone_from(&saved.mode);
    let (field, auto, rank) = if cfg!(target_os = "macos") {
        (
            "物理网卡（Wi-Fi / 有线网卡）",
            "自动选择（优先 IPv4、按路由优先级）",
            "路由优先级",
        )
    } else {
        ("物理网卡", "自动选择（优先 IPv4、按跃点数）", "跃点数")
    };
    let mut options = vec![(String::new(), auto.to_owned())];
    for item in arr(&status["adapters"]) {
        let name = s(item, "name");
        if name.is_empty() || options.iter().any(|(k, _)| k == name) {
            continue;
        }
        let address = if item["ipv4"].is_string() {
            s(item, "ipv4")
        } else {
            s(item, "ipv6")
        };
        let metric = item["metric"]
            .as_u64()
            .map(|n| format!(" · {rank} {n}"))
            .unwrap_or_default();
        options.push((
            name.into(),
            format!("{} · {address}{metric}", short(name, 32)),
        ));
    }
    for name in [&saved.adapter, &draft.adapter] {
        if !name.is_empty() && !options.iter().any(|(n, _)| n == name) {
            let note = if app.network.inventory_loaded {
                "未检测到"
            } else {
                "已保存"
            };
            options.push((name.clone(), format!("{}（{note}）", short(name, 34))));
        }
    }
    ui.add_enabled_ui(!waiting, |ui| {
        let adapter = |ui: &mut Ui, name: &mut String| {
            ui.label(field);
            select(ui, "direct-adapter", name, &options, auto);
        };
        let dns = |ui: &mut Ui, text: &mut String| {
            ui.label("DNS 服务器（可选）");
            input(ui, text, "例如 223.5.5.5, 119.29.29.29");
            hint(ui, "留空时自动使用物理网卡 DNS。");
        };
        if ui.available_width() >= 555. {
            ui.columns(2, |cols| {
                adapter(&mut cols[0], &mut draft.adapter);
                dns(&mut cols[1], &mut draft.dns);
            });
        } else {
            adapter(ui, &mut draft.adapter);
            dns(ui, &mut draft.dns);
        }
        if !draft.valid() {
            ui.colored_label(p.bad, "最多指定 4 个 IPv4 或 IPv6 地址，用逗号或空格分隔。");
        }
        let changed = draft != saved;
        let retry = saved.enabled && !running && !changed;
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui((changed || retry) && draft.valid(), |ui| {
                if primary(
                    ui,
                    if retry {
                        "重试绑定物理网卡"
                    } else {
                        "保存网卡与 DNS"
                    },
                )
                .clicked()
                {
                    confirm_bypass(
                        app,
                        SAVE,
                        if retry {
                            "重新绑定所选网卡？"
                        } else {
                            "保存网卡与 DNS？"
                        },
                        draft.body(),
                    );
                }
            });
            if changed && button(ui, "放弃更改").clicked() {
                draft = saved.clone();
            }
        });
    });
    app.network.direct = (draft != saved).then_some(draft);
    ui.separator();
    let selected = &status["selected"];
    if selected.is_object() {
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!(
                "{}：{}",
                if running {
                    "当前网卡"
                } else {
                    "候选网卡"
                },
                short(s(selected, "name"), 48)
            ));
            if running {
                chip(ui, "物理直连已就绪", p.good);
            }
        });
        hint(
            ui,
            &format!(
                "IPv4：{} · IPv6：{}",
                display(&selected["ipv4"]),
                display(&selected["ipv6"])
            ),
        );
        let servers = list(&selected["dnsServers"]);
        hint(
            ui,
            &format!(
                "网关：{} · DNS：{}",
                display(&selected["gateway"]),
                if servers.is_empty() { "—" } else { &servers }
            ),
        );
    } else if app.busy(SCAN) {
        hint(ui, "正在检测物理网卡…");
    } else if app.network.inventory_loaded {
        hint(ui, "未检测到候选网卡。");
    } else {
        hint(ui, "点击“刷新网卡”读取本机物理网卡。");
    }
}
fn test_card(app: &mut Studio, ui: &mut Ui, check: &Value, waiting: bool) {
    let p = palette(ui);
    ui.strong("测试地址（可选）");
    hint(
        ui,
        "发送一次不含模型密钥的 GET，不跟随重定向。低于 500 的 HTTP 状态表示路径可达，不代表鉴权成功。",
    );
    let target = s(check, "targetUrl");
    let edited = ui
        .add_enabled_ui(!app.busy(TEST), |ui| {
            input(
                ui,
                &mut app.network.url,
                if target.is_empty() {
                    "留空使用默认服务地址"
                } else {
                    target
                },
            )
        })
        .inner;
    if edited.changed() {
        app.invalidate(TEST);
    }
    if edited.lost_focus()
        && !app.network.url.trim().is_empty()
        && !safe_url(app.network.url.trim())
    {
        app.network.url.clear();
        app.warn("地址格式不正确或可能含有凭据，已清空，未发送请求。");
        return;
    }
    let raw = app.network.url.trim();
    let valid = raw.is_empty() || safe_url(raw);
    if !valid {
        ui.colored_label(
            p.warn,
            "仅可填写不含用户名、密码、查询串或片段的 HTTP(S) 地址。",
        );
    }
    let params = if raw.is_empty() {
        json!({})
    } else {
        json!({"url":raw})
    };
    let origin = if raw.is_empty() {
        if target.is_empty() {
            "默认服务".to_owned()
        } else {
            target.to_owned()
        }
    } else {
        url::Url::parse(raw)
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_default()
    };
    ui.add_enabled_ui(!waiting && valid, |ui| {
        if button(ui, "测试当前路径").clicked() {
            app.confirm(
                "发送一次路径测试？",
                &format!(
                    "将通过当前生效的策略访问 {}。仅测试可达性，不执行模型调用。",
                    short(&origin, 100)
                ),
                TEST,
                "POST",
                PROBE,
                params,
                "路径探测已完成。",
                &[STATUS],
            );
        }
    });
    if app.network.direct.is_some() || app.network.route.is_some() {
        hint(ui, "当前表单有未应用的更改；测试使用已保存的设置。");
    }
    feedback(app, ui, TEST);
    let result = app.data(TEST);
    if result["ok"].is_boolean() && !app.busy(TEST) && app.error(TEST).is_none() {
        let tested = s(&result, "targetOrigin");
        if !tested.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.strong("实测目标");
                ui.add(
                    Label::new(RichText::new(tested).monospace())
                        .wrap()
                        .selectable(true),
                );
            });
        }
        ui.horizontal_wrapped(|ui| {
            if result["ok"] == true {
                chip(ui, "可达", p.good);
            } else {
                chip(ui, "失败", p.bad);
            }
            if let Some(code) = result["statusCode"].as_u64() {
                ui.strong(format!("HTTP {code}"));
            }
            ui.strong(ms(&result["latencyMs"]));
            hint(
                ui,
                if result["bypassUsed"] != true {
                    "未指定直连"
                } else if result["mode"] == "physical-nic" {
                    if result["statusCode"].is_number() {
                        "已使用物理网卡直连"
                    } else {
                        "已指定物理网卡"
                    }
                } else {
                    "系统路由，可能经 TUN"
                },
            );
            if !s(&result["route"], "name").is_empty() {
                hint(ui, &short(s(&result["route"], "name"), 32));
            }
            if !s(&result, "testedAt").is_empty() {
                hint(ui, &time_label(s(&result, "testedAt")));
            }
        });
        if let Some(message) = result["error"].as_str() {
            ui.colored_label(p.bad, message);
        }
    }
}
fn safe_url(raw: &str) -> bool {
    raw.len() <= 4096
        && !raw
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
        && raw.split_once("://").is_some_and(|(_, tail)| {
            tail.split('/')
                .next()
                .is_some_and(|s| !s.is_empty() && !s.contains('@'))
        })
        && url::Url::parse(raw).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.has_host()
                && u.port() != Some(0)
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
        })
}
fn details(ui: &mut Ui, check: &Value) {
    let p = palette(ui);
    ScrollArea::horizontal()
        .id_salt("network-measurements")
        .show(ui, |ui| {
            Grid::new("network-measure-grid")
                .spacing(vec2(14., 8.))
                .striped(true)
                .show(ui, |ui| {
                    for heading in [
                        "出口",
                        "探测",
                        "HTTP",
                        "总耗时",
                        "解析",
                        "建连",
                        "隧道",
                        "TLS",
                        "等响应",
                        "连接",
                    ] {
                        ui.strong(heading);
                    }
                    ui.end_row();
                    for (key, label) in [("direct", "直连"), ("proxy", "代理")] {
                        let item = &check[key];
                        if item["skipped"] == true || item.is_null() {
                            continue;
                        }
                        for (desc, row) in [
                            ("API 初次", &item["api"][0]),
                            ("API 再次", &item["api"][1]),
                            ("首页", &item["website"]),
                        ] {
                            if row.is_null() {
                                continue;
                            }
                            ui.label(label);
                            ui.label(desc);
                            let code = display(&row["statusCode"]);
                            let link = ui.colored_label(
                                if row["ok"] == true { p.good } else { p.bad },
                                code,
                            );
                            if !s(row, "error").is_empty() {
                                link.on_hover_text(s(row, "error"));
                            }
                            for field in [
                                "latencyMs",
                                "dnsMs",
                                "connectMs",
                                "tunnelMs",
                                "tlsMs",
                                "waitMs",
                            ] {
                                ui.label(ms(&row[field]));
                            }
                            ui.label(if row["reused"] == true {
                                "复用"
                            } else {
                                "新建"
                            });
                            ui.end_row();
                        }
                    }
                });
        });
    hint(
        ui,
        "总耗时计算到响应头为止。复用连接无需重新建连或握手；未测或不适用的阶段显示“—”。",
    );
    let report = s(check, "report");
    if !report.is_empty() {
        ScrollArea::vertical()
            .id_salt("network-report-scroll")
            .max_height(300.)
            .show(ui, |ui| {
                ui.add(
                    Label::new(RichText::new(report).size(13.))
                        .wrap()
                        .selectable(true),
                );
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_description_uses_only_saved_or_live_interface() {
        assert_eq!(bypass_summary(&Value::Null, true), "正在读取…");
        assert_eq!(bypass_summary(&Value::Null, false), "状态未知");
        let mut status = json!({"config":{"mode":"physical-nic","interfaceName":""},"selected":{"name":"网卡甲","ipv4":"192.0.2.51"}});
        assert_eq!(bypass_summary(&status, false), "物理网卡 · 自动选择");
        status["config"]["interfaceName"] = json!("网卡乙");
        assert_eq!(bypass_summary(&status, false), "物理网卡 · 网卡乙");
        status["bridgeRunning"] = json!(true);
        assert_eq!(bypass_summary(&status, false), "当前网卡：网卡甲");
        status["config"]["mode"] = json!("skip-proxy");
        assert_eq!(
            bypass_summary(&status, false),
            "仅跳过系统代理 · 使用系统路由"
        );
    }
    #[test]
    fn direct_form_and_route_permissions() {
        let mut draft = DirectDraft::saved(
            &json!({"enabled":true,"mode":"physical-nic","interfaceName":"模拟网卡","dnsServers":[]}),
        );
        draft.dns = "192.0.2.1， 2001:db8::1".into();
        assert!(draft.valid());
        assert_eq!(
            draft.body()["dnsServers"],
            json!(["192.0.2.1", "2001:db8::1"])
        );
        draft.dns = "http://不允许".into();
        assert!(!draft.valid());
        let r = json!({"proxyId":"a".repeat(24)});
        for (mode, d, p) in [
            ("direct", true, false),
            ("proxy", false, true),
            ("auto", true, true),
            ("inherit", false, false),
        ] {
            let body = route_body(mode, &r, false);
            assert_eq!(body["allowDirect"], d);
            assert_eq!(body["allowProxy"], p);
            assert_eq!(body["proxyId"].is_string(), p);
            assert_eq!(body["preselect"], false);
        }
    }
    #[test]
    fn probe_input_does_not_accept_query_secrets() {
        assert!(safe_url("https://service.native.invalid/health"));
        for raw in [
            "ftp://x",
            "https://@host",
            "https://name:fixture@host",
            "https://host?code=private",
            "https://host/#token",
            "https://host:0",
        ] {
            assert!(!safe_url(raw));
        }
    }
}
