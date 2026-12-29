use super::speed::KEY as COMPARE;
use super::*;
use std::{collections::HashSet, sync::Weak};

const CHAT: &str = "测速.聊天";
const PROBE_KEY: &str = "测速.模型探测";
const CHAT_PROMPT: &str = "用一句话介绍自己。";
const SPEED_PROMPT: &str = "请用编号列出 8 条优化 HTTP API 延迟与吞吐量的工程实践，每条 1 句、约 25 字，总计约 200 字，直接输出列表，不要额外开场白或总结。";

#[derive(Default)]
pub(super) struct Form {
    provider: String,
    model: String,
    prompt: String,
    editor: Option<Id>,
    runs: u32,
    limit: u32,
    fast: bool,
    model_source: String,
    last_providers: Weak<Value>,
    last_groups: Weak<Value>,
    options: Vec<(String, String)>,
}

fn models(provider: &Value, catalog: &Value) -> Vec<(String, String)> {
    let mut names = Vec::new();
    names.extend(
        arr(&provider["availableModels"])
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    if let Some(group) = arr(&catalog["groups"])
        .iter()
        .find(|g| g["id"] == provider["phuketGroupId"])
    {
        names.extend(crate::cloud::allowed_models(group));
    }
    names.push(s(provider, "model").to_owned());
    let mut seen = HashSet::new();
    names.retain(|m| !m.is_empty() && seen.insert(m.clone()));
    names.sort_by_cached_key(|name| {
        let versions: Vec<_> = name
            .split(|c: char| !c.is_ascii_digit())
            .filter_map(|part| part.parse::<u32>().ok())
            .collect();
        (std::cmp::Reverse(versions), name.to_ascii_lowercase())
    });
    std::iter::once((String::new(), "使用默认模型".into()))
        .chain(names.into_iter().map(|m| (m.clone(), m)))
        .collect()
}

pub(super) fn tier(raw: &str) -> &'static str {
    match raw {
        "default" | "standard" => "标准",
        "priority" | "fast" => "Fast",
        "ultrafast" => "UltraFast",
        "auto" => "自动",
        "flex" => "Flex",
        _ => "未上报",
    }
}

impl Form {
    pub(super) fn clear_input(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.editor.take() {
            ctx.memory_mut(|m| m.surrender_focus(id));
            ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(id));
            self.prompt = SPEED_PROMPT.into();
        }
    }

    fn payload(&self, p: &Value, global: &Value, chat: bool) -> Value {
        let mut params = json!({"providerId":self.provider,"prompt":self.prompt.trim(),"maxOutputTokens":self.limit});
        if !self.model.trim().is_empty() {
            params["model"] = json!(self.model.trim());
        }
        if !chat {
            params["runs"] = json!(self.runs);
        } else if p["protocol"] == "openai-responses" {
            let mut cfg = if p["codexFastConfig"].is_object() {
                p["codexFastConfig"].clone()
            } else {
                global.clone()
            };
            if cfg.is_object() {
                cfg["enabled"] = json!(self.fast);
                cfg["speedMode"] = json!(if self.fast { "fast" } else { "standard" });
                cfg["serviceTier"] = json!(if self.fast { "priority" } else { "default" });
                cfg["respectClientServiceTier"] = json!(false);
                if cfg["strategy"] != "tier_only" {
                    cfg["strategy"] = json!("hybrid");
                }
                params["fastConfig"] = cfg;
            }
        }
        params
    }

    pub(super) fn show(&mut self, app: &mut Studio, ui: &mut Ui, chat: bool) {
        if self.runs == 0 {
            self.runs = 1;
            self.limit = if chat { 512 } else { 384 };
            self.prompt = if chat { CHAT_PROMPT } else { SPEED_PROMPT }.into();
        }
        let key = if chat { CHAT } else { COMPARE };
        app.load("providers", PROVIDERS);
        app.load("groups", GROUPS);
        if chat {
            app.load("fast", "/api/fast-mode");
        }
        let providers = app.data("providers");
        let groups = app.data("groups");
        let fast = app.data("fast");
        feedback(app, ui, "providers");
        if providers.is_null() {
            return;
        }
        let choices: Vec<_> = arr(&providers)
            .iter()
            .filter(|p| chat || p["protocol"] == "openai-responses")
            .collect();
        let Some(default) = choices
            .iter()
            .find(|p| p["isCurrent"] == true)
            .or(choices.first())
            .copied()
        else {
            empty(
                ui,
                if chat {
                    "暂无可测试的供应商"
                } else {
                    "暂无 GPT Responses 供应商"
                },
                "请先添加符合该协议的供应商。",
            );
            if button(ui, "前往供应商").clicked() {
                app.goto(Page::Providers);
            }
            return;
        };
        if !choices.iter().any(|p| p["id"] == self.provider) {
            self.provider = s(default, "id").to_owned();
            self.model = s(default, "model").to_owned();
            self.fast = false;
        }
        let busy = app.busy(key) || app.busy(PROBE_KEY);
        let names = choices
            .iter()
            .map(|p| (s(p, "id").to_owned(), short(s(p, "name"), 46)))
            .collect::<Vec<_>>();
        let mut panel_height = 320.0f32;
        lab_grid(ui, |ui, right_side| {
            if right_side {
                if chat {
                    self.chat_results(app, ui, panel_height);
                } else {
                    speed::results(app, ui, panel_height);
                }
                return;
            }
            card(ui, |ui| {
                if !chat {
                    ui.spacing_mut().item_spacing.y = 4.5;
                }
                section(ui, "测试参数");
                ui.add_enabled_ui(!busy, |ui| {
                    ui.label("供应商");
                    if select(ui,(key,"供应商"),&mut self.provider,&names,"选择供应商") {
                        self.model=choices.iter().find(|p|p["id"]==self.provider).map(|p|s(p,"model")).unwrap_or_default().into();
                        self.fast=false;
                        if chat{app.invalidate(key);app.invalidate(PROBE_KEY);}
                    }
                    let current=choices.iter().find(|p|p["id"]==self.provider).copied().unwrap_or(default);
                    // 目录可能包含几千个型号，仅更换供应商或更新快照时重排。
                    if self.model_source!=self.provider || !self.last_providers.ptr_eq(&Arc::downgrade(&providers))
                        || (!groups.is_null() && !self.last_groups.ptr_eq(&Arc::downgrade(&groups))){
                        self.options=models(current,&groups);
                        self.model_source.clone_from(&self.provider);
                        self.last_providers=Arc::downgrade(&providers);
                        self.last_groups=Arc::downgrade(&groups);
                    }
                    if chat {ui.add_space(6.0);}
                    ui.label(format!("模型 · {}",protocol_name(s(current,"protocol"))));
                    if select(ui,(key,"模型"),&mut self.model,&self.options,"使用默认模型") && chat {app.invalidate(key);}
                    if app.error("groups").is_some(){
                        hint(ui,"分组目录暂不可用，当前仅列出本地供应商的模型。");
                        if button(ui,"刷新分组目录").clicked(){app.reload("groups",GROUPS);}
                    }
                    if chat {ui.add_space(6.0);}
                    ui.label(if chat{"消息"}else{"测试提示词"});
                    let editor=ScrollArea::vertical().id_salt((key,"输入区"));
                    let editor=if chat{editor.max_height(170.0)}else{editor.min_scrolled_height(110.).max_height(110.)};
                    editor.show(ui,|ui|{
                        // 确认时不把输入原文绘在弹窗背后；取消不清空编辑状态。
                        if !chat && app.modal.as_ref().is_some_and(|d|d.query.key==COMPARE) {
                            let mut hidden="确认期间隐藏测试内容";
                            ui.add(TextEdit::multiline(&mut hidden).interactive(false)
                                .id_salt("测速.隐藏输入").desired_width(f32::INFINITY).desired_rows(3));
                            return;
                        }
                        let input=ui.add(TextEdit::multiline(&mut self.prompt).id_salt((key,"输入")).desired_width(f32::INFINITY)
                            .desired_rows(3).char_limit(128000).hint_text("输入本次测试内容"));
                        if !chat {self.editor=Some(input.id);}
                    });
                    let openai=current["protocol"]=="openai-responses";
                    let needs_fast=openai && !current["codexFastConfig"].is_object();
                    if needs_fast{feedback(app,ui,"fast");}
                    if chat {ui.add_space(4.0);}
                    if !chat {
                        ui.horizontal(|ui|{
                            ui.label("测试轮数");
                            right(ui,|ui|{
                                ComboBox::from_id_salt("测速.轮次").icon(combo_indicator).width(68.0).selected_text(self.runs.to_string()).show_ui(ui,|ui|{
                                    for n in 1..=3 {ui.selectable_value(&mut self.runs,n,n.to_string());}
                                });
                            });
                        });
                    } else if openai {
                        toggle(ui,&mut self.fast,"启用 Fast 模式");
                    }
                    ui.collapsing("更多参数",|ui|{
                        ui.horizontal_wrapped(|ui|{
                            ui.label("最大输出词元");
                            ui.add(egui::DragValue::new(&mut self.limit).range(1..=32768).speed(16.0));
                        });
                        if !chat {ui.add(Slider::new(&mut self.runs,1..=10).text("轮"));}
                        if button(ui,"恢复默认输入").clicked(){self.prompt=if chat{CHAT_PROMPT}else{SPEED_PROMPT}.into();}
                    });
                    if chat {probe_line(app,ui,&self.provider);}
                    let units=self.prompt.encode_utf16().count();
                    if units>128000 {hint(ui,"测试内容超过 128000 个字符，请缩短。");}
                    let valid=!self.prompt.trim().is_empty() && units<=128000 && (!needs_fast || fast.is_object());
                    if !chat {
                        let plan=speed::Plan::new(current,&fast,&self.model,self.runs,self.limit,&self.prompt);
                        speed::controls(app,ui,plan,valid,||self.payload(current,&fast,false));
                        return;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui|{
                        if button(ui,"探测模型列表").clicked(){
                            app.confirm("探测模型列表","使用当前供应商的凭据查询模型列表，不提交对话或修改设置。",
                                PROBE_KEY,"POST",PROBE,json!({"providerId":self.provider}),"探测已结束。",&[]);
                        }
                        if ui.add_enabled_ui(valid,|ui|primary(ui,"发送")).inner.clicked(){
                            let model=if self.model.is_empty(){"默认模型"}else{&self.model};
                            let fallback=if openai && self.fast {
                                "混合策略下，每轮 Fast 遇到网关拒绝时可能再提交一次基础型号。"
                            }else{""};
                            let description=format!(
                                "将向「{}」的 {model} 提交 1 次测试，每次最多输出 {} 个词元。{fallback}测试可能计费。",
                                short(s(current,"name"),48),self.limit
                            );
                            app.confirm("发送测试消息",&description,key,"POST","/api/lab/chat-test",
                                self.payload(current,&fast,true),"测试已结束。",&[]);
                        }
                    });
                });
                panel_height = ui.min_rect().height().max(240.0);
            });
        });
    }

    fn chat_results(&self, app: &mut Studio, ui: &mut Ui, height: f32) {
        let key = CHAT;
        let result = app.data(key);
        card(ui, |ui| {
            ui.set_min_height(if ui.available_width() < 640.0 {
                height
            } else {
                240.0
            });
            section(ui, "对话响应");
            ui.add_space(10.0);
            if app.busy(key) {
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    hint(ui, "正在等待供应商响应…");
                });
            } else if app.error(key).is_some() {
                app.feedback(ui, key);
            } else if result["providerId"] != self.provider {
                ui.add_space((ui.min_rect().height() * 0.36).clamp(65.0, 150.0));
                ui.vertical_centered(|ui| {
                    let p = palette(ui);
                    let (rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 20.0, p.soft);
                    draw_icon(ui, rect.center(), 18.0, Icon::Wand, p.accent);
                    hint(ui, "暂无对话响应");
                });
            } else {
                chat_result(app, ui, &result);
            }
        });
    }
}

fn probe_line(app: &mut Studio, ui: &mut Ui, provider: &str) {
    app.feedback(ui, PROBE_KEY);
    let probe = app.data(PROBE_KEY);
    if !app.busy(PROBE_KEY) && app.error(PROBE_KEY).is_none() && probe["providerId"] == provider {
        let p = palette(ui);
        if probe["ok"] == true {
            chip(
                ui,
                &format!("模型列表可用 · {}", ms(&probe["latencyMs"])),
                p.good,
            );
        } else {
            chip(
                ui,
                &format!("模型列表探测失败 · {}", display(&probe["statusCode"])),
                p.bad,
            );
        }
    }
}

fn chat_result(app: &mut Studio, ui: &mut Ui, result: &Value) {
    let p = palette(ui);
    ui.horizontal_wrapped(|ui| {
        let ok = result["ok"] == true;
        let label = if result["statusCode"].is_number() {
            display(&result["statusCode"])
        } else if ok {
            "正常".into()
        } else {
            "异常".into()
        };
        chip(ui, &label, if ok { p.good } else { p.bad });
        chip(ui, s(result, "effectiveModel"), p.muted);
        chip(ui, &ms(&result["latencyMs"]), p.muted);
        if result["serviceTier"].is_string() {
            chip(
                ui,
                &format!(
                    "请求 {} · 上游 {}",
                    tier(s(result, "serviceTier")),
                    tier(s(result, "actualServiceTier"))
                ),
                p.muted,
            );
        }
    });
    ui.add_space(8.0);
    let text = s(result, "text");
    Frame::new()
        .fill(p.soft)
        .corner_radius(7.0)
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let preview = if !text.is_empty() {
                text
            } else if !s(result, "error").is_empty() {
                s(result, "error")
            } else {
                "没有文本内容"
            };
            ScrollArea::vertical()
                .max_height(330.0)
                .id_salt("测速.回答文本")
                .show(ui, |ui| {
                    ui.add(
                        Label::new(RichText::new(preview).size(13.0))
                            .selectable(true)
                            .wrap(),
                    );
                });
        });
    if !text.is_empty() && !s(result, "error").is_empty() {
        ui.colored_label(p.bad, s(result, "error"));
    }
    ui.horizontal_wrapped(|ui| {
        hint(
            ui,
            &format!(
                "输入 {} · 输出 {} tokens",
                display(&result["inputTokens"]),
                display(&result["outputTokens"])
            ),
        );
        copy(app, ui, "复制回答", text);
        if button(ui, "清除结果").clicked() {
            app.invalidate(CHAT);
        }
    });
}
