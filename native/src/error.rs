//! 面向桌面与本机 HTTP 调用方的同一套错误，底层错误不得包含凭据、正文或路径。
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use regex::Regex;
use serde_json::json;
use std::sync::LazyLock;

#[derive(Clone, Debug, serde::Serialize)]
pub struct Error {
    pub status: u16,
    pub code: String,
    pub message: String,
}
pub type Result<T> = std::result::Result<T, Error>;
impl Error {
    pub fn new(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
        }
    }
    pub fn bad(msg: impl Into<String>) -> Self {
        Self::new(400, "INVALID_REQUEST", msg)
    }
    pub fn missing(msg: impl Into<String>) -> Self {
        Self::new(404, "NOT_FOUND", msg)
    }
    pub fn conflict(msg: impl Into<String>) -> Self {
        Self::new(409, "CONFLICT", msg)
    }
    pub fn upstream(msg: impl Into<String>) -> Self {
        Self::new(502, "UPSTREAM_ERROR", msg)
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(500, "INTERNAL_ERROR", msg)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&redact(&self.message))
    }
}
impl std::error::Error for Error {}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (
            status,
            Json(json!({"error":{"code":self.code,"message":redact(&self.message)}})),
        )
            .into_response()
    }
}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        if matches!(e, rusqlite::Error::QueryReturnedNoRows) {
            return Self::missing("未找到对应记录。");
        }
        if let Some(code) = e.sqlite_error_code() {
            use rusqlite::ErrorCode::*;
            match code {
                ConstraintViolation => return Self::conflict("操作与已有记录冲突，请刷新后再试。"),
                DatabaseBusy | DatabaseLocked => {
                    return Self::conflict("配置库正在被使用，请稍后重试。");
                }
                ReadOnly => return Self::internal("无法写入配置库，请检查目录权限。"),
                _ => {}
            }
        }
        Self::internal("读写配置库失败，原有数据未被重置。")
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        use std::io::ErrorKind::*;
        match e.kind() {
            PermissionDenied => Self::new(403, "ACCESS_DENIED", "没有访问此文件或目录的权限。"),
            NotFound => Self::missing("所需的文件或程序不存在。"),
            AddrInUse => Self::conflict("本地端口已被占用，请检查是否已启动另一份程序。"),
            TimedOut => Self::new(504, "TIMEOUT", "等待操作完成时超时。"),
            _ => Self::internal("读写文件或连接失败，请检查路径、权限和剩余空间。"),
        }
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::bad("无法解析 JSON 数据，请检查格式。")
    }
}
impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            return Self::new(504, "TIMEOUT", "上游响应超时，请检查网络或代理。");
        }
        if let Some(status) = e.status() {
            return Self::new(
                status.as_u16(),
                "UPSTREAM_ERROR",
                format!("上游返回 HTTP {}。", status.as_u16()),
            );
        }
        if e.is_connect() {
            return Self::upstream("无法连接上游服务，请检查网络和代理设置。");
        }
        Self::upstream("上游服务未返回有效数据，请检查网络或代理设置。")
    }
}
impl From<url::ParseError> for Error {
    fn from(_: url::ParseError) -> Self {
        Self::bad("请输入有效的服务地址。")
    }
}
impl From<tokio::task::JoinError> for Error {
    fn from(_: tokio::task::JoinError) -> Self {
        Self::internal("后台任务意外中断。")
    }
}

pub fn redact(input: &str) -> String {
    static PATTERN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:rt_[\w-]{16,}|AIza[\w-]{12,}|\bsk-[\w-]+|\bccs-[\w-]{8,}|\beyJ[\w-]+\.[\w-]+\.[\w-]+|\bbearer\s+[^\s,"'\\]+|(?:https?|socks[45]h?)://[^\s/@]+@|(?:token|api[_-]?key|password|cookie|secret|authorization)["']?\s*[:=]\s*["']?[^&\s"';,]+)"#).unwrap()
    });
    PATTERN.replace_all(input, "[已隐藏]").into_owned()
}
pub fn mask(key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    if key.len() <= 14 || !key.is_ascii() {
        return "****".into();
    }
    format!("{}...{}", &key[..7], &key[key.len() - 4..])
}
