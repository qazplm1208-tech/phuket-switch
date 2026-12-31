use super::*;
use std::time::{Duration, Instant};

pub(super) mod account;
pub(super) mod catalog;
mod keys;
mod overview;
mod payment;
mod qr;

const AUTH: &str = "/api/phuket/status";
const ACCOUNT: &str = "/api/phuket/account";
const GROUPS: &str = "/api/phuket/groups";
const KEYS: &str = "/api/phuket/keys";
const SUMMARY: &str = "分组.用量概览";
const KEY_PAGE: &str = "分组.密钥列表";
const KEY_CREATE: &str = "分组.新建密钥";
const KEY_CHANGE: &str = "分组.更新密钥";
const KEY_DELETE: &str = "分组.删除密钥";
const PROVIDER: &str = "分组.添加供应商";
const LOGIN: &str = "分组.登录";
const LOGOUT: &str = "分组.退出";
const CHECKOUT: &str = "分组.充值信息";
const ORDERS: &str = "分组.订单列表";
const REDEEM_HISTORY: &str = "分组.兑换记录";
const ORDER_NEW: &str = "分组.创建订单";
const ORDER_GET: &str = "分组.订单详情";
const ORDER_VERIFY: &str = "分组.支付核验";
const ORDER_CANCEL: &str = "分组.取消订单";
const REDEEM: &str = "分组.兑换";

#[derive(Default)]
pub(super) struct State {
    identity: Option<u64>,
    rechecked_auth: bool,
    previous_tab: usize,
    // 概览可由密钥页先加载，跨过午夜后仍按原请求的截止日读取同一份快照。
    summary_end: Option<chrono::NaiveDate>,
    login: account::Login,
    logout_notice: Option<String>,
    catalog: catalog::Catalog,
    keys: keys::Keys,
    binding: Option<catalog::Binding>,
    payment: payment::Payment,
}

impl State {
    // 这些都是页内表单而非 egui 弹层。不能让快捷跳页隐式清空填写内容。
    pub(super) fn protects_draft(&self, tab: usize) -> bool {
        self.binding.is_some()
            || tab == 1 && self.keys.protects_draft()
            || tab == 2 && self.login.open
            || tab == 3 && self.payment.protects_draft()
    }

    /// 切页时清理尚未提交的敏感字段，已提交的操作由异步结果处理。
    pub(super) fn clear_sensitive(&mut self) {
        self.previous_tab = usize::MAX;
        self.login.clear_secrets();
        self.login.clear_identity();
        self.binding = None;
        self.keys.issued = None;
        self.payment.clear_sensitive();
    }
}

/// 供主框架在每帧处理异步消息和托盘事件后、隐藏窗口的提前返回之前调用。
/// 只清理内存，不发请求，不把账号信息、密钥或剪贴板内容写到文件。
pub(super) fn privacy_tick(app: &mut Studio) {
    let hidden = app.hidden || app.quit;
    let visible = !hidden && app.page == Page::Groups;
    if !visible || app.tab != 0 {
        app.groups.catalog.leave_lookup();
    }
    if hidden {
        app.groups.clear_sensitive();
        if app.page == Page::Groups {
            app.groups.previous_tab = app.tab;
        }
        app.providers.clear_sensitive();
        app.proxy.clear_sensitive();
        app.extensions.clear_sensitive();
        app.assistant.clear_sensitive();
        app.lab.clear_sensitive();
        // 即使个别扩展的敏感文本框使用了独立编辑器，隐藏时也不留下可恢复的撤销记录。
        app.ctx
            .data_mut(|d| d.remove_by_type::<egui::text_edit::TextEditState>());
        if app
            .modal
            .as_ref()
            .is_some_and(|dialog| sensitive_confirmation(&dialog.query.path, &dialog.query.params))
        {
            app.modal = None;
        }
    }
    if (hidden || app.page != Page::Lab || app.tab != 0)
        && !app.busy("测速.新建")
        && app.data("测速.新建")["key"].is_string()
    {
        clear(app, &["测速.新建", "keys", KEY_PAGE]);
        app.lab.clear_sensitive();
    }
    // 离开登录页之后到达的两步验证结果不能在通用缓存内等待用户返回。
    if (!visible || app.tab != 2) && !app.busy(LOGIN) && app.data(LOGIN)["tempToken"].is_string() {
        app.invalidate(LOGIN);
        app.groups.login.clear_secrets();
    }
    if (!visible || app.tab != 1)
        && !app.busy(KEY_CREATE)
        && app.data(KEY_CREATE)["key"].is_string()
    {
        app.groups.keys.discard_issued();
        clear(app, &[KEY_CREATE, KEY_PAGE, "keys", SUMMARY]);
        if !hidden {
            app.notice("新密钥已创建。因已离开密钥页，原文已隐藏。");
        }
    }
    if !visible || app.tab != 3 {
        for key in [ORDERS, ORDER_GET, ORDER_NEW, ORDER_VERIFY] {
            if !app.busy(key) && !app.data(key).is_null() {
                app.invalidate(key);
                if matches!(key, ORDER_NEW | ORDER_VERIFY) {
                    app.invalidate("account");
                }
            }
        }
    }
}

fn sensitive_confirmation(path: &str, params: &Value) -> bool {
    if path.starts_with("/api/mcp")
        || matches!(
            path,
            "/api/phuket/login"
                | "/api/phuket/redeem"
                | "/api/desktop/accounts/add"
                | "/api/desktop/accounts/activate"
        )
    {
        return true;
    }
    contains_secret(params)
}

fn contains_secret(params: &Value) -> bool {
    if let Some(values) = params.as_array() {
        return values.iter().any(contains_secret);
    }
    params.as_object().is_some_and(|obj| {
        obj.iter().any(|(k, value)| {
            matches!(
                k.as_str(),
                "apiKey"
                    | "password"
                    | "token"
                    | "access_token"
                    | "refresh_token"
                    | "refreshToken"
                    | "tempToken"
                    | "totpCode"
                    | "headers"
                    | "env"
            ) || contains_secret(value)
        })
    })
}

fn clear(app: &mut Studio, keys: &[&str]) {
    for key in keys {
        app.invalidate(key);
    }
}

fn reset_session(app: &mut Studio) {
    app.groups = State::default();
    clear(
        app,
        &[
            "auth",
            "account",
            "overview",
            "groups",
            "keys",
            SUMMARY,
            KEY_PAGE,
            CHECKOUT,
            ORDERS,
            REDEEM_HISTORY,
            ORDER_GET,
            ORDER_NEW,
            ORDER_VERIFY,
            ORDER_CANCEL,
            REDEEM,
            KEY_CHANGE,
            KEY_DELETE,
            KEY_CREATE,
            PROVIDER,
            LOGIN,
            LOGOUT,
        ],
    );
}

pub(super) fn signed_out(app: &mut Studio, notice: Option<String>) {
    reset_session(app);
    // 退出后留在当前页，不把它识别成一次新的登录跳转。
    if app.page == Page::Groups {
        app.groups.previous_tab = app.tab;
        app.groups.logout_notice = notice;
    }
}

pub(super) fn open_account(app: &mut Studio) {
    let auth = app.data("auth");
    app.go_tab(Page::Groups, 2);
    // 已在账户页时没有页签变化。关闭过登录框后，顶栏仍应能再次打开。
    if auth["authenticated"] != true && !app.groups.login.open && !app.busy(LOGIN) {
        app.groups.login.return_tab = None;
        app.groups.login.open = true;
        app.invalidate(LOGIN);
    }
}

fn finish(app: &mut Studio, key: &str) -> Option<Value> {
    match app.take_result(key)? {
        Ok(v) => {
            app.invalidate(key);
            Some(v)
        }
        Err(_) => None,
    }
}

fn feedback(app: &mut Studio, ui: &mut Ui, key: &str) {
    app.feedback(ui, key);
    if app.error(key).is_some() && !app.busy(key) && button(ui, "重新加载").clicked() {
        app.invalidate(key);
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
}

fn decimal(value: f64, precision: usize) -> String {
    let txt = format!("{value:.precision$}");
    if txt.contains('.') {
        txt.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        txt
    }
}

fn credits(v: &Value) -> String {
    let value = usage::web::account_value(v);
    if value == "—" {
        value
    } else {
        format!("{value} 点")
    }
}

fn metric(ui: &mut Ui, title: &str, value: impl Into<String>) {
    ui.vertical(|ui| {
        hint(ui, title);
        ui.label(
            RichText::new(value.into())
                .strong()
                .size(19.0)
                .color(palette(ui).text),
        );
    });
}

fn value_or<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.is_empty() { fallback } else { text }
}

fn private_input(ui: &mut Ui, data: &mut String, label: &str) -> Response {
    secret(ui, data, label)
}

pub(super) fn protect_editor(response: Response) -> Response {
    // 密码、验证码和密钥不进入文本编辑器的撤销历史。
    if let Some(mut state) = egui::text_edit::TextEditState::load(&response.ctx, response.id) {
        state.clear_undoer();
        state.store(&response.ctx, response.id);
    }
    response
}

fn pager(ui: &mut Ui, current: &mut usize, pages: usize, busy: bool) -> bool {
    let n = pages.max(1);
    if n == 1 && *current <= 1 {
        return false;
    }
    let old = *current;
    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(!busy && *current > 1, |ui| {
            if button(ui, "上一页").clicked() {
                *current -= 1;
            }
        });
        hint(ui, &format!("第 {current} / {n} 页"));
        ui.add_enabled_ui(!busy && *current < n, |ui| {
            if button(ui, "下一页").clicked() {
                *current += 1;
            }
        });
    });
    *current != old
}

pub(super) fn group_blocked(group: &Value, auth: &Value) -> bool {
    if auth["authenticated"] != true {
        return false;
    }
    group["operating_access"]["allowed"] == false
        || (group["is_exclusive"] == true
            && auth["account"]["allowed_groups"]
                .as_array()
                .is_some_and(|allowed| !allowed.contains(&group["id"])))
        || matches!(s(group, "status"), "inactive" | "disabled" | "suspended")
}

pub(super) fn group_supports(group: &Value, app: &str) -> bool {
    arr(&group["supportedAppTypes"]).iter().any(|a| a == app)
}

fn tab_bar(app: &mut Studio, ui: &mut Ui, auth: &Value) -> bool {
    let logged = auth["authenticated"] == true;
    let balance = app.data("account");
    let amount = &account::profile(auth, &balance)["balance"];
    let recharge = format!("{} · 充值", credits(amount));
    let actions_width = if logged {
        let label = ui.painter().layout_no_wrap(
            recharge.clone(),
            FontId::proportional(12.8),
            palette(ui).text,
        );
        (label.size().x + 82.).max(182.)
    } else {
        54.
    };
    let mut clicked = false;
    let names = ["分组广场", "我的密钥", "账户与用量", "余额充值"];
    let actions = |app: &mut Studio, ui: &mut Ui| {
        if icon_button(ui, Icon::Refresh, "刷新账户与分组").clicked() {
            app.groups.catalog.leave_lookup();
            clear(
                app,
                &[
                    "groups",
                    "keys",
                    "account",
                    KEY_PAGE,
                    SUMMARY,
                    CHECKOUT,
                    ORDERS,
                    REDEEM_HISTORY,
                ],
            );
            app.reload("auth", AUTH);
        }
        if logged && button(ui, recharge).clicked() {
            app.go_tab(Page::Groups, 3);
        }
    };
    if ui.available_width() >= (386. + actions_width).max(600.) {
        ui.horizontal_top(|ui| {
            let tabs_width = ui.available_width() - actions_width;
            ui.allocate_ui_with_layout(vec2(tabs_width, 42.), Layout::top_down(Align::Min), |ui| {
                clicked = tabs(ui, &mut app.tab, &names);
            });
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), 38.),
                Layout::right_to_left(Align::Center),
                |ui| actions(app, ui),
            );
        });
    } else {
        clicked = tabs(ui, &mut app.tab, &names);
        ui.horizontal(|ui| right(ui, |ui| actions(app, ui)));
    }
    clicked
}

fn owner(auth: &Value) -> Option<u64> {
    if auth["authenticated"] != true {
        return None;
    }
    use std::hash::{DefaultHasher, Hash, Hasher};
    let account = &auth["account"];
    // 只保留换号检测标记，不在页面状态里复制账号邮箱。
    let mut hasher = DefaultHasher::new();
    let id = crate::cloud::session_owner(auth).unwrap_or_default();
    id.hash(&mut hasher);
    if id <= 0 {
        (s(account, "email"), s(account, "username")).hash(&mut hasher);
    }
    Some(hasher.finish())
}

pub(super) fn show(app: &mut Studio, ui: &mut Ui) {
    privacy_tick(app);
    app.load("auth", AUTH);
    if account::consume(app) {
        return;
    }
    let auth = app.data("auth");
    if app.tab > 3 {
        app.tab = 0;
    }
    let by_tab = tab_bar(app, ui, &auth);
    if auth.is_null() {
        feedback(app, ui, "auth");
        return;
    }
    if app.groups.previous_tab != app.tab {
        app.groups.clear_sensitive();
        if by_tab {
            app.groups.login.return_tab = None;
        }
        if app.tab == 2 && !by_tab && auth["authenticated"] != true {
            app.groups.login.open = true;
        }
        app.groups.previous_tab = app.tab;
    }
    let logged = auth["authenticated"] == true;
    let owner = owner(&auth);
    let cached = app.tab == 0 && app.groups.catalog.cached_only;
    if app.groups.identity != owner {
        if app.groups.identity.is_some() {
            reset_session(app);
            app.groups.catalog.cached_only = cached;
            return;
        }
        app.groups.identity = owner;
    }
    if logged {
        if !cached {
            app.load("account", ACCOUNT);
        }
        // 失效的旧登录可能由后台刷新清除。只在首次出现失败时复核本地状态，避免反复轮询。
        let failed = [
            "account",
            "groups",
            KEY_PAGE,
            SUMMARY,
            CHECKOUT,
            ORDERS,
            KEY_CREATE,
            KEY_DELETE,
            KEY_CHANGE,
            ORDER_NEW,
            ORDER_GET,
            ORDER_CANCEL,
            ORDER_VERIFY,
            REDEEM,
            REDEEM_HISTORY,
            PROVIDER,
        ]
        .iter()
        .any(|key| app.error(key).is_some());
        if !cached && failed && !app.groups.rechecked_auth {
            app.reload("auth", AUTH);
        }
        app.groups.rechecked_auth = failed;
        keys::consume(app);
        if auth["backend"] != "newapi" {
            payment::consume(app);
        }
    }
    if let Some(provider) = finish(app, PROVIDER) {
        app.groups.binding = None;
        if let Some(client) = provider["appType"].as_str().filter(|a| APPS.contains(a)) {
            app.client = client.to_owned();
        }
        app.providers.saved(&provider);
        clear(app, &["providers", "overview", "keys", KEY_PAGE]);
        app.notice("已添加到供应商，当前使用的线路未改变。");
        app.go_tab(Page::Providers, 0);
        return;
    }
    if !cached && (app.tab == 0 || (app.tab == 1 && logged)) {
        app.load("groups", GROUPS);
    }
    if !logged && matches!(app.tab, 1 | 3) {
        account::login_gate(app, ui, &auth);
        return;
    }
    if app.groups.binding.is_some() && matches!(app.tab, 0 | 1) {
        catalog::binding(app, ui, &auth);
        return;
    }
    match app.tab {
        0 => catalog::show(app, ui, &auth),
        1 => keys::show(app, ui, &auth),
        2 => account::show(app, ui, &auth),
        _ => payment::show(app, ui, &auth),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_sensitive_confirmations_are_identified_by_route_or_field() {
        assert!(sensitive_confirmation(
            "/api/phuket/redeem",
            &json!({"code":"mock"})
        ));
        assert!(sensitive_confirmation(
            "/api/assistant/config",
            &json!({"apiKey":"mock"})
        ));
        assert!(sensitive_confirmation(
            "/api/example",
            &json!({"transport":[{"headers":{"test":"x"}}]})
        ));
        assert!(!sensitive_confirmation(
            "/api/phuket/keys/5",
            &json!({"status":"inactive"})
        ));
    }

    #[test]
    fn private_edit_cannot_restore_a_previous_credential() {
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut input = "mock".to_owned();
                let response = ui.add(TextEdit::singleline(&mut input).password(true));
                let mut state = egui::text_edit::TextEditState::load(ctx, response.id).unwrap();
                let mut history = state.undoer();
                let cursor = egui::text::CCursorRange::one(egui::text::CCursor::new(0));
                history.add_undo(&(cursor, "mock-previous".into()));
                let current = (cursor, "mock-current".to_owned());
                assert!(history.has_undo(&current));
                state.set_undoer(history);
                state.store(ctx, response.id);
                let id = protect_editor(response).id;
                let state = egui::text_edit::TextEditState::load(ctx, id).unwrap();
                assert!(!state.undoer().has_undo(&current));
            });
        });
    }
}
