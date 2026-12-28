//! 仅桌面可用，预览和导出离线运行。只有明确确认的操作才能投递到共站的 Switch 收件箱。
mod content;
mod crypto;
mod diagnostics;
mod online;
mod storage;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod v2_contract;

use crate::{Core, Error, Result};
use parking_lot::Mutex;
use rand::TryRngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const MAX_CHARS: usize = 4000;
const LIFETIME: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Bug,
    Config,
    Network,
    Usage,
    Performance,
    Interface,
    Feature,
    #[default]
    Other,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::Bug => "问题报告",
            Self::Config => "配置与切换",
            Self::Network => "网络与代理",
            Self::Usage => "缓存与用量",
            Self::Performance => "性能与连接",
            Self::Interface => "更新与安装",
            Self::Feature => "功能建议",
            Self::Other => "其他",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    body: String,
    #[serde(default)]
    kind: Kind,
    #[serde(default)]
    version: bool,
    #[serde(default)]
    performance: bool,
    #[serde(default)]
    usage: bool,
    #[serde(default)]
    update: bool,
}

impl Draft {
    fn parse(input: Value) -> Result<Self> {
        let draft: Self = serde_json::from_value(input)
            .map_err(|_| Error::bad("请检查反馈正文、类型及诊断选项，不接受额外字段。"))?;
        content::validate(&draft.body)?;
        Ok(draft)
    }
}

// 明文仅由已经脱敏的正文及选中的白名单诊断组成；不持有原始输入和请求记录。
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    kind: Kind,
    text: String,
    diagnostics: Vec<String>,
}
impl Report {
    fn build(core: &Core, draft: Draft) -> Result<Self> {
        let report = Self {
            kind: draft.kind,
            text: content::sanitize(&draft.body)?,
            diagnostics: diagnostics::selected(core, &draft)?,
        };
        if report.body().chars().count() > MAX_CHARS {
            return Err(Error::bad(
                "脱敏正文和所选诊断合计超过 4000 字，请精简内容或减少诊断选项。",
            ));
        }
        Ok(report)
    }

    fn body(&self) -> String {
        if self.diagnostics.is_empty() {
            self.text.clone()
        } else {
            format!(
                "{}\n\n本机诊断：\n{}",
                self.text,
                self.diagnostics.join("\n")
            )
        }
    }

    fn title(&self) -> String {
        self.text
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(72)
            .collect::<String>()
            .trim()
            .to_owned()
    }

    fn markdown(&self) -> String {
        // 每一行都缩进为纯文本代码块，不允许正文关闭代码块、插入标题或加载远程资源。
        fn quote(out: &mut String, text: &str) {
            for line in text.split('\n') {
                out.push_str("    ");
                out.push_str(line);
                out.push('\n');
            }
        }
        let mut text = format!(
            "# Phuket Switch 反馈\n\n类型：{}\n\n## 标题\n\n",
            self.kind.label()
        );
        quote(&mut text, &self.title());
        text.push_str("\n## 内容\n\n");
        quote(&mut text, &self.body());
        text
    }
}

struct Preview {
    report: Report,
    ticket: String,
    at: Instant,
    exported: bool,
}

// 每个内核仅保留最新预览，窗口共享同一把锁，避免并发确认重复导出。
#[derive(Clone, Default)]
pub(crate) struct Feedback(
    Arc<Mutex<Option<Preview>>>,
    Arc<tokio::sync::Mutex<online::Session>>,
);

enum Action {
    Load,
    Save(Draft),
    Clear,
    Preview(Draft),
    Export(String),
}

impl Action {
    fn parse(method: &str, action: &str, params: Value) -> Result<Self> {
        if !params.is_object() {
            return Err(Error::bad("反馈操作参数必须是 JSON 对象。"));
        }
        match (method, action) {
            ("POST", "load" | "clear") => {
                crate::api::only(&params, &[])?;
                Ok(if action == "load" {
                    Self::Load
                } else {
                    Self::Clear
                })
            }
            ("POST", "save") => Ok(Self::Save(Draft::parse(params)?)),
            ("POST", "preview") => Ok(Self::Preview(Draft::parse(params)?)),
            ("POST", "export") => {
                crate::api::only(&params, &["ticket", "confirm"])?;
                if params["confirm"] != true {
                    return Err(Error::bad("请先核对脱敏预览并明确确认导出。"));
                }
                let ticket = params["ticket"]
                    .as_str()
                    .filter(|s| s.len() == 64)
                    .ok_or_else(invalid_ticket)?;
                Ok(Self::Export(ticket.to_owned()))
            }
            _ => Err(Error::missing("未找到此本机反馈操作。")),
        }
    }
}

fn invalid_ticket() -> Error {
    Error::conflict("预览已过期、已使用或不属于当前窗口，请重新预览。")
}

pub(crate) async fn handle(
    core: &Core,
    method: &str,
    action: &str,
    params: Value,
) -> Result<Value> {
    if method == "POST"
        && matches!(
            action,
            "submit" | "status" | "result" | "receipts" | "reopen"
        )
    {
        let mut session = core
            .feedback
            .1
            .try_lock()
            .map_err(|_| Error::conflict("正在处理其他反馈操作，请稍后再试。"))?;
        if core.shutdown.is_cancelled() {
            return Err(Error::conflict(
                "程序即将退出，请稍后在本机反馈列表核对进度。",
            ));
        }
        return session.handle(core, action, params).await;
    }
    let action = Action::parse(method, action, params)?;
    let core = core.clone();
    tokio::task::spawn_blocking(move || {
        let mut pending = core.feedback.0.lock();
        if pending.as_ref().is_some_and(|p| p.at.elapsed() >= LIFETIME) {
            *pending = None;
        }
        match action {
            Action::Load => {
                let draft = storage::load(&core)?;
                *pending = None;
                Ok(json!({"draft":draft}))
            }
            Action::Save(draft) => {
                storage::save(&core, &draft)?;
                *pending = None;
                Ok(json!({"saved":true}))
            }
            Action::Clear => {
                storage::clear(&core)?;
                *pending = None;
                Ok(json!({"cleared":true}))
            }
            Action::Preview(draft) => {
                *pending = None;
                let report = Report::build(&core, draft)?;
                preview_locked(&mut pending, report)
            }
            Action::Export(ticket) => {
                let preview = pending
                    .as_mut()
                    .filter(|p| p.ticket == ticket && !p.exported)
                    .ok_or_else(invalid_ticket)?;
                // 严格使用预览时冻结的值，不重新读草稿、日志、版本或更新状态。
                let path = storage::export(&core, &preview.report.markdown())?;
                preview.exported = true;
                Ok(json!({"path":path}))
            }
        }
    })
    .await?
}

fn preview(core: &Core, report: Report) -> Result<Value> {
    // 旧凭条可能按较早的隐私规则冻结。不能用同一码替换内容，也不能绕过当前检查。
    content::validate(&report.text)?;
    if content::sanitize(&report.text)? != report.text {
        return Err(Error::bad(
            "旧预览含有需要重新隐藏的信息，请修改描述后重新预览。",
        ));
    }
    preview_locked(&mut core.feedback.0.lock(), report)
}
fn preview_locked(pending: &mut Option<Preview>, report: Report) -> Result<Value> {
    let mut nonce = [0_u8; 32];
    rand::rngs::OsRng
        .try_fill_bytes(&mut nonce)
        .map_err(|_| Error::internal("无法生成本机预览凭证，请稍后重试。"))?;
    let ticket = hex::encode(nonce);
    let result = json!({"markdown":report.markdown(),"ticket":ticket});
    *pending = Some(Preview {
        report,
        ticket,
        at: Instant::now(),
        exported: false,
    });
    Ok(result)
}
