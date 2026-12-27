//! 无后台常驻会话。每个确认编号只对应一组已校验的原始操作，取出后立即失效。
use super::{
    catalog,
    config::{self, Target},
    privacy::Secrets,
    wire::{Call, Session},
    *,
};
use sha2::{Digest, Sha256};
use std::time::Duration;

const EXPIRY: Duration = Duration::from_secs(120);
const MAX_PENDING: usize = 8;
const MAX_ROUNDS: usize = 8;
const WALL_TIME: Duration = Duration::from_secs(180);

pub(super) struct Pending {
    pub(super) expires: Instant,
    fingerprint: [u8; 32],
    next: Next,
    flow: Flow,
}

enum Next {
    Bind {
        group: i64,
        mode: String,
        messages: Vec<Value>,
    },
    Tools {
        calls: Vec<Call>,
        last_text: String,
    },
}

struct Flow {
    progress: Progress,
    session: Option<Session>,
    round: usize,
    started: Instant,
    input: Option<u64>,
    output: Option<u64>,
}

fn fingerprint(core: &Core, target: &Target) -> Result<[u8; 32]> {
    let cfg = core.db.get("aiAssistant")?;
    let session = core.db.get("phuketSession")?;
    let mut hash = Sha256::new();
    serde_json::to_writer(
        &mut hash,
        &(
            &cfg,
            &target.view,
            &target.key,
            &session["account"]["id"],
            &session["token"],
        ),
    )?;
    Ok(hash.finalize().into())
}

fn expired() -> Error {
    Error::conflict("这次操作已取消、已确认或已过期，请重新发起。")
}

impl Flow {
    fn new() -> Self {
        Self {
            progress: Progress::default(),
            session: None,
            round: 0,
            started: Instant::now(),
            input: None,
            output: None,
        }
    }

    fn response(
        &self,
        core: &Core,
        target: &Target,
        reply: &str,
        code: Option<&str>,
    ) -> Result<Value> {
        let mut value = json!({"reply":reply,"steps":self.progress.steps,"changed":self.progress.changed,
            "refreshTopics":self.progress.topics,"modelUsed":target.view["model"],"sourceLabel":target.view["sourceLabel"],
            "rescueSuggested":code.is_some()});
        if self.input.is_some() || self.output.is_some() {
            value["usage"] = json!({"inputTokens":self.input,"outputTokens":self.output});
        }
        if let Some(code) = code {
            value["errorCode"] = json!(code);
        }
        let mut secrets = Secrets::collect(core)?;
        secrets.add(&target.key);
        Ok(secrets.clean(value))
    }

    fn pause(
        self,
        core: &Core,
        target: &Target,
        next: Next,
        reply: &str,
        preview: String,
    ) -> Result<Value> {
        if preview.encode_utf16().count() > 4096 {
            return self.response(
                core,
                target,
                "本次变更过多，请拆成几项后重新发送。未执行本轮变更。",
                None,
            );
        }
        let mut value = self.response(core, target, reply, None)?;
        let state = &core.assistant.0;
        let key = id();
        let now = Instant::now();
        let pending = Pending {
            expires: now + EXPIRY,
            fingerprint: fingerprint(core, target)?,
            next,
            flow: self,
        };
        {
            let mut map = state.pending.lock();
            map.retain(|_, p| p.expires > now);
            if map.len() >= MAX_PENDING {
                return Err(Error::conflict(
                    "待确认的请求过多，请先处理已有的配置预览。",
                ));
            }
            map.insert(key.clone(), pending);
        }
        value["approval"] = json!({"id":key,"preview":preview});
        let weak = Arc::downgrade(state);
        let stop = core.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {_ = stop.cancelled()=>{}, _ = tokio::time::sleep(EXPIRY)=>{}}
            if let Some(state) = weak.upgrade() {
                state.pending.lock().remove(&key);
            }
        });
        Ok(value)
    }

    fn failed(&self, core: &Core, target: &Target, e: Error) -> Result<Value> {
        let advice = if e.code == "INSUFFICIENT_BALANCE" {
            "当前分组余额或额度不足，可切换其他模型，或直接使用「离线救急工具箱」。"
        } else {
            "可在「离线救急工具箱」检查代理、网络与 DNS，或切换其他可用模型。"
        };
        self.response(
            core,
            target,
            &format!("模型调用失败：{}\n\n{advice}", e.message),
            Some(&e.code),
        )
    }

    async fn execute(&mut self, core: &Core, calls: Vec<Call>) -> Result<()> {
        let mut outputs = Vec::new();
        for item in calls {
            if core.shutdown.is_cancelled() {
                return Err(Error::new(499, "CANCELLED", "已取消助手操作。"));
            }
            if self.started.elapsed() >= WALL_TIME {
                return Err(time_error());
            }
            let start = Instant::now();
            let spec = catalog::tool(&item.name);
            let label = spec.map(|t| t.label).unwrap_or("不支持的工具");
            let mut secrets = Secrets::collect(core)?;
            secrets.add(s(&item.args, "apiKey"));
            let before = self.progress.mutations;
            let result = match spec {
                Some(_) => {
                    tools::execute(
                        core,
                        &item.name,
                        &item.args,
                        item.review.as_ref(),
                        &mut self.progress,
                    )
                    .await
                }
                None => Err(Error::bad("不能调用未公开的工具。")),
            };
            let fresh = Secrets::collect(core)?;
            let changed = self.progress.mutations > before;
            let (summary, ok, data) = match result {
                Ok((out, note)) => (note, true, json!({"ok":true,"result":out})),
                Err(e) => {
                    let msg = if changed {
                        format!("前面部分操作已生效，后续步骤失败：{}", e.message)
                    } else {
                        e.message
                    };
                    (
                        msg.clone(),
                        false,
                        json!({"ok":false,"error":msg,"partial":changed}),
                    )
                }
            };
            let summary = fresh.text(&secrets.text(&summary));
            self.progress
                .record(&item.name, label, &summary, ok, changed, start);
            let clean = fresh.clean(secrets.clean(data));
            let clean = if clean.to_string().len() > 512 * 1024 {
                json!({"ok":ok,"summary":summary,"notice":"结果过长，已省略明细，请缩小查询范围。"})
            } else {
                clean
            };
            outputs.push((item, clean));
        }
        self.session.as_mut().ok_or_else(expired)?.results(outputs);
        Ok(())
    }

    async fn run(
        mut self,
        core: &Core,
        target: Target,
        mut approved: Option<(Vec<Call>, String)>,
    ) -> Result<Value> {
        loop {
            if let Some((calls, last)) = approved.take() {
                if let Err(e) = self.execute(core, calls).await {
                    return self.failed(core, &target, e);
                }
                if self.round >= MAX_ROUNDS {
                    let message = if last.trim().is_empty() {
                        format!(
                            "已处理 {} 个步骤，达到单次对话的 8 轮上限。可查看执行结果后继续。",
                            self.progress.steps.len()
                        )
                    } else {
                        last
                    };
                    return self.response(core, &target, &message, None);
                }
            }
            let Some(remaining) = WALL_TIME.checked_sub(self.started.elapsed()) else {
                return self.failed(core, &target, time_error());
            };
            let session = self.session.as_mut().ok_or_else(expired)?;
            let result = tokio::select! {
                _=core.shutdown.cancelled()=>Err(Error::new(499,"CANCELLED","助手操作已取消。")),
                result=tokio::time::timeout(remaining,session.turn(core,&target,self.round==0))=>result.unwrap_or_else(|_|Err(time_error()))
            };
            let mut turn = match result {
                Ok(turn) => turn,
                Err(e) => return self.failed(core, &target, e),
            };
            self.round += 1;
            if let Some(n) = turn.input {
                self.input = Some(self.input.unwrap_or_default().saturating_add(n));
            }
            if let Some(n) = turn.output {
                self.output = Some(self.output.unwrap_or_default().saturating_add(n));
            }
            if turn.calls.is_empty() {
                return self.response(core, &target, turn.text.trim(), None);
            }
            let mut secrets = Secrets::collect(core)?;
            for c in &turn.calls {
                secrets.add(s(&c.args, "apiKey"));
            }
            let mut changes = Vec::new();
            for c in &mut turn.calls {
                let Some(spec) = catalog::tool(&c.name) else {
                    continue;
                };
                if spec.read_only || spec.validate(&c.args).is_err() {
                    continue;
                }
                if c.name == "configure_cross_protocol_routes"
                    && let Some(source) = c.args["autoPopulate"].as_str()
                {
                    let (review, summary) = tools::review_routes(core, source)?;
                    c.review = review;
                    if !summary.is_empty() {
                        changes.push(secrets.text(&summary));
                    }
                }
                if c.name == "restore_config_backup" {
                    let params =
                        json!({"id":s(&c.args,"backupId"),"appType":s(&c.args,"latestForApp")});
                    let info = match core
                        .call("GET", "/api/desktop/backups/preview", params)
                        .await
                    {
                        Ok(view) => view,
                        Err(e) => return self.failed(core, &target, e),
                    };
                    // 批准期间若生成更新快照，也只能使用用户已看过的编号。
                    c.args = json!({"backupId":info["id"]});
                    c.review = Some(info["review"].clone());
                    changes.push(format!(
                        "{} · {} · {} 个文件\n{}",
                        spec.label,
                        s(&info, "createdAt"),
                        info["fileCount"],
                        secrets.text(s(&info, "summary"))
                    ));
                }
                let hint = match c.name.as_str() {
                    "configure_client_provider"
                    | "configure_codex_options"
                    | "configure_codex_image_gen" => "（可能绑定或新建密钥并写入客户端）",
                    "configure_cross_protocol_routes" if c.args["syncCodexCatalog"] == true => {
                        "（同步模型目录可能开启 Codex 代理接管）"
                    }
                    "restore_config_backup" => "（将覆盖对应客户端的配置）",
                    "repair_proxy_or_takeover"
                        if c.args["strategy"] == "disable_takeover"
                            && c.args.get("appType").is_none() =>
                    {
                        "（解除全部已接管客户端）"
                    }
                    _ => "",
                };
                changes.push(format!(
                    "{}{} {}",
                    spec.label,
                    hint,
                    secrets.preview(&c.args)
                ));
            }
            if !changes.is_empty() {
                let next = Next::Tools {
                    calls: turn.calls,
                    last_text: turn.text,
                };
                return self.pause(
                    core,
                    &target,
                    next,
                    "等待确认配置变更。",
                    changes.join("\n"),
                );
            }
            // 这里仅有只读工具或被固定清单拒绝的调用；无效变更不会进入执行器。
            approved = Some((turn.calls, turn.text));
        }
    }
}

fn time_error() -> Error {
    Error::new(504, "TIMEOUT", "本次配置已超过 3 分钟，已停止后续操作。")
}

pub(super) async fn chat(core: &Core, mut params: Value) -> Result<Value> {
    only(&params, &["messages", "mode", "autoBindKey"])?;
    if params.get("mode").is_some()
        && !matches!(s(&params, "mode"), "auto" | "configure" | "rescue")
        || params.get("autoBindKey").is_some_and(|v| !v.is_boolean())
    {
        return Err(Error::bad("请选择有效的助手模式和绑定选项。"));
    }
    let Value::Array(mut messages) = params["messages"].take() else {
        return Err(Error::bad("请输入对话内容。"));
    };
    if !(1..=40).contains(&messages.len()) {
        return Err(Error::bad("每次需提交 1 至 40 条对话消息。"));
    }
    let secrets = Secrets::collect(core)?;
    for m in &mut messages {
        only(m, &["role", "content"])?;
        let text = s(m, "content").trim();
        if !matches!(s(m, "role"), "user" | "assistant")
            || text.is_empty()
            || text.encode_utf16().count() > 32000
        {
            return Err(Error::bad(
                "只支持用户和助手消息，每条内容须为 1 至 32000 字符。",
            ));
        }
        m["content"] = json!(secrets.text(text));
    }
    let mode = first(&[s(&params, "mode"), "auto"]).to_owned();
    let target = config::resolve(core)?;
    let mut flow = Flow::new();
    if target.view["ready"] != true {
        if target.view["canAutoBindPhuketKey"] == true && params["autoBindKey"] != false {
            let preview = secrets.text(&format!(
                "为「{}」复用可用密钥，无可用密钥时将新建一把，并保存为助手凭据。",
                s(&target.view, "groupName")
            ));
            let next = Next::Bind {
                group: target.view["groupId"].as_i64().unwrap_or(127),
                mode,
                messages,
            };
            return flow.pause(core, &target, next, "等待确认绑定助手模型。", preview);
        }
        let reply = format!(
            "{}\n\n可登录 PhuketAI 绑定 DeepSeek 分组，选择已保存的供应商或自定义模型，也可直接使用「离线救急工具箱」。",
            s(&target.view, "warning")
        );
        return flow.response(core, &target, &reply, Some("NO_KEY_CONFIGURED"));
    }
    flow.session = Some(Session::new(&target, &mode, messages));
    flow.run(core, target, None).await
}

pub(super) async fn decide(core: &Core, p: &Value) -> Result<Value> {
    only(p, &["id", "approved"])?;
    let id = s(p, "id");
    if uuid::Uuid::parse_str(id).is_err() || !p["approved"].is_boolean() {
        return Err(Error::bad("确认编号或选择无效。"));
    }
    // 先取走请求，再执行任何异步工作，防止双击、重入和并发重放。
    let Pending {
        expires,
        fingerprint: old,
        next,
        mut flow,
    } = core
        .assistant
        .0
        .pending
        .lock()
        .remove(id)
        .ok_or_else(expired)?;
    if Instant::now() >= expires || core.shutdown.is_cancelled() {
        return Err(expired());
    }
    let target = config::resolve(core)?;
    if p["approved"] != true {
        let text = match next {
            Next::Bind { .. } => "已取消绑定，未调用模型。",
            Next::Tools { .. } => "已取消本轮变更。此前已确认的步骤保持不变。",
        };
        return flow.response(core, &target, text, None);
    }
    if old != fingerprint(core, &target)? {
        return Err(Error::conflict("账号或助手配置已变化，请重新发起操作。"));
    }
    match next {
        Next::Bind {
            group,
            mode,
            messages,
        } => {
            let start = Instant::now();
            if let Err(e) = config::bind_after_approval(core, group).await {
                let message = Secrets::collect(core)?.text(&e.message);
                flow.progress.record(
                    "auto_bind_key",
                    "自动绑定助手模型密钥",
                    &message,
                    false,
                    false,
                    start,
                );
                return flow.response(core,&target,&format!("无法自动绑定模型密钥：{message}\n\n可切换本地供应商，或使用「离线救急工具箱」。"),Some("KEY_BIND_FAILED"));
            }
            let target = config::resolve(core)?;
            flow.progress.record(
                "auto_bind_key",
                "自动绑定助手模型密钥",
                "已绑定助手分组密钥。",
                true,
                true,
                start,
            );
            flow.progress.topics(&["keys"]);
            flow.started = Instant::now();
            flow.session = Some(Session::new(&target, &mode, messages));
            flow.run(core, target, None).await
        }
        Next::Tools { calls, last_text } => flow.run(core, target, Some((calls, last_text))).await,
    }
}
