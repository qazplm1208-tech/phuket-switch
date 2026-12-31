//! 原生界面。视图只持有可展示结果，不在绘制回调里做网络或磁盘 I/O。
mod connection;
mod glass;
mod glass_store;
mod instance;
mod log_report;
mod log_snapshot;
mod providers;
mod proxy;
mod settings;
mod shell;
#[cfg(test)]
mod tests;
mod theme;
mod thread_activity;
mod tray;
#[cfg(windows)]
mod tray_loop;
mod usage;
pub use instance::wake;

mod assistant;
mod extensions;
mod feedback;
mod groups;
mod lab;
mod network;
mod routes;

use crate::{APPS, Core, VERSION, protocol_for};
use eframe::egui::{
    self, Align, Align2, Button, Color32, ComboBox, CornerRadius, FontId, Frame, Grid, Id, Label,
    Layout, Margin, Pos2, Rect, Response, RichText, ScrollArea, Sense, Slider, Stroke, TextEdit,
    Ui, Vec2, pos2, vec2,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use theme::*;

#[derive(Default)]
pub struct Launch {
    pub demo: bool,
    pub dark: bool,
    pub page: Option<String>,
    pub capture: Option<PathBuf>,
    pub ready: Option<PathBuf>,
    pub quit_after: Option<u64>,
    pub isolated: bool,
    pub preview: bool,
}
impl Launch {
    fn use_tray(&self) -> bool {
        !self.isolated
            || (!self.demo
                && self.capture.is_none()
                && std::env::var_os("PHUKET_QA_TRAY").is_some())
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Page {
    #[default]
    Providers,
    Assistant,
    Groups,
    Usage,
    Monitor,
    Proxy,
    Lab,
    Settings,
}
const PAGES: [(Page, &str, &str, Icon); 8] = [
    (Page::Providers, "供应商", "providers", Icon::Stack),
    (Page::Assistant, "AI 配置助手", "assistant", Icon::Wand),
    (Page::Groups, "分组与密钥", "groups", Icon::Key),
    (Page::Usage, "用量", "usage", Icon::Chart),
    (Page::Monitor, "通道监控", "monitor", Icon::Pulse),
    (Page::Proxy, "本地代理", "proxy", Icon::Plug),
    (Page::Lab, "测速实验", "lab", Icon::Speed),
    (Page::Settings, "扩展与设置", "settings", Icon::Settings),
];
fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn arr(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn display(v: &Value) -> String {
    match v {
        Value::String(t) if !t.trim().is_empty() => t.to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => {
            if *b {
                "是".into()
            } else {
                "否".into()
            }
        }
        _ => "—".into(),
    }
}
fn app_name(slug: &str) -> &'static str {
    match slug {
        "claude" | "claude-desktop" => "Claude Code",
        "codex" => "Codex",
        "gemini" => "Gemini CLI",
        "gpt-native" => "GPT Native",
        "antigravity" => "Antigravity CLI",
        "deepseek-harness" => "DeepSeek Harness",
        _ => "未指定",
    }
}
fn protocol_name(slug: &str) -> &'static str {
    match slug {
        "openai-responses" => "OpenAI Responses",
        "anthropic-messages" => "Claude Messages",
        "gemini-native" => "Gemini 原生",
        "openai-completions" => "Chat Completions",
        _ => "未指定",
    }
}
fn short(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.into()
    } else {
        let mut t: String = text.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}
fn time_label(t: &str) -> String {
    if t.is_empty() {
        return "—".into();
    }
    chrono::DateTime::parse_from_rfc3339(t)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|_| short(t, 24))
}

struct Query {
    key: String,
    method: String,
    path: String,
    params: Value,
    success: String,
    refresh: Vec<String>,
    generation: u64,
}
const REPLY_BATCH: usize = 64;
struct Reply {
    key: String,
    path: String,
    generation: u64,
    success: String,
    refresh: Vec<String>,
    done: crate::Result<Value>,
}
#[derive(Default)]
struct Cache {
    value: Option<Arc<Value>>,
    failure: Option<crate::Error>,
    busy: bool,
    received: bool,
    generation: u64,
}
struct Confirm {
    title: String,
    body: String,
    query: Query,
    api_consent: Option<bool>,
}
struct Studio {
    appearance: glass::Appearance,
    #[cfg(windows)]
    corners: Option<instance::WindowCorners>,
    core: Core,
    launch: Launch,
    cache: HashMap<String, Cache>,
    log_snapshot: log_snapshot::State,
    rx: mpsc::Receiver<Reply>,
    tx: mpsc::Sender<Reply>,
    ctx: egui::Context,
    page: Page,
    tab: usize,
    client: String,
    modal: Option<Confirm>,
    message: Option<(String, bool, Instant)>,
    tutorial: bool,
    guide: usize,
    search: Option<shell::QuickFind>,
    exit_confirm: bool,
    connection: connection::State,
    providers: providers::State,
    assistant: assistant::State,
    groups: groups::State,
    feedback_box: feedback::State,
    usage: usage::State,
    thread_activity: thread_activity::Activity,
    lab: lab::State,
    proxy: proxy::State,
    routes: routes::State,
    settings: settings::State,
    network: network::State,
    extensions: extensions::State,
    wake: Arc<std::sync::atomic::AtomicBool>,
    tray: Option<tray::NativeTray>,
    quit: bool,
    hidden: bool,
    ready: bool,
    data_epoch: u64,
    started: Instant,
    frame_count: u64,
    requested_capture: bool,
    last_poll: Instant,
    update_tick: Instant,
    account_tick: Instant,
    account_owner: Option<i64>,
    dark: bool,
    theme: String,
}

impl Studio {
    fn new(cc: &eframe::CreationContext<'_>, core: Core, mut launch: Launch) -> Self {
        let ctx = cc.egui_ctx.clone();
        load_fonts(&ctx);
        core.events.listen(&ctx);
        let settings = core.db.get("settings").unwrap_or_default();
        let theme = if launch.dark {
            "dark"
        } else {
            s(&settings, "theme")
        }
        .to_owned();
        let dark = match theme.as_str() {
            "light" => false,
            "dark" => true,
            _ => ctx.system_theme() == Some(egui::Theme::Dark),
        };
        set_style(&ctx, dark);
        let (tx, rx) = mpsc::channel();
        let page_arg = launch.page.take().unwrap_or_default();
        let (slug, tab) = page_arg
            .split_once(':')
            .map(|(a, b)| (a, b.parse::<usize>().unwrap_or(0)))
            .unwrap_or((&page_arg, 0));
        let page = PAGES
            .iter()
            .find(|(_, _, id, _)| *id == slug)
            .map(|(p, _, _, _)| *p)
            .unwrap_or_default();
        let tutorial = slug == "guide"
            || (!launch.isolated
                && core
                    .db
                    .get("nativeTutorial")
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .as_deref()
                    != Some(VERSION));
        let window = instance::Window::capture(cc);
        let tray = if launch.use_tray() {
            tray::NativeTray::new(&ctx, window)
        } else {
            None
        };
        let wake = instance::listen(&ctx, window, &core.data, core.shutdown.clone());
        let mut result = Self {
            appearance: glass::Appearance::new(
                &ctx,
                &core.data,
                launch.demo && launch.capture.is_some(),
            ),
            #[cfg(windows)]
            corners: instance::WindowCorners::capture(window),
            wake,
            core,
            log_snapshot: log_snapshot::State::new(launch.demo),
            launch,
            ctx,
            tx,
            rx,
            cache: Default::default(),
            page,
            tab,
            client: "codex".into(),
            modal: None,
            message: None,
            tutorial,
            guide: 0,
            search: None,
            exit_confirm: false,
            connection: Default::default(),
            providers: Default::default(),
            assistant: Default::default(),
            groups: Default::default(),
            feedback_box: Default::default(),
            usage: Default::default(),
            thread_activity: Default::default(),
            lab: Default::default(),
            proxy: Default::default(),
            routes: Default::default(),
            settings: Default::default(),
            network: Default::default(),
            extensions: Default::default(),
            tray,
            quit: false,
            hidden: false,
            ready: false,
            data_epoch: 0,
            started: Instant::now(),
            frame_count: 0,
            requested_capture: false,
            last_poll: Instant::now(),
            update_tick: Instant::now(),
            account_tick: Instant::now(),
            account_owner: None,
            dark,
            theme,
        };
        result.put("settings", settings);
        if let Ok(value) = result.core.db.get("fastMode") {
            result.put("fast", value)
        }
        if let Ok(value) = result.core.proxy_status() {
            result.put("status", value)
        }
        if result.launch.demo {
            result.demo();
            match slug {
                "quota" => {
                    result.page = Page::Usage;
                    result.tab = 1;
                }
                "feedback" => result.feedback_box.open("other"),
                "editor" => result.edit_provider(None),
                "search" => result.search = Some(shell::QuickFind::default()),
                "edit-existing" => {
                    let examples = result.data("providers");
                    result.edit_provider(arr(&examples).first());
                }
                _ => {}
            }
        }
        if result.page == Page::Settings && !page_arg.contains(':') {
            result.tab = 1;
        }
        if result.launch.isolated && slug == "appearance" {
            result.appearance.open();
        }
        if result.page == Page::Settings && result.tab >= 3 {
            result.extensions.tab = (result.tab - 3).min(6);
            result.tab = 1;
        }
        result
    }
    fn put(&mut self, key: &str, value: Value) {
        self.cache.insert(
            key.into(),
            Cache {
                value: Some(Arc::new(value)),
                ..Default::default()
            },
        );
    }
    fn data(&self, key: &str) -> Arc<Value> {
        static EMPTY: std::sync::LazyLock<Arc<Value>> =
            std::sync::LazyLock::new(|| Arc::new(Value::Null));
        self.cache
            .get(key)
            .and_then(|entry| entry.value.clone())
            .unwrap_or_else(|| EMPTY.clone())
    }
    fn error(&self, key: &str) -> Option<String> {
        self.cache
            .get(key)
            .and_then(|v| v.failure.as_ref().map(|e| e.message.clone()))
    }
    fn busy(&self, key: &str) -> bool {
        self.cache.get(key).is_some_and(|v| v.busy)
    }
    fn take_result(&mut self, key: &str) -> Option<crate::Result<Value>> {
        let entry = self.cache.get_mut(key)?;
        if !entry.received {
            return None;
        }
        entry.received = false;
        Some(if let Some(e) = &entry.failure {
            Err(e.clone())
        } else {
            Ok(entry.value.as_deref().cloned().unwrap_or_default())
        })
    }
    fn invalidate(&mut self, key: &str) {
        if matches!(key, "logs" | "auth") {
            log_report::cancel(self);
        }
        if matches!(key, "providers" | "overview" | "status") {
            connection::invalidate(self);
        }
        if key == log_snapshot::KEY {
            self.log_snapshot.invalidate();
            self.lab.clear_local_health();
        }
        self.cache.remove(key);
        self.ctx.request_repaint();
    }
    fn show_notice(&mut self, text: String, err: bool) {
        self.proxy.report_notice = false;
        self.message = Some((short(&crate::redact(&text), 210), err, Instant::now()));
        self.ctx.request_repaint();
    }
    fn notice(&mut self, text: impl Into<String>) {
        self.show_notice(text.into(), false)
    }
    fn warn(&mut self, text: impl Into<String>) {
        self.show_notice(text.into(), true)
    }
    fn feedback(&self, ui: &mut Ui, key: &str) {
        if self.busy(key) {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.));
                hint(ui, "正在处理…");
            });
        } else if let Some(e) = self.error(key) {
            ui.colored_label(palette(ui).bad, e);
        }
    }
    fn goto(&mut self, page: Page) {
        if page == Page::Settings {
            self.extensions.tab = 0;
            self.go_tab(page, 1);
        } else {
            self.go_tab(page, 0)
        }
    }
    fn go_tab(&mut self, page: Page, tab: usize) {
        if self.page == Page::Assistant && (page != self.page || tab != self.tab) {
            assistant::inspection::leave(self);
        }
        if self.page == Page::Proxy && self.tab == 5 {
            self.log_snapshot.recovery.leave();
            log_report::cancel(self);
            self.proxy.leave_usage_logs(&self.ctx);
        }
        if page == Page::Usage && tab == 1 && (self.page != page || self.tab != tab) {
            usage::recheck_accounts(self, true);
        }
        if page == Page::Settings && tab == 2 {
            self.invalidate("updates");
        }
        if self.page == Page::Usage && (page != self.page || tab != self.tab) {
            usage::clear_threads(self);
        }
        if self.page != page {
            if self.page == Page::Groups {
                self.groups.clear_sensitive();
            }
            if self.page == Page::Providers {
                self.providers.clear_sensitive();
            }
            if self.page == Page::Settings {
                self.extensions.clear_sensitive();
            }
            if self.page == Page::Assistant {
                self.assistant.clear_sensitive();
            }
            if self.page == Page::Lab {
                self.lab.clear_sensitive();
            }
            if self.page == Page::Proxy {
                self.routes.close_review();
                self.proxy.clear_binding();
            }
            if !self.launch.demo && page == Page::Providers {
                self.invalidate("overview");
                self.invalidate("providers");
            }
            if !self.launch.demo && page == Page::Assistant {
                self.invalidate(assistant::BACKUPS);
            }
            if !self.launch.demo && page == Page::Proxy {
                self.invalidate("status");
            }
            if matches!(page, Page::Usage | Page::Monitor | Page::Proxy) {
                log_snapshot::defer(self);
            }
        }
        self.search = None;
        self.page = page;
        self.tab = tab;
        self.ctx.request_repaint();
    }
    fn open_url(&mut self, raw: &str) {
        let Ok(u) = url::Url::parse(raw) else {
            self.warn("链接无效。");
            return;
        };
        if !matches!(u.scheme(), "http" | "https")
            || !u.username().is_empty()
            || u.password().is_some()
        {
            self.warn("不支持此链接。");
            return;
        }
        if self.launch.demo {
            self.notice("演示模式不打开外部链接。");
            return;
        }
        if webbrowser::open(u.as_str()).is_err() {
            self.warn("无法打开系统浏览器。");
        }
    }
    fn load(&mut self, key: &str, path: &str) {
        self.load_with(key, path, json!({}))
    }
    fn load_with(&mut self, key: &str, path: &str, params: Value) {
        if !self.cache.contains_key(key) {
            self.request(key, "GET", path, params)
        }
    }
    fn reload(&mut self, key: &str, path: &str) {
        self.request(key, "GET", path, json!({}))
    }
    fn request(&mut self, key: &str, method: &str, path: &str, params: Value) {
        self.action(key, method, path, params, "", &[])
    }
    fn query(
        key: &str,
        method: &str,
        path: &str,
        params: Value,
        ok: &str,
        refresh: &[&str],
    ) -> Query {
        Query {
            key: key.to_owned(),
            method: method.into(),
            path: path.into(),
            params,
            success: ok.into(),
            refresh: refresh.iter().map(|v| (*v).to_owned()).collect(),
            generation: 0,
        }
    }
    fn action(
        &mut self,
        key: &str,
        method: &str,
        path: &str,
        params: Value,
        ok: &str,
        refresh: &[&str],
    ) {
        self.send(Self::query(key, method, path, params, ok, refresh))
    }
    #[allow(clippy::too_many_arguments)]
    fn confirm(
        &mut self,
        title: &str,
        description: &str,
        key: &str,
        method: &str,
        path: &str,
        params: Value,
        ok: &str,
        refresh: &[&str],
    ) {
        if !self.busy(key) && self.modal.is_none() {
            self.modal = Some(Confirm {
                title: title.to_owned(),
                body: description.to_owned(),
                query: Self::query(key, method, path, params, ok, refresh),
                api_consent: None,
            });
        }
    }
    fn send(&mut self, mut job: Query) {
        if self.busy(&job.key) {
            return;
        }
        if (job.key == log_snapshot::CLEAR
            || job.method == "DELETE" && job.path == "/api/proxy/logs")
            && !log_snapshot::begin_clear(self, &job)
        {
            return;
        }
        // 演示数据是只读视图，刷新时不能被空白临时库覆盖。
        if self.launch.demo
            && job.method == "GET"
            && matches!(
                job.key.as_str(),
                "providers"
                    | "overview"
                    | "logs"
                    | "fast"
                    | "status"
                    | "auth"
                    | "accounts"
                    | "keys"
                    | "groups"
            )
        {
            self.demo();
            return;
        }
        self.data_epoch += 1;
        job.generation = self.data_epoch;
        if (job.key == assistant::RESCUE && !assistant::inspection::begin(self, &job))
            || !thread_activity::begin(self, &job)
            || (job.key == lab::speed::KEY && !lab::speed::begin(self, &job))
        {
            return;
        }
        let cache = self.cache.entry(job.key.clone()).or_default();
        cache.generation = job.generation;
        // 旧记录正在重试时，失败提示一直保留到新一轮核对成功。
        if job.key != log_snapshot::KEY {
            cache.failure = None;
        }
        cache.busy = true;
        cache.received = false;
        #[cfg(test)]
        if job.key == log_snapshot::CLEAR
            && let Some(sink) = &self.log_snapshot.clear_requests
        {
            if sink.send(job).is_err() {
                cache.busy = false;
            }
            return;
        }
        #[cfg(test)]
        if matches!(
            job.key.as_str(),
            assistant::RESCUE | log_report::inspection::GLOBAL
        ) && let Some(sink) = &self.assistant.rescue_requests
        {
            if sink.send(job).is_err() {
                cache.busy = false;
            }
            return;
        }
        #[cfg(test)]
        if job.key == log_snapshot::KEY
            && let Some(sink) = &self.log_snapshot.requests
        {
            if sink.send(job).is_err() {
                cache.busy = false;
            }
            return;
        }
        #[cfg(test)]
        if job.key == lab::speed::KEY
            && let Some(sink) = &self.lab.speed_requests
        {
            if sink.send(job).is_err() {
                cache.busy = false;
            }
            return;
        }
        #[cfg(test)]
        if job.key == log_report::KEY
            && let Some(sink) = &self.proxy.report_requests
        {
            if sink.send(job).is_err() {
                cache.busy = false;
            }
            return;
        }
        let core = self.core.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        #[cfg(windows)]
        let window = self.tray.as_ref().map(|tray| tray.window);
        let demo = self.launch.demo;
        let sample = if demo && job.method == "GET" {
            job.path
                .strip_prefix("/api/providers/")
                .and_then(|tail| tail.strip_suffix("/preview-diff"))
                .and_then(|id| {
                    arr(&self.data("providers"))
                        .iter()
                        .find(|v| v["id"] == id)
                        .cloned()
                })
        } else {
            None
        };
        // 任务完成由消息唤醒静止窗口；视图不会阻塞等待网络或向自身 HTTP 端口轮询。
        tokio::spawn(async move {
            let Query {
                key,
                method,
                path,
                params,
                success,
                refresh,
                generation,
            } = job;
            let task = async {
                if let Some(mut sample) = sample {
                    // 只构造预览，不把示例供应商或占位凭据存入临时库。
                    sample["apiKey"] = json!("demo-preview-placeholder");
                    let mut diff = crate::configs::preview(&core, &sample)?;
                    diff["warnings"] = json!(["以下内容来自演示供应商，不会写入任何客户端。"]);
                    return Ok(diff);
                }
                if demo
                    && path != "/api/desktop/feedback/preview"
                    && (method != "GET"
                        || path.starts_with("/api/phuket/")
                        || path.starts_with("/api/monitors")
                        || path.starts_with("/api/desktop/accounts")
                        || path.starts_with("/api/diagnostics/"))
                {
                    return Err(crate::Error::bad("演示模式不执行真实配置或外部请求。"));
                }
                core.call(&method, &path, params).await
            };
            let result = tokio::select! {_=core.shutdown.cancelled()=>return,r=task=>r};
            let result = if key == lab::speed::KEY {
                lab::speed::metrics_only(result)
            } else {
                result
            };
            let _ = tx.send(Reply {
                key,
                path,
                done: result,
                generation,
                success,
                refresh,
            });
            #[cfg(windows)]
            if window.is_some_and(instance::Window::notify_hidden) {
                return;
            }
            ctx.request_repaint();
        });
    }
    fn drain(&mut self) -> usize {
        let replies = self.rx.try_iter().take(REPLY_BATCH).collect::<Vec<_>>();
        let count = replies.len();
        for mut result in replies {
            if result.key == log_snapshot::CLEAR {
                log_snapshot::cleared(self, result);
                continue;
            }
            if result.key == log_report::inspection::GLOBAL {
                log_report::inspection::receive(self, result);
                continue;
            }
            if result.key == assistant::RESCUE && assistant::inspection::receive(self, &mut result)
            {
                continue;
            }
            if result.key == log_snapshot::KEY {
                log_snapshot::receive(self, result);
                continue;
            }
            if result.key == lab::speed::KEY {
                lab::speed::receive(self, result);
                continue;
            }
            // 范围报告只进入当前预览，不走普通结果缓存、成功通知或自动复制。
            if result.key == log_report::KEY {
                log_report::receive(self, result);
                continue;
            }
            // 页面切走后普通缓存已失效，先收取不含会话内容的操作回执。
            thread_activity::finish(self, &result);
            let Reply {
                key,
                path,
                done,
                generation,
                success,
                refresh,
            } = result;
            let Some(cache) = self
                .cache
                .get_mut(&key)
                .filter(|v| v.generation == generation)
            else {
                continue;
            };
            cache.busy = false;
            cache.received = true;
            match done {
                Ok(value) => {
                    // 后台刷新保留旧卡片，只有会影响选路的数据改变时才重读本机模式。
                    let changed = cache
                        .value
                        .as_deref()
                        .is_some_and(|old| match key.as_str() {
                            "providers" => old != &value,
                            "status" => ["running", "takeover", "settings"]
                                .iter()
                                .any(|k| old[*k] != value[*k]),
                            "overview" => old["liveCliStates"] != value["liveCliStates"],
                            _ => false,
                        });
                    cache.value = Some(Arc::new(value));
                    cache.failure = None;
                    if changed {
                        connection::invalidate(self);
                    }
                    if key == "auth" || path == "/api/phuket/login" || path == "/api/phuket/logout"
                    {
                        let auth = self.data(&key);
                        let owner = crate::cloud::session_owner(&auth);
                        if owner != self.account_owner
                            && (path != "/api/phuket/login" || auth["authenticated"] == true)
                        {
                            self.account_owner = owner;
                            for id in [
                                "account",
                                "groups",
                                "keys",
                                "usage",
                                "billing",
                                "logs-health",
                                "accounts",
                                "channels",
                                "charge",
                            ] {
                                self.invalidate(id)
                            }
                        }
                        if key != "auth" {
                            self.invalidate("auth");
                            self.invalidate("overview");
                        }
                    }
                    let restored = path == "/api/desktop/backups/restore"
                        || path.starts_with("/api/backups/") && path.ends_with("/restore")
                        || (self.data(&key)["action"] == "restore_latest_backup"
                            && self.data(&key)["ok"] == true);
                    let updated = self.data(&key);
                    if restored
                        || updated["backupId"].is_string()
                        || updated["system"]["backupId"].is_string()
                        || refresh.iter().any(|name| name == extensions::BACKUPS)
                    {
                        self.invalidate(extensions::BACKUPS);
                        self.invalidate(assistant::BACKUPS);
                    }
                    if restored {
                        self.invalidate(extensions::PROMPTS);
                        self.providers.reset_context();
                        self.proxy.reset_speed();
                        for name in [
                            "providers",
                            "overview",
                            "settings",
                            "accounts",
                            "fast",
                            "status",
                            "路由.列表",
                        ] {
                            self.invalidate(name);
                        }
                    }
                    for name in refresh {
                        self.invalidate(&name)
                    }
                    if key == "account" {
                        let account = self.data("account");
                        let auth = self.data("auth");
                        if auth["authenticated"] == true
                            && account["id"] == auth["account"]["id"]
                            && (auth["backend"] == "newapi") == account["quotaUnit"].is_number()
                            && !account.is_null()
                        {
                            let mut status = (*auth).clone();
                            status["account"] = (*account).clone();
                            self.put("auth", status);
                        }
                    }
                    // 分组页可能早于登录窗口识别站点。更新匿名入口时不得覆盖已登录账号。
                    if key == "groups"
                        && self.data("groups")["backend"] == "newapi"
                        && self.data("groups")["authenticated"] == false
                        && !self.busy("auth")
                        && self.data("auth")["authenticated"] == false
                        && self.data("auth")["backend"] != "newapi"
                    {
                        self.reload("auth", "/api/phuket/status");
                    }
                    if key == "启动诊断" {
                        let result = self.data(&key);
                        let rec = &result["recommendation"];
                        if rec["needsAttention"] == true {
                            self.show_notice(
                                format!("{}：{}", s(rec, "title"), s(rec, "summary")),
                                rec["kind"] == "all_failed",
                            );
                        }
                        if !self.busy("network") {
                            self.invalidate("network");
                        }
                        self.invalidate("启动诊断");
                    }
                    if !success.is_empty() {
                        self.notice(success)
                    }
                    if key == "应用更新" {
                        self.quit = true;
                        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if key == "settings" {
                        let prefs = self.data("settings");
                        let value = s(&prefs, "theme");
                        if !value.is_empty() && self.theme != value {
                            self.apply_theme(value);
                        }
                    }
                    if key == "主题切换" {
                        self.invalidate("settings");
                    }
                }
                Err(err) => {
                    let msg = crate::redact(&err.message);
                    let cancelled = err.code == "CODEX_ACCOUNT_CANCELLED";
                    let local_logout = err.code == "LOGOUT_LOCAL_ONLY";
                    cache.failure = Some(crate::Error {
                        message: msg.clone(),
                        ..err
                    });
                    if key == "主题切换" {
                        self.invalidate("settings");
                    }
                    if local_logout {
                        // 远端撤销失败也必须立刻撤下本地旧账号、密钥与订单视图。
                        groups::signed_out(self, Some(msg.clone()));
                        self.account_owner = None;
                        for name in [
                            "usage",
                            "billing",
                            "channels",
                            "logs-health",
                            "accounts",
                            "charge",
                        ] {
                            self.invalidate(name);
                        }
                        self.reload("auth", "/api/phuket/status");
                        if self.page == Page::Groups && self.tab != 0 {
                            continue;
                        }
                    }
                    if !cancelled && (!success.is_empty() || key == "应用更新") {
                        self.warn(msg)
                    }
                }
            }
        }
        count
    }
    fn apply_theme(&mut self, value: &str) {
        self.theme = value.into();
        self.dark = match value {
            "dark" => true,
            "light" => false,
            _ => self.ctx.system_theme() == Some(egui::Theme::Dark),
        };
        set_style(&self.ctx, self.dark);
    }
    fn save_pref(&mut self, key: &str, value: Value) {
        let mut p = json!({});
        p[key] = value;
        self.action(
            "写入偏好",
            "PUT",
            "/api/settings",
            p,
            "已保存偏好设置",
            &["settings", "fast", "updates"],
        )
    }
    fn busy_any(&self) -> bool {
        self.log_snapshot.recovery.writing() || self.cache.values().any(|c| c.busy)
    }
    fn refresh(&mut self) {
        if self.page == Page::Assistant {
            assistant::inspection::leave(self);
        }
        log_snapshot::defer(self);
        self.cache.retain(|key, c| {
            c.busy
                || key == log_snapshot::KEY
                || key == "settings"
                || key == "auth"
                || key == "fast"
                || key == "status"
        });
        if self.launch.demo {
            self.demo();
        } else {
            self.reload("status", "/api/proxy/status");
            self.reload("auth", "/api/phuket/status");
            if self.data("auth")["authenticated"] == true && !self.launch.isolated {
                self.reload("account", "/api/phuket/account");
            }
            self.reload("settings", "/api/settings");
            self.reload("fast", "/api/fast-mode");
        }
    }
    fn demo(&mut self) {
        let p = json!([
            {"id":"demo1","name":"Only Astra","model":"gpt-6.3-astra","protocol":"openai-responses","appType":"codex","isCurrent":true,"baseUrl":"https://ai.pukitcore.com/v1","availableModels":["gpt-6.3-astra","gpt-6.2-astra","gpt-6-astra"],"phuketGroupId":155,"phuketGroupName":"仅 Astra","lastTestOk":true,"lastLatencyMs":187},
            {"id":"demo2","name":"Pro 500","model":"gpt-6.2-sol","protocol":"openai-responses","appType":"codex","baseUrl":"https://ai.pukitcore.com/v1","phuketGroupId":49,"phuketGroupName":"Pro 500","availableModels":["gpt-6.3-astra","gpt-6.2-sol"],"inFailoverQueue":true,"lastTestOk":true,"lastLatencyMs":249},
            {"id":"demo3","name":"Claude · 工作区","model":"claude-sonnet-5-5","protocol":"anthropic-messages","appType":"claude","isCurrent":true,"baseUrl":"https://ai.pukitcore.com"},
            {"id":"demo4","name":"Gemini","model":"gemini-pro","protocol":"gemini-native","appType":"gemini","isCurrent":true,"baseUrl":"https://ai.pukitcore.com"}
        ]);
        let current: Vec<_> = arr(&p)
            .iter()
            .filter(|row| row["isCurrent"] == true)
            .cloned()
            .collect();
        self.put("providers", p);
        self.put("overview",json!({"liveCliStates":APPS.map(|client|json!({"appType":client,"detected":false,"warnings":[]})),"providerCounts":{"claude":1,"codex":2,"gemini":1},"currentProviders":current}));
        self.put("auth", json!({"authenticated":false}));
        // 演示目录与实际分组走同一套分类，避免生图设置可选、广场却为空。
        let examples = [
            (155,"Only Astra","openai","gpt-6.3-astra",0.08),
            (49,"Pro 500","openai","gpt-6.2-sol",0.18),
            (32,"生图-image","openai","gpt-image-2",1.0),
            (107,"Claude · 示例","anthropic","claude-sonnet-5-5",1.1),
            (132,"Gemini · 示例","gemini","gemini-pro",0.6),
            (127,"DeepSeek · 示例","deepseek","deepseek-v4.1-flash",0.6),
            (1001,"Grok · 示例","xai","grok-example",1.0),
        ].map(|(id,name,platform,model,rate)|crate::cloud::example_group(json!({
            "id":id,"name":name,"status":"active","platform":platform,"models":[{"name":model}],"rate_multiplier":rate
        })));
        self.put("groups", json!({"groups":examples}));
        self.put(
            "accounts",
            json!({"accounts":[{"id":"48ef9c000000000000000000","label":"demo@example.invalid","current":false,"plan":"promax",
                "quota":{"checkedAt":chrono::Local::now().timestamp_millis(),"credits":"0",
                "buckets":[{"name":"Codex","windows":[{"minutes":10080,"usedPercent":22,"resetsAt":chrono::Local::now().timestamp_millis()+3*86400000}]}]}}],
                "official":false,"signingIn":false}),
        );
        let mut status = self.core.proxy_status().unwrap_or_default();
        status["running"] = false.into();
        status["requestCount"] = json!(0);
        self.put("fast", crate::db::fast_defaults());
        status["baseUrl"] = json!("http://127.0.0.1:15722");
        self.put("status", status);
        let logs=(0..22).map(|i|json!({"id":i.to_string(),"createdAt":crate::now(),"model":"gpt-6.3-astra","effectiveModel":"gpt-6.3-astra","appType":"codex","providerName":"Only Astra","providerId":"demo1",
            "phuketGroupName":"仅 Astra","statusCode":200,"latencyMs":1620+i*84,"outcome":"completed","inputTokens":16384+i*64,"cachedTokens":13568+i*6,"outputTokens":142,"attempts":1,"transport":"http","upstreamTransport":"http","firstTokenMs":421+i*7,"actualServiceTier":"priority"})).collect::<Vec<_>>();
        self.put("logs", json!({"items":logs,"total":22}));
        self.put(
            "updates",
            json!({"status":"idle","mode":"portable","currentVersion":crate::VERSION}),
        );
        self.put("keys", json!({"items":[],"total":0}));
    }
}

fn icon() -> Option<egui::IconData> {
    let image = image::load_from_memory(include_bytes!("../../assets/icon.png"))
        .ok()?
        .into_rgba8();
    Some(egui::IconData {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    })
}
pub fn run(core: Core, launch: Launch) -> crate::Result<()> {
    let size = if launch.isolated {
        let w = std::env::var("PHUKET_QA_WIDTH")
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(1140.);
        let h = std::env::var("PHUKET_QA_HEIGHT")
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(760.);
        vec2(w.clamp(920., 2000.), h.clamp(620., 1600.))
    } else {
        vec2(1140., 760.)
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Phuket Switch · 原生工作台")
        .with_decorations(!cfg!(target_os = "windows"))
        .with_app_id("com.phuketcore.switch.native")
        .with_inner_size(size)
        .with_min_inner_size([920., 620.]);
    #[cfg(target_os = "macos")]
    {
        viewport = viewport
            .with_titlebar_shown(false)
            .with_title_shown(false)
            .with_fullsize_content_view(true);
    }
    if let Some(icon) = icon() {
        viewport = viewport.with_icon(icon)
    }
    if launch.capture.is_some() {
        viewport = viewport.with_active(false).with_taskbar(false);
    }
    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        persist_window: false,
        vsync: true,
        dithering: false,
        ..Default::default()
    };
    #[cfg(windows)]
    if launch.use_tray() {
        return tray_loop::run(core, launch, options).map_err(window_error);
    }
    eframe::run_native(
        "Phuket Switch",
        options,
        Box::new(move |ctx| Ok(Box::new(Studio::new(ctx, core, launch)))),
    )
    .map_err(window_error)
}
fn window_error(_: eframe::Error) -> crate::Error {
    crate::Error::internal("无法初始化原生窗口，请检查显示驱动和 OpenGL 支持。")
}
impl eframe::App for Studio {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        // 缩放后相邻面板可能各自舍入一像素。用内容底色清屏，不让接缝露出默认黑底。
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.frame_count += 1;
        self.drain();
        thread_activity::observe(self);
        extensions::handle_restore(self);
        self.tray_events();
        if self.wake.swap(false, std::sync::atomic::Ordering::AcqRel) {
            self.hidden = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if self.core.shutdown.is_cancelled()
            || self
                .launch
                .quit_after
                .is_some_and(|s| self.started.elapsed().as_secs() >= s)
        {
            self.quit = true;
        }
        if self.quit {
            assistant::inspection::clear(self);
            log_snapshot::guard(self);
            lab::speed::guard(self);
            log_report::cancel(self);
            usage::clear_context(self);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.tray.is_some() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.hidden = true;
            } else if self.data("status")["running"] == true && !self.launch.isolated {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.exit_confirm = true;
            }
        }
        groups::privacy_tick(self);
        assistant::inspection::guard(self);
        log_snapshot::guard(self);
        proxy::observe_logs(self);
        log_report::guard(self);
        lab::speed::guard(self);
        if self.hidden || self.quit {
            usage::clear_context(self);
        }
        if let Some(stop) = self.launch.quit_after {
            ctx.request_repaint_after(
                Duration::from_secs(stop).saturating_sub(self.started.elapsed()),
            );
        }
        if self.hidden {
            return;
        }
        if self.theme == "system"
            && ctx
                .system_theme()
                .is_some_and(|t| (t == egui::Theme::Dark) != self.dark)
        {
            self.apply_theme("system");
        }
        self.appearance.poll(ctx);
        if !self.tutorial
            && self.modal.is_none()
            && self.proxy.report.is_none()
            && !self.log_snapshot.recovery.open()
            && !self.connection.open()
            && !self.exit_confirm
            && !self.feedback_box.visible
            && !self.appearance.is_open()
        {
            if self.search.is_none()
                && ctx.memory(|m| m.top_modal_layer().is_none())
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma))
            {
                self.appearance.open();
            }
            if !self.appearance.is_open()
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K))
            {
                self.open_search(ctx);
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::R)) {
                self.refresh();
            }
        }
        for change in self.core.events.take() {
            use crate::runtime::Change;
            match change {
                Change::Network => self.reload("启动诊断", "/api/network/startup-check"),
                Change::Models(count) => {
                    self.invalidate("overview");
                    self.invalidate("providers");
                    if count > 0 {
                        self.notice(format!("已自动刷新模型列表，新增 {count} 个模型。"));
                    }
                }
                Change::FailedProxy => {
                    self.warn("本地代理未能恢复接管。请到「本地代理」检查端口或重试。")
                }
                Change::Prompt => {
                    self.warn("未能迁移旧版生图规则，请在「扩展与设置」检查生图适配。")
                }
            }
        }
        self.load("overview", "/api/overview");
        self.load("status", "/api/proxy/status");
        self.load("auth", "/api/phuket/status");
        self.load("settings", "/api/settings");
        self.load("providers", "/api/providers");
        self.load("fast", "/api/fast-mode");
        self.load("updates", "/api/desktop/updates/state");
        if !self.launch.demo {
            let interval = Duration::from_secs(if self.page == Page::Proxy {
                if self.tab == 5 && self.proxy.auto_logs {
                    3
                } else {
                    6
                }
            } else {
                30
            });
            if self.last_poll.elapsed() >= interval {
                self.last_poll = Instant::now();
                self.reload("status", "/api/proxy/status");
                if self.page == Page::Proxy && self.tab == 5 && self.proxy.auto_logs {
                    log_snapshot::refresh(self);
                }
                if self.page == Page::Providers || self.page == Page::Usage {
                    self.reload("overview", "/api/overview");
                    self.reload("providers", "/api/providers");
                    self.reload("fast", "/api/fast-mode");
                }
            }
            ctx.request_repaint_after(interval.saturating_sub(self.last_poll.elapsed()));
            if !self.launch.isolated
                && self.data("auth")["authenticated"] == true
                && self.account_tick.elapsed() >= Duration::from_secs(60)
            {
                self.account_tick = Instant::now();
                self.reload("auth", "/api/phuket/status");
                self.reload("account", "/api/phuket/account");
            }
            let rapid = self.page == Page::Settings && self.tab != 1;
            let duration = if rapid {
                Duration::from_millis(if self.data("updates")["status"] == "downloading" {
                    450
                } else {
                    2500
                })
            } else {
                Duration::from_secs(45)
            };
            if self.update_tick.elapsed() >= duration {
                self.update_tick = Instant::now();
                self.reload("updates", "/api/desktop/updates/state");
            }
            if rapid {
                ctx.request_repaint_after(duration.saturating_sub(self.update_tick.elapsed()));
            }
        }
        self.appearance.begin_frame(ctx, self.dark);
        #[cfg(windows)]
        if let Some(corners) = &mut self.corners {
            corners.sync(glass::skin(ctx).map(|s| s.radius()));
        }
        // 弹窗先接收键盘，避免同帧输入也落到原页面的筛选框。
        self.focus_search(ctx);
        self.sidebar(ctx);
        self.header(ctx);
        self.content(ctx);
        connection::dialog(self, ctx);
        self.overlay(ctx);
        self.appearance.editor(ctx);
        glass::finish_frame(ctx);
        shell::resize_border(ctx);
        if !self.ready && self.frame_count >= 2 && !self.busy("overview") && !self.busy("providers")
        {
            self.ready = true;
            if let Some(path) = self.launch.ready.take() {
                let _ = std::fs::write(path, format!("{}", self.started.elapsed().as_millis()));
            }
        }
        if !self.ready {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        if let Some(file) = &self.launch.capture {
            if self.ready
                && self.appearance.ready_to_capture()
                && self.started.elapsed() > Duration::from_millis(560)
                && !self.requested_capture
            {
                self.requested_capture = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            let picture = ctx.input(|input| {
                input.events.iter().find_map(|event| match event {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(image) = picture {
                let pixels = image
                    .pixels
                    .iter()
                    .flat_map(|color| color.to_array())
                    .collect::<Vec<_>>();
                if image::save_buffer_with_format(
                    file,
                    &pixels,
                    image.size[0] as u32,
                    image.size[1] as u32,
                    image::ColorType::Rgba8,
                    image::ImageFormat::Png,
                )
                .is_err()
                {
                    eprintln!("无法写入隔离界面预览。")
                }
                self.quit = true;
            }
            if self.started.elapsed().as_secs() > 12 {
                self.quit = true;
            }
            ctx.request_repaint_after(Duration::from_millis(20));
        }
    }
}
