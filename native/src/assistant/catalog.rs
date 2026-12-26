//! 工具清单同时用于向模型声明能力、校验实际参数和确定是否必须确认。
use super::*;
use std::sync::LazyLock;

pub(super) struct Tool {
    pub name: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub read_only: bool,
    pub schema: Value,
}

fn object(properties: Value, required: &[&str]) -> Value {
    let mut value = json!({"type":"object","properties":properties,"additionalProperties":false});
    if !required.is_empty() {
        value["required"] = json!(required);
    }
    value
}

pub(super) static TOOLS: LazyLock<Vec<Tool>> = LazyLock::new(|| {
    let text = json!({"type":"string"});
    let flag = json!({"type":"boolean"});
    let app = json!({"type":"string","enum":APPS});
    let active = object(json!({"appType":app}), &[]);
    let empty = object(json!({}), &[]);
    let source = json!({"type":"string","enum":["all","claude","codex"]});
    let add = |name, label, description, read_only, schema| Tool {
        name,
        label,
        description,
        read_only,
        schema,
    };
    let rule = object(
        json!({
            "enabled":flag,"sourceClient":{"type":"string","enum":["claude","codex","deepseek-harness"]},
            "sourceModel":text,"targetProviderId":text,"targetModel":text,"note":text
        }),
        &[
            "sourceClient",
            "sourceModel",
            "targetProviderId",
            "targetModel",
        ],
    );
    let takeover = object(
        json!({"claude":flag,"codex":flag,"gemini":flag,"antigravity":flag,"deepseek-harness":flag}),
        &[],
    );
    vec![
        add(
            "inspect_workspace_state",
            "检查当前工作台配置",
            "查看客户端、现用供应商、配置警告、接管、网络、速度、分组余额、路由、生图和备份概况。",
            true,
            empty.clone(),
        ),
        add(
            "list_providers",
            "查看本地供应商列表",
            "列出已保存的供应商、编号、模型及连通状态，可指定客户端。",
            true,
            active.clone(),
        ),
        add(
            "list_phuket_groups",
            "查询 PhuketAI 可用分组",
            "查看分组编号、价格、适用客户端和可用模型，离线参考不代表实时权限。",
            true,
            object(
                json!({"client":{"type":"string","enum":["all","claude","codex","gpt-native","gemini","antigravity","deepseek-harness"]}}),
                &[],
            ),
        ),
        add(
            "inspect_recent_errors",
            "分析近期代理错误日志",
            "查看近期转发失败、超时、接管状态和配置警告。",
            true,
            object(
                json!({"limit":{"type":"integer","minimum":5,"maximum":60}}),
                &[],
            ),
        ),
        add(
            "list_backups",
            "查看配置备份列表",
            "按客户端列出最近的备份编号、时间与原因，不读取备份正文。",
            true,
            active,
        ),
        add(
            "test_provider_connection",
            "测试供应商连通性",
            "只读访问已保存供应商的模型列表，不发送推理请求。",
            true,
            object(json!({"providerId":text}), &["providerId"]),
        ),
        add(
            "configure_client_provider",
            "配置并切换客户端供应商",
            "按已保存编号、PhuketAI 分组或用户指定的自定义接口配置客户端；默认激活并同步，activate=false 仅保存。分组可复用或新建密钥。",
            false,
            object(
                json!({"appType":app,"providerId":text,"phuketGroupId":{"type":"integer","minimum":1},"name":text,"model":text,
                "baseUrl":text,"apiKey":{"type":"string","description":"仅限用户明确提供，不得推测。"},"inFailoverQueue":flag,"activate":flag}),
                &["appType"],
            ),
        ),
        add(
            "configure_codex_options",
            "调整 Codex 速度、上下文与专属分组",
            "调整 Codex 速度和模型菜单、上下文及自动压缩阈值（设为空恢复默认）；可绑定仅 Astra 或 UltraFast，默认同步 Codex。",
            false,
            object(
                json!({"speedMode":{"type":"string","enum":["standard","fast","ultrafast"]},
                "codexContextWindow":{"type":["integer","null"],"minimum":32000,"maximum":2000000},
                "codexAutoCompactTokenLimit":{"type":["integer","null"],"minimum":16000,"maximum":2000000},
                "catalogSpeedVariants":flag,"routeAstraToOnlyAstra":flag,"respectClientServiceTier":flag,"setupOnlyAstra":flag,
                "setupUltraFast":flag,"applyToCodex":flag}),
                &[],
            ),
        ),
        add(
            "configure_proxy",
            "控制本地代理与客户端接管",
            "启停或重启代理，按客户端开关接管，调整故障切换、超时、重试、WebSocket 和音视频读取。",
            false,
            object(
                json!({"lifecycle":{"type":"string","enum":["start","stop","restart"]},"takeover":takeover,"failoverEnabled":flag,
                "autoRetryCount":{"type":"integer","minimum":0,"maximum":5},"requestTimeoutMs":{"type":"integer","minimum":10000,"maximum":1800000},
                "openaiWebSocket":flag,"mediaBridgeEnabled":flag,"videoBridgeMode":{"type":"string","enum":["client","server"]}}),
                &[],
            ),
        ),
        add(
            "configure_direct_bypass",
            "配置网络直连（绕过代理）",
            "只修改本程序网络直连配置，可选择物理网卡或跳过代理，可设置接口名及 DNS 地址。",
            false,
            object(
                json!({"enabled":flag,"mode":{"type":"string","enum":["physical-nic","skip-proxy"]},"interfaceName":text,
                "dnsServers":{"type":"array","items":text,"maxItems":4}}),
                &[],
            ),
        ),
        add(
            "configure_cross_protocol_routes",
            "配置跨协议模型路由",
            "自动补充跨协议模型路由或更新单条规则；同步 Codex 目录时可能开启接管。",
            false,
            object(
                json!({"autoPopulate":source,"syncCodexCatalog":flag,"upsertRule":rule}),
                &[],
            ),
        ),
        add(
            "configure_codex_image_gen",
            "配置生图接入（Codex 原生 / 提示词）",
            "只配置生图分组、原生接管或指定客户端提示词，不生成图片。",
            false,
            object(
                json!({"codexNative":flag,"targets":{"type":"array","items":{"type":"string","enum":["claude","codex"]},"maxItems":2},"defaultModel":text}),
                &[],
            ),
        ),
        add(
            "refresh_provider_models",
            "刷新供应商模型列表",
            "从供应商模型列表和分组目录刷新模型，省略编号时刷新所有供应商。",
            false,
            object(json!({"providerId":text}), &[]),
        ),
        add(
            "run_network_diagnosis",
            "运行双路网络检测与 DNS 检查",
            "只读比较直连与现有代理，检查 DNS 与连接耗时，不修改系统或切换配置。",
            true,
            empty,
        ),
        add(
            "repair_proxy_or_takeover",
            "修复本地代理与接管异常",
            "重启本地代理，或解除指定客户端的接管；未指定客户端时解除所有已接管的客户端。",
            false,
            object(
                json!({"strategy":{"type":"string","enum":["restart_proxy","disable_takeover"]},"appType":app}),
                &["strategy"],
            ),
        ),
        add(
            "failover_to_healthy_provider",
            "自动探测并切换到健康供应商",
            "按备用优先级检查至多六个供应商，切换到首个模型列表可达的供应商。",
            false,
            object(
                json!({"appType":app,"preferDifferentFromCurrent":flag}),
                &["appType"],
            ),
        ),
        add(
            "restore_config_backup",
            "恢复本地配置备份",
            "按明确的备份编号或按客户端恢复最新备份。",
            false,
            object(json!({"backupId":text,"latestForApp":app}), &[]),
        ),
    ]
});

pub(super) fn tool(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name)
}

fn matches_schema(schema: &Value, value: &Value) -> bool {
    if let Some(options) = schema["enum"].as_array()
        && !options.contains(value)
    {
        return false;
    }
    let kind = &schema["type"];
    if kind.is_array() && value.is_null() {
        return list(kind).iter().any(|v| v == "null");
    }
    match kind.as_str().or_else(|| kind[0].as_str()) {
        Some("boolean") => value.is_boolean(),
        Some("integer") => value.as_i64().is_some_and(|n| {
            n >= schema["minimum"].as_i64().unwrap_or(i64::MIN)
                && n <= schema["maximum"].as_i64().unwrap_or(9_007_199_254_740_991)
        }),
        Some("string") => value
            .as_str()
            .is_some_and(|text| text.len() <= 16384 && !text.contains(['\r', '\n', '\0'])),
        Some("array") => value.as_array().is_some_and(|items| {
            items.len() <= schema["maxItems"].as_u64().unwrap_or(64) as usize
                && items.iter().all(|v| matches_schema(&schema["items"], v))
        }),
        Some("object") => value.as_object().is_some_and(|fields| {
            list(&schema["required"])
                .iter()
                .filter_map(Value::as_str)
                .all(|name| fields.contains_key(name))
                && fields.iter().all(|(k, v)| {
                    schema["properties"]
                        .get(k)
                        .is_some_and(|sub| matches_schema(sub, v))
                })
        }),
        _ => false,
    }
}

impl Tool {
    pub fn validate(&self, args: &Value) -> Result<()> {
        if !matches_schema(&self.schema, args) {
            return Err(Error::bad(format!("「{}」参数格式不正确。", self.label)));
        }
        for key in ["providerId", "targetProviderId", "backupId"] {
            if let Some(id) = args[key].as_str() {
                component(id)?;
            }
        }
        if let Some(rule) = args.get("upsertRule") {
            component(s(rule, "targetProviderId"))?;
        }
        if self.name == "configure_client_provider" {
            let local = args["providerId"].is_string();
            let group = args["phuketGroupId"].is_number();
            let custom = args["baseUrl"].is_string();
            if usize::from(local) + usize::from(group) + usize::from(custom) != 1
                || (local && args.get("apiKey").is_some())
            {
                return Err(Error::bad("请选择已有供应商、分组或自定义接口中的一种。"));
            }
            if custom {
                config::url(s(args, "baseUrl"))?;
                if !args["apiKey"].is_string() {
                    return Err(Error::bad("自定义供应商需要用户提供密钥。"));
                }
            }
            if let Some(key) = args["apiKey"].as_str()
                && (key.contains("已隐藏")
                    || key.is_empty()
                    || !key.bytes().all(|c| c.is_ascii_graphic()))
            {
                return Err(Error::bad("请在供应商页面单独填写有效的密钥。"));
            }
        }
        Ok(())
    }
}

pub(super) fn schema_for_gemini(mut schema: Value) -> Value {
    fn visit(v: &mut Value) {
        if let Some(map) = v.as_object_mut() {
            map.remove("additionalProperties");
            if let Some(types) = map.get("type").and_then(Value::as_array) {
                let t = types
                    .iter()
                    .find(|t| *t != "null")
                    .cloned()
                    .unwrap_or(json!("string"));
                let nullable = types.iter().any(|t| t == "null");
                map.insert("type".to_owned(), t);
                if nullable {
                    map.insert("nullable".to_owned(), json!(true));
                }
            }
            for child in map.values_mut() {
                visit(child);
            }
        } else if let Some(items) = v.as_array_mut() {
            for child in items {
                visit(child);
            }
        }
    }
    visit(&mut schema);
    schema
}
