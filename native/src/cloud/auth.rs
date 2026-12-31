use super::{MAX_ID, fields, http, malformed, newapi, views};
use crate::{Core, Error, Result};
use chrono::Utc;
use parking_lot::Mutex;
use reqwest::header::{HeaderMap, SET_COOKIE};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

const SESSION: &str = "phuketSession";
type RefreshResult = std::result::Result<(), (u16, String, String)>;

#[derive(Default)]
struct State {
    // 换号、注销和令牌轮换分开计数。旧请求只允许跟随同一账号的一次令牌更新。
    epoch: u64,
    rotation: u64,
    binding: Option<[u8; 32]>,
    refreshing: Option<watch::Receiver<Option<RefreshResult>>>,
    // 验证中的流程只在内存里保存，界面拿到的是本机一次性引用。
    pending: Option<(String, String, newapi::Challenge)>,
    discovery: Option<(String, Instant, Option<newapi::Site>)>,
}

#[derive(Default, Clone)]
pub struct Cloud(Arc<Mutex<State>>);

fn changed() -> Error {
    Error::conflict("账号会话已变更，请重试。")
}

fn login_required() -> Error {
    Error::new(401, "LOGIN_REQUIRED", "请先登录 PhuketAI 账号。")
}

fn credential(v: &Value) -> Option<&str> {
    let raw = v.as_str()?;
    if raw.contains(['\r', '\n']) {
        return None;
    }
    let s = raw.trim();
    (!s.is_empty()
        && s.len() <= 16384
        && !s.to_ascii_lowercase().starts_with("sk-")
        && !s.chars().any(char::is_control))
    .then_some(s)
}

// 同一数据库也可能由另一窗口更新。只记住凭据指纹，旧请求不能清除或复用后来登录的账户。
fn binding(value: &Value) -> Option<[u8; 32]> {
    let token = credential(&value["token"])?;
    let mut tag = Sha256::new();
    tag.update(token.as_bytes());
    if value["backend"] == "newapi" {
        tag.update([1]);
        tag.update(value["origin"].as_str()?.as_bytes());
        tag.update(value["account"]["id"].as_i64()?.to_le_bytes());
    }
    tag.update([0]);
    tag.update(
        value["refreshToken"]
            .as_str()
            .unwrap_or_default()
            .as_bytes(),
    );
    Some(tag.finalize().into())
}

fn new_epoch(state: &mut State, identity: Option<[u8; 32]>) {
    state.epoch = state.epoch.wrapping_add(1);
    state.rotation = 0;
    state.binding = identity;
    state.refreshing = None;
    state.pending = None;
}

fn replace(core: &Core, state: &mut State, value: &Value) -> Result<()> {
    core.db.set(SESSION, value)?;
    new_epoch(state, binding(value));
    Ok(())
}

pub(super) async fn logout(core: &Core) -> Result<Value> {
    let prior = {
        let mut state = core.cloud.0.lock();
        let current = core.db.get(SESSION)?;
        replace(core, &mut state, &Value::Null)?;
        current
    };
    if prior["backend"] == "newapi" && prior["renewable"] == true {
        // 先清除本机登录。远端不可用也不恢复凭据，更不注销其他设备。
        let result =
            tokio::time::timeout(Duration::from_secs(8), newapi::logout(core, &prior)).await;
        if !matches!(result, Ok(Ok(()))) {
            return Err(Error::new(
                502,
                "LOGOUT_LOCAL_ONLY",
                "本机已退出，未能确认网站会话已撤销，可在官网检查登录设备。",
            ));
        }
    }
    Ok(Value::Null)
}

// 两套站点都是从 1 开始分配用户编号。仅本机状态和对账索引分区，真实编号用于接口及展示。
pub(crate) fn session_owner(data: &Value) -> Option<i64> {
    let id = data["account"]["id"].as_i64()?;
    if data["backend"] == "newapi" {
        (1..(1_i64 << 52))
            .contains(&id)
            .then_some(id | (1_i64 << 52))
    } else {
        Some(id)
    }
}

fn hide_credentials(view: &mut Value, session: &Value) {
    for name in ["token", "refreshToken"] {
        if let Some(value) = session[name].as_str() {
            views::hide_echo(view, value);
            if let Some(cookie) = value.strip_prefix("cookie:") {
                for (_, part) in cookie.split(';').filter_map(|s| s.split_once('=')) {
                    views::hide_echo(view, part.trim());
                }
            }
        }
    }
}

fn display(core: &Core, session: &Value) -> Value {
    let authenticated = credential(&session["token"]).is_some();
    let account = if authenticated {
        views::account(&session["account"])
    } else {
        None
    };
    let mut displayed =
        json!({"authenticated": authenticated, "account": account, "baseUrl": core.base_url});
    if session["backend"] == "newapi" {
        displayed["backend"] = json!("newapi");
        displayed["account"] =
            if authenticated && session["origin"] == core.base_url.trim_end_matches('/') {
                views::pick(
                    &session["account"],
                    "id username email group balance usedQuota requests status quotaUnit",
                )
            } else {
                displayed["authenticated"] = json!(false);
                Value::Null
            };
    }
    hide_credentials(&mut displayed["account"], session);
    displayed
}

pub(super) fn status(core: &Core) -> Result<Value> {
    let state = core.cloud.0.lock();
    let mut status = display(core, &core.db.get(SESSION)?);
    if status["authenticated"] != true
        && state.discovery.as_ref().is_some_and(|(url, until, site)| {
            url == &core.base_url && Instant::now() < *until && site.is_some()
        })
    {
        status["backend"] = json!("newapi");
    }
    Ok(status)
}

/// 固定一次多步骤操作所使用的登录代次，防止跨账号读取分组或写入密钥。
pub(crate) struct Session<'a> {
    pub core: &'a Core,
    pub signed_in: bool,
    epoch: u64,
    newapi: bool,
}

impl<'a> Session<'a> {
    pub fn open(core: &'a Core) -> Result<Self> {
        let mut state = core.cloud.0.lock();
        let saved = core.db.get(SESSION)?;
        let newapi = saved["backend"] == "newapi";
        if newapi
            && (saved["origin"] != core.base_url.trim_end_matches('/') || binding(&saved).is_none())
        {
            return Err(changed());
        }
        if !newapi
            && saved["token"]
                .as_str()
                .is_some_and(|s| s.starts_with("newapi:"))
        {
            return Err(changed());
        }
        let identity = binding(&saved);
        if state.binding != identity {
            new_epoch(&mut state, identity);
        }
        let signed_in = identity.is_some();
        Ok(Self {
            core,
            signed_in,
            epoch: state.epoch,
            newapi,
        })
    }

    pub fn is_newapi(&self) -> bool {
        self.newapi
    }

    async fn site(&self, force: bool) -> Result<Option<newapi::Site>> {
        if !force
            && let Some((url, until, site)) = &self.core.cloud.0.lock().discovery
            && url == &self.core.base_url
            && Instant::now() < *until
        {
            return Ok(*site);
        }
        let result = newapi::probe(self.core).await?;
        let mut state = self.core.cloud.0.lock();
        self.current(&state)?;
        state.discovery = Some((
            self.core.base_url.clone(),
            Instant::now() + Duration::from_secs(300),
            result,
        ));
        Ok(result)
    }

    pub async fn public_newapi(&self) -> Result<bool> {
        if self.signed_in {
            return Ok(self.newapi);
        }
        match self.site(false).await {
            Ok(site) => Ok(site.is_some()),
            Err(e) if e.status == 502 => {
                self.check()?;
                Ok(self
                    .core
                    .cloud
                    .0
                    .lock()
                    .discovery
                    .as_ref()
                    .is_some_and(|(url, _, site)| url == &self.core.base_url && site.is_some()))
            }
            Err(e) => Err(e),
        }
    }

    pub(super) async fn panel_unit(&self) -> Result<f64> {
        if self.is_newapi() && self.signed_in {
            return self.quota_unit();
        }
        self.site(false)
            .await?
            .map(|s| s.unit)
            .ok_or_else(newapi::unsupported)
    }

    pub fn required(core: &'a Core) -> Result<Self> {
        let session = Self::open(core)?;
        if !session.signed_in {
            return Err(login_required());
        }
        Ok(session)
    }

    fn current(&self, state: &State) -> Result<Value> {
        if state.epoch != self.epoch {
            return Err(changed());
        }
        let value = self.core.db.get(SESSION)?;
        if state.binding != binding(&value) {
            return Err(changed());
        }
        Ok(value)
    }

    pub fn with_current<T>(&self, f: impl FnOnce(&Value) -> Result<T>) -> Result<T> {
        let state = self.core.cloud.0.lock();
        let session = self.current(&state)?;
        f(&session)
    }

    pub fn check(&self) -> Result<()> {
        if self.newapi {
            return self.with_current(|_| Ok(()));
        }
        if self.core.cloud.0.lock().epoch != self.epoch {
            return Err(changed());
        }
        Ok(())
    }

    // 返回请求所用的令牌、轮换编号及是否已经刷新。锁只保护短暂的数据库读写。
    pub(super) async fn access(&self, rejected: Option<u64>) -> Result<(String, u64, bool)> {
        let mut receiver = {
            let mut state = self.core.cloud.0.lock();
            let session = self.current(&state)?;
            let access = credential(&session["token"]).ok_or_else(login_required)?;
            if rejected.is_some_and(|n| n != state.rotation) {
                return Ok((access.to_owned(), state.rotation, true));
            }
            let refreshable = if self.newapi {
                session["renewable"] == true
            } else {
                credential(&session["refreshToken"]).is_some()
            };
            let expires_soon = session["expiresAt"]
                .as_i64()
                .is_some_and(|at| Utc::now().timestamp_millis() >= at.saturating_sub(60_000));
            if let Some(in_flight) = &state.refreshing {
                in_flight.clone()
            } else if !refreshable || (!expires_soon && rejected.is_none()) {
                if rejected.is_some() {
                    replace(self.core, &mut state, &Value::Null)?;
                    return Err(login_required());
                }
                return Ok((access.to_owned(), state.rotation, false));
            } else {
                let (sender, receiver) = watch::channel(None);
                state.refreshing = Some(receiver.clone());
                let core = self.core.clone();
                let epoch = self.epoch;
                // 调用方取消或超时不会让同时等待的轮询请求重复换取刷新令牌。
                tokio::spawn(async move {
                    let result = refresh(&core, epoch, session)
                        .await
                        .map_err(|e| (e.status, e.code, e.message));
                    let mut state = core.cloud.0.lock();
                    if state.epoch == epoch {
                        state.refreshing = None;
                    }
                    sender.send_replace(Some(result));
                });
                receiver
            }
        };
        receiver
            .wait_for(Option::is_some)
            .await
            .map_err(|_| changed())?
            .clone()
            .ok_or_else(changed)?
            .map_err(|(status, code, reason)| Error::new(status, &code, reason))?;
        let state = self.core.cloud.0.lock();
        let session = self.current(&state)?;
        let token = credential(&session["token"]).ok_or_else(changed)?;
        Ok((token.to_owned(), state.rotation, true))
    }

    pub async fn request(
        &self,
        method: &str,
        route: &str,
        params: &Value,
        allow_agreement: bool,
    ) -> Result<Value> {
        http::validate_route(method, route, params)?;
        if self.newapi {
            return Err(newapi::unsupported());
        }
        if !self.signed_in {
            let (data, _) = http::call(self.core, None, method, route, params).await?;
            self.check()?;
            return Ok(http::unwrap_data(data));
        }
        let (mut token, mut rotation, mut refreshed) = self.access(None).await?;
        let mut retry_agreement = allow_agreement;
        loop {
            self.check()?;
            let response = http::call(self.core, Some(&token), method, route, params).await;
            self.with_current(|_| Ok(()))?;
            match response {
                Ok((raw, _)) => return Ok(http::unwrap_data(raw)),
                Err(e) if e.status == 401 && !refreshed => {
                    (token, rotation, refreshed) = self.access(Some(rotation)).await?;
                }
                Err(e) if e.status == 423 && retry_agreement => {
                    retry_agreement = false;
                    agreement(self, &token, true).await?;
                    let state = self.core.cloud.0.lock();
                    let active = self.current(&state)?;
                    token = credential(&active["token"]).ok_or_else(changed)?.to_owned();
                    rotation = state.rotation;
                }
                Err(e) => return Err(e),
            }
        }
    }

    pub async fn get(&self, route: &str, query: &Value) -> Result<Value> {
        self.request("GET", route, query, true).await
    }
}

async fn agreement(session: &Session<'_>, token: &str, accept: bool) -> Result<()> {
    let core = session.core;
    session.check()?;
    let (raw, _) = http::call(core, Some(token), "GET", "user/agreement", &Value::Null).await?;
    let agreement = http::unwrap_data(raw);
    if agreement["required"] == true
        && let Some(revision) = agreement["revision"].as_str().filter(|s| !s.is_empty())
    {
        if !accept {
            return Err(Error::new(
                423,
                "USER_AGREEMENT_REQUIRED",
                "请先确认平台服务协议。",
            ));
        }
        session.with_current(|_| Ok(()))?;
        let params = json!({"revision": revision,"accepted":true, "language":"zh"});
        http::call(core, Some(token), "POST", "user/agreement/accept", &params).await?;
    }
    Ok(())
}

fn expiry(seconds: Option<f64>) -> i64 {
    let now = Utc::now().timestamp_millis();
    let seconds = seconds.unwrap_or(3600.0).floor().max(60.0);
    if seconds > ((MAX_ID - now) / 1000) as f64 {
        return now + 3_600_000;
    }
    now + seconds as i64 * 1000
}

fn credentials(data: &Value, headers: &HeaderMap) -> Option<Value> {
    let sources = [&data["data"], data];
    let field = |names: &[&str]| {
        sources
            .iter()
            .find_map(|row| names.iter().find_map(|k| credential(&row[*k])))
    };
    let token = field(&["access_token", "accessToken", "token"])
        .map(str::to_owned)
        .or_else(|| {
            let cookies: Vec<_> = headers
                .get_all(SET_COOKIE)
                .iter()
                .filter_map(|v| {
                    v.to_str()
                        .ok()?
                        .split(';')
                        .next()
                        .map(str::trim)
                        .filter(|v| v.contains('='))
                })
                .collect();
            if let Some(encoded) = cookies.iter().find_map(|v| {
                let (name, value) = v.split_once('=')?;
                (matches!(
                    name.to_ascii_lowercase().as_str(),
                    "token" | "jwt" | "access_token"
                ) && !value.is_empty())
                .then_some(value)
            }) {
                let decoded = percent_encoding::percent_decode_str(encoded)
                    .decode_utf8()
                    .ok()?;
                return credential(&json!(decoded)).map(str::to_owned);
            }
            (!cookies.is_empty()).then(|| format!("cookie:{}", cookies.join("; ")))
        })?;
    let seconds = sources.iter().find_map(|row| {
        ["expires_in", "expiresIn"]
            .iter()
            .find_map(|key| views::number(&row[*key]))
    });
    let mut next = json!({"token": token, "expiresAt": expiry(seconds)});
    if let Some(refresh) = field(&["refresh_token", "refreshToken"]) {
        next["refreshToken"] = json!(refresh);
    }
    Some(next)
}

fn profile(data: &Value) -> Option<Value> {
    views::account(&data["data"]["user"]).or_else(|| views::account(&data["user"]))
}

fn same_user(old: &Value, new: &Value) -> bool {
    match (old["id"].as_i64(), new["id"].as_i64()) {
        (Some(a), Some(b)) if a > 0 && b > 0 => a == b,
        _ => true,
    }
}

async fn refresh(core: &Core, epoch: u64, previous: Value) -> Result<()> {
    if previous["backend"] == "newapi" {
        let refreshed = newapi::refresh(core, &previous).await;
        let mut state = core.cloud.0.lock();
        let current = core.db.get(SESSION)?;
        if state.epoch != epoch || binding(&current) != binding(&previous) {
            return Err(changed());
        }
        let next = match refreshed {
            Ok(next) => next,
            Err(e) => {
                if e.status == 401 {
                    replace(core, &mut state, &Value::Null)?;
                }
                return Err(e);
            }
        };
        core.db.set(SESSION, &next)?;
        state.binding = binding(&next);
        state.rotation = state.rotation.wrapping_add(1);
        return Ok(());
    }
    let body = json!({"refresh_token": credential(&previous["refreshToken"]).ok_or_else(changed)?});
    let response = http::call(core, None, "POST", "auth/refresh", &body).await;
    let mut state = core.cloud.0.lock();
    let active = core.db.get(SESSION)?;
    let current = state.epoch == epoch
        && active["token"] == previous["token"]
        && active["refreshToken"] == previous["refreshToken"];
    let (data, headers) = match response {
        Err(e) => {
            // 只有刷新端明确拒绝，才清除同一个旧会话。网络中断时保留凭据。
            if current && e.status == 401 {
                replace(core, &mut state, &Value::Null)?;
            }
            return Err(e);
        }
        Ok(result) => result,
    };
    if !current {
        return Err(changed());
    }
    let mut next = credentials(&data, &headers).ok_or_else(malformed)?;
    if next.get("refreshToken").is_none() {
        next["refreshToken"] = active["refreshToken"].clone();
    }
    let mut account = profile(&data).unwrap_or_else(|| active["account"].clone());
    hide_credentials(&mut account, &active);
    hide_credentials(&mut account, &next);
    next["account"] = account;
    if !same_user(&active["account"], &next["account"]) {
        return Err(changed());
    }
    core.db.set(SESSION, &next)?;
    state.binding = binding(&next);
    state.rotation = state.rotation.wrapping_add(1);
    Ok(())
}

pub(super) async fn account(core: &Core) -> Result<Value> {
    let session = Session::required(core)?;
    account_for(&session).await
}

pub(super) async fn account_for(session: &Session<'_>) -> Result<Value> {
    let core = session.core;
    let mut profile = if session.is_newapi() {
        newapi::profile(session).await?
    } else {
        let raw = session.get("auth/me", &Value::Null).await?;
        views::account(&raw).ok_or_else(malformed)?
    };
    session.with_current(|current| {
        hide_credentials(&mut profile, current);
        if !same_user(&current["account"], &profile) {
            return Err(changed());
        }
        // 只读状态轮询不重新写入登录信息；仅在服务端资料确实变更时更新缓存。
        if current["account"] != profile {
            let mut value = current.clone();
            value["account"] = profile.clone();
            core.db.set(SESSION, &value)?;
        }
        Ok(profile)
    })
}

fn invisible(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}')
}

fn normalize_token(raw: &str) -> String {
    let filtered: String = raw
        .chars()
        .filter(|&c| !invisible(c) && (!c.is_control() || c.is_ascii_whitespace()))
        .collect();
    let mut value = filtered.trim();
    for _ in 0..8 {
        let old = value;
        if value.len() >= 2
            && matches!(value.as_bytes()[0], b'"' | b'\'' | 96)
            && value.as_bytes().first() == value.as_bytes().last()
        {
            value = value[1..value.len() - 1].trim();
        }
        if let Some((name, token)) = value.split_once('=')
            && matches!(
                name.trim().to_ascii_lowercase().as_str(),
                "auth_token" | "access_token"
            )
        {
            value = token.trim();
        }
        if value
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case("bearer"))
            && (value.len() == 6 || value[6..].starts_with(char::is_whitespace))
        {
            value = value[6..].trim();
        }
        if value == old {
            break;
        }
    }
    value
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

fn reject_api_key(value: &str) -> Result<()> {
    if value.trim().to_ascii_lowercase().starts_with("sk-") {
        return Err(Error::bad(
            "您输入的是 API 密钥（sk-...），不是账号登录凭据。请在供应商设置中使用 API 密钥。",
        ));
    }
    Ok(())
}

fn login_field<'a>(params: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    params[key]
        .as_str()
        .filter(|v| v.encode_utf16().count() <= max && !v.is_empty())
        .ok_or_else(|| Error::bad("登录凭据为空、过长或格式不正确。"))
}

fn password_body(p: &Value) -> Result<Value> {
    let raw = login_field(
        p,
        if p.get("username").is_some() {
            "username"
        } else {
            "email"
        },
        4096,
    )?
    .replace('＠', "@");
    let filtered: String = raw
        .chars()
        .filter(|&c| !invisible(c) && !c.is_control() && !matches!(c, '\u{a0}' | '\u{3000}'))
        .collect();
    let email = filtered.trim();
    let password: String = login_field(p, "password", 4096)?
        .chars()
        .filter(|&c| !invisible(c) && !matches!(c, '\r' | '\n'))
        .collect();
    reject_api_key(email)?;
    reject_api_key(&password)?;
    if p.get("username").is_some() && !email.contains('@') {
        if email.is_empty()
            || email.encode_utf16().count() > 128
            || email.contains(char::is_whitespace)
            || email.contains("://")
            || password.is_empty()
        {
            return Err(Error::bad("请填写有效的用户名或邮箱和密码。"));
        }
        return Ok(json!({"username":email,"password":password}));
    }
    let valid = email.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty()
            && !domain.contains('@')
            && domain
                .rsplit_once('.')
                .is_some_and(|(left, right)| !left.is_empty() && !right.is_empty())
    });
    if !valid || email.contains(char::is_whitespace) || email.encode_utf16().count() > 320 {
        return Err(Error::bad("请输入有效的邮箱地址。"));
    }
    if password.is_empty() {
        return Err(Error::bad("请输入密码。"));
    }
    Ok(json!({"email":email,"password":password}))
}

/// 仅处理用户在原生窗口明确粘贴的授权文本，不接受任意登录文件、Cookie 或端点。
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SuppliedTokens {
    #[serde(alias = "token", alias = "auth_token", alias = "accessToken")]
    access_token: String,
    #[serde(default, alias = "refreshToken")]
    refresh_token: Option<String>,
    #[serde(default, alias = "expiresIn")]
    expires_in: Option<Value>,
    #[serde(default, alias = "tokenType")]
    token_type: Option<String>,
}

fn bearer_text(s: &str) -> bool {
    let base = s.trim_end_matches('=');
    !base.is_empty()
        && !base.starts_with('/')
        && !base.starts_with("../")
        && !base.starts_with("./")
        && s.len() <= 16384
        && base
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._~+/".contains(&c))
}

fn supplied_login(p: &Value) -> Result<Value> {
    let raw =
        login_field(p, "token", 33_536)?.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
    let tokens = if raw.starts_with('{') {
        let supplied: SuppliedTokens = serde_json::from_str(raw).map_err(|_| {
            Error::bad("授权文本格式不正确。仅接受账号令牌及可选的刷新令牌、有效期和令牌类型。")
        })?;
        if supplied
            .token_type
            .as_deref()
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("bearer"))
        {
            return Err(Error::bad("只接受 Bearer 类型的账号授权。"));
        }
        supplied
    } else {
        SuppliedTokens {
            access_token: raw.to_owned(),
            refresh_token: None,
            expires_in: None,
            token_type: None,
        }
    };
    let token = normalize_token(&tokens.access_token);
    reject_api_key(&token)?;
    if !bearer_text(&token) {
        return Err(Error::bad(
            "请仅粘贴 PhuketAI 登录令牌，不要输入 Cookie、网址、文件路径或其他应用的登录信息。",
        ));
    }
    let seconds = tokens
        .expires_in
        .as_ref()
        .map(|v| {
            views::number(v)
                .filter(|n| *n > 0.)
                .ok_or_else(|| Error::bad("令牌有效期应为正数秒。"))
        })
        .transpose()?;
    let mut value = json!({"token":token,"expiresAt":expiry(seconds)});
    if tokens.refresh_token.is_some() && p.get("refreshToken").is_some() {
        return Err(Error::bad("授权文本中已有刷新令牌，请勿重复填写。"));
    }
    let refresh = match p.get("refreshToken") {
        Some(v) => Some(credential(v).ok_or_else(|| Error::bad("请输入有效的刷新令牌。"))?),
        None => tokens.refresh_token.as_deref(),
    };
    if let Some(raw) = refresh {
        let key = raw.trim();
        if raw.contains(['\r', '\n'])
            || !bearer_text(key)
            || key.to_ascii_lowercase().starts_with("sk-")
        {
            return Err(Error::bad(
                "刷新令牌无效，不能使用 API 密钥、Cookie 或网址。",
            ));
        }
        value["refreshToken"] = json!(key);
    }
    Ok(value)
}

pub(super) async fn login(core: &Core, p: &Value) -> Result<Value> {
    fields(
        p,
        &[
            "email",
            "username",
            "password",
            "totpCode",
            "tempToken",
            "token",
            "refreshToken",
            "acceptAgreement",
        ],
    )?;
    let has = |k: &str| p.get(k).is_some();
    if has("acceptAgreement") && !p["acceptAgreement"].is_boolean() {
        return Err(Error::bad("服务协议确认参数必须是布尔值。"));
    }
    if has("email") && has("username")
        || (has("email") || has("username")) != has("password")
        || has("tempToken") != has("totpCode")
        || [has("password"), has("tempToken"), has("token")]
            .into_iter()
            .filter(|v| *v)
            .count()
            != 1
        || (has("refreshToken") && !has("token"))
    {
        return Err(Error::bad(
            "请选择用户名或邮箱密码、两步验证或 Token 登录，不能混用凭据。",
        ));
    }
    let before = Session::open(core)?;
    if has("tempToken")
        && p["tempToken"]
            .as_str()
            .is_some_and(|s| s.starts_with("newapi-challenge:"))
    {
        let code = login_field(p, "totpCode", 32)?.trim();
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::bad("请输入 6 位动态验证码。"));
        }
        let (handle, origin, pending) =
            {
                let mut state = core.cloud.0.lock();
                before.current(&state)?;
                if !state.pending.as_ref().is_some_and(|(h, url, _)| {
                    p["tempToken"] == h.as_str() && url == &core.base_url
                }) {
                    return Err(Error::bad("本次登录验证已失效，请重新登录。"));
                }
                state.pending.take().ok_or_else(changed)?
            };
        let result = newapi::finish_challenge(core, &pending, code).await;
        if let Err(e) = result {
            let mut state = core.cloud.0.lock();
            before.current(&state)?;
            if state.pending.is_none() && pending.expires > Utc::now().timestamp() {
                state.pending = Some((handle, origin, pending));
            }
            return Err(e);
        }
        return store_login(&before, result?, p);
    }
    let mut input = if has("token") {
        supplied_login(p)?
    } else if has("password") {
        password_body(p)?
    } else {
        Value::Null
    };
    if !input.is_null() {
        let site = before.site(true).await?;
        before.with_current(|_| Ok(()))?;
        if let Some(site) = site {
            // 旧站兼容粘贴时的不可见字符；新站登录必须对原始口令做加密和校验。
            if has("password") {
                input["password"] = p["password"].clone();
            }
            return match newapi::authenticate(core, site, input, has("token")).await? {
                newapi::Outcome::Signed(value) => store_login(&before, value, p),
                newapi::Outcome::Pending(challenge) => {
                    let handle = format!("newapi-challenge:{}", crate::id());
                    let mut state = core.cloud.0.lock();
                    before.current(&state)?;
                    state.pending = Some((handle.clone(), core.base_url.clone(), challenge));
                    Ok(
                        json!({"authenticated":false,"backend":"newapi","baseUrl":core.base_url,"account":null,
                        "requires2fa":true,"tempToken":handle,"maskedEmail":""}),
                    )
                }
            };
        }
        if input.get("username").is_some() {
            return Err(Error::bad("当前站点仍使用旧版登录，请改用邮箱。"));
        }
        if input["token"]
            .as_str()
            .is_some_and(|s| s.starts_with("nap_"))
        {
            return Err(Error::bad("当前站点未启用新版个人访问令牌登录。"));
        }
    }
    let accept = p["acceptAgreement"] != false;
    let mut fallback = None;
    let mut session = if has("token") {
        input
    } else {
        let (route, body) = if has("tempToken") {
            let temp =
                credential(&p["tempToken"]).ok_or_else(|| Error::bad("两步验证需要临时令牌。"))?;
            let code = login_field(p, "totpCode", 32)?.trim();
            if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::bad("请输入 6 位动态验证码。"));
            }
            (
                "auth/login/2fa",
                json!({"temp_token":temp,"totp_code":code}),
            )
        } else {
            ("auth/login", input)
        };
        let (data, headers) = http::call(core, None, "POST", route, &body).await?;
        let challenge = &data["data"];
        if route == "auth/login" && challenge["requires_2fa"] == true {
            let temp = credential(&challenge["temp_token"]).ok_or_else(malformed)?;
            let masked = challenge["user_email_masked"]
                .as_str()
                .or(body["email"].as_str());
            before.with_current(|_| Ok(()))?;
            return Ok(
                json!({"authenticated":false,"baseUrl":core.base_url,"account":null,
                "requires2fa":true,"tempToken":temp,"maskedEmail":masked}),
            );
        }
        fallback = profile(&data);
        credentials(&data, &headers)
            .ok_or_else(|| Error::new(401, "LOGIN_FAILED", "登录未返回有效的账号会话。"))?
    };
    let token = credential(&session["token"]).ok_or_else(malformed)?;
    before.with_current(|_| Ok(()))?;
    if let Err(e) = agreement(&before, token, accept).await
        && e.status == 423
        && !accept
    {
        return Err(e);
    }
    before.check()?;
    let get_me = || http::call(core, Some(token), "GET", "auth/me", &Value::Null);
    let mut result = get_me().await;
    if result.as_ref().is_err_and(|e| e.status == 423) {
        agreement(&before, token, accept).await?;
        result = get_me().await;
    }
    let mut account = match result
        .and_then(|(v, _)| views::account(&http::unwrap_data(v)).ok_or_else(malformed))
    {
        Ok(info) => info,
        Err(e) if e.status == 502 => fallback.ok_or(e)?,
        Err(e) => return Err(e),
    };
    hide_credentials(&mut account, &session);
    session["account"] = account;
    store_login(&before, session, p)
}

fn store_login(before: &Session<'_>, mut session: Value, p: &Value) -> Result<Value> {
    let core = before.core;
    for name in ["password", "tempToken", "totpCode"] {
        if let Some(raw) = p[name].as_str() {
            views::hide_echo(&mut session["account"], raw);
        }
    }
    let mut state = core.cloud.0.lock();
    before.current(&state)?;
    replace(core, &mut state, &session)?;
    Ok(display(core, &session))
}
