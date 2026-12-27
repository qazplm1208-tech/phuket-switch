use super::*;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

const ROUTES: &str = "路由.列表";
const SAVE: &str = "路由.保存";
const POPULATE: &str = "路由.自动生成";
const SYNC: &str = "路由.同步目录";
const CLEAR: &str = "路由.移出目录";
const PROFILES: &str = "路由.缓存策略";
const CHECK: &str = "路由.能力检测";
const CONFIGURE: &str = "路由.保存缓存";
const CACHE_PATH: &str = "/api/proxy/native-cache";
const PER_PAGE: usize = 12;
const CLIENTS: [&str; 3] = ["claude", "codex", "deepseek-harness"];
const DSH: &str = "deepseek-harness";
const ANTHROPIC: &str = "anthropic-messages";
const RESPONSES: &str = "openai-responses";
const GEMINI: &str = "gemini-native";

#[derive(Default)]
pub(super) struct State {
    source: String,
    search: String,
    page: usize,
    editing: Option<Draft>,
    fill: Option<FillReview>,
    catalog: Option<CatalogSlot>,
    cache: CacheForm,
}

struct Draft {
    original: Option<Value>,
    client: String,
    source: String,
    provider: String,
    target: String,
    note: String,
    enabled: bool,
}
impl Draft {
    fn create(client: &str, providers: &[Value], models: &Catalog) -> Self {
        let client = if CLIENTS.contains(&client) {
            client
        } else {
            "claude"
        };
        let provider = providers
            .iter()
            .filter(|p| compatible(client, p))
            .min_by_key(|p| {
                (
                    models.names(s(p, "id")).is_empty(),
                    conversion(client, p) == "直通",
                    if client == DSH {
                        u8::from(p["isCurrent"] != true)
                    } else {
                        crate::api::route_preference(p)
                    },
                )
            })
            .map(|p| s(p, "id"))
            .unwrap_or("");
        let target = models.names(provider).first().cloned().unwrap_or_default();
        Self {
            original: None,
            client: client.to_owned(),
            source: String::new(),
            provider: provider.to_owned(),
            target,
            note: String::new(),
            enabled: true,
        }
    }
    fn edit(rule: &Value) -> Self {
        Self {
            original: Some(rule.clone()),
            client: s(rule, "sourceClient").to_owned(),
            source: s(rule, "sourceModel").to_owned(),
            provider: s(rule, "targetProviderId").to_owned(),
            target: s(rule, "targetModel").to_owned(),
            note: s(rule, "note").to_owned(),
            enabled: rule["enabled"] == true,
        }
    }
    fn source_model(&self) -> &str {
        if self.source.trim().is_empty() {
            self.target.trim()
        } else {
            self.source.trim()
        }
    }
    fn validate(&self, rules: &[Value], providers: &[Value]) -> Result<(), &'static str> {
        if self
            .original
            .as_ref()
            .is_some_and(|old| !rules.contains(old))
        {
            return Err("这条规则已更新或被删除。请取消编辑后重新选择。");
        }
        if !CLIENTS.contains(&self.client.as_str()) {
            return Err("请选择来源客户端。");
        }
        let Some(p) = providers
            .iter()
            .find(|p| p["id"] == self.provider && compatible(&self.client, p))
        else {
            return Err("请选择与客户端兼容的目标供应商。");
        };
        let target = self.target.trim();
        if target.is_empty() || target.chars().count() > 256 || target.chars().any(char::is_control)
        {
            return Err("请填写 1～256 个字符的目标模型名。");
        }
        if p["protocol"] == GEMINI && !slug(target) {
            return Err("Gemini 原生路由需要有效的目标模型标识。");
        }
        if self.source_model() != "*" && !slug(self.source_model()) {
            return Err("请求模型应以字母或数字开头，可含 . _ : / @ -，最长 256 个字符。");
        }
        if self.note.len() > 8192 {
            return Err("备注过长，请缩短到 8192 字节以内。");
        }
        Ok(())
    }
    fn duplicate(&self, rules: &[Value]) -> bool {
        self.enabled
            && rules.iter().any(|r| {
                r["sourceClient"] == self.client
                    && r["enabled"] == true
                    && r["sourceModel"] == self.source_model()
                    && self.original.as_ref() != Some(r)
            })
    }
    fn updated(&self, rules: &[Value]) -> Vec<Value> {
        let mut rule = json!({"enabled":self.enabled,"sourceClient":self.client,"sourceModel":self.source_model(),
            "targetProviderId":self.provider,"targetModel":self.target.trim()});
        if !self.note.trim().is_empty() {
            rule["note"] = json!(self.note.trim());
        }
        let mut next = rules.to_vec();
        if let Some(before) = &self.original {
            if let Some(index) = rules.iter().position(|v| v == before) {
                if let Some(id) = before.get("id") {
                    rule["id"] = id.clone();
                }
                next[index] = rule;
            }
        } else {
            next.push(rule);
        }
        next
    }
}

fn slug(name: &str) -> bool {
    name.len() <= 256
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@-".contains(&b))
}
fn compatible(client: &str, p: &Value) -> bool {
    matches!(s(p, "protocol"), RESPONSES | ANTHROPIC) || client == DSH && p["protocol"] == GEMINI
}
fn conversion(client: &str, p: &Value) -> &'static str {
    match (client, s(p, "protocol")) {
        ("claude", RESPONSES) => "Anthropic → Responses",
        ("codex", ANTHROPIC) => "Responses → Anthropic",
        (DSH, GEMINI) => "Gemini 原生",
        (DSH, RESPONSES) => "Responses",
        (DSH, ANTHROPIC) => "Messages",
        ("claude", ANTHROPIC) | ("codex", RESPONSES) => "直通",
        _ => "不可用",
    }
}
fn route_name(p: &Value) -> String {
    // 已存规则允许固定到非当前分组，避免让用户误以为会跟着供应商卡片切换。
    let name = s(p, "name");
    if p["isCurrent"] == true {
        name.to_owned()
    } else {
        format!("非当前 · {name}")
    }
}
fn provider_label(p: &Value) -> String {
    let brand = app_name(s(p, "appType"));
    let protocol = protocol_name(s(p, "protocol"));
    let current = if p["isCurrent"] == true {
        " · 当前"
    } else {
        ""
    };
    format!(
        "{} · {brand} · {protocol}{current}",
        short(s(p, "name"), 32)
    )
}
fn options<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<(String, String)> {
    names
        .into_iter()
        .map(|m| {
            (
                m.to_owned(),
                if m == "*" {
                    "*  其他模型兜底".to_owned()
                } else {
                    m.to_owned()
                },
            )
        })
        .collect()
}
fn model_names(p: &Value) -> impl Iterator<Item = &str> {
    std::iter::once(&p["model"])
        .chain(arr(&p["availableModels"]))
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
}
fn group_models(group: &Value) -> impl Iterator<Item = &str> {
    arr(&group["models"])
        .iter()
        .filter(|m| m["operating_access"]["allowed"] != false)
        .map(|m| m.as_str().unwrap_or_else(|| s(m, "name")).trim())
        .filter(|name| !name.is_empty())
}

#[derive(Default)]
struct Catalog {
    by_provider: HashMap<String, Vec<String>>,
    sources: Vec<(String, String)>,
}
impl Catalog {
    fn new(providers: &[Value], groups: &[Value], rules: &[Value]) -> Self {
        let mut map = HashMap::<String, Vec<String>>::new();
        let mut all = HashSet::new();
        let mut previous = HashMap::<&str, Vec<&str>>::new();
        for r in rules {
            previous
                .entry(s(r, "targetProviderId"))
                .or_default()
                .push(s(r, "targetModel"));
            all.insert(s(r, "sourceModel"));
        }
        for p in providers {
            let id = s(p, "id");
            let mut seen = HashSet::new();
            let models = map.entry(id.to_owned()).or_default();
            let group = groups
                .iter()
                .find(|g| g["id"].is_number() && g["id"] == p["phuketGroupId"]);
            for name in model_names(p)
                .chain(group.into_iter().flat_map(group_models))
                .chain(
                    p["claudeModelMap"]
                        .as_object()
                        .into_iter()
                        .flat_map(|o| o.values())
                        .filter_map(Value::as_str),
                )
                .chain(previous.get(id).into_iter().flatten().copied())
            {
                if !name.is_empty() && seen.insert(name) {
                    all.insert(name);
                    models.push(name.to_owned());
                }
            }
        }
        for group in groups.iter().filter(|g| g["protocol"].is_string()) {
            all.extend(group_models(group));
        }
        let mut names = all.into_iter().filter(|m| slug(m)).collect::<Vec<_>>();
        names.sort_by_cached_key(|name| {
            let (slug, date) = name
                .rsplit_once('-')
                .filter(|(_, d)| d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()))
                .unwrap_or((name, ""));
            let version = slug
                .split(|ch: char| !ch.is_ascii_digit())
                .filter_map(|v| v.parse::<u64>().ok())
                .collect::<Vec<_>>();
            let flavor = if slug.contains("-astra") {
                2
            } else if slug.contains("-terra") {
                1
            } else {
                0
            };
            (
                std::cmp::Reverse((version, flavor, date.to_owned())),
                name.to_ascii_lowercase(),
            )
        });
        let sources = options(std::iter::once("*").chain(names));
        Self {
            by_provider: map,
            sources,
        }
    }
    fn names(&self, provider: &str) -> &[String] {
        self.by_provider
            .get(provider)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

struct CatalogSlot {
    versions: [Option<std::sync::Weak<Value>>; 3],
    contents: Arc<Catalog>,
}
impl State {
    pub(super) fn close_review(&mut self) {
        self.fill = None;
    }
    // 下拉框只在供应商、分组或路由快照发生变化时重建；仅保存模型和显示名。
    fn catalog(
        &mut self,
        providers: &Arc<Value>,
        groups: &Arc<Value>,
        rules: &Arc<Value>,
    ) -> Arc<Catalog> {
        let sources = [providers, groups, rules];
        if let Some(slot) = &self.catalog
            && slot.versions.iter().zip(sources).all(|(old, current)| {
                old.as_ref().map_or_else(
                    || current.is_null(),
                    |ptr| ptr.as_ptr() == Arc::as_ptr(current),
                )
            })
        {
            return slot.contents.clone();
        }
        let contents = Arc::new(Catalog::new(
            arr(providers),
            arr(&groups["groups"]),
            arr(rules),
        ));
        self.catalog = Some(CatalogSlot {
            versions: sources.map(|v| (!v.is_null()).then(|| Arc::downgrade(v))),
            contents: contents.clone(),
        });
        contents
    }
}

fn rule_modal(
    app: &mut Studio,
    ui: &mut Ui,
    rules: &[Value],
    providers: &[Value],
    catalog: &Catalog,
    ready: bool,
) {
    let Some(mut draft) = app.routes.editing.take() else {
        return;
    };
    let mut keep = true;
    let pending = app.busy(SAVE);
    let creating = draft.original.is_none();
    let ctx = ui.ctx().clone();
    let modal = egui::Modal::new(Id::new("路由.编辑器")).show(&ctx, |ui| {
        let colors = palette(ui);
        ui.set_width((ctx.content_rect().width() - 84.).clamp(290., 510.));
        section(
            ui,
            if creating {
                "添加路由"
            } else {
                "编辑路由"
            },
        );
        ui.separator();
        ScrollArea::vertical()
            .id_salt("路由.表单")
            .max_height((ctx.content_rect().height() - 190.).max(230.))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.add_enabled_ui(!pending, |ui| {
                    ui.label("来源客户端");
                    let clients = CLIENTS.map(|id| (id.to_owned(), app_name(id).to_owned()));
                    if select(ui, "路由.来源", &mut draft.client, &clients, "选择客户端") {
                        let default = Draft::create(&draft.client, providers, catalog);
                        draft.provider = default.provider;
                        draft.target = default.target;
                    }
                    ui.label("目标供应商");
                    let targets = providers
                        .iter()
                        .filter(|p| compatible(&draft.client, p))
                        .map(|p| (s(p, "id").to_owned(), provider_label(p)))
                        .collect::<Vec<_>>();
                    if select(
                        ui,
                        "路由.供应商",
                        &mut draft.provider,
                        &targets,
                        "选择目标供应商",
                    ) {
                        draft.target = catalog
                            .names(&draft.provider)
                            .first()
                            .cloned()
                            .unwrap_or_default();
                    }
                    ui.label("目标模型");
                    let models = options(catalog.names(&draft.provider).iter().map(String::as_str));
                    select(
                        ui,
                        "路由.实际模型",
                        &mut draft.target,
                        &models,
                        "选择目标模型",
                    );
                    ui.label("请求模型");
                    let mut sources = vec![(String::new(), "与目标模型相同".to_owned())];
                    sources.extend(catalog.sources.iter().cloned());
                    select(
                        ui,
                        "路由.客户端模型",
                        &mut draft.source,
                        &sources,
                        "与目标模型相同",
                    );
                    if let Some(p) = providers.iter().find(|p| p["id"] == draft.provider) {
                        ui.horizontal_wrapped(|ui| {
                            chip(ui, conversion(&draft.client, p), colors.accent);
                            hint(
                                ui,
                                &format!(
                                    "{}  →  {}",
                                    short(draft.source_model(), 28),
                                    short(&draft.target, 28)
                                ),
                            );
                        });
                    }
                    egui::CollapsingHeader::new("手动填写模型名和备注")
                        .default_open(models.is_empty() || !draft.note.is_empty())
                        .show(ui, |ui| {
                            ui.label("目标模型");
                            input(ui, &mut draft.target, "填写实际模型名");
                            ui.label("请求模型");
                            input(ui, &mut draft.source, "留空时与目标模型相同，* 表示兜底");
                            input(ui, &mut draft.note, "备注（可选）");
                            toggle(ui, &mut draft.enabled, "启用此规则");
                        });
                    if button(ui, "补充分组模型列表")
                        .on_hover_text("读取分组目录，不发起推理。")
                        .clicked()
                    {
                        app.reload("groups", "/api/phuket/groups");
                    }
                    app.feedback(ui, "groups");
                    if draft.client == DSH {
                        hint(ui, "Gemini 原生请求只映射到 Gemini 原生供应商。");
                    }
                    if draft.duplicate(rules) {
                        ui.colored_label(
                            colors.warn,
                            "已有相同来源的有效规则，将优先匹配列表中靠前的一条。",
                        );
                    }
                });
                if let Err(reason) = draft.validate(rules, providers) {
                    ui.colored_label(colors.warn, reason);
                }
                app.feedback(ui, SAVE);
            });
        ui.separator();
        ui.horizontal(|ui| {
            right(ui, |ui| {
                ui.add_enabled_ui(ready && draft.validate(rules, providers).is_ok(), |ui| {
                    if primary(
                        ui,
                        if creating {
                            "添加路由"
                        } else {
                            "保存修改"
                        },
                    )
                    .clicked()
                    {
                        save_rules(app, draft.updated(rules));
                    }
                });
                ui.add_enabled_ui(!pending, |ui| {
                    if button(ui, "取消").clicked() {
                        keep = false;
                    }
                });
            })
        });
    });
    if keep && (pending || !modal.should_close()) {
        app.routes.editing = Some(draft);
    }
}

fn cell<R>(ui: &mut Ui, width: f32, draw: impl FnOnce(&mut Ui) -> R) -> R {
    ui.allocate_ui_with_layout(
        vec2(width, 32.),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(width);
            draw(ui)
        },
    )
    .inner
}
fn header_row(ui: &mut Ui, widths: &[f32], labels: &[&str]) {
    let colors = palette(ui);
    Frame::new()
        .fill(colors.faint)
        .corner_radius(5.)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                for (&width, &label) in widths.iter().zip(labels) {
                    cell(ui, width, |ui| {
                        ui.label(RichText::new(label).strong().size(13.).color(colors.muted));
                    });
                }
            });
        });
}

fn rule_actions(
    ui: &mut Ui,
    app: &mut Studio,
    rules: &[Value],
    index: usize,
    draft: &Draft,
    name: &str,
) {
    let rule = &rules[index];
    ui.spacing_mut().item_spacing.x = 6.;
    ui.spacing_mut().button_padding.x = 8.;
    if button(ui, "编辑")
        .on_hover_text(if draft.note.is_empty() {
            "编辑规则或添加备注"
        } else {
            &draft.note
        })
        .clicked()
    {
        app.routes.editing = Some(Draft::edit(rule));
    }
    if danger(ui, "删除").clicked() {
        let mut next = rules.to_vec();
        next.remove(index);
        app.confirm(
            "删除路由？",
            &format!(
                "{} → {name} · {}",
                s(rule, "sourceModel"),
                s(rule, "targetModel")
            ),
            SAVE,
            "PUT",
            "/api/routes",
            json!({"rules":next}),
            "路由已删除",
            &[ROUTES, "overview"],
        );
    }
}

fn store_rule(app: &mut Studio, rules: &[Value], providers: &[Value], draft: Draft) {
    if let Err(reason) = draft.validate(rules, providers) {
        app.warn(reason);
    } else {
        save_rules(app, draft.updated(rules));
    }
}

// 展不开可编辑表格时改用双行布局，始终保留来源、目标和编辑入口。
fn compact_route(
    ui: &mut Ui,
    app: &mut Studio,
    rules: &[Value],
    index: usize,
    providers: &[Value],
) {
    let rule = &rules[index];
    let mut draft = Draft::edit(rule);
    let provider = providers.iter().find(|p| p["id"] == draft.provider);
    let name = provider.map(|p| s(p, "name")).unwrap_or("供应商已删除");
    let p = palette(ui);
    let kind = provider
        .map(|v| conversion(&draft.client, v))
        .unwrap_or("不可用");
    let width = ui.available_width();
    let changed = ui
        .horizontal(|ui| {
            let changed = toggle(ui, &mut draft.enabled, "");
            ui.strong(app_name(&draft.client));
            if width >= 510. {
                chip(ui, kind, if provider.is_some() { p.muted } else { p.bad });
            }
            right(ui, |ui| {
                cell(ui, 108., |ui| {
                    rule_actions(ui, app, rules, index, &draft, name)
                })
            });
            changed
        })
        .inner;
    let target = provider.map(route_name).unwrap_or_else(|| name.to_owned());
    if width >= 520. {
        let w = (width - 52.) * 0.5;
        ui.horizontal(|ui| {
            ui.add_sized(
                [w, 23.],
                Label::new(RichText::new(draft.source_model()).monospace()).truncate(),
            )
            .on_hover_text(draft.source_model());
            ui.strong("→");
            let dest = format!("{} · {}", target, draft.target);
            ui.add_sized([w, 23.], Label::new(&dest).truncate())
                .on_hover_text(dest);
        });
    } else {
        ui.add(
            Label::new(format!(
                "{} → {} · {}",
                draft.source_model(),
                target,
                draft.target
            ))
            .wrap(),
        );
        hint(ui, kind);
    }
    if changed {
        store_rule(app, rules, providers, draft);
    }
}

fn inline_row(
    ui: &mut Ui,
    app: &mut Studio,
    rules: &[Value],
    index: usize,
    providers: &[Value],
    catalog: &Catalog,
    widths: &[f32; 8],
) {
    let rule = &rules[index];
    let mut draft = Draft::edit(rule);
    let p = providers.iter().find(|p| p["id"] == draft.provider);
    let name = p.map(|p| s(p, "name")).unwrap_or("供应商已删除");
    let colors = palette(ui);
    let mut changed = false;
    ui.horizontal(|ui| {
        cell(ui, widths[0], |ui| {
            changed |= toggle(ui, &mut draft.enabled, "");
        });
        cell(ui, widths[1], |ui| {
            let clients = CLIENTS
                .into_iter()
                .filter(|client| p.is_none_or(|p| compatible(client, p)))
                .map(|id| (id.to_owned(), app_name(id).to_owned()))
                .collect::<Vec<_>>();
            changed |= select(ui, "来源客户端", &mut draft.client, &clients, "选择来源");
        });
        cell(ui, widths[2], |ui| {
            changed |= select(
                ui,
                "请求模型",
                &mut draft.source,
                &catalog.sources,
                "选择模型",
            );
        });
        cell(ui, widths[3], |ui| {
            hint(ui, "→");
        });
        cell(ui, widths[4], |ui| {
            let targets = providers
                .iter()
                .filter(|p| compatible(&draft.client, p) && !catalog.names(s(p, "id")).is_empty())
                .map(|p| (s(p, "id").to_owned(), route_name(p)))
                .collect::<Vec<_>>();
            if select(
                ui,
                "目标供应商",
                &mut draft.provider,
                &targets,
                "选择供应商",
            ) {
                let models = catalog.names(&draft.provider);
                if !models.contains(&draft.target) {
                    draft.target = models.first().cloned().unwrap_or_default();
                }
                changed = true;
            }
        });
        cell(ui, widths[5], |ui| {
            let names = options(catalog.names(&draft.provider).iter().map(String::as_str));
            changed |= select(ui, "目标模型", &mut draft.target, &names, "选择模型");
        });
        cell(ui, widths[6], |ui| {
            let text = p.map(|p| conversion(&draft.client, p)).unwrap_or("不可用");
            chip(
                ui,
                text,
                if p.is_some() {
                    colors.accent
                } else {
                    colors.bad
                },
            );
        });
        cell(ui, widths[7], |ui| {
            rule_actions(ui, app, rules, index, &draft, name)
        });
    });
    if changed {
        store_rule(app, rules, providers, draft);
    }
}

fn save_rules(app: &mut Studio, next: Vec<Value>) {
    app.action(
        SAVE,
        "PUT",
        "/api/routes",
        json!({"rules":next}),
        "路由已保存",
        &[ROUTES, "overview"],
    );
}
fn selected_client(state: &State) -> &str {
    if CLIENTS.contains(&state.source.as_str()) {
        &state.source
    } else {
        "all"
    }
}
fn match_text(rule: &Value, p: Option<&Value>, query: &str) -> bool {
    query.is_empty()
        || [
            s(rule, "sourceModel"),
            s(rule, "targetModel"),
            s(rule, "note"),
            p.map(|p| s(p, "name")).unwrap_or_default(),
        ]
        .iter()
        .any(|name| name.to_lowercase().contains(query))
}
fn page_bar(ui: &mut Ui, page: &mut usize, total: usize) {
    let pages = total.div_ceil(PER_PAGE).max(1);
    *page = (*page).min(pages - 1);
    if pages <= 1 {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(*page > 0, |ui| {
            if button(ui, "上一页").clicked() {
                *page = page.saturating_sub(1);
            }
        });
        hint(
            ui,
            &format!("第 {} / {pages} 页 · 共 {total} 条", *page + 1),
        );
        ui.add_enabled_ui(*page + 1 < pages, |ui| {
            if button(ui, "下一页").clicked() {
                *page += 1;
            }
        });
    });
}

struct FillReview {
    plan: crate::api::FillPlan,
    choices: Vec<String>,
    conflicts: Vec<usize>,
    providers: Arc<Value>,
    sync: bool,
    page: usize,
}

impl FillReview {
    fn new(providers: Arc<Value>, rules: &[Value], sync: bool) -> crate::Result<Self> {
        let rows = arr(&providers);
        let plan = crate::api::fill_plan(rows, rules, "all")?;
        let choices = plan
            .items
            .iter()
            .map(|row| s(&rows[row.targets[0]], "id").to_owned())
            .collect();
        let conflicts = plan
            .items
            .iter()
            .enumerate()
            .filter(|(_, r)| r.targets.len() > 1)
            .map(|(i, _)| i)
            .collect();
        Ok(Self {
            plan,
            providers,
            choices,
            conflicts,
            sync,
            page: 0,
        })
    }
    fn apply(&self, app: &mut Studio) {
        let params = json!({"sourceClient":"all","syncCodexCatalog":self.sync,"version":self.plan.version,"choices":self.choices});
        app.action(
            POPULATE,
            "POST",
            "/api/desktop/routes/apply",
            params,
            "",
            &[ROUTES, "overview", extensions::BACKUPS],
        );
    }
    fn provider_names(rows: &[Value], targets: &[usize]) -> Vec<(String, String)> {
        let mut options = targets
            .iter()
            .map(|&i| {
                let row = &rows[i];
                let group = row["phuketGroupId"]
                    .as_u64()
                    .map(|n| format!("分组 #{n}"))
                    .unwrap_or_else(|| {
                        let key = s(row, "id");
                        format!("线路 {}", key.chars().take(6).collect::<String>())
                    });
                let label = format!(
                    "{} · {} · 优先级 {}",
                    provider_label(row),
                    group,
                    row["priority"].as_i64().unwrap_or(100)
                );
                (s(row, "id").to_owned(), label)
            })
            .collect::<Vec<_>>();
        options.push((String::new(), "跳过此模型".to_owned()));
        options
    }
    fn modal(&mut self, app: &mut Studio, ui: &mut Ui, ready: bool) -> bool {
        let ctx = ui.ctx().clone();
        let mut close = false;
        let rows = arr(&self.providers);
        let mut submit = false;
        let modal=egui::Modal::new(Id::new("路由.填充前确认")).show(&ctx,|ui|{
            ui.set_width((ctx.content_rect().width()-74.).clamp(270.,612.));
            section(ui,"确认同名模型的目标线路");
            hint(ui,&format!("{} 个同名模型可改选或跳过。优先选对应客户端当前线路，其次是其他当前线路，再按优先级和创建顺序。",self.conflicts.len()));
            ui.separator();
            ScrollArea::vertical().id_salt(("填充候选",self.page))
                .max_height((ctx.content_rect().height()-283.).max(88.)).min_scrolled_height(60.)
                .auto_shrink([false,true]).show(ui,|ui|{
                let start=self.page*PER_PAGE;
                for &i in self.conflicts.iter().skip(start).take(PER_PAGE){
                    let rule=&self.plan.items[i];
                    ui.push_id(i,|ui|{
                        ui.horizontal_wrapped(|ui|{
                            chip(ui,app_name(rule.client),palette(ui).muted);
                            ui.strong(&rule.model);
                            hint(ui,&format!("{} 条候选",rule.targets.len()));
                        });
                        let options=Self::provider_names(rows,&rule.targets);
                        let w=ui.available_width().max(80.);
                        select_width(ui,"选择线路",&mut self.choices[i],&options,"跳过此模型",w);
                        let source=&rows[rule.targets[0]];
                        let why=match crate::api::route_preference(source) {
                            0=>"目标客户端的当前线路",
                            1=>"兼容客户端的当前线路",
                            _=>"按优先级和创建顺序",
                        };
                        hint(ui,&format!("推荐：{}（{}）",short(s(source,"name"),30),why));
                        ui.separator();
                    });
                }
            });
            page_bar(ui,&mut self.page,self.conflicts.len());
            let total = self.choices.iter().filter(|s| !s.is_empty()).count();
            hint(ui,&format!("共新增 {total} 条路由{}。已保存或已停用的规则不变。",if self.sync{"，并同步 Codex 目录"}else{""}));
            ui.horizontal_wrapped(|ui|{
                if button(ui,"取消").clicked(){close=true;}
                if ui.add_enabled_ui(ready && total>0,|ui|primary(ui,"确认填充")).inner.clicked(){
                    submit=true;
                    close=true;
                }
            });
        });
        if submit {
            self.apply(app);
        }
        close || modal.should_close()
    }
}

fn route_results(app: &mut Studio) {
    if let Some(Ok(_)) = app.take_result(SAVE)
        && let Some(draft) = app.routes.editing.take()
    {
        app.routes.source = draft.client;
        app.routes.search.clear();
        app.routes.page = 0;
    }
    if let Some(result) = app.take_result(POPULATE) {
        match result {
            Ok(v) => {
                app.routes.source = "all".to_owned();
                app.routes.page = 0;
                app.routes.search.clear();
                app.notice(format!("新增 {} 条路由", display(&v["addedCount"])));
            }
            Err(_) => {
                app.invalidate(ROUTES);
                app.invalidate("providers");
                app.invalidate("status");
            }
        }
    }
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    route_results(app);
    app.load(ROUTES, "/api/routes");
    app.load("providers", "/api/providers");
    app.load("status", "/api/proxy/status");
    let rules_data = app.data(ROUTES);
    let providers_data = app.data("providers");
    let groups = app.data("groups");
    let status = app.data("status");
    let rules = arr(&rules_data);
    let providers = arr(&providers_data);
    let colors = palette(ui);
    let busy = [SAVE, POPULATE, SYNC, CLEAR, ROUTES, "providers"]
        .iter()
        .any(|key| app.busy(key));
    let ready = !busy
        && rules_data.is_array()
        && providers_data.is_array()
        && app.error(ROUTES).is_none()
        && app.error("providers").is_none();
    let takeover = status["takeover"]["codex"] == true;
    let current = providers
        .iter()
        .any(|p| p["appType"] == "codex" && p["isCurrent"] == true);
    let has_codex = current || rules.iter().any(|r| r["sourceClient"] == "codex");
    let mut add = false;
    if app.routes.source.is_empty() {
        app.routes.source = "all".into();
    }
    card(ui, |ui| {
        ui.horizontal(|ui| {
            section(ui, "跨协议模型路由");
            right(ui, |ui| {
                if status["running"] == true {
                    chip(
                        ui,
                        &format!("代理运行中 :{}", display(&status["settings"]["port"])),
                        colors.good,
                    );
                } else {
                    ui.add_enabled_ui(status.is_object() && !app.busy("切换代理"), |ui| {
                        if button(ui, "一键启动代理").clicked() {
                            app.toggle_proxy();
                        }
                    });
                }
            });
        });
        hint(
            ui,
            "同名模型优先填入目标客户端的当前线路。已有规则绑定具体供应商，切换线路不会改写。",
        );
        ui.add_space(6.);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            for client in ["all", "claude", "codex", DSH] {
                let title = if client == "all" {
                    "全部"
                } else {
                    app_name(client)
                };
                if ui
                    .selectable_label(app.routes.source == client, title)
                    .clicked()
                {
                    app.routes.source = client.to_owned();
                    app.routes.page = 0;
                }
            }
            // 换行布局中的 available_width 是整行宽度，不是筛选标签右侧还剩的宽度。
            if ui.available_size_before_wrap().x < 280. {
                ui.end_row();
            }
            let width = (ui.available_size_before_wrap().x - 104.).clamp(95., 250.);
            if ui
                .add(
                    TextEdit::singleline(&mut app.routes.search)
                        .hint_text("搜索模型、供应商或备注")
                        .margin(Margin::symmetric(9, 6))
                        .desired_width(width),
                )
                .changed()
            {
                app.routes.page = 0;
            }
            ui.add_enabled_ui(!busy, |ui| {
                if button(ui, "刷新").clicked() {
                    app.reload(ROUTES, "/api/routes");
                    app.reload("providers", "/api/providers");
                    app.reload("status", "/api/proxy/status");
                }
            });
        });
        ui.horizontal_wrapped(|ui|{
            ui.add_enabled_ui(ready&&!providers.is_empty()&&status.is_object(),|ui|{
                if primary(ui,"一键填充全部跨协议路由")
                    .on_hover_text("自动补齐 Claude 和 Codex 路由，保留已有规则（包括已停用项）。DeepSeek Harness 支持手动添加 Gemini 原生路由。").clicked(){
                    match FillReview::new(providers_data.clone(),rules,takeover) {
                        Err(e)=>app.warn(e.message),
                        Ok(view) if !view.conflicts.is_empty()=>app.routes.fill=Some(view),
                        Ok(view) if takeover=>{
                            app.confirm("填充路由并同步 Codex 目录","补齐 Claude 和 Codex 的跨协议映射，并同步已接管的 Codex 模型目录。保留已有规则。",
                                POPULATE,"POST","/api/desktop/routes/apply",json!({"sourceClient":"all","syncCodexCatalog":true,"version":view.plan.version,"choices":view.choices}),"",&[ROUTES,"overview",extensions::BACKUPS]);
                        }
                        Ok(view)=>view.apply(app)
                    }
                }
            });
            ui.add_enabled_ui(ready&&!providers.is_empty(),|ui|{add=button(ui,"添加路由").clicked();});
            if has_codex{
                ui.add_enabled_ui(ready&&takeover&&current,|ui|{
                    let sync=button(ui,"同步到 Codex 目录").on_disabled_hover_text(if current{
                        "需先在「代理与接管」开启 Codex 本地代理接管，才能将跨协议模型同步到 Codex 目录"
                    }else{"请先启用 Codex 供应商"});
                    if sync.clicked(){
                        app.confirm("同步到 Codex 目录","只同步已启用的 Codex 请求模型，通配规则不会写入目录。",SYNC,
                            "POST","/api/routes/sync-codex-catalog",json!({}),"Codex 目录已同步",&["overview"]);
                    }
                });
            }
            if takeover{
                ui.add_enabled_ui(ready,|ui|{
                    if button(ui,"移除 Codex 跨协议模型").on_hover_text("保留路由规则和速度选项").clicked(){
                        app.confirm("移除 Codex 跨协议模型","只从 Codex 目录移除跨协议模型，保留路由规则和速度选项。",
                            CLEAR,"POST","/api/routes/clear-codex-catalog",json!({}),"已从 Codex 目录移除跨协议模型",&["overview"]);
                    }
                });
            }
        });
        for key in [
            ROUTES,
            "providers",
            "status",
            "切换代理",
            SAVE,
            POPULATE,
            SYNC,
            CLEAR,
        ] {
            app.feedback(ui, key);
        }
    });
    if !rules_data.is_array() || !providers_data.is_array() {
        if app.error(ROUTES).is_some() || app.error("providers").is_some() {
            empty(ui, "无法读取模型映射", "请检查上方错误，点击刷新重试。");
        }
        return;
    }
    let catalog = app.routes.catalog(&providers_data, &groups, &rules_data);
    if add {
        app.routes.editing = Some(Draft::create(
            selected_client(&app.routes),
            providers,
            &catalog,
        ));
    }
    let source = selected_client(&app.routes).to_owned();
    let query = app.routes.search.trim().to_lowercase();
    let by_id = providers
        .iter()
        .map(|p| (s(p, "id"), p))
        .collect::<HashMap<_, _>>();
    let filtered = rules
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            ((source == "all" || r["sourceClient"] == source)
                && match_text(r, by_id.get(s(r, "targetProviderId")).copied(), &query))
            .then_some(i)
        })
        .collect::<Vec<_>>();
    if filtered.is_empty() {
        if providers.is_empty() {
            empty(
                ui,
                "暂无模型路由",
                "先添加可用的目标供应商，然后配置模型映射。",
            );
            if button(ui, "前往供应商").clicked() {
                app.goto(Page::Providers);
            }
        } else if rules.is_empty() && source == "all" && query.is_empty() {
            empty(
                ui,
                "暂无模型路由",
                "可手动添加，或自动填充 Claude 与 Codex 的跨协议模型。",
            );
        } else {
            empty(ui, "没有匹配的路由", "切换来源客户端或清除搜索条件后再试。");
        }
    } else {
        card(ui, |ui| {
            let min = [42., 132., 144., 18., 148., 148., 177., 112.];
            let gap = 8.;
            let extra = ((ui.available_width() - min.iter().sum::<f32>() - 7. * gap) / 3.).max(0.);
            let mut widths = min;
            for n in [2, 4, 5] {
                widths[n] += extra;
            }
            let total = widths.iter().sum::<f32>() + 7. * gap;
            let pages = filtered.len().div_ceil(PER_PAGE);
            app.routes.page = app.routes.page.min(pages.saturating_sub(1));
            if total > ui.available_width() + 0.5 {
                ui.spacing_mut().item_spacing.y = 5.;
                for (n, &index) in filtered
                    .iter()
                    .skip(app.routes.page * PER_PAGE)
                    .take(PER_PAGE)
                    .enumerate()
                {
                    if n > 0 {
                        ui.separator();
                    }
                    ui.push_id(("路由", s(&rules[index], "id"), index), |ui| {
                        ui.add_enabled_ui(ready && !app.busy(SAVE), |ui| {
                            compact_route(ui, app, rules, index, providers)
                        });
                    });
                }
            } else {
                ScrollArea::horizontal()
                    .id_salt("路由.规则表")
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_min_width(total);
                        ui.spacing_mut().item_spacing.x = gap;
                        header_row(
                            ui,
                            &widths,
                            &[
                                "启用",
                                "来源客户端",
                                "请求模型",
                                "",
                                "目标供应商",
                                "目标模型",
                                "协议",
                                "操作",
                            ],
                        );
                        for &index in filtered
                            .iter()
                            .skip(app.routes.page * PER_PAGE)
                            .take(PER_PAGE)
                        {
                            ui.separator();
                            ui.push_id(("路由", s(&rules[index], "id"), index), |ui| {
                                ui.add_enabled_ui(ready && !app.busy(SAVE), |ui| {
                                    inline_row(ui, app, rules, index, providers, &catalog, &widths);
                                });
                            });
                        }
                    });
            }
            page_bar(ui, &mut app.routes.page, filtered.len());
        });
    }
    if let Some(mut review) = app.routes.fill.take() {
        if !review.modal(app, ui, ready) {
            app.routes.fill = Some(review);
        }
    } else {
        rule_modal(app, ui, rules, providers, &catalog, ready);
    }
}

#[derive(Default, Copy, Clone, PartialEq)]
struct Flags {
    diagnostics: bool,
    breakpoints: bool,
    session_key: bool,
}
impl Flags {
    fn from_profile(profile: &Value, provider: &Value) -> Self {
        let proven_only = is_phuket(provider);
        Self {
            diagnostics: profile["diagnostics"].as_bool().unwrap_or(!proven_only),
            breakpoints: profile["breakpoints"].as_bool().unwrap_or(!proven_only),
            session_key: profile["sessionKey"] != false,
        }
    }
    fn payload(self, provider: &str, model: &str) -> Value {
        json!({"providerId":provider,"model":model,"diagnostics":self.diagnostics,"breakpoints":self.breakpoints,"sessionKey":self.session_key})
    }
}
#[derive(Default)]
struct CacheForm {
    provider: String,
    model: String,
    editing: Option<Flags>,
}
impl CacheForm {
    fn select(&mut self, candidates: &[(&Value, Vec<String>)]) {
        if !candidates.iter().any(|(p, _)| p["id"] == self.provider) {
            self.provider = candidates
                .iter()
                .find(|(p, _)| p["isCurrent"] == true && p["appType"] == "codex")
                .or_else(|| candidates.first())
                .map(|(p, _)| s(p, "id"))
                .unwrap_or("")
                .to_owned();
            self.model.clear();
            self.editing = None;
        }
        if let Some((_, models)) = candidates.iter().find(|(p, _)| p["id"] == self.provider)
            && !models.contains(&self.model)
        {
            self.model = models.first().cloned().unwrap_or_default();
            self.editing = None;
        }
    }
}
fn is_phuket(p: &Value) -> bool {
    url::Url::parse(s(p, "baseUrl"))
        .is_ok_and(|u| matches!(u.host_str(), Some("ai.pukitcore.com" | "ai.phuketcore.com")))
}
fn cache_models(p: &Value) -> Vec<String> {
    static NATIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^gpt-(?:5\.(?:[6-9]|[0-9]{2,})|[6-9](?:\.[0-9]+)?|[0-9]{2,}(?:\.[0-9]+)?)(?:[-_]|$)").unwrap()
    });
    static ULTRA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)ultra[-_\s]?fast").unwrap());
    if p["protocol"] != RESPONSES
        || matches!(p["phuketGroupId"].as_i64(), Some(153 | 154))
        || ULTRA.is_match(s(p, "phuketGroupName"))
        || ULTRA.is_match(s(p, "name"))
    {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    model_names(p)
        .filter(|m| {
            slug(m)
                && NATIVE.is_match(m)
                && !m.to_ascii_lowercase().ends_with("--fast")
                && !m.to_ascii_lowercase().ends_with("--ultrafast")
                && seen.insert(*m)
        })
        .map(str::to_owned)
        .collect()
}
fn session_supported(p: &Value, model: &str) -> bool {
    static ONLY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[\s_-])only[-_\s]?astra(?:$|[\s_-])|仅\s*astra").unwrap()
    });
    static ASTRA: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(?:^|[-_/:])astra(?:[-_]|$)").unwrap());
    is_phuket(p)
        && ASTRA.is_match(model)
        && (p["phuketGroupId"] == 155
            || ONLY.is_match(s(p, "name"))
            || ONLY.is_match(s(p, "phuketGroupName")))
}
fn item_title(name: &str) -> &'static str {
    match name {
        "sessionKey" => "自动会话键",
        "diagnostics" => "跨轮对照",
        "breakpoints" => "显式断点",
        _ => "缓存扩展",
    }
}
fn problem_text(problem: &str) -> &'static str {
    match problem {
        "timeout" => "请求超时",
        "network" => "连接失败",
        "http" => "上游未接受请求",
        "no_id" => "基线缺少响应编号",
        "rejected" => "缓存参数被拒绝",
        "incomplete" => "未收到完整结果",
        _ => "检测未完成",
    }
}
fn diagnostic_text(row: &Value) -> &'static str {
    match s(&row["diagnostic"], "type") {
        "cache_hit" => "对照成功，未发现失配",
        "cache_miss" => match s(&row["diagnostic"], "reason") {
            "model_changed" => "处理模型变化",
            "prompt_cache_key_changed" => "缓存键变化",
            "service_tier_changed" => "处理档位变化",
            "tools_changed" => "工具定义或顺序变化",
            "text_format_changed" => "输出格式变化",
            "reasoning_effort_changed" => "推理强度变化",
            "verbosity_changed" => "输出详略变化",
            "context_compacted" => "上下文已压缩",
            "input_changed" => "输入前缀变化",
            _ => "对照成功，发现失配",
        },
        "comparison_response_not_found" => "上游未找到对照记录",
        "unavailable" => "上游无法给出结论",
        _ => "未返回对照信息",
    }
}
fn can_mark(row: &Value) -> bool {
    let written = row["written"].as_u64().unwrap_or_default();
    let boundary = written.saturating_add(row["cached"].as_u64().unwrap_or_default());
    row["status"] == 200
        && row["problem"].is_null()
        && written > 0
        && boundary >= 1024
        && row["input"]
            .as_u64()
            .is_some_and(|input| boundary <= input.saturating_sub(64))
}
fn sample_row(ui: &mut Ui, name: &str, label: &str, sample: &Value) {
    let colors = palette(ui);
    let problem = s(sample, "problem");
    let status = sample["status"].as_u64().unwrap_or_default();
    let actual = status == 200 && problem.is_empty();
    let (summary, color) = if !sample.is_object() {
        ("未执行", colors.muted)
    } else if !actual {
        (problem_text(problem), colors.warn)
    } else if name == "comparison" {
        let valid = matches!(s(&sample["diagnostic"], "type"), "cache_hit" | "cache_miss");
        (
            diagnostic_text(sample),
            if valid { colors.good } else { colors.warn },
        )
    } else if name == "marker" {
        if can_mark(sample) {
            ("已确认按断点写入", colors.good)
        } else {
            ("未确认断点生效", colors.warn)
        }
    } else {
        ("已收到完整回复", colors.good)
    };
    ui.horizontal(|ui| {
        cell(ui, 116., |ui| {
            ui.strong(label);
        });
        cell(ui, 60., |ui| {
            ui.label(if status == 0 {
                "—".to_owned()
            } else {
                status.to_string()
            });
        });
        for name in ["input", "cached", "written", "output", "tier"] {
            let width = if name == "tier" { 88. } else { 78. };
            cell(ui, width, |ui| {
                ui.label(if actual {
                    display(&sample[name])
                } else {
                    "—".to_owned()
                });
            });
        }
        cell(ui, 190., |ui| {
            chip(ui, summary, color);
        });
    });
    if actual && name == "comparison" {
        let diag = &sample["diagnostic"];
        if diag["missedTokens"].is_number() || diag["reusableTokens"].is_number() {
            hint(
                ui,
                &format!(
                    "未命中 {} 词元 · 对照可复用 {} 词元",
                    display(&diag["missedTokens"]),
                    display(&diag["reusableTokens"])
                ),
            );
        }
    }
}
fn profile_summary(ui: &mut Ui, profile: &Value) {
    ui.horizontal_wrapped(|ui| {
        section(ui, "缓存能力检测");
        if profile["checkedAt"].is_string() {
            hint(
                ui,
                &format!("最近检测：{}", time_label(s(profile, "checkedAt"))),
            );
        }
    });
    if !profile["checkedAt"].is_string() {
        hint(
            ui,
            "尚未手动检测。可直接保存设置，正常推理不会自动发起检测。",
        );
        return;
    }
    ScrollArea::horizontal()
        .id_salt("路由.缓存结果表")
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.set_min_width(822.);
            ui.spacing_mut().item_spacing.x = 8.;
            header_row(
                ui,
                &[116., 60., 78., 78., 78., 78., 88., 190.],
                &[
                    "检测项",
                    "HTTP",
                    "输入",
                    "缓存读取",
                    "缓存写入",
                    "输出",
                    "实际档位",
                    "结果",
                ],
            );
            for (name, title) in [
                ("baseline", "基线请求"),
                ("comparison", "相同前缀对照"),
                ("marker", "独立断点样本"),
            ] {
                ui.separator();
                sample_row(ui, name, title, &profile[name]);
            }
        });
    ui.add_space(4.);
    hint(
        ui,
        "数值单位为词元，— 表示上游未报告。缓存读取量不能单独证明支持对照、断点或账单折扣。",
    );
}
fn cache_results(app: &mut Studio) {
    for key in [CONFIGURE, CHECK] {
        if let Some(Ok(profile)) = app.take_result(key) {
            app.routes.cache.editing = None;
            if key == CHECK {
                if profile["baseline"]["problem"].is_string() {
                    app.warn(format!(
                        "基线请求失败：{}。",
                        problem_text(s(&profile["baseline"], "problem"))
                    ));
                } else {
                    app.notice("检测完成，结果已按供应商和模型保存。");
                }
            }
        }
    }
}

pub(super) fn cache(app: &mut Studio, ui: &mut Ui) {
    cache_results(app);
    app.load("providers", "/api/providers");
    app.load(PROFILES, CACHE_PATH);
    let providers = app.data("providers");
    let profiles = app.data(PROFILES);
    let busy = [CHECK, CONFIGURE, PROFILES, "providers"]
        .iter()
        .any(|key| app.busy(key));
    let ready = !busy
        && profiles.is_array()
        && providers.is_array()
        && app.error(PROFILES).is_none()
        && app.error("providers").is_none();
    let colors = palette(ui);
    let choices = arr(&providers)
        .iter()
        .filter_map(|p| {
            let names = cache_models(p);
            (!names.is_empty()).then_some((p, names))
        })
        .collect::<Vec<_>>();
    if providers.is_array() {
        app.routes.cache.select(&choices);
    }
    let mut refresh = false;
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(ui, "原生提示词缓存");
            chip(ui, "OpenAI Responses", colors.accent);
            ui.add_enabled_ui(!busy, |ui| {
                refresh = button(ui, "刷新").clicked();
            });
        });
        hint(
            ui,
            "每个供应商与模型单独设置。更换密钥、地址或分组后，旧检测结果不再生效。",
        );
        for key in ["providers", PROFILES, CONFIGURE, CHECK] {
            app.feedback(ui, key);
        }
        if app.busy(CHECK) {
            hint(
                ui,
                "正使用独立样本检测，不会读取对话内容。每个样本最多等待 60 秒。",
            );
        }
        if !choices.is_empty() {
            let form = &mut app.routes.cache;
            let options_provider = choices
                .iter()
                .map(|(p, _)| (s(p, "id").to_owned(), provider_label(p)))
                .collect::<Vec<_>>();
            ui.add_enabled_ui(!busy && form.editing.is_none(), |ui| {
                ui.columns(2, |cols| {
                    cols[0].label("供应商");
                    if select(
                        &mut cols[0],
                        "缓存供应商",
                        &mut form.provider,
                        &options_provider,
                        "选择供应商",
                    ) {
                        form.model.clear();
                        form.select(&choices);
                    }
                    let names = choices
                        .iter()
                        .find(|(p, _)| p["id"] == form.provider)
                        .map(|(_, names)| names.as_slice())
                        .unwrap_or_default();
                    let options_model = options(names.iter().map(String::as_str));
                    cols[1].label("模型");
                    select(
                        &mut cols[1],
                        "缓存模型",
                        &mut form.model,
                        &options_model,
                        "选择模型",
                    );
                });
            });
        }
    });
    if refresh {
        app.reload("providers", "/api/providers");
        app.reload(PROFILES, CACHE_PATH);
        return;
    }
    if !providers.is_array() || !profiles.is_array() {
        if app.error(PROFILES).is_some() || app.error("providers").is_some() {
            empty(ui, "无法读取缓存设置", "修复上方错误后点击刷新。");
        }
        return;
    }
    let provider_id = app.routes.cache.provider.clone();
    let model = app.routes.cache.model.clone();
    let Some((provider, _)) = choices.iter().find(|(p, _)| p["id"] == provider_id) else {
        empty(
            ui,
            "没有可配置的模型",
            "请选择已声明 GPT-5.6 或更新模型的普通 Responses 供应商。UltraFast 与本地速度后缀不参与。",
        );
        if button(ui, "前往供应商").clicked() {
            app.goto(Page::Providers);
        }
        return;
    };
    let profile = arr(&profiles)
        .iter()
        .find(|v| v["providerId"] == provider_id && v["model"] == model)
        .unwrap_or(&Value::Null);
    let current = Flags::from_profile(profile, provider);
    let form = &mut app.routes.cache;
    let mut flags = form.editing.unwrap_or(current);
    let automatic = session_supported(provider, &model);
    let mut save = false;
    let mut detect = false;
    let paused = arr(&profile["paused"]);
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(ui, "缓存设置");
            if !paused.is_empty() {
                chip(ui, "部分选项已暂停", colors.warn);
            } else if !profile.is_object() {
                chip(ui, "默认策略", colors.muted);
            }
        });
        if is_phuket(provider) {
            hint(
                ui,
                "PhuketAI 默认仅在检测确认后附加对照参数和断点。手动保存可直接指定是否启用。",
            );
        }
        for option in paused.iter().filter_map(Value::as_str) {
            let until = profile["resumeAt"][option]
                .as_i64()
                .and_then(chrono::DateTime::<chrono::Utc>::from_timestamp_millis)
                .map(|t| {
                    t.with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M")
                        .to_string()
                });
            let suffix = until
                .map(|t| format!("，将在 {t} 后随下一次请求恢复"))
                .unwrap_or_default();
            ui.colored_label(
                colors.warn,
                format!("上游拒绝了「{}」{suffix}。", item_title(option)),
            );
        }
        ui.add_enabled_ui(ready, |ui| {
            toggle(ui, &mut flags.diagnostics, "跨轮对照");
            hint(ui, "在可靠会话中，用上一次成功的响应编号查询缓存匹配情况。");
            toggle(ui, &mut flags.breakpoints, "显式断点");
            hint(
                ui,
                "为多轮稳定不变的长文本前缀添加断点，保留调用方自带的断点和有效期。",
            );
            ui.add_enabled_ui(automatic, |ui| {
                toggle(ui, &mut flags.session_key, "自动补齐会话键");
            });
            hint(
                ui,
                if automatic {
                    "仅补齐缺少的键，不替换客户端已有的缓存键。"
                } else {
                    "仅适用于 PhuketAI 的 Only Astra 分组和 Astra 模型。"
                },
            );
        });
        form.editing = (flags != current).then_some(flags);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(ready, |ui| {
                save = primary(ui, "保存设置").clicked();
                ui.add_enabled_ui(form.editing.is_none(), |ui| {
                    detect = button(ui, "检测缓存能力").clicked();
                });
            });
            if form.editing.is_some() && button(ui, "撤销修改").clicked() {
                form.editing = None;
            }
        });
        if form.editing.is_some() {
            hint(ui, "请先保存或撤销修改，再切换供应商、模型或执行检测。");
        } else {
            hint(
                ui,
                "保存设置不发起推理。能力检测最多发送三次合成请求，可能计费。",
            );
        }
    });
    if save {
        app.action(
            CONFIGURE,
            "PUT",
            CACHE_PATH,
            flags.payload(&provider_id, &model),
            "缓存设置已保存",
            &[PROFILES],
        );
    }
    if detect {
        app.confirm("确认检测缓存能力",
            &format!("将通过「{}」向 {model} 发送最多三次合成推理请求，可能产生费用。检测与现有对话隔离，不重试、不转备用分组。结果会更新这条线路的缓存能力记录。",s(provider,"name")),
            CHECK,"POST","/api/proxy/native-cache/check",json!({"providerId":provider_id,"model":model}),"",&[PROFILES]);
    }
    card(ui, |ui| profile_summary(ui, profile));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn route_editor_and_automatic_targeting_choose_the_same_current_provider() {
        let providers = vec![
            json!({"id":"old","appType":"codex","protocol":RESPONSES,"model":"gpt-same"}),
            json!({"id":"virtual","appType":"gpt-native","protocol":RESPONSES,"model":"gpt-same","isCurrent":true}),
            json!({"id":"selected","appType":"codex","protocol":RESPONSES,"model":"gpt-same","isCurrent":true}),
            json!({"id":"other","appType":"deepseek-harness","protocol":ANTHROPIC,"model":"claude-same","isCurrent":true}),
            json!({"id":"chosen","appType":"claude","protocol":ANTHROPIC,"model":"claude-same","isCurrent":true}),
        ];
        let models = Catalog::new(&providers, &[], &[]);
        assert_eq!(
            Draft::create("claude", &providers, &models).provider,
            "selected"
        );
        assert_eq!(
            Draft::create("codex", &providers, &models).provider,
            "chosen"
        );
        assert_eq!(
            Draft::create("claude", &providers[..2], &models).provider,
            "virtual"
        );
        assert_eq!(
            Draft::create("claude", &providers[..1], &models).provider,
            "old"
        );
    }

    #[test]
    fn preserves_rule_identity_and_checks_compatibility() {
        let providers = vec![
            json!({"id":"a","protocol":RESPONSES,"model":"gpt-6.3-astra","phuketGroupId":155}),
            json!({"id":"b","protocol":GEMINI,"model":"gemini-3"}),
        ];
        let groups = vec![
            json!({"id":155,"protocol":RESPONSES,"models":[{"name":"gpt-6.2-astra"},{"name":"forbidden","operating_access":{"allowed":false}}]}),
        ];
        let models = Catalog::new(&providers, &groups, &[]);
        assert_eq!(models.names("a"), ["gpt-6.3-astra", "gpt-6.2-astra"]);
        let mut draft = Draft::create("claude", &providers, &models);
        assert_eq!(draft.provider, "a");
        assert_eq!(draft.source_model(), "gpt-6.3-astra");
        assert!(draft.validate(&[], &providers).is_ok());
        draft.provider = "b".into();
        assert!(draft.validate(&[], &providers).is_err());
        draft.client = DSH.into();
        draft.target = "gemini-3".into();
        draft.source = "*".into();
        let mut rules = draft.updated(&[]);
        rules[0]["id"] = json!("test-id");
        let mut edit = Draft::edit(&rules[0]);
        edit.enabled = false;
        edit.note = "保留说明".into();
        assert!(edit.validate(&rules, &providers).is_ok());
        let updated = edit.updated(&rules);
        assert_eq!(updated[0]["id"], "test-id");
        assert_eq!(updated[0]["enabled"], false);
        assert!(edit.validate(&updated, &providers).is_err());
    }
    #[test]
    fn cache_targets_default_and_evidence() {
        let p = json!({"protocol":RESPONSES,"phuketGroupId":155,"model":"gpt-6.3-astra","baseUrl":"https://ai.pukitcore.com/v1",
            "availableModels":["gpt-6.3-astra","gpt-5.5","gpt-5.6","gpt-6--fast","gpt-6--ultrafast"]});
        assert_eq!(cache_models(&p), ["gpt-6.3-astra", "gpt-5.6"]);
        let flags = Flags::from_profile(&Value::Null, &p);
        assert!(!flags.diagnostics && !flags.breakpoints && flags.session_key);
        assert!(session_supported(&p, "gpt-6.3-astra"));
        assert!(!can_mark(
            &json!({"status":200,"input":2048,"written":2048})
        ));
        assert!(can_mark(&json!({"status":200,"input":2048,"written":1536})));
        assert!(
            cache_models(&json!({"protocol":RESPONSES,"name":"UltraFast","model":"gpt-6.3-astra"}))
                .is_empty()
        );
    }
}
