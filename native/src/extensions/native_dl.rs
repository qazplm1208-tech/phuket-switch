use super::{Secrets, array, download, field, only};
use crate::{Core, Error, Result, configs::download as native, now};
use serde_json::{Value, json};
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{io::AsyncReadExt, process::Command};
use url::Url;

pub(super) fn info(core: &Core) -> Value {
    let available = native::available(core);
    let mut result = json!({"kind":"rust","available":available,"meetsMinimum":available,
        "executable":if available{Some(native::program(core))}else{None},"version":null});
    if !available {
        result["error"] =
            json!("随包原生下载器不可用，请检查 resources/bin 中的 phuket-dl。不会回退到旧脚本。");
    }
    result
}

async fn output(mut cmd: Command, timeout: Duration, max: usize) -> Option<Value> {
    tokio::time::timeout(timeout, async move {
        let mut child = cmd.spawn().ok()?;
        let mut stdout = child.stdout.take()?.take((max + 1) as u64);
        let mut raw = Vec::new();
        stdout.read_to_end(&mut raw).await.ok()?;
        if raw.len() > max || !child.wait().await.ok()?.success() {
            return None;
        }
        serde_json::from_slice(&raw).ok()
    })
    .await
    .ok()
    .flatten()
}

fn url(raw: &str) -> Result<Url> {
    let bad = || Error::bad("测试地址必须是无用户名、密码或凭据的 HTTP 或 HTTPS 网址。");
    let parsed = Url::parse(raw).map_err(|_| bad())?;
    if raw.len() > 4096
        || !matches!(parsed.scheme(), "http" | "https")
        || parsed.host().is_none()
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        || parsed.password().is_some()
        || !parsed.username().is_empty()
        || !raw.split_once("://").is_some_and(|(_, s)| {
            s.split(['/', '?', '#'])
                .next()
                .is_some_and(|host| !host.is_empty() && !host.contains('@'))
        })
        || parsed
            .query_pairs()
            .any(|(k, _)| crate::configs::secret(&k))
    {
        return Err(bad());
    }
    Ok(parsed)
}

async fn invoke(core: &Core, args: &[String], start: Instant) -> Option<Value> {
    if !native::available(core) {
        return None;
    }
    let exe = native::program(core);
    // 仅按绝对路径启动随包程序。参数不经过外壳，用户目录的启动器和旧脚本都不作为测试入口。
    let mut cmd = Command::new(&exe);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.current_dir(exe.parent()?)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .args(args);
    #[cfg(windows)]
    for k in [
        "SystemRoot",
        "WINDIR",
        "ComSpec",
        "TEMP",
        "TMP",
        "SystemDrive",
        "PSModulePath",
    ] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        let sys = std::path::PathBuf::from(root).join("System32");
        if let Ok(path) =
            std::env::join_paths([sys.clone(), sys.join("WindowsPowerShell").join("v1.0")])
        {
            cmd.env("PATH", path);
        }
    }
    #[cfg(unix)]
    cmd.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    let timeout = Duration::from_secs(12).checked_sub(start.elapsed())?;
    output(cmd, timeout, 64 * 1024).await
}

async fn probe(
    core: &Core,
    requested: Option<(&str, Url)>,
    start: Instant,
    out: &mut Value,
) -> Option<()> {
    let result = invoke(core, &["--self-check".into()], start).await?;
    let version = field(&result, "version");
    if result["ok"] != true
        || version.len() > 64
        || version.split('.').count() != 3
        || !version
            .split('.')
            .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        || !result["capabilities"].as_array().is_some_and(|v| {
            v.len() <= 64
                && v.iter().all(|s| {
                    s.as_str().is_some_and(|s| {
                        !s.is_empty()
                            && s.len() <= 64
                            && s.bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    })
                })
        })
    {
        return None;
    }
    out["scriptVersion"] = json!(version);
    out["runtimeVersion"] = json!(version);
    out["capabilities"] = result["capabilities"].clone();
    let Some((raw, parsed)) = requested else {
        return Some(());
    };
    let local = match parsed.host()? {
        url::Host::Domain(host) => host.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    let mut args = if local {
        vec!["--system-route".to_owned()]
    } else {
        let route = download::effective(core, &core.db.get("directDownload").ok()?).ok()?;
        download::route_args(&route)
    };
    args.extend(["--info", "--json", "--timeout", "10", "--", raw].map(str::to_owned));
    let data = invoke(core, &args, start).await?;
    let final_url = field(&data, "finalUrl");
    url(final_url).ok()?;
    if data["ok"] != true
        || !data["totalSize"].is_null() && !data["totalSize"].is_u64()
        || !data["acceptRanges"].is_null() && !data["acceptRanges"].is_boolean()
        || field(&data, "filename").chars().count() > 255
        || field(&data, "contentType").chars().count() > 4096
    {
        return None;
    }
    let secrets = Secrets::collect(core, "").ok()?;
    let mut probe =
        json!({"url":secrets.clean(raw),"finalUrl":secrets.clean(final_url),"route":null});
    for key in ["filename", "contentType"] {
        if let Some(s) = data[key].as_str() {
            probe[key] = json!(secrets.clean(s));
        }
    }
    for key in ["totalSize", "acceptRanges"] {
        if let Some(value) = data.get(key) {
            probe[key] = value.clone();
        }
    }
    let route = &data["route"];
    if !route.is_null() {
        if !route["systemRoute"].is_boolean()
            || !route["name"].is_string()
            || !route["description"].is_string()
            || !route["dnsServers"].is_array()
        {
            return None;
        }
        let mut view = json!({"systemRoute":route["systemRoute"]});
        for key in ["name", "description", "gateway", "ipv4", "ipv6"] {
            if !(route[key].is_null() || route[key].is_string()) {
                return None;
            }
            view[key] = json!(route[key].as_str().map(|v| secrets.clean(v)));
        }
        for key in ["index", "metric"] {
            if !(route[key].is_null() || route[key].is_i64()) {
                return None;
            }
            view[key] = route[key].clone();
        }
        view["dnsServers"] = json!(
            array(&route["dnsServers"])
                .iter()
                .filter_map(Value::as_str)
                .map(|v| secrets.clean(v))
                .collect::<Vec<_>>()
        );
        probe["route"] = view;
    }
    out["probe"] = probe;
    Some(())
}

pub(super) async fn test(core: &Core, req: &Value) -> Result<Value> {
    only(req, &["url"])?;
    let requested = if let Some(v) = req.get("url") {
        let raw = v
            .as_str()
            .ok_or_else(|| Error::bad("测试地址必须是网址。"))?;
        let parsed = url(raw)?;
        if Secrets::collect(core, "")?.clean(raw) != raw {
            return Err(Error::bad("测试地址不能携带凭据。"));
        }
        Some((raw, parsed))
    } else {
        None
    };
    let start = Instant::now();

    let runtime = info(core);
    let mut result = json!({"ok":false,"latencyMs":0,"runtimeKind":"rust","executable":runtime["executable"],
        "runtimeVersion":null,"pythonExecutable":null,"pythonVersion":null,"scriptVersion":null,"capabilities":[],"testedAt":now()});
    if runtime["available"] != true {
        result["error"] = runtime["error"].clone();
    } else if probe(core, requested, start, &mut result).await.is_some() {
        result["ok"] = json!(true);
    } else {
        result["error"] = json!(if result["scriptVersion"].is_string() {
            "所选线路的 HTTP 元数据检测失败或超时。"
        } else {
            "原生下载器自检失败，请检查程序附件或重新安装。"
        });
    }
    result["latencyMs"] = json!(start.elapsed().as_millis() as u64);
    Ok(result)
}
