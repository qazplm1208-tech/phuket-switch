use super::*;

#[derive(Default)]
pub(super) struct Login {
    pub(super) open: bool,
    mode: usize,
    identity: String,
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
        self.identity = String::new();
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

    // 后端由登录服务识别。首次登录还没有站点标记时，个人访问令牌也不搭配旧站刷新令牌。
    fn accepts_refresh(&self, newapi: bool) -> bool {
        let raw = self
            .token
            .trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
        let token = raw.split_whitespace().next_back().unwrap_or_default();
        !newapi && !raw.starts_with('{') && !token.starts_with("nap_")
    }

    fn has_api_key(&self) -> bool {
        // 即时拦下误贴的密钥（包括 Bearer 和授权 JSON）；完整的授权格式仍由鉴权层校验。
        [&self.token, &self.refresh].into_iter().any(|raw| {
            raw.split(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '=' | '\u{feff}')
            })
            .any(|part| part.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("sk-")))
        })
    }

    fn submit(&mut self, newapi: bool) -> Option<Value> {
        if let Some((temp, _, _)) = &self.challenge {
            if self.code.len() != 6 || !self.code.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            return Some(json!({"tempToken":temp,"totpCode":std::mem::take(&mut self.code)}));
        }
        if self.mode == 0 {
            let identity = self.identity.trim();
            if identity.is_empty() || self.password.is_empty() {
                return None;
            }
            let field = if identity.contains(['@', '＠']) {
                "email"
            } else {
                "username"
            };
            Some(
                json!({(field):identity,"password":std::mem::take(&mut self.password),"acceptAgreement":true}),
            )
        } else {
            if !self.accepts_refresh(newapi) {
                self.refresh = String::new();
            }
            if self.token.trim().is_empty() || self.has_api_key() {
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
        signed_out(app, None);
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
    // 登录状态直接体现在账户页和顶栏；小窗右下的成功浮层会挡住退出与确认入口。
    app.go_tab(Page::Groups, next);
    true
}

fn hidden_email(raw: &str) -> String {
    if let Some((name, domain)) = raw.split_once(['@', '＠']) {
        format!("{}•••@{domain}", name.chars().take(2).collect::<String>())
    } else {
        String::new()
    }
}

pub(super) fn login_gate(app: &mut Studio, ui: &mut Ui, auth: &Value) {
    let tab = app.tab;
    if let Some(message) = &app.groups.logout_notice {
        ui.colored_label(palette(ui).warn, message);
    }
    let title = match tab {
        1 => "登录 PhuketAI 查看和管理密钥",
        3 if auth["backend"] == "newapi" => "登录 PhuketAI 查看余额，充值请前往官网钱包",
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
        app.open_url(&payment::recharge_url(auth));
    }
}

fn enter(ui: &Ui, response: &Response) -> bool {
    response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
}

fn login_inputs(ui: &mut Ui, fields: &mut Login, newapi: bool) -> (bool, bool) {
    let mut changed = false;
    let ready;
    let mut submit;
    if let Some((_, mask, at)) = &fields.challenge {
        ui.ctx()
            .request_repaint_after(Duration::from_secs(300).saturating_sub(at.elapsed()));
        if mask.is_empty() {
            hint(ui, "请输入身份验证器中的 6 位动态验证码。");
        } else {
            hint(
                ui,
                &format!("请在身份验证器中查看 {mask} 的 6 位动态验证码。"),
            );
        }
        ui.label("动态验证码");
        let field = private_input(ui, &mut fields.code, "6 位动态验证码");
        changed |= field.changed();
        fields.code.retain(|c| c.is_ascii_digit());
        fields.code.truncate(6);
        submit = enter(ui, &field);
        ready = fields.code.len() == 6;
    } else if fields.mode == 0 {
        ui.label("用户名或邮箱");
        changed |=
            protect_editor(input(ui, &mut fields.identity, "用户名或已绑定的邮箱")).changed();
        ui.label("密码");
        let field = private_input(ui, &mut fields.password, "请输入登录密码");
        changed |= field.changed();
        hint(
            ui,
            "新站支持用户名或已绑定的邮箱，旧站请用邮箱。密码仅用于本次登录。",
        );
        hint(
            ui,
            "如需通行密钥或人机验证，请登录官网，改用控制台的个人访问令牌登录。",
        );
        submit = enter(ui, &field);
        ready = !fields.identity.trim().is_empty() && !fields.password.is_empty();
    } else {
        ui.label("个人访问令牌或账号 Token");
        let token = private_input(ui, &mut fields.token, "令牌、Bearer 或授权 JSON");
        changed |= token.changed();
        submit = enter(ui, &token);
        if fields.accepts_refresh(newapi) {
            ui.label("刷新令牌（仅旧站，可选）");
            let refresh = private_input(ui, &mut fields.refresh, "提供后可自动续期");
            changed |= refresh.changed();
            submit |= enter(ui, &refresh);
        } else {
            fields.refresh = String::new();
            if fields.token.trim_start().starts_with('{') {
                hint(
                    ui,
                    "仅支持 access_token、可选的 refresh_token、expires_in 和 token_type。不要粘贴整份配置文件。",
                );
            }
        }
        hint(
            ui,
            "新站请在官网控制台「安全与访问 → 访问令牌」获取个人访问令牌，手动粘贴即可，无需刷新令牌。",
        );
        let wrong_key = fields.has_api_key();
        if wrong_key {
            ui.colored_label(
                palette(ui).bad,
                "不能用 sk- 开头的 API 密钥登录，请改填账号令牌。",
            );
        } else {
            hint(ui, "请勿填写 sk- 开头的 API 密钥。");
        }
        ready = !fields.token.trim().is_empty() && !wrong_key;
    }
    if changed {
        fields.touched = Some(Instant::now());
    }
    if let Some(at) = fields.touched {
        ui.ctx()
            .request_repaint_after(Duration::from_secs(300).saturating_sub(at.elapsed()));
    }
    (ready, submit)
}

fn login_dialog(app: &mut Studio, ui: &mut Ui, newapi: bool) {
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
    let expired = fields
        .challenge
        .as_ref()
        .is_some_and(|(_, _, at)| at.elapsed() >= Duration::from_secs(300))
        || fields
            .touched
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(300));
    if expired {
        fields.clear_secrets();
        fields.identity = String::new();
        fields.touched = None;
    }
    let modal = egui::Modal::new(Id::new("分组.账号登录窗口")).show(ui.ctx(), |ui| {
        let p = palette(ui);
        let screen = ui.ctx().content_rect();
        ui.set_width((screen.width() - 72.).clamp(240., 450.));
        ui.spacing_mut().item_spacing.y = 6.;
        ui.horizontal(|ui| {
            section(ui, "登录 PhuketAI");
            right(ui, |ui| {
                close = ui
                    .add_enabled_ui(!busy, |ui| button(ui, "关闭"))
                    .inner
                    .clicked();
            });
        });
        Frame::new()
            .fill(p.bg)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(9.)
            .inner_margin(11.)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (icon, _) = ui.allocate_exact_size(vec2(34., 34.), Sense::hover());
                    ui.painter().rect_filled(icon, 8., p.soft);
                    draw_icon(ui, icon.center(), 18., Icon::Key, p.accent);
                    ui.vertical(|ui| {
                        ui.strong("PhuketAI 账户");
                        hint(ui, crate::BASE_URL);
                    });
                    if ui.available_width() >= 22. {
                        right(ui, |ui| {
                            let (icon, _) = ui.allocate_exact_size(vec2(22., 22.), Sense::hover());
                            draw_icon(ui, icon.center(), 17., Icon::Shield, p.muted);
                        });
                    }
                });
            });
        ui.add_enabled_ui(!busy, |ui| {
            let two = fields.challenge.is_some();
            if ui
                .add_enabled_ui(!two, |ui| {
                    tabs(ui, &mut fields.mode, &["密码登录", "Token 登录"])
                })
                .inner
            {
                fields.clear_secrets();
                fields.touched = None;
                clear_error = true;
            }
            // 窄窗和长错误提示只滚动表单，保留底部提交和返回入口。
            let (ready, submit) = ScrollArea::vertical()
                .id_salt(("分组.登录输入", fields.mode, two))
                .auto_shrink([false, true])
                .max_height((screen.height() - 276.).max(78.))
                .min_scrolled_height(72.)
                .show(ui, |ui| {
                    let input = login_inputs(ui, fields, newapi);
                    if !two {
                        hint(
                            ui,
                            if newapi {
                                "请先阅读官网服务条款，需确认时在官网操作。退出后清除本机会话。"
                            } else {
                                "请先阅读服务条款。登录旧站即确认协议，新站请在官网确认。"
                            },
                        );
                        hint(
                            ui,
                            "Phuket Switch 不读取浏览器授权，网页登录后仍需在这里登录。",
                        );
                    }
                    if let Some(reason) = error.as_deref().filter(|_| !clear_error) {
                        ui.colored_label(p.bad, reason);
                    }
                    if busy {
                        hint(ui, "正在验证账号…");
                    }
                    input
                })
                .inner;
            ui.add_space(6.);
            ui.horizontal_wrapped(|ui| {
                if two {
                    if button(ui, "返回重新登录").clicked() {
                        fields.clear_secrets();
                        fields.touched = None;
                        clear_error = true;
                    }
                } else if button(ui, "仅打开官网")
                    .on_hover_text("网页登录不会自动登录 Phuket Switch。")
                    .clicked()
                {
                    website = true;
                }
                right(ui, |ui| {
                    let title = if two {
                        "确认验证"
                    } else if fields.mode == 0 {
                        "登录"
                    } else {
                        "验证并接入"
                    };
                    let clicked = ui
                        .add_enabled_ui(ready, |ui| primary(ui, title))
                        .inner
                        .clicked();
                    send = ready && (clicked || submit);
                    if button(ui, "取消").clicked() {
                        close = true;
                    }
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
        && let Some(body) = fields.submit(newapi)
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

// 切换时刷新结果可能晚一帧。即使两站编号相同，也不能拿旧站余额覆盖新站资料。
pub(in crate::ui) fn profile<'a>(auth: &'a Value, fresh: &'a Value) -> &'a Value {
    let saved = &auth["account"];
    let matches = if auth["backend"] == "newapi" {
        saved["id"].as_u64().is_some_and(|id| id > 0)
            && fresh["id"] == saved["id"]
            && fresh["quotaUnit"].as_f64().is_some_and(|unit| unit > 0.)
    } else {
        fresh.is_object()
            && fresh.get("quotaUnit").is_none()
            && (saved["id"].is_null() || fresh["id"] == saved["id"])
    };
    if matches { fresh } else { saved }
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui, auth: &Value) {
    let newapi = auth["backend"] == "newapi";
    if auth["authenticated"] != true {
        login_gate(app, ui, auth);
        login_dialog(app, ui, newapi);
        return;
    }
    let fresh = app.data("account");
    let account = profile(auth, &fresh);
    let email = s(account, "email");
    let username = s(account, "username");
    let email = if newapi && email.is_empty() && username.contains(['@', '＠']) {
        username
    } else {
        email
    };
    let visible = app.groups.login.reveal_email;
    let label = if email.is_empty() {
        value_or(username, "账户用量").to_owned()
    } else if visible {
        email.to_owned()
    } else {
        hidden_email(email)
    };
    feedback(app, ui, "account");
    ui.horizontal_wrapped(|ui| {
        if newapi {
            chip(ui, "New API", palette(ui).accent);
            if !email.is_empty() && !username.is_empty() && !username.contains(['@', '＠']) {
                section(ui, &short(username, 32));
            }
        }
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
    overview::show(app, ui, account, newapi);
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
            if newapi {
                ui.horizontal_wrapped(|ui| {
                    hint(ui, &format!("账户编号  {}", display(&account["id"])));
                    if !s(account, "group").is_empty() {
                        hint(ui, &format!("用户组  {}", s(account, "group")));
                    }
                });
                return;
            }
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
                    "",
                    &["auth", "account", "groups", "keys", "overview", SUMMARY],
                );
            }
        })
    });
    app.feedback(ui, LOGOUT);
    login_dialog(app, ui, newapi);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_selects_one_identifier_without_selecting_a_backend() {
        for (identity, key) in [
            ("  demo-user  ", "username"),
            ("demo@example.invalid", "email"),
            (" demo＠example.invalid ", "email"),
        ] {
            let mut form = Login {
                identity: identity.into(),
                password: " mock ".into(),
                ..Default::default()
            };
            assert_eq!(
                form.submit(false).unwrap(),
                json!({(key):identity.trim(), "password":" mock ", "acceptAgreement":true})
            );
            assert!(form.password.is_empty());
        }
    }

    #[test]
    fn personal_tokens_drop_stale_refresh_and_model_keys_do_not_submit() {
        for (newapi, raw) in [
            (true, "mock-account"),
            (false, "nap_synthetic"),
            (false, "Bearer nap_synthetic"),
            (false, r#"{"access_token":"mock-account"}"#),
        ] {
            let mut form = Login {
                mode: 1,
                token: raw.into(),
                refresh: "mock-previous".into(),
                ..Default::default()
            };
            assert!(!form.accepts_refresh(newapi));
            assert_eq!(
                form.submit(newapi).unwrap(),
                json!({"token":raw,"acceptAgreement":true})
            );
            assert!(form.token.is_empty() && form.refresh.is_empty());
        }
        for raw in [
            " sk-mock ",
            "Bearer SK-mock",
            r#"{"access_token":"sk-mock"}"#,
        ] {
            let mut form = Login {
                mode: 1,
                token: raw.into(),
                ..Default::default()
            };
            assert!(form.submit(false).is_none() && form.submit(true).is_none());
        }
    }

    #[test]
    fn cached_profile_must_match_site_and_user_even_with_reused_ids() {
        let old = json!({"account":{"id":7,"balance":30}});
        let new = json!({"backend":"newapi","account":{"id":7,"balance":2,"quotaUnit":500000}});
        assert_eq!(profile(&old, &new["account"]), &old["account"]);
        assert_eq!(profile(&new, &old["account"]), &new["account"]);
        let mut fresh = json!({"id":8,"balance":4,"quotaUnit":500000});
        assert_eq!(profile(&new, &fresh), &new["account"]);
        fresh["id"] = json!(7);
        assert_eq!(profile(&new, &fresh), &fresh);
        fresh["quotaUnit"] = json!(0);
        assert_eq!(profile(&new, &fresh), &new["account"]);
    }

    #[test]
    fn narrow_login_inputs_render_without_submission_in_both_themes() {
        let ctx = egui::Context::default();
        for dark in [false, true] {
            set_style(&ctx, dark);
            for mode in 0..3 {
                let mut form = Login {
                    mode: usize::from(mode == 1),
                    identity: "demo".into(),
                    password: "mock".into(),
                    token: "nap_synthetic".into(),
                    challenge: (mode == 2).then(|| ("mock".into(), String::new(), Instant::now())),
                    code: "001234".into(),
                    ..Default::default()
                };
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(312., 620.))),
                    ..Default::default()
                };
                let frame = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let bounds = ui.max_rect();
                        assert_eq!(login_inputs(ui, &mut form, true), (true, false));
                        assert!(bounds.expand(1.).contains_rect(ui.min_rect()));
                    });
                });
                assert!(frame.platform_output.commands.is_empty());
            }
        }
    }

    #[test]
    fn leaving_group_page_clears_every_sign_in_field() {
        let mut state = super::super::State {
            login: Login {
                open: true,
                identity: "u@example.invalid".into(),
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
            form.identity.is_empty()
                && form.password.is_empty()
                && form.token.is_empty()
                && form.code.is_empty()
                && form.refresh.is_empty()
        );
    }

    #[test]
    fn login_form_only_emits_the_selected_method_and_drops_secrets() {
        let mut state = Login {
            identity: " demo@example.invalid ".to_owned(),
            password: "  mock password  ".to_owned(),
            ..Default::default()
        };
        let body = state.submit(false).unwrap();
        assert_eq!(
            body,
            json!({"email":"demo@example.invalid","password":"  mock password  ","acceptAgreement":true})
        );
        assert!(state.password.is_empty());
        state.mode = 1;
        state.token = "mock-token".into();
        state.refresh = "mock-renewal".into();
        let token = state.submit(false).unwrap();
        assert!(token.get("password").is_none() && token.get("email").is_none());
        assert_eq!(token["refreshToken"], "mock-renewal");
        assert!(state.refresh.is_empty() && state.token.is_empty());
        state.challenge = Some(("mock-challenge".into(), String::new(), Instant::now()));
        state.code = "123".into();
        assert!(state.submit(true).is_none());
        state.code = "012345".into();
        assert_eq!(
            state.submit(true).unwrap(),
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
