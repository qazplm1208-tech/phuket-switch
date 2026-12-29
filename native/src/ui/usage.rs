use super::*;

mod data;
pub(super) mod labels;
mod local;
mod online;
mod threads;
use data::{Period, amount, money, numeric as n};
pub(super) use local::LogScope;
// 统一供本地统计、转发详情和请求日志使用，不改变后台日志或计费接口。
pub(super) use data::{
    Outcome, cache_pair, cache_reading, conversation, counter, file_request, model_request,
    outcome, pair_label, total_tokens,
};

#[derive(Default)]
pub(super) struct State {
    period: Period,
    reveal: bool,
    pub(in crate::ui) threads: threads::View,
    refresh_ids: Vec<String>,
    last_auto: Option<Instant>,
    local_check_only: bool,
    account_boundary: Option<u64>,
    owner: Option<u64>,
    day: Option<chrono::NaiveDate>,
    last_frame: u64,
    online: data::OnlineCache,
    model_page: usize,
    local: local::View,
}
pub(super) fn number(n: impl Into<u128>) -> String {
    let s = n.into().to_string();
    s.chars().enumerate().fold(String::new(), |mut t, (i, c)| {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            t.push(',')
        }
        t.push(c);
        t
    })
}
fn count(v: &Value) -> String {
    n(v).map(|v| number(v.max(0.) as u64))
        .unwrap_or_else(|| "—".into())
}
fn stamp(v: &Value) -> String {
    v.as_i64()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "—".into())
}
// 同类指标共享一层底。分隔线只分栏，不再给每个数字单独加边框和投影。
fn metric_row(ui: &mut Ui, items: &[(&str, String, String)]) {
    if items.is_empty() {
        return;
    }
    card(ui, |ui| {
        ui.spacing_mut().item_spacing.x = 22.;
        ui.columns(items.len(), |cols| {
            for (index, (col, (title, value, note))) in cols.iter_mut().zip(items).enumerate() {
                let p = palette(col);
                col.spacing_mut().item_spacing.y = 5.;
                let start = col.cursor().top();
                col.label(RichText::new(*title).size(12.5).color(p.muted));
                let font = if value.chars().count() > 10 || col.available_width() < 145. {
                    17.
                } else {
                    22.
                };
                col.add(
                    Label::new(RichText::new(value).font(heading(font)).color(p.text)).truncate(),
                )
                .on_hover_text(value);
                if !note.is_empty() {
                    col.label(RichText::new(note).size(12.).color(p.muted));
                }
                if index > 0 {
                    col.painter().vline(
                        col.max_rect().left() - 11.,
                        start + 3. ..=col.min_rect().bottom() - 3.,
                        Stroke::new(0.8_f32, p.border),
                    );
                }
            }
        });
    });
}
fn chart_column(ui: &Ui, bar: Rect, highlight: bool, latest: bool) {
    let p = palette(ui);
    let color = if highlight {
        p.accent
    } else if latest {
        p.primary
    } else {
        p.panel
            .lerp_to_gamma(p.accent, if ui.visuals().dark_mode { 0.56 } else { 0.49 })
    };
    ui.painter().rect_filled(
        bar,
        CornerRadius {
            nw: 3,
            ne: 3,
            sw: 0,
            se: 0,
        },
        color,
    );
}
pub(super) fn clear_context(app: &mut Studio) {
    app.usage.local = local::View::default();
    app.proxy.expire_usage_logs(&app.ctx);
}

pub(super) fn owner(auth: &Value) -> Option<u64> {
    (auth["authenticated"] == true).then(|| {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let account = &auth["account"];
        let mut h = DefaultHasher::new();
        (
            account["id"].as_i64(),
            s(account, "id"),
            s(account, "username"),
            s(account, "email"),
        )
            .hash(&mut h);
        h.finish()
    })
}

// 用量与它打开的日志共用同一个账号边界，不能等返回用量时才检查。
pub(super) fn check_owner(app: &mut Studio) {
    let owner = owner(&app.data("auth"));
    if app.usage.owner != owner {
        if app.usage.owner.is_some() {
            for key in ["usage", online::NAMES, "billing"] {
                app.invalidate(key);
            }
        }
        app.usage.owner = owner;
        clear_context(app);
        app.usage.online = Default::default();
        app.usage.model_page = 0;
    }
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    let frame = ui.ctx().cumulative_frame_nr();
    if frame > app.usage.last_frame.saturating_add(1) {
        app.usage.reveal = false;
    }
    app.usage.last_frame = frame;
    check_owner(app);
    if app.tab > 2 {
        app.tab = 0;
    }
    if tabs(
        ui,
        &mut app.tab,
        &["PhuketAI 账户", "Codex 官方", "本地代理"],
    ) {
        app.usage.reveal = false;
        clear_threads(app);
        if app.tab == 1 {
            recheck_accounts(app, false);
        }
        if app.tab == 2 && !app.launch.demo {
            log_snapshot::defer(app);
            app.invalidate("billing");
        }
    }
    match app.tab {
        1 => official(app, ui),
        2 => local::show(app, ui),
        _ => online::show(app, ui),
    }
}
fn pages(ui: &mut Ui, selected: &mut usize, total: usize, size: usize) {
    let count = total.div_ceil(size);
    if count < 2 {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled_ui(*selected > 0, |ui| button(ui, "上一页"))
            .inner
            .clicked()
        {
            *selected = selected.saturating_sub(1);
        }
        hint(
            ui,
            &format!("第 {} / {} 页，共 {} 条", *selected + 1, count, total),
        );
        if ui
            .add_enabled_ui(*selected + 1 < count, |ui| button(ui, "下一页"))
            .inner
            .clicked()
        {
            *selected += 1;
        }
    });
}
fn user_label(text: &str, show: bool) -> String {
    if show {
        return text.to_string();
    }
    if let Some((name, domain)) = text.split_once('@') {
        format!("{}•••@{}", name.chars().take(2).collect::<String>(), domain)
    } else {
        format!("{}•••", text.chars().take(3).collect::<String>())
    }
}
pub(super) fn clear_threads(app: &mut Studio) {
    log_report::cancel(app);
    app.usage.local.close_detail();
    threads::clear(app);
}

// 直达、手动重读和子页返回共用本机账号元数据；仅首次主动打开用量子页沿用原有额度策略。
pub(super) fn recheck_accounts(app: &mut Studio, local_only: bool) {
    app.usage.reveal = false;
    if app.launch.demo {
        return;
    }
    app.usage.local_check_only =
        local_only || app.usage.account_boundary.is_some() || app.cache.contains_key("accounts");
    app.usage.account_boundary = Some(app.data_epoch);
    app.invalidate("accounts");
}

pub(super) fn accounts_ready(app: &Studio) -> bool {
    let model = app.data("accounts");
    if app.busy("accounts")
        || app.error("accounts").is_some()
        || !s(&model, "unavailable").is_empty()
        || !model["official"].is_boolean()
        || !model["accounts"].is_array()
    {
        return false;
    }
    let mut active = arr(&model["accounts"])
        .iter()
        .filter(|a| a["current"] == true);
    match active.next() {
        Some(row) => !s(row, "id").is_empty() && active.next().is_none(),
        // 仅使用 API 的用户可以没有官方登录，不能因此触发登录。
        None => model["official"] == false,
    }
}

fn official(app: &mut Studio, ui: &mut Ui) {
    let p = palette(ui);
    const PATH: &str = "/api/desktop/accounts/list";
    for key in [
        "切换官方账号",
        "移除账号",
        "新增账号",
        "取消登录",
        "读取额度",
    ] {
        if let Some(r) = app.take_result(key) {
            match r {
                Ok(v) => {
                    // 上一页发起的额度或切换操作可能晚于本次核对返回，不能覆盖新身份。
                    if app.usage.account_boundary.is_some_and(|boundary| {
                        app.cache.get(key).is_some_and(|c| c.generation <= boundary)
                    }) {
                        app.invalidate("accounts");
                    } else {
                        app.put("accounts", v);
                    }
                    if key == "切换官方账号" {
                        clear_threads(app);
                        app.invalidate("overview");
                        app.invalidate("status");
                    }
                }
                Err(e) if key == "新增账号" && data::login_cancelled(e.status, &e.code) => {
                    app.invalidate("accounts");
                }
                Err(e) => app.warn(e.message),
            }
        }
    }
    app.load("accounts", PATH);
    let model = app.data("accounts");
    let ready = accounts_ready(app);
    thread_activity::observe(app);
    let accounts = arr(&model["accounts"]);
    let current = accounts.iter().find(|a| a["current"] == true);
    let active = current.map_or(Value::Null, |v| v["id"].clone());
    let signing = app.busy("新增账号") || model["signingIn"] == true;
    let cancelling = app.busy("取消登录");
    let busy = threads::busy(app)
        || signing
        || cancelling
        || ["读取额度", "切换官方账号", "移除账号", "accounts"]
            .iter()
            .any(|k| app.busy(k));
    if !busy
        && ready
        && !app.usage.local_check_only
        && app.usage.refresh_ids.is_empty()
        && !app.launch.isolated
        && app.usage.last_auto.is_none()
        && let Some(row) = current
        && row["quota"].is_null()
        && model["unavailable"].is_null()
    {
        app.usage.last_auto = Some(Instant::now());
        app.usage.refresh_ids.push(s(row, "id").into());
    }
    if ready
        && !busy
        && let Some(id) = app.usage.refresh_ids.pop()
    {
        app.request(
            "读取额度",
            "POST",
            "/api/desktop/accounts/refresh",
            json!({"id":id}),
        );
    }
    let can_add = !busy && ready;
    let add = |app: &mut Studio, ui: &mut Ui| {
        if ui
            .add_enabled_ui(can_add, |ui| primary(ui, "＋  添加账号"))
            .inner
            .clicked()
        {
            app.confirm(
                "使用浏览器登录 Codex",
                "将在系统浏览器中开始官方登录，原账号不会被切换。",
                "新增账号",
                "POST",
                "/api/desktop/accounts/add",
                json!({}),
                "已添加备用账号。",
                &[],
            );
        }
    };
    ui.horizontal(|ui| {
        section(ui, "Codex 官方账号");
        chip(ui, &accounts.len().to_string(), p.muted);
        right(ui, |ui| {
            if signing {
                if ui
                    .add_enabled_ui(!cancelling, |ui| {
                        button(
                            ui,
                            if cancelling {
                                "正在取消…"
                            } else {
                                "取消登录"
                            },
                        )
                    })
                    .inner
                    .clicked()
                {
                    app.request(
                        "取消登录",
                        "POST",
                        "/api/desktop/accounts/cancel",
                        json!({}),
                    );
                }
            } else {
                let tool_layer =
                    glass::skin(ui.ctx()).map(|skin| (skin, ui.painter().add(egui::Shape::Noop)));
                let mut tools = Rect::NOTHING;
                if !accounts.is_empty() {
                    add(app, ui);
                    if accounts.len() > 1
                        && ui
                            .add_enabled_ui(!busy, |ui| button(ui, "刷新全部"))
                            .inner
                            .clicked()
                    {
                        app.usage.refresh_ids =
                            accounts.iter().map(|v| s(v, "id").to_string()).collect();
                    }
                    let visible = app.usage.reveal;
                    let reveal = grouped_icon(
                        ui,
                        if visible { Icon::EyeOff } else { Icon::Eye },
                        if visible {
                            "隐藏账号邮箱"
                        } else {
                            "显示账号邮箱"
                        },
                    );
                    tools = reveal.rect;
                    if reveal.clicked() {
                        app.usage.reveal = !visible;
                    }
                }
                let refresh = ui
                    .add_enabled_ui(!busy, |ui| {
                        grouped_icon(ui, Icon::Refresh, "重新读取本机配置")
                    })
                    .inner;
                if let Some((skin, index)) = tool_layer {
                    ui.painter()
                        .set(index, skin.quiet(tools.union(refresh.rect).shrink(1.)));
                }
                if refresh.clicked() {
                    clear_threads(app);
                    recheck_accounts(app, true);
                }
            }
        });
    });
    app.feedback(ui, "accounts");
    if signing {
        hint(
            ui,
            "等待浏览器授权。在官方页面选择要添加的账号，完成后自动返回。",
        );
    }
    if app.busy("读取额度") {
        hint(ui, "正在通过 Codex 读取额度…");
    }
    for k in ["unavailable", "storageWarning"] {
        if !s(&model, k).is_empty() {
            ui.colored_label(p.warn, s(&model, k));
        }
    }
    let blocked = if app.busy("accounts") {
        Some("正在核对本机 Codex 账号信息，请稍候。")
    } else if !ready {
        Some("暂时无法读取 Codex 配置。请按上方提示处理，再点“重新读取本机配置”。")
    } else if signing || cancelling {
        Some("请先完成或取消账号登录。")
    } else if app.busy("读取额度") || !app.usage.refresh_ids.is_empty() {
        Some("额度刷新完成后即可选择对话。")
    } else if busy && !threads::busy(app) {
        Some("正在读取或切换账号，请稍候。")
    } else {
        None
    };
    threads::show(app, ui, blocked);
    for a in accounts {
        let id = s(a, "id");
        let quota = &a["quota"];
        let is_active = a["current"] == true && model["official"] == true;
        let label = user_label(s(a, "label"), app.usage.reveal);
        let plan = if quota["plan"].is_string() {
            s(quota, "plan")
        } else {
            s(a, "plan")
        };
        let plan = match plan {
            "promax" | "pro_max" | "pro-max" => "Pro Max",
            "plus" => "Plus",
            "pro" => "Pro",
            "team" => "Team",
            "free" => "Free",
            "business" => "Business",
            "enterprise" => "Enterprise",
            s => s,
        };
        ui.push_id(id,|ui|card(ui,|ui|{
            let actions=if is_active{117.}else if a["current"]==true{205.}else{260.};
            let name_width=(ui.available_width()-actions-65.).max(160.);
            ui.horizontal(|ui|{
                let (r,_)=ui.allocate_exact_size(Vec2::splat(38.),Sense::hover());
                ui.painter().circle_filled(r.center(),19.,p.faint);
                draw_icon(ui,r.center(),20.,Icon::Person,p.secondary());
                ui.allocate_ui_with_layout(vec2(name_width,44.),Layout::top_down(Align::Min),|ui|{
                    ui.spacing_mut().item_spacing=vec2(6.,2.);
                    ui.horizontal_wrapped(|ui|{
                        ui.label(RichText::new(short(&label,28)).font(heading(14.5)));
                        if !plan.is_empty(){chip(ui,&short(plan,18),p.muted);}
                        if is_active{chip(ui,"当前配置",p.good);}
                        else if a["current"]==true{chip(ui,"已登录 · 供应商模式",p.warn);}
                    });
                    let mut line=format!("账号 {}",id.chars().take(6).collect::<String>());
                    if !quota.is_null(){
                        line.push_str(&format!(" · {} 更新",stamp(&quota["checkedAt"])));
                        if !s(a,"error").is_empty(){line.push_str(" · 上次结果");}
                    }
                    hint(ui,&line);
                });
                right(ui,|ui|{
                    ui.add_enabled_ui(!busy,|ui|{
                        if a["current"]!=true&&danger(ui,"移除").clicked(){
                            app.confirm("移除本地备用登录","不会注销官方账号，也不会删除聊天记录。","移除账号","POST","/api/desktop/accounts/remove",json!({"id":id}),"已移除备用登录。",&[]);
                        }
                        if !is_active&&soft_action(ui,"切到此账号").clicked(){
                            app.confirm("切换官方账号",&format!("将切到 {label}。请等任务结束后重启 Codex。旧对话仍属于原线路，如需在官方线路继续，请选择「接续旧对话」。"),"切换官方账号","POST","/api/desktop/accounts/activate",json!({"id":id,"expected":active}),"账号切换完成。",&[]);
                        }
                        if button(ui,"刷新额度").clicked(){app.request("读取额度","POST","/api/desktop/accounts/refresh",json!({"id":id}));}
                    });
                });
            });
            if !s(a,"error").is_empty(){ui.colored_label(p.warn,s(a,"error"));}
            if quota["allowed"]==false{ui.colored_label(p.warn,"该账号暂时不可用，请检查订阅或额度。");}
            if !quota.is_null(){
                ui.separator();
                let windows=arr(&quota["buckets"]).iter().flat_map(|group|arr(&group["windows"]).iter().map(move|bucket|(s(group,"name"),bucket))).collect::<Vec<_>>();
                let count=windows.len()+usize::from(!quota["credits"].is_null());
                let cols=if count>=3&&ui.available_width()>780.{3}else{count.clamp(1,2)};
                if windows.is_empty(){hint(ui,"官方未提供分时额度。");}
                for base in (0..count).step_by(cols){
                    ui.columns(cols,|columns|{
                        for (i,col) in columns.iter_mut().enumerate(){
                            let n_item=base+i;
                            if n_item>=count{break}
                            if n_item==windows.len(){
                                Frame::new().inner_margin(Margin::symmetric(14,6)).show(col,|ui|{
                                    ui.set_min_width(ui.available_width());
                                    ui.spacing_mut().item_spacing.y=4.;
                                    hint(ui,"额外点数");
                                    ui.label(RichText::new(display(&quota["credits"])).font(heading(18.)));
                                });
                            }else{
                                let (group,bucket)=windows[n_item];
                                let left=(100.-n(&bucket["usedPercent"]).unwrap_or(0.)).clamp(0.,100.);
                                let mut span=match bucket["minutes"].as_u64(){
                                    Some(10080)=>"每周额度".into(),Some(300)=>"5 小时额度".into(),
                                    Some(1440)=>"每日额度".into(),Some(n)=>format!("{n} 分钟额度"),None=>"额度".into()
                                };
                                if !group.is_empty()&&!group.eq_ignore_ascii_case("codex"){span=format!("{} · {span}",short(group,14));}
                                let ratio=if left.fract()==0.{format!("{left:.0}")}else{format!("{left:.1}")};
                                col.horizontal(|ui|{
                                    ui.label(RichText::new(span).color(p.secondary()));
                                    right(ui,|ui|{ui.label(RichText::new(format!("剩余 {ratio}%")).font(heading(13.5)));});
                                });
                                col.add(egui::ProgressBar::new(left as f32/100.).fill(if left<10.{p.bad}else{p.accent}).desired_height(6.));
                                if bucket["resetsAt"].is_number(){hint(col,&format!("{} 重置",stamp(&bucket["resetsAt"])));}
                            }
                        }
                    });
                }
            }else{hint(ui,"尚未查询额度。");}
        }));
    }
    if accounts.is_empty() && ready && !signing {
        card(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(10.);
                let (r, _) = ui.allocate_exact_size(Vec2::splat(36.), Sense::hover());
                ui.painter().rect(
                    r,
                    9.,
                    p.faint,
                    Stroke::new(1_f32, p.border),
                    egui::StrokeKind::Inside,
                );
                draw_icon(ui, r.center(), 19., Icon::Users, p.text);
                section(ui, "添加你的 ChatGPT 账号");
                hint(
                    ui,
                    "使用系统浏览器登录，无需填写 API Key。已有 Codex 登录会自动显示。",
                );
                add(app, ui);
                ui.add_space(10.);
            })
        });
    }
    let footer = |ui: &mut Ui| {
        hint(
            ui,
            "备用登录保存在本机系统加密存储中。额度来自 Codex，按官方返回的时间窗口展示，重置时间为本地时间。",
        );
        ui.add_space(9.);
        ui.link("→  前往 Codex 供应商")
    };
    let link = if let Some(skin) = glass::skin(ui.ctx()) {
        // 横向与正文卡的 14 点内距和 1 点边线对齐，纵向利用现有间隔。
        let index = ui.painter().add(egui::Shape::Noop);
        let panel = Frame::new()
            .inner_margin(Margin::symmetric(15, 0))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                footer(ui)
            });
        ui.painter().set(
            index,
            skin.quiet(panel.response.rect.expand2(vec2(0., 10.))),
        );
        panel.inner
    } else {
        footer(ui)
    };
    if link.clicked() {
        app.client = "codex".into();
        app.goto(Page::Providers);
    }
}
