//! 配置助手仅允许调用固定的工作台工具。模型不能指定管理路由或直接批准变更。
//! 会话及确认编号只保存在当前 Core 内；离线救急不依赖任何模型或助手凭据。
mod catalog;
mod config;
mod flow;
mod health;
mod inspect;
#[cfg(test)]
mod inspection_tests;
mod privacy;
mod rescue;
#[cfg(test)]
mod tests;
mod tools;
mod wire;

pub(crate) use rescue::desktop_diagnose;

use crate::{APPS, Core, Error, Result, canonical, id, now};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Instant};

#[derive(Clone, Default)]
pub struct Assistant(Arc<State>);

#[cfg(test)]
type MockCall = fn(&Core, &str, &str, Value) -> Result<Value>;

#[derive(Default)]
struct State {
    pending: Mutex<HashMap<String, flow::Pending>>,
    config_write: tokio::sync::Mutex<()>,
    #[cfg(test)]
    mock: parking_lot::RwLock<Option<MockCall>>,
}

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}
fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn first<'a>(items: &[&'a str]) -> &'a str {
    items
        .iter()
        .map(|s| s.trim())
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

fn only(params: &Value, keys: &[&str]) -> Result<()> {
    if params
        .as_object()
        .is_none_or(|obj| obj.keys().any(|k| !keys.contains(&k.as_str())))
    {
        return Err(Error::bad("助手请求包含无效参数。"));
    }
    Ok(())
}

fn valid_text(v: &Value, limit: usize) -> bool {
    v.as_str().is_some_and(|s| {
        !s.trim().is_empty()
            && s.encode_utf16().count() <= limit
            && !s.chars().any(char::is_control)
    })
}

fn pick(value: &Value, keys: &[&str]) -> Value {
    let mut out = json!({});
    for &key in keys {
        if let Some(v) = value.get(key) {
            out[key] = v.clone();
        }
    }
    out
}

fn component(id: &str) -> Result<&str> {
    if id.trim().is_empty()
        || id.len() > 512
        || id.contains(['/', '\\', '?', '#', '%', '\r', '\n', '\0'])
        || matches!(id, "." | "..")
    {
        return Err(Error::bad("工具参数中的记录编号无效。"));
    }
    Ok(id)
}

async fn call(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    #[cfg(test)]
    if let Some(mock) = *core.assistant.0.mock.read() {
        return mock(core, method, path, params);
    }
    core.call(method, path, params).await
}

#[derive(Default)]
struct Progress {
    mutations: usize,
    steps: Vec<Value>,
    topics: Vec<&'static str>,
    changed: bool,
}

impl Progress {
    fn mutated(&mut self, names: &[&'static str]) {
        self.changed = true;
        self.mutations += 1;
        self.topics(names);
    }
    fn topics(&mut self, names: &[&'static str]) {
        for &name in names {
            if !self.topics.contains(&name) {
                self.topics.push(name);
            }
        }
    }

    fn record(
        &mut self,
        tool: &str,
        label: &str,
        summary: &str,
        ok: bool,
        mutated: bool,
        start: Instant,
    ) {
        self.changed |= mutated;
        self.steps.push(
            json!({"id":id(),"tool":tool,"label":label,"summary":summary,
            "ok":ok,"mutated":mutated,"durationMs":start.elapsed().as_millis()}),
        );
    }
}

pub(crate) async fn reviewed_rescue(core: &Core, params: &Value) -> Result<Value> {
    let review = params["review"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Error::bad("缺少有效的恢复预览。"))?;
    rescue::run(
        core,
        &json!({"action":"restore_latest_backup","backupId":params["backupId"]}),
        Some(review),
    )
    .await
}

pub async fn handle(core: &Core, method: &str, path: &str, params: Value) -> Result<Value> {
    match (method, path) {
        ("GET", "/api/assistant/status") => {
            only(&params, &[])?;
            config::status(core)
        }
        ("PUT", "/api/assistant/config") => config::update(core, &params).await,
        ("POST", "/api/assistant/chat") => flow::chat(core, params).await,
        ("POST", "/api/assistant/decision") => flow::decide(core, &params).await,
        ("POST", "/api/assistant/rescue") => rescue::run(core, &params, None).await,
        _ => Err(Error::missing("没有此助手操作。")),
    }
}
