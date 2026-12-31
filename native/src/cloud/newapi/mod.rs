//! Phuket New API 控制台协议。只有确认站点类型后才提交凭据，不在两套登录接口之间重放。
pub(crate) mod catalog;
pub(in crate::cloud) mod health;
pub(crate) mod keys;
mod password;
mod session;
pub(in crate::cloud) mod usage;
mod wire;

use super::{Session, http, malformed};
use crate::{Core, Error, Result};
use serde_json::Value;
use std::time::Duration;

#[cfg(test)]
use serde_json::json;
use session::Login;
use session::credentials;
pub(super) use session::{Challenge, Outcome, authenticate, finish_challenge, logout, refresh};
pub(super) use wire::{Site, probe};

pub(super) fn unsupported() -> Error {
    Error::new(
        422,
        "NEW_API_UNAVAILABLE",
        "当前站点不支持这项旧版操作，请在官网控制台核对。",
    )
}

impl Session<'_> {
    pub(crate) fn require_dashboard(&self) -> Result<()> {
        if !self.is_newapi() || !self.signed_in {
            return Err(unsupported());
        }
        if !self.with_current(|v| Ok(v["renewable"] == true))? {
            return Err(Error::new(
                403,
                "NEW_API_SESSION_REQUIRED",
                "工作台和分组监控需要用户名或邮箱登录，个人访问令牌不能代替网站会话。",
            ));
        }
        Ok(())
    }

    pub(crate) async fn dashboard_login(&self) -> Result<Login> {
        self.require_dashboard()?;
        self.access(None).await?;
        let saved = self.with_current(|v| Ok(v.clone()))?;
        let login = credentials(self.core, &saved)?;
        self.check()?;
        Ok(login)
    }

    pub(in crate::cloud) fn quota_unit(&self) -> Result<f64> {
        self.with_current(|v| {
            v["account"]["quotaUnit"]
                .as_f64()
                .filter(|unit| {
                    self.is_newapi()
                        && unit.is_finite()
                        && *unit > 0.
                        && *unit <= super::MAX_ID as f64
                })
                .ok_or_else(malformed)
        })
    }

    pub(in crate::cloud) async fn panel_full(
        &self,
        method: &str,
        route: &str,
        params: &Value,
    ) -> Result<Value> {
        wire::validate(method, route, params)?;
        if !self.signed_in {
            if method != "GET"
                || !matches!(route, "user/groups" | "pricing")
                || !self.public_newapi().await?
            {
                return Err(unsupported());
            }
            let result = wire::request(self.core, method, route, params, wire::Auth::None).await;
            self.with_current(|_| Ok(()))?;
            return result.map(|p| p.0);
        }
        if !self.is_newapi() {
            return Err(unsupported());
        }
        let mut rejected = None;
        loop {
            let (stored, rotation, renewed) = self.access(rejected).await?;
            let saved = self.with_current(|v| Ok(v.clone()))?;
            if saved["token"] != stored {
                return Err(Error::conflict("会话已更新，请重新操作。"));
            }
            let login = credentials(self.core, &saved)?;
            self.check()?;
            let response = wire::request(
                self.core,
                method,
                route,
                params,
                wire::Auth::Bearer(&login.access),
            )
            .await;
            self.with_current(|_| Ok(()))?;
            match response {
                // 只对明确的鉴权拒绝重试只读请求。远端写入即使超时或响应不明也不重放。
                Err(e) if e.status == 401 && method == "GET" && !renewed && rejected.is_none() => {
                    rejected = Some(rotation);
                }
                Ok((mut result, _)) => {
                    login.scrub(&mut result);
                    return Ok(result);
                }
                Err(e) => return Err(e),
            }
        }
    }

    pub(crate) async fn panel(&self, method: &str, route: &str, params: &Value) -> Result<Value> {
        self.panel_full(method, route, params)
            .await
            .map(http::unwrap_data)
    }
}

pub(super) async fn profile(session: &Session<'_>) -> Result<Value> {
    let raw = session.panel("GET", "user/self", &Value::Null).await?;
    let account = session::account(&raw, session.quota_unit()?)?;
    session.with_current(|v| {
        if account["id"] != v["account"]["id"] {
            return Err(Error::conflict("登录账号与资料不符，请重新登录。"));
        }
        Ok(account)
    })
}

#[cfg(test)]
pub(crate) fn test_session(core: &Core, id: i64, unit: f64) -> Value {
    test_session_kind(core, id, unit, false)
}

#[cfg(test)]
fn test_session_kind(core: &Core, id: i64, unit: f64, web: bool) -> Value {
    let login = Login::synthetic(core, id, web);
    let profile = json!({"id":id,"username":"test-account","balance":1.0,"group":"default","quotaUnit":unit,"requests":0});
    login.seal(core, profile, None).expect("无法初始化隔离会话")
}
