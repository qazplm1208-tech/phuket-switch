//! 按需运行的原生下载子命令。只接受调用方明确给出的目标，不读取桌面账号或供应商配置。

mod archive;
mod args;
mod files;
mod http;
mod system_dns;
mod transfer;

pub use archive::{extract_archive, extract_dest};
pub use files::{
    OutputClaims, atomic_write, checksums, confined, no_links, regular_file, safe_segment,
};
pub use system_dns::{system_client, system_resolve};

use crate::{Error, Result};
use args::{Options, Target};
use futures_util::{StreamExt, stream};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

pub const VERSION: &str = "1.1.0";
const BLOCK: usize = 64 * 1024;
const CAPABILITIES: &[&str] = &[
    "physical-nic",
    "skip-proxy",
    "resume",
    "parallel-chunks",
    "batch",
    "torrent",
    "magnet",
    "dht",
    "checksum",
    "rate-limit",
    "extract",
];

/// 每个种子任务持有同一批次的限速器和路径登记表。不得从请求继承 HTTP 自定义请求头。
#[derive(Clone)]
pub struct TorrentRequest {
    pub source: String,
    pub root: PathBuf,
    pub mode: String,
    pub interface: String,
    pub dns: Vec<String>,
    pub info_only: bool,
    pub select: Option<String>,
    pub no_dht: bool,
    pub bootstrap: Option<Vec<(String, u16)>>,
    pub max_peers: usize,
    pub seed_time: Duration,
    pub timeout: Duration,
    pub retries: usize,
    pub resume: bool,
    pub overwrite: bool,
    pub extract: bool,
    pub report_hash: bool,
    pub sha256: Option<String>,
    pub md5: Option<String>,
    pub quiet: bool,
    pub json: bool,
    pub max_rate: Option<u64>,
    pub rate_limiter: Option<RateLimiter>,
    pub claims: OutputClaims,
}

struct Bucket {
    rate: f64,
    capacity: f64,
    available: f64,
    last: Instant,
}

impl Bucket {
    fn reserve(&mut self, bytes: usize, now: Instant) -> Duration {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.available = (self.available + elapsed * self.rate).min(self.capacity) - bytes as f64;
        self.last = now;
        Duration::from_secs_f64((-self.available / self.rate).max(0.0))
    }
}

/// 同批任务共享令牌桶。先在锁内登记字节数，再异步等待，避免并发越过总速率。
#[derive(Clone)]
pub struct RateLimiter(Arc<Mutex<Bucket>>);

impl RateLimiter {
    pub fn new(rate: u64) -> Self {
        let rate = rate.max(1) as f64;
        let capacity = (rate / 4.0).min(BLOCK as f64);
        Self(Arc::new(Mutex::new(Bucket {
            rate,
            capacity,
            available: capacity,
            last: Instant::now(),
        })))
    }
    pub async fn consume(&self, bytes: usize) {
        let duration = self.0.lock().reserve(bytes, Instant::now());
        if !duration.is_zero() {
            tokio::time::sleep(duration).await;
        }
    }
}

async fn target(opts: &Options, http: Option<&http::Http>, target: Target) -> Result<Value> {
    match target {
        Target::Invalid(error) => Err(error),
        Target::Http(url) => {
            let http = http.ok_or_else(|| Error::internal("未准备下载连接。"))?;
            let info = http.probe(&url).await?;
            if opts.task.info_only {
                return Ok(info.summary(&http.route));
            }
            transfer::download(opts, http, info).await
        }
        Target::Torrent(source) => {
            let mut request = opts.task.clone();
            request.source = source;
            crate::torrent::run(request).await
        }
    }
}

/// 参数从 download 后的第一项开始，不包含程序名。不直接写标准输出，由主程序统一输出一份 JSON。
pub async fn run(args: Vec<String>) -> Result<Value> {
    let mut opts = Options::parse(args)?;
    if opts.help {
        return Ok(json!({"ok":true,"help":args::HELP}));
    }
    if opts.check {
        return Ok(
            json!({"ok":true,"version":VERSION,"runtime":"rust","capabilities":CAPABILITIES}),
        );
    }
    if opts.inspect {
        let dns = opts.task.dns;
        let adapters =
            tokio::task::spawn_blocking(move || crate::network::adapters(&dns)).await??;
        let name = opts.task.interface.trim().to_lowercase();
        let selected = adapters.iter().find(|row| {
            name.is_empty()
                || row["name"]
                    .as_str()
                    .is_some_and(|v| v.to_lowercase() == name)
                || row["index"].as_u64().is_some_and(|v| v.to_string() == name)
        });
        if !adapters.is_empty() && selected.is_none() {
            return Err(Error::bad("未找到指定的物理网卡。"));
        }
        return Ok(json!({"ok":true,"adapters":adapters,"selected":selected}));
    }
    let targets = opts.targets()?;
    let http = if targets.iter().any(|t| matches!(t, Target::Http(_))) {
        Some(http::Http::new(&opts).await?)
    } else {
        None
    };
    if targets.len() == 1 {
        return target(
            &opts,
            http.as_ref(),
            targets
                .into_iter()
                .next()
                .ok_or_else(|| Error::bad("缺少下载目标。"))?,
        )
        .await;
    }
    let count = targets.len();
    let mut results = vec![Value::Null; count];
    let opts = &opts;
    let http = http.as_ref();
    let mut tasks = stream::iter(targets.into_iter().enumerate())
        .map(|(i, t)| async move {
            let item = target(opts, http, t)
                .await
                .unwrap_or_else(|err| json!({"ok":false,"error":err.to_string()}));
            (i, item)
        })
        .buffer_unordered(opts.jobs);
    let mut ok = true;
    while let Some((i, item)) = tasks.next().await {
        ok &= item["ok"] == true;
        results[i] = item;
    }
    let mut batch = json!({"ok":ok});
    batch["results"] = Value::Array(results);
    Ok(batch)
}

#[cfg(test)]
mod tests;
