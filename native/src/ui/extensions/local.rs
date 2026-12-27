use super::*;

const PRESETS_PATH: &str = "/api/extensions/prompts";
const SAVE: &str = "扩展.保存提示词";
const APPLY: &str = "扩展.应用提示词";
const REMOVE: &str = "扩展.删除提示词";
const IMPORT_RUN: &str = "扩展.执行导入";

#[derive(Default)]
pub(super) struct Local {
    preset_search: Search,
    skill_search: Search,
    backup_search: Search,
    import_search: Search,
    import_ids: BTreeSet<String>,
    preset: Option<Preset>,
    next_preset: Option<Preset>,
    skill_source: String,
    backup_client: String,
}

struct Preset {
    id: String,
    client: String,
    title: String,
    content: String,
    dirty: bool,
}

impl Preset {
    fn new(item: Option<&Value>) -> Self {
        let row = item.unwrap_or(&Value::Null);
        Self {
            id: s(row, "id").into(),
            client: row["appType"].as_str().unwrap_or("claude").into(),
            title: s(row, "name").into(),
            content: s(row, "content").into(),
            dirty: false,
        }
    }
    fn edit(&mut self, app: &mut Studio, ui: &mut Ui) {
        let new = self.id.is_empty();
        let pending = app.busy(SAVE) || app.busy(APPLY) || app.busy(REMOVE);
        let file = filename(&self.client);
        card(ui, |ui| {
            ui.columns(2, |cols| {
                hint(&mut cols[0], "预设名称");
                self.dirty |= input(&mut cols[0], &mut self.title, "预设名称").changed();
                hint(&mut cols[1], "目标文件");
                if new {
                    self.dirty |= select(
                        &mut cols[1],
                        "预设目标",
                        &mut self.client,
                        &choices(&[("claude", "CLAUDE.md"), ("codex", "AGENTS.md")]),
                        "选择目标文件",
                    );
                } else {
                    let color = palette(&cols[1]).accent;
                    chip(&mut cols[1], file, color);
                }
            });
            ui.add_space(5.);
            hint(ui, "Markdown");
            ScrollArea::vertical()
                .id_salt(("预设正文", &self.id))
                .max_height(360.)
                .show(ui, |ui| {
                    self.dirty |= ui
                        .add(
                            TextEdit::multiline(&mut self.content)
                                .id_salt(("预设文稿", &self.id))
                                .hint_text("# 工作指引")
                                .desired_width(f32::INFINITY)
                                .desired_rows(12)
                                .char_limit(512 * 1024),
                        )
                        .changed();
                });
            ui.horizontal_wrapped(|ui| {
                let valid =
                    !pending && !self.title.trim().is_empty() && !self.content.trim().is_empty();
                if ui
                    .add_enabled_ui(valid, |ui| primary(ui, "保存"))
                    .inner
                    .clicked()
                {
                    let mut body = json!({"name":self.title.trim(),"content":self.content});
                    let path = if new {
                        body["appType"] = json!(self.client);
                        PRESETS_PATH.to_string()
                    } else {
                        format!("{PRESETS_PATH}/{}", self.id)
                    };
                    app.action(
                        SAVE,
                        if new { "POST" } else { "PUT" },
                        &path,
                        body,
                        "预设已保存。",
                        &[PROMPTS],
                    );
                }
                if ui
                    .add_enabled_ui(!new && !self.dirty && !pending, |ui| {
                        button(ui, "应用写入配置")
                    })
                    .inner
                    .clicked()
                {
                    app.confirm(
                        "应用写入配置？",
                        &format!(
                            "将「{}」写入 {file}，保留已启用的生图和下载区块，并备份原文件。",
                            self.title
                        ),
                        APPLY,
                        "POST",
                        &format!("{PRESETS_PATH}/{}/apply", self.id),
                        json!({}),
                        "系统提示词已应用。",
                        &[PROMPTS, BACKUPS, DOWNLOAD, IMAGES],
                    );
                }
                if !new
                    && ui
                        .add_enabled_ui(!pending, |ui| danger(ui, "删除预设"))
                        .inner
                        .clicked()
                {
                    app.confirm(
                        "删除预设？",
                        &format!("删除「{}」，不会删除已写入的客户端文件。", self.title),
                        REMOVE,
                        "DELETE",
                        &format!("{PRESETS_PATH}/{}", self.id),
                        json!({}),
                        "预设已删除。",
                        &[PROMPTS],
                    );
                }
                if self.dirty {
                    chip(ui, "未保存", palette(ui).warn);
                }
            });
        });
    }
}
fn filename(app: &str) -> &'static str {
    if app == "claude" {
        "CLAUDE.md"
    } else {
        "AGENTS.md"
    }
}

fn backup_matches(v: &Value, q: &str) -> bool {
    if let Some(tag) = q.strip_prefix('#') {
        return !tag.is_empty() && backup_tag(s(v, "id")).to_lowercase().ends_with(tag);
    }
    q.is_empty()
        || backup_title(v).to_lowercase().contains(q)
        || (!s(v, "reason").starts_with("还原备份 ")
            && !s(v, "reason").starts_with("Restore ")
            && s(v, "reason").to_lowercase().contains(q))
        || s(v, "id").to_lowercase().contains(q)
        || app_name(crate::canonical(s(v, "appType")))
            .to_lowercase()
            .contains(q)
        || arr(&v["files"])
            .iter()
            .filter_map(Value::as_str)
            .any(|p| p.to_lowercase().contains(q))
}

impl Local {
    pub(super) fn reset_backup_page(&mut self) {
        self.backup_search.page = 0;
    }
    fn choose(&mut self, next: Preset) {
        if self.preset.as_ref().is_some_and(|v| v.dirty) {
            self.next_preset = Some(next);
        } else {
            self.preset = Some(next);
        }
    }

    fn preset_list(&mut self, ui: &mut Ui, rows: &[Value]) {
        let query = if rows.len() > 12 || !self.preset_search.term.is_empty() {
            self.preset_search.input(ui, "搜索预设")
        } else {
            String::new()
        };
        let found: Vec<_> = rows
            .iter()
            .filter(|v| {
                query.is_empty()
                    || ["name", "appType", "content"]
                        .iter()
                        .any(|k| s(v, k).to_lowercase().contains(&query))
            })
            .collect();
        if found.is_empty() {
            hint(ui, "没有匹配的预设");
            return;
        }
        let p = palette(ui);
        let range = self.preset_search.range(ui, found.len());
        ScrollArea::vertical()
            .id_salt("预设列表")
            .min_scrolled_height(160.)
            .max_height(if ui.available_width() < 310. {
                380.
            } else {
                216.
            })
            .show(ui, |ui| {
                for v in &found[range] {
                    let id = s(v, "id");
                    let selected = self.preset.as_ref().is_some_and(|row| row.id == id);
                    let name = s(v, "name");
                    let file = filename(s(v, "appType"));
                    let subtitle = if v["enabled"] == true {
                        format!("{file} · 已启用")
                    } else {
                        file.to_owned()
                    };
                    ui.push_id(id, |ui| {
                        let width = ui.available_width().max(90.);
                        let (rect, response) =
                            ui.allocate_exact_size(vec2(width, 54.), Sense::click());
                        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
                        if selected || response.hovered() {
                            painter.rect_filled(rect, 7., if selected { p.soft } else { p.panel });
                            painter.rect_stroke(
                                rect,
                                7.,
                                Stroke::new(1_f32, if selected { p.accent } else { p.border }),
                                egui::StrokeKind::Inside,
                            );
                        }
                        let label = short(name, ((width - 35.) / 14.).max(5.) as usize);
                        painter.text(
                            rect.left_top() + vec2(10., 8.),
                            Align2::LEFT_TOP,
                            label,
                            FontId::proportional(14.),
                            if selected { p.accent } else { p.text },
                        );
                        painter.text(
                            rect.left_top() + vec2(10., 29.),
                            Align2::LEFT_TOP,
                            subtitle,
                            FontId::proportional(12.5),
                            p.muted,
                        );
                        if v["enabled"] == true {
                            draw_icon(
                                ui,
                                rect.right_center() - vec2(14., 0.),
                                14.,
                                Icon::Check,
                                p.good,
                            );
                        }
                        if response
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(name)
                            .clicked()
                            && !selected
                        {
                            self.choose(Preset::new(Some(v)));
                        }
                    });
                }
            });
    }

    pub(super) fn presets(&mut self, app: &mut Studio, ui: &mut Ui) {
        if let Some(Ok(saved)) = app.take_result(SAVE) {
            self.preset = Some(Preset::new(Some(&saved)));
        }
        if let Some(Ok(_)) = app.take_result(REMOVE) {
            self.preset = None;
        }
        let (data, add) = page_header(app, ui, PROMPTS, PRESETS_PATH, "系统提示词", "新建预设");
        if add {
            self.choose(Preset::new(None));
        }
        for action in [SAVE, APPLY, REMOVE] {
            app.feedback(ui, action);
        }
        let rows = arr(&data);
        let clients = ["codex", "claude"]
            .into_iter()
            .filter(|&app| {
                rows.iter().any(|v| v["appType"] == app)
                    && !rows
                        .iter()
                        .any(|v| v["appType"] == app && v["enabled"] == true)
            })
            .map(app_name)
            .collect::<Vec<_>>();
        if !clients.is_empty() {
            hint(
                ui,
                &format!(
                    "{}：暂无已启用预设。仅选择或编辑预设不会改动本地文件。",
                    clients.join("、")
                ),
            );
        }
        if data.is_array()
            && self
                .preset
                .as_ref()
                .is_none_or(|p| !p.dirty && !p.id.is_empty())
        {
            let current = self
                .preset
                .as_ref()
                .and_then(|p| rows.iter().find(|v| v["id"] == p.id))
                .or_else(|| rows.first());
            if self.preset.as_ref().is_none_or(|p| {
                current.is_none_or(|v| {
                    v["id"] != p.id || v["name"] != p.title || v["content"] != p.content
                })
            }) {
                self.preset = current.map(|v| Preset::new(Some(v)));
            }
        }
        if self.preset.is_none() {
            if data.is_array() {
                empty(ui, "暂无提示词预设", "点击「新建预设」编辑系统提示词。");
            }
            return;
        }
        if rows.is_empty() || ui.available_width() < 610. {
            if !rows.is_empty() {
                self.preset_list(ui, rows);
            }
            if let Some(editor) = &mut self.preset {
                editor.edit(app, ui);
            }
        } else {
            let width = (ui.available_width() * 0.275).clamp(148., 295.);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(width, 380.), Layout::top_down(Align::Min), |ui| {
                    ui.set_max_width(width);
                    self.preset_list(ui, rows);
                });
                ui.vertical(|ui| {
                    if let Some(editor) = &mut self.preset {
                        editor.edit(app, ui);
                    }
                });
            });
        }
        if self.next_preset.is_some() {
            let mut cancelled = false;
            let dialog = egui::Modal::new(Id::new("放弃提示词编辑")).show(ui.ctx(), |ui| {
                ui.set_width(350.);
                section(ui, "放弃未保存编辑？");
                ui.label("当前编辑的提示词尚未保存。");
                ui.horizontal(|ui| {
                    if button(ui, "继续编辑").clicked() {
                        cancelled = true;
                    }
                    if danger(ui, "放弃编辑").clicked() {
                        self.preset = self.next_preset.take();
                    }
                });
            });
            if cancelled || dialog.should_close() {
                self.next_preset = None;
            }
        }
    }

    pub(super) fn skills(&mut self, app: &mut Studio, ui: &mut Ui) {
        let data = header(app, ui, SKILLS, "/api/extensions/skills", "本地技能");
        hint(
            ui,
            "读取客户端与 CC-Switch 共享目录中的 SKILL.md。这里只查看说明，不执行技能。",
        );
        let q = ui
            .horizontal_wrapped(|ui| {
                let q = self.skill_search.input(ui, "搜索名称、描述或技能目录");
                if select(
                    ui,
                    "技能目录",
                    &mut self.skill_source,
                    &choices(&[
                        ("", "全部来源"),
                        ("codex", "Codex"),
                        ("claude", "Claude Code"),
                        ("cc-switch", "CC-Switch"),
                    ]),
                    "全部来源",
                ) {
                    self.skill_search.page = 0;
                }
                q
            })
            .inner;
        if !data.is_array() {
            return;
        }
        let entries: Vec<_> = arr(&data)
            .iter()
            .filter(|v| {
                let source = s(v, "id").split(':').next().unwrap_or_default();
                (self.skill_source.is_empty() || source == self.skill_source)
                    && (q.is_empty()
                        || ["name", "description", "id"]
                            .iter()
                            .any(|k| s(v, k).to_lowercase().contains(&q)))
            })
            .collect();
        if entries.is_empty() {
            empty(
                ui,
                if arr(&data).is_empty() {
                    "尚未发现本地技能"
                } else {
                    "没有匹配的技能"
                },
                "请核对客户端的 skills 目录或调整搜索条件。",
            );
            return;
        }
        let range = self.skill_search.range(ui, entries.len());
        card(ui, |ui| {
            for (index, v) in entries[range].iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                let id = s(v, "id");
                ui.push_id(id, |ui| {
                    let header = egui::collapsing_header::CollapsingState::load_with_default_open(
                        ui.ctx(),
                        ui.make_persistent_id("技能详情"),
                        false,
                    );
                    header
                        .show_header(ui, |ui| {
                            let width = (ui.available_width() - 230.).max(150.);
                            ui.allocate_ui_with_layout(
                                vec2(width, 37.),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_max_width(width);
                                    ui.add(
                                        Label::new(RichText::new(s(v, "name")).strong()).truncate(),
                                    )
                                    .on_hover_text(id);
                                    let desc = s(v, "description");
                                    hint(
                                        ui,
                                        if desc.is_empty() {
                                            "暂无描述"
                                        } else {
                                            desc
                                        },
                                    );
                                },
                            );
                            right(ui, |ui| {
                                for client in arr(&v["appTypes"]).iter().filter_map(Value::as_str) {
                                    chip(ui, app_name(client), palette(ui).accent);
                                }
                            });
                        })
                        .body(|ui| {
                            let content = s(v, "content");
                            hint(ui, id);
                            if content.is_empty() {
                                hint(ui, "没有可预览的内容。");
                            } else {
                                preview(ui, "技能内容", content, 300.);
                                copy(ui, "复制说明", content);
                            }
                        });
                });
            }
        });
    }

    pub(super) fn backups(&mut self, app: &mut Studio, ui: &mut Ui) {
        let data = header(app, ui, BACKUPS, "/api/backups", "配置备份");
        app.feedback(ui, RESTORE);
        app.feedback(ui, PREVIEW);
        if let Some(msg) = app.error(PREVIEW) {
            if (msg.contains("供应商") || msg.contains("原分组"))
                && button(ui, "前往供应商").clicked()
            {
                app.goto(Page::Providers);
            } else if msg.contains("端口") && button(ui, "前往本地代理").clicked() {
                app.goto(Page::Proxy);
            }
        }
        hint(
            ui,
            "每份快照保存的是操作前的配置，最新的在前。恢复前会检查目标线路，并自动备份现状。",
        );
        let filter_client = |ui: &mut Ui, state: &mut Self, width: f32| {
            let mut clients = vec![(String::new(), "全部客户端".to_string())];
            clients.extend(APPS.iter().map(|a| (a.to_string(), app_name(a).to_owned())));
            if select_width(
                ui,
                "备份目标",
                &mut state.backup_client,
                &clients,
                "全部客户端",
                width,
            ) {
                state.backup_search.page = 0;
            }
        };
        let width = ui.available_width();
        let q = if width < 468. {
            let q = self.backup_search.input(ui, "搜索名称、编号或文件名");
            filter_client(ui, self, width.min(260.));
            q
        } else {
            ui.horizontal(|ui| {
                let q = self.backup_search.input(ui, "搜索名称、编号或文件名");
                filter_client(ui, self, ui.available_width().clamp(132., 240.));
                q
            })
            .inner
        };
        if !data.is_array() {
            return;
        }
        let rows: Vec<_> = arr(&data)
            .iter()
            .filter(|v| {
                let client = s(v, "appType");
                (self.backup_client.is_empty()
                    || self.backup_client == client
                    || self.backup_client == "claude" && client == "claude-desktop")
                    && backup_matches(v, &q)
            })
            .collect();
        if rows.is_empty() {
            if arr(&data).is_empty() {
                empty(ui, "暂无配置备份", "写入配置时创建的快照会列在这里。");
            } else {
                empty(ui, "没有符合筛选的备份", "试试其他名称、编号或客户端。");
                if button(ui, "清除筛选").clicked() {
                    self.backup_search = Search::default();
                    self.backup_client.clear();
                }
            }
            return;
        }
        let range = self.backup_search.range(ui, rows.len());
        let visible = &rows[range];
        let p = palette(ui);
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.;
            for (index, v) in visible.iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                let id = s(v, "id");
                let files = arr(&v["files"]);
                let time = time_label(s(v, "createdAt"));
                let title = backup_title(v);
                let tag = backup_tag(id);
                let label = if title.contains("直连下载") {
                    "AI 直连下载"
                } else {
                    app_name(s(v, "appType"))
                };
                ui.push_id(id, |ui| {
                    let state = egui::collapsing_header::CollapsingState::load_with_default_open(
                        ui.ctx(),
                        ui.make_persistent_id("快照明细"),
                        false,
                    );
                    let header = state.show_header(ui, |ui| {
                        let available = ui.available_width();
                        let wide = available >= 650.;
                        let details = |ui: &mut Ui| {
                            ui.add(Label::new(RichText::new(&title).strong()).truncate())
                                .on_hover_text(format!("{time} · {title} · {tag}"));
                        };
                        if available >= 515. {
                            hint(ui, &time);
                            chip(ui, label, p.accent);
                            ui.label(RichText::new(&tag).monospace().size(12.5).color(p.muted));
                            let w = (ui.available_width() - if wide { 158. } else { 85. }).max(52.);
                            ui.allocate_ui_with_layout(
                                vec2(w, 32.),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.set_width(w);
                                    details(ui)
                                },
                            );
                        } else {
                            let w = (available - 84.).max(70.);
                            ui.allocate_ui_with_layout(
                                vec2(w, 46.),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(w);
                                    ui.spacing_mut().item_spacing.y = 3.;
                                    let stamp = if w < 235. {
                                        time.rsplit_once(' ').map_or(time.as_str(), |(_, t)| t)
                                    } else {
                                        &time
                                    };
                                    ui.add(
                                        Label::new(
                                            RichText::new(format!("{tag} · {stamp} · {label}"))
                                                .size(12.)
                                                .color(p.muted),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(format!("{time} · {label} · {tag}"));
                                    details(ui);
                                },
                            );
                        }
                        right(ui, |ui| {
                            if ui
                                .add_enabled_ui(!app.busy(RESTORE) && !app.busy(PREVIEW), |ui| {
                                    button(ui, "恢复")
                                })
                                .inner
                                .clicked()
                            {
                                super::check_restore(app, id, s(v, "appType"), false);
                            }
                            if wide {
                                hint(ui, &format!("{} 个文件", files.len()));
                            }
                        });
                    });
                    header.body(|ui| {
                        hint(
                            ui,
                            &format!("{time} · {title}的配置 · {} 个文件", files.len()),
                        );
                        for path in files.iter().filter_map(Value::as_str) {
                            ui.add(Label::new(path).wrap().selectable(true));
                        }
                        hint(ui, id);
                        copy(ui, "复制备份编号", id);
                    });
                });
            }
        });
    }

    pub(super) fn import(&mut self, app: &mut Studio, ui: &mut Ui) {
        if let Some(Ok(_)) = app.take_result(IMPORT_RUN) {
            self.import_ids.clear();
        }
        let data = header(app, ui, IMPORT, "/api/cc-switch/detect", "导入本地配置");
        ui.horizontal_wrapped(|ui| {
            let path = data["sourcePath"]
                .as_str()
                .unwrap_or("~/.cc-switch/cc-switch.db");
            ui.add(Label::new(path).wrap().selectable(true));
            chip(ui, "只读", palette(ui).accent);
        });
        app.feedback(ui, IMPORT_RUN);
        let result = app.data(IMPORT_RUN);
        if result["imported"].is_array() {
            card(ui, |ui| {
                section(
                    ui,
                    &format!(
                        "已导入 {} 项，跳过 {} 项",
                        arr(&result["imported"]).len(),
                        arr(&result["skipped"]).len()
                    ),
                );
                warnings(ui, &result);
                ui.collapsing("导入明细", |ui| {
                    ScrollArea::vertical()
                        .max_height(230.)
                        .id_salt("导入结果")
                        .show(ui, |ui| {
                            for v in arr(&result["imported"]).iter().take(200) {
                                ui.label(format!(
                                    "{} · {}",
                                    app_name(s(v, "appType")),
                                    s(v, "name")
                                ));
                            }
                            for v in arr(&result["skipped"]).iter().take(200) {
                                hint(ui, &format!("{} · {}", s(v, "sourceId"), s(v, "reason")));
                            }
                        });
                });
                if button(ui, "查看供应商").clicked() {
                    app.goto(Page::Providers);
                }
            });
        }
        if !data.is_object() {
            return;
        }
        warnings(ui, &data);
        let providers = arr(&data["providers"]);
        if providers.is_empty() {
            empty(
                ui,
                if data["detected"] == true {
                    "没有可导入的配置"
                } else {
                    "未检测到 CC-Switch 数据库"
                },
                "默认来源为用户目录下的 .cc-switch/cc-switch.db。",
            );
            return;
        }
        let ids: BTreeSet<_> = providers.iter().map(|v| s(v, "sourceId")).collect();
        self.import_ids.retain(|id| ids.contains(id.as_str()));
        let q = self.import_search.input(ui, "搜索名称或客户端");
        let found: Vec<_> = providers
            .iter()
            .filter(|v| {
                q.is_empty()
                    || ["name", "appType", "sourceId"]
                        .iter()
                        .any(|k| s(v, k).to_lowercase().contains(&q))
            })
            .collect();
        if found.is_empty() {
            empty(ui, "没有匹配的供应商", "请调整搜索条件。");
            return;
        }
        let range = self.import_search.range(ui, found.len());
        card(ui, |ui| {
            let mut all = found
                .iter()
                .all(|v| self.import_ids.contains(s(v, "sourceId")));
            if ui
                .checkbox(&mut all, format!("全选（{}）", found.len()))
                .changed()
            {
                for v in &found {
                    let id = s(v, "sourceId");
                    if all {
                        self.import_ids.insert(id.to_owned());
                    } else {
                        self.import_ids.remove(id);
                    }
                }
            }
            for v in &found[range] {
                let id = s(v, "sourceId");
                ui.separator();
                ui.push_id(id, |ui| {
                    ui.horizontal(|ui| {
                        selected(ui, &mut self.import_ids, id, &short(s(v, "name"), 44));
                        right(ui, |ui| {
                            chip(ui, app_name(s(v, "appType")), palette(ui).accent)
                        });
                    })
                });
            }
        });
        let count = self.import_ids.len();
        ui.horizontal_wrapped(|ui|{
            hint(ui,"仅导入所选配置，不切换客户端。");
            if count>0 && button(ui,"清空选择").clicked(){self.import_ids.clear();}
            right(ui,|ui|{
                if ui.add_enabled_ui((1..=10000).contains(&count) && !app.busy(IMPORT_RUN),|ui|primary(ui,format!("导入所选配置（{count}）"))).inner.clicked(){
                    app.confirm("导入所选配置？",&format!("将 {count} 项配置及其 API 凭据保存到 Phuket Switch。已导入或信息不完整的条目会跳过。"),
                        IMPORT_RUN,"POST","/api/cc-switch/import",json!({"sourceIds":self.import_ids}),"导入完成。",&["providers","overview"]);
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn searching_backup_number_does_not_match_undo_reason() {
        let a = json!({"id":"first-abcdef","appType":"codex","reason":"Disable proxy takeover"});
        let b = json!({"id":"undo-000001","appType":"codex","reason":"还原备份 first-abcdef"});
        for needle in ["abcdef", "#abcdef", "解除代理接管前", "disable proxy"] {
            assert!(backup_matches(&a, needle));
            assert!(!backup_matches(&b, needle));
        }
        assert!(backup_matches(&b, "恢复配置前"));
        assert!(!backup_matches(&a, "#"));
    }
}
