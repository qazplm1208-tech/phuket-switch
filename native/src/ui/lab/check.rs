use super::*;
use std::collections::HashSet;

const CONNECTION: &str = "测速.连接";
const CREATE: &str = "测速.新建";
const IMPORT: &str = "测速.导入";
const KEYS: &str = "/api/phuket/keys";
const MODELS: &str = "/api/diagnostics/workbench-models";
const CHECK: &str = "/api/diagnostics/connection";

struct Issued {
    id: i64,
    name: String,
    group: String,
    model: String,
    copied: bool,
}

#[derive(Default)]
pub(super) struct Form {
    key: String,
    model: String,
    target: String,
    provider: String,
    extra_pages: usize,
    pending: Option<(i64, String, String, String)>,
    copy_new: bool,
    issued: Option<Issued>,
    last_frame: u64,
}

fn eligible<'a>(key: &'a Value, groups: &'a Value) -> Option<&'a Value> {
    if key["status"] != "active" {
        return None;
    }
    let summary = &key["group"];
    let id = key["group_id"]
        .as_i64()
        .or_else(|| summary["id"].as_i64())?;
    let full = arr(&groups["groups"]).iter().find(|g| g["id"] == id);
    for group in [Some(summary).filter(|g| g.is_object()), full]
        .into_iter()
        .flatten()
    {
        let name = format!("{} {}", s(group, "platform"), s(group, "name")).to_ascii_lowercase();
        if matches!(id, 32 | 129)
            || group["claude_code_only"] == true
            || [
                "gemini",
                "anthropic",
                "claude",
                "antigravity",
                "反重力",
                "image",
                "video",
                "生图",
                "视频",
            ]
            .iter()
            .any(|word| name.contains(word))
        {
            return None;
        }
    }
    if full.is_some_and(|v| v["protocol"] != "openai-responses") {
        return None;
    }
    full.or_else(|| summary.is_object().then_some(summary))
}

fn page_key(owner: i64, page: usize) -> String {
    if page == 1 {
        "keys".into()
    } else {
        format!("测速.密钥.{owner}.{page}")
    }
}

impl Form {
    pub(super) fn clear_sensitive(&mut self) {
        self.copy_new = false;
        self.pending = None;
    }

    fn model_key(&self, owner: i64) -> String {
        format!("测速.模型.{owner}.{}", self.key)
    }

    fn refresh_keys(&mut self, app: &mut Studio, owner: i64) {
        for page in 1..=self.extra_pages.max(1) {
            app.invalidate(&page_key(owner, page));
        }
        app.invalidate(&self.model_key(owner));
        app.invalidate("groups");
        self.extra_pages = 0;
    }

    fn options(&mut self, app: &mut Studio, ui: &mut Ui, owner: i64) -> Vec<(String, String)> {
        let groups = app.data("groups");
        let mut seen = HashSet::new();
        let mut list = Vec::new();
        // 按服务端总数逐页读取，只缓存云端已脱敏的视图。重复页和错误页不继续翻页。
        for page in 1.. {
            let key = page_key(owner, page);
            app.load_with(&key, KEYS, json!({"page":page,"pageSize":50}));
            self.extra_pages = page;
            let batch = app.data(&key);
            if app.busy(&key) || app.error(&key).is_some() {
                feedback(app, ui, &key);
                break;
            }
            let before = seen.len();
            for item in arr(&batch["items"]) {
                let Some(id) = item["id"].as_i64().filter(|&id| id > 0) else {
                    continue;
                };
                if !seen.insert(id) {
                    continue;
                }
                if let Some(group) = eligible(item, &groups) {
                    let label = format!(
                        "{} · {}",
                        short(&crate::redact(s(item, "name")), 28),
                        short(s(group, "name"), 30)
                    );
                    list.push((group["platform"] != "openai", id.to_string(), label));
                }
            }
            if seen.len() == before
                || seen.len() as u64 >= batch["total"].as_u64().unwrap_or_default()
            {
                break;
            }
        }
        list.sort_by_key(|v| v.0);
        let mut options: Vec<_> = list
            .into_iter()
            .map(|(_, key, label)| (key, label))
            .collect();
        if let Some(new) = &self.issued
            && !options.iter().any(|(k, _)| k == &new.id.to_string())
        {
            options.insert(
                0,
                (new.id.to_string(), format!("{} · {}", new.name, new.group)),
            );
        }
        options
    }

    fn params(&self) -> Option<Value> {
        let id = self.key.parse::<i64>().ok().filter(|v| *v > 0)?;
        if self.model.is_empty() {
            return None;
        }
        let mut params = json!({"keyId":id,"model":self.model,"localTarget":self.target});
        if self.target == "direct" && !self.provider.is_empty() {
            params["providerId"] = json!(self.provider);
        }
        Some(params)
    }

    fn start(&self, app: &mut Studio) {
        if let Some(params) = self.params() {
            let method = if self.target == "proxy" {
                "本地代理"
            } else if self.provider.is_empty() {
                "官网直连"
            } else {
                "所选供应商"
            };
            let note = format!(
                "先在工作台测试 {}，通过后再测试{method}。每次最多输出 32 个词元，最多提交两次，可能计费。",
                self.model
            );
            app.confirm(
                "开始连接检测",
                &note,
                CONNECTION,
                "POST",
                CHECK,
                params,
                "连接检测已结束。",
                &[],
            );
        }
    }

    fn consume(&mut self, app: &mut Studio, ui: &Ui, owner: i64) {
        if let Some(result) = app.take_result(CREATE) {
            app.invalidate(CREATE);
            match result {
                Ok(mut value) => {
                    self.refresh_keys(app, owner);
                    let Some((group_id, group, model, target)) = self.pending.take() else {
                        app.notice("密钥已创建，可在「我的密钥」中查看。");
                        return;
                    };
                    let item = &value["item"];
                    let Some(id) = item["id"].as_i64().filter(|&v| v > 0) else {
                        app.warn("创建结果缺少新密钥编号，未执行复测。");
                        return;
                    };
                    if item["group_id"].as_i64().is_some_and(|v| v != group_id) {
                        app.warn("新密钥的分组不匹配，未执行复测。");
                        return;
                    }
                    let name = crate::redact(s(item, "name"));
                    // 仅在用户主动勾选并确认后复制一次；页面状态和操作缓存都不保留明文。
                    let copied = if std::mem::take(&mut self.copy_new)
                        && let Some(Value::String(key)) = value.get_mut("key").map(Value::take)
                        && !key.is_empty()
                    {
                        ui.ctx().copy_text(key);
                        true
                    } else {
                        false
                    };
                    self.issued = Some(Issued {
                        id,
                        name,
                        group,
                        model: model.clone(),
                        copied,
                    });
                    self.key = id.to_string();
                    self.model = model;
                    self.target = target;
                    self.provider.clear();
                    app.invalidate(CONNECTION);
                    // 创建确认框明确包含这次复测。未确认、创建失败或用户已离开时不会执行。
                    if let Some(params) = self.params() {
                        app.request(CONNECTION, "POST", CHECK, params);
                    }
                }
                Err(e) => {
                    self.pending = None;
                    app.warn(e.to_string());
                }
            }
        }
        if let Some(Ok(_)) = app.take_result(IMPORT) {
            self.issued = None;
            app.invalidate(IMPORT);
        }
    }

    fn issued(&mut self, app: &mut Studio, ui: &mut Ui) {
        let Some(issued) = self.issued.as_mut() else {
            return;
        };
        let mut close = false;
        card(ui, |ui| {
            section(ui, "同分组新密钥已创建");
            ui.label(format!("{} · {}", issued.name, issued.group));
            hint(
                ui,
                if issued.copied {
                    "已按你的选择将新密钥复制到剪贴板，请妥善保管。原密钥未改动。"
                } else {
                    "原密钥未改动。这里不显示或保存密钥原文，可直接按编号导入。"
                },
            );
            ui.horizontal_wrapped(|ui| {
                if button(ui, "导入本地供应商").clicked() {
                    app.confirm(
                        "导入本地供应商",
                        "将新密钥保存为本地 Codex 供应商，不切换当前线路。",
                        IMPORT,
                        "POST",
                        &format!("/api/phuket/keys/{}/import-provider", issued.id),
                        json!({"appType":"codex","model":issued.model}),
                        "新密钥已导入供应商。",
                        &["providers", "overview"],
                    );
                }
                close = button(ui, "关闭").clicked();
            });
            app.feedback(ui, IMPORT);
        });
        if close {
            self.issued = None;
        }
    }

    pub(super) fn show(&mut self, app: &mut Studio, ui: &mut Ui) {
        let owner = app.lab.owner.unwrap_or_default();
        let frame = ui.ctx().cumulative_frame_nr();
        if frame > self.last_frame.saturating_add(1) {
            self.clear_sensitive();
        }
        self.last_frame = frame;
        if self.target.is_empty() {
            self.target = "direct".into();
        }
        self.consume(app, ui, owner);
        if app.busy(CREATE) {
            // 让一次性响应只交给仍在等待的页面。用户取消等待时移除缓存槽，迟到的结果会被丢弃。
            let waiting=egui::Modal::new(Id::new("测速.等待创建")).show(ui.ctx(), |ui| {
                ui.set_width(390.0);
                section(ui,"正在新建同组密钥");
                app.feedback(ui,CREATE);
                hint(ui,"请求已提交。停止等待不会撤销创建，但会跳过复制和复测。之后请到「我的密钥」核对状态。");
                button(ui,"停止等待并跳过复测").clicked()
            });
            if waiting.inner || waiting.should_close() {
                app.invalidate(CREATE);
                self.clear_sensitive();
                self.refresh_keys(app, owner);
            }
            return;
        }
        app.load("groups", GROUPS);
        app.load("status", "/api/proxy/status");
        app.load("providers", PROVIDERS);
        let status = app.data("status");
        let providers = app.data("providers");
        feedback(app, ui, "groups");
        let options = self.options(app, ui, owner);
        let busy = app.busy(CONNECTION) || app.busy(CREATE);
        if options.is_empty() {
            if !app.busy("keys")
                && !app.busy("groups")
                && !app.busy(&page_key(owner, self.extra_pages.max(1)))
            {
                empty(
                    ui,
                    "暂无启用的 OpenAI 接口密钥",
                    "请使用支持工作台聊天的分组和已启用的密钥。",
                );
                ui.horizontal_wrapped(|ui| {
                    if button(ui, "前往我的密钥").clicked() {
                        app.go_tab(Page::Groups, 1);
                    }
                    if button(ui, "刷新密钥").clicked() {
                        self.refresh_keys(app, owner);
                    }
                });
            }
            return;
        }
        if !options.iter().any(|(id, _)| id == &self.key) {
            self.key = options[0].0.clone();
            self.model.clear();
            app.invalidate(CONNECTION);
        }
        hint(
            ui,
            "仅支持测试 OpenAI 接口的模型。先在工作台聊天室测试，在线通过后再检测本地连接。",
        );
        ui.add_space(6.0);
        lab_grid(ui, |ui, results| {
            if results {
                self.results(app, ui, busy);
                return;
            }
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    section(ui, "检测参数");
                    right(ui, |ui| {
                        if ui
                            .add_enabled_ui(!busy, |ui| {
                                icon_button(ui, Icon::Refresh, "刷新密钥与模型")
                            })
                            .inner
                            .clicked()
                        {
                            self.refresh_keys(app, owner);
                        }
                    });
                });
                ui.add_enabled_ui(!busy, |ui| {
                    ui.add_space(6.0);
                    ui.label("检测密钥（仅 OpenAI 接口）");
                    if select(ui, "测速.选择密钥", &mut self.key, &options, "选择密钥") {
                        self.model.clear();
                        app.invalidate(CONNECTION);
                    }
                    let model_key = self.model_key(owner);
                    app.load_with(&model_key, MODELS, json!({"keyId":self.key}));
                    let models = app.data(&model_key);
                    let names = arr(&models)
                        .iter()
                        .filter_map(|v| {
                            let id = s(v, "id");
                            if id.is_empty() {
                                return None;
                            }
                            let label = s(v, "label");
                            Some((
                                id.to_string(),
                                if label.is_empty() || label == id {
                                    id.into()
                                } else {
                                    format!("{} · {id}", short(label, 24))
                                },
                            ))
                        })
                        .collect::<Vec<_>>();
                    if !names.is_empty() && !names.iter().any(|(v, _)| v == &self.model) {
                        let values = names.iter().map(|(v, _)| v.clone()).collect::<Vec<_>>();
                        self.model = crate::cloud::recommended(&values, "openai-responses")
                            .unwrap_or_else(|| names[0].0.clone());
                    }
                    ui.add_space(6.0);
                    ui.label("测试模型");
                    if select(
                        ui,
                        "测速.工作台模型",
                        &mut self.model,
                        &names,
                        if app.busy(&model_key) {
                            "正在获取模型…"
                        } else {
                            "暂无可用的聊天模型"
                        },
                    ) {
                        app.invalidate(CONNECTION);
                    }
                    feedback(app, ui, &model_key);
                    ui.add_space(8.0);
                    ui.label("本地检测方式");
                    ui.horizontal_wrapped(|ui| {
                        let port = status["settings"]["port"].as_u64().unwrap_or(15722);
                        let direct =
                            ui.selectable_value(&mut self.target, "direct".into(), "本机直连 API");
                        let proxy = ui.selectable_value(
                            &mut self.target,
                            "proxy".into(),
                            format!("本地代理 (:{port})"),
                        );
                        if direct.changed() || proxy.changed() {
                            app.invalidate(CONNECTION);
                        }
                    });
                    if self.target == "direct" && !arr(&providers).is_empty() {
                        ui.collapsing("指定本地供应商", |ui| {
                            let mut local = vec![(String::new(), "官网 API · 使用所选密钥".into())];
                            local.extend(
                                arr(&providers)
                                    .iter()
                                    .filter(|p| p["protocol"] == "openai-responses")
                                    .map(|p| {
                                        (
                                            s(p, "id").to_string(),
                                            format!("本地供应商 · {}", short(s(p, "name"), 44)),
                                        )
                                    }),
                            );
                            if !local.iter().any(|(id, _)| id == &self.provider) {
                                self.provider.clear();
                            }
                            if select(
                                ui,
                                "测速.直连供应商",
                                &mut self.provider,
                                &local,
                                "官网 API · 使用所选密钥",
                            ) {
                                app.invalidate(CONNECTION);
                            }
                            if !self.provider.is_empty() {
                                hint(
                                    ui,
                                    "第二步使用本地供应商自己的凭据，不向该地址发送网站凭据。",
                                );
                            }
                        });
                        if !self.provider.is_empty() {
                            let label = arr(&providers)
                                .iter()
                                .find(|p| p["id"] == self.provider)
                                .map(|p| s(p, "name"))
                                .unwrap_or_default();
                            hint(ui, &format!("本地检测：{}", short(label, 28)));
                        }
                    } else if self.target == "proxy" && status["running"] == false {
                        hint(
                            ui,
                            "本地代理尚未启动。在线检测仍可能计费，本地步骤会提示代理未运行。",
                        );
                        if button(ui, "前往本地代理").clicked() {
                            app.goto(Page::Proxy);
                        }
                    }
                    ui.add_space(8.0);
                    let enabled = names.iter().any(|(id, _)| id == &self.model)
                        && !app.busy(&model_key)
                        && app.error(&model_key).is_none();
                    if ui
                        .add_enabled_ui(enabled, |ui| primary(ui, "开始连接检测"))
                        .inner
                        .clicked()
                    {
                        self.start(app);
                    }
                });
                app.feedback(ui, CREATE);
                app.feedback(ui, CONNECTION);
            });
            self.issued(app, ui);
        });
    }

    fn results(&mut self, app: &mut Studio, ui: &mut Ui, busy: bool) {
        let result = app.data(CONNECTION);
        let current = !busy
            && app.error(CONNECTION).is_none()
            && result["keyId"].as_i64() == self.key.parse().ok()
            && result["model"] == self.model;
        let value = if current { &*result } else { &Value::Null };
        step(
            app,
            ui,
            "步骤 1 · 工作台在线连接（聊天室）",
            &value["online"],
            busy,
            true,
        );
        step(
            app,
            ui,
            "步骤 2 · 本地连接检测",
            &value["local"],
            busy,
            false,
        );
        if current {
            self.summary(app, ui, value);
        }
    }

    fn summary(&mut self, app: &mut Studio, ui: &mut Ui, result: &Value) {
        card(ui, |ui| {
            let guide = &result["guidance"];
            if guide.is_object() {
                section(ui, s(guide, "title"));
                if guide["balanceCheck"].is_object() {
                    ui.label(s(&guide["balanceCheck"], "summary"));
                }
                for (i, item) in arr(&guide["steps"]).iter().enumerate() {
                    ui.label(format!("{}. {}", i + 1, item.as_str().unwrap_or_default()));
                }
            } else {
                section(ui, s(result, "advice"));
            }
            if guide["action"] == "create_key_and_retest" {
                toggle(
                    ui,
                    &mut self.copy_new,
                    "创建后将新密钥复制到剪贴板（仅一次）",
                );
            }
            ui.horizontal_wrapped(|ui| {
                if guide["action"] == "recharge" && primary(ui, "前往余额充值").clicked() {
                    app.go_tab(Page::Groups, 3);
                }
                if guide["action"] == "create_key_and_retest"
                    && let Some(group_id) = guide["recreateGroupId"].as_i64().filter(|id| *id > 0)
                    && primary(ui, "一键新建 API 密钥并重新测试").clicked()
                {
                    self.pending = Some((group_id,s(result, "groupName").into(),self.model.clone(),self.target.clone()));
                    let note = if self.copy_new {"会把新密钥复制到剪贴板，请注意保管。"} else {"不会把密钥写入剪贴板。"};
                    let description = format!("将为当前分组创建一个新密钥，原密钥不变。{note}随后复测当前模型，最多两次推理，可能计费。直连时使用新密钥访问官网 API。");
                    app.confirm(
                        "新建同组密钥并复测", &description, CREATE, "POST", KEYS,
                        json!({"name":format!("连接检测-{}",chrono::Utc::now().timestamp_millis()),"group_id":group_id}),
                        "同组密钥已创建。", &["keys"],
                    );
                }
                if button(ui,"重新检测").clicked(){self.start(app);}
                copy(app,ui,"复制完整诊断报告",s(result,"diagnosticReport"));
            });
            ui.collapsing("查看检测报告", |ui| {
                ScrollArea::vertical()
                    .max_height(260.0)
                    .id_salt("测速.报告")
                    .show(ui, |ui| {
                        ui.add(
                            Label::new(s(result, "diagnosticReport"))
                                .selectable(true)
                                .wrap(),
                        );
                    });
            });
        });
    }
}

fn step(app: &mut Studio, ui: &mut Ui, title: &str, v: &Value, busy: bool, online: bool) {
    let p = palette(ui);
    card(ui, |ui| {
        let (label, color) = match s(v, "status") {
            "passed" => ("通过", p.good),
            "failed" => ("失败", p.bad),
            "skipped" => ("已跳过", p.muted),
            _ if busy && online => ("检测中", p.accent),
            _ if busy => ("等待在线结果", p.muted),
            _ => ("未开始", p.muted),
        };
        ui.horizontal_wrapped(|ui| {
            section(ui, title);
            chip(ui, label, color);
            if v["latencyMs"].is_number() {
                hint(
                    ui,
                    &format!(
                        "耗时 {} · 首字 {}",
                        ms(&v["latencyMs"]),
                        ms(&v["firstTokenMs"])
                    ),
                );
            }
        });
        if v["status"] == "skipped" {
            hint(ui, "工作台检测未通过，未发起本地推理。");
        }
        if v["previewText"].is_string() {
            ui.label(s(v, "previewText"));
        }
        if let Some(e) = v.get("error") {
            ui.colored_label(p.bad, s(e, "message"));
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "错误码 {} · HTTP {}",
                    display(&e["code"]),
                    display(&e["httpStatus"])
                ));
                copy(app, ui, "复制错误码", s(e, "code"));
            });
            hint(
                ui,
                &format!(
                    "网络 {} · 上游 {} / {}",
                    display(&e["networkCode"]),
                    display(&e["upstreamType"]),
                    display(&e["upstreamCode"])
                ),
            );
            hint(ui, &format!("检测地址：{}", s(v, "endpoint")));
        }
    });
}

pub(super) fn guide(ui: &mut Ui) {
    ui.collapsing("常见错误码排查指南", |ui| {
        for line in [
            "403：核对账户余额与密钥额度。额度充足时再检查分组权限和密钥状态。",
            "429：先等待限流窗口结束。仅当前会话受限时，可新建对话并附上旧会话的深度链接。",
            "502 / 503：若工作台通过、本地失败，请先检查本机网络和代理。",
            "在线检测持续失败时，请核对模型和分组，复制检测报告后再联系管理员。",
        ] {
            ui.label(line);
        }
    });
}
