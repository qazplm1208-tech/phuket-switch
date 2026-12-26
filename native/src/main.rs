#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
use phuket_switch::{
    Error, Result, VERSION,
    runtime::{self, Runtime},
};
use std::{path::PathBuf, time::Duration};

#[derive(Default)]
struct Options {
    headless: bool,
    offline: bool,
    port: Option<u16>,
    profile: Option<PathBuf>,
    capture: Option<PathBuf>,
    page: Option<String>,
    demo: bool,
    preview: bool,
    dark: bool,
    ready: Option<PathBuf>,
    quit_after: Option<u64>,
}
fn options() -> Result<Option<Options>> {
    let mut args = std::env::args_os().skip(1);
    let mut o = Options::default();
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .filter(|a| !a.is_empty())
                .ok_or_else(|| Error::bad("启动参数缺少值。"))
        };
        match arg.to_str().unwrap_or_default() {
            "--version" | "-V" => {
                println!("Phuket Switch Native {VERSION}");
                return Ok(None);
            }
            "--help" | "-h" => {
                println!(
                    "Phuket Switch Native {VERSION}\n--headless 仅启动服务  --port <端口> 管理端口\n--profile <目录> 隔离数据和客户端主目录  --offline-start 跳过开机网络任务\n--preview 启动独立体验工作区  --demo 临时离线示例，退出即清理  --page <页面> 选择初始界面"
                );
                return Ok(None);
            }
            "--headless" => o.headless = true,
            "--offline-start" => o.offline = true,
            "--port" => {
                o.port = Some(
                    value()?
                        .to_string_lossy()
                        .parse()
                        .map_err(|_| Error::bad("管理端口应为 0 到 65535 的数字。"))?,
                )
            }
            "--profile" => o.profile = Some(std::path::absolute(value()?)?),
            "--demo" => o.demo = true,
            "--preview" => o.preview = true,
            "--dark" => o.dark = true,
            "--page" => o.page = Some(value()?.to_string_lossy().into_owned()),
            "--capture" => o.capture = Some(std::path::absolute(value()?)?),
            "--ready-file" => o.ready = Some(std::path::absolute(value()?)?),
            "--quit-after" => {
                o.quit_after = Some(
                    value()?
                        .to_string_lossy()
                        .parse::<u64>()
                        .ok()
                        .filter(|n| *n <= 3600)
                        .ok_or_else(|| Error::bad("隔离验证超时设置不正确。"))?,
                )
            }
            _ => return Err(Error::bad("未知参数，请使用 --help 查看支持的选项。")),
        }
    }
    if o.preview && (o.demo || o.profile.is_some() || o.headless) {
        return Err(Error::bad(
            "隔离体验不能同时指定演示、其他配置目录或无界面模式。",
        ));
    }
    if (o.capture.is_some() || o.ready.is_some() || o.quit_after.is_some())
        && !o.demo
        && !o.preview
        && o.profile.is_none()
    {
        return Err(Error::bad("验证选项必须配合独立配置目录使用。"));
    }
    if o.capture.is_some() && o.headless {
        return Err(Error::bad("无窗口模式不支持截图。"));
    }
    Ok(Some(o))
}
fn path_env(name: &str) -> Result<Option<PathBuf>> {
    std::env::var_os(name)
        .map(|p| {
            if p.is_empty() {
                return Err(Error::bad("请勿使用空目录。"));
            }
            std::path::absolute(p).map_err(Into::into)
        })
        .transpose()
}
fn run() -> Result<()> {
    let Some(o) = options()? else { return Ok(()) };
    let demo_root = if o.demo {
        Some(
            tempfile::Builder::new()
                .prefix("phuket-native-demo-")
                .tempdir()?,
        )
    } else {
        None
    };
    let preview = if o.preview {
        Some(
            dirs::data_local_dir()
                .ok_or_else(|| Error::bad("找不到系统本地数据目录。"))?
                .join("Phuket Switch Native Preview"),
        )
    } else {
        None
    };
    let profile = demo_root
        .as_ref()
        .map(|tmp| tmp.path().to_owned())
        .or(preview)
        .or(o.profile);
    let isolated = profile.is_some() || std::env::var_os("PHUKET_SWITCH_USER_HOME").is_some();
    let (home, data) = if let Some(root) = &profile {
        let home = root.join("home");
        std::fs::create_dir_all(&home)?;
        (home, root.join("data"))
    } else {
        let home = path_env("PHUKET_SWITCH_USER_HOME")?
            .or_else(dirs::home_dir)
            .ok_or_else(|| Error::bad("无法确定用户主目录。"))?;
        let data = path_env("PHUKET_SWITCH_HOME")?.unwrap_or_else(|| home.join(".phuket-switch"));
        (home, data)
    };
    let port = if let Some(port) = o.port {
        port
    } else if profile.is_some() {
        0
    } else {
        std::env::var("PHUKET_SWITCH_PORT")
            .or_else(|_| std::env::var("PORT"))
            .unwrap_or_else(|_| "15720".into())
            .parse()
            .map_err(|_| Error::bad("管理端口无效。"))?
    };
    let background = !o.offline && !isolated;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(
            std::thread::available_parallelism()
                .map(|v| v.get().clamp(2, 4))
                .unwrap_or(2),
        )
        .max_blocking_threads(16)
        .thread_name("phuket-io")
        .build()?;
    let service = match rt.block_on(Runtime::launch(
        home,
        data.clone(),
        runtime::resources()?,
        port,
        background,
    )) {
        Ok(service) => service,
        Err(error) => {
            #[cfg(feature = "desktop")]
            if !o.headless
                && o.capture.is_none()
                && error.status == 409
                && rt.block_on(phuket_switch::ui::wake(&data))
            {
                return Ok(());
            }
            return Err(error);
        }
    };
    // 独立体验不接触正式客户端或服务，即使用户选择启动代理也默认使用另一个端口。
    if o.preview && service.core.db.get("nativePreviewPort").ok() != Some(serde_json::json!(true)) {
        let mut settings = service.core.db.get("proxySettings")?;
        if settings["port"] == 15722 {
            let free = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
            settings["port"] = serde_json::json!(free.local_addr()?.port());
        }
        service.core.db.set_many(&[
            ("proxySettings", &settings),
            ("nativePreviewPort", &serde_json::json!(true)),
        ])?;
    }
    let addr = service.addr;
    let core = service.core.clone();
    let exit = if o.headless || !cfg!(feature = "desktop") {
        println!("Phuket Switch Native {VERSION} http://{addr}");
        if let Some(p) = &o.ready {
            std::fs::write(p, addr.port().to_string())?;
        }
        rt.block_on(async {
            let until = async {
                if let Some(seconds) = o.quit_after {
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                _=core.shutdown.cancelled()=>{},
                _=tokio::signal::ctrl_c()=>{},
                _=until=>{},
                _=termination()=>{}
            }
        });
        Ok(())
    } else {
        #[cfg(feature = "desktop")]
        {
            let _enter = rt.enter();
            if background {
                let ctx = core.clone();
                rt.spawn(async move {
                    phuket_switch::updates::startup(&ctx).await;
                });
            }
            phuket_switch::ui::run(
                core.clone(),
                phuket_switch::ui::Launch {
                    demo: o.demo,
                    preview: o.preview,
                    dark: o.dark,
                    page: o.page,
                    capture: o.capture,
                    ready: o.ready,
                    quit_after: o.quit_after,
                    isolated,
                },
            )
        }
        #[cfg(not(feature = "desktop"))]
        {
            Ok(())
        }
    };
    rt.block_on(service.stop());
    #[cfg(feature = "desktop")]
    if !o.headless && background && exit.is_ok() {
        rt.block_on(phuket_switch::updates::on_quit(&core))?;
    }
    rt.shutdown_timeout(Duration::from_secs(3));
    exit
}
#[cfg(unix)]
async fn termination() {
    if let Ok(mut signal) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        signal.recv().await;
    } else {
        std::future::pending::<()>().await
    }
}
#[cfg(not(unix))]
async fn termination() {
    std::future::pending::<()>().await
}

fn main() {
    if let Err(err) = run() {
        eprintln!("Phuket Switch：{err}");
        #[cfg(all(windows, not(debug_assertions)))]
        if !std::env::args_os()
            .any(|arg| arg == "--headless" || arg == "--capture" || arg == "--ready-file")
        {
            let wide = |v: &str| v.encode_utf16().chain([0]).collect::<Vec<u16>>();
            // 仅向本机显示脱敏的启动错误。
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
                    std::ptr::null_mut(),
                    wide(&format!("{err}")).as_ptr(),
                    wide("Phuket Switch · 启动失败").as_ptr(),
                    0x10,
                );
            }
        }
        std::process::exit(1)
    }
}
