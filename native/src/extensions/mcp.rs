use super::{Paths, Plan, array, bools, field, only, target, text};
use crate::{
    Core, Error, Result,
    configs::{self, files, toml},
};
use serde_json::{Value, json};
use std::path::PathBuf;
use url::Url;

const MASK: &str = "[REDACTED]";
fn name(key: &str) -> Result<&str> {
    if key.is_empty()
        || key.encode_utf16().count() > 256
        || key.contains(['\r', '\n', '\0'])
        || matches!(key, "__proto__" | "constructor" | "prototype")
    {
        return Err(Error::bad("MCP 名称或参数名无效。"));
    }
    Ok(key)
}

struct Config {
    file: PathBuf,
    raw: String,
    doc: Value,
    group: &'static str,
}

fn open(core: &Core, plan: &mut Plan, app: &str) -> Result<Config> {
    let f = Paths::new(core);
    let (file, group) = if app == "claude" {
        (f.mcp, "mcpServers")
    } else {
        (f.codex, "mcp_servers")
    };
    let source = plan.read(core, &file)?;
    let doc = if app == "claude" {
        files::parse_json(source)?
    } else {
        toml::parse(source.unwrap_or_default())?
    };
    if doc.get(group).is_some_and(|v| !v.is_object()) {
        return Err(Error::conflict("MCP 服务器列表不是配置表，未修改。"));
    }
    Ok(Config {
        file,
        raw: source.unwrap_or_default().to_owned(),
        doc,
        group,
    })
}

fn sensitive(data: &str) -> bool {
    let lower = data.to_ascii_lowercase();
    ["bearer ", "basic ", "sk-", "eyj", "ghp_", "akia"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        || configs::recognizable(data) != data
        || crate::error::redaction::configuration(data) != data
}

fn secret_map(map: &Value) -> Value {
    let mut next = json!({});
    if let Some(map) = map.as_object() {
        for (key, value) in map {
            if let Some(s) = value.as_str() {
                next[key] = json!(if configs::secret(key) || sensitive(s) {
                    MASK
                } else {
                    s
                });
            }
        }
    }
    next
}

fn restore_map(input: &Value, previous: &Value, same_target: bool) -> Result<Value> {
    let fields = input
        .as_object()
        .ok_or_else(|| Error::bad("MCP 环境变量或请求头必须是对象。"))?;
    let mut out = json!({});
    for (field, value) in fields {
        let key = name(field)?;
        let v = value
            .as_str()
            .filter(|s| s.encode_utf16().count() <= 16384 && !s.contains('\0'))
            .ok_or_else(|| Error::bad("MCP 参数值无效。"))?;
        out[key] = if v == MASK {
            if !same_target || !previous[key].is_string() {
                return Err(Error::bad("新增或更换目标时请重新填写敏感参数。"));
            }
            previous[key].clone()
        } else {
            value.clone()
        };
    }
    Ok(out)
}

fn args_view(args: &Value) -> Value {
    let mut hide_next = false;
    Value::Array(
        array(args)
            .iter()
            .map(|a| {
                let s = a
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| a.to_string());
                let sensitive_value = hide_next || sensitive(&s);
                hide_next = s.starts_with('-') && !s.contains('=') && configs::secret(&s);
                if sensitive_value {
                    json!(MASK)
                } else {
                    Value::String(s)
                }
            })
            .collect(),
    )
}

fn enabled(doc: &Value, server: &Value, name: &str) -> bool {
    server["enabled"] != false
        && server["disabled"] != true
        && !array(&doc["disabledMcpServers"]).iter().any(|v| v == name)
}

fn item(app: &str, name: &str, config: &Config) -> Value {
    let server = &config.doc[config.group][name];
    let mut transport;
    if let Some(url) = server["url"].as_str() {
        transport = json!({"type":if server["type"]=="sse" {"sse"}else{"http"},"url":if sensitive(url){MASK}else{url}});
        if let Some(headers) = server.get("http_headers").or_else(|| server.get("headers")) {
            transport["headers"] = secret_map(headers);
        }
    } else {
        let command = field(server, "command");
        transport = json!({"type":"stdio","command":if sensitive(command){MASK}else{command},"args":args_view(&server["args"])});
        if let Some(env) = server.get("env") {
            transport["env"] = secret_map(env);
        }
    }
    json!({"id":format!("{app}:{name}"),"target":app,"name":name,"transport":transport,"enabled":enabled(&config.doc,server,name)})
}

pub(super) fn list(core: &Core) -> Result<Value> {
    let mut plan = Plan::default();
    let mut items = Vec::new();
    for app in ["claude", "codex"] {
        let cfg = open(core, &mut plan, app)?;
        if let Some(servers) = cfg.doc[cfg.group].as_object() {
            items.extend(servers.keys().map(|name| item(app, name, &cfg)));
        }
    }
    Ok(Value::Array(items))
}

fn server(app: &str, transport: &Value, active: bool, previous: &Value) -> Result<Value> {
    let kind = field(transport, "type");
    let mut result = if app == "codex" {
        json!({"enabled":active})
    } else {
        json!({"type":kind})
    };
    match kind {
        "stdio" => {
            only(transport, &["type", "command", "args", "env"])?;
            let command = text(&transport["command"], 512)?;
            if command == MASK {
                return Err(Error::bad("请重新填写 MCP 启动命令。"));
            }
            let same = previous["command"] == command;
            result["command"] = json!(command);
            let mut args = transport["args"]
                .as_array()
                .filter(|a| a.len() <= 512)
                .cloned()
                .ok_or_else(|| Error::bad("MCP 参数必须为不超过 512 项的字符串数组。"))?;
            for (index, arg) in args.iter_mut().enumerate() {
                if !arg
                    .as_str()
                    .is_some_and(|s| s.encode_utf16().count() <= 8192 && !s.contains('\0'))
                {
                    return Err(Error::bad("MCP 启动参数无效。"));
                }
                if arg == MASK {
                    if !same || !previous["args"][index].is_string() {
                        return Err(Error::bad("请重新填写隐藏的启动参数。"));
                    }
                    *arg = previous["args"][index].clone();
                }
            }
            result["args"] = Value::Array(args);
            if let Some(env) = transport.get("env") {
                result["env"] = restore_map(env, &previous["env"], same)?;
            }
        }
        "http" | "sse" => {
            only(transport, &["type", "url", "headers"])?;
            let raw = field(transport, "url");
            let raw = if raw == MASK {
                field(previous, "url")
            } else {
                raw
            };
            if raw.len() > 4096
                || raw.contains(['\r', '\n', '\0', '\\'])
                || !Url::parse(raw).is_ok_and(|url| {
                    matches!(url.scheme(), "http" | "https")
                        && url.host().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                })
            {
                return Err(Error::bad(
                    "请提供不含用户名、密码的 HTTP 或 HTTPS MCP 地址。",
                ));
            }
            result["url"] = json!(raw);
            if kind == "sse" {
                result["type"] = json!("sse");
            }
            if let Some(headers) = transport.get("headers") {
                let previous_headers = previous.get("headers").unwrap_or(&previous["http_headers"]);
                let values = restore_map(headers, previous_headers, previous["url"] == raw)?;
                if values
                    .as_object()
                    .unwrap()
                    .values()
                    .any(|v| v.as_str().is_some_and(|s| s.contains(['\r', '\n'])))
                {
                    return Err(Error::bad("请求头不能包含换行。"));
                }
                result[if app == "codex" {
                    "http_headers"
                } else {
                    "headers"
                }] = values;
            }
        }
        _ => return Err(Error::bad("不支持此 MCP 传输方式。")),
    }
    Ok(result)
}

fn change(core: &Core, app: &str, name: &str, request: Option<&Value>) -> Result<Value> {
    let mut plan = Plan::default();
    let mut config = open(core, &mut plan, app)?;
    let previous = &config.doc[config.group][name];
    if request.is_none() && config.doc[config.group].get(name).is_none() {
        return Err(Error::missing("MCP 服务器不存在。"));
    }
    let active = request
        .and_then(|p| p["enabled"].as_bool())
        .unwrap_or_else(|| enabled(&config.doc, previous, name));
    let next = request
        .map(|p| server(app, &p["transport"], active, previous))
        .transpose()?;
    if app == "claude" {
        if config.doc.get(config.group).is_none() {
            config.doc[config.group] = json!({});
        }
        if let Some(value) = next {
            config.doc[config.group][name] = value;
        } else {
            config.doc[config.group]
                .as_object_mut()
                .unwrap()
                .remove(name);
        }
        let mut disabled = array(&config.doc["disabledMcpServers"]).to_vec();
        disabled.retain(|v| v != name);
        if request.is_some() && !active {
            disabled.push(json!(name));
        }
        if !disabled.is_empty() || config.doc.get("disabledMcpServers").is_some() {
            config.doc["disabledMcpServers"] = Value::Array(disabled);
        }
        plan.put_json(core, &config.file, &config.doc)?;
    } else {
        let raw = toml::subtree(&config.raw, &[config.group, name], next.as_ref())?;
        config.doc = toml::parse(&raw)?;
        plan.put(core, &config.file, raw)?;
    }
    configs::commit_plan(
        core,
        app,
        if request.is_some() {
            "保存 MCP 服务器"
        } else {
            "移除 MCP 服务器"
        },
        plan,
    )?;
    Ok(if request.is_some() {
        item(app, name, &config)
    } else {
        Value::Null
    })
}

pub(super) fn upsert(core: &Core, p: &Value) -> Result<Value> {
    only(p, &["name", "target", "enabled", "transport"])?;
    bools(p, &["enabled"])?;
    change(
        core,
        target(field(p, "target"))?,
        name(field(p, "name"))?,
        Some(p),
    )
}

pub(super) fn remove(core: &Core, app: &str, key: &str) -> Result<Value> {
    change(core, app, name(key)?, None)
}
