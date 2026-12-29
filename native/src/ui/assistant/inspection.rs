//! 体检、单项操作和全局报告是三种独立任务。只保留本窗口最近一次体检的结构化摘要。
use super::*;
use log_report::inspection::Batch;

pub(super) const PATH: &str = "/api/desktop/assistant/diagnose";
pub(super) const OLD: &str = "/api/assistant/rescue";
type Owner = (Option<i64>, Option<u64>);
fn owner(app: &Studio) -> Owner {
    (app.account_owner, usage::owner(&app.data("auth")))
}

#[derive(Default)]
pub(super) struct Inspection {
    pub(super) open: bool,
    pub(super) last: Option<Summary>,
    pub(super) error: Option<&'static str>,
    pub(super) legacy: bool,
    owner: Owner,
    task: Option<Task>,
    armed: Option<bool>,
}
struct Task {
    generation: u64,
    path: String,
    action: String,
}

pub(super) struct Summary {
    pub(super) batch: Option<Batch>,
    pub(super) reason: &'static str,
    pub(super) findings: Vec<Finding>,
    pub(super) steps: Vec<Step>,
}
pub(super) struct Finding {
    pub(super) title: &'static str,
    pub(super) severity: &'static str,
    pub(super) action: Option<&'static str>,
    pub(super) client: &'static str,
    pub(super) pending: bool,
}
pub(super) struct Step {
    pub(super) name: &'static str,
    pub(super) ok: bool,
    pub(super) duration: Option<u64>,
}

fn finding(item: &Value) -> Option<Finding> {
    let severity = match s(item, "severity") {
        "error" => "error",
        "warn" => "warn",
        "ok" => "ok",
        _ => return None,
    };
    if !item["title"].is_string() || !item["detail"].is_string() {
        return None;
    }
    let id = s(item, "id");
    let requested = s(item, "recommendedAction");
    let client = APPS
        .iter()
        .copied()
        .find(|c| *c == s(item, "recommendedAppType"))
        .unwrap_or_default();
    let (title, allowed) = match id {
        "proxy-stopped-with-takeover" => ("采样时代理未运行，仍有客户端接管", "restart_proxy"),
        "proxy-running" => ("采样时代理正在监听", ""),
        "proxy-idle" => ("采样时未启动代理，无接管冲突", ""),
        "recent-proxy-errors" => ("有失败请求待核实", "switch_to_http"),
        "recent-proxy-unknown" => ("现有记录不足以判断模型请求状态", ""),
        "recent-proxy-fallback" => ("HTTP 已回复，WS 恢复仍待确认", "switch_to_http"),
        "recent-proxy-ok" => ("所查记录未发现转发错误", ""),
        "recent-proxy-history" => ("历史失败不计入待核实", ""),
        "recent-proxy-unavailable" => ("本次请求记录不可用", ""),
        "network-check" | "network-probe-result" | "bypass-switched" => {
            let label = match severity {
                "ok" => "入口检测通过，未测试模型回复",
                "warn" => "入口或线路需要核对",
                _ => "网络入口检测未通过",
            };
            let action = match requested {
                "enable_direct_bypass" => "enable_direct_bypass",
                "disable_direct_bypass" => "disable_direct_bypass",
                "run_network_check" => "run_network_check",
                _ => "",
            };
            (label, action)
        }
        "low-balance" => ("请核对账户可用额度", ""),
        "cli-unavailable" => ("未能完整检查本地配置", ""),
        "backups-available" => ("已有可回滚配置备份", ""),
        _ if !client.is_empty() && id == format!("cli-warn-{client}") => {
            ("本地配置存在警告", "disable_broken_takeover")
        }
        _ => ("本机检查项", ""),
    };
    Some(Finding {
        title,
        severity,
        action: (!allowed.is_empty() && allowed == requested).then_some(allowed),
        client,
        pending: id == "recent-proxy-errors",
    })
}

impl Summary {
    fn parse(mut result: Value, legacy: bool) -> Option<Self> {
        if result["action"] != "diagnose_all"
            || result["ok"] != true
            || result["changed"] != false
            || !result["summary"].is_string()
            || !result["refreshTopics"]
                .as_array()?
                .iter()
                .all(|v| v == "startupNetwork")
        {
            return None;
        }
        let findings = result["findings"]
            .as_array()?
            .iter()
            .map(finding)
            .collect::<Option<Vec<_>>>()?;
        if findings.is_empty() || findings.len() > 32 {
            return None;
        }
        let steps = result["steps"]
            .as_array()?
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let (tool, name) = match i {
                    0 => ("run_network_check", "网络入口与 DNS"),
                    1 => ("diagnose_all", "汇总体检"),
                    _ => return None,
                };
                if s["mutated"] != false
                    || s.get("tool").is_some_and(|v| v != tool)
                    || !s["label"].is_string()
                {
                    return None;
                }
                Some(Step {
                    name,
                    ok: s["ok"].as_bool()?,
                    duration: s["durationMs"].as_u64(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        if steps.len() != 2 {
            return None;
        }
        let unavailable = arr(&result["findings"])
            .iter()
            .any(|i| i["id"] == "recent-proxy-unavailable");
        let reason = if legacy {
            "旧版体检未提供本次请求报告。"
        } else if unavailable {
            "本次日志不可用，无法核实请求数量。"
        } else {
            "本次收据未通过核对，未开放复制。"
        };
        let batch = if legacy || unavailable {
            None
        } else {
            Batch::read(result["inspection"].take())
                .filter(|b| (b.pending > 0) == findings.iter().any(|f| f.pending))
        };
        Some(Self {
            batch,
            reason,
            findings,
            steps,
        })
    }
}

pub(super) fn confirm(app: &mut Studio, legacy: bool) {
    if app.busy(RESCUE)
        || app.busy("清空日志")
        || app.modal.is_some()
        || legacy && !app.assistant.inspection.legacy
    {
        return;
    }
    app.assistant.inspection.armed = Some(legacy);
    let extra = if legacy {
        "旧版不提供本次请求报告。"
    } else {
        ""
    };
    app.confirm(if legacy{"使用旧版体检"}else{"一键全面体检"},
        &format!("读取本地配置警告和最近 25 条代理日志，并发起直连、已有代理和 DNS 检测。只检测入口，不发送模型请求，不写入配置。{extra}"),
        RESCUE,"POST",if legacy{OLD}else{PATH},if legacy{json!({"action":"diagnose_all"})}else{json!({})},"",&[]);
}

pub(in crate::ui) fn begin(app: &mut Studio, job: &Query) -> bool {
    if app.page != Page::Assistant
        || app.hidden
        || app.quit
        || app.assistant.inspection.owner != owner(app)
        || job.method != "POST"
    {
        return false;
    }
    let info = &mut app.assistant.inspection;
    let action = match job.path.as_str() {
        PATH if job.params == json!({}) => "diagnose_all",
        OLD => s(&job.params, "action"),
        "/api/desktop/backups/rescue" => "restore_latest_backup",
        _ => return false,
    };
    if action == "diagnose_all" {
        if info.armed.take() != Some(job.path == OLD) || app.proxy.report.is_some() {
            return false;
        }
        info.open = true;
        info.last = None;
        info.legacy = false;
    }
    info.error = None;
    info.task = Some(Task {
        generation: job.generation,
        path: job.path.clone(),
        action: action.into(),
    });
    true
}

pub(in crate::ui) fn leave(app: &mut Studio) {
    if app.page == Page::Assistant {
        log_report::cancel(app);
    }
    if app.modal.as_ref().is_some_and(|c| c.query.key == RESCUE) {
        app.modal = None;
    }
    let info = &mut app.assistant.inspection;
    info.armed = None;
    if info
        .task
        .as_ref()
        .is_some_and(|t| t.action == "diagnose_all")
    {
        info.task = None;
    }
}

pub(in crate::ui) fn clear(app: &mut Studio) {
    leave(app);
    app.assistant.inspection = Inspection {
        owner: owner(app),
        ..Default::default()
    };
    if !app.busy(RESCUE) {
        app.cache.remove(RESCUE);
    }
}

pub(in crate::ui) fn guard(app: &mut Studio) {
    if app.hidden || app.quit || app.assistant.inspection.owner != owner(app) {
        clear(app);
    } else if app.page == Page::Assistant {
        if !app.ctx.input(|i| i.focused) {
            leave(app);
        }
        if !app.modal.as_ref().is_some_and(|c| c.query.key == RESCUE) {
            app.assistant.inspection.armed = None;
        }
    }
}

// 体检收据不进入普通缓存。其他已确认动作继续沿用原有刷新和备份处理，只交回固定字段。
pub(in crate::ui) fn receive(app: &mut Studio, reply: &mut Reply) -> bool {
    if !app
        .cache
        .get(RESCUE)
        .is_some_and(|c| c.busy && c.generation == reply.generation)
    {
        return true;
    }
    let task = app.assistant.inspection.task.take();
    let Some(task) = task.filter(|t| {
        t.generation == reply.generation
            && t.path == reply.path
            && app.assistant.inspection.owner == owner(app)
    }) else {
        app.cache.remove(RESCUE);
        return true;
    };
    if task.action != "diagnose_all" {
        let valid = reply.done.as_ref().is_ok_and(|v| {
            v["action"] == task.action
                && v["ok"].is_boolean()
                && v["changed"].is_boolean()
                && v["refreshTopics"].is_array()
        });
        if valid {
            let value = reply.done.as_mut().unwrap();
            let ok = value["ok"] == true;
            let title = rescue::label(&task.action);
            let result = if !ok {
                "操作未完成，请核对当前状态。"
            } else if task.action == "run_network_check" {
                "入口已响应，未验证模型回复。"
            } else if task.action == "restart_proxy" {
                "监听已恢复，模型回复仍待新请求验证。"
            } else if value["changed"] != true {
                "未修改配置，未验证模型回复。"
            } else {
                "操作已执行，模型回复仍待新请求验证。"
            };
            let topics = value["refreshTopics"].take();
            let changed = value["changed"] == true;
            *value = json!({"action":task.action,"ok":ok,"changed":changed,"summary":format!("{title} · {result}"),"refreshTopics":topics});
        } else {
            reply.done = Err(crate::Error::bad(
                "未收到可核对的操作结果。请检查当前状态。",
            ));
        }
        return false;
    }
    app.cache.remove(RESCUE);
    if app.page != Page::Assistant
        || app.hidden
        || app.quit
        || app.busy("清空日志")
        || !app.ctx.input(|i| i.focused)
    {
        return true;
    }
    let info = &mut app.assistant.inspection;
    if task.path == PATH
        && matches!(&reply.done, Err(e) if e.status==404 && e.code=="NOT_FOUND" && e.message=="接口不存在或方法不匹配。")
    {
        info.legacy = true;
        info.error = Some("当前内核没有本次体检接口，可手动选择旧版体检。");
        return true;
    }
    let result = reply.done.as_mut().ok().map(Value::take);
    let recheck = result.as_ref().is_some_and(|v| {
        arr(&v["refreshTopics"])
            .iter()
            .any(|topic| topic == "startupNetwork")
    });
    info.last = result.and_then(|v| Summary::parse(v, task.path == OLD));
    if info.last.is_none() {
        info.error = Some("未取得可信的体检结果。未重试，也未生成报告。");
    } else {
        app.assistant.highlight_rescue = false;
        if recheck {
            app.invalidate("network");
            app.invalidate(STATUS);
        }
    }
    true
}
