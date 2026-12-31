use super::*;

mod astra_channel;
mod gateway;

const LOG_PAGE_SIZE: usize = 18;
const UNKNOWN: usize = 6;

#[derive(Default)]
struct LogView {
    search: String,
    show_status_example: bool,
    filter: usize,
    page: usize,
    // 同一快照内可按位置区分重复行。跨快照只恢复身份完整、前后都唯一的记录。
    expanded: HashMap<Id, (usize, bool)>,
    relocate: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Usage,
    Health,
}

enum LogScope {
    Usage(usage::LogScope),
    Health(lab::health::Scope),
}

impl LogScope {
    fn includes(&self, row: &Value) -> bool {
        match self {
            Self::Usage(v) => v.includes(row),
            Self::Health(v) => v.includes(row),
        }
    }
}

enum LogLink {
    Scoped {
        scope: Box<LogScope>,
        ordinary: LogView,
    },
    Released(Origin),
    Expired {
        origin: Origin,
        cleared: bool,
    },
}
impl LogLink {
    fn origin(&self) -> Origin {
        match self {
            Self::Scoped { scope, .. } => match &**scope {
                LogScope::Usage(_) => Origin::Usage,
                LogScope::Health(_) => Origin::Health,
            },
            Self::Released(source) | Self::Expired { origin: source, .. } => *source,
        }
    }
}

impl LogView {
    fn active(&self) -> bool {
        self.page != 0 || self.filter != 0 || !self.search.is_empty() || !self.expanded.is_empty()
    }

    fn reset_filter(&mut self) {
        self.page = 0;
        self.expanded.clear();
    }

    fn reconcile(&mut self, items: &[Value]) {
        if self.expanded.is_empty() {
            return;
        }
        let mut seen = HashSet::new();
        for row in items {
            let key = Id::new(row);
            if self.expanded.contains_key(&key) && !seen.insert(key) {
                self.expanded.remove(&key);
            }
        }
        self.expanded
            .retain(|key, (_, stable)| *stable && seen.contains(key));
        self.relocate = !self.expanded.is_empty();
    }

    fn align(&mut self, rows: &[&Value]) -> Option<usize> {
        if !std::mem::take(&mut self.relocate) || self.expanded.is_empty() {
            return None;
        }
        let mut saved = std::mem::take(&mut self.expanded);
        let mut anchor = None;
        for (position, row) in rows.iter().enumerate() {
            let key = Id::new(row);
            if let Some((old, _)) = saved.remove(&key) {
                if old / LOG_PAGE_SIZE == self.page {
                    anchor.get_or_insert((old, position));
                }
                self.expanded.insert(key, (position, true));
                if saved.is_empty() {
                    break;
                }
            }
        }
        let (previous, position) = anchor?;
        self.page = position / LOG_PAGE_SIZE;
        (previous != position).then_some(position)
    }
}

pub(super) struct State {
    pub auto_logs: bool,
    pub(super) report_notice: bool,
    pub(super) report: Option<log_report::Preview>,
    #[cfg(test)]
    pub(super) report_requests: Option<mpsc::Sender<Query>>,
    draft: Option<Value>,
    roots: String,
    fast: Option<Value>,
    view: LogView,
    log_snapshot: std::sync::Weak<Value>,
    log_epoch: u64,
    log_failed: bool,
    log_editor: Option<Id>,
    log_link: Option<LogLink>,
    pub(super) reveal_logs: bool,
    log_sources: usage::labels::Sources,
    map_from: String,
    map_to: String,
    show_fast_map: bool,
    bind_astra: Option<astra_channel::Form>,
    bind_ultra: bool,
    bind_key: String,
    bind_secret: String,
}
impl Default for State {
    fn default() -> Self {
        Self {
            auto_logs: true,
            report_notice: false,
            report: None,
            #[cfg(test)]
            report_requests: None,
            draft: None,
            roots: String::new(),
            fast: None,
            view: LogView::default(),
            log_snapshot: std::sync::Weak::new(),
            log_epoch: 0,
            log_failed: false,
            log_editor: None,
            log_link: None,
            reveal_logs: false,
            log_sources: Default::default(),
            map_from: String::new(),
            map_to: String::new(),
            show_fast_map: false,
            bind_astra: None,
            bind_ultra: false,
            bind_key: String::new(),
            bind_secret: String::new(),
        }
    }
}
impl State {
    fn reset_editor(&mut self, ctx: &egui::Context) {
        self.log_epoch = self.log_epoch.wrapping_add(1);
        // 范围切换后，撤销也不能把上一范围的查找文字带回来。
        if let Some(id) = self.log_editor.take() {
            ctx.memory_mut(|m| m.surrender_focus(id));
            ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(id));
        }
    }

    pub(super) fn scoped_logs(&self) -> bool {
        matches!(self.log_link, Some(LogLink::Scoped { .. }))
    }

    pub(super) fn health_scope(&self) -> Option<&lab::health::Scope> {
        match self.log_link.as_ref()? {
            LogLink::Scoped { scope, .. } => match &**scope {
                LogScope::Health(source) => Some(source),
                LogScope::Usage(_) => None,
            },
            _ => None,
        }
    }

    pub(super) fn all_logs(&mut self, ctx: &egui::Context) {
        self.reset_editor(ctx);
        self.view = LogView::default();
        self.log_link = None;
        self.reveal_logs = true;
    }

    pub(super) fn usage_logs(&mut self, ctx: &egui::Context, scope: usage::LogScope) {
        self.link_logs(ctx, LogScope::Usage(scope));
    }
    pub(super) fn health_logs(&mut self, ctx: &egui::Context, scope: lab::health::Scope) {
        self.link_logs(ctx, LogScope::Health(scope));
    }
    fn link_logs(&mut self, ctx: &egui::Context, scope: LogScope) {
        self.leave_usage_logs(ctx);
        self.reset_editor(ctx);
        let ordinary = std::mem::take(&mut self.view);
        self.log_link = Some(LogLink::Scoped {
            scope: Box::new(scope),
            ordinary,
        });
        self.reveal_logs = true;
    }

    pub(super) fn only_unknown(&mut self) {
        self.view.filter = UNKNOWN;
        self.view.reset_filter();
    }

    pub(super) fn leave_usage_logs(&mut self, ctx: &egui::Context) {
        if let Some(LogLink::Scoped { ordinary, .. }) = self.log_link.take() {
            self.reset_editor(ctx);
            self.view = ordinary;
            self.reveal_logs = false;
        }
    }

    pub(super) fn expire_usage_logs(&mut self, ctx: &egui::Context) {
        let origin = self.log_link.as_ref().map(LogLink::origin);
        self.all_logs(ctx);
        self.log_sources = Default::default();
        self.log_link = origin.map(|origin| LogLink::Expired {
            origin,
            cleared: false,
        });
    }

    pub(super) fn mark_logs_cleared(&mut self) {
        if let Some(LogLink::Expired { cleared, .. }) = &mut self.log_link {
            *cleared = true;
        }
    }
    pub(super) fn reset_speed(&mut self) {
        self.fast = None;
    }
    pub(super) fn clear_sensitive(&mut self) {
        self.log_sources = Default::default();
        self.clear_binding();
    }
    pub(super) fn clear_binding(&mut self) {
        self.bind_secret = String::new();
        self.bind_key.clear();
        self.bind_astra = None;
        self.bind_ultra = false;
    }
}
// 只记弱引用。即使用户在看统计或临时范围，也要及时作废已移出的普通日志展开项。
pub(super) fn observe_logs(app: &mut Studio) {
    if app.page != Page::Usage
        && !(app.page == Page::Proxy && app.tab == 5)
        && (app.proxy.log_link.is_some() || app.proxy.view.active())
    {
        usage::check_owner(app);
    }
    let Some(cache) = app.cache.get("logs") else {
        return;
    };
    // 已核实的同一 Arc 上只有读取状态变化。未核实的缓存仍按旧规则收起，不能凭位置恢复。
    let failed = cache.failure.is_some() && !log_snapshot::verified(app);
    if cache.value.is_none() && (!failed || log_snapshot::awaiting_check(app)) {
        return;
    }
    let state = &mut app.proxy;
    let current = cache.value.as_ref().map(Arc::downgrade).unwrap_or_default();
    if state.log_snapshot.ptr_eq(&current) && failed == state.log_failed {
        return;
    }
    state.log_snapshot = current;
    state.log_failed = failed;
    // 未经核实或已失去原引用的旧行不能恢复选择，真实新快照仍要逐行核对。
    let items = cache
        .value
        .as_ref()
        .filter(|_| !failed)
        .map_or(&[][..], |v| arr(&v["items"]));
    state.view.reconcile(items);
    if let Some(LogLink::Scoped { ordinary, .. }) = &mut state.log_link {
        ordinary.reconcile(items);
    }
}

const PROXY_REFRESH: &[&str] = &["overview", "status", "providers", "accounts", "network"];
const FAST_REFRESH: &[&str] = &["fast", "overview", "providers", "status", "settings"];
const SETTINGS: &str = "/api/proxy/settings";
const STATUS: &str = "/api/proxy/status";

impl Studio {
    pub(super) fn toggle_proxy(&mut self) {
        if self.data("status")["running"] == true {
            self.confirm(
                "停止本地代理",
                "已接管的客户端将暂时无法连接，未完成的请求会中断。",
                "切换代理",
                "POST",
                "/api/proxy/stop",
                json!({}),
                "本地代理已停止。",
                PROXY_REFRESH,
            );
        } else {
            self.action(
                "切换代理",
                "POST",
                "/api/proxy/start",
                json!({}),
                "本地代理已启动。",
                PROXY_REFRESH,
            );
        }
    }
    pub(super) fn change_speed(&mut self, mode: &str) {
        let mut cfg = (*self.data("fast")).clone();
        if !cfg.is_object() {
            self.warn("速度偏好尚未加载。");
            return;
        }
        if mode == "ultrafast"
            && !cfg["ultraFastProviderId"].is_string()
            && !arr(&self.data("providers"))
                .iter()
                .any(|p| p["phuketGroupId"] == 153 || p["phuketGroupId"] == 154)
        {
            self.warn("请先在极速模式中绑定 UltraFast 专属通道。");
            self.go_tab(Page::Proxy, 1);
            return;
        }
        cfg["speedMode"] = json!(mode);
        self.save_fast(cfg);
    }
    fn should_sync_speed(&self) -> bool {
        let status = self.data("status");
        let overview = self.data("overview");
        let providers = self.data("providers");
        sync_speed(&status, &overview, &providers)
    }
    fn save_fast(&mut self, cfg: Value) {
        let apply = self.should_sync_speed();
        self.save_fast_choice(cfg, apply);
    }
    fn save_fast_choice(&mut self, cfg: Value, apply: bool) {
        let payload = json!({"config":cfg,"applyToCodex":apply});
        if apply && self.data("settings")["backupBeforeSwitch"] != true {
            self.confirm(
                "同步到 Codex？",
                "切换前备份已关闭。同步将直接修改当前 Codex 的模型和服务配置。",
                "保存加速",
                "PUT",
                "/api/fast-mode",
                payload,
                "已保存并同步 Codex 配置。",
                FAST_REFRESH,
            );
        } else {
            self.action(
                "保存加速",
                "PUT",
                "/api/fast-mode",
                payload,
                if apply {
                    "已保存并同步 Codex 配置。"
                } else {
                    "已保存速度偏好，未修改 Codex 配置。"
                },
                FAST_REFRESH,
            )
        }
    }
}
pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    if app.tab > 5 {
        app.tab = 0;
    }
    let mut tab = match app.tab {
        1 => 1,
        2 => 2,
        5 => 3,
        _ => 0,
    };
    if tabs(
        ui,
        &mut tab,
        &["代理与接管", "极速模式", "跨协议路由", "请求日志"],
    ) {
        app.log_snapshot.recovery.leave();
        log_report::cancel(app);
        app.proxy.clear_binding();
        app.proxy.leave_usage_logs(&app.ctx);
        app.tab = [0, 1, 2, 5][tab];
        if app.tab == 5 {
            log_snapshot::defer(app);
        }
    }
    if let Some(Ok(_)) = app.take_result("保存代理") {
        if !app.busy("切换代理") {
            app.invalidate("切换代理");
        }
        app.proxy.draft = None;
        app.proxy.roots.clear();
    }
    if let Some(Ok(_)) = app.take_result("保存加速") {
        app.proxy.fast = None;
    }
    if let Some(Ok(_)) = app.take_result("专属绑定") {
        app.proxy.fast = None;
        app.proxy.clear_sensitive();
    }
    match app.tab {
        0 => overview(app, ui),
        1 => fast(app, ui),
        2 => routes::show(app, ui),
        3 => network::show(app, ui),
        4 => routes::cache(app, ui),
        _ => logs(app, ui),
    }
}
fn overview(app: &mut Studio, ui: &mut Ui) {
    let p = palette(ui);
    app.load("status", STATUS);
    let state = app.data("status");
    let saved = &state["settings"];
    if !saved.is_object() {
        app.feedback(ui, "status");
        return;
    }
    let running = state["running"] == true;
    let base = format!("http://127.0.0.1:{}", display(&saved["port"]));
    let taken = state["takeover"]
        .as_object()
        .map(|o| o.values().filter(|v| **v == true).count())
        .unwrap_or_default();
    let mut draft = app.proxy.draft.take().unwrap_or_else(|| saved.clone());
    if draft == *saved {
        app.proxy.roots = arr(&draft["mediaAllowedRoots"])
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
    }
    let mut cancel = false;
    let mut save = false;
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let c = if running { p.good } else { p.muted };
            let (badge, _) = ui.allocate_exact_size(vec2(63., 22.), Sense::hover());
            ui.painter().circle_filled(
                badge.left_center() + vec2(12., 0.),
                3.,
                if running { p.live() } else { p.idle() },
            );
            ui.painter().text(
                badge.left_center() + vec2(20., 0.),
                Align2::LEFT_CENTER,
                if running { "运行中" } else { "已停止" },
                heading(11.8),
                c,
            );
            let b = Button::new(RichText::new(&base).monospace().size(12.))
                .stroke(Stroke::NONE)
                .fill(p.faint);
            if ui
                .add(b)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("复制兼容地址（含 /v1）")
                .clicked()
            {
                ui.ctx().copy_text(format!("{base}/v1"));
                app.notice("已复制 OpenAI 兼容地址（含 /v1）。");
            }
            right(ui, |ui| {
                let pressed = ui
                    .add_enabled_ui(!app.busy("切换代理"), |ui| {
                        if running {
                            button(ui, "停止")
                        } else {
                            primary(ui, "▷  启动")
                        }
                    })
                    .inner;
                if pressed.clicked() {
                    app.toggle_proxy();
                }
            });
        });
        if !s(&state, "lastError").is_empty() {
            ui.colored_label(p.bad, s(&state, "lastError"));
        }
        ui.add_space(5.);
        ui.columns(3, |cols| {
            for (i, (key, value)) in [
                ("接管客户端", taken.to_string()),
                ("请求数", display(&state["requestCount"])),
                ("启动时间", time_label(s(&state, "startedAt"))),
            ]
            .into_iter()
            .enumerate()
            {
                let col = &mut cols[i];
                col.spacing_mut().item_spacing.y = 5.;
                hint(col, key);
                col.label(RichText::new(value).font(heading(14.)));
            }
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = 27.;
            for (k, text, min, max) in [
                ("port", "端口", 1, 65535),
                ("requestTimeoutMs", "空闲超时 (ms)", 1, 1_800_000),
                ("autoRetryCount", "报错自动重试", 0, 5),
            ] {
                ui.label(RichText::new(text).size(12.).color(p.secondary()));
                let mut num = draft[k].as_i64().unwrap_or_default();
                if ui
                    .add_enabled_ui(k != "port" || taken == 0, |ui| {
                        ui.add_sized([78., 27.], egui::DragValue::new(&mut num).range(min..=max))
                    })
                    .inner
                    .on_disabled_hover_text("先关闭客户端接管再修改代理端口")
                    .changed()
                {
                    draft[k] = json!(num);
                }
            }
            for (key, title) in [("failoverEnabled", "故障转移"), ("logRequests", "记录请求")]
            {
                let mut flag = draft[key] == true;
                if toggle(ui, &mut flag, title) {
                    draft[key] = flag.into();
                }
            }
        });
        let n = arr(&draft["mediaAllowedRoots"]).len();
        let source = if draft["mediaBridgeEnabled"] == false {
            "已关闭".to_owned()
        } else if n > 0 {
            format!("仅限 {n} 个目录")
        } else {
            "所有本地目录".to_owned()
        };
        egui::CollapsingHeader::new(RichText::new(format!("本地音视频 · {source}")).color(p.secondary()).size(12.)).id_salt("授权目录").show(ui,|ui|{
            let mut enabled=draft["mediaBridgeEnabled"]!=false;
            if ui.checkbox(&mut enabled,"自动读取本轮用户附加的音视频或提到的完整本地路径").changed(){draft["mediaBridgeEnabled"]=enabled.into();}
            if !enabled{return}
            let mut mode=s(&draft,"videoBridgeMode").to_owned();
            hint(ui,"仅 Astra 按 OpenAI 原生协议发送音频和完整视频（含音轨）。原视频会上传到该分组的文件接口。");
            ui.horizontal_wrapped(|ui|{
                ui.label("其他分组视频");
                for (value,label) in [("client","本地按需读取"),("server","上传原文件")]{if ui.radio_value(&mut mode,value.to_owned(),label).changed(){draft["videoBridgeMode"]=json!(mode);}}
            });
            ui.label("仅允许以下目录（可选）");
            if ui.add(TextEdit::multiline(&mut app.proxy.roots).desired_width(f32::INFINITY).desired_rows(2).hint_text("每行一个文件夹的绝对路径，留空允许所有本地目录。")).changed(){
                let list=app.proxy.roots.lines().map(str::trim).filter(|x|!x.is_empty()).collect::<Vec<_>>();
                draft["mediaAllowedRoots"]=json!(list)
            }
            if n>0&&button(ui,"清除目录限制").clicked(){app.proxy.roots.clear();draft["mediaAllowedRoots"]=json!([]);}
        });
        if *saved != draft {
            ui.horizontal(|ui| {
                ui.label(RichText::new("设置尚未保存").size(12.).color(p.muted));
                right(ui, |ui| {
                    save = ui
                        .add_enabled_ui(!app.busy("保存代理"), |ui| primary(ui, "保存"))
                        .inner
                        .clicked();
                    cancel = button(ui, "撤销修改").clicked();
                });
            });
        }
    });
    if cancel || draft == *saved {
        if !app.busy("保存代理") && app.error("保存代理").is_some() {
            app.invalidate("保存代理");
        }
        if cancel {
            app.proxy.roots.clear();
        }
    } else {
        if save {
            if draft["videoBridgeMode"] == "server" && saved["videoBridgeMode"] != "server" {
                app.confirm(
                    "改为上传完整视频？",
                    "这会将后续附加的视频原文件和音轨上传到所选供应商。",
                    "保存代理",
                    "PUT",
                    SETTINGS,
                    draft.clone(),
                    "已保存代理设置。",
                    &["status"],
                );
            } else {
                app.action(
                    "保存代理",
                    "PUT",
                    SETTINGS,
                    draft.clone(),
                    "已保存代理设置。",
                    &["status"],
                );
            }
        }
        app.proxy.draft = Some(draft);
    }
    for name in ["保存代理", "切换代理"] {
        if app.error(name).is_some() {
            app.feedback(ui, name);
        }
    }
    ui.add_space(7.);
    network::compact(app, ui);
    ui.add_space(6.);
    let providers = app.data("providers");
    let live = app.data("overview");
    section(ui, "客户端接管");
    hint(
        ui,
        "开启使用路由，关闭恢复直连。聚合也需要本地代理，可在「供应商」选择成员。",
    );
    card(ui, |ui| {
        for (index, app_id) in [
            "codex",
            "claude",
            "gemini",
            "antigravity",
            "deepseek-harness",
        ]
        .into_iter()
        .enumerate()
        {
            if index > 0 {
                ui.separator();
            }
            let current = arr(&providers)
                .iter()
                .find(|v| v["appType"] == app_id && v["isCurrent"] == true);
            let official = app_id == "codex"
                && arr(&live["liveCliStates"])
                    .iter()
                    .any(|v| v["codexOfficial"] == true);
            let name = app_name(app_id);
            ui.push_id(app_id, |ui| {
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        vec2(159., 33.),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.strong(name);
                        },
                    );
                    if official {
                        chip(ui, "官方订阅", p.accent);
                    } else if let Some(current) = current {
                        let source = connection::Source::provider(app, app_id, current);
                        let galley = source.layout(
                            ui,
                            (ui.available_width() - 155.).max(110.),
                            FontId::proportional(13.),
                            p.muted,
                        );
                        let (rect, response) =
                            ui.allocate_exact_size(galley.size(), Sense::hover());
                        ui.painter().galley(rect.min, galley, p.muted);
                        response.on_hover_text(source.full());
                    } else {
                        hint(ui, "未启用供应商");
                    }
                    right(ui, |ui| connection::proxy_control(app, ui, app_id));
                })
            });
        }
    });
}
fn sync_speed(status: &Value, overview: &Value, providers: &Value) -> bool {
    status["takeover"]["codex"] == true
        && arr(providers)
            .iter()
            .any(|p| p["appType"] == "codex" && p["isCurrent"] == true)
        && arr(&overview["liveCliStates"])
            .iter()
            .any(|s| s["appType"] == "codex" && s["codexOfficial"] != true)
}
fn fast(app: &mut Studio, ui: &mut Ui) {
    let data = app.data("fast");
    if !data.is_object() {
        app.feedback(ui, "fast");
        return;
    }
    let mut cfg = app.proxy.fast.take().unwrap_or_else(|| (*data).clone());
    let p = palette(ui);
    let all = app.data("providers");
    let compatible = arr(&all)
        .iter()
        .filter(|v| {
            v["protocol"] == "openai-responses" && matches!(s(v, "appType"), "codex" | "gpt-native")
        })
        .collect::<Vec<_>>();
    let auto_sync = app.should_sync_speed();
    let official = arr(&app.data("overview")["liveCliStates"])
        .iter()
        .any(|s| s["codexOfficial"] == true);
    let current = compatible
        .iter()
        .any(|v| v["appType"] == "codex" && v["isCurrent"] == true);
    let syncable = current && !official && app.data("overview")["liveCliStates"].is_array();
    section(ui, "Codex 速度");
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            for (mode, label) in [
                ("standard", "标准速度"),
                ("fast", "Fast"),
                ("ultrafast", "UltraFast"),
            ] {
                if ui
                    .selectable_label(cfg["speedMode"] == mode, RichText::new(label).size(15.))
                    .clicked()
                {
                    cfg["speedMode"] = json!(mode)
                }
            }
            right(ui, |ui| {
                if primary(
                    ui,
                    if auto_sync {
                        "保存并同步"
                    } else {
                        "保存偏好"
                    },
                )
                .clicked()
                {
                    app.save_fast(cfg.clone())
                }
                if !auto_sync && syncable && button(ui, "同步到 Codex").clicked() {
                    app.save_fast_choice(cfg.clone(), true);
                }
                if *data != cfg && button(ui, "还原").clicked() {
                    cfg = (*data).clone();
                }
            });
        });
        if official {
            hint(ui, "当前使用 Codex 官方订阅。保存偏好不会改写官方配置。");
        } else if !auto_sync {
            hint(
                ui,
                "未接管 Codex，保存只会更新本地偏好。需要写入客户端时请点「同步到 Codex」。",
            );
        }
        hint(
            ui,
            "Fast 发送 priority 档位；UltraFast 走独立通道。最终档位以返回的服务层级或账单为准。",
        );
        for (key, label) in [
            ("respectClientServiceTier", "优先遵循客户端速度档位"),
            ("catalogSpeedVariants", "在 Codex 目录提供速度变体"),
        ] {
            let mut flag = cfg[key] == true;
            if toggle(ui, &mut flag, label) {
                cfg[key] = flag.into();
            }
        }
    });
    app.feedback(ui, "保存加速");
    section(ui, "专属通道");
    card(ui, |ui| {
        let providers = arr(&all);
        let main = astra_channel::main_provider(providers);
        let vip = main.is_some_and(crate::astra::vip);
        let label = if vip { "VIP Only Astra" } else { "Only Astra" };
        let mut astra = cfg["routeAstraToOnlyAstra"] == true;
        if toggle(
            ui,
            &mut astra,
            "Astra 跟随主线：VIP 走 VIP Only Astra，普通走 Only Astra",
        ) {
            cfg["routeAstraToOnlyAstra"] = astra.into();
            app.proxy.bind_astra = None;
        }
        for (is_astra, name) in [(true, label), (false, "UltraFast")] {
            let mut choices = vec![("".to_owned(), "按分组自动识别".into())];
            choices.extend(
                compatible
                    .iter()
                    .filter(|v| !is_astra || crate::astra::can_bind(v, vip))
                    .map(|v| {
                        (
                            s(v, "id").into(),
                            format!("{}  ·  {}", s(v, "name"), app_name(s(v, "appType"))),
                        )
                    }),
            );
            ui.horizontal_wrapped(|ui| {
                ui.allocate_ui(vec2(112., 32.), |ui| {
                    ui.label(name);
                });
                let mut selected = if is_astra {
                    astra_channel::bound(providers, &cfg, vip)
                } else {
                    s(&cfg, "ultraFastProviderId")
                }
                .to_owned();
                let id = ("专属", is_astra, is_astra && vip);
                let width = (ui.available_width() - 100.).clamp(112., 320.);
                if select_width(ui, id, &mut selected, &choices, "自动识别", width) {
                    let value = if selected.is_empty() {
                        Value::Null
                    } else {
                        json!(selected)
                    };
                    if is_astra {
                        app.proxy.bind_astra = None;
                        astra_channel::bind(providers, &mut cfg, vip, value);
                    } else {
                        cfg["ultraFastProviderId"] = value;
                    }
                }
                if ui
                    .add_enabled_ui(!official && (!is_astra || all.is_array()), |ui| {
                        button(ui, "一键配置")
                    })
                    .inner
                    .on_disabled_hover_text(if official {
                        "请先从官方订阅切换到 Codex 供应商。"
                    } else {
                        "请等待供应商列表加载。"
                    })
                    .clicked()
                {
                    app.proxy.clear_sensitive();
                    if is_astra {
                        app.proxy.bind_astra =
                            Some(astra_channel::Form::new(main, &app.data("auth")));
                    } else {
                        app.proxy.bind_ultra = true;
                    }
                }
            });
            if is_astra
                && astra
                && all.is_array()
                && crate::astra::selected(providers, main, &cfg).is_none()
            {
                ui.colored_label(
                    p.warn,
                    format!("未找到 {label}，请绑定供应商或点击「一键配置」。"),
                );
            }
        }
        hint(
            ui,
            "可绑定已保存的 Responses 供应商，或一键复用本机配置、同组网站密钥。",
        );
        if let Some(form) = app.proxy.bind_astra.take() {
            form.show(app, ui, providers, main, label, official || !all.is_array());
        }
        if app.proxy.bind_ultra {
            let group = 153;
            let label = "UltraFast";
            ui.separator();
            ui.strong(format!("配置 {label} · 分组 {group}"));
            let mut opts = vec![
                ("".into(), "优先复用现有密钥".into()),
                ("manual".into(), "手动填写".into()),
            ];
            if app.data("auth")["authenticated"] == true {
                app.load_with("keys", "/api/phuket/keys", json!({"page":1,"pageSize":50}));
                for v in arr(&app.data("keys")["items"])
                    .iter()
                    .filter(|v| v["group_id"] == group && v["status"] == "active")
                {
                    opts.push((display(&v["id"]), s(v, "name").into()));
                }
                opts.push(("new".into(), "新建分组密钥".into()));
            }
            select(ui, "专属密钥", &mut app.proxy.bind_key, &opts, "密钥来源");
            if app.proxy.bind_key == "manual" {
                secret(ui, &mut app.proxy.bind_secret, "仅输入该分组的密钥");
            }
            ui.horizontal_wrapped(|ui| {
                if primary(ui, "确认配置").clicked() {
                    let mut params = if app.proxy.bind_key.is_empty() {
                        json!({})
                    } else {
                        json!({"groupId":group})
                    };
                    params["enableCodexMenu"] = json!(true);
                    params["applyToCodex"] = json!(true);
                    let create = app.proxy.bind_key == "new";
                    if create {
                        params["autoCreatePhuketKey"] = json!(true)
                    }
                    if app.proxy.bind_key == "manual" {
                        params["apiKey"] = json!(std::mem::take(&mut app.proxy.bind_secret))
                    }
                    if let Ok(key) = app.proxy.bind_key.parse::<i64>() {
                        params["phuketKeyId"] = json!(key)
                    }
                    app.confirm(
                        &format!("配置 {label}"),
                        if create {
                            "将创建新的分组密钥并同步本地代理接管。"
                        } else {
                            "会绑定对应通道并同步 Codex 代理配置。"
                        },
                        "专属绑定",
                        "POST",
                        "/api/fast-mode/setup-ultrafast",
                        params,
                        "专属通道已配置。",
                        FAST_REFRESH,
                    );
                }
                if button(ui, "取消").clicked() {
                    app.proxy.clear_sensitive();
                }
            });
            app.feedback(ui, "专属绑定");
        }
    });
    section(ui, "Fast 模型映射");
    card(ui, |ui| {
        let strategies = [
            ("tier_only", "仅档位（推荐）"),
            ("fast_suffix", "映射为 Fast 模型"),
            ("hybrid", "混合模式 · 拒绝时回退"),
        ]
        .map(|(v, t)| (v.into(), t.into()));
        let mut strategy = s(&cfg, "strategy").to_owned();
        if select(ui, "速度策略", &mut strategy, &strategies, "选择策略") {
            cfg["strategy"] = json!(strategy);
        }
        let mut list = compatible
            .iter()
            .flat_map(|v| crate::api::model_names(v))
            .collect::<Vec<_>>();
        list.sort();
        list.dedup();
        let items = list
            .iter()
            .map(|v| (v.clone(), v.clone()))
            .collect::<Vec<_>>();
        let mut removed = None;
        let mut add = None;
        ui.horizontal_wrapped(|ui| {
            if button(ui, "自动匹配全部").clicked() {
                for name in &list {
                    if let Some(base) = name.strip_suffix("-fast").filter(|v| !v.ends_with('-')) {
                        cfg["fastModelMap"][base] = json!(name);
                    }
                }
                app.proxy.show_fast_map = true;
            }
            let size = cfg["fastModelMap"].as_object().map_or(0, |obj| obj.len());
            if button(
                ui,
                format!(
                    "{} {size} 条映射",
                    if app.proxy.show_fast_map {
                        "收起"
                    } else {
                        "展开"
                    }
                ),
            )
            .clicked()
            {
                app.proxy.show_fast_map = !app.proxy.show_fast_map;
            }
        });
        if app.proxy.show_fast_map {
            if let Some(mapping) = cfg["fastModelMap"].as_object() {
                for (name, target) in mapping {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{name}  →  {}", display(target)));
                        if ui.link("移除").clicked() {
                            removed = Some(name.to_owned())
                        }
                    });
                }
            }
            if let Some(name) = removed
                && let Some(obj) = cfg["fastModelMap"].as_object_mut()
            {
                obj.remove(&name);
            }
            ui.horizontal_wrapped(|ui| {
                select(ui, "原模型", &mut app.proxy.map_from, &items, "原模型");
                select(ui, "目标模型", &mut app.proxy.map_to, &items, "目标模型");
                if button(ui, "添加").clicked()
                    && !app.proxy.map_from.is_empty()
                    && !app.proxy.map_to.is_empty()
                {
                    add = Some((app.proxy.map_from.clone(), app.proxy.map_to.clone()))
                }
            });
            if let Some((key, name)) = add {
                cfg["fastModelMap"][key] = json!(name);
            }
        }
        if cfg != *data {
            let action = if auto_sync {
                "保存并同步"
            } else {
                "保存偏好"
            };
            ui.colored_label(p.warn, format!("有未保存的修改。请点击上方「{action}」。"));
        }
    });
    if cfg != *data {
        app.proxy.fast = Some(cfg)
    }
}

pub(super) fn tier(t: &str) -> &'static str {
    match t {
        "default" | "standard" => "标准",
        "fast" | "priority" => "Fast",
        "ultrafast" => "UltraFast",
        "auto" => "自动",
        "flex" => "Flex",
        "unspecified" => "未指定",
        _ => "未知",
    }
}
pub(super) fn elapsed(v: &Value) -> String {
    match v.as_f64() {
        Some(ms) if ms >= 1000. => format!("{:.2} s", ms / 1000.),
        Some(ms) => format!("{ms:.0} ms"),
        None => "—".into(),
    }
}
pub(super) fn status(row: &Value) -> (&'static str, bool) {
    let outcome = usage::outcome(row);
    let ok = outcome == usage::Outcome::Completed;
    if ok && usage::file_request(row) {
        ("代理已读完", true)
    } else {
        (outcome.label(), ok)
    }
}

fn log_count(value: &Value) -> String {
    usage::counter(value).map_or_else(|| "—".into(), |v| v.to_string())
}
pub(super) fn transport(val: &str) -> &'static str {
    match val {
        "websocket" => "WS",
        "http" => "HTTP",
        _ => "未知",
    }
}
// 只去掉和结构化等待值完全相同的重试尾句，保留原因和其他时间信息。
fn log_reason(row: &Value) -> String {
    let reason = short(&crate::redact(s(row, "error").trim()), 195);
    if let Some(ms) = usage::counter(&row["retryAfterMs"])
        && ms.is_multiple_of(1000)
        && !reason.is_empty()
    {
        let seconds = ms / 1000;
        for suffix in [
            format!("，请在 {seconds} 秒后重试。"),
            format!("，请在{seconds}秒后重试。"),
        ] {
            if let Some(body) = reason.strip_suffix(&suffix).filter(|head| !head.is_empty()) {
                return format!("{body}。");
            }
        }
    }
    reason
}

// 先核对整条消息，再决定能否直接显示。不能拿截断后的前缀或脱敏占位符当可信模板。
fn custom_limit_reason(row: &Value) -> Option<&str> {
    if usage::counter(&row["statusCode"]) != Some(429) {
        return None;
    }
    let raw = s(row, "error");
    let text = raw.trim();
    let standard = matches!(
        text,
        "限流"
            | "请求限流"
            | "上游请求限流（429）。"
            | "该组每分钟请求数超限。"
            | "请求过于频繁，请稍后再试。"
            | "请求限流。"
    ) || [
        ("该组每分钟请求数超限，请在 ", " 秒后重试。"),
        ("该组每分钟请求数超限，请在", "秒后重试。"),
        ("连接等待 ", " 秒后中断。"),
    ]
    .into_iter()
    .any(|(head, tail)| {
        text.strip_prefix(head)
            .and_then(|s| s.strip_suffix(tail))
            .is_some_and(|n| {
                (1..=5).contains(&n.len())
                    && n.bytes().all(|b| b.is_ascii_digit())
                    && n.parse::<u32>().is_ok_and(|v| v <= 86_400)
            })
    });
    (!standard).then_some(raw)
}

struct LocalReason<'a> {
    summary: &'static str,
    title: &'static str,
    raw: &'a str,
}

// 先认整句，不因前缀相似就放行后面的普通文字。保留原生及旧版中能指导下一步操作的固定提示。
fn public_stop_hint(text: &str) -> bool {
    matches!(
        text,
        "客户端已取消请求。"
            | "客户端已断开连接。"
            | "等待上游响应超时。"
            | "上游请求超时。"
            | "读取推理请求超时。"
            | "当前协议没有可用的供应商。"
            | "没有供应商可以完成请求。"
            | "供应商地址或请求路径无效。"
            | "供应商不能指回本地代理或管理服务。"
            | "主供应商暂不可用，备用供应商拒绝了请求。请检查备用分组和密钥。"
            | "无法续接上轮响应，请使用完整上下文重新发送。"
            | "当前供应商无法续接，请重新发送完整上下文。"
            | "未配置 UltraFast 专属供应商，请先绑定 UltraFast 分组。"
            | crate::astra::NORMAL_MISSING
            | crate::astra::VIP_MISSING
            | "未配置 UltraFast 专属供应商（Pro500 ultrafast），请先在 Phuket Switch 绑定 UltraFast 分组。"
            | "未配置仅 Astra 专属供应商（Only astra），请先在 Phuket Switch 绑定或一键配置 Only astra 分组。"
            | "此聚合模型已失效，请刷新目录后重新选择。"
            | "当前线路未启用聚合压缩接口。"
            | "聚合模式缺少当前供应商。"
            | "聚合目录只接受完整模型标识，请勿附加速度后缀。"
            | "请通过请求体或 Gemini 模型路径选择聚合模型。"
            | "该模型不支持此接口，请选择同协议的聚合模型。"
            | "请在聚合目录中明确选择 UltraFast 专属模型。"
            | "请使用聚合目录中的 Gemini 模型和受支持的文本接口。"
            | "Claude 专用入口仅在该客户端启用聚合时可用。"
            | "供应商目标不能是本地聚合别名。"
            | "映射后的模型不能是本地聚合别名。"
            | "模型名称无效。"
            | "无效的虚拟速度模型名称。"
            | "模型名称编码无效。"
            | "请求路径无效，或请求体不是包含合法模型名的 JSON 对象。"
            | "请提交有效的 JSON 请求。"
            | "推理请求应使用 JSON 格式。"
            | "请求体超出 128 MiB 限制。"
            | "请求超出 WebSocket 单帧大小限制。"
    )
}

fn local_reason(row: &Value) -> Option<LocalReason<'_>> {
    let code = usage::counter(&row["statusCode"]);
    if code == Some(429) {
        return custom_limit_reason(row).map(|raw| LocalReason {
            summary: "请求限流",
            title: "限流原文 · 仅本机",
            raw,
        });
    }
    let raw = s(row, "error");
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let outcome = usage::outcome(row);
    if !matches!(outcome, usage::Outcome::Unsent | usage::Outcome::Cancelled)
        || public_stop_hint(text)
    {
        return None;
    }
    // 终态由日志统一口径认定。旧记录里的 502 只保留为记录码，不据此反推上游故障。
    let cancelled = outcome == usage::Outcome::Cancelled;
    let summary = match code {
        Some(502) => "无法据此确认上游故障",
        _ if cancelled => "取消不代表上游已停止",
        _ if usage::counter(&row["attempts"]).is_some_and(|n| n > 0) => {
            "状态与尝试次数不一致，请核对记录"
        }
        Some(503) if text == "No active provider is available for this protocol." => {
            "当前协议没有可用的供应商。"
        }
        Some(401 | 403) => "请核对授权和分组权限",
        Some(402) => "请核对余额或额度",
        Some(400 | 413 | 422) => "请核对请求参数和大小",
        Some(503) => "请核对可用的供应商和分组",
        Some(408 | 504) => "请核对请求超时设置",
        _ => "请核对请求条件和本机配置",
    };
    Some(LocalReason {
        summary,
        title: if cancelled {
            "取消原文 · 仅本机"
        } else {
            "未发送原文 · 仅本机"
        },
        raw,
    })
}

fn local_original(ui: &mut Ui, row: &Value, reason: &LocalReason<'_>) {
    // 查看状态只属于这一行与本次快照。浮层不缓存原文，切换记录、离页或失焦时不跟随。
    // 时分秒只供阅读。同一秒内的多条记录仍由各自的行和入口区分。
    let source = (reason.title, std::ptr::from_ref(row));
    let popup_id = ui.make_persistent_id(source).with("本机浮层");
    let label = if egui::Popup::is_id_open(ui.ctx(), popup_id) {
        "收起脱敏原文"
    } else {
        "查看脱敏原文"
    };
    let link = ui
        .push_id(source, |ui| {
            // 查看是本机操作，不把入口文字或浮层内容放进文本选区。
            ui.style_mut().interaction.selectable_labels = false;
            ui.link(RichText::new(label).size(12.5))
        })
        .inner;
    let screen = ui.ctx().content_rect();
    // 右侧留出浮层边距和「预览单条报告」，日志还要给「反馈请求问题」让位。
    let reserve = if ui.layer_id().order == egui::Order::Foreground {
        120.
    } else {
        220.
    };
    // 相邻两行可能分别有或没有等待提示。按本页最靠右的入口对齐，不靠点击穿透浮层。
    let column = ui
        .stack()
        .iter()
        .find_map(|s| s.tags().get_downcast::<f32>(WAIT_COLUMN))
        .copied();
    let right_edge = link.rect.right() + column.map_or(0., |w| (w - wait_width(ui, row)).max(0.));
    let room = ui.max_rect().right() - right_edge - reserve;
    let dock = column.is_some() && room >= 140.;
    // 在窄列仍能容纳正文时，给入口和上方状态留出一个按钮高度的间距。
    let right_edge = if !dock {
        link.rect.right()
    } else if room < 250. {
        right_edge + (room - 168.).clamp(0., link.rect.height())
    } else {
        right_edge
    };
    let available = ui.max_rect().right() - right_edge - reserve;
    let gap = 9.;
    let width = available
        .clamp(if dock { 140. } else { 300. }, 432.)
        .min((screen.width() - 64.).max(200.));
    let popup = egui::Popup::from_toggle_button_response(&link)
        .id(popup_id)
        .align(egui::RectAlign::RIGHT_START)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(width)
        .gap(gap);
    if !link.clicked() && !popup.is_open() {
        return;
    }
    let mut max_height = (screen.height() * 0.35).clamp(72., 240.);
    let popup = if available < width {
        // 等待提示把入口推到右侧时，改在入口下方或上方展开，不占用右侧的报告按钮。
        let below = screen.bottom() - link.rect.bottom();
        let chrome = 108.;
        let (side, y, room) = if below >= chrome + 72. {
            (egui::RectAlign::BOTTOM_START, link.rect.bottom(), below)
        } else {
            (
                egui::RectAlign::TOP_START,
                link.rect.top(),
                link.rect.top() - screen.top(),
            )
        };
        // 给标题、隐私提示和边距留出空间；正文超出后只在浮层内滚动。
        max_height = max_height.min((room - chrome).max(72.));
        let left = (ui.max_rect().right() - reserve - width + gap).max(screen.left());
        popup.align(side).at_position(pos2(left, y))
    } else {
        // 从本条记录上沿向下展开，左侧时间与入口不动。长文接近窗底才往上让位。
        let height = popup.get_expected_size().unwrap_or_default().y;
        let top = (link.rect.top() - 2. * link.rect.height())
            .min(screen.bottom() - height - ui.spacing().item_spacing.y)
            .max(screen.top());
        popup.at_position(pos2(right_edge, top))
    };
    let compact = width < 250. && dock;
    let mut next_line = None;
    let close = |ui: &mut Ui| {
        right(ui, |ui| {
            if ui.link("收起原文").clicked() {
                ui.close();
            }
        });
    };
    // 在按下别处时就收起，避免启动报告的那一帧在弹窗后方继续画出普通文字。
    let press = ui.input(|i| {
        i.pointer
            .any_pressed()
            .then(|| i.pointer.interact_pos())
            .flatten()
    });
    if !ui.is_rect_visible(link.rect)
        || !ui.input(|i| i.focused)
        || ui.memory(|m| {
            m.top_modal_layer()
                .is_some_and(|layer| layer != ui.layer_id())
        })
        || press.is_some_and(|pos| {
            !link.rect.contains(pos) && !popup.get_popup_rect().is_some_and(|r| r.contains(pos))
        })
    {
        egui::Popup::close_id(ui.ctx(), popup.get_id());
        return;
    }
    popup.show(|ui| {
        ui.style_mut().interaction.selectable_labels = false;
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 4.;
        ui.horizontal(|ui| {
            ui.strong(reason.title);
            // 与原行使用相同的本地时间转换；解析失败时不显示原串或猜测时间。
            if let Ok(stamp) = chrono::DateTime::parse_from_rfc3339(s(row, "createdAt")) {
                let clock = stamp
                    .with_timezone(&chrono::Local)
                    .format("%H:%M:%S")
                    .to_string();
                let text = RichText::new(clock)
                    .monospace()
                    .size(12.5)
                    .color(palette(ui).secondary());
                if compact {
                    next_line = Some(text);
                } else {
                    ui.label(text);
                }
            }
            if !compact {
                close(ui);
            }
        });
        if compact {
            ui.horizontal(|ui| {
                if let Some(text) = next_line {
                    ui.label(text);
                }
                close(ui);
            });
        }
        hint(ui, "已脱敏，普通文字仍可能含隐私。原文不加入报告。");
        ui.separator();
        // 使用与请求日志相同的严格错误脱敏。保留原有换行和安全尾句，不做列表摘要截断。
        let mut clean = reason.raw.to_owned();
        crate::error::redaction::message(&mut clean);
        // 只在正文溢出时为细轨留出独立宽度，静止和悬停时都不覆盖文字。
        ui.spacing_mut().scroll = egui::style::ScrollStyle {
            bar_width: 4.,
            bar_inner_margin: 8.,
            foreground_color: true,
            ..egui::style::ScrollStyle::solid()
        };
        ui.visuals_mut().extreme_bg_color = palette(ui).strong_border();
        let mut area = ScrollArea::vertical()
            .max_height(max_height)
            .auto_shrink([false, true]);
        if compact {
            // 初次排版时还不知道窄列会折几行。先用可用高度测量，再按实际正文收缩，
            // 避免中等长度的短文沿用上一帧的单行高度，出现不必要的滚动条。
            area = area.min_scrolled_height(max_height);
        }
        area.show(ui, |ui| {
            ui.add(Label::new(clean).wrap().selectable(false));
        });
    });
}

pub(super) enum LogAction {
    Report,
    Feedback,
}

fn model_detail(ui: &mut Ui, request: &str, target: &str, attempted: bool, repeated: bool) {
    let p = palette(ui);
    let width = ui.available_width();
    let font = egui::TextStyle::Body.resolve(ui.style());
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(16., 3.);
        ui.spacing_mut().interact_size.y = 18.;
        let mut field = |name: &str, value: &str| {
            // 以整格换行，只有单格超过整行宽度时才在值内折行。详情保留完整可见名称。
            let mut job = egui::text::LayoutJob::simple(
                format!("{name}  "),
                font.clone(),
                p.secondary(),
                width,
            );
            job.append(value, 0., egui::TextFormat::simple(font.clone(), p.text));
            job.wrap.break_anywhere = true;
            ui.add(Label::new(ui.painter().layout_job(job)));
        };
        let alias = crate::aggregation::is_alias(request);
        let requested = if alias {
            "请求别名"
        } else {
            "请求模型"
        };
        if request == target {
            // 初始化时两个字段就可能相同；没有尝试凭据时，不把预填值当选路结果。
            match request {
                "—" => field("模型", "未记录"),
                "模型已隐藏" | "[已隐藏]" | "[省略]" => field("模型", "已隐藏"),
                _ if !attempted || alias => field(requested, request),
                _ if repeated => field("请求 / 本机末次选用", request),
                _ => field("请求 / 本机选用", request),
            }
        } else {
            field(requested, request);
            // 这是本机准备的目标名，不是上游自报；前一次尝试的型号可能不同。
            let name = if !attempted || target == "—" {
                "本机目标"
            } else if repeated {
                "本机末次选用"
            } else {
                "本机选用"
            };
            field(name, target);
        }
    });
}

pub(super) fn log_item(
    ui: &mut Ui,
    row: &Value,
    sources: &usage::labels::Sources,
    mut expanded: Option<&mut bool>,
) -> Option<LogAction> {
    let in_logs = expanded.is_some();
    if in_logs {
        ui.spacing_mut().interact_size.y = 24.;
        ui.spacing_mut().item_spacing.y = 5.;
    }
    let p = palette(ui);
    let (label, ok) = status(row);
    let diagnosis = gateway::read(row);
    let attempts = usage::counter(&row["attempts"]);
    let repeated = attempts.is_some_and(|n| n > 1);
    if diagnosis.is_some() && !in_logs {
        // 用量弹窗与请求日志使用相近的行距，避免短提示继承整行按钮高度。
        ui.spacing_mut().interact_size.y = 24.;
        ui.spacing_mut().item_spacing.y = 6.;
    }
    let is_model = usage::model_request(row);
    let attempted =
        attempts.is_some_and(|n| n > 0) && !matches!(label, "未发送" | "已取消" | "结果未知");
    let model_name = |key| {
        let raw = s(row, key);
        sources.model(if raw.trim().is_empty() { "" } else { raw })
    };
    let (requested, target) = (model_name("model"), model_name("effectiveModel"));
    let reading = usage::cache_reading(row);
    let pair = reading.ok();
    let unknown = label == usage::Outcome::Unknown.label();
    let code = log_count(&row["statusCode"]);
    // 非模型 502 也可能只有通用故障记录。只调整次数用词，不把它当作模型建连证据。
    let uncertain = diagnosis.is_some_and(gateway::Diagnosis::uncertain_delivery)
        || !is_model
            && code == "502"
            && matches!(
                usage::outcome(row),
                usage::Outcome::Failed | usage::Outcome::Interrupted
            );
    let color = if unknown {
        p.muted
    } else if ok {
        p.good
    } else if matches!(label, "已取消" | "未发送") {
        p.warn
    } else {
        p.bad
    };
    let route = format!(
        "{} → {}",
        transport(s(row, "transport")),
        if label == "未发送" {
            "未发送"
        } else {
            transport(s(row, "upstreamTransport"))
        }
    );
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().interact_size.y = 23.;
        let t = time_label(s(row, "createdAt"));
        ui.label(RichText::new(t).size(12.5).monospace().color(p.muted));
        hint(ui, app_name(s(row, "appType")));
        let model = match (requested, target) {
            ("—", name) | (name, "—") => name.to_owned(),
            (a, b) if a == b => a.to_owned(),
            (a, b) if is_model && !attempted => format!("{a} · 目标 {b}"),
            (a, b) => format!("{a} → {b}"),
        };
        let budget = (ui.available_size_before_wrap().x
            - if in_logs && is_model && ok {
                270.
            } else {
                215.
            })
        .clamp(94., 360.);
        let text = connection::Source::plain(&model).layout(ui, budget, heading(13.5), p.text);
        ui.add(Label::new(text).extend()).on_hover_text(model);
        if !is_model {
            let kind = match s(row, "fileAction") {
                "upload" => "文件上传",
                "content" => "文件下载",
                "delete" => "文件删除",
                "list" => "文件列表",
                "get" => "文件信息",
                _ if usage::file_request(row) => "文件操作",
                _ => "非推理",
            };
            chip(ui, kind, p.muted);
        }
        if unknown || code == "—" && matches!(label, "已取消" | "未发送") {
            chip(ui, label, color);
        } else if let Some(prefix) = log_badge_prefix(row, label, diagnosis) {
            chip(ui, &format!("{prefix} {code} · {label}"), color);
        } else {
            chip(ui, &format!("{code} · {label}"), color);
        }
        right(ui, |ui| {
            if usage::counter(&row["latencyMs"]).is_some() {
                ui.strong(elapsed(&row["latencyMs"]))
                    .on_hover_text("总耗时");
            } else {
                hint(ui, "耗时未上报");
            }
            if in_logs && is_model && ok {
                chip(
                    ui,
                    &format!("缓存 {}", usage::pair_label(pair)),
                    if pair.is_some_and(|(read, _)| read > 0) {
                        p.accent
                    } else {
                        p.muted
                    },
                );
            }
        });
    });
    let retry = usage::counter(&row["retryAfterMs"])
        .map(|_| format!("上游建议等待 {}", elapsed(&row["retryAfterMs"])));
    // 请求日志和用量明细共用这一行。502 只展示一次固定诊断，不再拼接错误原文。
    let local = diagnosis.is_none().then(|| local_reason(row)).flatten();
    let reason = diagnosis
        .is_none()
        .then(|| {
            local
                .as_ref()
                .map_or_else(|| log_reason(row), |v| v.summary.to_owned())
        })
        .filter(|s| !s.is_empty());
    if diagnosis.is_some() || reason.is_some() || !ok && retry.is_some() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = 20.;
            if let Some(diagnosis) = diagnosis {
                diagnosis.show(ui, repeated);
            } else if let Some(reason) = reason {
                ui.colored_label(p.bad, reason);
            }
            if !ok && let Some(wait) = &retry {
                ui.add(Label::new(RichText::new(wait).size(13.).color(p.muted)).extend());
            }
            if let Some(original) = local.as_ref().filter(|v| !v.raw.trim().is_empty()) {
                local_original(ui, row, original);
            }
        });
    }

    let mut facts = Vec::new();
    if ["providerName", "providerId", "phuketGroupName"]
        .iter()
        .any(|key| !s(row, key).is_empty())
    {
        facts.push(sources.log_source(row));
    }
    if !s(row, "transport").is_empty() || !s(row, "upstreamTransport").is_empty() {
        facts.push(route);
    }
    if let Some(status) = diagnosis.and_then(gateway::Diagnosis::http) {
        facts.push(format!("上游 HTTP {status}"));
    }
    if !is_model {
        facts.push("不计入模型成功率和用量".into());
    } else {
        let [request, sent, upstream] =
            ["clientServiceTier", "serviceTier", "actualServiceTier"].map(|key| tier(s(row, key)));
        if uncertain {
            // 本机选择不证明发送成功；有多次尝试时，上游档位也可能来自此前的响应。
            if request != sent {
                facts.push(format!("客户端档位 {request}"));
            }
            if request != "未知" || sent != "未知" || upstream != "未知" {
                facts.push(format!("本机目标档位 {sent}"));
                facts.push(if upstream == "未知" {
                    "上游档位未知".into()
                } else if repeated {
                    format!("本轮上游档位 {upstream}")
                } else {
                    format!("上游档位 {upstream}")
                });
            }
        } else if request == sent && sent == upstream {
            if sent != "未知" {
                facts.push(format!("服务档位 {sent}"));
            }
        } else {
            // 服务档位与上游 HTTP 状态是不同读数。相同档位合并，变化时保留各自的来源。
            let source = if attempted { "发出" } else { "目标" };
            if request == sent {
                facts.push(format!("客户端/{source}档位 {sent}"));
            } else {
                facts.push(format!("客户端档位 {request}"));
                facts.push(format!("{source}档位 {sent}"));
            }
            facts.push(if upstream == "未知" {
                "上游档位未知".into()
            } else {
                format!("上游档位 {upstream}")
            });
        }
    }
    if let Some(attempts) = attempts {
        let action = if uncertain {
            "尝试"
        } else if is_model && !attempted {
            "尝试记录"
        } else {
            "发送"
        };
        facts.push(format!("{action} {attempts} 次"));
    }
    if usage::counter(&row["firstTokenMs"]).is_some() {
        let field = if repeated { "本轮首字" } else { "首字" };
        facts.push(format!("{field} {}", elapsed(&row["firstTokenMs"])));
    }
    if !facts.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = 18.;
            ui.spacing_mut().item_spacing = vec2(10., 2.);
            for value in facts {
                ui.add(Label::new(RichText::new(value).size(12.5).color(p.muted)).extend());
            }
        });
    }
    if is_model {
        match reading {
            Ok((read, input)) if !in_logs => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("配对命中率：{}", usage::pair_label(pair)))
                            .font(heading(14.))
                            .color(p.accent),
                    );
                    hint(
                        ui,
                        &format!(
                            "读取 {} / 输入 {}",
                            usage::number(read),
                            usage::number(input)
                        ),
                    );
                });
            }
            Err(note) if !in_logs || ok || unknown => {
                hint(ui, note);
            }
            _ => {}
        }
    }
    let open = expanded.as_deref().copied();
    let header = egui::CollapsingHeader::new("用量与转发详情")
        .default_open(open.unwrap_or(false))
        .open(open);
    let detail = header.show(ui, |ui| {
        if usage::file_request(row) {
            hint(
                ui,
                "文件状态和耗时统计到代理读取上游结束。无法确认客户端是否收齐或已保存文件。",
            );
        }
        if is_model {
            model_detail(ui, requested, target, attempted, repeated);
            ui.label(format!(
                "输入 {}　缓存读取 {}　输出 {}　总计 {} 词元",
                log_count(&row["inputTokens"]),
                pair.map_or_else(|| "—".into(), |(read, _)| read.to_string()),
                log_count(&row["outputTokens"]),
                usage::total_tokens(row).map_or_else(|| "—".into(), |v| v.to_string())
            ));
        }
        let tag = usage::conversation(row);
        if !tag.is_empty() {
            hint(ui, &format!("会话  {}", usage::labels::session(tag)))
        }
        if ok && let Some(wait) = &retry {
            hint(ui, wait);
        }
        if let Some(diagnosis) = diagnosis {
            if let Some(detail) = diagnosis.detail() {
                hint(ui, detail);
            }
            if matches!(row["retryBlocked"].as_str(), Some("result" | "uncertain")) {
                hint(ui, "本次已阻止自动重放。");
            }
        } else if let Some(reason) = row["retryBlocked"].as_str() {
            if matches!(label, "已取消" | "未发送") {
                // 冲突的历史终态不能单凭防重放字段认定已产生输出或实际执行。
                if matches!(reason, "result" | "uncertain") {
                    hint(ui, "本次已阻止自动重放。");
                }
            } else {
                ui.label(if reason == "result" {
                    "已产生输出、用量或调用，不自动重放。"
                } else {
                    "执行结果不明确，不自动重放。"
                });
            }
        }
        let native = &row["nativeCache"];
        if native.is_object() {
            // 旧日志的诊断字段只显示已知枚举，不能拿诊断结果替代读取计数。
            let status = |key| match s(native, key) {
                v @ ("anonymous" | "same" | "expired" | "first" | "linked" | "branch" | "off"
                | "client" | "sent" | "baseline" | "skipped" | "added" | "waiting"
                | "rejected") => v,
                _ => "—",
            };
            let result = match s(&native["result"], "type") {
                "cache_hit" if pair.is_some_and(|(read, _)| read > 0) => "cache_hit",
                "cache_miss" if pair.is_some_and(|(read, _)| read == 0) => "cache_miss",
                v @ ("comparison_response_not_found" | "unavailable") => v,
                _ => "—",
            };
            ui.label(format!(
                "缓存连续性 {} · 诊断 {} · 断点 {} · 结果 {}",
                status("continuity"),
                status("diagnostic"),
                status("breakpoint"),
                result
            ));
        }
        for event in arr(&row["retryEvents"]) {
            let reason = match s(event, "reason") {
                "fast" => "速度回退",
                "failover" => "故障转移",
                "cache" => "缓存参数回退",
                "media" => "媒体兼容回退",
                "continuation" => "补全续接历史",
                "ws" => "WebSocket 转 HTTP",
                _ => "上游重试",
            };
            hint(ui, &format!("{} · {reason}", log_count(&event["status"])));
        }
    });
    if detail.header_response.clicked()
        && let Some(opened) = expanded.take()
    {
        *opened = !*opened;
        ui.ctx().request_repaint();
    }
    // 与展开按钮共用一行，但点击区域和按键身份独立。换快照后不能在新行完成旧点击。
    let line = detail.header_response.rect;
    let feedback = in_logs && log_status_matches(row, 2);
    let action = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.x = 20.;
        let help = feedback
            && ui
                .link("反馈请求问题")
                .on_hover_text("只选择反馈类型，不带入该条请求或错误原文。")
                .clicked();
        let preview = ui
            .push_id(std::ptr::from_ref(row), |ui| ui.link("预览单条报告"))
            .inner
            .clicked();
        if help {
            Some(LogAction::Feedback)
        } else {
            preview.then_some(LogAction::Report)
        }
    };
    let measure = |name: &str| {
        ui.painter()
            .layout_no_wrap(
                name.into(),
                egui::TextStyle::Body.resolve(ui.style()),
                p.text,
            )
            .size()
            .x
            .ceil()
    };
    let width = measure("预览单条报告")
        + 2.
        + if feedback {
            measure("反馈请求问题") + 20.
        } else {
            0.
        };
    let left = ui.max_rect().right() - width;
    if left >= line.right() + 12. {
        let rect = Rect::from_min_max(
            pos2(left, line.top()),
            pos2(ui.max_rect().right(), line.bottom()),
        );
        let mut controls = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        action(&mut controls)
    } else {
        ui.horizontal_wrapped(action).inner
    }
}
fn log_status_matches(v: &Value, filter: usize) -> bool {
    use usage::Outcome;
    match filter {
        1 => usage::outcome(v) == Outcome::Completed,
        2 => matches!(
            usage::outcome(v),
            Outcome::Failed | Outcome::Interrupted | Outcome::Incomplete
        ),
        3 => usage::outcome(v) == Outcome::Cancelled,
        4 => usage::cache_pair(v).is_some_and(|(read, _)| read > 0),
        5 => usage::file_request(v),
        UNKNOWN => usage::outcome(v) == Outcome::Unknown,
        _ => true,
    }
}

fn log_terminal(word: &str) -> Option<&str> {
    match word {
        "取消" => Some("已取消"),
        "断流" => Some("流中断"),
        "未发送" | "已取消" | "完成" | "未完成" | "流中断" | "失败" | "代理已读完" => {
            Some(word)
        }
        _ => None,
    }
}

// 绘制和反查共用前缀。仅见 502 不能区分上游返回、本机诊断或取消时留下的记录码。
fn log_badge_prefix(
    row: &Value,
    label: &str,
    diagnosis: Option<gateway::Diagnosis>,
) -> Option<&'static str> {
    if matches!(label, "已取消" | "未发送") && usage::counter(&row["statusCode"]) == Some(502)
    {
        Some("记录码")
    } else if diagnosis.is_some_and(gateway::Diagnosis::local) {
        Some("本机")
    } else {
        None
    }
}

// 只识别“状态码 · 终态”及其空格简写，其余输入仍按原来的完整查询词搜索。
fn log_badge(query: &str) -> Option<(u64, &str, Option<&str>)> {
    let (code, word) = query
        .split_once('·')
        .or_else(|| query.split_once(char::is_whitespace))?;
    let code = code.trim_end();
    let (prefix, code) = match code.split_once(' ') {
        Some((p @ ("本机" | "记录码"), n)) => (Some(p), n.trim_start()),
        _ => (None, code),
    };
    if code.len() != 3 || !matches!(code.as_bytes()[0], b'1'..=b'9') {
        return None;
    }
    Some((code.parse().ok()?, log_terminal(word.trim_start())?, prefix))
}

impl State {
    fn matching_logs<'a>(&mut self, data: &'a Arc<Value>) -> (usize, Vec<&'a Value>) {
        let query = usage::labels::log_query(&self.view.search);
        let group = match query.as_str() {
            "未知" | "结果未知" => Some(UNKNOWN),
            "失败或断流" => Some(2),
            _ => None,
        };
        let terminal = log_terminal(&query);
        let badge = log_badge(&query);
        let terms = (!query.is_empty() && group.is_none() && badge.is_none())
            .then(|| self.log_sources.log_terms(data));
        let mut total = 0;
        let mut rows = Vec::new();
        let mut exact = false;
        for (index, row) in arr(&data["items"]).iter().enumerate() {
            match &self.log_link {
                Some(LogLink::Scoped { scope, .. }) if !scope.includes(row) => continue,
                Some(LogLink::Expired { .. }) => break,
                _ => {}
            }
            total += 1;
            if group.is_some_and(|filter| !log_status_matches(row, filter))
                || badge.is_some_and(|(code, word, prefix)| {
                    usage::counter(&row["statusCode"]) != Some(code)
                        || status(row).0 != word
                        || prefix.is_some_and(|p| {
                            log_badge_prefix(row, word, gateway::read(row)) != Some(p)
                        })
                })
            {
                continue;
            }
            if let Some(terms) = terms {
                let term = &terms[index];
                // 可见会话或短码精确命中优先于同字样的模型。重名保留全部，状态筛选不能回退到模糊结果。
                // 终态词与可见名称同名时，优先保留完整名称；分区仍在命中后取交集。
                let named = term.text.contains(&query);
                if term.exact_label(&query)
                    || terminal.is_some() && named && term.text.lines().any(|v| v == query)
                {
                    if !exact {
                        rows.clear();
                        exact = true;
                    }
                } else if exact || !named && terminal != Some(term.terminal) {
                    continue;
                }
            }
            if log_status_matches(row, self.view.filter) {
                rows.push(row);
            }
        }
        (total, rows)
    }
}

pub(super) fn log_save_status(ui: &mut Ui, data: &Value) {
    let has_route = data["pendingRecoveryError"] == true;
    if has_route {
        ui.colored_label(
            palette(ui).warn,
            "暂存日志未能完整恢复或收尾。请到「本地代理 → 请求日志」核查暂存。",
        );
    }
    write_status(ui, data, has_route);
}

fn write_status(ui: &mut Ui, data: &Value, has_route: bool) {
    if let Some(count) = data["pendingLogWrites"].as_u64().filter(|n| *n > 0) {
        hint(
            ui,
            &format!("待写 {count} 条：数据库暂时忙，记录仍可查询，解锁后自动保存。"),
        );
    }
    if let Some(n) = data["logWriteFailures"].as_u64().filter(|n| *n > 0) {
        ui.colored_label(
            palette(ui).warn,
            format!(
                "本次运行有 {n} 条日志未能保存。先核对原应用回复和服务平台用量，请勿为补日志重发。"
            ),
        );
        // 用量和通道页已有暂存提示时，不重复列出同一个入口。
        let reopen = if has_route {
            "重开后如有提示请先核查暂存。"
        } else {
            "重开后到「本地代理 → 请求日志」，如有提示请先核查暂存。"
        };
        hint(
            ui,
            &format!(
                "模型可能已收到请求，本机统计也可能漏记这笔。若保存仍失败，先检查数据目录的写入权限或占用。\n等请求结束后再正常退出。{reopen}"
            ),
        );
    }
}
// 范围与日志页的附加筛选分层；只有明确查看全部才解除范围。
fn log_scope_bar(
    app: &mut Studio,
    ui: &mut Ui,
    totals: Option<(usize, usize)>,
    pager: &mut Option<LogPages>,
) -> bool {
    let count = match totals {
        Some((n, kept)) if n != kept => format!(" {n} 条 / 最近 {kept} 条"),
        Some((n, _)) => format!(" {n} 条"),
        None => String::new(),
    };
    let Some(link) = &app.proxy.log_link else {
        return false;
    };
    let origin = link.origin();
    let health = origin == Origin::Health;
    let from = if health {
        "健康范围"
    } else {
        "用量范围"
    };
    let (title, labels, wire, release, channel) = match link {
        LogLink::Scoped { scope, .. } => match &**scope {
            LogScope::Usage(s) => (
                format!("{from}{count}"),
                s.labels.as_slice(),
                s.wire,
                true,
                None,
            ),
            LogScope::Health(s) => (
                format!("{from}{count}"),
                std::slice::from_ref(&s.caption),
                "",
                true,
                Some(s),
            ),
        },
        LogLink::Released(_) => (format!("全部日志{count}"), &[][..], "", false, None),
        LogLink::Expired { cleared, .. } => (
            if *cleared {
                format!("本机日志已清空，原{from}不再适用。")
            } else {
                format!("{from}已失效，请返回重新选择。")
            },
            &[][..],
            "",
            true,
            None,
        ),
    };
    let mut back = false;
    let mut all = false;
    let paged = pager.is_some();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(title).font(heading(13.)));
        if !release {
            hint(ui, "查找已重置");
        } else if !wire.is_empty() {
            chip(ui, wire, palette(ui).accent);
        } else if labels.is_empty() && matches!(link, LogLink::Scoped { .. }) {
            hint(ui, "仅模型请求");
        }
        right(ui, |ui| {
            back = soft_action(
                ui,
                if health {
                    "返回通道监控"
                } else {
                    "返回用量"
                },
            )
            .clicked();
            const ALL: &str = "查看全部日志";
            if release {
                all = button(ui, ALL)
                    .on_hover_text("解除范围并从第 1 页显示全部记录。也会重置原来的普通日志查找。")
                    .clicked();
            } else {
                // 用原按钮的宽度展示解除提示，原位连点不会误翻页或返回来源。
                let ink = palette(ui).muted;
                let width = ui
                    .painter()
                    .layout_no_wrap(ALL.into(), FontId::proportional(12.8), ink)
                    .size()
                    .x
                    + 2. * ui.spacing().button_padding.x;
                ui.add_sized(
                    [width, 32.],
                    Label::new(RichText::new(format!("已解除{from}")).size(13.).color(ink))
                        .selectable(false),
                );
            }
            if let Some(pages) = pager.take_if(|p| p.reserve_inline(ui)) {
                pages.buttons(ui, &mut app.proxy.view.page);
                hint(ui, &pages.caption(app.proxy.view.page));
            }
        });
    });
    if !labels.is_empty() {
        if paged && pager.is_none() {
            // 来源和刷新时间均为文字，外层也按原有的 20 点文字行排版，不再预留按钮高度。
            ui.spacing_mut().interact_size.y = 20.;
        }
        let width = ui.available_width();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 18.;
            ui.spacing_mut().interact_size.y = 20.;
            for part in labels {
                let label = connection::Source::plain(part).layout(
                    ui,
                    width.min(465.),
                    FontId::proportional(12.8),
                    palette(ui).secondary(),
                );
                ui.add(Label::new(label).extend()).on_hover_text(part);
            }
            if channel.is_some_and(lab::health::Scope::grouped) {
                ui.label(
                    RichText::new("标题按分组，行内短码为供应商")
                        .size(12.)
                        .color(palette(ui).muted),
                );
            }
        });
    }
    if back {
        if health {
            if let Some(selected) = channel {
                app.lab.return_to_health(selected.clone());
            }
            app.go_tab(Page::Monitor, 0);
        } else {
            app.go_tab(Page::Usage, 2);
        }
    } else if all {
        app.proxy.all_logs(&app.ctx);
        app.proxy.log_link = Some(LogLink::Released(origin));
        app.ctx.request_repaint();
    }
    back || all
}

fn log_search_hint(ui: &Ui, search: &Response) {
    if !(search.hovered() || search.has_focus())
        || !ui.input(|i| i.focused && i.pointer.has_pointer())
    {
        return;
    }
    // 右对齐区排完刷新按钮后，只在余下的空白内绘字，不分配控件、不改变换行或焦点。
    let gap = ui.available_rect_before_wrap().intersect(ui.clip_rect());
    let center = pos2(gap.center().x, search.rect.center().y);
    let ink = palette(ui).muted;
    for (text, size) in [
        ("同名用短码 · 可搜会话别名、502、断流或“未知”", 12.),
        ("同名用短码 · 搜 502 或未知", 12.),
        ("搜 502、短码或未知", 12.),
        ("搜502/短码/未知", 11.6),
    ] {
        let line = ui
            .painter()
            .layout_no_wrap(text.into(), FontId::proportional(size), ink);
        let bounds = Rect::from_center_size(center, line.size());
        if gap.contains_rect(bounds) {
            ui.painter().galley(bounds.min, line, ink);
            break;
        }
    }
}

fn log_tools(app: &mut Studio, ui: &mut Ui, enabled: bool) -> (bool, bool) {
    let enabled = enabled && !app.log_snapshot.recovery.active();
    let mut preview = false;
    let mut clear = false;
    ui.horizontal_wrapped(|ui| {
        let prompt = if app.proxy.view.show_status_example && ui.input(|i| i.focused) {
            "可搜状态、状态码，如 499 · 未发送"
        } else {
            "搜索模型、分组、会话、来源或状态码"
        };
        let search = filter(ui, &mut app.proxy.view.search, prompt);
        // 原搜索框负责判断悬停和焦点。提示只画在预览与刷新按钮之间的空白处，
        // 不遮挡上方页签、下方状态筛选和刷新时间。
        app.proxy.log_editor = Some(search.id);
        // 进入空框时给出示例；输入、撤销或清空后恢复通用提示，不改变焦点或撤销栈。
        app.proxy.view.show_status_example = search.has_focus()
            && app.proxy.view.search.is_empty()
            && (search.clicked()
                || search.gained_focus()
                || app.proxy.view.show_status_example && ui.input(|i| i.keys_down.is_empty()));
        if search.changed() {
            app.proxy.view.reset_filter();
        }
        toggle(ui, &mut app.proxy.auto_logs, "自动刷新");
        preview = ui
            .add_enabled_ui(enabled && !app.busy("清空日志"), |ui| {
                button(ui, "预览脱敏报告")
            })
            .inner
            .on_hover_text(
                "先查看报告范围和完整正文，确认后再复制。单条报告可直接在对应记录上预览。",
            )
            .clicked();
        right(ui, |ui| {
            clear = ui
                .add_enabled_ui(!app.busy(log_snapshot::CLEAR), |ui| danger(ui, "清空"))
                .inner
                .on_hover_text("清空全部本机请求日志，包括筛选以外、其他页及暂存的记录。")
                .clicked();
            if icon_button(ui, Icon::Refresh, "立即刷新").clicked() {
                log_snapshot::refresh(app);
            }
            log_search_hint(ui, &search);
        });
    });
    (preview, clear)
}

// 页码和两个按钮只排一次。能借用范围栏的空位时靠近放，否则仍占独立一行。
struct LogPages {
    total: usize,
    pages: usize,
}

impl LogPages {
    fn new(page: &mut usize, total: usize) -> Option<Self> {
        let pages = total.div_ceil(LOG_PAGE_SIZE);
        if pages > 0 {
            *page = (*page).min(pages - 1);
        }
        (pages > 1).then_some(Self { total, pages })
    }

    fn caption(&self, page: usize) -> String {
        format!("共 {} 条 · 第 {} / {} 页", self.total, page + 1, self.pages)
    }

    fn reserve_inline(&self, ui: &mut Ui) -> bool {
        let width = |text: &str, font| {
            ui.painter()
                .layout_no_wrap(text.to_owned(), font, palette(ui).muted)
                .size()
                .x
                .ceil()
        };
        let spacing = ui.spacing();
        let button = |name| {
            width(name, egui::TextStyle::Button.resolve(ui.style())) + 2. * spacing.button_padding.x
        };
        // 按末页的位数留足宽度，翻到两位页码时也不移动按钮。
        let needed = width(&self.caption(self.pages - 1), FontId::proportional(13.))
            + button("上一页")
            + button("下一页");
        let gap = ((ui.available_width() - needed) / 2.).floor();
        if gap < 6. {
            return false;
        }
        // 只分配右侧空位。两处内间距至少 6 点，有富余再与「查看全部日志」拉开。
        let inner = spacing.item_spacing.x.min(gap);
        ui.spacing_mut().item_spacing.x = inner;
        ui.add_space((gap - inner).min(8.));
        true
    }

    fn buttons(&self, ui: &mut Ui, page: &mut usize) {
        if ui
            .add_enabled(*page + 1 < self.pages, Button::new("下一页"))
            .clicked()
        {
            *page += 1;
        }
        if ui.add_enabled(*page > 0, Button::new("上一页")).clicked() {
            *page -= 1;
        }
    }
}

// 只在当前绘制范围传递提示所占的宽度；不保存行号、账号或内容。
const WAIT_COLUMN: &str = "限流入口让位";

fn wait_width(ui: &Ui, row: &Value) -> f32 {
    if usage::counter(&row["retryAfterMs"]).is_none() {
        return 0.;
    }
    let wait = format!("上游建议等待 {}", elapsed(&row["retryAfterMs"]));
    ui.painter()
        .layout_no_wrap(wait, FontId::proportional(13.), palette(ui).muted)
        .size()
        .x
        + ui.spacing().item_spacing.x
}

fn logs(app: &mut Studio, ui: &mut Ui) {
    usage::check_owner(app);
    if app.log_snapshot.recovery.writing() {
        if let Some((data, progress)) = log_snapshot::recovery::waiting(app, ui) {
            let (_, rows) = app.proxy.matching_logs(&data);
            let page = rows.chunks(LOG_PAGE_SIZE).nth(app.proxy.view.page);
            let scope = if app.proxy.health_scope().is_some() {
                "健康筛选后"
            } else if app.proxy.scoped_logs() {
                "用量筛选后"
            } else if app.proxy.view.filter != 0 || !app.proxy.view.search.trim().is_empty() {
                "筛选后"
            } else {
                "未筛选"
            };
            log_snapshot::recovery::previous(
                ui,
                &progress,
                scope,
                rows.len(),
                page.unwrap_or_default(),
            );
        }
        return;
    }
    if app.busy(log_snapshot::CLEAR) {
        log_snapshot::status(app, ui);
        return;
    }
    if matches!(app.proxy.log_link, Some(LogLink::Expired { .. })) {
        quiet_group(ui, |ui| log_scope_bar(app, ui, None, &mut None));
        return;
    }
    log_snapshot::load(app);
    let data = app.data("logs");
    let items = arr(&data["items"]);
    app.proxy.log_sources.observe(&data);
    app.proxy
        .log_sources
        .set_health(app.proxy.health_scope().is_some());
    log_snapshot::recovery::show(app, ui, &data);
    let selection = quiet_group(ui, |ui| {
        ui.scope(|ui| {
            // 小窗同时有保存告警与分页或返回区时，只收紧行间距。用原始条数判断，避免键入时跳动。
            let tight = ui.ctx().content_rect().height() < 700.
                && (items.len() > LOG_PAGE_SIZE || app.proxy.log_link.is_some())
                && data["logWriteFailures"].as_u64().is_some_and(|n| n > 0);
            ui.spacing_mut().item_spacing.y = if tight { 3. } else { 6. };
            write_status(ui, &data, false);
            let (preview, clear) = log_tools(app, ui, !items.is_empty());
            let (total, rows) = ui
                .horizontal_wrapped(|ui| {
                    for (i, t) in [
                        "全部状态",
                        "完成",
                        "失败或断流",
                        "取消",
                        "命中缓存",
                        "文件",
                        "结果未知",
                    ]
                    .iter()
                    .enumerate()
                    {
                        if ui
                            .selectable_value(&mut app.proxy.view.filter, i, *t)
                            .changed()
                        {
                            app.proxy.view.reset_filter();
                        }
                    }
                    let (total, rows) = app.proxy.matching_logs(&data);
                    if !data.is_null() && rows.len() <= LOG_PAGE_SIZE {
                        right(ui, |ui| {
                            chip(ui, &format!("共 {} 条", rows.len()), palette(ui).muted);
                            if app.proxy.log_link.is_none() && items.len() != rows.len() {
                                hint(ui, &format!("最近 {} 条", items.len()));
                            }
                        });
                    }
                    (total, rows)
                })
                .inner;
            if clear {
                log_snapshot::confirm_clear(app, (!data.is_null()).then_some(rows.len()));
            }
            let anchor = if data.is_null() {
                None
            } else {
                app.proxy.view.align(&rows)
            };
            let mut pager = LogPages::new(&mut app.proxy.view.page, rows.len());
            if app.proxy.log_link.is_some()
                && log_scope_bar(
                    app,
                    ui,
                    (!data.is_null()).then_some((total, items.len())),
                    &mut pager,
                )
            {
                return None;
            }
            if let Some(pages) = pager {
                ui.horizontal(|ui| {
                    hint(ui, &pages.caption(app.proxy.view.page));
                    right(ui, |ui| pages.buttons(ui, &mut app.proxy.view.page));
                });
            }
            log_snapshot::status(app, ui);
            Some((preview, total, rows, anchor))
        })
        .inner
    });
    let Some((preview, total, rows, anchor)) = selection else {
        return;
    };
    if preview || app.proxy.report.is_some() {
        let filtered = app.proxy.scoped_logs()
            || app.proxy.view.filter != 0
            || !app.proxy.view.search.trim().is_empty();
        log_report::show(app, ui, items, &rows, filtered, preview);
    }
    if data.is_null() || (app.error("logs").is_some() && items.is_empty()) {
        return;
    }
    if rows.is_empty() {
        let health = app
            .proxy
            .log_link
            .as_ref()
            .is_some_and(|link| link.origin() == Origin::Health);
        if total == 0 {
            if app.proxy.scoped_logs() {
                empty(
                    ui,
                    "没有符合条件的请求",
                    if health {
                        "该来源在最近记录中已没有符合健康口径的请求。可返回通道监控，或查看全部日志。"
                    } else {
                        "当前用量范围没有模型请求。请返回用量调整条件，或查看全部日志。"
                    },
                );
            } else {
                empty(ui, "暂无请求日志", "仅显示经过本地代理并已记录的请求。");
            }
        } else {
            card(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    section(ui, "没有符合条件的请求");
                    right(ui, |ui| {
                        if button(ui, "重置日志筛选").clicked() {
                            app.proxy.reset_editor(&app.ctx);
                            app.proxy.view = LogView::default();
                            app.proxy.reveal_logs = true;
                            app.ctx.request_repaint();
                        }
                    });
                });
                let note = if health {
                    if app.proxy.view.filter == 5 {
                        "健康范围只包含已发出的模型请求，文件操作请在全部日志中查看。"
                    } else {
                        "重置搜索和状态，不改变健康范围。"
                    }
                } else if app.proxy.scoped_logs() {
                    if app.proxy.view.filter == 5 {
                        "用量范围只包含模型请求，文件操作请在全部日志中查看。"
                    } else {
                        "重置搜索和状态，不改变用量范围。"
                    }
                } else {
                    "请更改搜索词和状态，或重置日志筛选。"
                };
                hint(ui, note);
            });
        }
        return;
    }
    card(ui, |ui| {
        let page = rows
            .iter()
            .skip(app.proxy.view.page * LOG_PAGE_SIZE)
            .take(LOG_PAGE_SIZE);
        let mut count = 0;
        let mut max_wait: f32 = 0.;
        if page.len() > 1 {
            for row in page.clone() {
                if custom_limit_reason(row).is_some_and(|s| !s.trim().is_empty()) {
                    count += 1;
                    max_wait = max_wait.max(wait_width(ui, row));
                }
            }
        }
        for (index, row) in page.enumerate() {
            if index > 0 {
                ui.separator();
            }
            let position = app.proxy.view.page * LOG_PAGE_SIZE + index;
            let key = Id::new(row);
            let was_open = app
                .proxy
                .view
                .expanded
                .get(&key)
                .is_some_and(|&(pos, _)| pos == position);
            let mut open = was_open;
            let mut scope = egui::UiBuilder::new().id_salt((app.proxy.log_epoch, key, position));
            if count > 1 && max_wait > 0. && usage::counter(&row["statusCode"]) == Some(429) {
                scope = scope.ui_stack_info(
                    egui::UiStackInfo::default().with_tag_value(WAIT_COLUMN, max_wait),
                );
            }
            let item = ui.scope_builder(scope, |ui| {
                match log_item(ui, row, &app.proxy.log_sources, Some(&mut open)) {
                    Some(LogAction::Report) => log_report::single(app, row),
                    Some(LogAction::Feedback) => app.feedback_box.open("network"),
                    None => {}
                }
            });
            if anchor == Some(position) && !ui.clip_rect().intersects(item.response.rect) {
                ui.scroll_to_rect_animation(
                    item.response.rect,
                    Some(Align::Center),
                    egui::style::ScrollAnimation::none(),
                );
            }
            if open != was_open {
                if open {
                    let stable = !app.proxy.log_failed
                        && !s(row, "id").is_empty()
                        && !rows
                            .iter()
                            .any(|other| !std::ptr::eq(*other, *row) && *other == *row);
                    app.proxy.view.expanded.insert(key, (position, stable));
                } else {
                    app.proxy.view.expanded.remove(&key);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_save_only_syncs_managed_non_official_clients() {
        let on = json!({"takeover":{"codex":true}});
        let off = json!({"takeover":{"codex":false}});
        let selected = json!([{"appType":"codex","isCurrent":true}]);
        let view = json!({"liveCliStates":[{"appType":"codex","codexOfficial":false}]});
        let official = json!({"liveCliStates":[{"appType":"codex","codexOfficial":true}]});
        assert!(sync_speed(&on, &view, &selected));
        assert!(!sync_speed(&off, &view, &selected));
        assert!(!sync_speed(&on, &official, &selected));
        assert!(!sync_speed(&on, &Value::Null, &selected));
        assert!(!sync_speed(&on, &view, &json!([])));
    }
}
