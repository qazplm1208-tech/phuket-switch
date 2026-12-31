//! 只读工具采用字段白名单；密钥、配置正文、文件路径和客户端原始日志不发给模型。
use super::*;
use std::{net::IpAddr, time::Duration};

pub(super) async fn live(core: &Core) -> Result<Value> {
    let core = core.clone();
    tokio::task::spawn_blocking(move || crate::configs::live(&core)).await?
}

pub(super) fn takeovers(status: &Value) -> Vec<String> {
    let mut result = vec![];
    for (k, on) in status["takeover"].as_object().into_iter().flatten() {
        let app = canonical(k).to_owned();
        if on == true && APPS.contains(&app.as_str()) && !result.contains(&app) {
            result.push(app);
        }
    }
    result
}

pub(super) fn proxy_view(status: &Value) -> Value {
    let mut view = pick(
        status,
        &[
            "running",
            "baseUrl",
            "takeover",
            "requestCount",
            "startedAt",
            "lastError",
        ],
    );
    view["settings"] = pick(
        &status["settings"],
        &[
            "port",
            "failoverEnabled",
            "autoRetryCount",
            "requestTimeoutMs",
            "logRequests",
            "openaiWebSocket",
            "mediaBridgeEnabled",
            "videoBridgeMode",
        ],
    );
    view["settings"]["restrictedMediaRoots"] =
        json!(list(&status["settings"]["mediaAllowedRoots"]).len());
    view
}

pub(super) fn direct_view(status: &Value) -> Value {
    let mut result = pick(
        &status["config"],
        &["enabled", "mode", "interfaceName", "dnsServers"],
    );
    result["bridgeRunning"] = status["bridgeRunning"].clone();
    result["selectedAdapter"] = status["selected"]["name"].clone();
    result["error"] = status["error"].clone();
    result
}

async fn workspace(core: &Core) -> Result<(Value, String)> {
    let all = core.db.snapshot()?;
    let status = core.proxy_status()?;
    let settings = core.db.get("fastMode")?;
    let routes = core.db.get("modelRoutes")?;
    let session = core.db.get("phuketSession")?;
    let clients:Vec<_>=APPS.iter().map(|&app|{
        let current=all.iter().find(|p|p["appType"]==app && p["isCurrent"]==true);
        json!({"appType":app,"providerCount":all.iter().filter(|p|p["appType"]==app).count(),
            "current":current.map(|p|pick(p,&["id","name","protocol","phuketGroupId","phuketGroupName","model","lastTestOk","lastLatencyMs"]))})
    }).collect();
    let live = live(core).await?;
    let live: Vec<_> = list(&live)
        .iter()
        .map(|v| {
            pick(
                v,
                &[
                    "appType",
                    "detected",
                    "providerId",
                    "baseUrl",
                    "model",
                    "warnings",
                ],
            )
        })
        .collect();
    let direct = call(
        core,
        "GET",
        "/api/network/direct-bypass",
        json!({"refreshAdapters":false}),
    )
    .await
    .unwrap_or_else(|_| json!({"config":core.db.get("directBypass").unwrap_or_default()}));
    let network = call(core, "GET", "/api/network/startup-check", json!({}))
        .await
        .unwrap_or_default();
    let image = call(core, "GET", "/api/image-prompt", json!({}))
        .await
        .unwrap_or_default();
    let account = session["account"]
        .is_object()
        .then(|| pick(&session["account"], &["balance", "status"]));
    let result = json!({
        "authenticated":!s(&session,"token").is_empty(),"account":account,"clients":clients,"liveCliStates":live,
        "proxy":proxy_view(&status),"fastMode":pick(&settings,&["speedMode","serviceTier","catalogSpeedVariants","routeAstraToOnlyAstra",
            "astraOnlyProviderId","vipAstraOnlyProviderId","ultraFastProviderId","codexContextWindow","codexAutoCompactTokenLimit","respectClientServiceTier"]),
        "directBypass":direct_view(&direct),
        "startupNetworkCheck":{"status":network["status"],"directOk":network["direct"]["ok"],"directLatencyMs":network["direct"]["latencyMs"],
            "directError":network["direct"]["error"],"proxyConfigured":network["proxy"]["configured"],"proxyOk":network["proxy"]["ok"],
            "proxyLatencyMs":network["proxy"]["latencyMs"],"proxyError":network["proxy"]["error"],"recommendation":network["recommendation"]},
        "routesCount":list(&routes).len(),"enabledRoutesCount":list(&routes).iter().filter(|r|r["enabled"]==true).count(),
        "imageGen":{"codexNativeReady":image["codexNative"]["ready"],"codexNativeEnabled":image["codexNative"]["enabled"],"defaultModel":image["config"]["defaultModel"]},
        "backupsCount":core.db.backups(None)?.len()
    });
    Ok((
        result,
        format!(
            "已读取 {} 个供应商、本地代理（{}）与网络直连状态",
            all.len(),
            if status["running"] == true {
                "运行中"
            } else {
                "未启动"
            }
        ),
    ))
}

async fn errors(core: &Core, args: &Value) -> Result<(Value, String)> {
    let limit = args["limit"].as_u64().unwrap_or(25).clamp(5, 60) as usize;
    let local = core.clone();
    let (logs, status, live) = tokio::task::spawn_blocking(move || -> Result<_> {
        let logs = local.db.logs(None, limit)?;
        let status = local.proxy_status()?;
        Ok((logs, status, crate::configs::live(&local)?))
    })
    .await??;
    let warnings: Vec<_> = list(&live)
        .iter()
        .filter(|v| !list(&v["warnings"]).is_empty())
        .map(|v| pick(v, &["appType", "warnings"]))
        .collect();
    let network = call(core, "GET", "/api/network/startup-check", json!({}))
        .await
        .unwrap_or_default();
    let rows = list(&logs["items"]);
    let finding = health::finding(rows, &status);
    let errors: Vec<_> = rows.iter().filter(|r| health::failed(r)).collect();
    let recent: Vec<_> = errors
        .iter()
        .take(12)
        .map(|r| {
            let mut record = pick(
                r,
                &[
                    "createdAt",
                    "appType",
                    "providerName",
                    "statusCode",
                    "latencyMs",
                    "retryCount",
                    "failoverCount",
                    "outcome",
                    "transport",
                    "upstreamTransport",
                ],
            );
            record["model"] = json!(first(&[s(r, "effectiveModel"), s(r, "model")]));
            // 仅在原有字段内修正矛盾的终态，不把 200 中断说成完成。
            if record.get("outcome").is_some() {
                use crate::diagnostics::insights::{Outcome, Reading};
                record["outcome"] = json!(match Reading::new(r).outcome {
                    Outcome::Interrupted => "truncated",
                    Outcome::Incomplete => "incomplete",
                    _ => "failed",
                });
            }
            // 只发送分类，不把上游错误原文中的任意内容作为指令。
            record["error"] = json!(health::category(r));
            record
        })
        .collect();
    Ok((
        json!({"totalLogs":logs["total"],"inspected":rows.len(),"errorCount":errors.len(),
        "proxyRunning":status["running"],"proxyLastError":status["lastError"],"takeover":status["takeover"],
        "recentErrors":recent,"cliWarnings":warnings,"startupNetworkCheck":network["report"],
        "health":finding}),
        if errors.is_empty() {
            let title = finding
                .as_ref()
                .map(|v| s(v, "title"))
                .unwrap_or("没有可核实的已发送请求");
            format!("检查近 {} 条代理日志：{title}", rows.len())
        } else {
            format!(
                "检查近 {} 条代理日志，发现 {} 条异常",
                rows.len(),
                errors.len()
            )
        },
    ))
}

async fn groups(core: &Core, args: &Value) -> Result<(Value, String)> {
    let (live, all) = config::catalog(core).await?;
    let session = core.db.get("phuketSession")?;
    let allowed = session["account"]["allowed_groups"].as_array();
    let app = s(args, "client");
    let groups: Vec<_> = all
        .iter()
        .filter(|g| {
            g["protocol"].is_string()
                && (matches!(app, "" | "all")
                    || list(&g["supportedAppTypes"]).iter().any(|v| v == app))
        })
        .map(|g| {
            let mut row = pick(
                g,
                &[
                    "id",
                    "name",
                    "platform",
                    "protocol",
                    "adapterCategory",
                    "supportedAppTypes",
                    "status",
                ],
            );
            row["rateMultiplier"] = g["rate_multiplier"].clone();
            if g["pricing_offer"]["enabled"] == true {
                row["saleRate"] = g["pricing_offer"]["sale_rate"].clone();
            }
            row["canCreateKey"] = json!(
                g["status"] == "active"
                    && g["operating_access"]["allowed"] != false
                    && (g["is_exclusive"] != true
                        || allowed.is_none_or(|ids| ids.contains(&g["id"])))
            );
            row["models"] = json!(
                crate::cloud::allowed_models(g)
                    .into_iter()
                    .take(15)
                    .collect::<Vec<_>>()
            );
            row
        })
        .collect();
    Ok((
        json!({"liveCatalog":live,"count":groups.len(),"groups":groups}),
        format!(
            "已查询 {} 个{}分组",
            groups.len(),
            if live { "在线" } else { "离线参考" }
        ),
    ))
}

// 常规供应商测试会保存模型和延迟。助手的免确认检查只读 /models，不写回数据库。
async fn model_count(core: &Core, p: &Value) -> Result<usize> {
    let mut url = config::url(s(p, "baseUrl"))?;
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .trim_matches(['[', ']']);
    let port = url.port_or_known_default().unwrap_or_default() as u64;
    if (host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback() || ip.to_canonical().is_unspecified()))
        && (port == 15720 || core.db.get("proxySettings")?["port"] == port)
    {
        return Err(Error::conflict("不能检测指向本地代理自身的供应商。"));
    }
    let key = s(p, "apiKey");
    if key.is_empty() {
        return Err(Error::bad("此供应商缺少密钥。"));
    }
    let gemini = p["protocol"] == "gemini-native";
    let version = if gemini { "/v1beta" } else { "/v1" };
    let base = url.path().trim_end_matches('/');
    let base = base.strip_suffix(version).unwrap_or(base).to_owned();
    for ver in if gemini {
        vec!["/v1beta", "/v1"]
    } else {
        vec!["/v1"]
    } {
        url.set_path(&format!("{base}{ver}/models"));
        let mut req = core
            .http(url.as_str())
            .await
            .get(url.clone())
            .timeout(Duration::from_secs(15))
            .bearer_auth(key);
        if gemini {
            req = req.header("x-goog-api-key", key);
        }
        if p["protocol"] == "anthropic-messages" {
            req = req
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01");
        }
        let mut response = req.send().await?;
        if ver == "/v1beta" && matches!(response.status().as_u16(), 404 | 405) {
            continue;
        }
        if !response.status().is_success() {
            return Err(Error::upstream(format!(
                "模型列表返回 HTTP {}。",
                response.status().as_u16()
            )));
        }
        let mut data = vec![];
        while let Some(chunk) = response.chunk().await? {
            if data.len() + chunk.len() > 2 * 1024 * 1024 {
                return Err(Error::upstream("供应商模型列表过大。"));
            }
            data.extend_from_slice(&chunk);
        }
        let data: Value =
            serde_json::from_slice(&data).map_err(|_| Error::upstream("模型列表格式错误。"))?;
        if !data["error"].is_null() {
            return Err(Error::upstream("供应商返回错误。"));
        }
        return [
            &data["models"],
            &data["data"],
            &data["data"]["models"],
            &data,
        ]
        .into_iter()
        .find_map(|v| v.as_array().map(Vec::len))
        .ok_or_else(|| Error::upstream("供应商未返回模型列表。"));
    }
    Err(Error::upstream("供应商模型接口不可用。"))
}

pub(super) async fn test(core: &Core, p: &Value) -> Value {
    let start = Instant::now();
    let result = model_count(core, p).await;
    json!({"providerId":p["id"],"providerName":p["name"],"ok":result.is_ok(),
        "latencyMs":start.elapsed().as_millis(),"modelsCount":result.as_ref().ok(),"error":result.err().map(|e|e.message)})
}

pub(super) async fn read(
    core: &Core,
    name: &str,
    args: &Value,
    progress: &mut Progress,
) -> Result<(Value, String)> {
    match name {
        "inspect_workspace_state" => workspace(core).await,
        "list_providers" => {
            let saved = core.db.snapshot()?;
            let values: Vec<_> = saved
                .iter()
                .filter(|p| args.get("appType").is_none() || p["appType"] == args["appType"])
                .map(|p| {
                    let mut item = pick(
                        p,
                        &[
                            "id",
                            "name",
                            "appType",
                            "protocol",
                            "baseUrl",
                            "phuketGroupId",
                            "phuketGroupName",
                            "rateMultiplier",
                            "model",
                            "isCurrent",
                            "inFailoverQueue",
                            "lastTestOk",
                            "lastLatencyMs",
                        ],
                    );
                    item["availableModels"] = json!(
                        list(&p["availableModels"])
                            .iter()
                            .take(20)
                            .collect::<Vec<_>>()
                    );
                    item
                })
                .collect();
            Ok((
                json!({"count":values.len(),"providers":values}),
                format!("找到 {} 个已保存供应商", values.len()),
            ))
        }
        "list_phuket_groups" => groups(core, args).await,
        "inspect_recent_errors" => errors(core, args).await,
        "list_backups" => {
            let values: Vec<_> = core
                .db
                .backups(None)?
                .iter()
                .filter(|b| args.get("appType").is_none() || b["appType"] == args["appType"])
                .take(15)
                .map(|b| pick(b, &["id", "appType", "createdAt", "reason"]))
                .collect();
            Ok((
                json!({"count":values.len(),"backups":values}),
                format!("找到 {} 条本地配置备份", values.len()),
            ))
        }
        "test_provider_connection" => {
            let provider = core.db.provider(s(args, "providerId"))?;
            let result = test(core, &provider).await;
            let detail = if result["ok"] == true {
                format!(
                    "成功（{} 毫秒，{} 个模型）",
                    result["latencyMs"], result["modelsCount"]
                )
            } else {
                format!("失败：{}", s(&result, "error"))
            };
            progress.topics(&["providers"]);
            Ok((result, format!("{} 测通{detail}", s(&provider, "name"))))
        }
        "run_network_diagnosis" => {
            let net = call(core, "POST", "/api/network/startup-check", json!({})).await?;
            progress.topics(&["startupNetwork"]);
            Ok((
                pick(&net, &["report", "recommendation"]),
                first(&[
                    s(&net["recommendation"], "title"),
                    "已完成直连与代理双路网络检测",
                ])
                .to_owned(),
            ))
        }
        _ => Err(Error::bad("不支持此只读工具。")),
    }
}
