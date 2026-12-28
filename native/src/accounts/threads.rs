//! 桌面端按需通过 Codex 自己的接口续聊，不读写会话库或重放文件。
//! 切换的是新会话默认值；历史会话的 provider 在恢复时不能直接改写。
use super::{Live, executable, rpc};
use crate::{Core, Error, Result, VERSION, configs};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    time::timeout,
};
use uuid::Uuid;

const RECEIPTS: &str = "codexThreadCopies";
const UNKNOWN: &str = "创建结果未确认。请先在 Codex 查看最近对话，不要立即重复创建。";
const CHANGED: &str = "对话、账号或目标线路已变化，请刷新列表再试。";
const NO_HISTORY: &str = "未找到可接续的对话记录，请先在 Codex 完成一轮对话。";
const HINT: &str = "当前 Codex 不支持此对话操作，或记录暂时不可用。请更新 Codex 后重试。";
const BUSY_BRANCH: &str = "旧分支仍在运行，请等任务结束后刷新重试，或改用「仅文字」。";
const BRANCH_PAGE_SIZE: usize = 64;
const MAX_BRANCH_PAGES: usize = 32;
const MAX_TEXT: usize = 32_000;
fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn valid(id: &str) -> bool {
    id.len() == 36 && Uuid::try_parse(id).is_ok_and(|v| !v.is_nil() && v.to_string() == id)
}
fn stale() -> Error {
    Error::conflict(CHANGED)
}
fn unsupported() -> Error {
    Error::upstream(HINT)
}
fn unverified() -> Error {
    Error::conflict(
        "无法核实旧分支的来源或进度，未另建分支。请在 Codex 检查该分支后刷新重试，或改用「仅文字」。",
    )
}
fn idle_branch(row: &Value) -> Result<()> {
    match s(&row["status"], "type") {
        "idle" | "notLoaded" => Ok(()),
        "active" => Err(Error::conflict(BUSY_BRANCH)),
        _ => Err(unverified()),
    }
}
fn text(value: &str) -> String {
    configs::recognizable(&crate::redact(value)).replace('\0', "")
}
fn title(row: &Value) -> String {
    let value = s(row, "name").trim();
    if value.is_empty() {
        return format!(
            "未命名对话 · {}",
            s(row, "id").chars().take(8).collect::<String>()
        );
    }
    text(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(72)
        .collect()
}
#[derive(Clone, PartialEq, Eq)]
struct Context {
    provider: &'static str,
    account: String,
    revision: [u8; 32],
}
impl Context {
    fn from(live: &Live) -> Result<Self> {
        use sha2::{Digest, Sha256};
        let raw = live.config.as_deref().unwrap_or_default();
        let doc = configs::toml::parse(raw)?;
        let profile = &doc["profiles"][s(&doc, "profile")];
        let provider = if live.official {
            "openai"
        } else if doc["model_provider"] == "custom"
            && profile.get("model_provider").is_none()
            && doc["model_providers"]["custom"].is_object()
        {
            "custom"
        } else {
            return Err(Error::conflict(
                "请先启用 Codex API 供应商或切换到已登录的官方订阅，再接续对话。",
            ));
        };
        Ok(Self {
            provider,
            account: live.id().unwrap_or("").to_string(),
            revision: Sha256::digest(raw.as_bytes()).into(),
        })
    }
    fn source(&self) -> &'static str {
        if self.provider == "custom" {
            "openai"
        } else {
            "custom"
        }
    }
    fn check(&self, core: &Core) -> Result<()> {
        if *self != Self::from(&core.accounts.live(core)?)? {
            return Err(stale());
        }
        Ok(())
    }
}
#[derive(Clone)]
struct Pick {
    id: String,
    updated: i64,
}
#[derive(Default)]
pub(super) struct Selection {
    context: Option<Context>,
    picks: HashMap<String, Pick>,
    next: Option<(String, String)>,
    issued: Option<Instant>,
    query: String,
}
impl Selection {
    fn valid_for(&self, context: &Context) -> bool {
        self.context.as_ref() == Some(context)
            && self
                .issued
                .is_some_and(|i| i.elapsed() < Duration::from_secs(600))
    }
    fn list(&mut self, ctx: &Context, page: &Value, query: &str) -> Result<Value> {
        let mut entries = Vec::new();
        let mut picks = HashMap::new();
        for item in page["data"].as_array().ok_or_else(unsupported)? {
            if !visible(item, ctx.source()) || !valid(s(item, "id")) {
                continue;
            }
            let Some(updated) = item["updatedAt"].as_i64() else {
                continue;
            };
            let token = crate::id();
            picks.insert(
                token.clone(),
                Pick {
                    id: s(item, "id").to_string(),
                    updated,
                },
            );
            entries.push(json!({"ticket":token,"title":title(item),"updatedAt":updated,
            "busy":item["status"]["type"]=="active","shortId":s(item,"id").chars().take(8).collect::<String>()}));
        }
        self.context = Some(ctx.clone());
        self.picks = picks;
        self.issued = Some(Instant::now());
        self.query = query.to_owned();
        self.next = page["nextCursor"]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 8192)
            .map(|v| (crate::id(), v.to_owned()));
        Ok(json!({"target":ctx.provider,"items":entries,"next":self.next.as_ref().map(|v|&v.0)}))
    }
}
fn visible(row: &Value, provider: &str) -> bool {
    row["modelProvider"] == provider
        && row["ephemeral"] != true
        && row["parentThreadId"].is_null()
        && row["attachedToThreadId"].is_null()
        && row["archived"] != true
        && !matches!(s(row, "source"), "subAgent" | "subagent")
        && row["source"].get("subAgent").is_none()
}
fn list_args(provider: &str) -> Value {
    json!({"modelProviders":[provider],"currentAccountOnly":true,"archived":false,"limit":20,"sortKey":"updated_at","sortDirection":"desc","useStateDbOnly":true})
}
enum Action {
    List {
        cursor: Option<String>,
        query: String,
    },
    Continue(Pick),
    Transcript(Pick),
}
fn action(state: &Selection, ctx: &Context, name: &str, p: &Value) -> Result<Action> {
    let fields = p.as_object().ok_or_else(super::invalid_action)?;
    if name == "threads" {
        if !fields
            .keys()
            .all(|k| matches!(k.as_str(), "next" | "search") && p[k].is_string())
        {
            return Err(super::invalid_action());
        }
        let query = s(p, "search").trim();
        if query.chars().count() > 100 || query.chars().any(char::is_control) {
            return Err(Error::bad("请用不超过 100 字的标题或对话编号搜索。"));
        }
        let cursor = if s(p, "next").is_empty() {
            None
        } else {
            let (_, v) = state
                .next
                .as_ref()
                .filter(|v| v.0 == s(p, "next") && state.query == query && state.valid_for(ctx))
                .ok_or_else(stale)?;
            Some(v.clone())
        };
        return Ok(Action::List {
            cursor,
            query: query.to_string(),
        });
    }
    if fields.len() != 2 || p["confirm"] != true || !valid(s(p, "ticket")) {
        return Err(Error::bad("请先选择一条对话并确认操作。"));
    }
    let pick = state
        .picks
        .get(s(p, "ticket"))
        .filter(|_| state.valid_for(ctx))
        .ok_or_else(stale)?
        .clone();
    match name {
        "continue" => Ok(Action::Continue(pick)),
        "transcript" => Ok(Action::Transcript(pick)),
        _ => Err(super::invalid_action()),
    }
}

struct BranchPage {
    ids: Vec<String>,
    next: Option<String>,
    revision: Option<String>,
}

struct Client<R = ChildStdout, W = ChildStdin> {
    reader: BufReader<R>,
    writer: W,
    next: u64,
}
impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Client<R, W> {
    async fn ask(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        rpc::send(
            &mut self.writer,
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )
        .await?;
        loop {
            let mut msg = rpc::receive(&mut self.reader).await?;
            if msg["id"] != id || msg.get("method").is_some() {
                continue;
            }
            if !msg["error"].is_null() || !msg["result"].is_object() {
                return Err(unsupported());
            }
            return Ok(msg["result"].take());
        }
    }
    async fn init(&mut self) -> Result<()> {
        self.ask("initialize",json!({"clientInfo":{"name":"phuket_switch","title":"Phuket Switch","version":VERSION},"capabilities":{"experimentalApi":true}})).await?;
        rpc::send(
            &mut self.writer,
            json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
        )
        .await
    }
    async fn find(&mut self, provider: &str, id: &str) -> Result<Option<Value>> {
        let mut params = list_args(provider);
        params["includedThreadIds"] = json!([id]);
        params["limit"] = json!(1);
        let mut response = self.ask("thread/list", params).await?;
        let items = response["data"].as_array_mut().ok_or_else(unsupported)?;
        if items.is_empty() {
            return Ok(None);
        }
        let row = items.pop().unwrap();
        if !items.is_empty() || row["id"] != id || !visible(&row, provider) {
            return Err(stale());
        }
        Ok(Some(row))
    }
    async fn head(&mut self, id: &str) -> Result<String> {
        let page = self
            .ask(
                "thread/turns/list",
                json!({"threadId":id,"itemsView":"notLoaded","limit":1,"sortDirection":"desc"}),
            )
            .await?;
        let turn = &page["data"][0];
        match s(turn, "status") {
            "inProgress" => return Err(Error::conflict("这条对话仍在运行，请等它结束后再接续。")),
            "completed" | "failed" | "interrupted" => {}
            _ => return Err(Error::conflict(NO_HISTORY)),
        }
        let id = s(turn, "id");
        if id.is_empty() || id.len() > 192 || id.chars().any(char::is_control) {
            return Err(unsupported());
        }
        Ok(id.to_owned())
    }
    async fn listed_branch(&mut self, provider: &str, source: &str, id: &str) -> Result<Value> {
        let row = self
            .find(provider, id)
            .await
            .map_err(|_| unverified())?
            .ok_or_else(unverified)?;
        if !row["updatedAt"].is_i64()
            || (!row["forkedFromId"].is_null() && row["forkedFromId"] != source)
        {
            return Err(unverified());
        }
        idle_branch(&row)?;
        Ok(row)
    }
    async fn branch_page(
        &mut self,
        id: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<BranchPage> {
        let page = self
            .ask(
                "thread/turns/list",
                json!({"threadId":id,"itemsView":"notLoaded","limit":limit,
                    "sortDirection":"desc","cursor":cursor}),
            )
            .await
            .map_err(|_| unverified())?;
        let opaque = |v: &Value| match v {
            Value::Null => Ok(None),
            Value::String(v) if !v.trim().is_empty() && v.len() <= 8192 => Ok(Some(v.clone())),
            _ => Err(unverified()),
        };
        let rows = page["data"].as_array().ok_or_else(unverified)?;
        let next = opaque(page.get("nextCursor").ok_or_else(unverified)?)?;
        if rows.len() > limit || (rows.is_empty() && next.is_some()) {
            return Err(unverified());
        }
        let mut ids = Vec::with_capacity(rows.len());
        for row in rows {
            match s(row, "status") {
                "inProgress" => return Err(Error::conflict(BUSY_BRANCH)),
                "completed" | "failed" | "interrupted" => {}
                _ => return Err(unverified()),
            }
            let id = s(row, "id");
            if id.trim().is_empty()
                || id.len() > 192
                || id.chars().any(char::is_control)
                || (!row["itemsView"].is_null() && row["itemsView"] != "notLoaded")
            {
                return Err(unverified());
            }
            ids.push(id.to_owned());
        }
        Ok(BranchPage {
            ids,
            next,
            revision: opaque(&page["itemsRevision"])?,
        })
    }
    // 本地记录只用于定位。索引没有来源时补读元数据，不能用元数据绕过当前账号的可见性。
    async fn branch_contains(
        &mut self,
        provider: &str,
        source: &str,
        id: &str,
        turn: &str,
    ) -> Result<bool> {
        if !valid(id) || id == source {
            return Err(unverified());
        }
        let branch = self.listed_branch(provider, source, id).await?;
        if branch["forkedFromId"].is_null() {
            let metadata = self
                .ask("thread/read", json!({"threadId":id,"includeTurns":false}))
                .await
                .map_err(|_| unverified())?;
            let detail = &metadata["thread"];
            if !visible(detail, provider) || detail["id"] != id || detail["forkedFromId"] != source
            {
                return Err(unverified());
            }
            idle_branch(detail)?;
        }
        let mut seen = HashSet::new();
        let mut cursors = HashSet::new();
        let mut cursor = None;
        let (mut first, mut revision) = (None, None);
        for n in 0..MAX_BRANCH_PAGES {
            let page = self
                .branch_page(id, BRANCH_PAGE_SIZE, cursor.as_deref())
                .await?;
            if n == 0 {
                first = page.ids.first().cloned();
                revision = page.revision;
            } else if page.revision != revision {
                return Err(unverified());
            }
            for key in page.ids {
                if !seen.insert(key) {
                    return Err(unverified());
                }
            }
            // 后续新轮次不影响复用。只有明确到达末页，才能确认所选轮次已不在分支中。
            let found = seen.contains(turn);
            if found || page.next.is_none() {
                if n > 0 || !found {
                    let current = self.listed_branch(provider, source, id).await?;
                    if current["updatedAt"] != branch["updatedAt"] {
                        return Err(unverified());
                    }
                    let latest = self.branch_page(id, 1, None).await?;
                    if latest.ids.first() != first.as_ref() || latest.revision != revision {
                        return Err(unverified());
                    }
                    if self.head(source).await? != turn {
                        return Err(stale());
                    }
                }
                return Ok(found);
            }
            let next = page.next.ok_or_else(unverified)?;
            if !cursors.insert(next.clone()) {
                return Err(unverified());
            }
            cursor = Some(next);
        }
        Err(unverified())
    }
    async fn export(&mut self, id: &str) -> Result<Value> {
        let mut cursor = Value::Null;
        let mut messages = Vec::new();
        let mut remaining = MAX_TEXT;
        let mut more = false;
        'pages: for _ in 0..32 {
            let page = self
                .ask(
                    "thread/items/list",
                    json!({"threadId":id,"limit":8,"sortDirection":"desc","cursor":cursor}),
                )
                .await?;
            let items = page["data"].as_array().ok_or_else(unsupported)?;
            for entry in items {
                let Some(mut line) = visible_text(&entry["item"]) else {
                    continue;
                };
                let n = line.chars().count();
                if n > remaining {
                    if messages.is_empty() {
                        line = line.chars().take(remaining).collect();
                        messages.push(line);
                    }
                    more = true;
                    break 'pages;
                }
                remaining = remaining.saturating_sub(n + 2);
                messages.push(line);
            }
            more = !page["nextCursor"].is_null();
            if !more {
                break;
            }
            if page["nextCursor"] == cursor || !page["nextCursor"].is_string() {
                return Err(unsupported());
            }
            cursor = page["nextCursor"].clone();
        }
        if messages.is_empty() {
            return Err(Error::conflict("未找到可复制的用户文字或最终回复。"));
        }
        messages.reverse();
        let note = if more {
            "（仅最近可见文字，内容有截断）\n\n"
        } else {
            ""
        };
        Ok(json!({"text":format!("{note}{}",messages.join("\n\n")),"partial":more}))
    }
}
fn visible_text(item: &Value) -> Option<String> {
    let (name, value) = match s(item, "type") {
        "userMessage" => (
            "用户",
            item["content"]
                .as_array()?
                .iter()
                .filter(|p| p["type"] == "text")
                .map(|p| s(p, "text"))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        "agentMessage" if item["phase"].is_null() || item["phase"] == "final_answer" => {
            ("助手", s(item, "text").to_owned())
        }
        _ => return None,
    };
    (!value.trim().is_empty()).then(|| format!("{}：{}", name, text(&value)))
}

fn receipt(rows: &Value, pick: &Pick, turn: &str, target: &str) -> Result<Option<String>> {
    Ok(rows
        .as_array()
        .ok_or_else(unverified)?
        .iter()
        .rev()
        .find(|r| r["source"] == pick.id && r["turn"] == turn && r["target"] == target)
        .map(|r| s(r, "id").to_owned()))
}
fn remember(core: &Core, pick: &Pick, turn: &str, target: &str, id: &str) -> Result<()> {
    let mut rows = core.db.get(RECEIPTS)?;
    let items = rows
        .as_array_mut()
        .ok_or_else(|| Error::conflict("对话索引无法读取。"))?;
    items.retain(|r| r["source"] != pick.id || r["target"] != target);
    items.push(json!({"source":pick.id,"turn":turn,"target":target,"id":id}));
    if items.len() > 256 {
        items.drain(..items.len() - 256);
    }
    core.db.set(RECEIPTS, &rows)
}
fn created(id: &str, existing: bool, warning: &str) -> Value {
    json!({"id":id,"existing":existing,"warning":warning})
}
async fn execute(
    client: &mut Client<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    core: &Core,
    ctx: &Context,
    op: Action,
    sent: &mut bool,
) -> Result<Value> {
    let state = &core.accounts.0.conversations;
    let pick = match &op {
        Action::List { cursor, query } => {
            let mut params = list_args(ctx.source());
            if let Some(cursor) = cursor {
                params["cursor"] = json!(cursor);
            }
            if let Some(id) = query
                .strip_prefix("codex://threads/")
                .or_else(|| valid(query).then_some(query.as_str()))
            {
                if !valid(id) {
                    return Err(Error::bad("对话链接不是有效的 Codex 会话编号。"));
                }
                params["includedThreadIds"] = json!([id]);
            } else if !query.is_empty() {
                params["searchTerm"] = json!(query);
            }
            let page = client.ask("thread/list", params).await?;
            ctx.check(core)?;
            return state.lock().list(ctx, &page, query);
        }
        Action::Continue(p) | Action::Transcript(p) => p,
    };
    let row = client
        .find(ctx.source(), &pick.id)
        .await?
        .ok_or_else(stale)?;
    if row["updatedAt"] != pick.updated || row["status"]["type"] == "active" {
        return Err(stale());
    }
    if matches!(op, Action::Continue(_))
        && !matches!(s(&row["status"], "type"), "idle" | "notLoaded")
    {
        return Err(stale());
    }
    let last = client.head(&pick.id).await?;
    if matches!(op, Action::Transcript(_)) {
        let result = client.export(&pick.id).await?;
        ctx.check(core)?;
        if client.head(&pick.id).await? != last {
            return Err(stale());
        }
        return Ok(result);
    }
    let prior = receipt(&core.db.get(RECEIPTS)?, pick, &last, ctx.provider)?;
    if let Some(id) = prior.as_deref()
        && client
            .branch_contains(ctx.provider, &pick.id, id, &last)
            .await?
    {
        ctx.check(core)?;
        return Ok(created(id, true, ""));
    }
    let cfg = client
        .ask("config/read", json!({"includeLayers":false}))
        .await?;
    if !cfg["config"].is_object() {
        return Err(unsupported());
    }
    let current = cfg["config"]["model_provider"].as_str().unwrap_or("openai");
    if current != ctx.provider {
        return Err(stale());
    }
    ctx.check(core)?;
    // 固定已核对的末轮；不调用 turn/start，也不让持久目标在后台自动继续。
    *sent = true;
    let res = client
        .ask(
            "thread/fork",
            json!({"threadId":pick.id,"modelProvider":ctx.provider,
        "lastTurnId":last,"deferGoalContinuation":true,"excludeTurns":true}),
        )
        .await?;
    let branch = &res["thread"];
    let id = s(branch, "id");
    if !valid(id)
        || id == pick.id
        || prior.as_deref() == Some(id)
        || res["modelProvider"] != ctx.provider
        || !visible(branch, ctx.provider)
        || branch["forkedFromId"] != pick.id
    {
        return Err(unsupported());
    }
    if client.head(id).await? != last || client.find(ctx.provider, id).await?.is_none() {
        return Err(unsupported());
    }
    ctx.check(core)?;
    let stored = remember(core, pick, &last, ctx.provider, id).is_ok();
    let label = if ctx.provider == "openai" {
        "官方"
    } else {
        "API"
    };
    let mut warning = String::new();
    if prior.is_some() {
        warning.push_str("旧分支已不含所选末轮，已从原对话另建分支。旧分支保留不变。");
    }
    if !stored {
        warning.push_str("本地索引未保存，请保留下方对话链接。");
    }
    if client
        .ask(
            "thread/name/set",
            json!({"threadId":id,"name":format!("【{label}续聊】{}",title(&row))}),
        )
        .await
        .is_err()
    {
        warning.push_str("已创建，但未能设置标题。");
    }
    if !row["projectId"].is_null()
        && branch["projectId"] != row["projectId"]
        && client
            .ask(
                "thread/metadata/update",
                json!({"threadId":id,"projectId":row["projectId"]}),
            )
            .await
            .is_err()
    {
        warning.push_str("请在 Codex 手动选择项目。");
    }
    match client.head(&pick.id).await {
        Ok(now) if now != last => warning.push_str("原对话刚有新内容，本次只接续到已确认的轮次。"),
        Err(_) => warning.push_str("请核对原对话的最新一轮。"),
        _ => {}
    }
    Ok(created(id, false, &warning))
}
async fn run(
    core: &Core,
    binary: &Path,
    ctx: &Context,
    op: Action,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Value> {
    let home = core.home.join(".codex");
    let mut cmd = rpc::command(binary, &home, false);
    cmd.args(["-c", "check_for_update_on_startup=false"]);
    let mut child = cmd.spawn().map_err(|e| rpc::launch_error(e.kind()))?;
    let mut client = Client {
        reader: BufReader::new(child.stdout.take().ok_or_else(unsupported)?),
        writer: child.stdin.take().ok_or_else(unsupported)?,
        next: 0,
    };
    let mut sent = false;
    let result = tokio::select! {
        biased;
        _=cancel.cancelled()=>Err(Error::conflict("已停止对话操作。")),
        res=timeout(Duration::from_secs(45),async {
            client.init().await?;
            execute(&mut client,core,ctx,op,&mut sent).await
        })=>res.unwrap_or_else(|_|Err(Error::upstream("读取本机对话超时，请稍后刷新。"))),
    };
    let _ = timeout(Duration::from_millis(500), client.writer.shutdown()).await;
    drop(client);
    if timeout(Duration::from_secs(2), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    if sent && result.is_err() {
        core.accounts.0.conversations.lock().picks.clear();
        return Err(Error::conflict(UNKNOWN));
    }
    result
}
pub(super) async fn handle(core: &Core, name: &str, params: Value) -> Result<Value> {
    let manager = &core.accounts;
    let guard = manager.begin(core, false)?;
    let ctx = Context::from(&manager.live(core)?)?;
    let op = action(&manager.0.conversations.lock(), &ctx, name, &params)?;
    let binary = manager
        .binary(core)
        .ok_or_else(|| Error::missing(executable::MISSING))?;
    let _on_drop = guard.cancel.clone().drop_guard();
    let core = core.clone();
    tokio::spawn(async move {
        let _guard = guard;
        let _write = if matches!(op, Action::Continue(_)) {
            Some(core.changes.lock().await)
        } else {
            None
        };
        ctx.check(&core)?;
        super::ensure_running(&_guard.cancel)?;
        run(&core, &binary, &ctx, op, &_guard.cancel).await
    })
    .await?
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tokio::io::AsyncReadExt;

    fn setup() -> (tempfile::TempDir, Core, Context, Value) {
        let root = tempfile::tempdir().unwrap();
        let core = Core::isolated(root.path()).unwrap();
        let home = core.home.join(".codex");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("config.toml"),"model_provider='custom'\n[model_providers.custom]\nname='模拟'\nbase_url='http://127.0.0.1:1/v1'\n").unwrap();
        let ctx = Context::from(&core.accounts.live(&core).unwrap()).unwrap();
        let row = json!({"id":crate::id(),"name":"测试密钥 sk-test-placeholder","updatedAt":55,"modelProvider":"openai",
            "preview":"不公开正文","cwd":"私有路径","status":{"type":"notLoaded"}});
        (root, core, ctx, row)
    }
    fn choice(core: &Core, ctx: &Context, row: &Value, op: &str) -> Action {
        let mut selection = core.accounts.0.conversations.lock();
        let result = selection.list(ctx, &json!({"data":[row]}), "").unwrap();
        action(
            &selection,
            ctx,
            op,
            &json!({"ticket":result["items"][0]["ticket"],"confirm":true}),
        )
        .unwrap()
    }
    #[test]
    fn list_excludes_descendants_and_private_fields_and_invalidates_old_picks() {
        let (_r, core, ctx, row) = setup();
        let mut state = Selection::default();
        let mut data = vec![row.clone()];
        for (field, value) in [
            ("parentThreadId", json!(crate::id())),
            ("archived", json!(true)),
            ("attachedToThreadId", json!(crate::id())),
            ("ephemeral", json!(true)),
            ("modelProvider", json!("custom")),
            ("id", json!("bad id")),
        ] {
            let mut not_main = row.clone();
            not_main[field] = value;
            data.push(not_main);
        }
        let result = state
            .list(&ctx, &json!({"data":data,"nextCursor":"内部游标"}), "测试")
            .unwrap();
        assert_eq!(result["items"].as_array().unwrap().len(), 1);
        for private in [
            "私有路径",
            "不公开正文",
            "sk-test-placeholder",
            "内部游标",
            s(&row, "id"),
        ] {
            assert!(!result.to_string().contains(private));
        }
        let next = json!({"search":"测试","next":result["next"]});
        assert!(action(&state, &ctx, "threads", &next).is_ok());
        assert!(action(&state, &ctx, "threads", &json!({"next":result["next"]})).is_err());
        let req = json!({"ticket":result["items"][0]["ticket"],"confirm":true});
        assert!(action(&state, &ctx, "continue", &req).is_ok());
        assert!(
            action(
                &state,
                &ctx,
                "continue",
                &json!({"ticket":req["ticket"],"confirm":false})
            )
            .is_err()
        );
        assert!(
            action(
                &state,
                &ctx,
                "continue",
                &json!({"ticket":req["ticket"],"confirm":true,"provider":"x"})
            )
            .is_err()
        );
        assert!(
            action(
                &state,
                &ctx,
                "continue",
                &json!({"ticket":row["id"],"confirm":true})
            )
            .is_err()
        );
        let mut other = ctx.clone();
        other.account = "变更登录".into();
        assert!(action(&state, &other, "continue", &req).is_err());
        state.issued = Some(Instant::now() - Duration::from_secs(601));
        assert!(action(&state, &ctx, "continue", &req).is_err());
        fs::write(core.home.join(".codex/config.toml"), "model='新模型'\n").unwrap();
        assert!(ctx.check(&core).is_err());
    }
    async fn exchange(
        core: &Core,
        ctx: &Context,
        op: Action,
        replies: Vec<Value>,
    ) -> (Result<Value>, bool, Vec<Value>) {
        let input = replies
            .into_iter()
            .enumerate()
            .map(|(i, r)| json!({"id":i+1,"result":r}).to_string() + "\n")
            .collect::<String>();
        let (writer, mut read) = tokio::io::duplex(65536);
        let mut cli = Client {
            reader: BufReader::new(input.as_bytes()),
            writer,
            next: 0,
        };
        let mut sent = false;
        let result = execute(&mut cli, core, ctx, op, &mut sent).await;
        drop(cli);
        let mut written = String::new();
        read.read_to_string(&mut written).await.unwrap();
        let req: Vec<Value> = written
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(req.iter().all(|r| r["method"] != "turn/start"));
        for r in &req {
            if r["method"] == "thread/list" {
                assert_eq!(r["params"]["currentAccountOnly"], true);
            }
        }
        (result, sent, req)
    }
    #[tokio::test]
    async fn fork_checks_last_turn_and_reuses_only_verified_child() {
        let (_r, core, ctx, row) = setup();
        let branch = json!({"modelProvider":"custom","forkedFromId":row["id"],"id":crate::id(),
            "status":{"type":"notLoaded"},"updatedAt":18});
        let turn = json!({"data":[{"id":"turn-end","status":"completed"}],"nextCursor":null});
        let source = json!({"data":[row]});
        let target = json!({"data":[branch]});
        let op = choice(&core, &ctx, &row, "continue");
        let (result, sent, calls) = exchange(
            &core,
            &ctx,
            op,
            vec![
                source.clone(),
                turn.clone(),
                json!({"config":{"model_provider":"custom"}}),
                json!({"thread":branch,"modelProvider":"custom"}),
                turn.clone(),
                target.clone(),
                json!({}),
                turn.clone(),
            ],
        )
        .await;
        assert!(sent);
        let result = result.unwrap();
        assert_eq!(result["id"], branch["id"]);
        assert_eq!(result["existing"], false);
        assert_eq!(calls[3]["method"], "thread/fork");
        assert_eq!(
            calls[3]["params"],
            json!({"threadId":row["id"],"modelProvider":"custom","lastTurnId":"turn-end","excludeTurns":true,"deferGoalContinuation":true})
        );
        assert_eq!(calls[6]["params"]["threadId"], branch["id"]);
        assert!(!calls[6].to_string().contains("sk-test-placeholder"));
        let index = core.db.get(RECEIPTS).unwrap();
        assert_eq!(index[0].as_object().unwrap().len(), 4);
        let again = choice(&core, &ctx, &row, "continue");
        let (r, sent, calls) =
            exchange(&core, &ctx, again, vec![source, turn.clone(), target, turn]).await;
        assert_eq!(r.unwrap()["existing"], true);
        assert!(!sent);
        assert_eq!(calls.len(), 4);
    }
    #[tokio::test]
    async fn reverted_child_requires_a_new_fork_from_the_selected_turn() {
        let (_r, core, ctx, row) = setup();
        let branch = json!({"modelProvider":"custom","forkedFromId":row["id"],"id":crate::id(),
            "status":{"type":"notLoaded"},"updatedAt":18});
        let mut listed = branch.clone();
        listed["forkedFromId"] = Value::Null;
        let mut replacement = branch.clone();
        replacement["id"] = json!(crate::id());
        let source = json!({"data":[row]});
        let target = json!({"data":[listed]});
        let head = json!({"data":[{"id":"last","status":"completed"}],"nextCursor":null});
        let old = json!({"data":[{"id":"second","status":"completed"},{"id":"first","status":"completed"}],"nextCursor":null});
        let op = choice(&core, &ctx, &row, "continue");
        let Action::Continue(pick) = &op else {
            unreachable!()
        };
        remember(&core, pick, "last", ctx.provider, s(&branch, "id")).unwrap();
        let (result, sent, calls) = exchange(
            &core,
            &ctx,
            op,
            vec![
                source.clone(),
                head.clone(),
                target.clone(),
                json!({"thread":branch}),
                old,
                target,
                json!({"data":[{"id":"second","status":"completed"}],"nextCursor":"older"}),
                head.clone(),
                json!({"config":{"model_provider":"custom"}}),
                json!({"thread":replacement,"modelProvider":"custom"}),
                head.clone(),
                json!({"data":[replacement]}),
                json!({}),
                head.clone(),
            ],
        )
        .await;
        let result = result.unwrap();
        assert!(sent && result["existing"] == false);
        assert_eq!(result["id"], replacement["id"]);
        assert!(s(&result, "warning").contains("旧分支"));
        let mut forks = 0;
        for call in calls {
            let params = &call["params"];
            match s(&call, "method") {
                "thread/list" | "config/read" => {}
                "thread/read" => assert_eq!(params["includeTurns"], false),
                "thread/turns/list" => {
                    assert_eq!(params["itemsView"], "notLoaded");
                    assert_eq!(params["sortDirection"], "desc");
                }
                "thread/fork" => {
                    forks += 1;
                    assert_eq!(params["threadId"], row["id"]);
                    assert_eq!(params["lastTurnId"], "last");
                    assert_eq!(params["excludeTurns"], true);
                    assert_eq!(params["deferGoalContinuation"], true);
                }
                "thread/name/set" => assert_eq!(params["threadId"], replacement["id"]),
                _ => panic!("不应读取正文、发送消息或修改旧分支"),
            }
        }
        assert_eq!(forks, 1);
        let again = choice(&core, &ctx, &row, "continue");
        let newer = json!({"data":[{"id":"later","status":"completed"},{"id":"last","status":"completed"}],"nextCursor":null});
        let (r, sent, _) = exchange(
            &core,
            &ctx,
            again,
            vec![source, head, json!({"data":[replacement]}), newer],
        )
        .await;
        assert_eq!(r.unwrap(), created(s(&replacement, "id"), true, ""));
        assert!(!sent);
    }

    #[tokio::test]
    async fn branch_with_later_turns_can_reuse_an_older_page() {
        let (_root, core, ctx, row) = setup();
        let op = choice(&core, &ctx, &row, "continue");
        let Action::Continue(pick) = &op else {
            unreachable!()
        };
        let id = crate::id();
        remember(&core, pick, "last", ctx.provider, &id).unwrap();
        let source = json!({"data":[row]});
        let target = json!({"data":[{"id":id,"modelProvider":"custom","forkedFromId":row["id"],
            "status":{"type":"notLoaded"},"updatedAt":18}]});
        let tail = json!({"data":[{"id":"last","status":"completed"}],"nextCursor":null});
        let first = json!({"data":[{"id":"newer","status":"completed","itemsView":"notLoaded"}],
            "nextCursor":"older","itemsRevision":"v1"});
        let last = json!({"data":[{"id":"last","status":"completed"}],"nextCursor":null,"itemsRevision":"v1"});
        let (result, sent, calls) = exchange(
            &core,
            &ctx,
            op,
            vec![
                source,
                tail.clone(),
                target.clone(),
                first.clone(),
                last,
                target,
                first,
                tail,
            ],
        )
        .await;
        assert_eq!(result.unwrap(), created(&id, true, ""));
        assert!(!sent);
        assert_eq!(calls[4]["params"]["cursor"], "older");
        assert!(
            calls
                .iter()
                .all(|c| matches!(s(c, "method"), "thread/list" | "thread/turns/list"))
        );
    }

    #[tokio::test]
    async fn unverified_busy_and_unstable_branches_never_fork() {
        let (_root, core, ctx, row) = setup();
        let id = crate::id();
        let op = choice(&core, &ctx, &row, "continue");
        let Action::Continue(pick) = &op else {
            unreachable!()
        };
        remember(&core, pick, "last", ctx.provider, &id).unwrap();
        let before = core.db.get(RECEIPTS).unwrap();
        let listed = |from: Value, status: &str| {
            json!({"data":[{"id":id,"modelProvider":"custom",
            "forkedFromId":from,"status":{"type":status},"updatedAt":18}]})
        };
        let target = || listed(row["id"].clone(), "notLoaded");
        let missing = || json!({"data":[{"id":"earlier","status":"completed"}],"nextCursor":null});
        let more = || json!({"data":[{"id":"later","status":"completed"}],"nextCursor":"previous"});
        let mut cases = vec![
            vec![],
            vec![json!({"data":[]})],
            vec![listed(json!(crate::id()), "idle")],
            vec![listed(Value::Null, "idle")],
            vec![
                listed(Value::Null, "idle"),
                json!({"thread":target()["data"][0]}),
                json!({"data":null}),
            ],
            vec![
                listed(Value::Null, "idle"),
                json!({"thread":listed(Value::Null,"idle")["data"][0]}),
            ],
            vec![listed(row["id"].clone(), "active")],
            vec![listed(row["id"].clone(), "systemError")],
            vec![target()],
            vec![
                target(),
                json!({"data":[{"id":"last","status":"inProgress"}],"nextCursor":null}),
            ],
            vec![
                target(),
                json!({"data":[{"id":"last","status":"completed","itemsView":"full"}],"nextCursor":null}),
            ],
            vec![target(), json!({"data":[]})],
            vec![target(), json!({"data":[],"nextCursor":"bad"})],
            vec![target(), more()],
            vec![
                target(),
                more(),
                json!({"data":[{"id":"other","status":"completed"}],"nextCursor":"previous"}),
            ],
            vec![
                target(),
                more(),
                json!({"data":[{"id":"later","status":"completed"}],"nextCursor":null}),
            ],
            vec![
                target(),
                more(),
                json!({"data":[{"id":"last","status":"completed"}],"nextCursor":null,"itemsRevision":"changed"}),
            ],
            vec![target(), missing(), target(), more()],
            vec![target(), missing(), target(), missing(), more()],
        ];
        let mut endless = vec![target()];
        endless.extend((0..MAX_BRANCH_PAGES).map(|n| {
            json!({"data":[{"id":format!("t{n}"),
            "status":"completed"}],"nextCursor":format!("c{n}")})
        }));
        cases.push(endless);
        for replies in cases {
            let op = choice(&core, &ctx, &row, "continue");
            let mut input = vec![
                json!({"data":[row]}),
                json!({"data":[{"id":"last","status":"completed"}]}),
            ];
            input.extend(replies);
            let (result, sent, calls) = exchange(&core, &ctx, op, input).await;
            let message = result.unwrap_err().message;
            assert!(message.contains("仅文字") || message.contains("刷新"));
            assert!(!sent && calls.len() <= MAX_BRANCH_PAGES + 3);
            assert!(calls.iter().all(|r| matches!(
                s(r, "method"),
                "thread/list" | "thread/turns/list" | "thread/read"
            )));
            assert_eq!(core.db.get(RECEIPTS).unwrap(), before);
        }
    }

    #[tokio::test]
    async fn active_or_changed_threads_never_fork() {
        let (_r, core, ctx, row) = setup();
        for (status, target) in [("inProgress", "custom"), ("completed", "openai")] {
            let op = choice(&core, &ctx, &row, "continue");
            let (r, sent, _) = exchange(
                &core,
                &ctx,
                op,
                vec![
                    json!({"data":[row]}),
                    json!({"data":[{"id":"turn","status":status}]}),
                    json!({"config":{"model_provider":target}}),
                ],
            )
            .await;
            assert!(r.is_err() && !sent);
        }
        let op = choice(&core, &ctx, &row, "continue");
        let mut unavailable = row.clone();
        unavailable["status"] = json!({"type":"systemError"});
        let (result, sent, calls) =
            exchange(&core, &ctx, op, vec![json!({"data":[unavailable]})]).await;
        assert!(result.is_err() && !sent);
        assert_eq!(calls.len(), 1);
        let op = choice(&core, &ctx, &row, "continue");
        let mut modified = row;
        modified["updatedAt"] = json!(99);
        let (r, sent, calls) = exchange(&core, &ctx, op, vec![json!({"data":[modified]})]).await;
        assert!(r.is_err() && !sent);
        assert_eq!(calls.len(), 1);
    }
    #[tokio::test]
    async fn transcript_paginates_in_order_and_omits_nonvisible_items() {
        let (_r, core, ctx, row) = setup();
        let turn = json!({"data":[{"id":"last","status":"completed"}]});
        let op = choice(&core, &ctx, &row, "transcript");
        let (r,sent,calls)=exchange(&core,&ctx,op,vec![
            json!({"data":[row]}),turn.clone(),
            json!({"data":[{"item":{"type":"agentMessage","text":"答复","phase":"final_answer"}},{"item":{"type":"agentMessage","text":"不公开","phase":"commentary"}},{"item":{"type":"reasoning","text":"不公开"}}],"nextCursor":"next"}),
            json!({"data":[{"item":{"type":"userMessage","content":[{"type":"localImage","path":"不公开"},{"type":"text","text":"问题"}]}},{"item":{"type":"commandExecution","text":"不公开"}}]}),turn
        ]).await;
        assert!(!sent);
        assert_eq!(calls[3]["params"]["cursor"], "next");
        assert_eq!(
            r.unwrap(),
            json!({"text":"用户：问题\n\n助手：答复","partial":false})
        );
        assert_eq!(core.db.get(RECEIPTS).unwrap(), json!([]));
    }
}
