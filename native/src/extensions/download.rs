use super::{Markers, Plan, Secrets, array, bools, field, native_dl, only};
use crate::{
    Core, Error, Result,
    configs::{
        self, download as native,
        files::{self, home_path, json_text, managed_bytes, parse_json},
    },
    now,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(super) const BLOCK: Markers = Markers {
    start: native::START,
    end: native::END,
    label: "直连下载规则",
};
const TARGETS: [(&str, &str, &str); 8] = [
    ("codex", "Codex", ".codex/AGENTS.md"),
    ("claude-code", "Claude Code", ".claude/CLAUDE.md"),
    ("gemini-cli", "Gemini CLI", ".gemini/GEMINI.md"),
    (
        "antigravity",
        "Antigravity",
        ".gemini/config/plugins/phuket-direct-download/rules/AGENTS.md",
    ),
    ("deepseek-harness", "DeepSeek Harness", ".dsh/AGENTS.md"),
    (
        "windsurf",
        "Windsurf",
        ".codeium/windsurf/memories/global_rules.md",
    ),
    ("opencode", "OpenCode", ".config/opencode/AGENTS.md"),
    ("cline", "Cline", ".cline/rules/phuket-direct-download.md"),
];
const PLUGIN_HINT: &str = "./rules/AGENTS.md";

pub(super) fn runtime(core: &Core) -> PathBuf {
    home_path(core, ".phuket-switch/direct-download")
}
fn targets(core: &Core, plan: &mut Plan) -> Result<Value> {
    let mut result = json!({});
    for (id, name, relative) in TARGETS {
        let path = home_path(core, relative);
        let src = plan.read(core, &path)?;
        let directory = match id {
            "antigravity" => home_path(core, ".gemini/config"),
            "windsurf" => home_path(core, ".codeium/windsurf"),
            "cline" => home_path(core, ".cline"),
            _ => path.parent().unwrap().to_owned(),
        };
        let exists = src.is_some();
        let detected = exists || directory.is_dir();
        let managed = BLOCK.read(src.unwrap_or_default())?;
        let injected = managed.is_some();
        let legacy = managed.is_some_and(native::legacy_rule);
        let native_rule = managed.is_some_and(|block| block.contains(native::LAUNCHER) && !legacy);
        result[id] = json!({"id":id,"name":name,"path":path,"exists":exists,"detected":detected,"injected":injected,"native":native_rule,"needsMigration":legacy});
    }
    Ok(result)
}

fn plugin(core: &Core, plan: &mut Plan, install: bool) -> Result<()> {
    let file = home_path(
        core,
        ".gemini/config/plugins/phuket-direct-download/plugin.json",
    );
    let template = json!({"name":"phuket-direct-download","version":"1.0.0","displayName":"Phuket Direct Download","rules":[PLUGIN_HINT]});
    let Some(raw) = plan.read(core, &file)? else {
        if install {
            plan.put_json(core, &file, &template)?;
        }
        return Ok(());
    };
    let mut value = parse_json(Some(raw))?;
    if value["name"] != template["name"]
        || !value["rules"]
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string))
    {
        return Err(Error::conflict(
            "检测到非本程序管理的下载插件配置，未修改。",
        ));
    }
    let list = value["rules"].as_array_mut().unwrap();
    if install {
        if !list.iter().any(|v| v == PLUGIN_HINT) {
            list.push(json!(PLUGIN_HINT));
            plan.put_json(core, &file, &value)?;
        }
    } else if raw == json_text(&template)? {
        plan.stage(core, &file, None)?;
    } else if list.iter().any(|v| v == PLUGIN_HINT) {
        list.retain(|v| v != PLUGIN_HINT);
        plan.put_json(core, &file, &value)?;
    }
    Ok(())
}

pub(super) fn effective(core: &Core, cfg: &Value) -> Result<Value> {
    let route = if cfg["mode"] == "follow-bypass" {
        let bypass = core.db.get("directBypass")?;
        if bypass["enabled"] == true {
            bypass
        } else {
            json!({"mode":"skip-proxy","interfaceName":"","dnsServers":[]})
        }
    } else {
        cfg.clone()
    };
    if !matches!(field(&route, "mode"), "physical-nic" | "skip-proxy")
        || !route["dnsServers"].as_array().is_some_and(|list| {
            list.len() <= 4
                && list.iter().all(|s| {
                    s.as_str()
                        .is_some_and(|s| s.parse::<std::net::IpAddr>().is_ok())
                })
        })
        || field(&route, "interfaceName").chars().any(char::is_control)
    {
        return Err(Error::bad("下载线路、网卡或 DNS 设置无效。"));
    }
    Ok(route)
}

pub(super) fn route_args(route: &Value) -> Vec<String> {
    let mut args = Vec::new();
    if route["mode"] == "skip-proxy" {
        args.push("--system-route".into());
    } else {
        args.push("--physical-nic".into());
        let iface = field(route, "interfaceName");
        if !iface.is_empty() {
            args.push(format!("--interface={iface}"));
        }
    }
    let dns: Vec<_> = array(&route["dnsServers"])
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if !dns.is_empty() {
        args.push("--dns".into());
        args.push(dns.join(","));
    }
    args
}

fn quote(s: &str, windows: bool) -> Result<String> {
    if s.chars().any(char::is_control) {
        return Err(Error::bad("下载命令中不能包含控制字符。"));
    }
    let mut quoted = "\"".to_owned();
    for ch in s.chars() {
        if windows && matches!(ch, '"' | '\x60' | '$' | '\u{2018}'..='\u{201e}') {
            quoted.push('\x60');
        } else if !windows && matches!(ch, '"' | '\x60' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    Ok(quoted)
}

pub(super) fn rule(config: &Value, launcher: &str, route: &Value, win: bool) -> Result<String> {
    let command = native::command(launcher, win)?;
    let mut args = route_args(route);
    for arg in &mut args {
        if let Some(name) = arg.strip_prefix("--interface=") {
            *arg = format!("--interface={}", quote(name, win)?);
        }
    }
    args.extend([
        "-c".to_owned(),
        config["connections"].to_string(),
        "--retries".to_owned(),
        config["retries"].to_string(),
    ]);
    let rate = field(config, "maxRate");
    if !rate.is_empty() {
        args.extend(["--max-rate".into(), rate.to_owned()]);
    }
    if config["resume"] != true {
        args.push("--no-resume".into());
    }
    let route_note = if route["mode"] == "physical-nic" {
        "绑定物理网卡，绕过应用代理和 VPN/TUN 路由；不可用时请报告错误。"
    } else {
        "跳过应用代理，使用系统路由；操作系统的 VPN/TUN 路由仍然有效。"
    };
    let code = if win { "powershell" } else { "sh" };
    let flags = args.join(" ");
    let mut out = format!(
        "{}\n## 文件下载\n\n下载 HTTP(S) 文件、压缩包和模型时请使用 Phuket Switch 原生下载器，不要使用 curl、wget 或 Invoke-WebRequest。\n{route_note}\n\n保留下面的参数，将 URL 和保存目录替换为实际值：\n\x60\x60\x60{code}\n{command} {flags} -d \"downloads\" --json \"URL\"\n\x60\x60\x60\n\n",
        BLOCK.start
    );
    out.push_str("- 先用 \x60--info --json\x60 检查元数据，暂不保存文件。\n- 默认断点续传；\x60--no-resume\x60 从头下载，\x60-c N\x60 指定并发连接数。\n- 批量下载：\x60-i urls.txt -j 3 -d \"downloads\"\x60，每行一个网址。\n- 校验已知摘要：\x60--sha256 HEX\x60。解压：\x60--extract\x60。\n");
    if config["enableTorrent"] == true {
        out.push_str("- 下载本地 .torrent 文件或带引号的 magnet: 地址时，沿用该下载器及 \x60-d \"downloads\"\x60。\n- 用 \x60--bt-info\x60 列出文件，\x60--bt-select \"0,*.bin\"\x60 选择编号或匹配项。\n");
    }
    out.push_str("\n先核对退出状态和 JSON 结果，再报告已保存的路径。\n");
    let extra = field(config, "customInstructions").trim();
    if !extra.is_empty() {
        out.push('\n');
        out.push_str(extra);
        out.push('\n');
    }
    out.push_str(BLOCK.end);
    if BLOCK.read(&out)? != Some(&out) {
        return Err(Error::bad("生成的下载规则标记无效。"));
    }
    Ok(out)
}

fn selected(req: &Value, install: bool) -> Result<Vec<&str>> {
    if install {
        only(
            req,
            &[
                "mode",
                "interfaceName",
                "dnsServers",
                "connections",
                "retries",
                "maxRate",
                "resume",
                "enableTorrent",
                "targets",
                "customInstructions",
            ],
        )?;
        bools(req, &["resume", "enableTorrent"])?;
    } else {
        only(req, &["targets", "removeScripts"])?;
        bools(req, &["removeScripts"])?;
    }
    let targets = req["targets"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= TARGETS.len())
        .ok_or_else(|| Error::bad("请至少选择一个下载适配目标。"))?;
    let mut ids = Vec::new();
    for target in targets {
        let id = target
            .as_str()
            .filter(|id| TARGETS.iter().any(|row| row.0 == *id))
            .ok_or_else(|| Error::bad("下载适配目标无效。"))?;
        if ids.contains(&id) {
            return Err(Error::bad("不能重复选择同一下载目标。"));
        }
        ids.push(id);
    }
    Ok(ids)
}

fn flags(live: &Value, ids: &[&str], install: bool) -> Value {
    let mut map = json!({});
    for (id, _, _) in TARGETS {
        map[id] = json!(if ids.contains(&id) {
            install
        } else {
            live[id]["injected"] == true
        });
    }
    map
}

fn validate(cfg: &mut Value) -> Result<()> {
    files::validate_download(cfg).map_err(|_| {
        Error::bad("下载参数无效，请检查线路、网卡、DNS、连接数、重试次数、限速和补充要求。")
    })?;
    let rate = field(cfg, "maxRate");
    if !rate.is_empty() {
        let size = rate
            .trim_end_matches(|c: char| c.is_ascii_alphabetic())
            .parse::<f64>()
            .unwrap_or_default();
        let scale = if rate.to_ascii_uppercase().contains('G') {
            3
        } else if rate.to_ascii_uppercase().contains('M') {
            2
        } else if rate.to_ascii_uppercase().contains('K') {
            1
        } else {
            0
        };
        if size * 1024_f64.powi(scale) < 1.0 {
            return Err(Error::bad("下载限速不能小于每秒一个字节。"));
        }
    }
    Ok(())
}

fn display(secrets: &Secrets, bytes: Option<&[u8]>) -> Option<String> {
    bytes.map(|bytes| secrets.clean(&String::from_utf8_lossy(bytes)))
}

fn rule_with(core: &Core, config: &Value, secrets: &Secrets) -> Result<String> {
    let path = native::launcher(core);
    let route = effective(core, config)?;
    let rendered = rule(config, native::shell_path(&path)?, &route, cfg!(windows))?;
    let text = secrets.clean(&rendered);
    if BLOCK.read(&text)? != Some(&text) || native::legacy_rule(&text) {
        return Err(Error::bad(
            "下载规则包含旧版命令或无效标记，请检查补充要求。",
        ));
    }
    Ok(text)
}

fn view(core: &Core) -> Result<Value> {
    let mut cfg = core.db.get("directDownload")?;
    validate(&mut cfg)?;
    let secrets = Secrets::collect(core, "")?;
    if let Some(s) = cfg["customInstructions"].as_str() {
        cfg["customInstructions"] = json!(secrets.clean(s));
    }
    let root = runtime(core);
    let cmd = native::launcher(core);
    let current = managed_bytes(core, &cmd)?;
    let expected = native::content(core)?;
    let runtime = native_dl::info(core);
    let installed = current.as_deref() == Some(expected.as_bytes()) && runtime["available"] == true;
    let modified = current
        .as_deref()
        .is_some_and(|bytes| !std::str::from_utf8(bytes).is_ok_and(native::owned));
    let live = targets(core, &mut Plan::default())?;
    let migration = TARGETS
        .iter()
        .any(|(id, _, _)| live[*id]["needsMigration"] == true);
    let mut warnings = Vec::new();
    let mut preview_cfg = cfg.clone();
    if native::legacy_rule(field(&cfg, "customInstructions")) {
        warnings.push("旧补充要求中包含旧版下载命令，预览已略去。请先更新补充要求再写入。");
        preview_cfg["customInstructions"] = json!("");
    }
    if migration {
        warnings.push(
            "检测到旧版下载规则。请选中需要升级的客户端后写入；未选择的规则和原脚本保持不变。",
        );
    }
    if modified {
        warnings.push("启动器路径已有非本程序管理或手动修改的文件，不会自动覆盖或删除。");
    } else if current.is_some() && !installed && runtime["available"] == true {
        warnings.push("程序位置已变化，请重新写入以更新启动器。");
    }
    // 保留旧管理端读取的字段，实际执行始终只指向随包原生程序。
    Ok(
        json!({"config":cfg,"runtime":runtime,"python":runtime,"runtimeDir":root,
        "scriptPath":native::program(core),"cmdPath":cmd,"scriptInstalled":installed,"launcherInstalled":installed,
        "launcherModified":modified,"liveTargets":live,"needsMigration":migration,"warnings":warnings,
        "previewMarkdown":rule_with(core,&preview_cfg,&secrets)?,"updatedAt":now()}),
    )
}

pub(super) async fn status(core: &Core) -> Result<Value> {
    view(core)
}

fn commit(core: &Core, mut plan: Plan, mut config: Value, reason: &str) -> Result<Value> {
    if config != core.db.get("directDownload")? || plan.targets().any(|v| v.differs()) {
        config["updatedAt"] = json!(now());
    }
    plan.download = Some(config);
    let system = configs::commit_plan(core, "codex", reason, plan)?;
    Ok(json!({"system":system,"status":view(core)?}))
}

pub(super) async fn install(core: &Core, req: &Value, preview: bool) -> Result<Value> {
    let selection = selected(req, true)?;
    let _guard = core.changes.lock().await;
    let mut plan = Plan::default();
    let live = targets(core, &mut plan)?;
    let mut config = core.db.get("directDownload")?;
    for (k, v) in req.as_object().unwrap() {
        if k != "targets" {
            config[k] = v.clone();
        }
    }
    config["enabled"] = json!(true);
    config["targets"] = flags(&live, &selection, true);
    if let Some(rate) = config["maxRate"].as_str() {
        config["maxRate"] = json!(rate.trim());
    }
    validate(&mut config)?;
    let secrets = Secrets::collect(core, "")?;
    config["interfaceName"] = json!(field(&config, "interfaceName").trim());
    if let Some(note) = config["customInstructions"].as_str() {
        config["customInstructions"] = json!(secrets.clean(note));
    }
    let block = rule_with(core, &config, &secrets)?;
    let mut upgrading = false;
    for id in selection {
        upgrading |= live[id]["needsMigration"] == true;
        if id == "antigravity" {
            plugin(core, &mut plan, true)?;
        }
        let file = Path::new(field(&live[id], "path"));
        let next = BLOCK.edit(plan.read(core, file)?.unwrap_or_default(), Some(&block))?;
        if id == "windsurf" && next.encode_utf16().count() > 12000 {
            return Err(Error::conflict(
                "Windsurf 全局规则将超过 12,000 个字符，请先精简原文件或补充要求。",
            ));
        }
        plan.put(core, file, next)?;
    }
    let path = native::launcher(core);
    let available = native::available(core);
    if !preview && !available {
        return Err(Error::missing(
            "随包原生下载器 phuket-dl 不可用，未修改下载规则。",
        ));
    }
    let cmd = native::content(core)?;
    let before = plan.read(core, &path)?;
    native::guard(core, &path, before.map(str::as_bytes), Some(cmd.as_bytes()))?;
    plan.put(core, &path, cmd)?;
    if preview {
        let files: Vec<_> = plan
            .targets()
            .map(|f| {
                json!({"path":f.file,
            "before":display(&secrets,f.before.as_deref()),
            "after":display(&secrets,f.next.as_ref().and_then(|v|v.as_deref()))})
            })
            .collect();
        let mut warnings = Vec::new();
        if !available {
            warnings.push("没有可用的随包原生下载器，本次只能预览。");
        }
        if upgrading {
            warnings.push("所选旧规则将改为调用原生启动器；旧版下载脚本不修改、不删除。");
        }
        return Ok(
            json!({"files":files,"warnings":warnings,"previewMarkdown":block,"runtime":native_dl::info(core)}),
        );
    }
    commit(core, plan, config, "应用原生直连下载器")
}

pub(super) async fn remove(core: &Core, req: &Value) -> Result<Value> {
    let selection = selected(req, false)?;
    let _guard = core.changes.lock().await;
    let mut plan = Plan::default();
    let live = targets(core, &mut plan)?;
    for &id in &selection {
        if live[id]["injected"] != true {
            continue;
        }
        let file = Path::new(field(&live[id], "path"));
        let src = plan.read(core, file)?.unwrap_or_default();
        let rest = BLOCK.edit(src, None)?;
        let empty = rest.trim().is_empty();
        if empty && id == "antigravity" {
            plugin(core, &mut plan, false)?;
        }
        let next = if empty && matches!(id, "cline" | "antigravity") {
            None
        } else {
            Some(rest.into_bytes())
        };
        plan.stage(core, file, next)?;
    }
    let mut config = core.db.get("directDownload")?;
    config["targets"] = flags(&live, &selection, false);
    let enabled = config["targets"]
        .as_object()
        .unwrap()
        .values()
        .any(|v| v == true);
    config["enabled"] = json!(enabled);
    if !enabled && req["removeScripts"] != false {
        let path = native::launcher(core);
        if let Some(text) = plan.read(core, &path)? {
            if native::owned(text) {
                plan.stage(core, &path, None)?;
            } else {
                plan.warnings
                    .push("同名启动器不是原生版下发的文件或已被手工修改，已保留。");
            }
        }
    }
    validate(&mut config)?;
    commit(core, plan, config, "移除原生直连下载规则")
}
