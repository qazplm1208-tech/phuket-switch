//! 仅桌面端内部调用的 Codex 官方账号管理。没有 HTTP 接口，也不接受调用方提供的凭据或命令。
mod executable;
mod profile;
mod rpc;
mod threads;
mod vault;

#[cfg(test)]
mod tests;

use crate::{Core, Error, Result, configs};
use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use profile::{Profile, changed};
use rpc::{Task, cancelled};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use vault::{Isolated, Vault};

/// 系统能力集中在这里，测试只接入临时账号目录、模拟命令和模拟加密库。
trait Host: Send + Sync {
    fn files(&self, core: &Core) -> Result<(Option<String>, Option<String>)>;
    fn activate(&self, core: &Core, before: &Live, next: &Profile) -> Result<()>;
    fn storage_available(&self) -> bool;
    fn protect(&self, data: &[u8], encrypt: bool) -> Result<Vec<u8>>;
    fn locate(&self, core: &Core) -> Option<PathBuf>;
    fn run<'a>(
        &'a self,
        binary: &'a Path,
        home: &'a Path,
        task: Task,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<Value>>;
}

struct System;

impl Host for System {
    fn files(&self, core: &Core) -> Result<(Option<String>, Option<String>)> {
        configs::check_official(core)?;
        let dir = core.home.join(".codex");
        let config = configs::managed_text(core, &dir.join("config.toml"))?;
        let raw = configs::managed_text(core, &dir.join("auth.json"))?;
        Ok((raw, config))
    }
    fn activate(&self, core: &Core, before: &Live, next: &Profile) -> Result<()> {
        // 共用配置事务同时复核两个文件、保留配置备份，不向普通备份写入账号原文。
        configs::use_official_account(
            core,
            before.raw.as_deref(),
            &next.raw,
            before.config.as_deref(),
        )?;
        Ok(())
    }
    fn storage_available(&self) -> bool {
        cfg!(any(windows, target_os = "macos"))
    }
    fn protect(&self, data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
        vault::system_protect(data, encrypt)
    }
    fn locate(&self, core: &Core) -> Option<PathBuf> {
        if cfg!(test) {
            None
        } else {
            executable::find(&core.home)
        }
    }
    fn run<'a>(
        &'a self,
        binary: &'a Path,
        home: &'a Path,
        task: Task,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(rpc::run(binary, home, task, cancel))
    }
}

struct Live {
    raw: Option<String>,
    config: Option<String>,
    current: Option<Profile>,
    official: bool,
}

impl Live {
    fn id(&self) -> Option<&str> {
        self.current.as_ref().map(|p| p.id.as_str())
    }
}

struct Job {
    cancel: CancellationToken,
    login: bool,
    finished: watch::Receiver<bool>,
}

struct Guard {
    accounts: Accounts,
    cancel: CancellationToken,
    finished: watch::Sender<bool>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.accounts.0.job.lock().take();
        self.finished.send_replace(true);
    }
}

struct Inner {
    host: Arc<dyn Host>,
    job: Mutex<Option<Job>>,
    binary: Mutex<Option<PathBuf>>,
    conversations: Mutex<threads::Selection>,
    // 仅保留展示所需的上次额度和分类错误，不在缓存中持有登录数据。
    results: Mutex<HashMap<String, Value>>,
}

#[derive(Clone)]
pub struct Accounts(Arc<Inner>);

impl Default for Accounts {
    fn default() -> Self {
        Self::with_host(Arc::new(System))
    }
}

fn ensure_running(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(cancelled())
    } else {
        Ok(())
    }
}

impl Accounts {
    fn with_host(host: Arc<dyn Host>) -> Self {
        Self(Arc::new(Inner {
            host,
            job: Mutex::default(),
            binary: Mutex::default(),
            conversations: Mutex::default(),
            results: Mutex::default(),
        }))
    }

    fn host(&self) -> &dyn Host {
        self.0.host.as_ref()
    }

    fn begin(&self, core: &Core, login: bool) -> Result<Guard> {
        let mut job = self.0.job.lock();
        if core.shutdown.is_cancelled() {
            return Err(Error::conflict("应用正在退出。"));
        }
        if job.is_some() {
            return Err(Error::conflict("正在处理其他账号操作，请稍后重试。"));
        }
        let cancel = core.shutdown.child_token();
        let (finished, watch) = watch::channel(false);
        *job = Some(Job {
            login,
            cancel: cancel.clone(),
            finished: watch,
        });
        Ok(Guard {
            accounts: self.clone(),
            cancel,
            finished,
        })
    }

    async fn cancel(&self, login_only: bool) {
        let mut finished = {
            let job = self.0.job.lock();
            let Some(job) = job.as_ref().filter(|j| !login_only || j.login) else {
                return;
            };
            job.cancel.cancel();
            job.finished.clone()
        };
        let _ = finished.wait_for(|done| *done).await;
    }

    /// 退出时可在取消 Core 的 shutdown 后等待子进程和临时目录清理完成。
    pub async fn close(&self) {
        self.cancel(false).await;
    }

    fn live(&self, core: &Core) -> Result<Live> {
        let (raw, config) = self.host().files(core)?;
        let doc = config
            .as_deref()
            .unwrap_or_default()
            .trim_start_matches('\u{feff}')
            .parse::<toml_edit::DocumentMut>()
            .map_err(|_| Error::conflict("Codex 配置无法解析，未修改登录。"))?;
        let current = Profile::current(raw.as_deref())?;
        let official = current.is_some()
            && doc
                .get("model_provider")
                .is_none_or(|v| matches!(v.as_str(), Some("openai" | "")))
            && doc.get("model_catalog_json").and_then(|v| v.as_str())
                != Some("phuket-switch-model-catalog.json");
        Ok(Live {
            raw,
            config,
            current,
            official,
        })
    }

    fn binary(&self, core: &Core) -> Option<PathBuf> {
        let mut cached = self.0.binary.lock();
        if cached
            .as_deref()
            .is_none_or(|path| !executable::executable(path))
        {
            *cached = self
                .host()
                .locate(core)
                .filter(|p| executable::executable(p));
        }
        cached.clone()
    }

    async fn run(
        &self,
        core: &Core,
        home: &Path,
        task: Task,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        ensure_running(cancel)?;
        let binary = self
            .binary(core)
            .ok_or_else(|| Error::missing(executable::MISSING))?;
        let first = self.host().run(&binary, home, task, cancel).await;
        // 商店更新可能刚好移除了已缓存的程序。只有进程尚未创建且找到了另一条路径，才能补启动一次。
        if first
            .as_ref()
            .is_err_and(|e| e.code == "CODEX_LAUNCH_FAILED")
            && !cancel.is_cancelled()
        {
            self.0.binary.lock().take();
            if let Some(next) = self.binary(core).filter(|p| p != &binary) {
                return self.host().run(&next, home, task, cancel).await;
            }
        }
        first
    }

    fn list(&self, core: &Core) -> Value {
        let signing_in = self.0.job.lock().as_ref().is_some_and(|j| j.login);
        let mut view = json!({"accounts":[],"official":false,"signingIn":signing_in});
        let live = match self.live(core) {
            Ok(live) => live,
            Err(e) => {
                view["unavailable"] = json!(e.message);
                return view;
            }
        };
        view["official"] = json!(live.official);
        let saved = match Vault::load(core, self.host()) {
            Ok(saved) => saved.items,
            Err(e) => {
                view["storageWarning"] = json!(e.message);
                Vec::new()
            }
        };
        if vault::has_legacy(core) {
            let prior = view["storageWarning"].as_str().unwrap_or_default();
            view["storageWarning"] = json!(format!("{prior}{}", vault::OLD_WARNING));
        }
        if self.binary(core).is_none() {
            view["unavailable"] = json!(executable::MISSING);
        }
        let results = self.0.results.lock();
        let mut accounts = Vec::new();
        if let Some(current) = &live.current {
            accounts.push(current.view(true, results.get(&current.id)));
        }
        for profile in &saved {
            if live.id() != Some(&profile.id) {
                accounts.push(profile.view(false, results.get(&profile.id)));
            }
        }
        view["accounts"] = Value::Array(accounts);
        view
    }

    async fn add(&self, core: &Core, cancel: &CancellationToken) -> Result<()> {
        self.live(core)?;
        let mut vault = Vault::load(core, self.host())?;
        let dir = Isolated::create(core, None)?;
        let result = self
            .run(core, dir.home(), Task::Login, cancel)
            .await
            .and_then(|_| ensure_running(cancel))
            .and_then(|_| dir.profile());
        dir.close()?;
        let added = result?;
        if self.live(core)?.id() == Some(&added.id) {
            return Err(Error::conflict(
                "这个账号已经在 Codex 登录，请在浏览器中选择其他账号。",
            ));
        }
        ensure_running(cancel)?;
        let id = added.id.clone();
        vault.insert(added);
        vault.save(core, self.host())?;
        self.0.results.lock().remove(&id);
        Ok(())
    }

    fn remove(&self, core: &Core, id: &str) -> Result<()> {
        if self.live(core)?.id() == Some(id) {
            return Err(Error::conflict("当前账号不能移除，请先切换到其他账号。"));
        }
        let mut vault = Vault::load(core, self.host())?;
        let pos = vault
            .items
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(changed)?;
        vault.items.remove(pos);
        if self.live(core)?.id() == Some(id) {
            return Err(changed());
        }
        vault.save(core, self.host())?;
        self.0.results.lock().remove(id);
        Ok(())
    }

    async fn query(
        &self,
        core: &Core,
        profile: &Profile,
        inactive: Option<&mut Vault>,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        let data = if let Some(vault) = inactive {
            let dir = Isolated::create(core, Some(profile))?;
            let response = self.run(core, dir.home(), Task::Quota, cancel).await;
            // 官方可能已轮换备用登录，即使此次额度请求失败也要安全回存同一身份的新版本。
            let renewed = dir.profile();
            dir.close()?;
            let renewed = renewed?;
            if renewed.id != profile.id {
                return Err(changed());
            }
            if renewed.raw != profile.raw {
                vault.insert(renewed);
                vault.save(core, self.host())?;
            }
            response?
        } else {
            let home = core.home.join(".codex");
            let data = self.run(core, &home, Task::Quota, cancel).await?;
            if self.live(core)?.id() != Some(&profile.id) {
                return Err(changed());
            }
            data
        };
        ensure_running(cancel)?;
        profile::quota(&data, &profile.workspace)
    }

    async fn check(
        &self,
        core: &Core,
        profile: &Profile,
        inactive: Option<&mut Vault>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let result = self.query(core, profile, inactive, cancel).await;
        let mut results = self.0.results.lock();
        match result {
            Ok(quota) => {
                results.insert(profile.id.clone(), json!({"quota":quota}));
                Ok(())
            }
            Err(e) => {
                let entry = results
                    .entry(profile.id.clone())
                    .or_insert_with(|| json!({}));
                entry["error"] = json!(crate::redact(&e.message));
                Err(e)
            }
        }
    }

    async fn refresh(&self, core: &Core, id: &str, cancel: &CancellationToken) -> Result<()> {
        let live = self.live(core)?;
        // 刷新失败仍返回上一次可用额度和本次错误，允许界面显示上次检查时间。
        if let Some(current) = live.current.as_ref().filter(|p| p.id == id) {
            let _ = self.check(core, current, None, cancel).await;
        } else {
            let mut vault = Vault::load(core, self.host())?;
            let profile = vault.get(id)?.clone();
            let _ = self.check(core, &profile, Some(&mut vault), cancel).await;
        }
        Ok(())
    }

    async fn activate(
        &self,
        core: &Core,
        id: &str,
        expected: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let before = self.live(core)?;
        if before.id() != expected {
            return Err(changed());
        }
        let mut vault = Vault::load(core, self.host())?;
        let target = if let Some(profile) = before.current.as_ref().filter(|p| p.id == id) {
            profile.clone()
        } else {
            let saved = vault.get(id)?.clone();
            self.check(core, &saved, Some(&mut vault), cancel).await?;
            vault.get(id)?.clone()
        };
        ensure_running(cancel)?;
        let current = self.live(core)?;
        if current.raw != before.raw || current.config != before.config {
            return Err(changed());
        }
        // 先将切换前的最新登录安全存入系统加密库，任何一步失败都不覆盖当前登录。
        if let Some(previous) = before.current.as_ref().filter(|p| p.id != id) {
            vault.insert(previous.clone());
            vault.save(core, self.host())?;
        } else {
            vault.verify(core)?;
        }
        ensure_running(cancel)?;
        self.host().activate(core, &before, &target)
    }
}

fn invalid_action() -> Error {
    Error::bad("无效的账号操作，请刷新后重试。")
}

fn account_id(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|s| {
            s.len() == 24
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
        .ok_or_else(invalid_action)
}

/// 仅供桌面内核直接调用。列表只返回 CodexAccountsView，不返回任何授权材料。
pub async fn handle(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    let action = path
        .strip_prefix("/api/desktop/accounts/")
        .ok_or_else(invalid_action)?;
    if method == "POST" && matches!(action, "threads" | "continue" | "transcript") {
        return threads::handle(core, action, params).await;
    }
    let allowed: &[&str] = match (method, action) {
        ("GET" | "POST", "list") | ("POST", "add" | "cancel") => &[],
        ("POST", "refresh" | "remove") => &["id"],
        ("POST", "activate") => &["id", "expected"],
        _ => return Err(Error::missing("未找到指定的桌面账号操作。")),
    };
    if !(params.is_null() && allowed.is_empty())
        && !params.as_object().is_some_and(|o| {
            o.len() == allowed.len() && o.keys().all(|k| allowed.contains(&k.as_str()))
        })
    {
        return Err(invalid_action());
    }
    let manager = &core.accounts;
    match action {
        "list" => {}
        "cancel" => manager.cancel(true).await,
        _ => {
            let guard = manager.begin(core, action == "add")?;
            // 界面任务在退出时会直接丢弃请求。用独立任务保住清理阶段，同时将丢弃操作转成取消信号，
            // 使 close() 仍能等到本次 app-server 完全退出，再清除临时登录目录。
            let _on_drop = guard.cancel.clone().drop_guard();
            let core = core.clone();
            let action = action.to_owned();
            tokio::spawn(async move {
                let manager = &core.accounts;
                let cancel = &guard.cancel;
                ensure_running(cancel)?;
                match action.as_str() {
                    "add" => manager.add(&core, cancel).await,
                    "remove" => manager.remove(&core, account_id(&params["id"])?),
                    "refresh" => {
                        manager
                            .refresh(&core, account_id(&params["id"])?, cancel)
                            .await
                    }
                    "activate" => {
                        let expected = if params["expected"].is_null() {
                            None
                        } else {
                            Some(account_id(&params["expected"])?)
                        };
                        manager
                            .activate(&core, account_id(&params["id"])?, expected, cancel)
                            .await
                    }
                    _ => Err(invalid_action()),
                }
            })
            .await??;
        }
    }
    Ok(manager.list(core))
}
