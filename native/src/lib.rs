//! Phuket Switch 原生内核：桌面直接调用本地业务，无需为界面启动网页服务。
pub mod db;
pub mod download;
mod error;
pub mod torrent;
pub use error::{Error, Result, mask, redact};
pub mod accounts;
pub(crate) mod aggregation;
pub mod api;
pub mod assistant;
pub(crate) mod astra;
pub mod cloud;
pub mod configs;
pub mod diagnostics;
pub mod extensions;
mod feedback;
pub mod media;
pub mod network;
pub mod protocol;
pub mod proxy;
pub mod runtime;
mod secure_store;
#[cfg(feature = "desktop")]
pub mod ui;
pub mod updates;

use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const BASE_URL: &str = "https://ai.pukitcore.com";
pub const APPS: [&str; 6] = [
    "claude",
    "codex",
    "gpt-native",
    "gemini",
    "antigravity",
    "deepseek-harness",
];
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
pub fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}
pub fn canonical(app: &str) -> &str {
    if app == "claude-desktop" {
        "claude"
    } else {
        app
    }
}
pub fn protocol_for(app: &str) -> &'static str {
    match canonical(app) {
        "claude" => "anthropic-messages",
        "gemini" | "antigravity" => "gemini-native",
        _ => "openai-responses",
    }
}

// 正式启动和继承池换代共用系统代理、证书、重定向与连接超时；只有空闲期限可调。
fn inherited_client(idle: Duration) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("PhuketSwitch/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .tcp_nodelay(true)
        .pool_max_idle_per_host(8)
        .pool_idle_timeout(idle)
        .connect_timeout(Duration::from_secs(20))
        .build()
}

#[derive(Clone)]
pub struct Core {
    pub db: db::Db,
    pub home: PathBuf,
    pub data: PathBuf,
    pub resources: PathBuf,
    pub client: reqwest::Client,
    pub base_url: String,
    pub shutdown: CancellationToken,
    pub proxy: proxy::Proxy,
    pub cloud: cloud::Cloud,
    pub network: network::Network,
    pub assistant: assistant::Assistant,
    pub configs: configs::Configs,
    pub accounts: accounts::Accounts,
    pub updates: updates::Updates,
    pub(crate) feedback: feedback::Feedback,
    pub(crate) changes: Arc<tokio::sync::Mutex<()>>,
    pub(crate) events: runtime::Events,
}
impl Core {
    pub fn new(home: PathBuf, data: PathBuf, resources: PathBuf) -> Result<Self> {
        if !home.is_absolute() || !data.is_absolute() {
            return Err(Error::bad("主目录与数据目录必须是绝对路径。"));
        }
        let db = db::Db::open(&data)?;
        let client = inherited_client(network::DEFAULT_IDLE)?;
        let instance = Self {
            db,
            home,
            data,
            resources,
            client,
            base_url: BASE_URL.to_owned(),
            shutdown: CancellationToken::new(),
            proxy: Default::default(),
            cloud: Default::default(),
            network: Default::default(),
            assistant: Default::default(),
            configs: Default::default(),
            accounts: Default::default(),
            updates: Default::default(),
            feedback: Default::default(),
            changes: Default::default(),
            events: Default::default(),
        };
        if instance.db.recover_logs(&instance).is_err() {
            instance.db.note_log_error();
        }
        Ok(instance)
    }
    pub fn isolated(root: &Path) -> Result<Self> {
        let root = std::path::absolute(root)?;
        std::fs::create_dir_all(root.join("home"))?;
        Self::new(root.join("home"), root.join("data"), root.join("resources"))
    }
    pub async fn http(&self, url: &str) -> reqwest::Client {
        network::client(self, url).await
    }
    pub fn proxy_status(&self) -> Result<Value> {
        proxy::status(self)
    }
    pub fn proxy_root(&self, app: &str) -> Option<String> {
        if self.db.get("proxyTakeover").ok()?[canonical(app)] != true {
            return None;
        }
        let port = self.db.get("proxySettings").ok()?["port"].as_u64()?;
        Some(format!("http://127.0.0.1:{port}"))
    }
    // 调用方包含 AI 助手的受限工具，显式装箱避免异步递归构造过大的 future。
    pub fn call<'a>(
        &'a self,
        method: &'a str,
        path: &'a str,
        params: Value,
    ) -> futures_util::future::BoxFuture<'a, Result<Value>> {
        Box::pin(api::handle(self, method, path, params))
    }
    /// 先结束网络工作，再冻结队列。保存失败时，调用方应保留本实例和内存，等待明确选择。
    pub async fn try_close(&self) -> Result<()> {
        if !self.shutdown.is_cancelled() || !self.db.log_close_started() {
            self.shutdown.cancel();
            let _ = proxy::stop(self).await;
            self.accounts.close().await;
            network::close(self).await;
        }
        self.save_final_logs().await
    }

    /// 只重试已经冻结的日志，不重新发送请求，也不重新打开任何服务。
    pub async fn retry_log_close(&self) -> Result<()> {
        if !self.shutdown.is_cancelled() || !self.db.log_close_started() {
            return Err(Error::conflict("只有停止服务并开始保存日志后才能重试。"));
        }
        self.save_final_logs().await
    }

    async fn save_final_logs(&self) -> Result<()> {
        self.db.close_logs(self).await.map_err(|e|Error::new(e.status,"PENDING_LOGS_UNSAVED",
            "服务已停止，仍有本机请求日志未保存。请检查磁盘空间、文件占用和目录权限；直接退出将丢失本批未保存日志。"))
    }

    pub async fn close(&self) {
        if self.try_close().await.is_err() {
            eprintln!("未能暂存待写请求日志，请检查应用数据目录是否可写。");
        }
    }
}
