use super::*;
use std::{collections::HashSet, sync::Weak};

const CHAT: &str = "测速.聊天";
const COMPARE: &str = "测速.对比";
const PROBE_KEY: &str = "测速.模型探测";
const CHAT_PROMPT: &str = "用一句话介绍自己。";
const SPEED_PROMPT: &str = "请用编号列出 8 条优化 HTTP API 延迟与吞吐量的工程实践，每条 1 句、约 25 字，总计约 200 字，直接输出列表，不要额外开场白或总结。";

#[derive(Default)]
pub(super) struct Form {
    provider: String,
    model: String,
    prompt: String,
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

fn tier(raw: &str) -> &'static str {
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
                self.results(app, ui, chat, panel_height);
                return;
            }
            card(ui, |ui| {
                section(ui, "测试参数");
                ui.add_enabled_ui(!busy, |ui| {
                    ui.label("供应商");
                    if select(ui,(key,"供应商"),&mut self.provider,&names,"选择供应商") {
                        self.model=choices.iter().find(|p|p["id"]==self.provider).map(|p|s(p,"model")).unwrap_or_default().into();
                        self.fast=false;
                        app.invalidate(key);
                        if chat{app.invalidate(PROBE_KEY);}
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
                    ui.add_space(6.0);
                    ui.label(format!("模型 · {}",protocol_name(s(current,"protocol"))));
                    if select(ui,(key,"模型"),&mut self.model,&self.options,"使用默认模型"){app.invalidate(key);}
                    if app.error("groups").is_some(){
                        hint(ui,"分组目录暂不可用，当前仅列出本地供应商的模型。");
                        if button(ui,"刷新分组目录").clicked(){app.reload("groups",GROUPS);}
                    }
                    ui.add_space(6.0);
                    ui.label(if chat{"消息"}else{"测试提示词"});
                    ScrollArea::vertical().max_height(170.0).id_salt((key,"输入区")).show(ui,|ui|{
                        ui.add(TextEdit::multiline(&mut self.prompt).id_salt((key,"输入")).desired_width(f32::INFINITY)
                            .desired_rows(3).char_limit(128000).hint_text("输入本次测试内容"));
                    });
                    let openai=current["protocol"]=="openai-responses";
                    let needs_fast=chat && openai && !current["codexFastConfig"].is_object();
                    if needs_fast{feedback(app,ui,"fast");}
                    ui.add_space(4.0);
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
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui|{
                        if chat {
                            if button(ui,"探测模型列表").clicked(){
                                app.confirm("探测模型列表","使用当前供应商的凭据查询模型列表，不提交对话或修改设置。",
                                    PROBE_KEY,"POST",PROBE,json!({"providerId":self.provider}),"探测已结束。",&[]);
                            }
                        } else {
                            hint(ui,&format!("共 {} 次请求",self.runs*2));
                        }
                        let label=if chat{"发送"}else{"开始对比（标准 vs Fast）"};
                        if ui.add_enabled_ui(valid,|ui|primary(ui,label)).inner.clicked(){
                            let count=if chat{1}else{self.runs*2};
                            let model=if self.model.is_empty(){"默认模型"}else{&self.model};
                            let fallback=if !chat || (openai && self.fast) {
                                "混合策略下，每轮 Fast 遇到网关拒绝时可能再提交一次基础型号。"
                            }else{""};
                            let description=format!(
                                "将向「{}」的 {model} 提交 {count} 次测试，每次最多输出 {} 个词元。{fallback}测试可能计费。",
                                short(s(current,"name"),48),self.limit
                            );
                            app.confirm(if chat{"发送测试消息"}else{"开始速度对比"},&description,key,"POST",
                                if chat{"/api/lab/chat-test"}else{"/api/lab/speed-compare"},
                                self.payload(current,&fast,chat),"测试已结束。",&[]);
                        }
                    });
                });
                panel_height = ui.min_rect().height().max(240.0);
            });
        });
    }

    fn results(&self, app: &mut Studio, ui: &mut Ui, chat: bool, height: f32) {
        let key = if chat { CHAT } else { COMPARE };
        let result = app.data(key);
        card(ui, |ui| {
            ui.set_min_height(if ui.available_width() < 640.0 {
                height
            } else {
                240.0
            });
            section(ui, if chat { "对话响应" } else { "对比结果" });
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
                    draw_icon(
                        ui,
                        rect.center(),
                        18.0,
                        if chat { Icon::Wand } else { Icon::Chart },
                        p.accent,
                    );
                    hint(
                        ui,
                        if chat {
                            "暂无对话响应"
                        } else {
                            "尚未开始测试"
                        },
                    );
                });
            } else if chat {
                chat_result(app, ui, &result);
            } else {
                comparison(ui, &result);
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

fn median(samples: &[Value], key: &str, mode: &str) -> Option<f64> {
    let mut values = samples
        .iter()
        .filter(|v| v["ok"] == true && v["mode"] == mode)
        .filter_map(|v| v[key].as_f64())
        .collect::<Vec<_>>();
    if values.is_empty() {
        return None;
    }
    values.sort_unstable_by(f64::total_cmp);
    Some((values[(values.len() - 1) / 2] + values[values.len() / 2]) / 2.0)
}

fn latency_chart(ui: &mut Ui, samples: &[Value]) {
    let p = palette(ui);
    let colors = [p.accent, p.muted.gamma_multiply(0.66)];
    ui.horizontal(|ui| {
        for (i, label) in ["标准", "Fast"].iter().enumerate() {
            let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 4.0, colors[i]);
            hint(ui, label);
        }
    });
    let series = ["firstTokenMs", "latencyMs"]
        .map(|field| ["standard", "fast"].map(|mode| median(samples, field, mode)));
    let max = series
        .iter()
        .flatten()
        .filter_map(|v| *v)
        .fold(1.0, f64::max);
    let scale = 10f64.powf(max.log10().floor() - 1.0);
    let top = (max / (4.0 * scale)).ceil() * 4.0 * scale;
    let (area, hover) = ui.allocate_exact_size(vec2(ui.available_width(), 195.0), Sense::hover());
    let bounds = Rect::from_min_max(area.min + vec2(49.0, 11.0), area.max - vec2(8.0, 25.0));
    let painter = ui.painter_at(area);
    for i in 0..=4 {
        let y = bounds.bottom() - bounds.height() * i as f32 / 4.0;
        let mut x = bounds.left();
        while x < bounds.right() {
            painter.line_segment(
                [pos2(x, y), pos2((x + 2.0).min(bounds.right()), y)],
                Stroke::new(1.0_f32, p.border),
            );
            x += 6.0;
        }
        painter.text(
            pos2(bounds.left() - 6.0, y),
            Align2::RIGHT_CENTER,
            format!("{:.0}", top * i as f64 / 4.0),
            FontId::proportional(11.0),
            p.muted,
        );
    }
    let mut tip = None;
    for (i, label) in ["首字延迟", "总耗时"].into_iter().enumerate() {
        let center = bounds.left() + bounds.width() * (i as f32 + 0.5) * 0.5;
        let bar_width = (bounds.width() * 0.16).min(38.0);
        painter.text(
            pos2(center, area.bottom() - 10.0),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(12.0),
            p.muted,
        );
        for (j, value) in series[i].iter().enumerate() {
            let Some(value) = value else { continue };
            let x = center + if j == 0 { -bar_width - 2.0 } else { 2.0 };
            let height = (bounds.height() * (*value / top) as f32).max(1.0);
            let bar =
                Rect::from_min_size(pos2(x, bounds.bottom() - height), vec2(bar_width, height));
            painter.rect_filled(
                bar,
                CornerRadius {
                    nw: 3,
                    ne: 3,
                    sw: 0,
                    se: 0,
                },
                colors[j],
            );
        }
        if hover
            .hover_pos()
            .is_some_and(|point| (point.x - center).abs() < bounds.width() * 0.25)
        {
            tip = Some(format!(
                "{label}\n标准：{}\nFast：{}",
                ms(&json!(series[i][0])),
                ms(&json!(series[i][1]))
            ));
        }
    }
    if let Some(tip) = tip {
        hover.on_hover_text(tip);
    }
}

fn comparison(ui: &mut Ui, result: &Value) {
    let p = palette(ui);
    let samples = arr(&result["samples"]);
    ui.horizontal_wrapped(|ui| {
        ui.strong(short(s(result, "providerName"), 40));
        hint(ui, &time_label(s(result, "finishedAt")));
    });
    compact_metrics(
        ui,
        &[
            ("标准中位耗时", ms(&result["standardMedianMs"])),
            ("Fast 中位耗时", ms(&result["fastMedianMs"])),
            ("耗时比（标准 / Fast）", timed(&result["speedup"], "×")),
        ],
    );
    if samples
        .iter()
        .any(|v| v["ok"] == true && v["mode"] == "fast" && v["actualServiceTier"] == "default")
    {
        ui.colored_label(
            p.warn,
            "上游将部分 Fast 请求按标准档返回。本次耗时比不能证明 Fast 加速生效。",
        );
    }
    hint(
        ui,
        "HTTP 直测 · 解码速度按可见文本流的首末时间估算，单批返回时不估算。缓存比例取自上游用量。",
    );
    if samples.iter().any(|s| s["ok"] == true) {
        latency_chart(ui, samples);
    }
    ui.collapsing(format!("请求明细 · {} 次", samples.len()), |ui| {
        let weights = [1.2, 3.5, 1.35, 1.35, 0.95];
        table_header(
            ui,
            &weights,
            &["轮次", "实际模型", "首字延迟", "总耗时", "状态"],
        );
        for sample in samples {
            ui.separator();
            table_row(ui, &weights, |ui, i| match i {
                0 => cell(
                    ui,
                    &format!(
                        "{} · {}",
                        display(&sample["run"]),
                        if sample["mode"] == "fast" {
                            "Fast"
                        } else {
                            "标准"
                        }
                    ),
                ),
                1 => {
                    cell(ui, s(sample, "effectiveModel"));
                    hint(
                        ui,
                        &format!(
                            "全程 {} · 解码 {} tok/s",
                            timed(&sample["tokensPerSec"], ""),
                            timed(&sample["decodeTokensPerSec"], "")
                        ),
                    );
                    hint(
                        ui,
                        &format!(
                            "上游 {} · 缓存 {}",
                            tier(s(sample, "actualServiceTier")),
                            percent(&sample["cacheHitRatePct"])
                        ),
                    );
                }
                2 => cell(ui, &ms(&sample["firstTokenMs"])),
                3 => cell(ui, &ms(&sample["latencyMs"])),
                _ => chip(
                    ui,
                    &display(&sample["statusCode"]),
                    if sample["ok"] == true { p.good } else { p.bad },
                ),
            });
            if !s(sample, "error").is_empty() {
                ui.colored_label(p.bad, s(sample, "error"));
            }
        }
    });
    if let Some(failure) = samples.iter().find(|v| v["ok"] != true) {
        ui.colored_label(p.bad, s(failure, "error"));
    }
}
