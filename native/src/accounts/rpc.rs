//! 与官方 Codex app-server 的短生命周期 stdio 会话。登录、额度和本地对话操作共用启动与消息边界。
use crate::{Error, Result, VERSION};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use url::Url;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Task {
    Login,
    Quota,
}

pub(super) fn cancelled() -> Error {
    Error::new(499, "CODEX_ACCOUNT_CANCELLED", "已取消登录或额度查询。")
}
fn interrupted() -> Error {
    Error::upstream("Codex 通信中断，请检查客户端状态后重试。")
}

pub(super) fn launch_error(kind: std::io::ErrorKind) -> Error {
    use std::io::ErrorKind;
    let message = match kind {
        ErrorKind::PermissionDenied => "系统拒绝启动 Codex，请检查应用的运行权限。",
        ErrorKind::NotFound | ErrorKind::NotADirectory => {
            "Codex 启动路径已失效，请等更新完成后重试。"
        }
        _ => "无法启动 Codex，请检查安装。",
    };
    Error::new(503, "CODEX_LAUNCH_FAILED", message)
}

fn rpc_error(err: &Value) -> Error {
    // 仅按错误类别提示，不带入服务正文、浏览器授权链接或程序路径。
    let text = err["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let contains = |options: &[&str]| options.iter().any(|s| text.contains(s));
    let message = if contains(&[
        "401",
        "unauthorized",
        "unauthorised",
        "expired",
        "not authenticated",
        "not logged in",
        "reused",
        "invalid_grant",
        "refresh token",
    ]) {
        "登录已失效，请重新添加该账号。当前账号未切换。"
    } else if contains(&["429", "too many requests"]) {
        "官方请求过于频繁，请稍后刷新。"
    } else if contains(&["403", "forbidden"]) {
        "官方拒绝了请求，请检查账号权限或网络。"
    } else if err["code"] == -32601 {
        "此版本 Codex 不支持该功能，请更新 Codex。"
    } else {
        "无法访问 Codex 官方服务，请检查网络和登录状态后重试。"
    };
    Error::upstream(message)
}

pub(super) fn login_url(raw: &str) -> Result<Url> {
    let invalid = || Error::bad("Codex 返回了非官方授权地址，已停止登录。");
    let (scheme, rest) = raw.split_once("://").ok_or_else(invalid)?;
    let authority = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !scheme.eq_ignore_ascii_case("https")
        || !matches!(
            authority.as_str(),
            "auth.openai.com" | "auth.openai.com:443" | "chatgpt.com" | "chatgpt.com:443"
        )
        || raw.len() > 16384
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid());
    }
    let url = Url::parse(raw).map_err(|_| invalid())?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !matches!(url.host_str(), Some("auth.openai.com" | "chatgpt.com"))
    {
        return Err(invalid());
    }
    Ok(url)
}

fn open_browser(url: &Url) -> Result<()> {
    #[cfg(windows)]
    let opened = {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let uri: Vec<u16> = url.as_str().encode_utf16().chain([0]).collect();
        // 地址经严格的 HTTPS 官方域名白名单验证。只交给默认浏览器，不拼接命令行。
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                windows_sys::core::w!("open"),
                uri.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        result as isize > 32
    };
    #[cfg(all(not(windows), feature = "desktop"))]
    let opened = webbrowser::open(url.as_str()).is_ok();
    #[cfg(all(not(windows), not(feature = "desktop")))]
    let opened = {
        let _ = url;
        false
    };
    if opened {
        Ok(())
    } else {
        Err(Error::conflict(
            "无法打开系统浏览器，请检查默认浏览器设置。",
        ))
    }
}

pub(super) async fn send(writer: &mut (impl AsyncWrite + Unpin), message: Value) -> Result<()> {
    let mut line = serde_json::to_vec(&message)?;
    line.push(b'\n');
    writer.write_all(&line).await.map_err(|_| interrupted())?;
    writer.flush().await.map_err(|_| interrupted())
}

pub(super) async fn receive(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value> {
    const MAX_LINE: usize = 2 * 1024 * 1024;
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(|_| interrupted())?;
        if available.is_empty() {
            return Err(Error::upstream("Codex 提前退出，请检查客户端版本与配置。"));
        }
        let end = available.iter().position(|b| *b == b'\n');
        let n = end.unwrap_or(available.len());
        if line.len() + n > MAX_LINE {
            return Err(Error::upstream("Codex 返回的数据过大，请缩小范围重试。"));
        }
        line.extend_from_slice(&available[..n]);
        reader.consume(n + usize::from(end.is_some()));
        if end.is_none() {
            continue;
        }
        if let Ok(msg) = serde_json::from_slice::<Value>(&line)
            && msg.is_object()
        {
            return Ok(msg);
        }
        line.clear();
    }
}

async fn answer(reader: &mut (impl AsyncBufRead + Unpin), id: u64) -> Result<Value> {
    loop {
        let mut msg = receive(reader).await?;
        if msg["id"] != id || msg.get("method").is_some() {
            continue;
        }
        if !msg["error"].is_null() {
            return Err(rpc_error(&msg["error"]));
        }
        if msg.get("result").is_none() {
            return Err(interrupted());
        }
        return Ok(msg["result"].take());
    }
}

async fn dialog(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    task: Task,
    login_id: &mut Option<String>,
    open: impl FnOnce(&Url) -> Result<()>,
) -> Result<Value> {
    send(writer,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "clientInfo":{"name":"phuket_switch","title":"Phuket Switch","version":VERSION},"capabilities":{}}})).await?;
    answer(reader, 1).await?;
    send(writer, json!({"jsonrpc":"2.0","method":"initialized"})).await?;
    let (method, params) = match task {
        Task::Login => ("account/login/start", json!({"type":"chatgpt"})),
        Task::Quota => (
            "account/rateLimits/read",
            json!({"excludeResetCreditDetails":true}),
        ),
    };
    send(
        writer,
        json!({"jsonrpc":"2.0","id":2,"method":method,"params":params}),
    )
    .await?;
    let result = answer(reader, 2).await?;
    if task == Task::Quota {
        return Ok(result);
    }
    let id = result["loginId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
        .filter(|_| result["type"] == "chatgpt")
        .ok_or_else(|| Error::upstream("未能创建官方登录，请更新 Codex。"))?;
    *login_id = Some(id.to_owned());
    let url = login_url(result["authUrl"].as_str().unwrap_or_default())?;
    open(&url)?;
    loop {
        let msg = receive(reader).await?;
        if msg["method"] == "account/login/completed" && msg["params"]["loginId"] == id {
            if msg["params"]["success"] == true {
                return Ok(Value::Null);
            }
            return Err(Error::upstream("官方登录未完成，请重新添加账号。"));
        }
    }
}

pub(super) async fn exchange(
    reader: impl AsyncRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    task: Task,
    cancel: &CancellationToken,
    open: impl FnOnce(&Url) -> Result<()>,
    limit: Duration,
) -> Result<Value> {
    let mut login_id = None;
    let mut reader = BufReader::new(reader);
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(cancelled()),
        value = timeout(limit,dialog(&mut reader,&mut writer,task,&mut login_id,open)) => {
            value.unwrap_or_else(|_|Err(Error::new(504,"CODEX_TIMEOUT",if task==Task::Login {
                "登录超时，请重新添加账号。"
            } else {"读取官方额度超时，请稍后刷新。"})))
        }
    };
    if result.is_err()
        && let Some(id) = login_id
    {
        let message =
            json!({"jsonrpc":"2.0","id":3,"method":"account/login/cancel","params":{"loginId":id}});
        let _ = timeout(Duration::from_millis(500), send(&mut writer, message)).await;
    }
    let _ = timeout(Duration::from_millis(500), writer.shutdown()).await;
    result
}

pub(super) fn command(binary: &Path, home: &Path, official: bool) -> Command {
    let mut cmd = Command::new(binary);
    cmd.args(["app-server", "-c", "analytics.enabled=false"]);
    if official {
        cmd.args(["-c", "model_provider=\"openai\""]);
    }
    cmd.env_clear()
        .current_dir(home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    // 采用白名单而不是复制父进程环境，排除 OpenAI API 密钥以及服务地址覆盖。
    for name in [
        "PATH",
        "SYSTEMROOT",
        "WINDIR",
        "USERPROFILE",
        "HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "PROGRAMDATA",
        "USER",
        "USERNAME",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(name, v);
        }
    }
    #[cfg(unix)]
    for name in ["http_proxy", "https_proxy", "all_proxy", "no_proxy"] {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(name, v);
        }
    }
    cmd.env("CODEX_HOME", home);
    #[cfg(windows)]
    cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    cmd
}

pub(super) async fn run(
    binary: &Path,
    home: &Path,
    task: Task,
    cancel: &CancellationToken,
) -> Result<Value> {
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    let mut child = command(binary, home, true)
        .spawn()
        .map_err(|e| launch_error(e.kind()))?;
    let output = child.stdout.take().ok_or_else(interrupted)?;
    let input = child.stdin.take().ok_or_else(interrupted)?;
    let limit = Duration::from_secs(if task == Task::Login { 300 } else { 25 });
    let result = exchange(output, input, task, cancel, open_browser, limit).await;
    if timeout(Duration::from_millis(1500), child.wait())
        .await
        .is_err()
    {
        // 只结束本次操作直接创建的子进程，待其退出后才清理本次临时目录。
        child.kill().await.map_err(|_| interrupted())?;
    }
    result
}
