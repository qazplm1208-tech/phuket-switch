//! 所有相对路径在内核中固定，外部参数既不能换站，也不能拼接到凭据地址。
use super::{Core, Duration, Error, Result, Value, http, malformed};
use crate::cloud::{path_id, views};
use reqwest::{
    Method,
    header::{self, HeaderMap},
};

#[derive(Clone, Copy)]
pub(in crate::cloud) struct Site {
    pub unit: f64,
    pub password: bool,
    pub encrypted: bool,
    pub captcha: bool,
}

pub(super) enum Auth<'a> {
    None,
    Bearer(&'a str),
    Session {
        sid: &'a str,
        refresh: &'a str,
        logout: Option<&'a str>,
    },
}

fn route_allowed(method: &str, route: &str) -> bool {
    match (method, route) {
        (
            "GET",
            "user/self"
            | "user/self/groups"
            | "user/groups"
            | "user/models"
            | "pricing"
            | "data/self"
            | "log/self"
            | "log/self/stat"
            | "token/"
            | "token/auto-groups"
            | "phuket/health/quality"
            | "phuket/health/performance",
        )
        | ("POST" | "PUT", "token/")
        | ("PUT", "token/?status_only=true") => true,
        ("GET" | "DELETE", _) => {
            route
                .strip_prefix("token/")
                .is_some_and(|s| path_id(s).is_ok())
                || method == "GET"
                    && route
                        .strip_prefix("phuket/workbench/")
                        .and_then(|s| s.strip_suffix("/models"))
                        .is_some_and(|s| path_id(s).is_ok())
        }
        ("POST", _) => route
            .strip_prefix("token/")
            .and_then(|s| s.strip_suffix("/key"))
            .is_some_and(|s| path_id(s).is_ok()),
        _ => false,
    }
}

pub(super) fn validate(method: &str, route: &str, params: &Value) -> Result<()> {
    if !route_allowed(method, route) {
        return Err(Error::bad("不支持该控制台操作。"));
    }
    let path = route.strip_suffix("?status_only=true").unwrap_or(route);
    http::validate_route(method, path.trim_end_matches('/'), params)
}

fn service_error(status: u16, route: &str, data: &Value, headers: &HeaderMap) -> Error {
    let code = data["code"].as_str().unwrap_or_default();
    let denied = match code {
        "AUTH_SESSION_LIMIT" => Some((409, "账号有效会话过多，请在官网退出不再使用的设备。")),
        "AUTH_SESSION_ISSUANCE_LIMIT" => Some((429, "登录次数已达上限，请稍后再试。")),
        "AUTH_ORIGIN_FORBIDDEN" => Some((403, "站点未允许该登录来源，请联系管理员核对站点地址。")),
        "AUTH_SESSION_MISMATCH" => Some((409, "登录会话与刷新凭据不一致，请重新登录。")),
        "ACCESS_TOKEN_LEGACY_RETIRED" => {
            Some((401, "旧个人访问令牌已停用，请在官网生成新的个人访问令牌。"))
        }
        "AUTH_SESSION_REQUIRED" => Some((403, "该操作仅支持账号登录，请改用用户名或邮箱登录。")),
        _ => None,
    };
    if let Some((status, message)) = denied {
        return Error::new(status, "NEW_API_AUTH", message);
    }
    if matches!(status, 423 | 429 | 300..=399) || status >= 500 {
        return http::response_error(status, data, headers);
    }
    if route == "user/login/verify" {
        return Error::new(
            401,
            "NEW_API_2FA",
            "动态验证码有误或验证已超时，请检查验证码，过期后请重新登录。",
        );
    }
    if route == "user/login" {
        let msg = data["message"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if msg.contains("turnstile") || msg.contains("人机验证") {
            return human_verification();
        }
        return Error::new(
            401,
            "NEW_API_LOGIN",
            "登录未通过，请检查用户名或邮箱、密码及账号状态。",
        );
    }
    if status == 401 {
        return Error::new(401, "NEW_API_EXPIRED", "登录已失效，请重新登录 PhuketAI。");
    }
    if status == 403 {
        let hint = match route {
            "user/self" | "user/self/groups" | "user/models" => {
                "请核对个人访问令牌的资料读取权限（profile:read）。"
            }
            "data/self" | "log/self" | "log/self/stat" => {
                "请核对个人访问令牌的用量读取权限（usage:read）。"
            }
            path if path.starts_with("token/") && path.ends_with("/key") => {
                "请核对个人访问令牌的密钥查看权限（api_key:reveal），如刚新建过密钥，请先刷新列表，不要重复创建。"
            }
            path if path.starts_with("token/") => {
                "请核对个人访问令牌的密钥读取或管理权限（api_key:read、api_key:write）。"
            }
            _ => "请核对账号或个人访问令牌的授权范围。",
        };
        return Error::new(403, "NEW_API_DENIED", format!("当前账号无操作权限。{hint}"));
    }
    let status = if matches!(status, 400 | 404 | 405 | 409 | 422) {
        status
    } else {
        502
    };
    Error::new(
        status,
        "NEW_API_REJECTED",
        "站点未确认此操作，请先刷新核对账号权限和数据。",
    )
}

pub(super) fn human_verification() -> Error {
    Error::new(
        403,
        "NEW_API_VERIFICATION",
        "站点要求网页验证，请在官网完成登录后，使用「安全与访问 → 访问令牌」中的个人访问令牌接入。",
    )
}

pub(super) async fn request(
    core: &Core,
    method: &str,
    route: &str,
    params: &Value,
    auth: Auth<'_>,
) -> Result<(Value, HeaderMap)> {
    let mut url = http::service(core)?;
    let public = matches!(
        (method, route),
        (
            "GET",
            "status" | "user/login/encryption-key" | "user/groups" | "pricing"
        ) | ("POST", "user/login" | "user/login/verify")
    );
    match &auth {
        Auth::None if public => {}
        Auth::Bearer(_) => validate(method, route, params)?,
        Auth::Session { logout, .. }
            if method == "POST"
                && route
                    == if logout.is_some() {
                        "user/auth/logout"
                    } else {
                        "user/auth/refresh"
                    } => {}
        _ => return Err(Error::bad("登录凭据和接口用途不符。")),
    }
    let endpoint = route.strip_suffix("?status_only=true").unwrap_or(route);
    url.set_path(&format!("/api/{endpoint}"));
    if endpoint != route {
        url.set_query(Some("status_only=true"));
    }
    if method == "GET"
        && let Some(q) = params.as_object()
    {
        for (key, v) in q {
            let field = v
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| v.to_string());
            url.query_pairs_mut().append_pair(key, &field);
        }
    }
    let verb = Method::from_bytes(method.as_bytes()).map_err(|_| Error::bad("请求方法无效。"))?;
    let origin = url.origin().ascii_serialization();
    let timeout = if route == "status" { 6 } else { 25 };
    let mut req = core
        .http(url.as_str())
        .await
        .request(verb, url)
        .timeout(Duration::from_secs(timeout))
        .header(header::USER_AGENT, http::agent())
        .header(header::ACCEPT, "application/json")
        .header(header::ACCEPT_LANGUAGE, "zh-CN");
    let bearer = match auth {
        Auth::None => None,
        Auth::Bearer(token) => Some(token),
        Auth::Session {
            sid,
            refresh,
            logout,
        } => {
            req = req
                .header(header::ORIGIN, origin)
                .header("x-auth-session", http::secret_header(sid)?)
                .header(
                    header::COOKIE,
                    http::secret_header(&format!("new_api_refresh={refresh}"))?,
                );
            logout
        }
    };
    if let Some(token) = bearer {
        if token.is_empty()
            || token.starts_with("cookie:")
            || token.to_ascii_lowercase().starts_with("sk-")
        {
            return Err(Error::bad("控制台必须使用账号凭据。"));
        }
        req = req.header(
            header::AUTHORIZATION,
            http::secret_header(&format!("Bearer {token}"))?,
        );
    }
    if method != "GET" && !params.is_null() {
        req = req.json(params);
    }
    let response = http::send(core, req).await?;
    let status = response.status();
    let headers = response.headers().clone();
    let body = tokio::select! {
        _=core.shutdown.cancelled()=>return Err(Error::conflict("程序正在关闭，已取消请求。")),
        result=http::read(response)=>result,
    };
    if !status.is_success() {
        return Err(service_error(
            status.as_u16(),
            route,
            &body.unwrap_or_default(),
            &headers,
        ));
    }
    let data = body?;
    // 新工作台的模型端点转发 OpenAI 列表，成功响应没有控制台的 success 包装。
    if route.starts_with("phuket/workbench/")
        && data.get("success").is_none()
        && data["data"].is_array()
        && data.get("error").is_none()
    {
        return Ok((data, headers));
    }
    if data["success"] == false {
        return Err(service_error(status.as_u16(), route, &data, &headers));
    }
    if data["success"] != true {
        return Err(malformed());
    }
    Ok((data, headers))
}

// 只用无凭据的公开能力识别后端，不能用用户密码或账号令牌试错。
pub(in crate::cloud) async fn probe(core: &Core) -> Result<Option<Site>> {
    let status = request(core, "GET", "status", &Value::Null, Auth::None).await;
    let data = match status {
        Ok((body, _)) => body,
        Err(e) if matches!(e.status, 404 | 405) => return Ok(None),
        Err(e) if e.code == "INVALID_UPSTREAM_JSON" => {
            // 部分旧站的未知 API 路径返回首页 HTML。需由旧站的公开设置确认，不把代理错误当旧站。
            if let Ok((legacy, _)) =
                http::call(core, None, "GET", "settings/public", &Value::Null).await
                && legacy["code"] == 0
                && legacy["data"]["registration_enabled"].is_boolean()
            {
                return Ok(None);
            }
            return Err(e);
        }
        Err(e) => return Err(e),
    };
    let info = &data["data"];
    if info["setup"] == false {
        return Err(Error::conflict("网站尚未完成初始化，请联系管理员。"));
    }
    let unit = views::number(&info["quota_per_unit"])
        .filter(|u| *u > 0. && *u <= crate::cloud::MAX_ID as f64)
        .ok_or_else(malformed)?;
    Ok(Some(Site {
        unit,
        password: info["password_login_enabled"]
            .as_bool()
            .ok_or_else(malformed)?,
        encrypted: info["password_login_encryption_enabled"]
            .as_bool()
            .ok_or_else(malformed)?,
        captcha: info["turnstile_check"].as_bool().ok_or_else(malformed)?,
    }))
}
