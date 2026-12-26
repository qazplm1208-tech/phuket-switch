use super::*;

mod data;
mod local;
mod online;
use data::{Period, amount, money, numeric as n};

#[derive(Default)]
pub(super) struct State {
    period: Period,
    reveal: bool,
    refresh_ids: Vec<String>,
    last_auto: Option<Instant>,
    owner: Option<u64>,
    day: Option<chrono::NaiveDate>,
    last_frame: u64,
    online: data::OnlineCache,
    model_page: usize,
    local: local::View,
}
fn number(n: u64) -> String {
    let s = n.to_string();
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
fn metric(ui: &mut Ui, heading: &str, value: &str, note: &str) {
    let p = palette(ui);
    card(ui, |ui| {
        hint(ui, heading);
        ui.label(
            RichText::new(short(value, 19))
                .size(if value.len() > 10 { 18. } else { 23. })
                .strong()
                .color(p.text),
        );
        if !note.is_empty() {
            hint(ui, note);
        }
    });
}
pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    let frame = ui.ctx().cumulative_frame_nr();
    if frame > app.usage.last_frame.saturating_add(1) {
        app.usage.reveal = false;
    }
    app.usage.last_frame = frame;
    let auth = app.data("auth");
    if !auth.is_null() {
        let owner = (auth["authenticated"] == true).then(|| {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let account = &auth["account"];
            let mut h = DefaultHasher::new();
            (
                account["id"].as_i64(),
                s(account, "username"),
                s(account, "email"),
            )
                .hash(&mut h);
            h.finish()
        });
        if app.usage.owner != owner {
            if app.usage.owner.is_some() {
                for key in ["usage", online::NAMES, "billing"] {
                    app.invalidate(key);
                }
            }
            app.usage.owner = owner;
            app.usage.local = local::View::default();
            app.usage.online = Default::default();
            app.usage.model_page = 0;
        }
    }
    if app.tab > 2 {
        app.tab = 0;
    }
    if tabs(
        ui,
        &mut app.tab,
        &["PhuketAI 账户", "Codex 官方", "本地代理"],
    ) {
        app.usage.reveal = false;
        if app.tab == 1 && !app.launch.demo {
            app.invalidate("accounts")
        }
        if app.tab == 2 && !app.launch.demo {
            app.invalidate("logs");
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
fn official(app: &mut Studio, ui: &mut Ui) {
    let p = palette(ui);
    const PATH: &str = "/api/desktop/accounts/list";
    app.load("accounts", PATH);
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
                    app.put("accounts", v);
                    if key == "切换官方账号" {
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
    let model = app.data("accounts");
    let accounts = arr(&model["accounts"]);
    let current = accounts.iter().find(|a| a["current"] == true);
    let active = current.map_or(Value::Null, |v| v["id"].clone());
    let signing = app.busy("新增账号") || model["signingIn"] == true;
    let cancelling = app.busy("取消登录");
    let busy = signing
        || cancelling
        || ["读取额度", "切换官方账号", "移除账号", "accounts"]
            .iter()
            .any(|k| app.busy(k));
    if !busy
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
    if !busy && let Some(id) = app.usage.refresh_ids.pop() {
        app.request(
            "读取额度",
            "POST",
            "/api/desktop/accounts/refresh",
            json!({"id":id}),
        );
    }
    let can_add = !busy && s(&model, "unavailable").is_empty();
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
                    if icon_button(
                        ui,
                        if visible { Icon::EyeOff } else { Icon::Eye },
                        if visible {
                            "隐藏账号邮箱"
                        } else {
                            "显示账号邮箱"
                        },
                    )
                    .clicked()
                    {
                        app.usage.reveal = !visible;
                    }
                }
                if icon_button(ui, Icon::Refresh, "重新读取本机配置").clicked() {
                    app.invalidate("accounts");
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
                ui.painter().rect_filled(r,10.,p.primary);
                draw_icon(ui,r.center(),19.,Icon::Person,p.contrast());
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
                        if !is_active&&primary(ui,"切到此账号").clicked(){
                            app.confirm("切换官方账号",&format!("将切到 {label}。保留聊天历史和供应商配置，不会自动关闭 Codex。请等当前任务结束后重启 Codex。"),"切换官方账号","POST","/api/desktop/accounts/activate",json!({"id":id,"expected":active}),"账号切换完成。",&[]);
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
                                Frame::new().fill(p.faint).corner_radius(7.).inner_margin(Margin::symmetric(14,10)).show(col,|ui|{
                                    ui.set_min_width(ui.available_width());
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
    if accounts.is_empty() && !app.busy("accounts") && !signing {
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
    hint(
        ui,
        "备用登录保存在本机系统加密存储中。额度来自 Codex，按官方返回的时间窗口展示，重置时间为本地时间。",
    );
    ui.add_space(9.);
    if ui.link("→  前往 Codex 供应商").clicked() {
        app.client = "codex".into();
        app.goto(Page::Providers);
    }
}
