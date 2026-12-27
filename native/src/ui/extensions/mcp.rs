use super::*;

const ROOT: &str = "/api/extensions/mcp";
const SAVE: &str = "扩展.保存MCP";
const REMOVE: &str = "扩展.移除MCP";
const SWITCH: &str = "扩展.切换MCP";

#[derive(Default)]
pub(super) struct Servers {
    search: Search,
    editor: Option<Editor>,
}

struct Editor {
    editing: bool,
    client: String,
    name: String,
    enabled: bool,
    kind: String,
    command: String,
    args: Vec<String>,
    url: String,
    pairs: Vec<(String, String)>,
}

impl Editor {
    fn new(item: Option<&Value>) -> Self {
        let v = item.unwrap_or(&Value::Null);
        let t = &v["transport"];
        let kind = t["type"].as_str().unwrap_or("stdio");
        let map = &t[if kind == "stdio" { "env" } else { "headers" }];
        Self {
            editing: item.is_some(),
            client: v["target"].as_str().unwrap_or("codex").to_string(),
            name: s(v, "name").into(),
            enabled: v["enabled"] != false,
            kind: kind.into(),
            command: s(t, "command").into(),
            args: arr(&t["args"])
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            url: s(t, "url").into(),
            pairs: map
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
                .collect(),
        }
    }

    fn request(&self) -> std::result::Result<Value, &'static str> {
        if self.name.trim().is_empty() {
            return Err("请填写 MCP 服务器名称。");
        }
        let local = self.kind == "stdio";
        let mut t = if local {
            if self.command.trim().is_empty() {
                return Err("请输入 MCP 启动命令。");
            }
            json!({"type":"stdio","command":self.command.trim(),"args":self.args})
        } else {
            if self.url.trim().is_empty() {
                return Err("请填写 MCP 服务器地址。");
            }
            json!({"type":self.kind,"url":self.url.trim()})
        };
        let mut map = json!({});
        for (name, value) in &self.pairs {
            let key = name.trim();
            if key.is_empty() && value.is_empty() {
                continue;
            }
            if key.is_empty() || map.get(key).is_some() {
                return Err("参数名不能为空或重复。");
            }
            map[key] = json!(value);
        }
        if !map.as_object().unwrap().is_empty() {
            t[if local { "env" } else { "headers" }] = map;
        }
        Ok(
            json!({"name":self.name.trim(),"target":self.client,"enabled":self.enabled,"transport":t}),
        )
    }

    fn form(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            section(
                ui,
                if self.editing {
                    "编辑 MCP 服务器"
                } else {
                    "添加 MCP 服务器"
                },
            );
            ui.columns(2, |cols| {
                hint(&mut cols[0], "目标客户端");
                hint(&mut cols[1], "名称");
                cols[0].add_enabled_ui(!self.editing, |ui| {
                    select(
                        ui,
                        "MCP目标",
                        &mut self.client,
                        &choices(&[("codex", "Codex"), ("claude", "Claude Code")]),
                        "选择客户端",
                    );
                });
                cols[1].add_enabled_ui(!self.editing, |ui| {
                    input(ui, &mut self.name, "例如：本地资料库");
                });
            });
            hint(ui, "传输类型");
            let previous = self.kind.clone();
            if select(
                ui,
                "MCP传输",
                &mut self.kind,
                &choices(&[
                    ("stdio", "本地进程 · 标准输入输出"),
                    ("http", "HTTP"),
                    ("sse", "SSE"),
                ]),
                "选择协议",
            ) && (self.kind == "stdio") != (previous == "stdio")
            {
                self.pairs.clear();
            }
            if self.kind == "stdio" {
                hint(ui, "启动命令");
                input(ui, &mut self.command, "可执行文件名或完整路径");
                ui.horizontal_wrapped(|ui| {
                    ui.label("启动参数");
                    if button(ui, "添加参数").clicked() {
                        self.args.push(String::new());
                    }
                });
                let mut remove = None;
                ScrollArea::vertical()
                    .max_height(184.)
                    .id_salt("MCP参数列表")
                    .show(ui, |ui| {
                        let mut hide_next = false;
                        for (index, arg) in self.args.iter_mut().enumerate() {
                            ui.push_id(("参数", index), |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(format!("{}.", index + 1));
                                    let hidden = hide_next
                                        || arg == "[REDACTED]"
                                        || arg.contains("sk-")
                                        || arg.contains("Bearer ");
                                    let width = (ui.available_width() - 70.).max(50.);
                                    ui.add(
                                        TextEdit::singleline(arg)
                                            .password(hidden)
                                            .desired_width(width)
                                            .hint_text("每行一个独立参数"),
                                    );
                                    hide_next = arg.starts_with('-') && is_private(arg);
                                    if button(ui, "删除").clicked() {
                                        remove = Some(index);
                                    }
                                })
                            });
                        }
                    });
                if let Some(i) = remove {
                    self.args.remove(i);
                }
            } else {
                hint(ui, "服务 URL");
                input(ui, &mut self.url, "https://example.com/mcp");
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(if self.kind == "stdio" {
                    "环境变量"
                } else {
                    "请求头"
                });
                if button(ui, "增加一行").clicked() {
                    self.pairs.push(Default::default());
                }
            });
            let mut remove = None;
            ScrollArea::vertical()
                .max_height(220.)
                .id_salt("MCP键值对")
                .show(ui, |ui| {
                    for (index, (key, value)) in self.pairs.iter_mut().enumerate() {
                        ui.push_id(("键值", index), |ui| {
                            ui.horizontal(|ui| {
                                let w = (ui.available_width() - 80.).max(120.);
                                ui.add(
                                    TextEdit::singleline(key)
                                        .hint_text("参数名")
                                        .desired_width(w * 0.38),
                                );
                                let hide = is_private(key)
                                    || value == "[REDACTED]"
                                    || value.starts_with("Bearer ")
                                    || value.starts_with("sk-");
                                ui.add(
                                    TextEdit::singleline(value)
                                        .hint_text(if hide { "敏感值" } else { "参数值" })
                                        .password(hide)
                                        .desired_width(w * 0.55),
                                );
                                if button(ui, "删除").clicked() {
                                    remove = Some(index);
                                }
                            })
                        });
                    }
                });
            if let Some(i) = remove {
                self.pairs.remove(i);
            }
            hint(
                ui,
                "掩码保留原有密钥。变更服务地址或命令时，请重新填写敏感项。",
            );
        });
    }

    fn controls(&mut self, app: &mut Studio, ui: &mut Ui) -> bool {
        let mut close = false;
        ui.horizontal_wrapped(|ui| {
            let state = if self.enabled {"已启用"} else {"已停用"};
            toggle(ui,&mut self.enabled,state);
            if button(ui,"取消").clicked(){close=true;}
            if primary(ui,"保存配置").clicked(){
                match self.request(){
                    Ok(request)=>{
                        let message = format!("将配置写入 {}，保留其他服务并创建备份。客户端下次加载配置时会使用这些参数。",app_name(&self.client));
                        app.confirm("保存 MCP 服务器",&message,SAVE,"POST",ROOT,request,
                            "MCP 配置已保存。",&[MCP,BACKUPS,"overview"]);
                        close=true;
                    }
                    Err(msg)=>app.warn(msg),
                }
            }
        });
        close
    }
}

fn is_private(s: &str) -> bool {
    let key = s.to_lowercase();
    [
        "key",
        "token",
        "auth",
        "secret",
        "password",
        "passwd",
        "credential",
        "cookie",
    ]
    .iter()
    .any(|k| key.contains(k))
}

impl Servers {
    pub(super) fn clear_sensitive(&mut self) {
        self.editor = None;
    }
    pub(super) fn show(&mut self, app: &mut Studio, ui: &mut Ui) {
        let (data, add) = page_header(app, ui, MCP, ROOT, "MCP 服务器", "添加服务器");
        if add {
            self.editor = Some(Editor::new(None));
        }
        for key in [SAVE, REMOVE, SWITCH] {
            app.feedback(ui, key);
        }
        let query = if arr(&data).len() > 12 || !self.search.term.is_empty() {
            self.search.input(ui, "搜索服务器或客户端")
        } else {
            String::new()
        };
        if let Some(editor) = self.editor.as_mut() {
            let ctx = ui.ctx().clone();
            let modal = egui::Modal::new(Id::new("扩展.MCP编辑器")).show(&ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 70.).clamp(300., 590.));
                ScrollArea::vertical()
                    .max_height((ctx.content_rect().height() - 156.).max(88.))
                    .min_scrolled_height(56.)
                    .id_salt("MCP表单滚动")
                    .show(ui, |ui| editor.form(ui));
                ui.separator();
                editor.controls(app, ui)
            });
            if modal.inner || modal.should_close() {
                self.editor = None;
            }
        }
        if !data.is_array() {
            return;
        }
        let rows: Vec<_> = arr(&data)
            .iter()
            .filter(|v| {
                format!(
                    "{} {} {}",
                    s(v, "name"),
                    s(v, "target"),
                    s(&v["transport"], "type")
                )
                .to_lowercase()
                .contains(&query)
            })
            .collect();
        if rows.is_empty() {
            empty(
                ui,
                if query.is_empty() {
                    "尚未配置 MCP 服务器"
                } else {
                    "没有匹配的服务器"
                },
                "可为 Codex 或 Claude 添加本地进程、HTTP 或 SSE 服务。",
            );
            return;
        }
        let range = self.search.range(ui, rows.len());
        card(ui, |ui| {
            for (index, v) in rows[range].iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                let name = s(v, "name");
                let client = s(v, "target");
                let t = &v["transport"];
                let kind = s(t, "type");
                let endpoint = if kind == "stdio" {
                    s(t, "command")
                } else {
                    s(t, "url")
                };
                let enabled = v["enabled"] == true;
                let p = palette(ui);
                ui.push_id(s(v,"id"),|ui|ui.horizontal(|ui|{
                    let (icon,_)=ui.allocate_exact_size(vec2(18.,28.),Sense::hover());
                    draw_icon(ui,icon.center(),16.,Icon::Link,p.muted);
                    let width=(ui.available_width()-255.).max(112.);
                    ui.allocate_ui_with_layout(vec2(width,42.),Layout::top_down(Align::Min),|ui|{
                        ui.set_max_width(width);
                        ui.add(Label::new(RichText::new(name).strong()).truncate()).on_hover_text(name);
                        let detail=format!("{} · {} · {endpoint}",app_name(client),kind);
                        ui.add(Label::new(RichText::new(&detail).size(12.5).color(p.muted)).truncate()).on_hover_text(detail);
                    });
                    right(ui,|ui|{
                        if danger(ui,"删除").clicked(){
                            app.confirm("删除 MCP 服务器？",&format!("从 {} 中移除「{}」的配置，不删除本地程序。",app_name(client),name),
                                REMOVE,"DELETE",&format!("{ROOT}/{client}/{}",route(name)),json!({}),"服务器已删除。",&[MCP,BACKUPS]);
                        }
                        if button(ui,"编辑").clicked(){self.editor=Some(Editor::new(Some(v)));}
                        if button(ui,if enabled{"停用"}else{"启用"}).clicked(){
                            app.confirm("更改 MCP 状态",&format!("将{} {} 上的服务器「{}」，并备份原配置。",if enabled{"停用"}else{"启用"},app_name(client),name),
                                SWITCH,"POST",ROOT,json!({"target":client,"name":name,"transport":t,"enabled":!enabled}),"服务器状态已更新。",&[MCP,BACKUPS]);
                        }
                        chip(ui,if enabled{"已启用"}else{"已停用"},if enabled{p.good}else{p.muted});
                    });
                }));
            }
        });
    }
}
