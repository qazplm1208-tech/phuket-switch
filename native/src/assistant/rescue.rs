//! 确定性的离线救急。仅检查入口、读取本地证据或执行用户明确选中的修复，不调用助手模型。
use super::*;
use privacy::Secrets;

const ACTIONS: [&str; 8] = [
    "diagnose_all",
    "run_network_check",
    "switch_to_http",
    "enable_direct_bypass",
    "disable_direct_bypass",
    "restart_proxy",
    "disable_broken_takeover",
    "restore_latest_backup",
];

fn finding(id: &str, level: &str, title: &str, detail: &str, action: Option<&str>) -> Value {
    let mut result = json!({"id":id,"severity":level,"title":title,"detail":detail});
    if let Some(action) = action {
        result["recommendedAction"] = json!(action);
    }
    result
}

async fn network(core: &Core, p: &mut Progress, step: &str) -> (Value, bool) {
    let start = Instant::now();
    let net = call(core, "POST", "/api/network/startup-check", json!({})).await;
    let rec = match net {
        Ok(result) if result["recommendation"].is_object() => result["recommendation"].clone(),
        Ok(_) => json!({"title":"已完成网络入口检测","summary":"本轮未返回线路建议。"}),
        Err(e) => json!({"kind":"all_failed","title":"暂时无法完成入口检测","summary":e.message}),
    };
    let ok = rec["kind"] != "all_failed";
    p.record(
        step,
        if step == "recheck_network" {
            "复测网络连通性"
        } else {
            "双路测网与 DNS 检查"
        },
        first(&[s(&rec, "title"), "已完成网络入口检测"]),
        ok,
        false,
        start,
    );
    p.topics(&["startupNetwork"]);
    (rec, ok)
}

fn net_finding(core: &Core, rec: &Value, full: bool) -> Result<Value> {
    let bypass = core.db.get("directBypass")?["enabled"] == true;
    let failed = rec["kind"] == "all_failed";
    let level = if failed {
        "error"
    } else if rec["needsAttention"] == true {
        "warn"
    } else {
        "ok"
    };
    let suggestion = match rec["suggestedDirectBypassEnabled"].as_bool() {
        Some(true) if !bypass => Some("enable_direct_bypass"),
        Some(false) if bypass => Some("disable_direct_bypass"),
        _ if full && failed => Some("run_network_check"),
        _ => None,
    };
    Ok(finding(
        if full {
            "network-check"
        } else {
            "network-probe-result"
        },
        level,
        s(rec, "title"),
        &format!(
            "{} 只检测首页和模型列表入口，不验证具体模型是否能生成回复。",
            s(rec, "summary")
        ),
        suggestion,
    ))
}

fn cached_balance(balance: &Value) -> Option<Value> {
    let n = balance.as_f64().filter(|n| *n <= 0.0)?;
    // 既有账户投影会在未上报余额时补零。仅凭缓存无法区分未报和确实为零。
    if n == 0.0 {
        return Some(finding(
            "low-balance",
            "warn",
            "本机缓存余额为 0，也可能是网站未上报余额",
            "请刷新账户资料核对可用余额和密钥额度。仅凭缓存不能认定 403 或 402 是余额不足。",
            None,
        ));
    }
    Some(finding(
        "low-balance",
        "warn",
        &format!("PhuketAI 账户缓存余额为 {n}"),
        "余额不足可能导致分组返回 403 或 402，请核对额度或切换其他供应商。",
        None,
    ))
}

fn unavailable() -> Value {
    finding(
        "recent-proxy-unavailable",
        "warn",
        "本次请求记录不可用",
        "无法可靠读取本次记录，未生成报告。其他检查不受影响。",
        None,
    )
}
// 网络检查开始前，只读取一次日志；判定、两份回执共用同一批记录与采样时刻。
fn local_diagnosis(core: &Core, desktop: bool) -> Result<(Value, Vec<Value>, Value)> {
    let mut items = Vec::new();
    let mut inspection = Value::Null;
    let status = core.proxy_status()?;
    let apps = inspect::takeovers(&status);
    if status["running"] != true && !apps.is_empty() {
        items.push(finding(
            "proxy-stopped-with-takeover",
            "error",
            &format!("本地代理未运行，但 {} 仍处于接管状态", apps.join("、")),
            "对应客户端无法连接本地端口。请重启本地代理，或解除代理接管恢复直连。",
            Some("restart_proxy"),
        ));
    } else if status["running"] == true {
        let detail = if apps.is_empty() {
            "当前无客户端接管，运行待命。".to_owned()
        } else {
            format!("已接管：{}", apps.join("、"))
        };
        items.push(finding(
            "proxy-running",
            "ok",
            &format!("本地代理运行正常（{}）", s(&status, "baseUrl")),
            &detail,
            None,
        ));
    } else {
        items.push(finding(
            "proxy-idle",
            "ok",
            "本地代理未启动（无接管冲突）",
            "各客户端直接连接各自配置的供应商地址。",
            None,
        ));
    }
    let logs = match core.db.logs(None, crate::diagnostics::INSPECTION_LIMIT) {
        Ok(logs) => Some(logs),
        Err(e) if !desktop => return Err(e),
        // 桌面日志不可读时，不能以空库或全量替代。仍完成其余检查。
        Err(_) => None,
    };
    if let Some(logs) = logs {
        let sampled_at = chrono::Utc::now();
        let rows = list(&logs["items"]);
        let assessment = health::assess(rows, &status, sampled_at);
        if let Some(item) = assessment.finding {
            items.push(item);
        }
        if desktop {
            inspection = crate::diagnostics::inspection_report(
                rows,
                &assessment.pending,
                assessment.unknown,
                sampled_at,
            );
            if inspection.is_null() {
                items.push(unavailable());
            }
        }
    } else {
        items.push(unavailable());
    }
    Ok((status, items, inspection))
}

async fn diagnose(
    core: &Core,
    items: &mut Vec<Value>,
    p: &mut Progress,
    inspection: Option<&mut Value>,
) -> Result<String> {
    let local = core.clone();
    let desktop = inspection.is_some();
    let (status, findings, receipt) =
        tokio::task::spawn_blocking(move || local_diagnosis(&local, desktop)).await??;
    items.extend(findings);
    if let Some(slot) = inspection {
        *slot = receipt;
    }
    let (rec, _) = network(core, p, "run_network_check").await;
    items.push(net_finding(core, &rec, true)?);
    match inspect::live(core).await {
        Ok(live) => {
            for state in list(&live) {
                let warnings = list(&state["warnings"])
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>();
                if warnings.is_empty() {
                    continue;
                }
                let app = canonical(s(state, "appType"));
                let active = status["takeover"][app] == true && APPS.contains(&app);
                let mut item = finding(
                    &format!("cli-warn-{app}"),
                    "warn",
                    &format!("{app} 本地配置文件存在警告"),
                    &warnings.join("；"),
                    active.then_some("disable_broken_takeover"),
                );
                if active {
                    item["recommendedAppType"] = json!(app);
                }
                items.push(item);
            }
        }
        Err(e) => items.push(finding(
            "cli-unavailable",
            "warn",
            "未能完整检查本地配置",
            &e.message,
            None,
        )),
    }
    let session = core.db.get("phuketSession")?;
    if let Some(item) = cached_balance(&session["account"]["balance"]) {
        items.push(item);
    }
    let backups = core.db.backups(None)?;
    if let Some(latest) = backups.first() {
        items.push(finding(
            "backups-available",
            "ok",
            &format!("本地共有 {} 份可回滚配置备份", backups.len()),
            &format!(
                "最近一次备份：{} · {}（{}）",
                s(latest, "appType"),
                crate::configs::backup_reason(s(latest, "reason")),
                s(latest, "createdAt")
            ),
            None,
        ));
    }
    Ok(diagnosis_summary(items))
}

fn diagnosis_summary(items: &[Value]) -> String {
    let errors = items.iter().filter(|r| r["severity"] == "error").count();
    let warnings = items.iter().filter(|r| r["severity"] == "warn").count();
    if errors > 0 {
        format!(
            "体检完成，发现 {errors} 项异常、{warnings} 项提醒。请先核对各项提示。体检没有发送模型请求。"
        )
    } else if warnings > 0 {
        format!("体检完成，有 {warnings} 项提醒。请先核对各项提示。体检没有发送模型请求。")
    } else {
        "体检完成，未发现新的异常。体检没有发送模型请求。".to_owned()
    }
}

#[cfg(test)]
#[test]
fn zero_in_a_cached_profile_is_not_an_account_balance_confirmation() {
    for value in [json!(0.0), json!(0)] {
        let item = cached_balance(&value).unwrap();
        assert_eq!(item["id"], "low-balance");
        assert_eq!(item["severity"], "warn");
        assert!(s(&item, "title").contains("未上报"));
        assert!(!s(&item, "title").contains("当前余额"));
        assert!(item.get("recommendedAction").is_none());
    }
    assert!(cached_balance(&Value::Null).is_none());
    assert!(cached_balance(&json!(0.00004)).is_none());
    let debt = cached_balance(&json!(-0.00004)).unwrap();
    assert!(s(&debt, "title").contains("-0.00004"));
}

#[test]
fn uncertain_results_do_not_prompt_paid_verification() {
    let record = json!({"inference":true, "outcome":"completed"});
    let item = health::finding(&[record], &json!({})).unwrap();
    let summary = diagnosis_summary(&[item]);
    assert!(summary.contains("1 项提醒"));
    assert!(
        !summary.contains("未发现")
            && !summary.contains("用新请求")
            && !summary.contains("0 项异常")
    );
}

pub(super) async fn run(core: &Core, params: &Value, review: Option<&str>) -> Result<Value> {
    execute(core, params, review, None).await
}

/// 仅供原生窗口调用。先按原流程清理体检结果，再附上独立白名单渲染的收据。
pub(crate) async fn desktop_diagnose(core: &Core) -> Result<Value> {
    let mut inspection = Value::Null;
    let mut result = execute(
        core,
        &json!({"action":"diagnose_all"}),
        None,
        Some(&mut inspection),
    )
    .await?;
    result["inspection"] = inspection;
    Ok(result)
}

async fn execute(
    core: &Core,
    params: &Value,
    review: Option<&str>,
    inspection: Option<&mut Value>,
) -> Result<Value> {
    only(params, &["action", "appType", "backupId"])?;
    let action = s(params, "action");
    if !ACTIONS.contains(&action)
        || params
            .get("appType")
            .is_some_and(|v| !v.as_str().is_some_and(|s| APPS.contains(&canonical(s))))
        || params.get("backupId").is_some_and(|v| !valid_text(v, 512))
    {
        return Err(Error::bad("无效的救急操作、客户端或备份编号。"));
    }
    let mut findings = vec![];
    let mut p = Progress::default();
    let start = Instant::now();
    let mut ok = true;
    let summary = match action {
        "diagnose_all" => {
            let summary = diagnose(core, &mut findings, &mut p, inspection).await?;
            p.record(action, "一键全面体检", &summary, true, false, start);
            summary
        }
        "run_network_check" => {
            let (rec, success) = network(core, &mut p, action).await;
            ok = success;
            findings.push(net_finding(core, &rec, false)?);
            format!(
                "{}：{} 这项检查不验证模型回复。",
                s(&rec, "title"),
                s(&rec, "summary")
            )
        }
        "enable_direct_bypass" | "disable_direct_bypass" => {
            let enabled = action == "enable_direct_bypass";
            let status = call(
                core,
                "PUT",
                "/api/network/direct-bypass",
                json!({"enabled":enabled}),
            )
            .await?;
            let label = if enabled {
                "开启网络直连（绕过代理）"
            } else {
                "关闭网络直连（恢复系统路由）"
            };
            let error = s(&status, "error");
            ok = error.is_empty() && status["config"]["enabled"] == enabled;
            let summary = if ok {
                format!(
                    "{label}已生效（当前模式：{}）。",
                    if status["config"]["mode"] == "physical-nic" {
                        "物理网卡直连"
                    } else {
                        "跳过代理直连"
                    }
                )
            } else {
                format!("{label}后检测到提示：{}", first(&[error, "选项尚未生效"]))
            };
            p.record(action, label, &summary, ok, true, start);
            p.topics(&["directBypass", "overview"]);
            let (rec, connected) = network(core, &mut p, "recheck_network").await;
            findings.push(finding(
                "bypass-switched",
                if ok && connected { "ok" } else { "warn" },
                label,
                &format!("{summary} {}", s(&rec, "summary")),
                (!connected).then_some("run_network_check"),
            ));
            summary
        }
        "switch_to_http" => {
            let status = core.proxy_status()?;
            let mut settings = status["settings"].clone();
            let enabled = settings["openaiWebSocket"] == true;
            if enabled {
                if status["takeover"]["codex"] != true {
                    return Err(Error::conflict("Codex 当前未接管，请先重新体检。"));
                }
                settings["openaiWebSocket"] = json!(false);
                call(core, "PUT", "/api/proxy/settings", settings).await?;
                p.topics(&["proxy", "overview"]);
            }
            let summary = format!(
                "{}请完全退出并重开 Codex，在原对话发一条短消息，确认最新记录为 HTTP → HTTP 且状态为 200。",
                if enabled {
                    "已关闭 WebSocket，改用 HTTP 流式连接。"
                } else {
                    "当前已使用 HTTP 流式连接。"
                }
            );
            p.record(action, "改用 HTTP 流式连接", &summary, true, enabled, start);
            findings.push(finding("verify-http","warn","等待新请求验证","请查看「本地代理 → 请求日志」。若 HTTP 仍报错，请到「测速实验 → 连接检测」核对分组和模型。",None));
            summary
        }
        "restart_proxy" => {
            let status = tools::restart(core, &mut p).await?;
            ok = status["running"] == true;
            let summary = if ok {
                format!("本地代理已重新启动并监听 {}。", s(&status, "baseUrl"))
            } else {
                "本地代理未能恢复运行，请检查端口和代理设置。".to_string()
            };
            p.record(action, "重启本地代理", &summary, ok, true, start);
            findings.push(finding(
                "proxy-restarted",
                if ok { "ok" } else { "error" },
                if ok {
                    "本地代理已恢复运行"
                } else {
                    "启动失败"
                },
                &summary,
                None,
            ));
            summary
        }
        "disable_broken_takeover" => {
            let disabled = tools::disable(core, params["appType"].as_str(), &mut p).await?;
            let summary = if disabled.is_empty() {
                "当前没有处于接管状态的客户端。".to_string()
            } else {
                format!(
                    "已解除 {} 的本地代理接管，客户端配置已切回直连上游。",
                    disabled.join("、")
                )
            };
            p.record(
                action,
                "紧急解除代理接管",
                &summary,
                true,
                !disabled.is_empty(),
                start,
            );
            findings.push(finding(
                "takeover-disabled",
                "ok",
                "代理接管已处理",
                &summary,
                None,
            ));
            summary
        }
        "restore_latest_backup" => {
            let backup = tools::restore(
                core,
                params["backupId"].as_str(),
                params["appType"].as_str(),
                review,
                &mut p,
            )
            .await?;
            let summary = if let Some((item, count)) = backup {
                let msg = format!(
                    "已恢复 {} 备份（{}），共还原 {count} 个配置文件。",
                    s(&item, "appType"),
                    crate::configs::backup_reason(s(&item, "reason"))
                );
                findings.push(finding(
                    "backup-restored",
                    "ok",
                    "配置备份已恢复",
                    &format!("备份编号：{}", s(&item, "id")),
                    None,
                ));
                msg
            } else {
                ok = false;
                let msg = "未找到可恢复的本地配置备份。";
                findings.push(finding("no-backup", "warn", "无可用备份", msg, None));
                msg.to_owned()
            };
            p.record(action, "恢复最近配置备份", &summary, ok, ok, start);
            summary
        }
        _ => return Err(Error::bad("不支持此救急功能。")),
    };
    Ok(Secrets::collect(core)?.clean(
        json!({"action":action,"ok":ok,"summary":summary,"changed":p.changed,
        "findings":findings,"steps":p.steps,"refreshTopics":p.topics}),
    ))
}
