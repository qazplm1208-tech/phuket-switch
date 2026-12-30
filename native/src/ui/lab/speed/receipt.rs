//! 只提取有界的测速证据。原回复、错误正文和提示词不进入历史，也不从中推断型号。
use super::*;
use usage::{counter, pair_label};

fn visible(raw: &str, model: bool) -> Option<String> {
    let raw = raw.trim();
    (raw.len() <= 512
        && providers::find::safe(raw, model)
        && (!model || !crate::aggregation::is_alias(raw)))
    .then(|| raw.to_owned())
}

pub(super) fn reported(raw: &str) -> Option<String> {
    if raw.len() > 128
        || !raw.starts_with(|c: char| c.is_ascii_alphabetic())
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        || raw.split(['.', '-', '_']).any(|token| {
            matches!(
                token.to_ascii_lowercase().as_str(),
                "" | "sk"
                    | "api"
                    | "key"
                    | "token"
                    | "auth"
                    | "session"
                    | "cookie"
                    | "secret"
                    | "login"
                    | "prompt"
                    | "email"
                    | "user"
                    | "private"
                    | "unknown"
                    | "undefined"
                    | "none"
                    | "null"
                    | "default"
            )
        })
    {
        return None;
    }
    visible(raw, true)
}

// 失败提示只临时持有提交时的两个等值标记，不保留型号原文、配置、账号或错误回包。
#[derive(Clone, Copy)]
pub(super) struct BaseHint {
    provider: Id,
    model: Id,
}

impl BaseHint {
    pub(super) fn local_name(self, app: &Studio) -> Option<String> {
        let providers = app.data("providers");
        let p = arr(&providers).iter().find(|p| {
            p["protocol"] == "openai-responses" && Id::new(s(p, "id")) == self.provider
        })?;
        // 只从该供应商的可选型号和默认型号中核对；目录缺项、来源变更或名称不安全就留空。
        let name = arr(&p["availableModels"])
            .iter()
            .chain([&p["model"], &p["claudeModelMap"]["defaultModel"]])
            .filter_map(Value::as_str)
            .find(|name| Id::new(*name) == self.model)?;
        if name == s(p, "id") || name == s(p, "name") {
            return None;
        }
        reported(name)
    }
}

#[derive(PartialEq, Eq, Hash)]
pub(in crate::ui::lab) struct Plan {
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) default_model: bool,
    pub(super) runs: u32,
    pub(super) limit: u32,
    pub(super) retry: bool,
    pub(super) strategy: &'static str,
    provider_id: Id,
    // 只记录本次派发允许的型号等值标记，不保存映射表，也不拿展示占位符作凭据。
    base_id: Id,
    fast_id: Id,
    fallback_id: Option<Id>,
    setup: Id,
    conditions: Id,
}

impl Plan {
    pub(in crate::ui::lab) fn new(
        p: &Value,
        global: &Value,
        selected: &str,
        runs: u32,
        limit: u32,
        input: &str,
    ) -> Self {
        let cfg = if p["codexFastConfig"].is_object() {
            &p["codexFastConfig"]
        } else {
            global
        };
        let selected = selected.trim();
        let model = [
            selected,
            s(p, "model"),
            s(&p["claudeModelMap"], "defaultModel"),
            p["availableModels"][0].as_str().unwrap_or_default(),
        ]
        .into_iter()
        .find(|name| !name.is_empty())
        .unwrap_or("gpt-6.2-astra");
        let mapping = &cfg["fastModelMap"];
        // 只用于估算提交上限。和检测端一样先还原基础型号；不把估算写入请求或收据。
        // 另绑定派发时的反查与正向映射，回执到达时不再读取可能已变化的配置。
        let reverse = |name: &str| {
            mapping
                .as_object()?
                .iter()
                .find(|(_, v)| **v == name)
                .map(|(k, _)| k.as_str())
        };
        let base = reverse(model).unwrap_or(model);
        let mapped = mapping[base]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let fast = if cfg["strategy"] == "tier_only" {
            base
        } else {
            mapped.unwrap_or(base)
        };
        let fallback = if cfg["strategy"] != "hybrid" {
            None
        } else if fast != base {
            Some(base)
        } else if mapped.is_none() {
            reverse(base).filter(|name| *name != fast)
        } else {
            None
        };
        let strategy = match s(cfg, "strategy") {
            "hybrid" => "混合策略",
            "tier_only" => "仅档位",
            "fast_suffix" => "型号映射",
            _ => "策略未记录",
        };
        let name = s(p, "name");
        // 先区分非提示词条件，避免把映射、分组或隐去的真实型号变化误说成「仅提示词不同」。
        let setup = Id::new((model, selected, cfg, &p["phuketGroupId"], &p["updatedAt"]));
        Self {
            provider: visible(name, false)
                .filter(|v| v != s(p, "id"))
                .unwrap_or_else(|| "供应商名称已隐藏".into()),
            model: visible(model, true).unwrap_or_else(|| "型号已隐藏".into()),
            default_model: selected.is_empty(),
            runs,
            limit,
            retry: fallback.is_some(),
            strategy,
            base_id: Id::new(base),
            fast_id: Id::new(fast),
            fallback_id: fallback.map(Id::new),
            provider_id: Id::new(s(p, "id")),
            // 仅用于本窗口的相等比较，不留正文、原始供应商标识或配置副本。
            setup,
            conditions: Id::new((input.trim(), setup)),
        }
    }

    // 优先与同一份条件比较；否则选择差异最少的同来源、同型号方案。平手取最新。
    // 只影响确认文字，不能用相似度决定替换哪一份。
    pub(super) fn distance(&self, prior: &Self) -> u8 {
        if self.provider_id != prior.provider_id
            || self.setup != prior.setup
            || self.provider != prior.provider
        {
            return 4;
        }
        u8::from(self.runs != prior.runs)
            + u8::from(self.limit != prior.limit)
            + u8::from(self.conditions != prior.conditions)
    }

    // 仅比较内存条件，不保留单独的提示词摘要，文字永远由固定选项组成。
    pub(super) fn difference(&self, prior: &Self) -> Option<&'static str> {
        if self == prior {
            return None;
        }
        Some(
            if self.provider_id != prior.provider_id || self.provider != prior.provider {
                "供应商不同"
            } else if self.model != prior.model {
                "型号不同"
            } else if self.default_model != prior.default_model {
                "型号选择方式不同"
            } else if self.strategy != prior.strategy || self.retry != prior.retry {
                "Fast 策略不同"
            } else if self.setup != prior.setup {
                "型号或配置不同"
            } else {
                match (
                    self.runs != prior.runs,
                    self.limit != prior.limit,
                    self.conditions != prior.conditions,
                ) {
                    (false, false, true) => "仅提示词不同",
                    (true, false, false) => "仅轮数不同",
                    (false, true, false) => "仅输出上限不同",
                    (true, true, false) => "轮数和输出上限不同",
                    _ => "多项条件不同",
                }
            },
        )
    }

    pub(super) fn base_hint(&self) -> BaseHint {
        BaseHint {
            provider: self.provider_id,
            model: self.base_id,
        }
    }

    pub(super) fn matches(&self, app: &Studio, job: &Query) -> bool {
        let providers = app.data("providers");
        let q = &job.params;
        let Some(p) = arr(&providers)
            .iter()
            .find(|p| p["id"] == q["providerId"] && p["protocol"] == "openai-responses")
        else {
            return false;
        };
        q.get("fastConfig").is_none()
            && q["runs"] == self.runs
            && q["maxOutputTokens"] == self.limit
            && !s(q, "prompt").is_empty()
            && *self
                == Self::new(
                    p,
                    &app.data("fast"),
                    s(q, "model"),
                    self.runs,
                    self.limit,
                    s(q, "prompt"),
                )
    }
}

pub(super) struct Sample {
    pub(super) ok: bool,
    pub(super) status: Option<u64>,
    pub(super) attempts: Option<u64>,
    pub(super) fallback: Option<u64>,
    pub(super) model: Option<String>,
    pub(super) reported: Option<String>,
    pub(super) requested: &'static str,
    pub(super) actual: &'static str,
    pub(super) first: Option<u64>,
    pub(super) total: Option<u64>,
    pub(super) output: Option<u64>,
    pub(super) input: Option<u64>,
    pub(super) read: Option<u64>,
    pub(super) speed: Option<f64>,
    pub(super) decode: Option<f64>,
    timeout: bool,
    pub(super) legacy: Option<f64>,
}

impl Sample {
    fn read_row(row: &Value) -> Self {
        let attempts = counter(&row["attempts"]);
        // 明确未发起时，没有响应、耗时或用量。即便旧数据自相矛盾也不呈现为上游读数。
        let row = if attempts == Some(0) {
            &Value::Null
        } else {
            row
        };
        let count = |name: &str| counter(&row[name]);
        let rate = |name: &str| row[name].as_f64().filter(|v| v.is_finite() && *v >= 0.);
        let status = count("statusCode").filter(|n| (100..=599).contains(n));
        let ok = row["ok"] == true
            && (matches!(status, Some(200..=299))
                || (attempts.is_none() && row.get("statusCode").is_none()))
            && s(row, "error").is_empty();
        let input = count("inputTokens");
        let read = count("cachedTokens").filter(|&n| input.is_some_and(|d| d > 0 && n <= d));
        let legacy = if ok && row["inputTokens"].is_null() && row["cachedTokens"].is_null() {
            rate("cacheHitRatePct").filter(|v| *v <= 100.)
        } else {
            None
        };
        Self {
            ok,
            status,
            attempts,
            fallback: count("fallbackStatus")
                .filter(|n| matches!(n, 502 | 503) && attempts == Some(2)),
            model: visible(s(row, "effectiveModel"), true),
            reported: reported(s(row, "reportedModel")),
            requested: runner::tier(s(row, "serviceTier")),
            actual: runner::tier(s(row, "actualServiceTier")),
            first: count("firstTokenMs"),
            total: count("latencyMs"),
            output: count("outputTokens"),
            input,
            read,
            speed: rate("tokensPerSec"),
            decode: rate("decodeTokensPerSec"),
            timeout: s(row, "error").contains("超时") || s(row, "error").contains("timeout"),
            legacy,
        }
    }

    pub(super) fn cache(&self) -> String {
        if let Some(n) = self.legacy {
            // 旧版百分数可能已舍入到两端，不能用它证明全无或全中。
            return format!(
                "约 {}%（旧）",
                format!("{n:.2}")
                    .trim_end_matches('0')
                    .trim_end_matches('.')
            );
        }
        pair_label(self.pair())
    }

    pub(super) fn pair(&self) -> Option<(u64, u64)> {
        self.read.zip(self.input).filter(|_| self.ok)
    }

    pub(super) fn state(&self) -> String {
        if self.attempts == Some(0) {
            return "未发送".into();
        }
        if self.ok {
            return self
                .status
                .map_or_else(|| "成功".into(), |n| format!("{n} 成功"));
        }
        if self.timeout {
            return "请求超时".into();
        }
        match self.status {
            Some(429) => "429 限流".into(),
            Some(n @ (401 | 403)) => format!("{n} 权限不足"),
            Some(n @ 200..=299) => format!("{n} 响应内失败"),
            Some(n @ 500..=599) => format!("{n} 服务异常"),
            Some(n) => format!("{n} 失败"),
            None => "未收到有效响应".into(),
        }
    }
}

pub(super) struct Problems {
    pub(super) sides: Vec<(String, Vec<String>)>,
    pub(super) help: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Rejected {
    Invalid,
    Base,
    Standard,
    Fast,
    Both,
}

pub(super) struct Receipt {
    pub(super) plan: Plan,
    pub(super) base: Option<String>,
    pub(super) finished: String,
    pub(super) rounds: Vec<[Sample; 2]>,
    pub(super) attempts: Option<u64>,
    pub(super) round: usize,
    pub(super) reveal_models: bool,
}

impl Receipt {
    pub(super) fn read(plan: Plan, result: &Value) -> std::result::Result<Self, Rejected> {
        use Rejected::Invalid;

        let n = plan.runs as usize;
        let samples = arr(&result["samples"]);
        if !(1..=10).contains(&n)
            || samples.len() != n * 2
            || result["providerId"].as_str().map(Id::new) != Some(plan.provider_id)
        {
            return Err(Invalid);
        }

        // 旧端缺项不等于错单。顶层、逐行的 model 都指基础型号，不是选择名或自报名。
        let name = |v: &Value| match v {
            Value::Null => Ok(None),
            Value::String(raw) if raw.is_empty() => Ok(None),
            Value::String(raw) => Ok(Some(Id::new(raw.as_str()))),
            _ => Err(Invalid),
        };
        if name(&result["model"])?.is_some_and(|id| id != plan.base_id) {
            return Err(Rejected::Base);
        }
        // 不按回包顺序或左右中位数拼配。重复、越界、跨供应商的收据整份拒收。
        let mut rows: Vec<[Option<Sample>; 2]> = (0..n).map(|_| [None, None]).collect();
        let mut conflict = [false; 2];
        for row in samples {
            let run = row["run"]
                .as_u64()
                .filter(|r| (1..=n as u64).contains(r))
                .ok_or(Invalid)?;
            let side = match s(row, "mode") {
                "standard" => 0,
                "fast" => 1,
                _ => return Err(Invalid),
            };
            if name(&row["model"])?.is_some_and(|id| id != plan.base_id) {
                return Err(Rejected::Base);
            }
            let sample = Sample::read_row(row);
            if sample.attempts.is_some_and(|a| a > 1 + side as u64)
                || (!row["attempts"].is_null() && sample.attempts.is_none())
            {
                return Err(Invalid);
            }
            // effectiveModel 只描述末次发出。旧回执缺次数时允许既定的两种路径，但不计算倍数。
            if sample.attempts != Some(0)
                && let Some(sent) = name(&row["effectiveModel"])?
            {
                let matches = match (side, sample.attempts, plan.fallback_id) {
                    (0, _, _) => sent == plan.base_id,
                    (1, Some(2), Some(target)) => sent == target,
                    (1, None, Some(target)) => sent == plan.fast_id || sent == target,
                    _ => sent == plan.fast_id,
                };
                conflict[side] |= !matches;
            }
            if rows[run as usize - 1][side].replace(sample).is_some() {
                return Err(Invalid);
            }
        }
        match conflict {
            [true, true] => return Err(Rejected::Both),
            [true, false] => return Err(Rejected::Standard),
            [false, true] => return Err(Rejected::Fast),
            _ => {}
        }
        let rounds = rows
            .into_iter()
            .map(|[a, b]| Some([a?, b?]))
            .collect::<Option<Vec<_>>>()
            .ok_or(Invalid)?;
        let sum: Option<u64> = rounds.iter().flatten().map(|s| s.attempts).sum();
        let count = counter(&result["attempts"]);
        if (!result["attempts"].is_null() && count.is_none())
            || count.is_some_and(|total| {
                total > n as u64 * 3
                    || sum.is_some_and(|actual| actual != total)
                    || (total == 0 && rounds.iter().flatten().any(|r| r.ok))
            })
        {
            return Err(Invalid);
        }
        let round = rounds.iter().position(|[a, b]| a.ok && b.ok).unwrap_or(0);
        let finished = chrono::DateTime::parse_from_rfc3339(s(result, "finishedAt"))
            .map(|time| {
                time.with_timezone(&chrono::Local)
                    .format("%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|_| "时间未记录".into());
        Ok(Self {
            plan,
            base: visible(s(result, "model"), true),
            finished,
            rounds,
            attempts: count.or(sum),
            round,
            reveal_models: false,
        })
    }

    pub(super) fn paired(&self) -> usize {
        self.rounds.iter().filter(|[a, b]| a.ok && b.ok).count()
    }

    pub(super) fn successes(&self, side: usize) -> usize {
        self.rounds.iter().filter(|rows| rows[side].ok).count()
    }

    pub(super) fn attempts_label(&self) -> String {
        let baseline = self.plan.runs * 2;
        let Some(actual) = self.attempts else {
            return format!("基础 {baseline} 次 · 实际次数未记录");
        };
        let mut statuses = Vec::new();
        let mut count = 0;
        for status in self.rounds.iter().filter_map(|r| r[1].fallback) {
            count += 1;
            if !statuses.contains(&status) {
                statuses.push(status);
            }
        }
        let why = statuses
            .into_iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
            .join("/");
        let extra = if count > 0 {
            format!(" · 回退 {count} 次（{why}）")
        } else if self
            .rounds
            .iter()
            .all(|r| r[1].attempts.is_some_and(|n| n < 2))
        {
            " · 无回退".into()
        } else {
            " · 回退未记录".into()
        };
        format!("基础 {baseline} 次 · 实际 {actual} 次{extra}")
    }

    // 切换轮次时仍要知道其余 Fast 样本是否真的按该档返回。
    pub(super) fn mixed_tiers(&self) -> Option<String> {
        let mut counts = Vec::new();
        for fast in self.rounds.iter().map(|r| &r[1]).filter(|s| s.ok) {
            if let Some((_, count)) = counts.iter_mut().find(|(label, _)| *label == fast.actual) {
                *count += 1;
            } else {
                counts.push((fast.actual, 1));
            }
        }
        (counts.len() > 1).then(|| {
            format!(
                "Fast 成功样本的上游档位：{}",
                counts
                    .into_iter()
                    .map(|(tier, n)| format!("{tier} {n}"))
                    .collect::<Vec<_>>()
                    .join(" · ")
            )
        })
    }

    pub(super) fn problem(&self) -> Option<Problems> {
        let mut problems = Vec::new();
        let mut throttled = false;
        let mut denied = false;
        for (i, side) in ["标准", "Fast"].iter().enumerate() {
            let mut issues = Vec::new();
            for row in self.rounds.iter().map(|r| &r[i]).filter(|r| !r.ok) {
                throttled |= row.status == Some(429);
                denied |= matches!(row.status, Some(401 | 403));
                let message = row.state();
                if !issues.contains(&message) {
                    issues.push(message);
                }
            }
            if !issues.is_empty() {
                if issues.len() > 2 {
                    issues.truncate(2);
                    issues[1].push('等');
                }
                let count = self.rounds.len() - self.successes(i);
                problems.push((format!("{side} 失败 {count} 次："), issues));
            }
        }
        if problems.is_empty() {
            return None;
        }
        let help = if denied {
            "检查授权"
        } else if throttled {
            "稍后再试"
        } else {
            "查看请求明细"
        };
        Some(Problems {
            sides: problems,
            help,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_counts_override_rounded_legacy_percent_and_do_not_reuse_failed_hits() {
        for (read, label) in [
            (0, "0%"),
            (1, "<0.01%"),
            (9_999_999, ">99.99%"),
            (10_000_000, "100%"),
            (10_000_001, "—"),
        ] {
            let mut row = json!({"statusCode":200,"ok":true,"attempts":1,"firstTokenMs":0,"inputTokens":10000000,
                "cachedTokens":read,"cacheHitRatePct":42.0,"reportedModel":"gpt-6.3-astra"});
            let s = Sample::read_row(&row);
            assert_eq!(s.cache(), label);
            assert_eq!(s.first, Some(0));
            assert_eq!(s.reported.as_deref(), Some("gpt-6.3-astra"));
            row["ok"] = json!(false);
            assert_eq!(Sample::read_row(&row).cache(), "—");
        }
        let skipped = Sample::read_row(
            &json!({"attempts":0,"ok":true,"statusCode":200,"latencyMs":0,"effectiveModel":"gpt-test"}),
        );
        assert!(
            !skipped.ok
                && skipped.total.is_none()
                && skipped.model.is_none()
                && skipped.status.is_none()
        );
        let no_headers =
            Sample::read_row(&json!({"attempts":1,"ok":true,"inputTokens":100,"cachedTokens":75}));
        assert!(!no_headers.ok && no_headers.cache() == "—");
        let timeout = Sample::read_row(
            &json!({"attempts":2,"fallbackStatus":503,"statusCode":503,"ok":false,"error":"请求超时。"}),
        );
        assert_eq!(timeout.state(), "请求超时");
        assert_eq!((timeout.status, timeout.fallback), (Some(503), Some(503)));
        for raw in [
            "https://example.invalid",
            "链接/路径",
            "bearer-test",
            "sk-synthetic",
            "fake-account-123",
            "foo@bar.invalid",
        ] {
            assert!(reported(raw).is_none());
        }
    }

    #[test]
    fn reverse_mapping_uses_the_submission_choice_and_only_real_hybrid_fallback_has_an_extra_cost()
    {
        let p = json!({"id":"a","name":"示例","model":"gpt-base","codexFastConfig":{
            "strategy":"hybrid","fastModelMap":{"gpt-base":"gpt-base-fast"}}});
        let cfg = crate::db::fast_defaults();
        let choose = |p: &Value, m: &str, limit| Plan::new(p, &cfg, m, 3, limit, "合成提示");
        let request = choose(&p, "gpt-base-fast", 384);
        assert_eq!(request.model, "gpt-base-fast");
        assert!(request.retry);
        assert!(request != choose(&p, "gpt-base-fast", 385));
        assert!(!choose(&p, "gpt-unmapped", 384).retry);
        let mut p = p;
        p["codexFastConfig"]["strategy"] = json!("fast_suffix");
        assert!(!choose(&p, "gpt-base", 384).retry);
        p["codexFastConfig"]["strategy"] = json!("hybrid");
        p["codexFastConfig"]["fastModelMap"]["gpt-base"] = json!("gpt-base");
        assert!(!choose(&p, "", 384).retry);
    }

    #[test]
    fn configured_default_and_hybrid_fallback_match_the_last_actual_send() {
        let p = json!({"id":"demo","model":"gpt-fast","codexFastConfig":{
            "strategy":"hybrid","fastModelMap":{"gpt-real":"gpt-fast","gpt-second":"gpt-fast"}}});
        let global = json!({"strategy":"tier_only","fastModelMap":{"gpt-other":"gpt-fast"}});
        let plan = || Plan::new(&p, &global, "", 1, 384, "示例");
        let valid = json!({"providerId":"demo","model":"gpt-real","attempts":3,"samples":[
            {"mode":"fast","run":1,"model":"gpt-real","effectiveModel":"gpt-real","attempts":2,"fallbackStatus":502,"statusCode":502,"ok":false,"error":"超时"},
            {"mode":"standard","run":1,"model":"gpt-real","effectiveModel":"gpt-real","attempts":1,"statusCode":200,"ok":true}
        ]});
        let receipt = Receipt::read(plan(), &valid).unwrap();
        assert!(receipt.plan.default_model && receipt.plan.retry);
        assert_eq!(receipt.base.as_deref(), Some("gpt-real"));
        assert_eq!(receipt.rounds[0][1].state(), "请求超时");
        assert_eq!(receipt.rounds[0][1].fallback, Some(502));
        let mut bad = valid.clone();
        bad["samples"][0]["effectiveModel"] = json!("gpt-fast");
        assert!(matches!(Receipt::read(plan(), &bad), Err(Rejected::Fast)));
        let mut wrong = valid.clone();
        wrong["samples"][0]["model"] = json!("gpt-second");
        assert!(matches!(Receipt::read(plan(), &wrong), Err(Rejected::Base)));
        let mut no_send = valid;
        no_send["samples"][0] = json!({"mode":"fast","run":1,"model":"gpt-real","attempts":0,"ok":true,"statusCode":200,"effectiveModel":"gpt-discarded"});
        no_send["attempts"] = json!(1);
        let row = Receipt::read(plan(), &no_send).unwrap();
        assert_eq!(row.rounds[0][1].state(), "未发送");
        assert!(row.rounds[0][1].model.is_none());
    }
}
