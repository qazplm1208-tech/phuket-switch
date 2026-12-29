//! 对比实验的确认、在途任务和两份只读收据。编辑或查看历史都不发起请求。
use super::*;

mod panel;
mod receipt;
pub(super) use receipt::Plan;
use receipt::Receipt;

pub(in crate::ui) const KEY: &str = "测速.对比";
const PATH: &str = "/api/lab/speed-compare";

#[derive(Default)]
pub(super) struct History {
    owner: Option<u64>,
    draft: Option<Plan>,
    pending: Option<(u64, Plan)>,
    receipts: Vec<Receipt>,
    selected: usize,
    current: Option<Id>,
    failure: Option<&'static str>,
    confirm_clear: bool,
}

impl History {
    fn observe(&mut self, plan: &Plan) {
        let id = Id::new(plan);
        if self.current.replace(id) != Some(id) {
            self.confirm_clear = false;
            if let Some(i) = self.receipts.iter().position(|r| r.plan == *plan) {
                self.selected = i;
            }
        }
    }

    // 提交前的提示与收到有效收据后的替换共用同一规则，不按选中位置或显示名判断。
    fn replacement(&self, plan: &Plan) -> Option<usize> {
        let [latest, previous] = self.receipts.as_slice() else {
            return None;
        };
        Some(if latest.plan == *plan && previous.plan != *plan {
            0 // 同计划复测，保留另一份不同的基准。
        } else {
            1 // 新计划、重测上一份、连续同计划：保留最新一份。
        })
    }

    fn save(&mut self, receipt: Receipt) {
        if let Some(index) = self.replacement(&receipt.plan) {
            self.receipts.remove(index);
        }
        self.receipts.insert(0, receipt);
        self.selected = 0;
        self.failure = None;
        self.confirm_clear = false;
    }

    fn clear_results(&mut self) {
        self.confirm_clear = false;
        self.receipts.clear();
        self.selected = 0;
        self.failure = None;
    }
}

pub(super) fn controls(
    app: &mut Studio,
    ui: &mut Ui,
    plan: Plan,
    valid: bool,
    params: impl FnOnce() -> Value,
) {
    app.lab.speed.observe(&plan);
    let count = plan.runs * 2;
    let fallback = if plan.retry {
        "混合策略下，每轮 Fast 遇到 502 或 503 最多再发 1 次。"
    } else {
        ""
    };
    let extra = if plan.retry {
        format!(" · 混合最多加 {} 次", plan.runs)
    } else {
        String::new()
    };
    ui.label(
        RichText::new(format!("基础 {count} 次{extra} · 可能计费"))
            .size(12.5)
            .color(palette(ui).muted),
    )
    .on_hover_text(format!("每轮先标准、再 Fast。{fallback}"));
    if ui
        .add_enabled_ui(valid, |ui| primary(ui, "开始对比（标准 vs Fast）"))
        .inner
        .clicked()
    {
        let model = if plan.default_model {
            "默认模型 · "
        } else {
            ""
        };
        let mut description = format!(
            "「{}」 · {model}{}\n{} 轮，每轮先标准、再 Fast，基础 {count} 次，每次最多输出 {} 个词元。{fallback}测试可能计费。",
            short(&plan.provider, 48),
            plan.model,
            plan.runs,
            plan.limit
        );
        let history = &mut app.lab.speed;
        history.confirm_clear = false;
        if let Some(index) = history.replacement(&plan) {
            let prior = &history.receipts[index];
            let position = if index == 0 { "最新" } else { "上一份" };
            let old = &prior.plan;
            let default = if old.default_model {
                "默认模型 · "
            } else {
                ""
            };
            description.push_str(&format!(
                "\n\n收到新结果后，将替换「{position}」：{} · {default}{}\n{} 轮 · 上限 {} 词元 · {} · {}",
                short(&old.provider,48),old.model,old.runs,old.limit,old.strategy,prior.finished
            ));
        }
        history.draft = Some(plan);
        app.confirm(
            "开始速度对比",
            &description,
            KEY,
            "POST",
            PATH,
            params(),
            "",
            &[],
        );
    }
}

// 仅在确认弹窗真正派发时绑定世代；弹窗打开期间配置已变化则作废，不替用户重发。
pub(in crate::ui) fn begin(app: &mut Studio, job: &Query) -> bool {
    let draft = app.lab.speed.draft.take();
    if job.method == "POST"
        && job.path == PATH
        && !app.hidden
        && !app.quit
        && app.page == Page::Lab
        && app.tab == 1
        && app.lab.speed.owner == usage::owner(&app.data("auth"))
        && let Some(plan) = draft.filter(|p| p.matches(app, job))
    {
        app.lab.speed.pending = Some((job.generation, plan));
        app.lab.speed.failure = None;
        return true;
    }
    app.warn("测试条件已变化，未提交。请重新检查参数。");
    false
}

// 窗口隐藏时回执可能在消息队列等待。先去掉所有自由文本，连临时排队也不保留回答。
pub(in crate::ui) fn metrics_only(result: crate::Result<Value>) -> crate::Result<Value> {
    let invalid = || crate::Error::bad("测速收据不可用。");
    let mut body = result.map_err(|_| invalid())?;
    let fields = body.as_object_mut().ok_or_else(invalid)?;
    fields.retain(|k, _| {
        matches!(
            k.as_str(),
            "providerId" | "model" | "finishedAt" | "samples" | "attempts"
        )
    });
    let rows = body["samples"]
        .as_array_mut()
        .filter(|rows| rows.len() <= 20)
        .ok_or_else(invalid)?;
    for row in rows {
        let error = s(row, "error");
        if !row["error"].is_null() && row["error"] != "" {
            row["error"] = if error.contains("超时") || error.contains("timeout") {
                json!("超时")
            } else {
                json!("失败")
            };
        }
        row.as_object_mut()
            .ok_or_else(invalid)?
            .retain(|field, value| {
                !value.is_array()
                    && !value.is_object()
                    && matches!(
                        field.as_str(),
                        "run"
                            | "mode"
                            | "ok"
                            | "statusCode"
                            | "error"
                            | "attempts"
                            | "fallbackStatus"
                            | "effectiveModel"
                            | "reportedModel"
                            | "serviceTier"
                            | "actualServiceTier"
                            | "firstTokenMs"
                            | "latencyMs"
                            | "outputTokens"
                            | "inputTokens"
                            | "cachedTokens"
                            | "cacheHitRatePct"
                            | "tokensPerSec"
                            | "decodeTokensPerSec"
                    )
            });
    }
    Ok(body)
}

pub(in crate::ui) fn receive(app: &mut Studio, reply: Reply) {
    if !app
        .cache
        .get(KEY)
        .is_some_and(|cache| cache.busy && cache.generation == reply.generation)
    {
        return;
    }
    app.cache.remove(KEY);
    let Some((generation, plan)) = app.lab.speed.pending.take() else {
        return;
    };
    if generation != reply.generation
        || reply.path != PATH
        || app.hidden
        || app.quit
        || app.lab.speed.owner != usage::owner(&app.data("auth"))
    {
        return;
    }
    let history = &mut app.lab.speed;
    // 普通缓存和成功提示都不接触整份回包，尤其是 previewText 和失败原文。
    match reply.done.ok().and_then(|body| Receipt::read(plan, &body)) {
        Some(receipt) => history.save(receipt),
        None => {
            history.failure = Some("本次没有可核对的收据，实际次数未记录。请先检查供应商配置。")
        }
    }
}

pub(in crate::ui) fn guard(app: &mut Studio) {
    if app.lab.speed.current.is_none() && app.page != Page::Lab {
        return;
    }
    let owner = usage::owner(&app.data("auth"));
    let reset = app.hidden || app.quit || app.lab.speed.owner != owner;
    let visible = !reset && app.page == Page::Lab && app.tab == 1;
    let confirming = app
        .modal
        .as_ref()
        .is_some_and(|dialog| dialog.query.key == KEY);
    if !visible
        || app.modal.is_some()
        || app.search.is_some()
        || app.exit_confirm
        || app.tutorial
        || app.feedback_box.visible
        || app.appearance.is_open()
        || app
            .ctx
            .input(|i| !i.focused || i.key_pressed(egui::Key::Escape))
    {
        app.lab.speed.confirm_clear = false;
    }
    if !visible {
        if confirming {
            app.modal = None;
        }
        app.lab.compare.clear_input(&app.ctx);
    }
    if reset {
        // 原任务的忙碌标志保留到回执到达，避免切回来时并发再测。旧回执不再有接收人。
        app.lab.speed = History {
            owner,
            ..History::default()
        };
        app.lab.compare = runner::Form::default();
    } else if !visible || !confirming {
        app.lab.speed.draft = None;
    }
}

pub(super) fn results(app: &mut Studio, ui: &mut Ui, height: f32) {
    let busy = app.busy(KEY);
    panel::show(&mut app.lab.speed, ui, height, busy);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_uses_the_entire_measured_plan_not_a_display_label() {
        let cfg = crate::db::fast_defaults();
        let provider =
            json!({"id":"source-a","name":"同名","model":"gpt-sample","phuketGroupId":11});
        let other = json!({"id":"source-b","name":"同名","model":"gpt-sample","phuketGroupId":11});
        let new = |p: &Value, model: &str, runs, limit, prompt: &str, policy: &Value| {
            Plan::new(p, policy, model, runs, limit, prompt)
        };
        let mut h = History::default();
        let receipt = |p: &Value| {
            let plan = new(p, "gpt-sample", 1, 384, "短题", &cfg);
            let res = json!({"providerId":p["id"],"samples":[
                {"mode":"standard","run":1,"attempts":1,"statusCode":200,"ok":true},
                {"mode":"fast","run":1,"attempts":1,"statusCode":200,"ok":true}
            ]});
            Receipt::read(plan, &res).unwrap()
        };
        h.save(receipt(&other));
        h.save(receipt(&provider));
        let latest = new(&provider, "gpt-sample", 1, 384, "短题", &cfg);
        assert_eq!(h.replacement(&latest), Some(0));
        let mut strategy = cfg.clone();
        strategy["strategy"] = json!("hybrid");
        let mut mapped = cfg.clone();
        mapped["fastModelMap"]["gpt-sample"] = json!("gpt-sample-fast");
        for different in [
            new(&other, "gpt-sample", 1, 384, "短题", &cfg),
            new(&provider, "", 1, 384, "短题", &cfg),
            new(&provider, "gpt-sample", 2, 384, "短题", &cfg),
            new(&provider, "gpt-sample", 1, 385, "短题", &cfg),
            new(&provider, "gpt-sample", 1, 384, "另一个短题", &cfg),
            new(&provider, "gpt-sample", 1, 384, "短题", &strategy),
            new(&provider, "gpt-sample", 1, 384, "短题", &mapped),
        ] {
            assert_eq!(h.replacement(&different), Some(1));
        }
        let mut custom = provider.clone();
        custom["codexFastConfig"] = strategy;
        assert!(
            new(&custom, "gpt-sample", 1, 384, "短题", &cfg)
                == new(&custom, "gpt-sample", 1, 384, "短题", &mapped)
        );
    }
}
