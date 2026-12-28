//! 连接模式只消费桌面内核的快照。编辑器的勾选、预览和已生效模式彼此分离。
use super::*;

mod panel;
mod source;
mod strip;
pub(super) use source::Source;
pub(super) use strip::{header, proxy_control};

pub(super) const PATH: &str = "/api/desktop/connection-mode";
const PREFIX: &str = "连接模式.";
const PREVIEW: &str = "预览聚合目录";
const SAVE: &str = "应用连接模式";
const CODEX_RELOAD: &str = "若 /model 未更新，请完全退出并重新打开 Codex，再选择模型。";
const CODEX_PICK: &str = "应用后在 Codex 的 /model 按来源选模型。";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Direct,
    Route,
    Aggregate,
}
impl Mode {
    fn parse(data: &Value) -> Option<Self> {
        match s(data, "mode") {
            "direct" => Some(Self::Direct),
            "route" => Some(Self::Route),
            "aggregate" => Some(Self::Aggregate),
            _ => None,
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Route => "route",
            Self::Aggregate => "aggregate",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Direct => "直连",
            Self::Route => "路由",
            Self::Aggregate => "聚合",
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    draft: Option<Draft>,
    pub(super) reveal: bool,
    open_codex: bool,
}
impl State {
    pub(super) fn open(&self) -> bool {
        self.draft.is_some()
    }
}

pub(super) fn invalidate(app: &mut Studio) {
    app.cache.retain(|key, _| !key.starts_with(PREFIX));
}

fn key(client: &str) -> String {
    format!("{PREFIX}{client}")
}

// 演示用现有示例供应商跑同一个筛选器。不查本地账号、不请求上游，也不模拟已启动的代理。
fn demo(app: &Studio, client: &str, ids: Option<&[String]>) -> crate::Result<Value> {
    // 演示卡片没有凭据，给内存副本加上不可用的占位值，供内核判断是否已配置。
    let mut all = arr(&app.data("providers")).to_vec();
    for row in &mut all {
        row["apiKey"] = json!("demo-local-placeholder");
    }
    let current = all
        .iter()
        .find(|r| r["appType"] == client && r["isCurrent"] == true)
        .unwrap_or(&Value::Null);
    let official = arr(&app.data("overview")["liveCliStates"])
        .iter()
        .any(|r| r["appType"] == client && r["codexOfficial"] == true);
    let catalog = crate::aggregation::catalog(client, &all, current, ids)?;
    Ok(json!({
        "appType":client, "currentProviderId":current["id"], "official":official,
        "running":false, "mode":"direct", "version":"demo",
        "providers":catalog.providers, "providerIds":catalog.provider_ids, "models":catalog.models,
    }))
}

fn read(app: &mut Studio, client: &str, ids: Option<&[String]>) -> Arc<Value> {
    let cache_key = if ids.is_some() {
        PREVIEW.into()
    } else {
        key(client)
    };
    if !app.cache.contains_key(&cache_key) {
        if app.launch.demo {
            match demo(app, client, ids) {
                Ok(result) => app.put(&cache_key, result),
                Err(e) => app.cache.entry(cache_key.clone()).or_default().failure = Some(e),
            }
        } else {
            let mut body = json!({"appType":client});
            if let Some(ids) = ids {
                body["providerIds"] = json!(ids);
            }
            app.request(&cache_key, "GET", PATH, body);
        }
    }
    app.data(&cache_key)
}

fn valid(data: &Value, client: &str) -> bool {
    data["appType"] == client
        && Mode::parse(data).is_some()
        && !s(data, "version").is_empty()
        && data["official"].is_boolean()
        && data["running"].is_boolean()
}

pub(super) fn aggregate(app: &Studio, client: &str) -> Option<Arc<Value>> {
    let data = app.data(&key(client));
    (valid(&data, client) && data["official"] == false && data["mode"] == "aggregate")
        .then_some(data)
}

struct Draft {
    base: Arc<Value>,
    target: Mode,
    rows: usize,
    ids: Vec<String>,
    removed: usize,
    provider_filter: String,
    model_filter: String,
    review: bool,
    approved: bool,
    reloading: bool,
    refreshed: Option<String>,
}

fn ids_of(data: &Value) -> impl Iterator<Item = &str> {
    arr(&data["providerIds"]).iter().filter_map(Value::as_str)
}

impl Draft {
    fn new(base: Arc<Value>, target: Mode) -> Self {
        // 以打开时所有可用模型为准，不跟随勾选和异步预览伸缩。
        let rows = arr(&base["providers"])
            .iter()
            .map(|r| r["modelCount"].as_u64().unwrap_or_default().clamp(1, 7) as usize)
            .sum::<usize>()
            .clamp(1, 7);
        // 上次保存的成员可能已失效。只送可选 ID 预览，确认前明确显示移除数量。
        let available: HashSet<_> = arr(&base["providers"]).iter().map(|r| s(r, "id")).collect();
        let mut ids: Vec<_> = ids_of(&base)
            .filter(|id| available.contains(id))
            .map(str::to_owned)
            .collect();
        let removed = arr(&base["providerIds"]).len() - ids.len();
        let main = s(&base, "currentProviderId");
        if base["mode"] == "aggregate"
            && available.contains(main)
            && !ids.iter().any(|id| id == main)
        {
            ids.insert(0, main.to_owned());
        }
        Self {
            base,
            target,
            rows,
            ids,
            removed,
            provider_filter: String::new(),
            model_filter: String::new(),
            review: target != Mode::Aggregate,
            approved: false,
            reloading: false,
            refreshed: None,
        }
    }

    fn refresh(&mut self, latest: Arc<Value>) {
        let mut next = Self::new(latest, self.target);
        next.rows = self.rows;
        if self.target == Mode::Aggregate {
            let available: HashSet<_> = arr(&next.base["providers"])
                .iter()
                .map(|row| s(row, "id"))
                .collect();
            let main = s(&next.base, "currentProviderId");
            let primary_changed = self.base["currentProviderId"] != next.base["currentProviderId"];
            let mut keep = Vec::new();
            if available.contains(main) {
                keep.push(main.to_owned());
            }
            let mut lost = 0;
            for id in &self.ids {
                if id == main {
                    continue;
                }
                if available.contains(id.as_str()) {
                    keep.push(id.clone());
                } else {
                    lost += 1;
                }
            }
            next.ids = keep;
            next.refreshed = Some(if primary_changed {
                "主线路已变化。已保留可用成员，请重新核对。".to_owned()
            } else if lost > 0 {
                format!("有 {lost} 家已选供应商不再可用，其余勾选已保留。")
            } else {
                "目录已刷新，已保留你的勾选。".to_owned()
            });
            next.provider_filter = std::mem::take(&mut self.provider_filter);
            next.model_filter = std::mem::take(&mut self.model_filter);
        }
        // 任何刷新都要求重新核对；官方订阅切换确认不能跨版本沿用。
        *self = next;
    }

    fn client(&self) -> &str {
        s(&self.base, "appType")
    }

    fn allowed(&self) -> bool {
        !s(&self.base, "currentProviderId").is_empty()
            || self.target == Mode::Direct
                && self.base["official"] == false
                && self.base["mode"] != "direct"
    }

    // 预览只接受原版本且成员集合完全吻合的目录。客户端提交时只传供应商 ID，不采纳任何手填模型。
    fn matches(&self, data: &Value) -> bool {
        if !valid(data, self.client())
            || data["version"] != self.base["version"]
            || data["currentProviderId"] != self.base["currentProviderId"]
            || data["official"] != self.base["official"]
        {
            return false;
        }
        if self.target != Mode::Aggregate {
            return true;
        }
        let ids: HashSet<_> = self.ids.iter().map(String::as_str).collect();
        !ids.is_empty()
            && ids.contains(s(&self.base, "currentProviderId"))
            && ids.len() == self.ids.len()
            && ids_of(data).collect::<HashSet<_>>() == ids
            && !arr(&data["models"]).is_empty()
            && arr(&data["models"])
                .iter()
                .all(|r| ids.contains(s(r, "providerId")))
    }

    fn body(&self) -> Value {
        let mut params = json!({"appType":self.client(),"mode":self.target.key(),"version":self.base["version"]});
        if self.target == Mode::Aggregate {
            params["providerIds"] = json!(self.ids);
        }
        params
    }
}

fn open(app: &mut Studio, data: Arc<Value>, target: Mode) {
    if !app.busy(SAVE) && !app.connection.open() {
        // 旧提示不能盖住下一次操作。错误由弹窗承接，不在这里清除。
        if matches!(app.message, Some((_, false, _))) {
            app.message = None;
        }
        app.invalidate(PREVIEW);
        app.invalidate(SAVE);
        app.connection.draft = Some(Draft::new(data, target));
    }
}

pub(super) fn dialog(app: &mut Studio, ctx: &egui::Context) {
    if app.page != Page::Providers || app.client != "codex" {
        app.connection.open_codex = false;
    }
    let Some(mut draft) = app.connection.draft.take() else {
        return;
    };
    if let Some(Ok(result)) = app.take_result(SAVE) {
        let client = app_name(draft.client());
        if draft.target != Mode::Direct && result["proxy"]["running"] == false {
            app.warn(format!("{client} 已更新。请先启动本地代理，再重载客户端。"));
        } else if draft.client() == "codex" && draft.target == Mode::Aggregate {
            app.notice(format!(
                "已更新聚合目录，请在 Codex 的 /model 按来源选模型。{CODEX_RELOAD}"
            ));
        } else {
            app.notice(format!(
                "{client} 已应用{}模式。请重载客户端，必要时新开会话。",
                draft.target.label()
            ));
        }
        app.invalidate(PREVIEW);
        app.invalidate(SAVE);
        return;
    }
    let client = draft.client().to_owned();
    let latest = read(app, &client, None);
    if draft.reloading && valid(&latest, &client) {
        draft.refresh(latest.clone());
    }
    let loading = app.busy(&key(&client));
    let stale =
        !loading && (!valid(&latest, &client) || latest["version"] != draft.base["version"]);
    let custom = draft.target == Mode::Aggregate
        && !draft.ids.is_empty()
        && (arr(&draft.base["models"]).is_empty()
            || !ids_of(&draft.base).eq(draft.ids.iter().map(String::as_str)));
    let catalog = if custom && !stale && !draft.reloading {
        read(app, &client, Some(&draft.ids))
    } else {
        draft.base.clone()
    };
    let saving = app.busy(SAVE);
    let failed = app.error(SAVE);
    let waiting = loading || custom && app.busy(PREVIEW);
    let issue = if let Some(error) = failed {
        Some(format!("未能应用：{error}"))
    } else if let Some(error) = app.error(&key(&client)) {
        Some(format!("无法读取连接状态：{error}"))
    } else if custom && let Some(error) = app.error(PREVIEW) {
        Some(format!("无法预览：{error}"))
    } else if stale || (!waiting && catalog["version"] != draft.base["version"]) {
        Some("供应商或连接状态已变化，请刷新后重新确认。".to_owned())
    } else {
        None
    };
    let mut done = false;
    let notice = app
        .message
        .as_ref()
        .filter(|(_, failed, _)| *failed)
        .map(|(text, _, _)| text.clone());
    let warning = issue.as_deref().or(notice.as_deref());
    let modal = panel::window(ctx).show(ctx, |ui| {
        let editing = !draft.review;
        ui.set_width(
            (ctx.content_rect().width() - 68.).clamp(270., if editing { 714. } else { 460. }),
        );
        ui.spacing_mut().item_spacing.y = 9.;
        let mut changed = false;
        let mut refresh = false;
        ui.add_enabled_ui(!saving, |ui| {
            refresh = panel::title(ui, &draft);
            if editing {
                changed = panel::editor(ui, &mut draft, &catalog, waiting, warning);
            } else {
                panel::review(ui, &mut draft, &catalog, &app.data("providers"));
                if let Some(error) = warning {
                    let response =
                        ui.add(Label::new(RichText::new(error).color(palette(ui).warn)).truncate());
                    panel::detail(ui, &response, || error.to_owned());
                }
            }
        });
        if changed {
            draft.refreshed = None;
            app.invalidate(PREVIEW);
        }
        if refresh {
            app.invalidate(&key(&client));
            app.invalidate(SAVE);
            app.invalidate(PREVIEW);
            draft.reloading = true;
            draft.approved = false;
        }
        ui.separator();
        let ready = !changed
            && !waiting
            && !saving
            && !draft.reloading
            && issue.is_none()
            && draft.allowed()
            && draft.matches(&catalog)
            && (editing || draft.base["official"] != true || draft.approved);
        ui.horizontal(|ui| {
            if saving {
                ui.spinner();
                hint(ui, "正在保存…");
                return;
            }
            if app.launch.demo {
                hint(ui, "演示 · 不写入配置");
            } else if waiting {
                ui.spinner();
            }
            right(ui, |ui| {
                let label = if editing {
                    "下一步"
                } else if app.launch.demo {
                    "完成演示"
                } else {
                    "确认应用"
                };
                if ui
                    .add_enabled_ui(ready, |ui| primary(ui, label))
                    .inner
                    .clicked()
                {
                    if editing {
                        draft.review = true;
                    } else if app.launch.demo {
                        app.notice("演示结束，未修改客户端或代理。");
                        done = true;
                    } else {
                        app.action(
                            SAVE,
                            "POST",
                            PATH,
                            draft.body(),
                            "",
                            &[
                                "providers",
                                "overview",
                                "status",
                                "accounts",
                                "settings",
                                "fast",
                                "路由.列表",
                            ],
                        );
                    }
                }
                if !editing && draft.target == Mode::Aggregate && button(ui, "返回编辑").clicked()
                {
                    draft.review = false;
                    draft.approved = false;
                }
                if button(ui, "取消").clicked() {
                    done = true;
                }
            });
        });
    });
    if app.busy(SAVE) || (!done && !modal.should_close()) {
        app.connection.draft = Some(draft);
    } else {
        app.invalidate(PREVIEW);
        app.invalidate(SAVE);
    }
}
