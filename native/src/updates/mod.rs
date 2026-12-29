//! 原生版独立更新通道。桌面专用，不能从 HTTP 管理端口调用。
//! 只在正常退出交接安装：按版本明确确认，或经额外授权且通过同发布者正式版校验。
mod delta;
mod download;
mod feed;
mod install;
mod integrity;
mod storage;
#[cfg(test)]
mod tests;

use crate::{Core, Error, Result, now};
use feed::{Discovery, Feed, Offer};
use install::{Permission, Trust};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Network,
    Manifest,
    Range,
    Content,
    Missing,
    Storage,
    Cancelled,
    Integrity,
    Signature,
    Backup,
    Install,
}
#[derive(Debug, Clone, Copy)]
struct Issue {
    kind: Kind,
    status: u16,
    retry: Duration,
    partial: u64,
}
type Outcome<T> = std::result::Result<T, Issue>;
impl Issue {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            status: 0,
            retry: Duration::ZERO,
            partial: 0,
        }
    }
    fn network() -> Self {
        Self::new(Kind::Network)
    }
    fn storage() -> Self {
        Self::new(Kind::Storage)
    }
    fn manifest() -> Self {
        Self::new(Kind::Manifest)
    }
    fn cancelled() -> Self {
        Self::new(Kind::Cancelled)
    }
    fn prefer(self, first: Self) -> Self {
        if first.retry > self.retry
            || (self.retry == first.retry
                && self.kind == Kind::Manifest
                && first.kind != Kind::Manifest)
        {
            first
        } else {
            self
        }
    }
    fn message(self, check: bool) -> &'static str {
        match self.kind {
            Kind::Storage => "无法安全读写原生更新缓存，请检查磁盘空间、文件类型和目录权限。",
            Kind::Missing => "已下载的更新包已丢失，请重新下载。",
            Kind::Integrity => "安装包 SHA-512 校验未通过，未安装此版本。",
            Kind::Signature => "安装包签名验证失败或发布者不匹配，未安装此版本。",
            Kind::Cancelled => "更新任务已停止，已保留可续传的数据。",
            Kind::Backup => "升级前无法安全备份并验证用户数据，已取消安装。",
            Kind::Install => "未能启动原生安装程序，未改动现有安装。",
            Kind::Manifest => "原生更新清单无效或版本、文件名与正式发布不一致。",
            Kind::Content => "下载入口未返回有效安装包，请检查网络或代理设置。",
            Kind::Range => "服务器返回错误的下载范围，未使用该文件。",
            Kind::Network if !self.retry.is_zero() => "更新源暂时限流，请稍后重试。",
            Kind::Network if check => "无法检查更新。请检查网络或代理设置，稍后重试。",
            Kind::Network => "更新下载中断，请检查网络后继续下载。",
        }
    }
    fn as_error(self) -> Error {
        Error::new(502, "NATIVE_UPDATE", self.message(false))
    }
}
impl From<std::io::Error> for Issue {
    fn from(_: std::io::Error) -> Self {
        Self::storage()
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Nsis,
    Portable,
    Dmg,
    Dev,
}
#[derive(Clone)]
struct Platform {
    mode: Mode,
    current: String,
    arch: &'static str,
    mac: bool,
}
fn setup_name(version: &str) -> String {
    format!("Phuket.Switch.Native.Setup.{version}.exe")
}
impl Default for Platform {
    fn default() -> Self {
        let mac = cfg!(target_os = "macos");
        let mode = if cfg!(debug_assertions) || cfg!(test) {
            Mode::Dev
        } else if mac {
            Mode::Dmg
        } else if cfg!(windows)
            && std::env::current_exe()
                .ok()
                .is_some_and(|exe| install::marker(&exe).is_some())
        {
            Mode::Nsis
        } else if cfg!(windows) {
            Mode::Portable
        } else {
            Mode::Dev
        };
        let arch = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            s => s,
        };
        Self {
            mode,
            current: crate::VERSION.to_owned(),
            arch,
            mac,
        }
    }
}
impl Platform {
    fn name(&self, version: &str) -> String {
        match self.mode {
            Mode::Nsis => setup_name(version),
            Mode::Dmg => format!("Phuket.Switch.Native.{version}-{}.dmg", self.arch),
            Mode::Dev if self.mac => format!("Phuket.Switch.Native.{version}-{}.dmg", self.arch),
            _ => format!("Phuket.Switch.Native.{version}.exe"),
        }
    }
}
#[derive(Clone, Default)]
pub struct Updates(Arc<Inner>);
impl Updates {
    // 反馈只取当前内存中的状态，不验证安装包、不读取设置、不触发检查或重试。
    pub(crate) fn feedback_status(&self) -> &'static str {
        match self.0.state.lock().status() {
            "idle" => "尚未检查",
            "checking" => "正在检查",
            "not-available" => "未发现新版本",
            "available" => "有可用更新",
            "downloading" => "正在下载",
            "downloaded" => "已下载",
            "error" => "检查或下载失败",
            _ => "未知",
        }
    }

    pub(crate) fn preferences_changed(&self) {
        self.0.wake.notify_one();
    }
}
#[derive(Default)]
struct Inner {
    platform: Platform,
    feed: Feed,
    state: Mutex<State>,
    gate: tokio::sync::Mutex<()>,
    scheduled: AtomicBool,
    wake: tokio::sync::Notify,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Check,
    Download,
}
impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Download => "download",
        }
    }
}
#[derive(Clone, Copy)]
struct Retry {
    op: Operation,
    due: Instant,
    not_before: Instant,
    offline: bool,
    refresh: bool,
}
impl Retry {
    fn ready(&mut self, now: Instant, online: Option<bool>) -> bool {
        if now >= self.due {
            return true;
        }
        if online == Some(false) {
            self.offline = true;
        }
        self.offline && online == Some(true) && now >= self.not_before
    }
}
// 读取系统已有的连接状态提示，不主动发联网探测。老系统没有此函数时只按时退避。
fn online() -> Option<bool> {
    #[cfg(windows)]
    if !cfg!(test) {
        use windows_sys::Win32::{
            Networking::WinSock::*,
            System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
        };
        type Hint = unsafe extern "system" fn(*mut NL_NETWORK_CONNECTIVITY_HINT) -> u32;
        let mut hint = NL_NETWORK_CONNECTIVITY_HINT::default();
        // 系统函数签名与 windows-sys 的 GetNetworkConnectivityHint 声明一致。
        unsafe {
            let module = GetModuleHandleW(windows_sys::core::w!("iphlpapi.dll"));
            if module.is_null() {
                return None;
            }
            let function =
                GetProcAddress(module, windows_sys::core::s!("GetNetworkConnectivityHint"))?;
            let read = std::mem::transmute::<unsafe extern "system" fn() -> isize, Hint>(function);
            if read(&mut hint) != 0 {
                return None;
            }
        }
        if hint.ConnectivityLevel == NetworkConnectivityLevelHintInternetAccess {
            return Some(true);
        }
        if hint.ConnectivityLevel == NetworkConnectivityLevelHintNone
            || hint.ConnectivityLevel == NetworkConnectivityLevelHintLocalAccess
        {
            return Some(false);
        }
    }
    None
}
#[derive(Default)]
struct State {
    value: Value,
    offer: Option<Offer>,
    // 新版本只是候选。直到它完成下载、摘要和签名验证，旧包仍可按原许可安装。
    previous_ready: Option<Offer>,
    approved: Option<Offer>,
    trust: Trust,
    handed_off: bool,
    failures: [usize; 2],
    integrity: integrity::Failures,
    retry: Option<Retry>,
}
impl State {
    fn status(&self) -> &str {
        self.value["status"].as_str().unwrap_or("idle")
    }
    fn ready(&self) -> Option<&Offer> {
        match self.status() {
            "downloaded" => self.offer.as_ref(),
            "available" | "downloading" => self.previous_ready.as_ref(),
            _ => None,
        }
    }
    fn forget_ready(&mut self, message: &str) {
        if self.status() == "downloaded" {
            self.value["status"] = json!("available");
        }
        self.previous_ready = None;
        self.approved = None;
        self.trust = Trust::Manual;
        self.value["error"] = json!(message);
    }
    fn permission(&self, platform: &Platform, consent: bool) -> Option<Permission> {
        if self.handed_off || self.status() == "downloading" || platform.mode != Mode::Nsis {
            return None;
        }
        let offer = self.ready()?;
        let spec = offer.file.as_ref()?;
        if spec.name != setup_name(&offer.version)
            || !feed::eligible(&offer.version, &platform.current)
        {
            return None;
        }
        if let Some(approved) = &self.approved {
            // 逐版确认同时锁定版本和包摘要，不能用于同版本后来替换的文件。
            return (approved.version == offer.version
                && approved.file.as_ref().is_some_and(|f| {
                    f.digest == spec.digest && f.name == spec.name && f.size == spec.size
                }))
            .then_some(Permission::Explicit);
        }
        (consent && install::automatic(platform, offer, self.trust)).then_some(Permission::Auto)
    }
    fn take_plan(&mut self, platform: &Platform, consent: bool) -> Option<(Offer, Permission)> {
        let permission = self.permission(platform, consent)?;
        let offer = self.ready()?.clone();
        self.handed_off = true;
        self.approved = None;
        Some((offer, permission))
    }
    fn paused(&self) -> bool {
        self.offer
            .as_ref()
            .is_some_and(|offer| self.integrity.paused(offer))
    }
    fn read(&self, core: &Core) -> Value {
        let platform = &core.updates.0.platform;
        let mut v = if self.value.is_null() {
            json!({"status":"idle"})
        } else {
            self.value.clone()
        };
        v["mode"] = json!(platform.mode);
        v["currentVersion"] = json!(platform.current);
        // 提示只属于当前可下载目标，不写入清单，恢复后不带到下一次检查。
        if self.status() == "available" && self.paused() {
            v["error"] = match v["error"].as_str() {
                Some(reason) if reason != Issue::new(Kind::Integrity).message(false) => {
                    json!(format!("{reason} {}", integrity::PAUSED))
                }
                _ => json!(integrity::PAUSED),
            };
        }
        if let Some(ready) = self.ready() {
            v["readyVersion"] = json!(ready.version);
            v["autoInstallOnQuit"] =
                json!(self.permission(platform, install_consent(core)) == Some(Permission::Auto));
        }
        v
    }
    fn clear_retry(&mut self) {
        self.retry = None;
        if let Some(map) = self.value.as_object_mut() {
            map.remove("retryAt");
            map.remove("retryOperation");
        }
    }
    fn retry(&mut self, op: Operation, failure: Issue, scheduled: bool) {
        self.clear_retry();
        if !scheduled
            || matches!(
                failure.kind,
                Kind::Storage | Kind::Cancelled | Kind::Signature | Kind::Install | Kind::Backup
            )
        {
            return;
        }
        let f = &mut self.failures[op as usize];
        let n = *f;
        *f = f.saturating_add(1);
        let backoff = Duration::from_secs([30, 120, 300, 900, 1800, 3600][n.min(5)]);
        let refresh = op == Operation::Download
            && (n % 3 == 2 || failure.status == 404 || failure.kind == Kind::Integrity);
        let minimum = if failure.kind == Kind::Integrity {
            Duration::from_secs(900)
        } else {
            Duration::ZERO
        };
        let delay = backoff.max(minimum).max(failure.retry);
        // 保留退避与限流时刻，但暂停后只安排轻量清单复查。
        let op = if op == Operation::Download && self.paused() {
            Operation::Check
        } else {
            op
        };
        self.retry = Some(Retry {
            op,
            due: Instant::now() + delay,
            not_before: Instant::now() + minimum.max(failure.retry),
            offline: online() == Some(false),
            refresh,
        });
        self.value["retryAt"] = json!(
            (chrono::Utc::now() + chrono::Duration::milliseconds(delay.as_millis() as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        );
        self.value["retryOperation"] = json!(op.name());
    }
}
#[derive(Clone, Copy)]
struct Preferences {
    check: bool,
    silent: bool,
}
fn prefs(core: &Core) -> Option<Preferences> {
    let v = core.db.get("settings").ok()?;
    let flag = |k: &str| match v.get(k) {
        None => Some(true),
        Some(s) => s.as_bool(),
    };
    if !v.is_object() {
        return None;
    }
    Some(Preferences {
        check: flag("autoCheckUpdates")?,
        silent: flag("autoSilentUpdate")?,
    })
}
// 1.x 和新库默认开启自动下载，历史值无法证明用户明确同意无人值守安装。
fn consent(settings: &Value) -> bool {
    settings["autoSilentUpdate"] == true && settings["autoInstallSignedUpdates"] == true
}
fn install_consent(core: &Core) -> bool {
    core.db.get("settings").is_ok_and(|s| consent(&s))
}
fn read(core: &Core) -> Value {
    let inner = &core.updates.0;
    inner.state.lock().read(core)
}
// 调用方持有更新任务锁。轮询只读文件属性；重新检查或下载时再核对完整摘要。
async fn validate_ready(core: &Core, full: bool) {
    let inner = &core.updates.0;
    let Some(offer) = inner.state.lock().ready().cloned() else {
        return;
    };
    let result = async {
        let spec = offer.file.as_ref().ok_or(Issue::manifest())?;
        if spec.name != inner.platform.name(&offer.version) {
            return Err(Issue::manifest());
        }
        let path = storage::staged(&core.data, spec)?;
        if full {
            storage::digest(&path, spec, &core.shutdown).await?;
        }
        Ok(())
    }
    .await;
    if let Err(e) = result
        && e.kind != Kind::Cancelled
    {
        let mut state = inner.state.lock();
        let lost_current = state.status() == "downloaded";
        state.forget_ready("已下载的更新包丢失、损坏或无法读取，请重新下载。");
        if !full && lost_current && state.retry.is_none() {
            state.retry(
                Operation::Download,
                e,
                retry_allowed(core, Operation::Download),
            );
        }
    }
}
fn retry_allowed(core: &Core, op: Operation) -> bool {
    core.updates.0.scheduled.load(Ordering::Acquire)
        && !core.shutdown.is_cancelled()
        && prefs(core).is_some_and(|p| p.check && (op != Operation::Download || p.silent))
}

// 外层异步调用被取消时恢复可操作状态，不留永久的“检查中”或“下载中”。
struct Restore<'a> {
    inner: &'a Inner,
    previous: Value,
    op: &'static str,
}
impl Drop for Restore<'_> {
    fn drop(&mut self) {
        let mut state = self.inner.state.lock();
        if state.status() == self.op {
            state.value = std::mem::take(&mut self.previous);
        }
    }
}
async fn check(core: &Core, background: bool) -> Result<Value> {
    let inner = &core.updates.0;
    let Ok(guard) = inner.gate.try_lock() else {
        return Ok(read(core));
    };
    if core.shutdown.is_cancelled() {
        return Ok(read(core));
    }
    if background && !prefs(core).is_some_and(|p| p.check) {
        return Ok(read(core));
    }
    validate_ready(core, true).await;
    if core.shutdown.is_cancelled() || background && !prefs(core).is_some_and(|p| p.check) {
        return Ok(read(core));
    }
    let (previous, ready) = {
        let mut state = inner.state.lock();
        if state.status() == "downloading" || state.handed_off {
            return Ok(state.read(core));
        }
        state.clear_retry();
        let ready = state.ready().cloned();
        let previous = if state.value.is_null() {
            json!({"status":"idle"})
        } else {
            state.value.clone()
        };
        state.value = json!({"status":"checking"});
        (previous, ready)
    };
    let rollback = Restore {
        inner,
        op: "checking",
        previous: previous.clone(),
    };
    let check = inner.feed.latest(&inner.platform);
    tokio::pin!(check);
    let result = loop {
        tokio::select! {
            _=core.shutdown.cancelled()=>break Err(Issue::cancelled()),
            result=&mut check=>break result,
            _=tokio::time::sleep(Duration::from_secs(2)),if background=>{
                if !prefs(core).is_some_and(|p|p.check){break Err(Issue::cancelled());}
            }
        }
    };
    let mut silent = false;
    {
        let mut state = inner.state.lock();
        // 逐版确认只绑定原包。旧清单、暂未发布和同版本重发都不能替换可用的安装包。
        let keep_ready = |old: &Offer, found: &Discovery| match found {
            Discovery::Available(new) => {
                state.approved.is_some()
                    || new.file.is_none()
                    || !feed::eligible(&new.version, &old.version)
            }
            _ => true,
        };
        match (result, ready) {
            (Ok(found), Some(mut old)) if keep_ready(&old, &found) => {
                old.state["checkedAt"] = json!(now());
                state.value = old.state.clone();
                state.value["status"] = json!("downloaded");
                if let Discovery::Available(new) = found
                    && old.version == new.version
                    && let (Some(a), Some(b)) = (&old.file, &new.file)
                    && (a.digest != b.digest || a.size != b.size || a.name != b.name)
                {
                    state.value["error"] =
                        json!("同一版本的更新清单已变化，已保留原先校验通过的安装包。");
                }
                state.offer = Some(old);
                state.previous_ready = None;
                state.failures = [0; 2];
            }
            (Ok(Discovery::Available(mut offer)), ready) => {
                state.failures[0] = 0;
                if state
                    .offer
                    .as_ref()
                    .is_none_or(|p| p.version != offer.version)
                {
                    state.failures[1] = 0;
                }
                state.integrity.select(&core.data, &inner.platform, &offer);
                offer.state["checkedAt"] = json!(now());
                state.value = offer.state.clone();
                state.previous_ready = ready;
                state.offer = Some(offer);
                silent = inner.platform.mode == Mode::Nsis
                    && !state.paused()
                    && prefs(core).is_some_and(|p| p.silent && (!background || p.check));
            }
            (Ok(other), _) => {
                state.failures = [0; 2];
                state.offer = None;
                state.value = json!({"status":"not-available","checkedAt":now()});
                if matches!(other, Discovery::Unpublished) {
                    state.value["releaseName"] = json!("当前平台暂无正式原生更新");
                    state.value["releaseNotes"] =
                        json!("当前平台暂无正式原生更新包，不会使用旧版 Electron 安装包。");
                }
            }
            (Err(e), ready) => {
                if background
                    || e.kind == Kind::Cancelled
                    || ready.is_some()
                    || previous["status"] == "available"
                {
                    state.value = previous;
                    if !background && e.kind != Kind::Cancelled {
                        state.value["error"] = json!(e.message(true));
                    }
                } else {
                    state.value =
                        json!({"status":"error","checkedAt":now(),"error":e.message(true)});
                }
                state.retry(Operation::Check, e, retry_allowed(core, Operation::Check));
            }
        }
    }
    drop(rollback);
    drop(guard);
    let value = read(core);
    if silent && !core.shutdown.is_cancelled() {
        let c = core.clone();
        tokio::spawn(async move {
            let _ = download(&c, true, background).await;
        });
    }
    inner.wake.notify_one();
    Ok(value)
}
async fn download(core: &Core, silent: bool, background: bool) -> Result<Value> {
    let inner = &core.updates.0;
    let Ok(_guard) = inner.gate.try_lock() else {
        return Ok(read(core));
    };
    if core.shutdown.is_cancelled() {
        return Err(Error::conflict("程序正在退出。"));
    }
    let allowed = || !silent || prefs(core).is_some_and(|p| p.silent && (!background || p.check));
    if !allowed() {
        return Ok(read(core));
    }
    validate_ready(core, true).await;
    if core.shutdown.is_cancelled() || !allowed() {
        return Ok(read(core));
    }
    let offer = {
        let mut state = inner.state.lock();
        if state.status() == "downloaded" {
            return Ok(state.read(core));
        }
        if state.status() != "available" || state.approved.is_some() {
            return Err(Error::conflict("当前没有可以下载的原生更新。"));
        }
        let offer = state
            .offer
            .clone()
            .ok_or_else(|| Error::conflict("请先检查更新。"))?;
        if offer.file.is_none() {
            return Err(Error::conflict(
                "此包没有可验证的 SHA-512 清单，请从正式发布页手动下载。",
            ));
        }
        // 设置重开、网络恢复及排队中的旧任务均须在真正下载前重新判定。
        state.integrity.select(&core.data, &inner.platform, &offer);
        if silent && state.paused() {
            return Ok(state.read(core));
        }
        state.clear_retry();
        state.value = offer.state.clone();
        state.value["status"] = json!("downloading");
        state.value["silentDownloading"] = json!(silent);
        offer
    };
    let _rollback = Restore {
        inner,
        previous: offer.state.clone(),
        op: "downloading",
    };
    let progress = |data: Value| {
        inner.state.lock().value["progress"] = data;
    };
    let cancel = core.shutdown.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let job = download::Job {
        feed: &inner.feed,
        platform: &inner.platform,
        offer: &offer,
        data: &core.data,
        cancel: &cancel,
        progress: &progress,
    };
    let task = job.prepare();
    tokio::pin!(task);
    let result = loop {
        tokio::select! {
            result=&mut task=>break result,
            _=tokio::time::sleep(Duration::from_millis(500)),if silent=>{
                if !allowed(){cancel.cancel();}
            }
        }
    };
    let mut state = inner.state.lock();
    state.value = offer.state.clone();
    let persist = match &result {
        Ok(_) => state.integrity.finish(true),
        Err(e) if e.kind == Kind::Integrity => state.integrity.finish(false),
        _ => None,
    };
    match result {
        Ok(trust) => {
            state.previous_ready = None;
            state.approved = None;
            state.trust = trust;
            state.failures = [0; 2];
            state.value["status"] = json!("downloaded");
        }
        Err(e) => {
            if e.partial > 0
                && offer
                    .file
                    .as_ref()
                    .is_some_and(|spec| e.partial < spec.size)
            {
                state.value["partialBytes"] = json!(e.partial);
            }
            if !silent || !matches!(e.kind, Kind::Network | Kind::Cancelled) {
                state.value["error"] = json!(e.message(false));
            }
            state.retry(
                Operation::Download,
                e,
                retry_allowed(core, Operation::Download),
            );
        }
    }
    let value = state.read(core);
    drop(state);
    if let Some(record) = persist {
        let _ = record.persist(&core.data);
    }
    inner.wake.notify_one();
    Ok(value)
}

async fn approve(core: &Core, params: Value) -> Result<Value> {
    if params["confirm"] != true {
        return Err(Error::conflict("请先明确确认安装本次更新。"));
    }
    let inner = &core.updates.0;
    let _guard = inner
        .gate
        .try_lock()
        .map_err(|_| Error::conflict("正在检查或下载更新，请稍后再试。"))?;
    if core.shutdown.is_cancelled() {
        return Err(Error::conflict("程序正在退出。"));
    }
    if inner.platform.mode != Mode::Nsis {
        return Err(Error::conflict("便携版、macOS 和开发版仅支持手动安装。"));
    }
    let offer = {
        let state = inner.state.lock();
        let candidate = state
            .ready()
            .cloned()
            .ok_or_else(|| Error::conflict("请先完成更新下载与校验。"))?;
        if params["version"] != candidate.version {
            return Err(Error::conflict(
                "确认的版本与已下载版本不一致，请重新确认。",
            ));
        }
        candidate
    };
    if let Err(err) = install::authorize(&core.data, &inner.platform, &offer, &core.shutdown).await
    {
        let mut state = inner.state.lock();
        if err.kind != Kind::Cancelled {
            state.forget_ready(err.message(false));
        }
        return Err(err.as_error());
    }
    let mut state = inner.state.lock();
    state.clear_retry();
    state.previous_ready = None;
    state.value = offer.state.clone();
    state.value["status"] = json!("downloaded");
    state.offer = Some(offer.clone());
    state.approved = Some(offer);
    Ok(state.read(core))
}
// 先确认桌面已决定退出，再读取最新许可。下载中直接跳过，不在退出时等待网络或下载新包。
async fn quit_plan(core: &Core) -> Option<(Offer, Permission)> {
    if !core.shutdown.is_cancelled() {
        return None;
    }
    let inner = &core.updates.0;
    if inner.state.lock().status() == "downloading" {
        return None;
    }
    // 退出信号会中止复查和摘要读取。等复查恢复原状态，避免丢掉已经就绪的安装许可。
    let _gate = inner.gate.lock().await;
    let consent = install_consent(core);
    inner.state.lock().take_plan(&inner.platform, consent)
}
/// 仅由非沙箱桌面正常退出流程调用；本模块不关闭任何正在运行的程序。
pub async fn on_quit(core: &Core) -> Result<()> {
    if cfg!(test) || !cfg!(feature = "desktop") {
        return Ok(());
    }
    let Some((offer, permission)) = quit_plan(core).await else {
        return Ok(());
    };
    let _exclusive = core.changes.lock().await;
    let platform = core.updates.0.platform.clone();
    let data = core.data.clone();
    let c = core.clone();
    tokio::task::spawn_blocking(move || {
        install::handoff(data, platform, offer, permission, || install_consent(&c))
    })
    .await
    .map_err(|_| Error::internal("更新安装准备任务未完成。"))?
    .map_err(Issue::as_error)
}
/// 首次等待 8 秒，之后每 4 小时检查；没有任务时只观察本地偏好和退出信号。
pub async fn startup(core: &Core) {
    let inner = &core.updates.0;
    if inner.scheduled.swap(true, Ordering::AcqRel) {
        return;
    }
    struct Scheduled<'a>(&'a AtomicBool);
    impl Drop for Scheduled<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let _scheduled = Scheduled(&inner.scheduled);
    const PERIOD: Duration = Duration::from_secs(4 * 3600);
    let mut periodic = Instant::now() + Duration::from_secs(8);
    let mut first = true;
    let mut recheck = false;
    let mut previous = prefs(core);
    loop {
        let due = inner.state.lock().retry.map_or(periodic, |r| r.due);
        let delay = due
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(5));
        tokio::select! {
            biased;
            _=core.shutdown.cancelled()=>break,
            _=inner.wake.notified()=>{},
            _=tokio::time::sleep(delay)=>{},
        }
        let Some(p) = prefs(core) else {
            {
                let mut state = inner.state.lock();
                if state.retry.is_none_or(|r| r.due <= Instant::now()) && periodic <= Instant::now()
                {
                    if state.value.is_null() {
                        state.value = json!({"status":"idle"});
                    }
                    state.retry(Operation::Check, Issue::network(), true);
                }
            }
            tokio::select! {_=core.shutdown.cancelled()=>break,_=tokio::time::sleep(Duration::from_secs(5))=>{}}
            continue;
        };
        // 重新开启时如果仍在下载，保留补查请求，任务结束后再检查。
        recheck = p.check && (recheck || previous.is_some_and(|v| !v.check));
        let resumed = !recheck && previous.is_some_and(|v| !v.silent && p.silent);
        previous = Some(p);
        let (retry, status) = {
            let mut state = inner.state.lock();
            if !p.check || !p.silent && state.retry.is_some_and(|r| r.op == Operation::Download) {
                state.clear_retry();
            }
            let retry = state.retry;
            (retry, state.status().to_owned())
        };
        if !p.check {
            periodic = Instant::now() + PERIOD;
            first = false;
            continue;
        }
        if matches!(status.as_str(), "checking" | "downloading") {
            periodic = Instant::now() + PERIOD;
            first = false;
            continue;
        }
        if retry.is_some() {
            let retry = {
                let mut state = inner.state.lock();
                let Some(pending) = state.retry.as_mut() else {
                    continue;
                };
                if !pending.ready(Instant::now(), online()) {
                    continue;
                }
                let action = *pending;
                state.clear_retry();
                action
            };
            if retry.op == Operation::Download
                && !retry.refresh
                && p.silent
                && status == "available"
            {
                let _ = download(core, true, true).await;
            } else {
                let _ = check(core, true).await;
                recheck = false;
                first = false;
                periodic = Instant::now() + PERIOD;
            }
        } else if resumed && status == "available" && inner.platform.mode == Mode::Nsis {
            let _ = download(core, true, true).await;
        } else if recheck || Instant::now() >= periodic {
            if recheck || !first || status == "idle" {
                let _ = check(core, true).await;
            }
            recheck = false;
            first = false;
            periodic = Instant::now() + PERIOD;
        }
    }
    inner.state.lock().clear_retry();
}

pub async fn handle(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    let approve_path = "/api/desktop/updates/install";
    if !params.as_object().is_some_and(|p| {
        p.keys()
            .all(|k| path == approve_path && matches!(k.as_str(), "confirm" | "version"))
    }) {
        return Err(Error::bad("更新接口不接受自定义地址、安装路径或额外参数。"));
    }
    match (method, path) {
        ("GET", "/api/desktop/updates/state") => {
            if let Ok(_guard) = core.updates.0.gate.try_lock() {
                validate_ready(core, false).await;
            }
            Ok(read(core))
        }
        ("POST", "/api/desktop/updates/check") => check(core, false).await,
        ("POST", "/api/desktop/updates/download") => download(core, false, false).await,
        ("POST", "/api/desktop/updates/install") => approve(core, params).await,
        _ => Err(Error::missing("未找到此桌面更新操作。")),
    }
}

/// 首次由 1.x 打开原数据库前，复用更新器的 WAL 快照与一致性校验。
pub(crate) fn snapshot_before_native(data: &std::path::Path) -> Result<()> {
    storage::migration_snapshot(data).map(|_| ()).map_err(|_| {
        Error::internal("无法生成升级前数据库快照，请检查数据目录权限和磁盘空间。原数据库未转换。")
    })
}
