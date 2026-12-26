use super::*;

const AUTO: &str = "auto-deepseek";
const DEFAULT_MODEL: &str = "deepseek-v4.1-flash";

pub(super) struct Form {
    source: String,
    group: String,
    provider: String,
    model: String,
    protocol: String,
    wire: String,
    endpoint: String,
    key_mode: String,
    key: String,
    key_id: String,
    page: u64,
    filter: String,
}

impl Form {
    pub(super) fn from_status(status: &Value) -> Self {
        let cfg = &status["config"];
        let field = |key: &str| s(cfg, key).to_owned();
        Self {
            source: field("source"),
            group: cfg["groupId"].as_i64().unwrap_or(127).to_string(),
            provider: field("providerId"),
            model: field("model"),
            protocol: field("protocol"),
            wire: field("wireApi"),
            endpoint: if cfg["source"] == "custom" {
                field("baseUrl")
            } else {
                String::new()
            },
            key_mode: "reuse".into(),
            key: String::new(),
            key_id: String::new(),
            page: 1,
            filter: String::new(),
        }
    }

    pub(super) fn clear_secret(&mut self) {
        self.key = String::new();
    }

    fn reset_key(&mut self) {
        self.clear_secret();
        self.key_mode = "reuse".into();
        self.key_id.clear();
        self.page = 1;
    }

    fn payload(&self) -> std::result::Result<Value, &'static str> {
        let mut data = json!({"source":self.source,"wireApi":self.wire});
        if !self.model.trim().is_empty() {
            data["model"] = json!(self.model.trim());
        }
        match self.source.as_str() {
            "provider" => {
                if self.provider.is_empty() {
                    return Err("请选择本地供应商。");
                }
                data["providerId"] = json!(self.provider);
            }
            "custom" => {
                if self.endpoint.trim().is_empty() {
                    return Err("请填写自定义服务地址。");
                }
                if self.model.trim().is_empty() {
                    return Err("请填写自定义模型名。");
                }
                data["baseUrl"] = json!(self.endpoint.trim());
                data["protocol"] = json!(self.protocol);
                if !self.key.trim().is_empty() {
                    data["apiKey"] = json!(self.key.trim());
                }
            }
            AUTO | "phuket-group" => {
                let group = if self.source == AUTO {
                    127
                } else {
                    self.group
                        .parse::<i64>()
                        .ok()
                        .filter(|id| *id > 0)
                        .ok_or("请选择可用分组。")?
                };
                data["groupId"] = json!(group);
                match self.key_mode.as_str() {
                    "manual" => {
                        if self.key.trim().is_empty() {
                            return Err("请填写密钥或切换为复用。");
                        }
                        data["apiKey"] = json!(self.key.trim());
                    }
                    "create" => data["autoCreatePhuketKey"] = json!(true),
                    "existing" => {
                        let id = self
                            .key_id
                            .parse::<i64>()
                            .ok()
                            .filter(|id| *id > 0)
                            .ok_or("请选择同分组的有效密钥。")?;
                        data["phuketKeyId"] = json!(id);
                    }
                    _ => {}
                }
            }
            _ => return Err("请选择助手模型来源。"),
        }
        Ok(data)
    }
}

fn options(models: impl Iterator<Item = String>) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    models
        .filter(|name| !name.is_empty() && seen.insert(name.clone()))
        .map(|name| (name.clone(), name))
        .collect()
}

fn model_list(provider: &Value) -> Vec<(String, String)> {
    options(
        std::iter::once(s(provider, "model").to_owned()).chain(
            arr(&provider["availableModels"])
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        ),
    )
}

fn group_models(group: &Value) -> Vec<(String, String)> {
    options(
        arr(&group["models"])
            .iter()
            .filter(|row| row["operating_access"]["allowed"] != false)
            .map(|row| s(row, "name").to_owned()),
    )
}

fn choose_provider(app: &mut Studio, ui: &mut Ui, form: &mut Form) -> Vec<(String, String)> {
    app.load("providers", "/api/providers");
    let data = app.data("providers");
    let providers = arr(&data);
    let items = providers
        .iter()
        .map(|v| {
            (
                s(v, "id").to_owned(),
                format!(
                    "{} · {}",
                    app_name(s(v, "appType")),
                    short(s(v, "name"), 36)
                ),
            )
        })
        .collect::<Vec<_>>();
    let mut changed = false;
    if form.provider.is_empty() && !items.is_empty() {
        form.provider = items[0].0.clone();
        changed = true;
    }
    ui.label("本地供应商");
    changed |= select(ui, "助手.供应商", &mut form.provider, &items, "选择供应商");
    app.feedback(ui, "providers");
    let Some(current) = providers.iter().find(|p| p["id"] == form.provider) else {
        if !app.busy("providers") {
            hint(ui, "所选供应商不存在，或尚未添加供应商。");
            if button(ui, "管理供应商").clicked() {
                app.goto(Page::Providers);
            }
        }
        return vec![];
    };
    let models = model_list(current);
    if changed {
        form.model = models.first().map(|v| v.0.clone()).unwrap_or_default();
    }
    hint(
        ui,
        &format!(
            "{} · 直接复用已保存的密钥，不改变客户端的现用线路。",
            protocol_name(s(current, "protocol"))
        ),
    );
    models
}

fn choose_group(
    app: &mut Studio,
    ui: &mut Ui,
    form: &mut Form,
    status: &Value,
) -> Vec<(String, String)> {
    app.load("groups", "/api/phuket/groups");
    let data = app.data("groups");
    let group_rows = arr(&data["groups"]);
    let groups: Vec<_> = group_rows
        .iter()
        .filter(|g| {
            g["protocol"].is_string()
                && g["operating_access"]["allowed"] != false
                && !matches!(g["id"].as_i64(), Some(32 | 129))
        })
        .collect();
    let items: Vec<_> = groups
        .iter()
        .map(|g| {
            (
                display(&g["id"]),
                format!("#{} · {}", display(&g["id"]), short(s(g, "name"), 40)),
            )
        })
        .collect();
    if form.source == AUTO {
        form.group = "127".into();
        hint(
            ui,
            "优先使用本地 DeepSeek 供应商；没有可用密钥时，发送消息后会先请求绑定确认。",
        );
    } else {
        ui.label("PhuketAI 对话分组");
        let mut changed = false;
        if !items.is_empty() && !items.iter().any(|(k, _)| *k == form.group) {
            form.group = items[0].0.clone();
            changed = true;
        }
        changed |= select(ui, "助手.分组", &mut form.group, &items, "选择可用分组");
        if changed {
            form.reset_key();
            form.model.clear();
        }
    }
    app.feedback(ui, "groups");
    let row = groups
        .iter()
        .copied()
        .find(|g| display(&g["id"]) == form.group);
    let models = row.map(group_models).unwrap_or_default();
    if let Some(g) = row {
        let label = if g["status"] == "unknown" {
            "离线参考，实际权限以账号为准"
        } else {
            protocol_name(s(g, "protocol"))
        };
        hint(ui, &format!("{} · {label}", s(g, "name")));
    }
    if form.source == AUTO {
        return options(
            std::iter::once(DEFAULT_MODEL.to_owned())
                .chain(models.into_iter().map(|v| v.0))
                .chain(
                    arr(&status["availableModels"])
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|s| s.to_ascii_lowercase().contains("deepseek"))
                        .map(str::to_owned),
                ),
        );
    }
    if form.model.is_empty() {
        form.model = models.first().map(|v| v.0.clone()).unwrap_or_default();
    }
    models
}

fn choose_key(app: &mut Studio, ui: &mut Ui, form: &mut Form, status: &Value) {
    section(ui, "助手凭据");
    if form.source == "custom" {
        let hint_text =
            if status["config"]["source"] == "custom" && status["config"]["hasKey"] == true {
                "同源服务可留空保留原密钥"
            } else {
                "输入该服务的 API 密钥"
            };
        secret(ui, &mut form.key, hint_text);
        hint(ui, "修改域名、协议或端口时需重新填写。凭据不进入对话。");
        return;
    }
    let items = choices(&[
        ("reuse", "复用当前或同组密钥"),
        ("existing", "选择已有的 PhuketAI 密钥"),
        ("manual", "手动填写"),
        ("create", "新建分组密钥"),
    ]);
    if select(
        ui,
        "助手.凭据来源",
        &mut form.key_mode,
        &items,
        "选择密钥来源",
    ) {
        form.clear_secret();
        form.key_id.clear();
        form.page = 1;
    }
    match form.key_mode.as_str() {
        "manual" => {
            secret(ui, &mut form.key, "输入分组 API 密钥");
        }
        "existing" => {
            let page = form.page;
            let key = if page == 1 {
                "keys".to_string()
            } else {
                format!("助手.密钥.{page}")
            };
            app.load_with(&key, "/api/phuket/keys", json!({"page":page,"pageSize":50}));
            let data = app.data(&key);
            let rows = arr(&data["items"]);
            let options: Vec<_> = rows
                .iter()
                .filter(|row| row["status"] == "active" && display(&row["group_id"]) == form.group)
                .map(|row| {
                    (
                        display(&row["id"]),
                        format!("#{} · {}", display(&row["id"]), short(s(row, "name"), 40)),
                    )
                })
                .collect();
            ui.label("仅列出当前分组的有效密钥");
            select(ui, "助手.密钥编号", &mut form.key_id, &options, "选择密钥");
            app.feedback(ui, &key);
            if options.is_empty() && !app.busy(&key) {
                hint(ui, "本页未找到可用密钥，可翻页查看或返回分组管理。");
            }
            ui.horizontal_wrapped(|ui| {
                if page > 1 && button(ui, "上一页").clicked() {
                    form.page -= 1;
                    form.key_id.clear();
                }
                hint(ui, &format!("第 {page} 页"));
                if data["total"].as_u64().unwrap_or_default() > page * 50
                    && button(ui, "下一页").clicked()
                {
                    form.page += 1;
                    form.key_id.clear();
                }
                if button(ui, "刷新密钥").clicked() {
                    app.invalidate(&key);
                    form.key_id.clear();
                }
            });
        }
        "create" => {
            ui.colored_label(
                palette(ui).warn,
                "保存前会单独确认。将为当前分组新建一把 API 密钥并绑定给助手。",
            );
        }
        _ => hint(
            ui,
            "不会显示原始密钥。若现有密钥不可用，可改为手动填写或明确选择新建。",
        ),
    }
}

fn fields(app: &mut Studio, ui: &mut Ui, form: &mut Form, status: &Value) {
    ui.strong("模型来源");
    ui.horizontal_wrapped(|ui| {
        for (id, title) in [
            (AUTO, "DeepSeek 默认"),
            ("provider", "本地供应商"),
            ("phuket-group", "PhuketAI 分组"),
            ("custom", "自定义接口"),
        ] {
            if ui.selectable_label(form.source == id, title).clicked() && form.source != id {
                form.source = id.to_owned();
                form.reset_key();
                form.wire = "auto".to_owned();
                form.model.clear();
                form.filter.clear();
                form.provider.clear();
                form.group = "127".into();
                if id == AUTO {
                    form.model = DEFAULT_MODEL.into();
                }
                if id == "custom" {
                    form.protocol = "openai-responses".into();
                }
            }
        }
    });
    hint(
        ui,
        "默认优先使用 DeepSeek 分组（Deepseek-1017），也可切换到已保存的供应商、其他分组或自定义接口。",
    );
    let models = match form.source.as_str() {
        "provider" => choose_provider(app, ui, form),
        "custom" => {
            ui.columns(2, |cols| {
                cols[0].label("接口地址（Base URL）");
                if input(&mut cols[0], &mut form.endpoint, "https://服务域名/v1").changed() {
                    form.clear_secret();
                }
                cols[1].label("协议类型");
                select(
                    &mut cols[1],
                    "助手.供应商协议",
                    &mut form.protocol,
                    &choices(&[
                        ("openai-responses", "OpenAI / DeepSeek 兼容"),
                        ("anthropic-messages", "Anthropic Messages"),
                        ("gemini-native", "Gemini 原生"),
                    ]),
                    "选择协议",
                );
            });
            vec![]
        }
        _ => choose_group(app, ui, form, status),
    };
    ui.add_space(3.);
    ui.columns(2, |cols| {
        cols[0].label("使用模型");
        input(&mut cols[0], &mut form.model, DEFAULT_MODEL);
        hint(
            &mut cols[0],
            if models.is_empty() {
                "填写接口支持的模型名"
            } else {
                "可从下方选择或直接输入模型名"
            },
        );
        cols[1].label("调用接口格式");
        let wire = choices(&[
            ("auto", "自动识别（推荐）"),
            ("openai-completions", "OpenAI Chat Completions"),
            ("openai-responses", "OpenAI Responses"),
            ("anthropic-messages", "Anthropic Messages"),
            ("gemini-native", "Gemini GenerateContent"),
        ]);
        select(&mut cols[1], "助手.接口", &mut form.wire, &wire, "调用接口");
        hint(
            &mut cols[1],
            "自动识别：DeepSeek 用 Chat Completions，GPT 用 Responses。",
        );
    });
    if !models.is_empty() {
        if models.len() > 12 {
            filter(ui, &mut form.filter, "筛选模型");
        }
        let query = if models.len() > 12 {
            form.filter.trim().to_ascii_lowercase()
        } else {
            String::new()
        };
        ui.horizontal_wrapped(|ui| {
            for (id, name) in models
                .iter()
                .filter(|(id, _)| id.to_ascii_lowercase().contains(&query))
                .take(12)
            {
                if ui
                    .selectable_label(
                        &form.model == id,
                        RichText::new(short(name, 38)).size(12.).monospace(),
                    )
                    .on_hover_text(name)
                    .clicked()
                {
                    form.model = id.clone();
                }
            }
        });
    }
    if form.source != "provider" {
        ui.separator();
        choose_key(app, ui, form, status);
        if !s(&status["resolved"], "maskedKey").is_empty() {
            hint(
                ui,
                &format!("当前凭据：{}", s(&status["resolved"], "maskedKey")),
            );
        }
    }
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui, status: &Value) {
    let Some(mut form) = app.assistant.form.take() else {
        return;
    };
    let locked = app.busy(CHAT) || app.assistant.approval.is_some() || app.busy(SAVE);
    let mut close = false;
    let ctx = ui.ctx().clone();
    let modal=egui::Modal::new(Id::new("助手.模型设置弹窗")).show(&ctx,|ui|{
        ui.set_width((ctx.content_rect().width()-80.).clamp(350.,640.));
        ui.horizontal(|ui|{
            section(ui,"AI 配置助手模型设置");
            right(ui,|ui|{
                if ui.add_enabled_ui(!locked,|ui|ui.small_button("关闭")).inner.clicked(){close=true;}
            });
        });
        ui.separator();
        ScrollArea::vertical().id_salt("助手.模型设置滚动").max_height((ctx.content_rect().height()-205.).max(190.))
            .auto_shrink([false,true]).show(ui,|ui|{
                ui.add_enabled_ui(!locked,|ui|fields(app,ui,&mut form,status));
            });
        app.feedback(ui,SAVE);
        ui.separator();
        ui.horizontal(|ui|{
            right(ui,|ui|{
                let can_save=!locked && (form.source!="provider"||!form.provider.is_empty()) &&
                    (form.source!="custom"||(!form.endpoint.trim().is_empty()&&!form.model.trim().is_empty()));
                if ui.add_enabled_ui(can_save,|ui|primary(ui,"保存设置")).inner.clicked(){
                    match form.payload(){
                        Err(msg)=>app.warn(msg),
                        Ok(payload)=>{
                            if payload["autoCreatePhuketKey"]==true{
                                app.confirm("新建助手密钥",&format!("将为分组 #{} 新建密钥，并保存为助手凭据。不会改动其他客户端的密钥。",form.group),
                                    SAVE,"PUT","/api/assistant/config",payload,"助手设置已保存",&["keys",STATUS]);
                            }else{
                                app.action(SAVE,"PUT","/api/assistant/config",payload,"助手设置已保存",&[STATUS]);
                            }
                            form.clear_secret();
                        }
                    }
                }
                if ui.add_enabled_ui(!locked,|ui|button(ui,"取消")).inner.clicked(){close=true;}
            });
        });
    });
    if !close && (!modal.should_close() || locked) && app.page == Page::Assistant {
        app.assistant.form = Some(form);
    }
}
