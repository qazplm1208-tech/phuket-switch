//! 共用反馈站 v2。仅主动操作创建独立连接，绝不复用模型请求的地址、认证头或重试策略。
use super::{LIFETIME, Report, storage};
use crate::{Core, Error, Result};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::TryRngCore;
use reqwest::{Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;

#[cfg(not(test))]
const SITE: &str = "https://codex-studio-feedback.infinitenacre257.chatgpt.site";
pub(super) const PRODUCT: &str = "switch";
pub(super) const ISSUES: &str = "https://github.com/qazplm1208-tech/phuket-switch/issues/";
const RETENTION: i64 = 90 * 86_400_000;
const UNCONFIRMED: &str = "未收到有效回执。请保留查询码，先查进度，不要重复提交。";

#[derive(Default)]
pub(super) struct Session {
    verified: Option<(String, String)>,
    missing: Option<String>,
    #[cfg(test)]
    pub(super) port: Option<u16>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Progress {
    ok: bool,
    pub(super) id: String,
    product: String,
    pub(super) status: String,
    message: String,
    updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issue_url: Option<String>,
}
fn valid_id(id: &str) -> bool {
    id.strip_prefix("CS-").is_some_and(|v| {
        v.len() == 16
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}
pub(super) fn read_receipt(bytes: &[u8]) -> Option<Progress> {
    if bytes.len() > 8192 {
        return None;
    }
    let r: Progress = serde_json::from_slice(bytes).ok()?;
    let link = r.issue_url.as_ref().is_none_or(|s| {
        s.strip_prefix(ISSUES).is_some_and(|n| {
            (1..=10).contains(&n.len())
                && !n.starts_with('0')
                && n.bytes().all(|b| b.is_ascii_digit())
        })
    });
    (r.ok
        && r.product == PRODUCT
        && valid_id(&r.id)
        && link
        && (1..=9_007_199_254_740_991).contains(&r.updated_at)
        && r.message.chars().count() <= 500
        && !r.message.to_ascii_lowercase().contains("fb1-")
        && !r
            .message
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
        && matches!(
            r.status.as_str(),
            "received" | "reviewing" | "working" | "resolved" | "open" | "closed"
        ))
    .then_some(r)
}
fn valid_code(code: &str) -> bool {
    code.len() == 47
        && code.strip_prefix("FB1-").is_some_and(|v| {
            URL_SAFE_NO_PAD.decode(v).is_ok_and(|bytes| {
                bytes.len() == 32
                    && URL_SAFE_NO_PAD.encode(&bytes) == v
                    && bytes.iter().any(|b| *b != bytes[0])
            })
        })
}
pub(super) fn new_code() -> Result<String> {
    let mut data = [0u8; 32];
    rand::rngs::OsRng
        .try_fill_bytes(&mut data)
        .map_err(|_| Error::internal("无法创建查询码，未发送。"))?;
    let key = format!("FB1-{}", URL_SAFE_NO_PAD.encode(data));
    if !valid_code(&key) {
        return Err(Error::internal("无法创建有效查询码，未发送。"));
    }
    Ok(key)
}
fn digest(report: &Report) -> Result<String> {
    let data = serde_json::to_vec(&(PRODUCT, report.kind, report.title(), report.body()))?;
    Ok(hex::encode(Sha256::digest(data)))
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    code: String,
    digest: String,
    created: i64,
    id: Option<String>,
    // 仅未确认的记录保留已脱敏的冻结副本，用于程序重开后查看及同码重试。
    #[serde(skip_serializing_if = "Option::is_none")]
    pending: Option<Report>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    product: String,
    version: u8,
    rows: Vec<Ticket>,
}
fn invalid_store() -> Error {
    Error::conflict("无法核对本机加密凭条，已停止发送。请保留原文件和查询码。")
}
impl Ledger {
    fn read(data: Option<&[u8]>) -> Result<Self> {
        let Some(data) = data else {
            return Ok(Self {
                product: PRODUCT.into(),
                version: 2,
                rows: vec![],
            });
        };
        let mut v: Self = serde_json::from_slice(data).map_err(|_| invalid_store())?;
        if v.product != PRODUCT || v.version != 2 || v.rows.len() > 1024 {
            return Err(invalid_store());
        }
        let mut codes = std::collections::HashSet::new();
        let mut digests = std::collections::HashSet::new();
        for r in &v.rows {
            if !valid_code(&r.code)
                || r.digest.len() != 64
                || !r.digest.bytes().all(|b| b.is_ascii_hexdigit())
                || !codes.insert(&r.code)
                || !digests.insert(&r.digest)
                || r.created <= 0
                || r.id.as_deref().is_some_and(|id| !valid_id(id))
                || r.id.is_some() == r.pending.is_some()
                || r.pending
                    .as_ref()
                    .is_some_and(|p| digest(p).ok().as_deref() != Some(&r.digest))
            {
                return Err(invalid_store());
            }
        }
        let now = chrono::Utc::now().timestamp_millis();
        v.rows.retain(|r| now.saturating_sub(r.created) < RETENTION);
        Ok(v)
    }
}
async fn book<T: Send + 'static>(
    core: &Core,
    write: bool,
    operation: impl FnOnce(&mut Vec<Ticket>) -> Result<T> + Send + 'static,
) -> Result<T> {
    let core = core.clone();
    tokio::task::spawn_blocking(move || {
        storage::receipts(&core, write, |data| {
            let mut book = Ledger::read(data)?;
            let result = operation(&mut book.rows)?;
            Ok((
                result,
                if write {
                    Some(serde_json::to_vec(&book)?)
                } else {
                    None
                },
            ))
        })
    })
    .await?
}
enum Outgoing<'a> {
    Submit(&'a Report),
    Status,
    Result(&'a str),
}
impl Outgoing<'_> {
    fn route(&self) -> &'static str {
        match self {
            Self::Submit(_) => "/api/feedback",
            Self::Status => "/api/status",
            Self::Result(_) => "/api/result",
        }
    }
    fn payload(&self, code: &str) -> Value {
        match self {
            Self::Submit(p) => {
                json!({"product":PRODUCT,"code":code,"accept":true,"kind":p.kind,"title":p.title(),"body":p.body()})
            }
            Self::Status => json!({"product":PRODUCT,"code":code}),
            Self::Result(state) => {
                json!({"product":PRODUCT,"code":code,"result":state,"accept":true})
            }
        }
    }
}
enum Reply {
    Confirmed(Progress),
    Missing,
    Failure(&'static str),
}
fn failure(status: u16) -> &'static str {
    match status {
        400 | 415 => "服务未接受请求格式，请重新预览。",
        403 => "反馈服务暂不接受本次操作。",
        404 => "未找到该产品的有效记录，请核对查询码或留存期。",
        409 => "查询码已用于其他内容，请核对原反馈。",
        413 => "反馈过长，请精简后重新预览。",
        422 => "内容可能含隐私信息或缺少有效描述，请修改后重新预览。",
        429 => "操作过于频繁，请稍后手动查询。",
        503 => "反馈服务暂不可用。",
        _ => UNCONFIRMED,
    }
}
impl Session {
    async fn request(&self, op: Outgoing<'_>, code: &str) -> Option<Reply> {
        let body = serde_json::to_vec(&op.payload(code)).ok()?;
        if body.len() > 24576 {
            return Some(Reply::Failure(failure(413)));
        }
        let client = Client::builder()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(18));
        #[cfg(test)]
        let client = client.no_proxy();
        #[cfg(test)]
        let origin = format!("http://127.0.0.1:{}", self.port?);
        #[cfg(not(test))]
        let origin = SITE;
        let url = format!("{origin}{}", op.route());
        let mut res = client
            .build()
            .ok()?
            .post(&url)
            .header("content-type", "application/json; charset=utf-8")
            .header("accept", "application/json")
            .header("x-studio-action", "1")
            .header("cache-control", "no-cache, no-store")
            .body(body)
            .send()
            .await
            .ok()?;
        let status = res.status().as_u16();
        if res.url().as_str() != url {
            return None;
        }
        let lookup404 = status == 404 && matches!(op, Outgoing::Status);
        if status != 200 && !(matches!(op, Outgoing::Submit(_)) && status == 201) && !lookup404 {
            return Some(Reply::Failure(failure(status)));
        }
        let mime = res
            .headers()
            .get("content-type")?
            .to_str()
            .ok()?
            .split(';')
            .next()?
            .trim();
        if !mime.eq_ignore_ascii_case("application/json")
            || res.content_length().is_some_and(|n| n > 8192)
        {
            return None;
        }
        let mut data = Vec::new();
        while let Some(chunk) = res.chunk().await.ok()? {
            if chunk.len() > 8192 - data.len() {
                return None;
            }
            data.extend_from_slice(&chunk);
        }
        if lookup404 {
            let v: Value = serde_json::from_slice(&data).ok()?;
            return (v["ok"] == false
                && v["error"].is_string()
                && (v.get("product").is_none() || v["product"] == PRODUCT))
                .then_some(Reply::Missing);
        }
        read_receipt(&data).map(Reply::Confirmed)
    }
}

async fn record(core: &Core, code: &str) -> Result<Option<Ticket>> {
    let code = code.to_string();
    book(core, false, move |rows| {
        Ok(rows.iter().find(|r| r.code == code).cloned())
    })
    .await
}
fn param_code(input: &Value) -> Result<&str> {
    input["code"]
        .as_str()
        .filter(|v| valid_code(v))
        .ok_or_else(|| Error::bad("请填写完整有效的 FB1 查询码。"))
}
fn pending(code: &str, notice: &str) -> Value {
    json!({"code":code,"state":"pending","notice":notice})
}
impl Session {
    async fn confirm(&mut self, core: &Core, key: &str, reply: Progress) -> Result<Value> {
        let mut view = json!({"state":"sent","code":key,"receipt":reply});
        let id = reply.id.clone();
        let code = key.to_string();
        let saved = book(core, true, move |rows| {
            if let Some(t) = rows.iter_mut().find(|r| r.code == code) {
                if t.id.as_ref().is_some_and(|expected| *expected != id) {
                    return Ok(false);
                }
                t.id = Some(id);
                t.pending = None;
            }
            Ok(true)
        })
        .await;
        match saved {
            Ok(false) => return Err(Error::conflict("回执编号不一致，请核对原查询码。")),
            Err(_) => view["notice"] = json!("服务已确认，但本机凭条未能更新。请单独保管查询码。"),
            _ => (),
        }
        self.missing = None;
        self.verified = Some((key.to_owned(), reply.id));
        Ok(view)
    }
    async fn submit(&mut self, core: &Core, params: &Value) -> Result<Value> {
        crate::api::only(params, &["ticket", "confirm"])?;
        if params["confirm"] != true {
            return Err(Error::bad("请先核对完整预览并明确确认提交。"));
        }
        let (report, at) = {
            let lock = core.feedback.0.lock();
            let p = lock
                .as_ref()
                .filter(|p| p.at.elapsed() < LIFETIME && params["ticket"] == p.ticket)
                .ok_or_else(super::invalid_ticket)?;
            (p.report.clone(), p.at)
        };
        let body = report.body();
        if body.trim() != body
            || !report.text.chars().any(char::is_alphanumeric)
            || body.chars().count() > super::MAX_CHARS
        {
            return Err(Error::bad("请具体描述遇到的问题，重新预览后再确认。"));
        }
        let hash = digest(&report)?;
        let ready = report.clone();
        let checked = self.missing.clone();
        let (item, fresh) = book(core, true, move |rows| {
            if let Some(item) = rows.iter().find(|r| r.digest == hash) {
                return Ok((item.clone(), false));
            }
            // 诊断重新采样后数字可能变化，不能据此将未核实的同一问题换码再发。
            if let Some(item) = rows.iter().find(|r| {
                r.id.is_none()
                    && checked.as_deref() != Some(r.code.as_str())
                    && r.pending
                        .as_ref()
                        .is_some_and(|p| p.kind == ready.kind && p.text == ready.text)
            }) {
                return Ok((item.clone(), false));
            }
            if rows.len() >= 1024 {
                return Err(Error::conflict("本机反馈凭条已满，未提交。请先导出。"));
            }
            let t = Ticket {
                code: new_code()?,
                digest: hash,
                created: chrono::Utc::now().timestamp_millis(),
                id: None,
                pending: Some(ready),
            };
            rows.insert(0, t.clone());
            Ok((t, true))
        })
        .await?;
        let key = &item.code;
        if let Some(id) = item.id {
            return Ok(
                json!({"state":"known","id":id,"code":key,"notice":"相同内容已有回执，未重复发送。请凭原码查看进度。"}),
            );
        }
        if !fresh && self.missing.as_deref() != Some(key) {
            return Ok(pending(key, UNCONFIRMED));
        }
        if at.elapsed() >= LIFETIME
            || core.shutdown.is_cancelled()
            || !core
                .feedback
                .0
                .lock()
                .as_ref()
                .is_some_and(|p| params["ticket"] == p.ticket)
        {
            return Ok(pending(
                key,
                "未发送。预览已过期或程序即将退出，请重新预览。",
            ));
        }
        self.missing = None;
        self.verified = None;
        let reply = self.request(Outgoing::Submit(&report), key).await;
        match reply {
            Some(Reply::Confirmed(r)) => self.confirm(core, key, r).await,
            Some(Reply::Failure(msg)) => Ok(pending(key, &format!("{msg} 请先凭原码查询进度。"))),
            _ => Ok(pending(key, UNCONFIRMED)),
        }
    }
    async fn progress(&mut self, core: &Core, action: &str, params: &Value) -> Result<Value> {
        let key = param_code(params)?;
        let state = if action == "result" {
            crate::api::only(params, &["code", "result", "confirm"])?;
            if params["confirm"] != true
                || !self
                    .verified
                    .as_ref()
                    .is_some_and(|(previous, _)| previous == key)
            {
                return Err(Error::bad("请先查询这条反馈，再确认修改处理结果。"));
            }
            Some(
                params["result"]
                    .as_str()
                    .filter(|v| matches!(*v, "resolved" | "open"))
                    .ok_or_else(|| Error::bad("请选择已解决或仍有问题。"))?,
            )
        } else {
            crate::api::only(params, &["code"])?;
            None
        };
        let previous = self.verified.take().filter(|(code, _)| code == key);
        self.missing = None;
        let op = state.map(Outgoing::Result).unwrap_or(Outgoing::Status);
        let response = self.request(op, key).await;
        match response {
            Some(Reply::Confirmed(r)) => {
                if previous.is_some_and(|(_, id)| id != r.id)
                    || state.is_some_and(|v| v != r.status)
                {
                    return Err(Error::conflict("回执与本次操作不符，请重新查询。"));
                }
                self.confirm(core, key, r).await
            }
            Some(Reply::Missing) => {
                let can_retry = record(core, key)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|t| t.id.is_none() && t.pending.is_some());
                if can_retry {
                    self.missing = Some(key.into());
                }
                Ok(
                    json!({"state":"not_found","code":key,"retryable":can_retry,"notice":failure(404)}),
                )
            }
            Some(Reply::Failure(msg)) => Err(Error::upstream(msg)),
            None => Err(Error::upstream(
                "未能核实反馈进度，请保留原码稍后手动查询。",
            )),
        }
    }
    pub(super) async fn handle(&mut self, core: &Core, action: &str, p: Value) -> Result<Value> {
        match action {
            "submit" => self.submit(core, &p).await,
            "status" | "result" => self.progress(core, action, &p).await,
            "receipts" => {
                crate::api::only(&p, &[])?;
                book(core,false,|rows|Ok(json!({"items":rows.iter().map(|t|json!({"id":t.id,"code":t.code,"createdAt":t.created})).collect::<Vec<_>>()}))).await
            }
            "reopen" => {
                crate::api::only(&p, &["code"])?;
                let key = param_code(&p)?;
                if self.missing.as_deref() != Some(key) {
                    return Err(Error::conflict("请先凭原码核对送达情况。"));
                }
                let report = record(core, key)
                    .await?
                    .and_then(|t| t.pending)
                    .ok_or_else(|| Error::conflict("未找到可重试的本机预览。请核对查询码。"))?;
                super::preview(core, report)
            }
            _ => Err(Error::bad("不支持的反馈操作。")),
        }
    }
}
