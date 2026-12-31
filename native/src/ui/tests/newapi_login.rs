//! 登录页只使用原生窗口事件、内存回执和隔离账号，不访问实际站点。
use super::*;

fn small_account() -> Window {
    let mut window = Window::open();
    window.size = vec2(920., 620.);
    window.density = Some(1.5);
    window.state.go_tab(Page::Groups, 2);
    window
        .state
        .put("auth", json!({"authenticated":false,"backend":"newapi"}));
    window.idle();
    window.idle();
    window
}

fn modal_open(w: &mut Window) -> bool {
    texts(&w.idle()).iter().any(|(t, _)| t == "密码登录")
}

#[tokio::test]
async fn header_can_reopen_then_close_on_the_same_account_page() {
    let mut w = small_account();
    assert!(modal_open(&mut w));
    w.press_text("关闭");
    assert!(!modal_open(&mut w));
    groups::open_account(&mut w.state);
    assert!(modal_open(&mut w));
    w.press_text("取消");
    assert!(!modal_open(&mut w));
    assert!(w.state.core.db.get("phuketSession").unwrap().is_null());
    w.state.core.close().await;
}

#[tokio::test]
async fn logout_without_server_ack_is_inline_and_never_reopens_a_modal() {
    let mut w = small_account();
    w.press_text("关闭");
    let key = "分组.退出";
    for field in [
        key,
        "分组.密钥列表",
        "分组.用量概览",
        "分组.订单列表",
        "分组.新建密钥",
    ] {
        w.state.put(field, json!({"name":"已离开的账号"}));
    }
    let generation = w.state.cache[key].generation;
    w.state
        .tx
        .send(Reply {
            key: key.into(),
            path: "/api/phuket/logout".into(),
            generation,
            done: Err(crate::Error::new(
                502,
                "LOGOUT_LOCAL_ONLY",
                "本机已退出，网站未确认。",
            )),
            success: "已退出 PhuketAI。".into(),
            refresh: vec![],
        })
        .unwrap();
    w.state.drain();
    assert!(w.state.message.is_none());
    assert!(!modal_open(&mut w));
    assert!(
        texts(&w.idle())
            .iter()
            .any(|(s, _)| s.contains("本机已退出"))
    );
    for field in [
        "分组.密钥列表",
        "分组.用量概览",
        "分组.订单列表",
        "分组.新建密钥",
    ] {
        assert!(w.state.data(field).is_null());
    }
    groups::open_account(&mut w.state);
    assert!(modal_open(&mut w));
    w.press_text("取消");
    assert!(!modal_open(&mut w));
    w.state.core.close().await;
}

#[tokio::test]
async fn success_does_not_put_a_toast_over_the_account_actions() {
    let mut w = small_account();
    let key = "分组.登录";
    w.state.put(
        key,
        json!({"authenticated":true,"backend":"newapi","account":{"id":27}}),
    );
    w.state.cache.get_mut(key).unwrap().received = true;
    w.idle();
    assert!(w.state.message.is_none());
    assert!(!modal_open(&mut w));
    assert!(w.state.data(key).is_null());
    w.state.core.close().await;
}
