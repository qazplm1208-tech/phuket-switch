use super::*;

const PATH: &str = "/api/image-prompt";
const SAVE: &str = "扩展.应用生图";
const REMOVE: &str = "扩展.移除生图";
const REFRESH: &[&str] = &[
    IMAGES,
    BACKUPS,
    "overview",
    "status",
    "keys",
    "providers",
    "accounts",
    DOWNLOAD,
];

#[derive(Default)]
pub(super) struct Image {
    loaded: String,
    owner: Option<i64>,
    group: String,
    key_choice: String,
    manual: String,
    model: String,
    models: BTreeSet<String>,
    other_model: String,
    native: bool,
    codex: bool,
    claude: bool,
    cleanup: bool,
    note: String,
}

impl Image {
    fn new_site_group(&mut self, rows: &[Value]) {
        let available: Vec<_> = rows
            .iter()
            .filter(|g| {
                g["adapterCategory"] == "image_prompt"
                    && g["operating_access"]["allowed"] != false
                    && g["id"]
                        .as_i64()
                        .is_some_and(crate::cloud::newapi::catalog::is_group_id)
            })
            .collect();
        let selected = match available.as_slice() {
            [only] => Some(*only),
            _ => available
                .into_iter()
                .find(|g| display(&g["id"]) == self.group),
        };
        let group = selected.map(|g| display(&g["id"])).unwrap_or_default();
        if self.group != group {
            self.group = group;
            self.manual.clear();
            self.models.clear();
            self.model.clear();
            self.key_choice = "auto".into();
        }
        if let Some(g) = selected {
            let names = crate::cloud::allowed_models(g);
            self.models.retain(|m| names.contains(m));
            if !names.contains(&self.model) {
                self.model = names.first().cloned().unwrap_or_default();
            }
            if !self.model.is_empty() {
                self.models.insert(self.model.clone());
            }
        }
    }

    pub(super) fn clear_sensitive(&mut self) {
        self.manual.clear();
    }
    fn init(&mut self, status: &Value, auth: &Value) {
        let cfg = &status["config"];
        let live = &status["liveTargets"];
        let stamp = format!(
            "{}:{}:{}:{}",
            s(cfg, "updatedAt"),
            cfg["codexNative"],
            live["claude"]["injected"],
            live["codex"]["injected"]
        );
        let owner = crate::cloud::session_owner(auth);
        if self.loaded == stamp && self.owner == owner {
            return;
        }
        self.owner = owner;
        self.loaded = stamp;
        self.group = cfg["groupId"].as_i64().unwrap_or(32).to_string();
        self.manual.clear();
        self.key_choice = if auth["authenticated"] == true || !s(cfg, "maskedKey").is_empty() {
            "auto"
        } else {
            "manual"
        }
        .to_owned();
        self.model = cfg["defaultModel"]
            .as_str()
            .unwrap_or("gpt-image-2")
            .to_owned();
        self.models = arr(&cfg["models"])
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        self.models.insert(self.model.clone());
        self.native =
            cfg["codexNative"] == true || (cfg["updatedAt"].is_null() && cfg["enabled"] != true);
        self.claude = live["claude"]["injected"] == true;
        self.codex = live["codex"]["injected"] == true;
        self.cleanup = true;
        self.note = s(cfg, "customInstructions").to_owned();
        self.other_model.clear();
    }

    fn proxy_endpoint(app: &Studio, status: &Value) -> String {
        if let Some(base) = status["codexNative"]["proxyBaseUrl"].as_str() {
            return base.to_string();
        }
        let settings = app.data("status");
        format!(
            "http://127.0.0.1:{}/v1",
            settings["settings"]["port"].as_u64().unwrap_or(15722)
        )
    }

    fn status(&self, app: &mut Studio, ui: &mut Ui, status: &Value, chat: bool) {
        let native = &status["codexNative"];
        let cfg = &status["config"];
        let p = palette(ui);
        let endpoint = Self::proxy_endpoint(app, status);
        hint(
            ui,
            "Codex CLI 和桌面端通过本地代理调用内置 image_gen。图片可在对话中预览，原生接入不需要向提示词写入密钥。Claude Code 仍可使用系统提示词。",
        );
        card(ui, |ui| {
            let targets = [
                (
                    "Codex 原生接入",
                    "~/.codex/config.toml",
                    s(native, "configPath"),
                    native["ready"] == true,
                ),
                (
                    "Claude Code 提示词",
                    "~/.claude/CLAUDE.md",
                    s(&status["liveTargets"]["claude"], "path"),
                    status["liveTargets"]["claude"]["injected"] == true,
                ),
                (
                    "Codex 提示词（备选）",
                    "~/.codex/AGENTS.md",
                    s(&status["liveTargets"]["codex"], "path"),
                    status["liveTargets"]["codex"]["injected"] == true,
                ),
            ];
            let cols = if ui.available_width() >= 535. { 3 } else { 1 };
            for (row, chunk) in targets.chunks(cols).enumerate() {
                ui.columns(cols, |columns| {
                    for (n, &(title, path, actual, on)) in chunk.iter().enumerate() {
                        let first = row == 0 && n == 0;
                        let label = if first {
                            if on {
                                "已原生接入"
                            } else if native["enabled"] == true
                                || native["configuredInCodex"] == true
                            {
                                "待同步代理"
                            } else {
                                "未接入"
                            }
                        } else if on {
                            "已写入"
                        } else {
                            "未写入"
                        };
                        let ui = &mut columns[n];
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(title);
                            chip(
                                ui,
                                label,
                                if on {
                                    p.good
                                } else if label == "待同步代理" {
                                    p.warn
                                } else {
                                    p.muted
                                },
                            );
                        });
                        ui.label(RichText::new(path).size(12.).color(p.muted))
                            .on_hover_text(actual);
                        if first {
                            hint(
                                ui,
                                &format!("{}/images/*", endpoint.trim_start_matches("http://")),
                            );
                        }
                    }
                });
            }
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                let key = if s(cfg, "maskedKey").is_empty() {
                    "未配置".to_owned()
                } else {
                    format!("{} · {}", s(cfg, "keyName"), s(cfg, "maskedKey"))
                };
                hint(ui, "生图密钥");
                ui.strong(key);
                hint(ui, "默认生图模型");
                ui.strong(display(&cfg["defaultModel"]));
                chip(
                    ui,
                    if native["proxyRunning"] == true {
                        "代理运行中"
                    } else {
                        "代理未运行"
                    },
                    if native["proxyRunning"] == true {
                        p.good
                    } else {
                        p.muted
                    },
                );
                chip(
                    ui,
                    if native["proxyTakeover"] == true {
                        "Codex 已接管"
                    } else {
                        "Codex 未接管"
                    },
                    p.accent,
                );
            });
            if !chat && self.native {
                hint(ui, "启用原生生图前，请先选择并激活一个 Codex 对话供应商。");
                if button(ui, "去激活 Codex 供应商").clicked() {
                    app.client = "codex".into();
                    app.goto(Page::Providers);
                }
            }
            if native["proxyTakeover"] == true
                && native["proxyRunning"] != true
                && button(ui, "查看本地代理").clicked()
            {
                app.goto(Page::Proxy);
            }
        });
    }

    fn credentials(
        &mut self,
        app: &mut Studio,
        ui: &mut Ui,
        cfg: &Value,
        logged: bool,
        groups: &[Value],
        keys: &Value,
    ) {
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                section(ui, "配置生图适配");
                if button(ui, "刷新分组和密钥").clicked() {
                    app.reload("groups", "/api/phuket/groups");
                    app.invalidate("keys");
                    app.invalidate("overview");
                }
            });
            hint(ui, "生图分组");
            let panel = app.data("auth")["backend"] == "newapi" && logged;
            if panel && app.data("groups")["backend"] == "newapi" {
                self.new_site_group(groups);
            }
            let mut options: Vec<_> = groups
                .iter()
                .filter(|g| g["adapterCategory"] == "image_prompt")
                .filter_map(|g| {
                    g["id"].as_i64().map(|id| {
                        (
                            id.to_string(),
                            if panel {
                                s(g, "name").to_owned()
                            } else {
                                format!("{} · #{id}", s(g, "name"))
                            },
                        )
                    })
                })
                .collect();
            if options.is_empty() && !panel {
                options.push(("32".into(), "生图-image · #32".into()));
            }
            if panel && (options.is_empty() || app.data("groups")["backend"] != "newapi") {
                hint(ui, "新站暂未返回可用的生图分组，请检查账号权限或刷新分组。");
                return;
            }
            if !panel
                && !options.iter().any(|(k, _)| k == &self.group)
                && self.group == display(&cfg["groupId"])
            {
                options.push((
                    self.group.clone(),
                    format!("{} · 已保存", s(cfg, "groupName")),
                ));
            }
            if select(ui, "生图分组", &mut self.group, &options, "选择生图分组") {
                self.manual.clear();
                self.key_choice = if logged { "auto" } else { "manual" }.into();
                self.models.clear();
                self.model.clear();
            }
            let saved = !s(cfg, "maskedKey").is_empty() && display(&cfg["groupId"]) == self.group;
            let mut choices = Vec::new();
            if logged {
                choices.push(("auto".to_owned(), "自动匹配分组密钥".to_owned()));
            } else if saved {
                choices.push((
                    "auto".to_owned(),
                    format!("使用已保存的密钥 · {}", s(cfg, "maskedKey")),
                ));
            }
            choices.push(("manual".to_owned(), "手动填写生图密钥".to_owned()));
            if logged {
                for k in arr(&keys["items"]).iter().filter(|k| {
                    k["status"] == "active"
                        && (display(&k["group_id"]) == self.group
                            || display(&k["group"]["id"]) == self.group)
                }) {
                    if let Some(id) = k["id"].as_i64() {
                        choices.push((
                            format!("key:{id}"),
                            format!("{} · {}", s(k, "name"), s(k, "key_display")),
                        ));
                    }
                }
                choices.push(("new".to_owned(), "为所选分组新建密钥".to_owned()));
            }
            if !choices.iter().any(|(k, _)| k == &self.key_choice) && !app.busy("keys") {
                self.key_choice = choices[0].0.clone();
            }
            hint(ui, "生图 API 密钥");
            if select(
                ui,
                "生图凭据",
                &mut self.key_choice,
                &choices,
                "选择密钥来源",
            ) {
                self.manual.clear();
            }
            if self.key_choice == "manual" {
                secret(ui, &mut self.manual, "输入完整密钥，提交后清空");
            }
            if self.key_choice == "auto" && logged {
                hint(
                    ui,
                    if panel {
                        "只复用可核实的同组密钥。没有可用密钥时，请明确选择新建。"
                    } else {
                        "优先复用有效的同组密钥。若分组无可用密钥，确认应用后会尝试新建。"
                    },
                );
            }
            if logged {
                app.feedback(ui, "keys");
            } else {
                ui.horizontal_wrapped(|ui| {
                    hint(ui, "也可以登录 PhuketAI，从账号选择密钥。");
                    if button(ui, "前往分组与密钥").clicked() {
                        app.goto(Page::Groups);
                    }
                });
            }
            hint(ui, "提示词只指向本地代理，不包含生图凭据。");
        });
    }

    fn models(&mut self, ui: &mut Ui, groups: &[Value], cfg: &Value) {
        if self.group.is_empty() {
            return;
        }
        let panel = self
            .group
            .parse::<i64>()
            .is_ok_and(crate::cloud::newapi::catalog::is_group_id);
        let group = groups.iter().find(|g| display(&g["id"]) == self.group);
        let mut available: Vec<_> = group
            .into_iter()
            .flat_map(|g| arr(&g["models"]))
            .filter(|m| m["operating_access"]["allowed"] != false)
            .map(|m| s(m, "name"))
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
            .collect();
        if !panel && display(&cfg["groupId"]) == self.group {
            for m in arr(&cfg["models"]).iter().filter_map(Value::as_str) {
                if !available.iter().any(|n| n == m) {
                    available.push(m.into());
                }
            }
        }
        for m in &self.models {
            if !available.contains(m) {
                available.push(m.clone());
            }
        }
        if panel && available.is_empty() {
            hint(ui, "该分组没有可用的生图模型。");
            return;
        }
        if available.is_empty() {
            available.push("gpt-image-2".into());
        }
        if self.model.is_empty() {
            self.model = available[0].clone();
            self.models.insert(self.model.clone());
        }
        card(ui, |ui| {
            section(ui, "生图模型");
            hint(
                ui,
                "原生生图工具使用下面的默认模型。默认模型会保留在可用列表中。",
            );
            let opts: Vec<_> = available.iter().map(|v| (v.clone(), v.clone())).collect();
            if select(ui, "默认生图模型", &mut self.model, &opts, "选择默认模型") {
                self.models.insert(self.model.clone());
            }
            ui.horizontal_wrapped(|ui| {
                if button(ui, "全选").clicked() {
                    self.models = available.iter().take(128).cloned().collect();
                    self.models.insert(self.model.clone());
                }
                if button(ui, "仅保留默认模型").clicked() {
                    self.models = BTreeSet::from([self.model.clone()]);
                }
                hint(ui, &format!("已选 {} 项", self.models.len()));
            });
            ScrollArea::vertical()
                .max_height(160.)
                .id_salt("生图模型列表")
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for name in &available {
                            ui.push_id(name, |ui| {
                                ui.add_enabled_ui(*name != self.model, |ui| {
                                    selected(ui, &mut self.models, name, name);
                                });
                            });
                        }
                    });
                });
            if panel {
                return;
            }
            ui.horizontal_wrapped(|ui| {
                filter(ui, &mut self.other_model, "手动补充模型名称");
                if button(ui, "添加模型").clicked() && !self.other_model.trim().is_empty() {
                    self.models.insert(self.other_model.trim().to_owned());
                    self.other_model.clear();
                }
            });
        });
    }

    fn apply(&mut self, app: &mut Studio) {
        let Some(group_id) = self.group.parse::<i64>().ok() else {
            app.warn("请先选择生图分组。");
            return;
        };
        let mut targets = Vec::new();
        if self.codex {
            targets.push("codex");
        }
        if self.claude {
            targets.push("claude");
        }
        let mut req = json!({"groupId":group_id,"targets":targets,"codexNative":self.native,"cleanupLegacyCodexPrompt":self.cleanup,
            "models":self.models,"defaultModel":self.model,"customInstructions":self.note.trim()});
        let action = match self.key_choice.as_str() {
            "manual" => {
                req["apiKey"] = json!(self.manual.trim());
                self.manual.clear();
                "保存手动填写的密钥。"
            }
            "new" => {
                req["autoCreatePhuketKey"] = json!(true);
                "将为此分组新建一把密钥。"
            }
            "auto"
                if self.owner.is_some() && crate::cloud::newapi::catalog::is_group_id(group_id) =>
            {
                "只复用已核实的同组密钥，不会自动创建。"
            }
            "auto" if self.owner.is_some() => "优先复用同组密钥；没有可用密钥时会尝试新建。",
            "auto" => "使用已保存的生图密钥。",
            choice => {
                let Some(id) = choice
                    .strip_prefix("key:")
                    .and_then(|s| s.parse::<i64>().ok())
                else {
                    app.warn("请重新选择密钥。");
                    return;
                };
                req["phuketKeyId"] = json!(id);
                "使用所选账号密钥。"
            }
        };
        let native = if self.native {
            "将启动或复用本地代理并接管 Codex，保留当前交互登录。"
        } else {
            "不启用原生生图。"
        };
        let cleanup = if self.native && !self.codex && self.cleanup {
            "会移除旧版 Codex 生图区块。"
        } else {
            ""
        };
        app.confirm("应用生图适配",&format!("默认模型：{}。{action}{native}{cleanup}将写入 {} 个提示词目标，不会在此处生成图片。",self.model,targets.len()),
            SAVE,"POST","/api/image-prompt/apply",req,"生图配置已更新。",REFRESH);
    }

    fn actions(&mut self, app: &mut Studio, ui: &mut Ui, status: &Value, chat: bool) {
        let busy = app.busy(SAVE) || app.busy(REMOVE);
        let injected: Vec<_> = ["codex", "claude"]
            .into_iter()
            .filter(|&id| status["liveTargets"][id]["injected"] == true)
            .collect();
        let native = &status["codexNative"];
        let configured = native["enabled"] == true || native["configuredInCodex"] == true;
        card(ui, |ui| {
            section(ui, "接入方式");
            toggle(ui, &mut self.native, "Codex 原生接入（推荐）");
            hint(ui, "原生生图使用独立的生图分组，对话仍使用原供应商。");
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.claude, "Claude Code 系统提示词");
                ui.checkbox(&mut self.codex, "Codex 系统提示词（旧版脚本备选）");
            });
            if self.native && !self.codex {
                toggle(ui, &mut self.cleanup, "清理旧版 Codex 生图区块");
            }
            if self.codex || self.claude {
                multiline(
                    ui,
                    &mut self.note,
                    "补充要求，例如输出文件的保存目录。不要填写密钥。",
                    3,
                    8192,
                );
            }
            let valid = !busy
                && !self.group.is_empty()
                && (app.data("auth")["backend"] != "newapi"
                    || app.data("auth")["authenticated"] != true
                    || arr(&app.data("groups")["groups"]).iter().any(|g| {
                        g["adapterCategory"] == "image_prompt"
                            && display(&g["id"]) == self.group
                            && g["operating_access"]["allowed"] == true
                    }))
                && (!self.native || chat)
                && (self.native || self.codex || self.claude)
                && !self.model.is_empty()
                && self.models.len() <= 128
                && (self.key_choice != "manual" || !self.manual.trim().is_empty());
            if self.models.len() > 128 {
                ui.colored_label(palette(ui).warn, "最多选择 128 个模型。");
            }
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled_ui(valid, |ui| primary(ui, "应用生图适配"))
                    .inner
                    .clicked()
                {
                    self.apply(app);
                }
                if configured && button(ui, "停用原生生图").clicked() {
                    app.confirm(
                        "停用原生生图",
                        "只移除 Codex 的生图接入标记，保留现有提示词、代理接管与已保存的生图密钥。",
                        REMOVE,
                        "POST",
                        "/api/image-prompt/remove",
                        json!({"removeCodexNative":true}),
                        "已停用原生生图。",
                        REFRESH,
                    );
                }
                if !injected.is_empty() && button(ui, "移除脚本提示词").clicked() {
                    app.confirm(
                        "移除生图提示词",
                        "将从已写入的客户端中移除生图规则区块，其他内容和原生生图设置保持不变。",
                        REMOVE,
                        "POST",
                        "/api/image-prompt/remove",
                        json!({"targets":injected}),
                        "已移除脚本提示词。",
                        REFRESH,
                    );
                }
                if configured && !injected.is_empty() && danger(ui, "移除全部适配").clicked()
                {
                    app.confirm(
                        "移除全部生图适配",
                        "停用原生接入并清理全部生图提示词，保留本地代理和已保存的分组密钥。",
                        REMOVE,
                        "POST",
                        "/api/image-prompt/remove",
                        json!({"targets":injected,"removeCodexNative":true}),
                        "已移除生图适配。",
                        REFRESH,
                    );
                }
            });
            for key in [SAVE, REMOVE] {
                app.feedback(ui, key);
            }
        });
    }

    pub(super) fn show(&mut self, app: &mut Studio, ui: &mut Ui) {
        let status = header(app, ui, IMAGES, PATH, "生图模型适配（Codex 原生接入）");
        app.load("auth", "/api/phuket/status");
        app.load("status", "/api/proxy/status");
        app.load("groups", "/api/phuket/groups");
        app.load("overview", "/api/overview");
        let auth = app.data("auth");
        let logged = auth["authenticated"] == true;
        if logged {
            app.load_with("keys", "/api/phuket/keys", json!({"page":1,"pageSize":50}));
        }
        let overview = app.data("overview");
        let chat = arr(&overview["currentProviders"])
            .iter()
            .any(|p| p["appType"] == "codex");
        for key in ["auth", "groups", "overview"] {
            app.feedback(ui, key);
        }
        if !status.is_object() {
            return;
        }
        self.init(&status, &auth);
        for action in [SAVE, REMOVE] {
            let result = app.data(action);
            if result["status"]["config"]["updatedAt"] == status["config"]["updatedAt"]
                && result["system"].is_object()
            {
                summary(ui, &result["system"]);
            }
        }
        let cfg = &status["config"];
        let groups = app.data("groups");
        let rows = arr(&groups["groups"]);
        let keys = app.data("keys");
        if app.launch.demo {
            hint(
                ui,
                "演示模式 · 当前展示示例对话线路，只能预览生图配置，不能生成图片或写入客户端。",
            );
        }
        self.status(app, ui, &status, chat);
        self.credentials(app, ui, cfg, logged, rows, &keys);
        self.models(ui, rows, cfg);
        self.actions(app, ui, &status, chat);
        card(ui, |ui| {
            let block = s(&status, "previewMarkdown");
            if self.native && !self.codex && !self.claude {
                let endpoint = Self::proxy_endpoint(app, &status);
                let code = format!(
                    "[features]\nimage_generation = true\n\n[model_providers.custom.http_headers]\nx-openai-actor-authorization = \"[本地标记]\"\n\nPOST {endpoint}/images/generations → {}\nPOST {endpoint}/images/edits → {}",
                    self.model, self.model
                );
                section(ui, "Codex 原生配置预览");
                preview(ui, "原生配置预览", &code, 208.);
                ui.collapsing(
                    "系统提示词预览（Claude Code / 旧版脚本）",
                    |ui| {
                        copy(ui, "复制预览", block);
                        preview(ui, "生图预览", block, 300.);
                    },
                );
            } else {
                ui.horizontal_wrapped(|ui| {
                    section(ui, "生图系统提示词预览");
                    copy(ui, "复制预览", block);
                });
                hint(ui, "预览显示已保存的本地接口和模型。");
                preview(ui, "生图预览", block, 300.);
            }
        });
    }
}

#[cfg(test)]
#[test]
fn new_site_image_catalog_never_reuses_old_defaults_or_chooses_between_multiple_groups() {
    let a = crate::cloud::newapi::catalog::group_id("image-a").unwrap();
    let b = crate::cloud::newapi::catalog::group_id("image-b").unwrap();
    let make = |id: i64| json!({"id":id,"adapterCategory":"image_prompt","models":[{"name":"gpt-image-local"}]});
    let mut v = Image {
        group: "32".into(),
        model: "gpt-image-2".into(),
        ..Default::default()
    };
    v.new_site_group(&[]);
    assert!(v.group.is_empty() && v.model.is_empty());
    v.new_site_group(&[make(a), make(b)]);
    assert!(v.group.is_empty());
    v.new_site_group(&[make(a)]);
    assert_eq!(v.group, a.to_string());
    assert_eq!(v.model, "gpt-image-local");
    v.new_site_group(&[make(b), make(a)]);
    assert_eq!(v.group, a.to_string());
}
