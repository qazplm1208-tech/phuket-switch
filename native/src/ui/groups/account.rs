use super::*;

#[derive(Default)]
pub(super) struct Login {
    pub(super) open: bool,
    mode: usize,
    email: String,
    password: String,
    token: String,
    refresh: String,
    challenge: Option<(String, String, Instant)>,
    code: String,
    reveal_email: bool,
    touched: Option<Instant>,
    pub(super) return_tab: Option<usize>,
}

impl Login {
    pub(super) fn clear_identity(&mut self) {
        self.email = String::new();
        self.open = false;
        self.touched = None;
    }

    pub(super) fn clear_secrets(&mut self) {
        self.password = String::new();
        self.token = String::new();
        self.refresh = String::new();
        self.challenge = None;
        self.code = String::new();
        self.reveal_email = false;
    }
    fn submit(&mut self) -> Option<Value> {
        if let Some((temp, _, _)) = &self.challenge {
            if self.code.len() != 6 || !self.code.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            return Some(json!({"tempToken":temp,"totpCode":std::mem::take(&mut self.code)}));
        }
        if self.mode == 0 {
            if self.email.trim().is_empty() || self.password.is_empty() {
                return None;
            }
            Some(
                json!({"email":self.email.trim(),"password":std::mem::take(&mut self.password),"acceptAgreement":true}),
            )
        } else {
            if self.token.trim().is_empty() {
                return None;
            }
            let mut body = json!({"token":std::mem::take(&mut self.token),"acceptAgreement":true});
            if !self.refresh.trim().is_empty() {
                body["refreshToken"] = json!(std::mem::take(&mut self.refresh));
            }
            Some(body)
        }
    }
}

pub(super) fn consume(app: &mut Studio) -> bool {
    if finish(app, LOGOUT).is_some() {
        reset_session(app);
        app.groups.previous_tab = app.tab;
        return true;
    }
    let Some(mut result) = finish(app, LOGIN) else {
        return false;
    };
    if result["requires2fa"] == true {
        let token = result["tempToken"].take();
        let Some(temp) = token.as_str().filter(|s| !s.is_empty()) else {
            app.warn("登录返回的两步验证信息不完整，请重试。");
            return false;
        };
        let mut mask = s(&result, "maskedEmail").to_owned();
        if !mask.contains('*') {
            mask = hidden_email(&mask);
        }
        app.groups.login.clear_secrets();
        app.groups.login.open = true;
        app.groups.previous_tab = 2;
        app.groups.login.challenge = Some((temp.to_owned(), mask, Instant::now()));
        app.go_tab(Page::Groups, 2);
        return false;
    }
    if result["authenticated"] != true {
        app.warn("服务器未建立登录会话，请重新登录。");
        return false;
    }
    let next = app.groups.login.return_tab.unwrap_or(2);
    reset_session(app);
    app.groups.previous_tab = next;
    app.notice("已登录 PhuketAI。");
    app.go_tab(Page::Groups, next);
    true
}

fn hidden_email(raw: &str) -> String {
    if let Some((name, domain)) = raw.split_once('@') {
        format!("{}•••@{domain}", name.chars().take(2).collect::<String>())
    } else {
        String::new()
    }
}

pub(super) fn login_gate(app: &mut Studio, ui: &mut Ui) {
    let tab = app.tab;
    let title = match tab {
        1 => "登录 PhuketAI 查看和管理密钥",
        3 => "登录 PhuketAI 进行余额充值、兑换码充值与订单查询",
        _ => "登录 PhuketAI 查看账户与用量",
    };
    if login_prompt(ui, title) {
        if tab != 2 {
            app.groups.login.return_tab = Some(tab);
            app.go_tab(Page::Groups, 2);
        } else {
            app.groups.login.open = true;
        }
    }
    if tab == 3 && button(ui, "前往官网充值").clicked() {
        app.open_url(&format!("{}/purchase", crate::BASE_URL));
    }
}

fn enter(ui: &Ui, response: &Response) -> bool {
    response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
}

fn login_dialog(app: &mut Studio, ui: &mut Ui) {
    if !app.groups.login.open {
        return;
    }
    let busy = app.busy(LOGIN);
    let error = app.error(LOGIN);
    let mut send = false;
    let mut clear_error = false;
    let mut website = false;
    let mut close = false;
    let fields = &mut app.groups.login;
    let now = Instant::now();
    let expired = fields
        .challenge
        .as_ref()
        .is_some_and(|(_, _, at)| at.elapsed() >= Duration::from_secs(300))
        || fields
            .touched
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(300));
    if expired {
        fields.clear_secrets();
        fields.email = String::new();
        fields.touched = None;
    }
    let modal=egui::Modal::new(Id::new("分组.账号登录窗口")).show(ui.ctx(),|ui|{
        let p=palette(ui);
        ui.set_width((ui.ctx().content_rect().width()-72.).clamp(290.,450.));
        ui.horizontal(|ui|{
            section(ui,"登录 PhuketAI");
            right(ui,|ui|{
                if ui.add_enabled_ui(!busy,|ui|button(ui,"关闭")).inner.clicked(){close=true;}
            });
        });
        Frame::new().fill(p.bg).stroke(Stroke::new(1.0_f32,p.border)).corner_radius(9.).inner_margin(11.).show(ui,|ui|{
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui|{
                let (icon,_)=ui.allocate_exact_size(vec2(34.,34.),Sense::hover());
                ui.painter().rect_filled(icon,8.,p.soft);
                draw_icon(ui,icon.center(),18.,Icon::Key,p.accent);
                ui.vertical(|ui|{
                    ui.strong("PhuketAI 账户");
                    hint(ui,crate::BASE_URL);
                });
                right(ui,|ui|{
                    let (icon,_)=ui.allocate_exact_size(vec2(22.,22.),Sense::hover());
                    draw_icon(ui,icon.center(),17.,Icon::Shield,p.muted);
                });
            });
        });
        ui.add_enabled_ui(!busy,|ui|{
            let two=fields.challenge.is_some();
            if ui.add_enabled_ui(!two,|ui|tabs(ui,&mut fields.mode,&["邮箱密码登录","Token 登录"])).inner {
                fields.clear_secrets();
                fields.touched=None;
                clear_error=true;
            }
            let mut changed=false;
            let submit;
            let ready;
            if let Some((_,mask,at))=&fields.challenge {
                ui.ctx().request_repaint_after(Duration::from_secs(300).saturating_sub(at.elapsed()));
                hint(ui,&format!("请在身份验证器中查看 {mask} 的 6 位动态验证码。"));
                ui.label("动态验证码");
                let field=private_input(ui,&mut fields.code,"6 位动态验证码");
                changed|=field.changed();
                fields.code.retain(|c|c.is_ascii_digit());
                fields.code.truncate(6);
                submit=enter(ui,&field);
                ready=fields.code.len()==6;
            } else if fields.mode==0 {
                ui.label("邮箱");
                changed|=protect_editor(input(ui,&mut fields.email,"name@example.com")).changed();
                ui.label("密码");
                let field=private_input(ui,&mut fields.password,"请输入登录密码");
                changed|=field.changed();
                hint(ui,"密码仅用于本次登录，不保存在工作台。");
                submit=enter(ui,&field);
                ready=!fields.email.trim().is_empty()&&!fields.password.is_empty();
            } else {
                hint(ui,"已有 PhuketAI 授权可直接接入，无需打开网页。只使用你填写的账号令牌，不读取浏览器或其他应用的登录信息。");
                ui.label("已有授权");
                let token=private_input(ui,&mut fields.token,"账号 Token、Bearer 令牌或授权 JSON");
                changed|=token.changed();
                let bundled=fields.token.trim_start().starts_with('{');
                let mut confirm=enter(ui,&token);
                if bundled {
                    fields.refresh=String::new();
                    hint(ui,"仅支持 access_token、可选的 refresh_token、expires_in 和 token_type。不要粘贴整份配置文件。");
                }else{
                    ui.label("刷新令牌（可选）");
                    let refresh=private_input(ui,&mut fields.refresh,"提供后可自动续期");
                    changed|=refresh.changed();
                    confirm|=enter(ui,&refresh);
                }
                hint(ui,"账号令牌不是 sk- 开头的供应商密钥。");
                submit=confirm;
                ready = !fields.token.trim().is_empty();
            }
            if changed {fields.touched=Some(now);}
            if let Some(at)=fields.touched {
                ui.ctx().request_repaint_after(Duration::from_secs(300).saturating_sub(at.elapsed()));
            }
            if !two {
                hint(ui,"登录即同意服务条款及使用规范。验证成功后会话保存在本机数据库中，退出登录后清除。");
                hint(ui,"仅打开官网不会自动登录 Phuket Switch。");
            }
            if let Some(reason)=error.as_deref().filter(|_| !clear_error) {ui.colored_label(p.bad,reason);}
            if busy {hint(ui,"正在验证账号…");}
            ui.add_space(6.);
            ui.horizontal_wrapped(|ui|{
                if two {
                    if button(ui,"返回重新登录").clicked() {
                        fields.clear_secrets();
                        fields.touched=None;
                        clear_error=true;
                    }
                } else if button(ui,"仅打开官网").on_hover_text("网页登录不会自动登录 Phuket Switch。").clicked() {website=true;}
                right(ui,|ui|{
                    let title=if two{"确认验证"}else if fields.mode==0{"登录"}else{"验证并接入"};
                    let clicked=ui.add_enabled_ui(ready,|ui|primary(ui,title)).inner.clicked();
                    send=ready && (clicked || submit);
                    if button(ui,"取消").clicked(){close=true;}
                });
            });
        });
    });
    if !busy && (close || modal.should_close()) {
        fields.clear_secrets();
        fields.clear_identity();
        let back = fields.return_tab.take();
        app.invalidate(LOGIN);
        if let Some(tab) = back {
            app.go_tab(Page::Groups, tab);
        }
        return;
    }
    if !busy
        && send
        && let Some(body) = fields.submit()
    {
        fields.touched = None;
        app.request(LOGIN, "POST", "/api/phuket/login", body);
    }
    if clear_error {
        app.invalidate(LOGIN);
    }
    // 系统浏览器只打开官网；网页登录不会自动登录本软件，也不从浏览器读取授权数据。
    if website {
        app.open_url(&format!("{}/login", crate::BASE_URL));
    }
    if expired {
        app.warn("为保护登录信息，已清空过期的输入，请重新填写。");
    }
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui, auth: &Value) {
    if auth["authenticated"] != true {
        login_gate(app, ui);
        login_dialog(app, ui);
        return;
    }
    let fresh = app.data("account");
    let account = if fresh.is_object() {
        &*fresh
    } else {
        &auth["account"]
    };
    let email = s(account, "email");
    let visible = app.groups.login.reveal_email;
    let label = if email.is_empty() {
        value_or(s(account, "username"), "账户用量").to_owned()
    } else if visible {
        email.to_owned()
    } else {
        hidden_email(email)
    };
    feedback(app, ui, "account");
    ui.horizontal_wrapped(|ui| {
        section(ui, &short(&label, 56));
        if !email.is_empty()
            && button(
                ui,
                if visible {
                    "隐藏邮箱"
                } else {
                    "显示邮箱"
                },
            )
            .clicked()
        {
            app.groups.login.reveal_email = !visible;
        }
        if button(ui, "切换账户").clicked() {
            app.groups.login.clear_secrets();
            app.groups.login.open = true;
            app.groups.login.return_tab = None;
            app.invalidate(LOGIN);
        }
    });
    overview::show(app, ui, account);
    // 小窗滚到底时压缩明细入口和左侧账户信息之间的行距，保留两处完整的点击高度。
    let spacing = ui.spacing().item_spacing.y;
    if ui.ctx().content_rect().height() < 660. {
        ui.spacing_mut().item_spacing.y = spacing.min(1.);
    }
    ui.horizontal(|ui| {
        right(ui, |ui| {
            if button(ui, "查看完整用量与调用明细 →").clicked() {
                app.go_tab(Page::Usage, 0);
            }
        })
    });
    egui::CollapsingHeader::new("账户信息")
        .id_salt("分组.账户信息")
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = spacing;
            ui.horizontal_wrapped(|ui| {
                hint(
                    ui,
                    &format!(
                        "账户编号  {}     注册于  {}",
                        display(&account["id"]),
                        time_label(s(account, "created_at"))
                    ),
                );
                if !s(account, "last_active_at").is_empty() {
                    hint(
                        ui,
                        &format!("最近活动  {}", time_label(s(account, "last_active_at"))),
                    );
                }
            });
            ui.horizontal_wrapped(|ui| {
                hint(
                    ui,
                    &format!(
                        "冻结余额  {}     并发上限  {}     每分钟请求上限  {}",
                        credits(&account["frozen_balance"]),
                        display(&account["concurrency"]),
                        display(&account["rpm_limit"])
                    ),
                );
            });
        });
    ui.spacing_mut().item_spacing.y = spacing;
    ui.horizontal(|ui| {
        right(ui, |ui| {
            if danger(ui, "退出登录").clicked() {
                app.confirm(
                    "退出 PhuketAI？",
                    "本机登录会话会清除，已保存的本地供应商不受影响。",
                    LOGOUT,
                    "POST",
                    "/api/phuket/logout",
                    json!({}),
                    "已退出 PhuketAI。",
                    &["auth", "account", "groups", "keys", "overview", SUMMARY],
                );
            }
        })
    });
    app.feedback(ui, LOGOUT);
    login_dialog(app, ui);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaving_group_page_clears_every_sign_in_field() {
        let mut state = super::super::State {
            login: Login {
                open: true,
                email: "u@example.invalid".into(),
                password: "mock".into(),
                token: "mock-account".into(),
                refresh: "mock-renew".into(),
                code: "123456".into(),
                reveal_email: true,
                challenge: Some(("mock-challenge".into(), "u***".into(), Instant::now())),
                ..Default::default()
            },
            ..Default::default()
        };
        state.clear_sensitive();
        let form = &state.login;
        assert!(!form.open && !form.reveal_email && form.challenge.is_none());
        assert!(
            form.email.is_empty()
                && form.password.is_empty()
                && form.token.is_empty()
                && form.code.is_empty()
                && form.refresh.is_empty()
        );
    }

    #[test]
    fn login_form_only_emits_the_selected_method_and_drops_secrets() {
        let mut state = Login {
            email: " demo@example.invalid ".to_owned(),
            password: "  mock password  ".to_owned(),
            ..Default::default()
        };
        let body = state.submit().unwrap();
        assert_eq!(
            body,
            json!({"email":"demo@example.invalid","password":"  mock password  ","acceptAgreement":true})
        );
        assert!(state.password.is_empty());
        state.mode = 1;
        state.token = "mock-token".into();
        state.refresh = "mock-renewal".into();
        let token = state.submit().unwrap();
        assert!(token.get("password").is_none() && token.get("email").is_none());
        assert!(state.refresh.is_empty() && state.token.is_empty());
        state.challenge = Some(("mock-challenge".into(), String::new(), Instant::now()));
        state.code = "123".into();
        assert!(state.submit().is_none());
        state.code = "012345".into();
        assert_eq!(
            state.submit().unwrap(),
            json!({"tempToken":"mock-challenge","totpCode":"012345"})
        );
        state.clear_secrets();
        assert!(state.challenge.is_none() && state.code.is_empty());
        assert_eq!(
            hidden_email("demo@example.invalid"),
            "de•••@example.invalid"
        );
    }
}
