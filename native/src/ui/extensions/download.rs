use super::*;

const PATH: &str = "/api/direct-download";
const PREVIEW: &str = "扩展.下载预览";
const APPLY: &str = "扩展.下发下载器";
const REMOVE: &str = "扩展.移除下载器";
const PROBE: &str = "扩展.下载器自检";
const ADAPTERS: &str = "扩展.可用网卡";
const TARGETS: [&str; 8] = [
    "codex",
    "claude-code",
    "gemini-cli",
    "antigravity",
    "deepseek-harness",
    "windsurf",
    "opencode",
    "cline",
];

#[derive(Default)]
pub(super) struct Download {
    loaded: String,
    targets: BTreeSet<String>,
    mode: String,
    adapter: String,
    dns: String,
    connections: u32,
    retries: u32,
    max_rate: String,
    resume: bool,
    torrent: bool,
    note: String,
    remove_launcher: bool,
    preview_for: Option<Value>,
    url: String,
}

impl Download {
    pub(super) fn clear_sensitive(&mut self) {
        self.url.clear();
    }
    fn init(&mut self, status: &Value) {
        let stamp = s(status, "updatedAt");
        if !self.loaded.is_empty() && self.loaded == stamp {
            return;
        }
        self.loaded = stamp.to_owned();
        let cfg = &status["config"];
        self.mode = s(cfg, "mode").to_owned();
        self.adapter = s(cfg, "interfaceName").to_owned();
        self.dns = arr(&cfg["dnsServers"])
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        self.connections = cfg["connections"].as_u64().unwrap_or(4) as u32;
        self.retries = cfg["retries"].as_u64().unwrap_or(5) as u32;
        self.max_rate = s(cfg, "maxRate").into();
        self.resume = cfg["resume"] != false;
        self.torrent = cfg["enableTorrent"] != false;
        self.note = s(cfg, "customInstructions").to_owned();
        self.remove_launcher = true;
        self.targets = TARGETS
            .into_iter()
            .filter(|&id| {
                cfg["targets"][id] == true || status["liveTargets"][id]["injected"] == true
            })
            .map(str::to_owned)
            .collect();
        self.preview_for = None;
    }

    fn request(&self) -> Value {
        let dns: Vec<_> = self
            .dns
            .split(|ch: char| ch == ',' || ch == '，' || ch.is_whitespace())
            .filter(|v| !v.is_empty())
            .collect();
        json!({"targets":self.targets,"mode":self.mode,"interfaceName":self.adapter.trim(),"dnsServers":dns,
            "connections":self.connections,"retries":self.retries,"maxRate":self.max_rate.trim(),
            "resume":self.resume,"enableTorrent":self.torrent,"customInstructions":self.note.trim()})
    }

    fn edit(&mut self, app: &mut Studio, ui: &mut Ui) {
        card(ui, |ui| {
            section(ui, "下载默认值");
            ui.horizontal_wrapped(|ui| {
                for (mode, label) in [
                    ("physical-nic", "绑定物理网卡"),
                    ("skip-proxy", "仅跳过系统代理"),
                    ("follow-bypass", "跟随网络直连设置"),
                ] {
                    ui.selectable_value(&mut self.mode, mode.to_owned(), label);
                }
            });
            match self.mode.as_str() {
                "follow-bypass" => hint(
                    ui,
                    "按当前网络直连设置生成命令。更改直连配置后，请重新写入规则。",
                ),
                "skip-proxy" => hint(ui, "跳过应用代理，保留系统 VPN 和虚拟网卡的路由。"),
                _ => {
                    hint(ui, "选择网卡后会固定下载出口；无法使用时下载器会报告错误。");
                    app.load(ADAPTERS, "/api/network/direct-bypass");
                    let network = app.data(ADAPTERS);
                    let mut adapters = choices(&[("", "自动选择物理网卡")]);
                    for nic in arr(&network["adapters"]) {
                        let name = s(nic, "name");
                        if !name.is_empty() {
                            adapters.push((
                                name.to_owned(),
                                format!("{name} · {}", display(&nic["ipv4"])),
                            ));
                        }
                    }
                    ui.horizontal_wrapped(|ui| {
                        select(ui, "下载网卡", &mut self.adapter, &adapters, "选择网卡");
                        if button(ui, "刷新网卡").clicked() {
                            app.request(
                                ADAPTERS,
                                "GET",
                                "/api/network/direct-bypass",
                                json!({"refreshAdapters":true}),
                            );
                        }
                    });
                    app.feedback(ui, ADAPTERS);
                    if adapters.len() == 1 || !adapters.iter().any(|(k, _)| k == &self.adapter) {
                        input(ui, &mut self.adapter, "也可手动填入网卡名称");
                    }
                }
            }
            if self.mode != "follow-bypass" {
                hint(ui, "自定义 DNS（可选）");
                input(
                    ui,
                    &mut self.dns,
                    "留空沿用默认值，最多四个地址，用逗号分隔",
                );
            }
            ui.add_space(5.);
            ui.columns(2, |cols| {
                hint(&mut cols[0], "并行连接数（1–16）");
                cols[0].add(Slider::new(&mut self.connections, 1..=16));
                hint(&mut cols[1], "重试次数（0–20）");
                cols[1].add(Slider::new(&mut self.retries, 0..=20));
            });
            hint(ui, "总限速（字节/秒）");
            input(ui, &mut self.max_rate, "例如 500K 或 2.5MB，留空不限速");
            ui.horizontal_wrapped(|ui| {
                toggle(ui, &mut self.resume, "启用断点续传");
                toggle(ui, &mut self.torrent, "启用种子 / 磁力下载支持");
            });
            hint(ui, "补充规则（可选）");
            multiline(
                ui,
                &mut self.note,
                "例如：下载完成后核对文件摘要。不要填写密钥。",
                2,
                2000,
            );
        });
    }

    fn targets(&mut self, ui: &mut Ui, live: &Value) {
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                section(ui, &format!("写入目标 · 已选 {}", self.targets.len()));
                if button(ui, "选择已检测客户端").clicked() {
                    self.targets = TARGETS
                        .iter()
                        .copied()
                        .filter(|&id| live[id]["detected"] == true)
                        .map(str::to_owned)
                        .collect();
                }
                if button(ui, "全选").clicked() {
                    self.targets = TARGETS.into_iter().map(str::to_owned).collect();
                }
                if button(ui, "清空").clicked() {
                    self.targets.clear();
                }
            });
            let p = palette(ui);
            let n = if ui.available_width() >= 820. { 2 } else { 1 };
            for chunk in TARGETS.chunks(n) {
                ui.columns(n, |cols| {
                    for (&id, col) in chunk.iter().zip(cols.iter_mut()) {
                        let row = &live[id];
                        col.push_id(id, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                selected(ui, &mut self.targets, id, s(row, "name"));
                                if row["needsMigration"] == true {
                                    chip(ui, "旧版待升级", p.warn);
                                } else if row["injected"] == true {
                                    chip(ui, "已写入", p.good);
                                } else if row["detected"] == true {
                                    chip(ui, "已检测", p.accent);
                                } else {
                                    hint(ui, "未检测到");
                                }
                                ui.label(RichText::new("路径").size(12.).color(p.muted))
                                    .on_hover_text(s(row, "path"));
                            })
                        });
                    }
                });
            }
            hint(ui, "只更新选中客户端的规则区块。未选中的已有规则会保留。");
        });
    }

    fn apply(&self, app: &mut Studio) {
        app.confirm("写入 AI 下载规则",&format!("为所选的 {} 个客户端写入下载规则和轻量启动器，调用安装包中的 phuket-dl，不复制程序本体。只替换所选客户端的下载区块，不删除旧版工具。",self.targets.len()),
            APPLY,"POST","/api/direct-download/apply",self.request(),"启动器和规则已写入。",&[DOWNLOAD,BACKUPS,PREVIEW]);
    }
    fn remove(&self, app: &mut Studio, ids: &[&str]) {
        let note = if self.remove_launcher {
            "当没有其他客户端使用规则时，一并移除原生启动器。"
        } else {
            "保留原生启动器。"
        };
        app.confirm(
            "移除下载规则",
            &format!(
                "将移除 {} 个目标中的下载区块，保留其他提示词。{note}",
                ids.len()
            ),
            REMOVE,
            "POST",
            "/api/direct-download/remove",
            json!({"targets":ids,"removeScripts":self.remove_launcher}),
            "已移除所选下载规则。",
            &[DOWNLOAD, BACKUPS, PREVIEW],
        );
    }
    fn controls(&mut self, app: &mut Studio, ui: &mut Ui, status: &Value) {
        let busy = app.busy(APPLY) || app.busy(REMOVE) || app.busy(PREVIEW);
        let preview_ok = !busy && !self.targets.is_empty();
        let can_apply = preview_ok
            && status["runtime"]["available"] == true
            && status["launcherModified"] != true;
        let all: Vec<_> = TARGETS
            .into_iter()
            .filter(|&id| status["liveTargets"][id]["injected"] == true)
            .collect();
        let checked: Vec<_> = all
            .iter()
            .copied()
            .filter(|id| self.targets.contains(*id))
            .collect();
        let body = self.request();
        if self.preview_for.as_ref().is_some_and(|prev| *prev != body) {
            self.preview_for = None;
        }
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled_ui(preview_ok, |ui| button(ui, "预览变更"))
                    .inner
                    .clicked()
                {
                    self.preview_for = Some(body.clone());
                    app.request(PREVIEW, "POST", "/api/direct-download/preview-diff", body);
                }
                if ui
                    .add_enabled_ui(can_apply, |ui| primary(ui, "写入启动器与规则"))
                    .inner
                    .clicked()
                {
                    self.apply(app);
                }
                if ui
                    .add_enabled_ui(!busy && !checked.is_empty(), |ui| button(ui, "移除所选"))
                    .inner
                    .clicked()
                {
                    self.remove(app, &checked);
                }
                if ui
                    .add_enabled_ui(!busy && !all.is_empty(), |ui| danger(ui, "移除全部"))
                    .inner
                    .clicked()
                {
                    self.remove(app, &all);
                }
            });
            if !all.is_empty() {
                toggle(
                    ui,
                    &mut self.remove_launcher,
                    "最后一个客户端解除后同时移除原生启动器",
                );
            }
            if self.targets.is_empty() {
                hint(ui, "选择一个或多个客户端以预览并写入原生下载规则。");
            }
            for key in [APPLY, REMOVE, PREVIEW] {
                app.feedback(ui, key);
            }
        });
        let diff = app.data(PREVIEW);
        let fresh = self.preview_for.is_some()
            && diff.is_object()
            && !app.busy(PREVIEW)
            && app.error(PREVIEW).is_none();
        let markdown = if fresh {
            s(&diff, "previewMarkdown")
        } else {
            s(status, "previewMarkdown")
        };
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                section(
                    ui,
                    if fresh {
                        "待写入的 AI 规则"
                    } else {
                        "当前 AI 下载规则"
                    },
                );
                copy(ui, "复制 AI 规则", markdown);
            });
            if status["launcherInstalled"] != true {
                hint(
                    ui,
                    "这是待部署的命令。写入启动器后，其他客户端才能使用此路径。",
                );
            }
            ui.collapsing("查看 Markdown 和命令示例", |ui| {
                preview(ui, "下载规则", markdown, 260.)
            });
        });
        if fresh {
            let mut close = false;
            let ctx = ui.ctx().clone();
            let modal = egui::Modal::new(Id::new("下载规则变更")).show(&ctx, |ui| {
                let available = ctx.content_rect();
                ui.set_width((available.width() - 85.).clamp(350., 1020.));
                section(ui, "原生下载启动器与规则变更");
                warnings(ui, &diff);
                ScrollArea::vertical()
                    .id_salt("下载变更清单")
                    .max_height((available.height() - 215.).max(205.))
                    .show(ui, |ui| {
                        for (index, item) in arr(&diff["files"]).iter().enumerate() {
                            let unchanged = item["before"] == item["after"];
                            let action = if unchanged {
                                "不变"
                            } else if item["before"].is_null() {
                                "新建"
                            } else {
                                "更新"
                            };
                            let path = s(item, "path");
                            ui.push_id(index, |ui| {
                                ui.separator();
                                ui.horizontal_wrapped(|ui| {
                                    chip(
                                        ui,
                                        action,
                                        if unchanged {
                                            palette(ui).muted
                                        } else {
                                            palette(ui).accent
                                        },
                                    );
                                    ui.add(Label::new(path).wrap().selectable(true));
                                });
                                if !unchanged {
                                    let count = if ui.available_width() >= 610. { 2 } else { 1 };
                                    for chunk in
                                        [("before", "变更前"), ("after", "写入后")].chunks(count)
                                    {
                                        ui.columns(count, |columns| {
                                            for (column, &(key, title)) in
                                                columns.iter_mut().zip(chunk)
                                            {
                                                hint(column, title);
                                                preview(
                                                    column,
                                                    key,
                                                    item[key].as_str().unwrap_or("文件不存在"),
                                                    160.,
                                                );
                                            }
                                        });
                                    }
                                }
                            });
                        }
                    });
                ui.horizontal(|ui| {
                    right(ui, |ui| {
                        if ui
                            .add_enabled_ui(can_apply, |ui| primary(ui, "确认并写入"))
                            .inner
                            .clicked()
                        {
                            app.action(
                                APPLY,
                                "POST",
                                "/api/direct-download/apply",
                                self.request(),
                                "启动器和规则已写入。",
                                &[DOWNLOAD, BACKUPS, PREVIEW],
                            );
                            close = true;
                        }
                        if button(ui, "关闭预览").clicked() {
                            close = true;
                        }
                    })
                });
            });
            if close || modal.should_close() {
                self.preview_for = None;
                app.invalidate(PREVIEW);
            }
        }
    }

    fn probe(&mut self, app: &mut Studio, ui: &mut Ui) {
        card(ui, |ui| {
            section(ui, "自检与探测");
            hint(
                ui,
                "留空只运行随包原生下载器自检。填写网址并确认后，按已保存的下载线路探测文件元数据，不保存文件。",
            );
            if input(ui, &mut self.url, "可选，填写不含凭据的 HTTP(S) 文件地址").changed()
            {
                app.invalidate(PROBE);
            }
            let local = self.url.trim().is_empty();
            if ui
                .add_enabled_ui(!app.busy(PROBE), |ui| {
                    button(
                        ui,
                        if local {
                            "运行本地自检"
                        } else {
                            "自检并探测"
                        },
                    )
                })
                .inner
                .clicked()
            {
                if local {
                    app.request(PROBE, "POST", "/api/direct-download/test", json!({}));
                } else {
                    let host = url::Url::parse(self.url.trim())
                        .ok()
                        .and_then(|u| u.host_str().map(str::to_owned))
                        .unwrap_or_else(|| "所填地址".into());
                    app.confirm("探测下载地址",&format!("向 {host} 请求文件元数据。必要时下载器会请求第一个字节以确认断点续传支持。"),
                        PROBE,"POST","/api/direct-download/test",json!({"url":self.url.trim()}),"",&[]);
                }
            }
            app.feedback(ui, PROBE);
            let result = app.data(PROBE);
            if result.is_object() && !app.busy(PROBE) && app.error(PROBE).is_none() {
                let ok = result["ok"] == true;
                let p = palette(ui);
                ui.horizontal_wrapped(|ui| {
                    chip(
                        ui,
                        if ok { "检测通过" } else { "检测失败" },
                        if ok { p.good } else { p.bad },
                    );
                    hint(
                        ui,
                        &format!(
                            "原生下载器 {} · {} 毫秒",
                            display(&result["runtimeVersion"]),
                            display(&result["latencyMs"])
                        ),
                    );
                });
                if !ok {
                    ui.colored_label(p.bad, s(&result, "error"));
                }
                if result["probe"].is_object() {
                    let probe = &result["probe"];
                    ui.strong(display(&probe["filename"]));
                    hint(
                        ui,
                        &format!(
                            "{} 字节 · {} · 支持分段：{}",
                            display(&probe["totalSize"]),
                            display(&probe["contentType"]),
                            display(&probe["acceptRanges"])
                        ),
                    );
                    hint(
                        ui,
                        &format!(
                            "出口：{}  ·  {}",
                            display(&probe["route"]["name"]),
                            s(probe, "finalUrl")
                        ),
                    );
                }
                if !arr(&result["capabilities"]).is_empty() {
                    hint(
                        ui,
                        &format!(
                            "支持：{}",
                            arr(&result["capabilities"])
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("、")
                        ),
                    );
                }
            }
        });
    }

    pub(super) fn show(&mut self, app: &mut Studio, ui: &mut Ui) {
        let status = header(app, ui, DOWNLOAD, PATH, "AI 直连下载");
        if !status.is_object() {
            return;
        }
        self.init(&status);
        for action in [APPLY, REMOVE] {
            let result = app.data(action);
            if result["status"]["config"]["updatedAt"] == status["config"]["updatedAt"]
                && result["system"].is_object()
            {
                summary(ui, &result["system"]);
            }
        }
        let runtime = &status["runtime"];
        let p = palette(ui);
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let installed = status["launcherInstalled"] == true;
                chip(
                    ui,
                    if installed {
                        "启动器已就绪"
                    } else {
                        "启动器未就绪"
                    },
                    if installed { p.good } else { p.muted },
                );
                chip(
                    ui,
                    if runtime["available"] == true {
                        "Rust 原生下载器"
                    } else {
                        "缺少原生下载器"
                    },
                    if runtime["available"] == true {
                        p.good
                    } else {
                        p.warn
                    },
                );
                hint(
                    ui,
                    &format!(
                        "已写入 {} 个客户端",
                        TARGETS
                            .iter()
                            .filter(|&&id| status["liveTargets"][id]["injected"] == true)
                            .count()
                    ),
                );
            });
            if runtime["available"] != true {
                ui.colored_label(p.warn, s(runtime, "error"));
            }
            warnings(ui, &status);
            if status["needsMigration"] == true && button(ui, "只选待升级的客户端").clicked()
            {
                self.targets = TARGETS
                    .into_iter()
                    .filter(|&id| status["liveTargets"][id]["needsMigration"] == true)
                    .map(str::to_owned)
                    .collect();
            }
            hint(
                ui,
                "调用安装包内的 phuket-dl。移除规则时不会删除程序本体、旧版工具或手动修改的启动器。",
            );
            let launcher = if cfg!(windows) {
                "Windows 启动器"
            } else if cfg!(target_os = "macos") {
                "macOS 启动器"
            } else {
                "本地启动器"
            };
            for (label, path) in [
                ("原生下载器", s(&status, "scriptPath")),
                (launcher, s(&status, "cmdPath")),
            ] {
                ui.separator();
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - 100.).max(130.);
                    ui.allocate_ui_with_layout(vec2(w, 38.), Layout::top_down(Align::Min), |ui| {
                        ui.set_max_width(w);
                        ui.strong(label);
                        ui.add(Label::new(RichText::new(path).size(12.).color(p.muted)).truncate())
                            .on_hover_text(path);
                    });
                    right(ui, |ui| copy(ui, "复制路径", path));
                });
            }
        });
        self.edit(app, ui);
        self.targets(ui, &status["liveTargets"]);
        self.controls(app, ui, &status);
        self.probe(app, ui);
    }
}
