use super::*;
use crate::cloud;
use std::collections::HashMap;

pub(in crate::ui) mod find;

const CATEGORIES: [(&str, &str); 8] = [
    ("all", "全部可用"),
    ("claude", "Claude"),
    ("gpt", "GPT"),
    ("gemini", "Gemini"),
    ("antigravity", "反重力 CLI"),
    ("domestic", "国产模型"),
    ("grok", "Grok"),
    ("image_prompt", "生图适配"),
];

struct ListOrigin {
    category: String,
    query: String,
    page: usize,
}

#[derive(Default)]
pub(super) struct Catalog {
    category: String,
    query: String,
    page: usize,
    model_pages: HashMap<i64, usize>,
    pub(super) cached_only: bool,
    pinned: Option<find::Hit>,
    origin: Option<ListOrigin>,
    reveal: bool,
}

impl Catalog {
    fn reset_filter(&mut self) {
        self.origin = None;
        self.pinned = None;
        self.category = "all".into();
        self.query.clear();
        self.page = 1;
    }

    fn restore_list(&mut self) {
        if let Some(origin) = self.origin.take() {
            self.query = origin.query;
            self.category = origin.category;
            self.page = origin.page;
        }
        self.pinned = None;
        self.reveal = false;
    }

    pub(super) fn leave_lookup(&mut self) {
        self.restore_list();
        self.cached_only = false;
    }
}

pub(in crate::ui) fn locating(app: &Studio) -> bool {
    app.groups.catalog.pinned.is_some()
}

// 快捷入口只定位已读取的内容。刷新和普通方式进入广场仍沿用原始加载流程。
pub(in crate::ui) fn open_cached(app: &mut Studio, hit: Option<&find::Hit>) {
    app.go_tab(Page::Groups, 0);
    let catalog = &mut app.groups.catalog;
    if let Some(hit) = hit {
        if catalog.origin.is_none() {
            catalog.origin = Some(ListOrigin {
                category: std::mem::take(&mut catalog.category),
                query: std::mem::take(&mut catalog.query),
                page: catalog.page,
            });
        }
        catalog.category = "all".into();
        catalog.page = 1;
        catalog.query = format!("#{}", hit.id);
        catalog.pinned = Some(hit.clone());
    } else {
        catalog.reset_filter();
    }
    catalog.cached_only = true;
    catalog.reveal = true;
}

pub(super) struct Binding {
    group_id: i64,
    key_id: Option<i64>,
    name: String,
    client: String,
    model: String,
    source: String,
    manual: String,
    limits: Option<Vec<String>>,
    matched_source: String,
}

pub(in crate::ui) fn key_limits(item: &Value) -> Option<Vec<String>> {
    let list = item["allowed_models"].as_array()?;
    Some(
        list.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

pub(in crate::ui) fn scoped_models(group: &Value, limits: Option<&[String]>) -> Vec<String> {
    let mut models = cloud::allowed_models(group);
    if let Some(allowed) = limits {
        models.retain(|m| allowed.contains(m));
    }
    models
}

pub(in crate::ui) fn endpoint(group: &Value, protocol: &str) -> String {
    let suffix = if protocol == "openai-responses" {
        "/v1"
    } else if s(group, "adapterCategory") == "antigravity" {
        "/antigravity"
    } else {
        ""
    };
    format!("{}{suffix}", crate::BASE_URL)
}

pub(in crate::ui) fn protocol<'a>(group: &'a Value, client: &str) -> &'a str {
    if client == "deepseek-harness" {
        s(group, "protocol")
    } else {
        protocol_for(client)
    }
}

fn allowed(group: &Value) -> bool {
    group["protocol"].is_string() && !arr(&group["supportedAppTypes"]).is_empty()
}

pub(super) fn bind(app: &mut Studio, group: &Value, key: Option<&Value>) {
    if app.busy(PROVIDER) {
        app.warn("正在保存供应商，请等待本次操作完成。");
        return;
    }
    let Some(id) = group["id"].as_i64().filter(|n| *n > 0) else {
        return;
    };
    let key_id = key.and_then(|k| k["id"].as_i64()).filter(|n| *n > 0);
    if !allowed(group) || (key.is_some() && key_id.is_none()) {
        return;
    }
    let preferred = if app.tab == 0 && app.groups.catalog.category == "antigravity" {
        "antigravity"
    } else {
        &app.client
    };
    let client = if group_supports(group, preferred) {
        preferred
    } else {
        group["supportedAppTypes"][0].as_str().unwrap_or("codex")
    };
    let limits = key.and_then(key_limits);
    let model = cloud::recommended(
        &scoped_models(group, limits.as_deref()),
        protocol(group, client),
    )
    .unwrap_or_default();
    let name = key
        .map(|k| s(k, "name"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| s(group, "name"));
    app.groups.binding = Some(Binding {
        group_id: id,
        key_id,
        name: name.to_owned(),
        client: client.to_owned(),
        model,
        source: String::new(),
        manual: String::new(),
        limits,
        matched_source: String::new(),
    });
    app.invalidate(PROVIDER);
}

pub(super) fn binding(app: &mut Studio, ui: &mut Ui, auth: &Value) {
    let Some(mut draft) = app.groups.binding.take() else {
        return;
    };
    let data = app.data("groups");
    let group = arr(&data["groups"])
        .iter()
        .find(|g| g["id"] == draft.group_id);
    let Some(group) = group else {
        feedback(app, ui, "groups");
        if data.is_null() {
            app.groups.binding = Some(draft);
        } else {
            app.warn("分组目录已变更，请重新选择。");
        }
        return;
    };
    if group_blocked(group, auth) || !allowed(group) || !group_supports(group, &draft.client) {
        app.warn("该分组已不可用，请重新选择。");
        return;
    }
    let logged = auth["authenticated"] == true;
    let importing = draft.key_id.is_some();
    if logged && !importing {
        app.load_with("keys", KEYS, json!({"page":1,"pageSize":50}));
    }
    let keys = app.data("keys");
    let busy = app.busy(PROVIDER);
    let mut submit = false;
    let mut cancel = false;
    let sources: Vec<_> = arr(&keys["items"])
        .iter()
        .filter(|item| {
            logged
                && item["group_id"] == draft.group_id
                && item["status"] == "active"
                && item["id"].as_i64().is_some_and(|n| n > 0)
        })
        .map(|item| {
            (
                item["id"].to_string(),
                format!(
                    "{}  ·  {}",
                    short(s(item, "name"), 26),
                    s(item, "key_display")
                ),
            )
        })
        .collect();
    let mut options = sources;
    options.push(("manual".to_owned(), "手动填写密钥".to_owned()));
    if logged && group["status"] == "active" {
        options.push(("new".to_owned(), "新建并绑定分组密钥".to_owned()));
    }
    if draft.source.is_empty() && (!logged || !keys.is_null() || app.error("keys").is_some()) {
        draft.source = options[0].0.clone();
    }
    if !draft.source.is_empty() && !options.iter().any(|(id, _)| id == &draft.source) {
        draft.source = "manual".to_owned();
    }
    let panel = cloud::newapi::catalog::is_group_id(draft.group_id);
    let mut models = scoped_models(group, draft.limits.as_deref());
    let clients = arr(&group["supportedAppTypes"])
        .iter()
        .filter_map(Value::as_str)
        .map(|c| (c.to_owned(), app_name(c).to_owned()))
        .collect::<Vec<_>>();
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(
                ui,
                if importing {
                    "导入到供应商"
                } else {
                    "添加为供应商"
                },
            );
            chip(ui, s(group, "name"), palette(ui).accent);
        });
        ui.add_enabled_ui(!busy, |ui| {
            ui.set_max_width(ui.available_width().min(620.0));
            ui.label("客户端");
            if select(
                ui,
                "分组绑定客户端",
                &mut draft.client,
                &clients,
                "选择客户端",
            ) {
                draft.model =
                    cloud::recommended(&models, protocol(group, &draft.client)).unwrap_or_default();
            }
            let wire = protocol(group, &draft.client);
            hint(
                ui,
                &format!("{}  ·  {}", protocol_name(wire), endpoint(group, wire)),
            );
            ui.label("供应商名称");
            input(ui, &mut draft.name, "输入名称");
            if let Some(id) = draft.key_id {
                let id = cloud::newapi::keys::token_id(id).unwrap_or(id);
                hint(
                    ui,
                    &format!("使用已选的分组密钥 #{id}。无需复制或填写密钥原文。"),
                );
            } else {
                ui.label("密钥来源");
                if select(
                    ui,
                    "分组绑定来源",
                    &mut draft.source,
                    &options,
                    "请选择密钥来源",
                ) {
                    draft.manual = String::new();
                }
                if draft.source == "manual" {
                    private_input(ui, &mut draft.manual, "填写该分组的 API 密钥");
                } else if draft.source == "new" {
                    hint(
                        ui,
                        "确认时会在当前分组新建一把同名密钥，并保存在本地供应商中。",
                    );
                } else if logged {
                    hint(
                        ui,
                        "这里列出最近 50 把中的同组可用密钥。较早的密钥可在「我的密钥」分页导入。",
                    );
                }
            }
            if panel && !importing {
                let id = draft.source.parse::<i64>().ok();
                let limits = arr(&keys["items"])
                    .iter()
                    .find(|k| id.is_some_and(|i| k["id"] == i) && k["group_id"] == draft.group_id)
                    .and_then(key_limits);
                if draft.limits != limits || draft.matched_source != draft.source {
                    draft.limits = limits;
                    draft.matched_source.clone_from(&draft.source);
                    models = scoped_models(group, draft.limits.as_deref());
                    if !models.contains(&draft.model) {
                        draft.model = cloud::recommended(&models, wire).unwrap_or_default();
                    }
                }
            }
            let choices = models
                .iter()
                .map(|s| (s.clone(), s.clone()))
                .collect::<Vec<_>>();
            ui.label("默认模型");
            if !choices.is_empty() {
                select(ui, "分组绑定模型", &mut draft.model, &choices, "选择模型");
            }
            input(ui, &mut draft.model, "可手动输入模型名称，也可留空");
            hint(
                ui,
                &format!(
                    "同时导入 {} 个分组可用模型。保存后不会切换当前供应商。",
                    models.len()
                ),
            );
            let incompatible = panel && draft.limits.is_some() && models.is_empty();
            if incompatible {
                ui.colored_label(
                    palette(ui).warn,
                    "此密钥没有该分组可用的模型，请换一把密钥。",
                );
            }
            let ready = !incompatible
                && !draft.name.trim().is_empty()
                && (importing
                    || (!draft.source.is_empty()
                        && (draft.source != "manual" || !draft.manual.trim().is_empty())));
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(ready, |ui| {
                    submit = primary(
                        ui,
                        if importing {
                            "确认导入"
                        } else if draft.source == "new" {
                            "新建密钥并添加"
                        } else {
                            "保存供应商"
                        },
                    )
                    .clicked();
                });
                cancel = button(ui, "返回").clicked();
            });
        });
    });
    if logged && !importing {
        feedback(app, ui, "keys");
    }
    app.feedback(ui, PROVIDER);
    if cancel {
        app.invalidate(PROVIDER);
        return;
    }
    if submit && !busy {
        let mut body = json!({"appType":draft.client,"name":draft.name.trim()});
        if !draft.model.trim().is_empty() {
            body["model"] = json!(draft.model.trim());
        }
        if let Some(id) = draft.key_id {
            app.request(
                PROVIDER,
                "POST",
                &format!("/api/phuket/keys/{id}/import-provider"),
                body,
            );
        } else {
            let wire = protocol(group, &draft.client);
            body["protocol"] = json!(wire);
            body["baseUrl"] = json!(endpoint(group, wire));
            body["phuketGroupId"] = json!(draft.group_id);
            body["phuketGroupName"] = group["name"].clone();
            if !s(group, "platform").is_empty() {
                body["phuketPlatform"] = group["platform"].clone();
            }
            if let Some(rate) = number(&group["rate_multiplier"]) {
                body["rateMultiplier"] = json!(rate);
            }
            body["availableModels"] = json!(models);
            if wire == "anthropic-messages" {
                body["claudeModelMap"] = cloud::claude_map(&models);
            }
            if draft.source == "new" {
                body["autoCreatePhuketKey"] = json!(true);
                app.confirm(
                    "新建分组密钥并绑定？",
                    &format!(
                        "在「{}」新建密钥并保存为本地供应商「{}」。",
                        s(group, "name"),
                        draft.name.trim()
                    ),
                    PROVIDER,
                    "POST",
                    "/api/providers",
                    body,
                    "",
                    &[],
                );
            } else if draft.source == "manual" {
                body["apiKey"] = json!(std::mem::take(&mut draft.manual).trim());
                app.request(PROVIDER, "POST", "/api/providers", body);
            } else if let Ok(key) = draft.source.parse::<i64>() {
                body["phuketKeyId"] = json!(key);
                app.request(PROVIDER, "POST", "/api/providers", body);
            }
        }
    }
    app.groups.binding = Some(draft);
}

pub(in crate::ui) fn sale_rate(group: &Value) -> Option<f64> {
    let offer = &group["pricing_offer"];
    if offer["enabled"] != true {
        return None;
    }
    let date = |key| {
        chrono::DateTime::parse_from_rfc3339(s(offer, key))
            .ok()
            .map(|d| d.timestamp())
    };
    let at = date("server_time").unwrap_or_else(|| chrono::Utc::now().timestamp());
    if (!offer["starts_at"].is_null() && date("starts_at").is_none_or(|v| at < v))
        || (!offer["ends_at"].is_null() && date("ends_at").is_none_or(|v| at >= v))
    {
        return None;
    }
    number(&offer["sale_rate"])
}

fn price(pricing: &Value, tier: &Value, field: &str) -> String {
    let million = |n: f64| format!("¥{}", decimal(n * 1_000_000., 6));
    let per = number(&tier["per_request_price"]).or_else(|| number(&pricing["per_request_price"]));
    let image = pricing["billing_mode"] == "image"
        || !pricing["image_output_price"].is_null()
        || per.is_some();
    if image {
        if field != "cache_read_price"
            && let Some(n) = number(&pricing[format!("image_{field}")])
        {
            return format!("{}（图）", million(n));
        }
        return per
            .map(|n| format!("¥{}/次", decimal(n, 6)))
            .unwrap_or_else(|| "按图计费".to_owned());
    }
    number(&tier[field])
        .or_else(|| number(&pricing[field]))
        .map(million)
        .unwrap_or_else(|| "—".to_owned())
}

fn prices(ui: &mut Ui, group: &Value, page: &mut usize) {
    let models = arr(&group["models"]);
    if models.is_empty() {
        hint(ui, "暂无模型价格。");
        return;
    }
    ui.spacing_mut().item_spacing.y = 5.;
    let newapi = models.iter().any(|m| m.get("newapi_pricing").is_some());
    ui.label(
        RichText::new(if newapi {
            "美元 / 百万词元（已计分组倍率），按次另标"
        } else {
            "元 / 百万词元，按次或按图另标"
        })
        .size(11.8)
        .color(palette(ui).muted),
    );
    let count = models.len().div_ceil(10);
    *page = (*page).clamp(1, count);
    for m in models.iter().skip((*page - 1) * 10).take(10) {
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(short(s(m, "name"), 48)).monospace().strong())
                .on_hover_text(s(m, "name"));
            if m["operating_access"]["allowed"] == false {
                chip(ui, "受限", palette(ui).warn);
            }
        });
        if newapi {
            let prices = &m["newapi_pricing"];
            if prices["currency"] != "USD" {
                hint(ui, "暂无可核实单价，以网站实际计费为准。");
            } else if let Some(n) = number(&prices["per_request_price"]) {
                hint(ui, &format!("每次  ${}", decimal(n, 6)));
            } else {
                ui.horizontal_wrapped(|ui| {
                    for (label, key) in [
                        ("输入", "input_price"),
                        ("输出", "output_price"),
                        ("缓存读取", "cache_read_price"),
                        ("缓存写入", "cache_write_price"),
                    ] {
                        if let Some(n) = number(&prices[key]) {
                            hint(ui, &format!("{label}  ${}", decimal(n * 1_000_000., 6)));
                        }
                    }
                });
            }
            continue;
        }
        let row = |ui: &mut Ui, tier: &Value| {
            let p = &m["pricing"];
            ui.horizontal_wrapped(|ui| {
                for (title, field) in [
                    ("输入", "input_price"),
                    ("输出", "output_price"),
                    ("缓存读取", "cache_read_price"),
                ] {
                    hint(ui, &format!("{title}  {}", price(p, tier, field)));
                }
            });
        };
        row(ui, &Value::Null);
        for tier in arr(&m["pricing"]["intervals"]) {
            let label = s(tier, "tier_label");
            let range = if label.is_empty() {
                format!(
                    "{} – {} 词元",
                    display(&tier["min_tokens"]),
                    if tier["max_tokens"].is_null() {
                        "∞".to_owned()
                    } else {
                        display(&tier["max_tokens"])
                    }
                )
            } else {
                label.to_owned()
            };
            ui.label(RichText::new(range).small().color(palette(ui).accent));
            row(ui, tier);
        }
    }
    pager(ui, page, count, false);
}

fn in_category(group: &Value, category: &str) -> bool {
    let kind = s(group, "adapterCategory");
    match category {
        "all" | "" => true,
        "gemini" => matches!(kind, "gemini" | "antigravity"),
        "antigravity" => kind == "antigravity" || group_supports(group, "antigravity"),
        _ => kind == category,
    }
}

pub(super) fn image_settings(app: &mut Studio) {
    app.extensions.tab = 4;
    app.go_tab(Page::Settings, 1);
}

fn group_card(app: &mut Studio, ui: &mut Ui, g: &Value, auth: &Value) {
    let Some(id) = g["id"].as_i64() else {
        return;
    };
    let logged = auth["authenticated"] == true;
    let blocked = group_blocked(g, auth);
    let image = g["adapterCategory"] == "image_prompt";
    let p = palette(ui);
    let name = s(g, "name");
    let lower = name.to_ascii_lowercase().replace(['-', '_', ' '], "");
    let sale = sale_rate(g);
    ui.push_id(("广场", id), |ui| {
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 5.;
            ui.spacing_mut().interact_size.y = 25.;
            ui.horizontal_wrapped(|ui| {
                // 图标只指示分组声明的类别，不根据兼容接口推断真实厂商。
                let category = match s(g, "adapterCategory") {
                    "claude" => Some("claude"),
                    "gemini" => Some("gemini"),
                    "antigravity" => Some("antigravity"),
                    "gpt" | "openai" => Some("gpt-native"),
                    "domestic" if s(g, "platform").eq_ignore_ascii_case("deepseek") => {
                        Some("deepseek-harness")
                    }
                    _ => None,
                };
                let (mark, _) = ui.allocate_exact_size(vec2(21., 24.), Sense::hover());
                if let Some(client) = category {
                    client_mark(ui, mark.center(), 20., client);
                } else {
                    draw_icon(
                        ui,
                        mark.center(),
                        18.,
                        if image { Icon::Star } else { Icon::Boxes },
                        p.muted,
                    );
                }
                if let Some(hit) = &app.groups.catalog.pinned {
                    let line = connection::Source::plain(&hit.name).matched_layout(
                        ui,
                        (ui.available_width() - 168.).max(80.),
                        heading(15.),
                        p.text,
                        hit.term(),
                    );
                    ui.label(line).on_hover_text(&hit.name);
                } else {
                    ui.label(
                        RichText::new(short(name, 36))
                            .font(heading(15.))
                            .color(p.text),
                    )
                    .on_hover_text(name);
                }
                if cloud::newapi::catalog::is_group_id(id) {
                    hint(ui, "New API");
                } else {
                    hint(ui, &format!("#{id}"));
                }
                if let Some(rate) = sale.or_else(|| number(&g["rate_multiplier"])) {
                    if sale.is_some()
                        && let Some(old) = number(&g["pricing_offer"]["standard_rate"])
                    {
                        ui.label(
                            RichText::new(format!("{}×", decimal(old, 4)))
                                .strikethrough()
                                .color(p.muted),
                        );
                    }
                    chip(
                        ui,
                        &format!("{}×", decimal(rate, 4)),
                        if sale.is_some() { p.warn } else { p.muted },
                    );
                }
            });
            if let Some(hit) = &app.groups.catalog.pinned {
                let exit = ui
                    .horizontal(|ui| {
                        chip(ui, "已定位", p.accent);
                        let line = connection::Source::plain(&hit.detail).matched_layout(
                            ui,
                            (ui.available_width() - 100.).max(50.),
                            FontId::proportional(12.5),
                            p.text,
                            hit.term(),
                        );
                        ui.label(line).on_hover_text(&hit.detail);
                        right(ui, |ui| button(ui, "退出定位").clicked())
                    })
                    .inner;
                if exit {
                    app.groups.catalog.restore_list();
                }
            }
            ui.horizontal_wrapped(|ui| {
                let adapter = match s(g, "adapterCategory") {
                    "image_prompt" => "原生生图",
                    "antigravity" => "反重力 · 多协议",
                    "gemini" => "Gemini · 多协议",
                    _ => protocol_name(s(g, "protocol")),
                };
                ui.label(RichText::new(adapter).size(12.5).color(p.secondary()));
                if g["is_exclusive"] == true {
                    chip(ui, "专属", p.accent);
                }
                if sale.is_some() {
                    chip(ui, "限时优惠", p.warn);
                }
                if matches!(id, 153 | 154) || lower.contains("ultrafast") {
                    chip(ui, "UltraFast 专属", p.warn);
                }
                if crate::astra::only(g) {
                    chip(
                        ui,
                        if crate::astra::vip(g) {
                            "VIP Only Astra"
                        } else {
                            "仅 Astra"
                        },
                        p.muted,
                    );
                }
                if blocked {
                    chip(ui, "账号受限", p.warn);
                }
            });
            let apps = arr(&g["supportedAppTypes"])
                .iter()
                .filter_map(Value::as_str)
                .map(app_name)
                .collect::<Vec<_>>();
            if !apps.is_empty() {
                ui.label(RichText::new(apps.join("  ·  ")).size(12.3).color(p.muted));
            }
            if image {
                hint(ui, "生图和编辑通过独立密钥调用，不用于对话。");
            } else if app.groups.catalog.pinned.is_none() && !s(g, "description").trim().is_empty()
            {
                hint(ui, &short(s(g, "description"), 112));
            }
            if blocked
                && app.groups.catalog.pinned.is_none()
                && !s(&g["operating_access"], "reason").is_empty()
            {
                hint(ui, s(&g["operating_access"], "reason"));
            }
            let mut fold = egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                ui.make_persistent_id(("价格", id)),
                false,
            );
            let toggle = |ui: &mut Ui, fold: &mut egui::collapsing_header::CollapsingState| {
                let label = format!("模型与价格  ·  {} 个", arr(&g["models"]).len());
                let font = FontId::proportional(12.5);
                let text = ui
                    .painter()
                    .layout_no_wrap(label.clone(), font, Color32::PLACEHOLDER);
                let (bounds, r) =
                    ui.allocate_exact_size(vec2(text.size().x + 22., 32.), Sense::click());
                r.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::CollapsingHeader,
                        r.enabled(),
                        fold.is_open(),
                        &label,
                    )
                });
                let ink = if r.hovered() || r.has_focus() {
                    p.accent
                } else {
                    p.secondary()
                };
                if r.has_focus() {
                    ui.painter().rect_stroke(
                        bounds,
                        7.,
                        Stroke::new(1_f32, p.accent),
                        egui::StrokeKind::Inside,
                    );
                }
                let c = bounds.left_center() + vec2(6., 0.);
                let rot = egui::emath::Rot2::from_angle(
                    fold.openness(ui.ctx()) * std::f32::consts::FRAC_PI_2,
                );
                let points =
                    [vec2(-1.9, -3.6), vec2(1.7, 0.), vec2(-1.9, 3.6)].map(|v| c + rot * v);
                ui.painter().add(egui::Shape::line(
                    points.to_vec(),
                    Stroke::new(1.4_f32, ink),
                ));
                ui.painter().galley(
                    bounds.left_center() + vec2(17., -text.size().y * 0.5),
                    text,
                    ink,
                );
                if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    fold.toggle(ui);
                }
            };
            let mut controls = |ui: &mut Ui| {
                ui.add_enabled_ui(!blocked, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if image {
                            if soft_action(ui, "配置原生生图").clicked() {
                                image_settings(app);
                            }
                        } else if soft_action(ui, "添加为供应商").clicked() {
                            bind(app, g, None);
                        }
                        if logged {
                            ui.add_enabled_ui(g["status"] == "active", |ui| {
                                if button(ui, "新建分组密钥").clicked() {
                                    keys::create(app, id);
                                }
                            });
                        }
                    });
                });
            };
            ui.add_space(2.);
            let footer_min = if logged { 375. } else { 266. };
            if ui.available_width() >= footer_min {
                ui.horizontal(|ui| {
                    toggle(ui, &mut fold);
                    right(ui, &mut controls);
                });
            } else {
                toggle(ui, &mut fold);
                controls(ui);
            }
            fold.show_body_unindented(ui, |ui| {
                let page = app.groups.catalog.model_pages.entry(id).or_insert(1);
                prices(ui, g, page);
            });
        });
    });
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui, auth: &Value) {
    let data = app.data("groups");
    let all = arr(&data["groups"]);
    if std::mem::take(&mut app.groups.catalog.reveal) {
        ui.scroll_to_rect_animation(
            Rect::from_min_size(ui.cursor().min, Vec2::splat(1.)),
            Some(Align::Min),
            egui::style::ScrollAnimation::none(),
        );
    }
    if locating(app)
        && app.search.is_none()
        && ui.memory(|m| m.top_modal_layer().is_none())
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        app.groups.catalog.restore_list();
        ui.ctx().request_repaint();
    }
    if app.groups.catalog.cached_only
        && let Some(note) = find::unavailable(app, &data, auth)
    {
        card(ui, |ui| {
            section(ui, note);
            hint(ui, "快速切换只查本机已读取的目录。需要时可手动加载。");
            if locating(app) && button(ui, "退出定位").clicked() {
                app.groups.catalog.restore_list();
            }
            if !app.busy("groups") && button(ui, "加载分组目录").clicked() {
                app.groups.catalog.leave_lookup();
                app.invalidate("groups");
            }
        });
        return;
    }
    let offline = !all.is_empty()
        && all
            .iter()
            .all(|g| g["status"] == "unknown" && arr(&g["models"]).is_empty());
    let logged = auth["authenticated"] == true;
    if app.groups.catalog.category.is_empty() {
        app.groups.catalog.category = "all".to_owned();
    }
    let mut match_count = None;
    quiet_group(ui, |ui| {
        let show_count = ui.available_width() >= 635.;
        ui.vertical(|ui| {
            ui.horizontal_wrapped(|ui| {
                section(ui, "分组目录");
                let p = palette(ui);
                chip(
                    ui,
                    if app.launch.demo {
                        "示例目录"
                    } else if offline {
                        "离线目录"
                    } else if data["authenticated"] == true {
                        "账户目录"
                    } else {
                        "公开目录"
                    },
                    if offline { p.warn } else { p.muted },
                );
                if show_count {
                    match_count = Some(ui.allocate_exact_size(vec2(99., 24.), Sense::hover()).0);
                }
                // 先按当前字体为清空与登录留位，再让输入框使用余宽；过窄时仍由外层换行。
                let reserve = |text: &str| {
                    let label = ui.painter().layout_no_wrap(
                        text.into(),
                        FontId::proportional(12.8),
                        p.text,
                    );
                    label.size().x
                        + 2. * ui.spacing().button_padding.x
                        + ui.spacing().item_spacing.x
                        + 2.
                };
                let remaining = ui.available_size_before_wrap().x
                    - reserve("清空筛选")
                    - if logged {
                        0.
                    } else {
                        reserve("登录 PhuketAI")
                    };
                let field = ui.add(
                    TextEdit::singleline(&mut app.groups.catalog.query)
                        .hint_text("查找分组、编号或模型")
                        .margin(Margin::symmetric(9, 6))
                        .desired_width((remaining - 20.).clamp(148., 250.)),
                );
                if field.changed() {
                    app.groups.catalog.reveal |= locating(app);
                    app.groups.catalog.pinned = None;
                    app.groups.catalog.origin = None;
                    app.groups.catalog.page = 1;
                }
                if (!app.groups.catalog.query.is_empty() || app.groups.catalog.category != "all")
                    && button(ui, "清空筛选").clicked()
                {
                    app.groups.catalog.reveal |= locating(app);
                    app.groups.catalog.reset_filter();
                    field.request_focus();
                }
                if !logged && button(ui, "登录 PhuketAI").clicked() {
                    app.groups.login.return_tab = Some(0);
                    app.go_tab(Page::Groups, 2);
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4., 4.);
                ui.spacing_mut().button_padding.x =
                    if ui.available_width() < 740. { 9. } else { 11. };
                for (id, label) in CATEGORIES {
                    let active = app.groups.catalog.category == id;
                    let p = palette(ui);
                    let style = RichText::new(label).size(13.).color(if active {
                        glass::skin(ui.ctx()).map_or(p.accent, |s| s.active_ink())
                    } else {
                        p.secondary()
                    });
                    if ui
                        .add(
                            Button::new(style)
                                .fill(if active {
                                    glass::skin(ui.ctx()).map_or(p.soft, |s| s.active_fill())
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .stroke(Stroke::NONE)
                                .corner_radius(7.)
                                .min_size(vec2(38., 30.)),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        if app.groups.catalog.pinned.is_some() {
                            app.groups.catalog.reset_filter();
                        }
                        app.groups.catalog.category = id.to_owned();
                        app.groups.catalog.page = 1;
                    }
                }
            });
        });
    });
    feedback(app, ui, "groups");
    if data.is_null() {
        return;
    }
    let search = app.groups.catalog.query.trim().to_lowercase();
    let shown = all
        .iter()
        .filter(|g| find::listed(g) && in_category(g, &app.groups.catalog.category))
        .filter(|g| find::matches(g, &search))
        .collect::<Vec<_>>();
    if let Some(hit) = &app.groups.catalog.pinned
        && (shown.len() != 1 || !hit.still_matches(shown[0], auth))
    {
        // 同编号也可能已经换组、切换登录状态或移除了命中模型。不得把操作交给替代项。
        card(ui, |ui| {
            section(ui, "原分组或模型已变化");
            hint(ui, "请退出定位后重新查找。");
            if button(ui, "退出定位").clicked() {
                app.groups.catalog.restore_list();
            }
        });
        return;
    }
    if offline {
        quiet_group(ui, |ui| {
            hint(ui, "离线目录仅供参考，倍率与权限以账户实时数据为准。")
        });
    }
    let filtered = !search.is_empty() || app.groups.catalog.category != "all";
    if let Some(rect) = match_count {
        let count = if filtered {
            format!("匹配 {} 个分组", shown.len())
        } else {
            format!("共 {} 个分组", shown.len())
        };
        let ink = palette(ui).muted;
        ui.painter().with_clip_rect(rect).text(
            rect.left_center(),
            Align2::LEFT_CENTER,
            count,
            FontId::proportional(11.8),
            ink,
        );
    } else if filtered {
        quiet_group(ui, |ui| hint(ui, &format!("匹配 {} 个分组", shown.len())));
    }
    ui.add_space(5.);
    // 用两列所需的真实卡宽计算断点，最小窗口仍可在同一行比较两家。
    let width = ui.available_width();
    let gap = ui.spacing().item_spacing.x;
    let columns = if app.groups.catalog.pinned.is_some() {
        1
    } else if width >= 3. * 378. + 2. * gap {
        3
    } else if width >= 2. * 320. + gap {
        2
    } else {
        1
    };
    let per_page = columns * 8;
    let total = shown.len().div_ceil(per_page).max(1);
    app.groups.catalog.page = app.groups.catalog.page.clamp(1, total);
    let offset = (app.groups.catalog.page - 1) * per_page;
    if shown.is_empty() {
        empty(ui, "没有匹配的分组", "换个关键词或类别试试。");
    } else {
        for row in shown[offset..shown.len().min(offset + per_page)].chunks(columns) {
            if columns == 1 {
                group_card(app, ui, row[0], auth);
            } else {
                ui.columns(columns, |cols| {
                    for (col, group) in cols.iter_mut().zip(row) {
                        group_card(app, col, group, auth);
                    }
                });
            }
        }
        pager(ui, &mut app.groups.catalog.page, total, false);
    }
    let media = all
        .iter()
        .filter(|g| g["adapterCategory"] == "media_coming_soon")
        .map(|g| s(g, "name"))
        .collect::<Vec<_>>();
    if !media.is_empty() {
        quiet_group(ui, |ui| {
            hint(ui, &format!("视频分组暂未适配：{}", media.join("、")))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_import_selects_only_the_token_and_group_intersection() {
        let group = json!({"models":[{"name":"a"},{"name":"b"},{"name":"c","operating_access":{"allowed":false}}]});
        let restricted = key_limits(&json!({"allowed_models":["b","c","d"]}));
        assert_eq!(scoped_models(&group, restricted.as_deref()), vec!["b"]);
        assert_eq!(scoped_models(&group, None), vec!["a", "b"]);
        assert!(scoped_models(&group, Some(&[])).is_empty());
    }

    #[test]
    fn discounts_price_units_and_protocol_specific_group_urls() {
        let mut g = json!({"adapterCategory":"antigravity","pricing_offer":{
            "enabled":true,"sale_rate":0.25,"server_time":"2026-02-10T00:00:00Z",
            "starts_at":"2026-02-01T00:00:00Z","ends_at":"2026-03-01T00:00:00Z"}});
        assert_eq!(sale_rate(&g), Some(0.25));
        g["pricing_offer"]["server_time"] = json!("2026-03-01T00:00:00Z");
        assert_eq!(sale_rate(&g), None);
        assert!(in_category(&g, "gemini") && in_category(&g, "antigravity"));
        assert_eq!(
            endpoint(&g, "gemini-native"),
            format!("{}/antigravity", crate::BASE_URL)
        );
        assert_eq!(
            endpoint(&g, "openai-responses"),
            format!("{}/v1", crate::BASE_URL)
        );
        assert_eq!(
            price(
                &json!({"input_price":0.000001}),
                &Value::Null,
                "input_price"
            ),
            "¥1"
        );
        assert_eq!(
            price(
                &json!({"per_request_price":0.5}),
                &Value::Null,
                "output_price"
            ),
            "¥0.5/次"
        );
        assert_eq!(price(&Value::Null, &Value::Null, "output_price"), "—");
    }
}
