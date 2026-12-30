//! 桌面版和无界面服务使用同一进程。启动失败只报告冲突，不关闭别的进程。
use crate::{Core, Error, Result, api, network, proxy};
use std::{
    fs::{File, OpenOptions},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::net::TcpListener;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Change {
    Models(usize),
    Network,
    FailedProxy,
    Prompt,
}
/// 开机任务可能先于主窗口完成。短队列只存事件类型和计数，不保存请求详情。
#[derive(Default, Clone)]
pub(crate) struct Events(Arc<parking_lot::Mutex<EventState>>);
#[derive(Default)]
struct EventState {
    pending: Vec<Change>,
    #[cfg(feature = "desktop")]
    listener: Option<egui::Context>,
}
impl Events {
    pub(crate) fn notify(&self, event: Change) {
        let mut state = self.0.lock();
        if state.pending.len() == 16 {
            state.pending.remove(0);
        }
        state.pending.push(event);
        #[cfg(not(feature = "desktop"))]
        if let Change::Models(count) = event {
            let _ = count;
        }
        #[cfg(feature = "desktop")]
        if let Some(ctx) = &state.listener {
            let ctx = ctx.clone();
            drop(state);
            ctx.request_repaint();
        }
    }
    #[cfg(feature = "desktop")]
    pub fn listen(&self, ctx: &egui::Context) {
        self.0.lock().listener = Some(ctx.clone());
    }
    #[cfg(feature = "desktop")]
    pub fn take(&self) -> Vec<Change> {
        std::mem::take(&mut self.0.lock().pending)
    }
}
pub struct Runtime {
    pub core: Core,
    pub addr: SocketAddr,
    _instance: Arc<File>,
    listener: Option<tokio::task::JoinHandle<()>>,
}
pub fn resources() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("PHUKET_SWITCH_RESOURCES") {
        let p = PathBuf::from(dir);
        if !p.is_absolute() {
            return Err(Error::bad("资源目录必须使用绝对路径。"));
        }
        return Ok(p);
    }
    let exe = std::env::current_exe()?;
    let parent = exe
        .parent()
        .ok_or_else(|| Error::bad("无法定位程序目录。"))?;
    let dir = parent.join("resources");
    #[cfg(target_os = "macos")]
    if let Some(contents) = parent.parent() {
        let mac = contents.join("Resources");
        if mac.is_dir() {
            return Ok(mac);
        }
    }
    if dir.is_dir() {
        return Ok(dir);
    }
    #[cfg(debug_assertions)]
    if let Some(root) = Path::new(env!("CARGO_MANIFEST_DIR")).parent()
        && root.join("direct").is_dir()
    {
        return Ok(root.to_owned());
    }
    Ok(dir)
}

fn instance_lock(data: &Path) -> Result<File> {
    let file = data.join("phuket-native.lock");
    if let Ok(m) = std::fs::symlink_metadata(&file)
        && !m.is_file()
    {
        return Err(Error::conflict("实例锁不是普通文件。"));
    }
    let descriptor = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(file)?;
    descriptor
        .try_lock()
        .map_err(|_| Error::conflict("此数据目录已由另一份原生版使用。请从托盘打开已有窗口。"))?;
    Ok(descriptor)
}

fn backup_first_open(data: &Path) -> Result<()> {
    let source = data.join("phuket-switch.db");
    if !source.exists() || source.metadata()?.len() == 0 {
        return Ok(());
    }
    let db =
        rusqlite::Connection::open_with_flags(&source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.execute_batch("PRAGMA trusted_schema=OFF;")?;
    let has_kv: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='kv_state')",
        [],
        |r| r.get(0),
    )?;
    if !has_kv {
        return Err(Error::conflict(
            "选择的数据目录中不是 Phuket Switch 配置库，已停止启动。",
        ));
    }
    let opened: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM kv_state WHERE key='nativeDbFormat' AND value='1')",
        [],
        |r| r.get(0),
    )?;
    drop(db);
    if !opened {
        crate::updates::snapshot_before_native(data)?;
    }
    Ok(())
}

impl Runtime {
    pub async fn launch(
        home: PathBuf,
        data: PathBuf,
        resources: PathBuf,
        port: u16,
        background: bool,
    ) -> Result<Self> {
        // 先占用管理端口，正在运行的 1.x 不会被另一份程序同时接管。
        let tcp=TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,port)).await.map_err(|err|{
            if err.kind()==std::io::ErrorKind::AddrInUse{
                Error::conflict(format!("本地管理端口 {port} 已被占用。若正在使用旧版 Phuket Switch，请先退出旧版，或使用独立体验入口。没有停止已有服务。"))
            }else{Error::from(err)}
        })?;
        let addr = tcp.local_addr()?;
        crate::db::ensure_dir(&data)?;
        let lock = Arc::new(instance_lock(&data)?);
        // 端口与独占锁成功后才允许接触已有配置。快照失败须原样保留数据库。
        backup_first_open(&data)?;
        let mut core = Core::new(home, data, resources)?;
        // 仅此入口确认未替换默认客户端；普通 Core 的解析、代理和证书可能由调用方注入。
        core.network.bind_inherited(crate::inherited_client);
        if core.db.get("nativeDbFormat").ok() != Some(serde_json::json!(1)) {
            core.db.set("nativeDbFormat", &serde_json::json!(1))?;
        }
        if background {
            // 和旧版启动行为一致：只处理本工具的生图提示词区块，清理旧格式明文密钥。
            if crate::configs::migrate_image_prompts(&core).is_err() {
                core.events.notify(Change::Prompt);
            }
            let t = core.db.get("proxyTakeover")?;
            if t.as_object().is_some_and(|o| o.values().any(|v| v == true))
                && proxy::start(&core).await.is_err()
            {
                core.events.notify(Change::FailedProxy);
            }
            let engine = core.clone();
            tokio::spawn(async move {
                network::startup(&engine).await;
                engine.events.notify(Change::Network);
            });
            let engine = core.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _=engine.shutdown.cancelled()=>{},
                    _=tokio::time::sleep(std::time::Duration::from_secs(2))=>{
                        if let Ok(result)=engine.call("POST","/api/providers/refresh-models",serde_json::json!({})).await
                            &&result["updatedCount"].as_u64().unwrap_or_default()>0{
                            let count=result["addedModels"].as_array().map_or(0,Vec::len);
                            engine.events.notify(Change::Models(count));
                        }
                    }
                }
            });
        }
        let app = api::router(core.clone());
        let cancel = core.shutdown.clone();
        let listener = tokio::spawn(async move {
            if axum::serve(tcp, app)
                .with_graceful_shutdown(cancel.clone().cancelled_owned())
                .await
                .is_err()
            {
                cancel.cancel();
            }
        });
        Ok(Self {
            core,
            addr,
            _instance: lock,
            listener: Some(listener),
        })
    }
    /// 等待监听停止但不消耗 Runtime。确认保存或明确离开前，实例锁仍归本调用方持有。
    pub async fn try_stop(&mut self) -> Result<()> {
        if self.listener.is_none() {
            return self.core.retry_log_close().await;
        }
        let result = self.core.try_close().await;
        if let Some(mut listener) = self.listener.take()
            && tokio::time::timeout(std::time::Duration::from_secs(4), &mut listener)
                .await
                .is_err()
        {
            listener.abort();
            let _ = listener.await;
        }
        result
    }

    pub async fn stop(mut self) {
        if self.try_stop().await.is_err() {
            eprintln!("服务已停止，仍有本机请求日志未能保存。");
        }
    }
}

#[cfg(test)]
mod log_close_tests;
