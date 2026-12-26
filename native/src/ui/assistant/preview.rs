use super::*;

// 后端保留原始参数；这里只把脱敏预览翻成中文，决策时只提交编号和布尔值。
fn label(key: &str) -> &str {
    match key {
        "name" => "名称",
        "model" => "模型",
        "appType" => "客户端",
        "providerId" => "供应商编号",
        "phuketGroupId" => "分组编号",
        "baseUrl" => "服务来源",
        "apiKey" => "密钥",
        "inFailoverQueue" => "作为备用",
        "activate" => "激活并同步",
        "speedMode" => "速度档位",
        "codexContextWindow" => "上下文窗口",
        "codexAutoCompactTokenLimit" => "自动压缩阈值",
        "catalogSpeedVariants" => "模型菜单速度选项",
        "routeAstraToOnlyAstra" => "Astra 专线",
        "respectClientServiceTier" => "采用客户端档位",
        "setupOnlyAstra" => "绑定仅 Astra",
        "setupUltraFast" => "绑定 UltraFast",
        "applyToCodex" => "同步 Codex",
        "lifecycle" => "代理操作",
        "takeover" => "客户端接管",
        "failoverEnabled" => "故障切换",
        "autoRetryCount" => "自动重试次数",
        "requestTimeoutMs" => "请求超时（毫秒）",
        "openaiWebSocket" => "WebSocket",
        "mediaBridgeEnabled" => "本地音视频",
        "videoBridgeMode" => "视频读取方式",
        "enabled" => "启用",
        "mode" => "直连方式",
        "interfaceName" => "网卡",
        "dnsServers" => "DNS 服务器",
        "autoPopulate" => "自动补齐",
        "syncCodexCatalog" => "同步模型目录",
        "upsertRule" => "路由规则",
        "sourceClient" => "来源客户端",
        "sourceModel" => "来源模型",
        "targetModel" => "目标模型",
        "targetProviderId" => "目标供应商编号",
        "note" => "备注",
        "codexNative" => "原生生图",
        "targets" => "提示词客户端",
        "defaultModel" => "默认模型",
        "strategy" => "修复方式",
        "preferDifferentFromCurrent" => "优先其他供应商",
        "backupId" => "备份编号",
        "latestForApp" => "客户端最近备份",
        k if APPS.contains(&k) => app_name(k),
        _ => key,
    }
}

fn value(key: &str, v: &Value) -> String {
    if v.is_null() {
        return "恢复默认".into();
    }
    if let Some(values) = v.as_array() {
        return if values.is_empty() {
            "无".into()
        } else {
            values
                .iter()
                .map(|v| value(key, v))
                .collect::<Vec<_>>()
                .join("、")
        };
    }
    match v.as_str() {
        Some(name)
            if matches!(
                key,
                "appType" | "sourceClient" | "latestForApp" | "targets" | "autoPopulate"
            ) && APPS.contains(&name) =>
        {
            app_name(name).to_string()
        }
        Some(name)
            if matches!(
                key,
                "speedMode"
                    | "lifecycle"
                    | "videoBridgeMode"
                    | "strategy"
                    | "mode"
                    | "autoPopulate"
            ) =>
        {
            match name {
                "standard" => "标准",
                "fast" => "快速",
                "ultrafast" => "极速",
                "start" => "启动",
                "stop" => "停止",
                "restart" | "restart_proxy" => "重启",
                "disable_takeover" => "解除接管",
                "client" => "客户端回调",
                "server" => "服务端上传原片",
                "physical-nic" => "物理网卡",
                "skip-proxy" => "跳过代理",
                "all" => "全部客户端",
                other => other,
            }
            .to_owned()
        }
        _ => display(v),
    }
}

fn fields(ui: &mut Ui, parent: &str, v: &Value) {
    for (k, v) in v.as_object().into_iter().flatten() {
        let name = if parent.is_empty() {
            label(k).to_string()
        } else {
            format!("{parent} · {}", label(k))
        };
        if v.is_object() {
            fields(ui, &name, v);
        } else {
            ui.label(format!("{name}：{}", value(k, v)));
        }
    }
}

pub(super) fn show(ui: &mut Ui, preview: &str) {
    for (i, line) in preview.lines().enumerate() {
        if i != 0 {
            ui.separator();
        }
        if let Some(start) = line.find('{')
            && let Ok(data) = serde_json::from_str::<Value>(&line[start..])
            && data.is_object()
        {
            ui.strong(line[..start].trim());
            fields(ui, "", &data);
        } else {
            ui.add(Label::new(line).selectable(true).wrap());
        }
    }
}
