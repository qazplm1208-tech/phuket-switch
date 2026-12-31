use super::*;
use chrono::{DateTime, Utc};

const CHECKOUT_PATH: &str = "/api/phuket/payment/checkout-info";
const ORDER_PATH: &str = "/api/phuket/payment/orders";
const ORDER_SIZE: usize = 10;
const HISTORY_SIZE: usize = 5;
const POLL: Duration = Duration::from_secs(3);

pub(super) struct Payment {
    amount: String,
    method: String,
    code: String,
    order_page: usize,
    status: String,
    history_page: usize,
    active: Option<Value>,
    next_poll: Instant,
    qr: Option<PaymentCode>,
}

// 二维码内容只来自当前订单，不发给在线生码服务。纹理在关闭详情或切换账号时释放。
struct PaymentCode(Option<egui::TextureHandle>);
impl PaymentCode {
    fn new(ui: &Ui, code: &str) -> Self {
        let qr = super::qr::Qr::new(code);
        if qr.side == 0 {
            return Self(None);
        }
        let size = qr.side + 8;
        let mut pixels = vec![255u8; size * size];
        for (i, black) in qr.dark.into_iter().enumerate() {
            if black {
                pixels[(4 + i / qr.side) * size + 4 + i % qr.side] = 0;
            }
        }
        let image = egui::ColorImage::from_gray([size, size], &pixels);
        Self(Some(ui.ctx().load_texture(
            "充值订单二维码",
            image,
            egui::TextureOptions::NEAREST,
        )))
    }
    fn paint(&self, ui: &mut Ui) {
        let Some(image) = self.0.as_ref() else {
            hint(ui, "二维码内容过长，请使用支付链接。");
            return;
        };
        let density = ui.ctx().pixels_per_point();
        let modules = image.size()[0] as f32;
        let scale = (238. * density / modules).floor().max(2.);
        let side = modules * scale / density;
        ui.image((image.id(), vec2(side, side)));
        hint(ui, "使用对应支付应用扫码，请核对收款方及金额。");
    }
}

impl Default for Payment {
    fn default() -> Self {
        Self {
            amount: "50".to_owned(),
            method: String::new(),
            code: String::new(),
            order_page: 1,
            status: String::new(),
            history_page: 1,
            active: None,
            next_poll: Instant::now(),
            qr: None,
        }
    }
}

impl Payment {
    pub(super) fn protects_draft(&self) -> bool {
        !self.code.is_empty() || self.active.is_some()
    }

    pub(super) fn clear_sensitive(&mut self) {
        self.code = String::new();
        self.active = None;
        self.qr = None;
    }
    fn open(&mut self, order: Value) {
        self.next_poll = Instant::now() + POLL;
        self.qr = None;
        self.active = Some(order);
    }

    fn merge(&mut self, mut next: Value) -> bool {
        let Some(current) = self.active.as_mut() else {
            return false;
        };
        if next["order_id"] != current["order_id"]
            || next["out_trade_no"] != current["out_trade_no"]
            || (current["status"] != "PENDING" && current["status"] != "PAID")
        {
            return false;
        }
        if current["status"] == "PAID" && next["status"] == "PENDING" {
            return false;
        }
        if !next["qr_code"].is_null() && next["qr_code"] != current["qr_code"] {
            self.qr = None;
        }
        for field in ["pay_url", "qr_code"] {
            if next[field].is_null() {
                next[field] = current[field].take();
            }
        }
        let changed = current["status"] != next["status"];
        *current = next;
        self.next_poll = Instant::now() + POLL;
        changed
    }
}

pub(super) fn consume(app: &mut Studio) {
    if let Some(order) = finish(app, ORDER_NEW) {
        if matches!(s(&order, "status"), "PAID" | "COMPLETED") {
            clear(app, &["auth", "account", "overview", SUMMARY]);
        }
        app.groups.payment.open(order);
        app.groups.payment.order_page = 1;
        app.groups.payment.status.clear();
        app.invalidate(ORDERS);
        app.go_tab(Page::Groups, 3);
        app.groups.previous_tab = 3;
    }
    if finish(app, ORDER_CANCEL).is_some() {
        if let Some(order) = &mut app.groups.payment.active {
            order["status"] = json!("CANCELLED");
        }
        app.groups.payment.qr = None;
        clear(app, &[ORDERS, ORDER_GET]);
    }
    for key in [ORDER_VERIFY, ORDER_GET] {
        if let Some(order) = finish(app, key) {
            let paid = matches!(s(&order, "status"), "PAID" | "COMPLETED");
            let pending = order["status"] == "PENDING";
            if app.groups.payment.merge(order) {
                clear(app, &[ORDERS, "account", "auth", "overview", SUMMARY]);
                if paid {
                    app.notice("支付成功，正在刷新余额。");
                }
            } else if key == ORDER_VERIFY && pending {
                app.notice("暂未确认收款，请稍后再核验。");
            }
        }
    }
    if let Some(redeem) = finish(app, REDEEM) {
        app.groups.payment.code = String::new();
        app.groups.payment.history_page = 1;
        clear(
            app,
            &["account", "auth", "overview", SUMMARY, REDEEM_HISTORY],
        );
        let label = redeem_name(s(&redeem, "type"));
        if let Some(value) = number(&redeem["value"]) {
            app.notice(format!("兑换成功：{label} {}", decimal(value, 4)));
        } else {
            app.notice("兑换成功。");
        }
    }
}

fn state(status: &str) -> &'static str {
    match status {
        "PENDING" => "待支付",
        "PAID" => "已支付",
        "COMPLETED" => "已完成",
        "FAILED" => "失败",
        "REFUNDED" => "已退款",
        "CANCELLED" | "CANCELED" => "已取消",
        "EXPIRED" => "已过期",
        _ => "未知状态",
    }
}

fn method_name(key: &str) -> &str {
    match key.to_ascii_lowercase().as_str() {
        "alipay" => "支付宝",
        "wechat" | "wxpay" => "微信支付",
        "stripe" => "银行卡",
        _ => key,
    }
}

fn redeem_name(key: &str) -> &str {
    match key {
        "admin_balance" => "管理员充值",
        "balance" => "余额充值",
        "concurrency" | "admin_concurrency" => "并发增加",
        "subscription" => "订阅兑换",
        "trial" => "试用权限",
        "" => "其他",
        _ => key,
    }
}

fn money(amount: Option<f64>, currency: &str) -> String {
    let Some(value) = amount.filter(|v| v.is_finite()) else {
        return "—".to_owned();
    };
    match currency {
        "CNY" | "RMB" | "" => format!("¥{value:.2}"),
        _ => format!("{value:.2} {currency}"),
    }
}

fn amount(raw: &str) -> Option<f64> {
    let raw = raw.trim();
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, "0"));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !(1..=2).contains(&fraction.len())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    raw.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.)
}

fn checkout(app: &mut Studio, ui: &mut Ui) {
    app.load(CHECKOUT, CHECKOUT_PATH);
    let data = app.data(CHECKOUT);
    let busy = app.busy(ORDER_NEW);
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(ui, "在线充值");
            if button(ui, "刷新支付方式").clicked() {
                app.reload(CHECKOUT, CHECKOUT_PATH);
            }
        });
        feedback(app, ui, CHECKOUT);
        if !data.is_object() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            for n in [10, 20, 50, 100, 200, 500, 1000, 2000, 5000] {
                let selected = app.groups.payment.amount == n.to_string();
                let response = if selected {
                    primary(ui, format!("¥{n}"))
                } else {
                    button(ui, format!("¥{n}"))
                };
                if response.clicked() {
                    app.groups.payment.amount = n.to_string();
                }
            }
        });
        let methods: Vec<_> = data["methods"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, m)| !key.is_empty() && m.is_object())
            .map(|(k, m)| {
                (
                    k.clone(),
                    method_name(value_or(s(m, "payment_type"), k)).to_owned(),
                )
            })
            .collect();
        if !methods.iter().any(|(k, _)| k == &app.groups.payment.method) {
            app.groups.payment.method = methods.first().map(|o| o.0.clone()).unwrap_or_default();
        }
        ui.columns(2, |cols| {
            cols[0].label("充值金额（元）");
            input(&mut cols[0], &mut app.groups.payment.amount, "最多两位小数");
            cols[1].label("支付方式");
            select(
                &mut cols[1],
                "支付方式",
                &mut app.groups.payment.method,
                &methods,
                "暂无可用方式",
            );
        });
        let selected = &app.groups.payment.method;
        let method = &data["methods"][selected];
        let method_code = value_or(s(method, "payment_type"), selected).to_owned();
        let minimum = number(&data["global_min"])
            .unwrap_or_default()
            .max(number(&method["single_min"]).unwrap_or_default());
        let maximum = [&data["global_max"], &method["single_max"]]
            .into_iter()
            .filter_map(number)
            .filter(|n| *n > 0.)
            .fold(f64::INFINITY, f64::min);
        let entered = amount(&app.groups.payment.amount);
        let fee_rate = number(&data["recharge_fee_rate"]).unwrap_or_default();
        let multiplier = number(&data["balance_recharge_multiplier"]).unwrap_or(1.);
        let round = |n: f64| (n * 100.).round() / 100.;
        let fee = entered.map(|n| round(n * fee_rate / 100.));
        let total = entered.zip(fee).map(|(n, fee)| round(n + fee));
        let valid = entered.is_some_and(|n| n >= minimum && n <= maximum)
            && total.is_some_and(|n| n.is_finite() && n > 0.);
        if minimum > 0. || maximum.is_finite() {
            hint(
                ui,
                &format!(
                    "单笔限额  {} 至 {}",
                    money(Some(minimum), "CNY"),
                    if maximum.is_finite() {
                        money(Some(maximum), "CNY")
                    } else {
                        "不限".to_owned()
                    }
                ),
            );
        }
        ui.separator();
        ui.columns(3, |c| {
            metric(
                &mut c[0],
                &format!("手续费（{}%）", decimal(fee_rate, 3)),
                money(fee, "CNY"),
            );
            metric(&mut c[1], "预计实付", money(total, "CNY"));
            metric(
                &mut c[2],
                "预计到账",
                credits(&json!(entered.map(|n| round(n * multiplier)))),
            );
        });
        for field in ["recharge_bonus_notice", "help_text"] {
            if !s(&data, field).is_empty() {
                hint(ui, &short(s(&data, field), 350));
            }
        }
        let available = !methods.is_empty()
            && data["balance_disabled"] != true
            && app.error(CHECKOUT).is_none();
        if data["balance_disabled"] == true {
            hint(ui, "当前暂停余额充值。");
        } else if methods.is_empty() {
            hint(ui, "暂无可用支付方式。");
        } else if !valid {
            hint(ui, "请在单笔限额内输入正数，最多保留两位小数。");
        }
        ui.add_enabled_ui(available && valid && !busy && !app.busy(CHECKOUT), |ui| {
            if primary(ui, format!("创建充值订单  {}", money(total, "CNY"))).clicked() {
                let description = format!(
                    "使用{}充值 {}，预计实付 {}。确认后创建订单，支付仍需在支付平台完成。",
                    method_name(&method_code),
                    money(entered, "CNY"),
                    money(total, "CNY")
                );
                app.confirm(
                    "确认创建充值订单？",
                    &description,
                    ORDER_NEW,
                    "POST",
                    ORDER_PATH,
                    json!({"amount":entered,"payment_type":method_code,"order_type":"balance"}),
                    "",
                    &[],
                );
            }
        });
        app.feedback(ui, ORDER_NEW);
    });
}

fn redeem(app: &mut Studio, ui: &mut Ui) {
    let page = app.groups.payment.history_page;
    app.load_with(
        REDEEM_HISTORY,
        "/api/phuket/redeem/history",
        json!({"page":page,"page_size":HISTORY_SIZE}),
    );
    let history = app.data(REDEEM_HISTORY);
    card(ui, |ui| {
        section(ui, "兑换码充值");
        let busy = app.busy(REDEEM);
        ui.add_enabled_ui(!busy, |ui| {
            private_input(ui, &mut app.groups.payment.code, "输入兑换码，区分大小写");
            ui.add_enabled_ui(!app.groups.payment.code.trim().is_empty(), |ui| {
                if primary(ui, "兑换到当前账号").clicked() {
                    let code = std::mem::take(&mut app.groups.payment.code);
                    app.confirm(
                        "确认兑换？",
                        "将兑换码用于当前登录的 PhuketAI 账号。成功后无法重复使用。",
                        REDEEM,
                        "POST",
                        "/api/phuket/redeem",
                        json!({"code":code.trim()}),
                        "",
                        &[],
                    );
                }
            });
        });
        app.feedback(ui, REDEEM);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            section(ui, "兑换记录");
            if button(ui, "刷新").clicked() {
                app.invalidate(REDEEM_HISTORY);
            }
        });
        feedback(app, ui, REDEEM_HISTORY);
        if history.is_null() {
            return;
        }
        let items = arr(&history["items"]);
        if items.is_empty() {
            hint(ui, "暂无兑换记录。");
        }
        for item in items {
            ui.horizontal_wrapped(|ui| {
                ui.label(redeem_name(s(item, "type")));
                ui.label(RichText::new(display(&item["value"])).strong());
                hint(ui, s(item, "code"));
                hint(
                    ui,
                    &time_label(value_or(s(item, "used_at"), s(item, "created_at"))),
                );
            });
        }
        let pages = history["total"]
            .as_u64()
            .map(|n| (n as usize).div_ceil(HISTORY_SIZE))
            .unwrap_or(page + usize::from(items.len() == HISTORY_SIZE));
        let busy = app.busy(REDEEM_HISTORY);
        if pager(ui, &mut app.groups.payment.history_page, pages, busy) {
            app.invalidate(REDEEM_HISTORY);
        }
    });
}

fn view_order(app: &mut Studio, order: &Value) {
    if [ORDER_NEW, ORDER_VERIFY, ORDER_CANCEL]
        .iter()
        .any(|key| app.busy(key))
    {
        app.warn("当前订单操作尚未完成。");
        return;
    }
    let Some(id) = order["order_id"].as_i64().filter(|id| *id > 0) else {
        return;
    };
    app.groups.payment.open(order.clone());
    clear(app, &[ORDER_GET, ORDER_VERIFY, ORDER_CANCEL]);
    app.request(ORDER_GET, "GET", &format!("{ORDER_PATH}/{id}"), json!({}));
}

fn order_table(app: &mut Studio, ui: &mut Ui, items: &[Value]) {
    let locked = [ORDER_NEW, ORDER_CANCEL, ORDER_VERIFY]
        .iter()
        .any(|key| app.busy(key));
    Grid::new("分组.充值订单表")
        .striped(true)
        .num_columns(6)
        .spacing(vec2(16., 11.))
        .min_col_width(64.)
        .show(ui, |ui| {
            for label in ["订单编号", "金额", "支付方式", "状态", "创建时间", "操作"]
            {
                hint(ui, label);
            }
            ui.end_row();
            for order in items {
                let Some(id) = order["order_id"].as_i64().filter(|id| *id > 0) else {
                    continue;
                };
                let trade = s(order, "out_trade_no");
                let status = s(order, "status");
                let pending = status == "PENDING";
                let p = palette(ui);
                ui.monospace(short(trade, 24)).on_hover_text(trade);
                ui.label(money(number(&order["pay_amount"]), s(order, "currency")));
                ui.label(short(method_name(s(order, "payment_type")), 12));
                chip(
                    ui,
                    state(status),
                    if pending {
                        p.warn
                    } else if matches!(status, "PAID" | "COMPLETED") {
                        p.good
                    } else {
                        p.muted
                    },
                );
                hint(ui, &time_label(s(order, "created_at")));
                ui.push_id(("分组订单操作", id), |ui| {
                    ui.add_enabled_ui(!locked, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().button_padding.x = 6.;
                            if button(ui, if pending { "支付" } else { "详情" }).clicked() {
                                view_order(app, order);
                            }
                            if pending && button(ui, "核验").clicked() {
                                app.groups.payment.open(order.clone());
                                clear(app, &[ORDER_GET, ORDER_CANCEL]);
                                app.request(
                                    ORDER_VERIFY,
                                    "POST",
                                    "/api/phuket/payment/orders/verify",
                                    json!({"out_trade_no":trade}),
                                );
                            }
                            if pending && danger(ui, "取消").clicked() {
                                app.confirm(
                                    "取消此订单？",
                                    &format!("订单编号：{trade}"),
                                    ORDER_CANCEL,
                                    "POST",
                                    &format!("{ORDER_PATH}/{id}/cancel"),
                                    json!({}),
                                    "订单已取消。",
                                    &[ORDERS],
                                );
                            }
                        });
                    });
                });
                ui.end_row();
            }
        });
}

fn orders(app: &mut Studio, ui: &mut Ui) {
    let options = [
        "",
        "PENDING",
        "PAID",
        "COMPLETED",
        "FAILED",
        "REFUNDED",
        "CANCELLED",
        "EXPIRED",
    ]
    .into_iter()
    .map(|id| {
        (
            id.to_owned(),
            if id.is_empty() {
                "全部状态"
            } else {
                state(id)
            }
            .to_owned(),
        )
    })
    .collect::<Vec<_>>();
    let busy = app.busy(ORDERS);
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(ui, "充值订单");
            ui.add_enabled_ui(!busy, |ui| {
                if select(
                    ui,
                    "订单状态",
                    &mut app.groups.payment.status,
                    &options,
                    "全部状态",
                ) {
                    app.groups.payment.order_page = 1;
                    app.invalidate(ORDERS);
                }
                if button(ui, "刷新订单").clicked() {
                    app.invalidate(ORDERS);
                }
            });
        });
        let page = app.groups.payment.order_page;
        let mut params = json!({"page":page,"page_size":ORDER_SIZE});
        if !app.groups.payment.status.is_empty() {
            params["status"] = json!(app.groups.payment.status);
        }
        app.load_with(ORDERS, ORDER_PATH, params);
        feedback(app, ui, ORDERS);
        let data = app.data(ORDERS);
        if data.is_null() {
            return;
        }
        let items = arr(&data["items"]);
        let total = data["total"].as_u64().unwrap_or_default() as usize;
        let pages = data["pages"]
            .as_u64()
            .map(|n| n as usize)
            .unwrap_or_else(|| total.div_ceil(ORDER_SIZE))
            .max(1);
        if page > pages && !busy {
            app.groups.payment.order_page = pages;
            app.invalidate(ORDERS);
            return;
        }
        if items.is_empty() {
            hint(ui, "当前筛选条件下没有订单。");
        }
        app.feedback(ui, ORDER_CANCEL);
        if ui.available_width() >= 840. && !items.is_empty() {
            order_table(app, ui, items);
        } else {
            for order in items {
                let status = s(order, "status");
                ui.push_id(("订单", order["id"].as_i64()), |ui| {
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        let p = palette(ui);
                        chip(
                            ui,
                            state(status),
                            match status {
                                "PENDING" => p.warn,
                                "PAID" | "COMPLETED" => p.good,
                                _ => p.muted,
                            },
                        );
                        ui.label(
                            RichText::new(money(
                                number(&order["pay_amount"]),
                                s(order, "currency"),
                            ))
                            .strong(),
                        );
                        ui.label(method_name(s(order, "payment_type")));
                        hint(ui, &time_label(s(order, "created_at")));
                        if button(
                            ui,
                            if status == "PENDING" {
                                "支付或核验"
                            } else {
                                "查看详情"
                            },
                        )
                        .clicked()
                        {
                            view_order(app, order);
                        }
                    });
                    ui.monospace(s(order, "out_trade_no"));
                });
            }
        }
        if pager(ui, &mut app.groups.payment.order_page, pages, busy) {
            app.invalidate(ORDERS);
        }
    });
}

fn valid_link(raw: &str) -> bool {
    if !raw.split_once("://").is_some_and(|(_, rest)| {
        rest.split(['/', '?', '#'])
            .next()
            .is_some_and(|authority| !authority.is_empty() && !authority.contains(['@', '%']))
    }) {
        return false;
    }
    url::Url::parse(raw).is_ok_and(|url| {
        url.scheme() == "https"
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.port() != Some(0)
    }) && !raw
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
}

fn detail(app: &mut Studio, ui: &mut Ui, order: &Value) {
    let Some(id) = order["order_id"].as_i64().filter(|id| *id > 0) else {
        app.groups.payment.clear_sensitive();
        app.warn("订单编号无效，请刷新订单。");
        return;
    };
    let status = s(order, "status");
    let waiting = status == "PENDING";
    let remaining = DateTime::parse_from_rfc3339(s(order, "expires_at"))
        .ok()
        .map(|v| (v.timestamp() - Utc::now().timestamp()).max(0));
    let expired = remaining == Some(0);
    let trade = s(order, "out_trade_no");
    let busy = app.busy(ORDER_CANCEL) || app.busy(ORDER_VERIFY);
    let mut reading = app.busy(ORDER_GET);
    let mut close = false;
    if waiting && !expired {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        if !busy && !reading && Instant::now() >= app.groups.payment.next_poll {
            app.groups.payment.next_poll = Instant::now() + POLL;
            app.request(ORDER_GET, "GET", &format!("{ORDER_PATH}/{id}"), json!({}));
            reading = true;
        }
    }
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(ui, "充值订单");
            let p = palette(ui);
            chip(ui, state(status), if waiting { p.warn } else { p.accent });
            ui.add_enabled_ui(!busy, |ui| {
                close = button(ui, "返回订单列表").clicked();
            });
        });
        ui.add_space(6.);
        ui.columns(3, |c| {
            metric(
                &mut c[0],
                "实际支付",
                money(number(&order["pay_amount"]), s(order, "currency")),
            );
            metric(
                &mut c[1],
                "充值金额",
                money(number(&order["amount"]), s(order, "currency")),
            );
            metric(&mut c[2], "支付方式", method_name(s(order, "payment_type")));
        });
        ui.horizontal_wrapped(|ui| {
            hint(ui, "订单编号");
            ui.monospace(trade);
            if button(ui, "复制编号").clicked() {
                ui.ctx().copy_text(trade.to_owned());
                app.notice("已复制订单编号。");
            }
        });
        if waiting {
            if let Some(seconds) = remaining {
                if expired {
                    hint(ui, "支付时间已到，请核验订单状态，或返回创建新订单。");
                } else {
                    ui.label(
                        RichText::new(format!(
                            "剩余支付时间  {}:{:02}",
                            seconds / 60,
                            seconds % 60
                        ))
                        .strong()
                        .color(palette(ui).warn),
                    );
                }
            }
            if !expired {
                let code = s(order, "qr_code");
                let link = s(order, "pay_url");
                if !code.is_empty() {
                    let qr = app
                        .groups
                        .payment
                        .qr
                        .get_or_insert_with(|| PaymentCode::new(ui, code));
                    qr.paint(ui);
                }
                if valid_link(link) {
                    ui.horizontal_wrapped(|ui| {
                        if primary(ui, "打开支付页面").clicked() {
                            app.open_url(link);
                        }
                        if button(ui, "复制支付链接").clicked() {
                            ui.ctx().copy_text(link.to_owned());
                            app.notice("已复制支付链接。");
                        }
                    });
                } else if code.is_empty() {
                    hint(ui, "订单暂时没有二维码或有效支付链接。");
                }
            }
            if app.error(ORDER_GET).is_some() {
                hint(ui, "暂时无法读取支付状态，可稍后手动核验。");
            }
            ui.add_enabled_ui(!busy && !reading, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if primary(ui, "我已支付，立即核验").clicked() {
                        app.request(
                            ORDER_VERIFY,
                            "POST",
                            "/api/phuket/payment/orders/verify",
                            json!({"out_trade_no":trade}),
                        );
                    }
                    if danger(ui, "取消订单").clicked() {
                        app.confirm(
                            "确认取消这笔订单？",
                            &format!("订单编号：{trade}"),
                            ORDER_CANCEL,
                            "POST",
                            &format!("{ORDER_PATH}/{id}/cancel"),
                            json!({}),
                            "订单已取消。",
                            &[ORDERS],
                        );
                    }
                });
            });
        } else if matches!(status, "PAID" | "COMPLETED") {
            hint(ui, "已收到支付结果，账户余额以最新查询为准。");
        } else {
            hint(
                ui,
                &format!("订单创建时间：{}", time_label(s(order, "created_at"))),
            );
        }
        if !waiting {
            app.feedback(ui, ORDER_GET);
        }
        app.feedback(ui, ORDER_VERIFY);
        app.feedback(ui, ORDER_CANCEL);
    });
    if close {
        app.groups.payment.clear_sensitive();
        clear(app, &[ORDER_GET, ORDER_VERIFY, ORDER_CANCEL, ORDERS]);
    }
}

pub(super) fn recharge_url(auth: &Value) -> String {
    let path = if auth["backend"] == "newapi" {
        "/wallet"
    } else {
        "/purchase"
    };
    format!("{}{path}", crate::BASE_URL)
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui, auth: &Value) {
    let data = app.data("account");
    let profile = account::profile(auth, &data);
    let newapi = auth["backend"] == "newapi";
    let link = if newapi {
        "打开官网钱包"
    } else {
        "官网充值页"
    };
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(ui, &format!("当前余额  {}", credits(&profile["balance"])));
            if button(ui, "刷新余额").clicked() {
                app.reload("account", ACCOUNT);
            }
            if button(ui, link).clicked() {
                app.open_url(&recharge_url(auth));
            }
        });
        if newapi {
            hint(
                ui,
                "充值、兑换和订单查询请在官网钱包完成。请核对网页上的账号，完成后点击「刷新余额」。",
            );
        }
        feedback(app, ui, "account");
    });
    // 新站不加载旧站结算、兑换或订单，也不轮询之前打开的订单。
    if newapi {
        return;
    }
    if let Some(order) = app.groups.payment.active.clone() {
        detail(app, ui, &order);
        return;
    }
    if ui.available_width() >= 870. {
        ui.columns(2, |cols| {
            checkout(app, &mut cols[0]);
            redeem(app, &mut cols[1]);
        });
    } else {
        checkout(app, ui);
        redeem(app, ui);
    }
    orders(app, ui);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn website_recharge_only_uses_the_fixed_site_and_matching_wallet_path() {
        let auth = json!({
            "backend":"newapi","baseUrl":"https://example.invalid/",
            "account":{"id":7,"username":"demo","balance":5}
        });
        assert_eq!(recharge_url(&auth), "https://ai.pukitcore.com/wallet");
        assert_eq!(
            recharge_url(&json!({})),
            "https://ai.pukitcore.com/purchase"
        );
    }

    #[test]
    fn only_positive_decimal_amounts_and_safe_checkout_links_are_accepted() {
        assert_eq!(amount("50.25"), Some(50.25));
        for invalid in ["0", "-1", "abc", "NaN", "1e3", "1.999", "50.", "0.000"] {
            assert!(amount(invalid).is_none());
        }
        assert!(valid_link("https://pay.example.invalid/order"));
        for link in [
            "http://pay.example.invalid",
            "javascript:test",
            "https:///pay.example.invalid",
            "https://@pay.example.invalid",
            "https://u:p@pay.example.invalid",
            "https://pay.example.invalid/a b",
        ] {
            assert!(!valid_link(link));
        }
    }

    #[test]
    fn late_polls_cannot_revive_a_paid_order_or_cross_orders() {
        let mut payment = Payment::default();
        let pending = json!({"order_id":7,"out_trade_no":"test-7","status":"PENDING","qr_code":"mock","pay_url":"https://pay.example.invalid/"});
        payment.open(pending.clone());
        assert!(!payment.merge(json!({"order_id":8,"out_trade_no":"test-8","status":"PAID"})));
        assert!(!payment.merge(json!({"order_id":7,"out_trade_no":"test-7","status":"PENDING"})));
        assert_eq!(payment.active.as_ref().unwrap()["qr_code"], "mock");
        assert!(payment.merge(json!({"order_id":7,"out_trade_no":"test-7","status":"PAID"})));
        assert!(!payment.merge(pending));
        assert_eq!(payment.active.as_ref().unwrap()["status"], "PAID");
        payment.clear_sensitive();
        assert!(payment.active.is_none() && payment.qr.is_none());
    }
}
