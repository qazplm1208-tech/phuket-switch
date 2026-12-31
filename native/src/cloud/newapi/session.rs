//! 面板的访问凭据、会话编号及轮换 Cookie 作为同一条密文存放，不用于模型转发。
use super::{Core, Error, Result, Site, Value, http, malformed, password, wire};
use crate::{
    cloud::{MAX_ID, id_number, views},
    secure_store::{self, Purpose},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Utc;
use reqwest::header::{HeaderMap, SET_COOKIE};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::{Zeroize, Zeroizing};

const PREFIX: &str = "newapi:v1:";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Login {
    pub(crate) access: String,
    // 个人访问令牌不持有或管理任何浏览器会话。
    sid: Option<String>,
    cookie: Option<String>,
    origin: String,
    owner: i64,
}

impl Drop for Login {
    fn drop(&mut self) {
        self.access.zeroize();
        self.cookie.zeroize();
        self.sid.zeroize();
    }
}

fn invalid() -> Error {
    Error::new(
        401,
        "NEW_API_SESSION",
        "站点会话无效或无法在当前系统用户下读取，请重新登录。",
    )
}

fn origin(core: &Core) -> Result<String> {
    Ok(http::service(core)?.origin().ascii_serialization())
}

fn valid_bearer(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 8192
        && !value.to_ascii_lowercase().starts_with("sk-")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.~+/=".contains(&b))
}

fn cookie_matches(value: &str, sid: &str) -> bool {
    value.len() <= 512
        && value.split_once('.').is_some_and(|(id, rest)| {
            id == sid
                && !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_+/=".contains(&b))
        })
}

fn refresh_cookie(headers: &HeaderMap, sid: &str) -> Result<String> {
    let mut found = None;
    for header in headers.get_all(SET_COOKIE) {
        let Ok(raw) = header.to_str() else { continue };
        let mut fields = raw.split(';').map(str::trim);
        let Some(value) = fields
            .next()
            .and_then(|h| h.strip_prefix("new_api_refresh="))
        else {
            continue;
        };
        if found.is_some() || !cookie_matches(value, sid) {
            return Err(invalid());
        }
        for kv in fields.filter_map(|v| v.split_once('=')) {
            match kv.0.to_ascii_lowercase().as_str() {
                "max-age" if !kv.1.parse::<i64>().is_ok_and(|s| s > 0) => return Err(invalid()),
                "path" if !matches!(kv.1, "/api/user/auth" | "/api/user/auth/") => {
                    return Err(invalid());
                }
                _ => {}
            }
        }
        found = Some(value.to_owned());
    }
    found.ok_or_else(invalid)
}

impl Login {
    pub(super) fn scrub(&self, data: &mut Value) {
        views::hide_echo(data, &self.access);
        if let Some(cookie) = &self.cookie {
            views::hide_echo(data, cookie);
            if let Some((_, secret)) = cookie.split_once('.') {
                views::hide_echo(data, secret);
            }
        }
        if let Some(sid) = &self.sid {
            views::hide_echo(data, sid);
        }
    }

    pub(super) fn seal(
        &self,
        core: &Core,
        mut account: Value,
        until: Option<i64>,
    ) -> Result<Value> {
        if self.origin != origin(core)?
            || account["id"] != self.owner
            || !valid_bearer(&self.access)
        {
            return Err(invalid());
        }
        self.scrub(&mut account);
        let clear = Zeroizing::new(serde_json::to_vec(self).map_err(|_| invalid())?);
        let sealed = secure_store::protect(Purpose::NewApi, &clear, true)?;
        Ok(
            json!({"backend":"newapi","account":account,"origin":self.origin,
            "token":format!("{PREFIX}{}",STANDARD.encode(sealed)),
            "expiresAt":until,"renewable":self.cookie.is_some()}),
        )
    }

    #[cfg(test)]
    pub(super) fn synthetic(core: &Core, id: i64, web: bool) -> Self {
        let sid = web.then(crate::id);
        Self {
            access: "test-panel-access".into(),
            cookie: sid.as_deref().map(|id| format!("{id}.test-only-session")),
            sid,
            origin: origin(core).unwrap(),
            owner: id,
        }
    }
}

pub(crate) fn credentials(core: &Core, saved: &Value) -> Result<Login> {
    let expected = origin(core)?;
    if saved["backend"] != "newapi" || saved["origin"] != expected {
        return Err(invalid());
    }
    let encoded = saved["token"]
        .as_str()
        .and_then(|s| s.strip_prefix(PREFIX))
        .filter(|s| s.len() < 32768)
        .ok_or_else(invalid)?;
    let cipher = STANDARD.decode(encoded).map_err(|_| invalid())?;
    let plain = Zeroizing::new(
        secure_store::protect(Purpose::NewApi, &cipher, false).map_err(|_| invalid())?,
    );
    let login: Login = serde_json::from_slice(&plain).map_err(|_| invalid())?;
    if login.origin != expected
        || !valid_bearer(&login.access)
        || login.owner <= 0
        || saved["account"]["id"] != login.owner
        || saved["renewable"] != login.cookie.is_some()
        || !match (&login.sid, &login.cookie) {
            (Some(sid), Some(value)) => {
                uuid::Uuid::parse_str(sid).is_ok() && cookie_matches(value, sid)
            }
            (None, None) => true,
            _ => false,
        }
    {
        return Err(invalid());
    }
    Ok(login)
}

pub(super) fn account(row: &Value, unit: f64) -> Result<Value> {
    let id = id_number(&row["id"]).map_err(|_| malformed())?;
    if id >= (1_i64 << 52) || !unit.is_finite() || unit <= 0. {
        return Err(malformed());
    }
    if !row["status"].is_null() && row["status"] != 1 {
        return Err(Error::new(
            403,
            "NEW_API_ACCOUNT",
            "该账号当前不可用，请核对账号状态。",
        ));
    }
    let field = |k: &str| row[k].as_str().unwrap_or_default().trim();
    let email = field("email");
    let username = field("username");
    if (email.is_empty() && username.is_empty())
        || email.len() > 1024
        || username.len() > 512
        || email.chars().chain(username.chars()).any(char::is_control)
    {
        return Err(malformed());
    }
    let convert = |name: &str| {
        views::integer(&row[name])
            .map(|v| v as f64 / unit)
            .filter(|v| v.is_finite())
    };
    let group = field("group");
    let group = if !group.is_empty() && super::catalog::group_id(group).is_ok() {
        group
    } else {
        ""
    };
    Ok(
        json!({"id":id,"username":username,"email":email,"group":group,"status":"active",
        "quotaUnit":unit,"balance":convert("quota"),"usedQuota":convert("used_quota"),
        "requests":views::integer(&row["request_count"]).filter(|n|*n>=0),
        "allowed_groups":null}),
    )
}

pub(in crate::cloud) struct Challenge {
    pub flow: Zeroizing<String>,
    pub unit: f64,
    pub expires: i64,
}

impl Challenge {
    fn parse(data: &Value, unit: f64) -> Result<Self> {
        if !data["methods"].as_array().is_some_and(|list| {
            list.iter()
                .any(|item| item["method"] == "2fa" && item["available"] == true)
        }) {
            return Err(Error::new(
                403,
                "NEW_API_FACTOR",
                "当前没有可用的动态验证码。请在官网完成通行密钥验证，再使用个人访问令牌接入。",
            ));
        }
        let flow = data["flow_token"]
            .as_str()
            .filter(|s| valid_bearer(s))
            .ok_or_else(malformed)?;
        let expires = data["expires_at"]
            .as_i64()
            .filter(|t| *t > Utc::now().timestamp())
            .ok_or_else(invalid)?;
        Ok(Self {
            flow: Zeroizing::new(flow.to_owned()),
            unit,
            expires: expires.min(Utc::now().timestamp() + 300),
        })
    }
}

pub(in crate::cloud) enum Outcome {
    Pending(Challenge),
    Signed(Value),
}

fn bundle(
    core: &Core,
    mut data: Value,
    headers: &HeaderMap,
    unit: f64,
    prior: Option<&Login>,
) -> Result<Value> {
    if !data["token_type"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("Bearer"))
    {
        return Err(invalid());
    }
    let access = data["access_token"]
        .as_str()
        .filter(|s| valid_bearer(s))
        .ok_or_else(invalid)?
        .to_owned();
    let sid = data["session"]["sid"]
        .as_str()
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .ok_or_else(invalid)?;
    if data["session"]["current"] == false {
        return Err(invalid());
    }
    let expires = data["access_expires_at"]
        .as_i64()
        .filter(|t| *t > Utc::now().timestamp() && *t <= MAX_ID / 1000)
        .ok_or_else(invalid)?;
    let cookie = refresh_cookie(headers, sid)?;
    let profile = account(&data["user"], unit)?;
    let owner = id_number(&profile["id"])?;
    if prior.is_some_and(|p| p.sid.as_deref() != Some(sid) || p.owner != owner) {
        return Err(Error::conflict(
            "续期结果与当前账号或会话不一致，请重新登录。",
        ));
    }
    let login = Login {
        access,
        sid: Some(sid.to_owned()),
        cookie: Some(cookie),
        origin: origin(core)?,
        owner,
    };
    if let Some(Value::String(v)) = data.get_mut("access_token") {
        v.zeroize();
    }
    login.seal(core, profile, Some(expires * 1000))
}

pub(in crate::cloud) async fn authenticate(
    core: &Core,
    site: Site,
    mut body: Value,
    supplied: bool,
) -> Result<Outcome> {
    if supplied {
        if body.get("refreshToken").is_some() {
            return Err(Error::bad(
                "新版登录不接受手填刷新令牌，请只填写个人访问令牌。",
            ));
        }
        let access = body["token"]
            .as_str()
            .filter(|s| valid_bearer(s))
            .ok_or_else(invalid)?;
        let (raw, _) = wire::request(
            core,
            "GET",
            "user/self",
            &Value::Null,
            wire::Auth::Bearer(access),
        )
        .await?;
        let profile = account(&raw["data"], site.unit)?;
        let login = Login {
            access: access.to_owned(),
            sid: None,
            cookie: None,
            origin: origin(core)?,
            owner: id_number(&profile["id"])?,
        };
        return Ok(Outcome::Signed(login.seal(core, profile, None)?));
    }
    if !site.password {
        return Err(Error::new(
            403,
            "PASSWORD_DISABLED",
            "网站已关闭密码登录，请使用控制台个人访问令牌。",
        ));
    }
    if site.captcha {
        return Err(wire::human_verification());
    }
    if site.encrypted {
        password::protect(core, &mut body).await?;
    }
    let (reply, headers) =
        wire::request(core, "POST", "user/login", &body, wire::Auth::None).await?;
    let data = http::unwrap_data(reply);
    if data["require_verification"] == true {
        return Ok(Outcome::Pending(Challenge::parse(&data, site.unit)?));
    }
    Ok(Outcome::Signed(bundle(
        core, data, &headers, site.unit, None,
    )?))
}

pub(in crate::cloud) async fn finish_challenge(
    core: &Core,
    challenge: &Challenge,
    code: &str,
) -> Result<Value> {
    if Utc::now().timestamp() >= challenge.expires {
        return Err(Error::bad("动态验证已超时，请重新登录。"));
    }
    let body = json!({"flow_token":challenge.flow.as_str(),"method":"2fa","code":code});
    let (reply, headers) =
        wire::request(core, "POST", "user/login/verify", &body, wire::Auth::None).await?;
    let mut value = bundle(
        core,
        http::unwrap_data(reply),
        &headers,
        challenge.unit,
        None,
    )?;
    views::hide_echo(&mut value["account"], &challenge.flow);
    Ok(value)
}

pub(in crate::cloud) async fn refresh(core: &Core, previous: &Value) -> Result<Value> {
    let prior = credentials(core, previous)?;
    let refresh = prior.cookie.as_deref().ok_or_else(invalid)?;
    let sid = prior.sid.as_deref().ok_or_else(invalid)?;
    let unit = views::number(&previous["account"]["quotaUnit"])
        .filter(|u| *u > 0.)
        .ok_or_else(malformed)?;
    let (reply, headers) = wire::request(
        core,
        "POST",
        "user/auth/refresh",
        &Value::Null,
        wire::Auth::Session {
            sid,
            refresh,
            logout: None,
        },
    )
    .await?;
    let mut new = bundle(core, http::unwrap_data(reply), &headers, unit, Some(&prior))?;
    prior.scrub(&mut new["account"]);
    Ok(new)
}

pub(in crate::cloud) async fn logout(core: &Core, prior: &Value) -> Result<()> {
    let login = credentials(core, prior)?;
    if let (Some(sid), Some(refresh)) = (login.sid.as_deref(), login.cookie.as_deref()) {
        let (reply, _) = wire::request(
            core,
            "POST",
            "user/auth/logout",
            &Value::Null,
            wire::Auth::Session {
                sid,
                refresh,
                logout: Some(&login.access),
            },
        )
        .await?;
        if reply["data"].get("revoked_sid").is_some_and(|v| v != sid) {
            return Err(Error::conflict("站点退出回执与本次会话不一致。"));
        }
    }
    Ok(())
}
