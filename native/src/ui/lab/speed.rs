//! 对比实验的确认、在途任务和两份只读收据。编辑或查看历史都不发起请求。
use super::*;

mod panel;
mod receipt;
pub(super) use receipt::Plan;
use receipt::Receipt;

pub(in crate::ui) const KEY: &str = "测速.对比";
const PATH: &str = "/api/lab/speed-compare";

#[derive(Clone, Copy)]
enum PriorTest {
    History,
    Unconfirmed,
    Submitted,
}

#[derive(Clone, Copy)]
enum AccountNotice {
    // 认证缓存重读期间只保留等值标记和操作阶段，不延长旧结果或输入的寿命。
    Checking(Id, PriorTest),
    Switched(PriorTest),
    SignedOut(PriorTest),
}

impl AccountNotice {
    fn resolve(prior: Id, test: PriorTest, auth: &Value, current: Option<Id>) -> Option<Self> {
        if auth.is_null() {
            Some(Self::Checking(prior, test))
        } else if auth["authenticated"] == false {
            Some(Self::SignedOut(test))
        } else if current.is_some_and(|id| id != prior) {
            Some(Self::Switched(test))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy)]
struct FailureNotice {
    text: &'static str,
    advice: &'static str,
    mapping: Option<receipt::BaseHint>,
}

#[derive(Default)]
pub(super) struct History {
    owner: Option<u64>,
    account: Option<Id>,
    notice: Option<AccountNotice>,
    // 连续换号时只记住不能再断言“从未测试”，不保留此前的账户、操作阶段或条件。
    detached: bool,
    draft: Option<Plan>,
    pending: Option<(u64, Plan)>,
    receipts: Vec<Receipt>,
    selected: usize,
    current: Option<Id>,
    differences: [Option<&'static str>; 2],
    failure: Option<FailureNotice>,
    confirm_clear: bool,
}

impl History {
    fn leaving(
        &self,
        confirming: bool,
        auth: &Value,
        current: Option<Id>,
    ) -> Option<AccountNotice> {
        let (prior, test) = if let Some(AccountNotice::Checking(prior, test)) = self.notice {
            (prior, test)
        } else {
            let prior = self.account?;
            let test = if self.pending.is_some() {
                PriorTest::Submitted
            } else if confirming && self.draft.is_some() {
                PriorTest::Unconfirmed
            } else if !self.receipts.is_empty() || self.failure.is_some() {
                PriorTest::History
            } else {
                return None;
            };
            (prior, test)
        };
        AccountNotice::resolve(prior, test, auth, current)
    }

    fn observe(&mut self, plan: &Plan) {
        for (delta, result) in self.differences.iter_mut().zip(&self.receipts) {
            *delta = plan.difference(&result.plan);
        }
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

    fn confirmation(&self, ui: &Ui, plan: &Plan) -> String {
        // 名称复用控件的首尾省略。只缩短可见文字，提交与替换仍核对完整条件。
        let caption = |p: &Plan| {
            let text = |name: &str, space| {
                connection::Source::plain(name)
                    .layout(ui, space, FontId::proportional(14.), palette(ui).text)
                    .text()
                    .to_owned()
            };
            let default = if p.default_model {
                "默认模型 · "
            } else {
                ""
            };
            format!(
                "{} · {default}{}",
                text(&p.provider, 128.),
                text(&p.model, if p.default_model { 155. } else { 226. })
            )
        };
        let count = plan.runs * 2;
        let mut body = format!(
            "本次：{}\n{} 轮 · 每轮标准 → Fast · {} · 每次上限 {} 词元\n基础 {count} 次",
            caption(plan),
            plan.runs,
            plan.strategy,
            plan.limit
        );
        if plan.retry {
            body.push_str(&format!(
                "，最多另加 {} 次（上限 {} 次）",
                plan.runs,
                count + plan.runs
            ));
        }
        body.push_str("，测试可能计费。\n");
        if plan.retry {
            body.push_str("Fast 遇到 502 或 503，每轮最多再发 1 次。\n");
        }
        body.push_str("以上为请求尝试次数，不是连接数或扣费笔数。\n\n");
        if let Some((reference, baseline)) = self
            .receipts
            .iter()
            .enumerate()
            .min_by_key(|(_, r)| plan.distance(&r.plan))
        {
            let position = if reference == 0 {
                "最新"
            } else {
                "上一份"
            };
            if baseline.plan != *plan
                && matches!(self.receipts.as_slice(), [a, b] if a.plan != b.plan)
            {
                body.push_str("第三种条件 · ");
            }
            if let Some(change) = plan.difference(&baseline.plan) {
                body.push_str(&format!("与「{position}」相比，{change}。\n"));
            } else {
                body.push_str(&format!("与「{position}」条件一致。\n"));
            }
        }
        if let Some(index) = self.replacement(plan) {
            let prior = &self.receipts[index];
            let position = if index == 0 { "最新" } else { "上一份" };
            let old = &prior.plan;
            body.push_str(&format!(
                "收到新结果后，将替换「{position}」 · {}\n原有：{}\n{} 轮 · 上限 {} 词元 · {}\n\n",
                prior.finished,
                caption(old),
                old.runs,
                old.limit,
                old.strategy
            ));
            body.push_str(
                "即使全部请求失败，有效回执也会占一份并替换。\n没有有效回执，原有两份都保留。",
            );
        } else {
            body.push_str(
                "最多保留两份，未收到有效回执不新增结果。\n即使全部请求失败，有效回执也会占一份。",
            );
        }
        body
    }

    fn clear_results(&mut self) {
        self.notice = None;
        self.detached = false;
        self.confirm_clear = false;
        self.receipts.clear();
        self.differences = [None; 2];
        self.selected = 0;
        self.failure = None;
    }
}

// 沿用原生确认框及其取消、确认行为。逐行只改变字重和色彩，不丢弃任何确认文字。
pub(in crate::ui) fn confirmation_text(ui: &mut Ui, text: &str) {
    let p = palette(ui);
    let mut job = egui::text::LayoutJob::default();
    for line in text.split_inclusive('\n') {
        let (font, color) = if line.starts_with("收到新结果后") {
            (heading(13.8), p.warn)
        } else if line.starts_with("本次：")
            || line.starts_with("第三种条件")
            || line.starts_with("即使全部请求失败")
        {
            (heading(13.8), p.text)
        } else if line.starts_with("以上为") || line.starts_with("没有有效回执") {
            (FontId::proportional(12.5), p.secondary())
        } else {
            (FontId::proportional(13.5), p.text)
        };
        let mut style = egui::TextFormat::simple(font, color);
        style.line_height = Some(if line == "\n" { 10. } else { 20. });
        job.append(line, 0., style);
    }
    ui.add(Label::new(job).wrap().selectable(false));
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
        let history = &mut app.lab.speed;
        history.confirm_clear = false;
        let description = history.confirmation(ui, &plan);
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
        ui.ctx().request_discard("确认前隐藏测速输入区");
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
        app.lab.speed.notice = None;
        app.lab.speed.detached = false;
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
    // 核对型号所需的标量也要经过隐私筛选；不能把伪造的对象静默删成“旧端缺项”。
    let valid_name = |value: &Value| {
        value.is_null()
            || value.as_str().is_some_and(|raw| {
                raw.is_empty() || (raw.len() <= 1024 && providers::find::safe(raw, true))
            })
    };
    let provider = body["providerId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(invalid)?
        .to_owned();
    if !valid_name(&body["model"]) {
        return Err(invalid());
    }
    let rows = body["samples"]
        .as_array_mut()
        .filter(|rows| rows.len() <= 20)
        .ok_or_else(invalid)?;
    for row in rows {
        if !row.is_object()
            || row.get("providerId").is_some_and(|id| id != &provider)
            || !valid_name(&row["model"])
            || !valid_name(&row["effectiveModel"])
        {
            return Err(invalid());
        }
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
                if field == "reportedModel" {
                    return value.as_str().and_then(receipt::reported).is_some();
                }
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
                            | "model"
                            | "effectiveModel"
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
    if app.lab.speed.owner != usage::owner(&app.data("auth")) {
        // 同一帧先收到身份、再收到旧测速回执时，也要在丢弃在途标志前完成隔离。
        guard(app);
        return;
    }
    let Some((generation, plan)) = app.lab.speed.pending.take() else {
        return;
    };
    if generation != reply.generation || reply.path != PATH || app.hidden || app.quit {
        return;
    }
    let history = &mut app.lab.speed;
    // 普通缓存和成功提示都不接触整份回包，尤其是 previewText 和失败原文。
    use receipt::Rejected;
    let base = plan.base_hint();
    let result = reply
        .done
        .map_err(|_| Rejected::Invalid)
        .and_then(|body| Receipt::read(plan, &body));
    match result {
        Ok(receipt) => history.save(receipt),
        Err(reason) => {
            // 编辑、打开确认框或取消都不是一次新提交。提示只指向已派发的计划。
            let (text, advice) = match reason {
                Rejected::Base => (
                    "上次提交未收录：基础型号不符。",
                    "请核对上次提交所用供应商的 Fast 型号映射。",
                ),
                Rejected::Standard => (
                    "上次提交未收录：标准档发出型号不符。",
                    "请核对上次提交所用供应商标准档对应的基础型号。",
                ),
                Rejected::Fast => (
                    "上次提交未收录：Fast 发出型号不符。",
                    "请核对上次提交所用供应商的 Fast 型号映射和回退设置。",
                ),
                Rejected::Both => (
                    "上次提交未收录：两档发出型号均不符。",
                    "请核对上次提交所用供应商的基础型号和 Fast 型号映射。",
                ),
                Rejected::Invalid if !history.receipts.is_empty() => (
                    "上次提交未收录：没有可核对的回执。",
                    "已有结果不变，实际次数未记录。请检查上次提交所用的供应商配置。",
                ),
                Rejected::Invalid => (
                    "上次提交未收录：没有可核对的回执。",
                    "实际次数未记录。请检查上次提交所用的供应商配置。",
                ),
            };
            history.failure = Some(FailureNotice {
                text,
                advice,
                mapping: (reason == Rejected::Base && history.receipts.is_empty()).then_some(base),
            });
        }
    }
}

pub(in crate::ui) fn guard(app: &mut Studio) {
    if app.lab.speed.current.is_none()
        && app.lab.speed.notice.is_none()
        && !app.lab.speed.detached
        && app.page != Page::Lab
    {
        return;
    }
    let auth = app.data("auth");
    let owner = usage::owner(&auth);
    let reset = app.hidden
        || app.quit
        || app.lab.speed.owner != owner
        || matches!(app.lab.speed.notice, Some(AccountNotice::Checking(..))) && !auth.is_null();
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
        // 原隔离键还含用户名、邮箱，资料变化不等于换号。提示只认两个已认证的正整数编号。
        let account = auth["account"]["id"]
            .as_i64()
            .filter(|&id| owner.is_some() && id > 0)
            .map(Id::new);
        let notice = if app.hidden || app.quit {
            None
        } else {
            app.lab.speed.leaving(confirming, &auth, account)
        };
        // 打开确认框不算提交。换号同时丢弃确认框与旧收据时，以真实的作业或收据为准。
        let history = &app.lab.speed;
        let had_work =
            history.pending.is_some() || !history.receipts.is_empty() || history.failure.is_some();
        let detached =
            !app.hidden && !app.quit && (history.detached || notice.is_some() && had_work);
        // 原任务的忙碌标志保留到回执到达，避免切回来时并发再测。旧回执不再有接收人。
        app.lab.speed = History {
            owner,
            account,
            notice,
            detached,
            ..History::default()
        };
        app.lab.compare = runner::Form::default();
    } else if !visible || !confirming {
        app.lab.speed.draft = None;
    }
}

pub(super) fn results(app: &mut Studio, ui: &mut Ui, height: f32) {
    let busy = app.busy(KEY);
    let expected = app
        .lab
        .speed
        .failure
        .and_then(|notice| notice.mapping)
        .and_then(|base| base.local_name(app));
    panel::show(&mut app.lab.speed, ui, height, busy, expected.as_deref());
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
        let prompt_only = new(&provider, "gpt-sample", 1, 384, "另一个短题", &cfg);
        assert_eq!(latest.difference(&prompt_only), Some("仅提示词不同"));
        assert_eq!(latest.distance(&prompt_only), 1);
        assert_eq!(
            latest.difference(&new(&provider, "gpt-sample", 1, 384, " 短题 ", &cfg)),
            None
        );
        assert_eq!(
            latest.difference(&new(&provider, "gpt-sample", 1, 420, "短题", &cfg)),
            Some("仅输出上限不同")
        );
        let two_edits = new(&provider, "gpt-sample", 3, 384, "另一个短题", &cfg);
        assert_eq!(latest.distance(&two_edits), 2);
        assert_ne!(latest.difference(&two_edits), Some("仅提示词不同"));
        assert_ne!(
            latest.difference(&new(&provider, "gpt-sample", 1, 384, "短题", &mapped)),
            Some("仅提示词不同")
        );
        let mut custom = provider.clone();
        custom["codexFastConfig"] = strategy;
        assert!(
            new(&custom, "gpt-sample", 1, 384, "短题", &cfg)
                == new(&custom, "gpt-sample", 1, 384, "短题", &mapped)
        );
    }
}
