//! 真实 egui 导航和消息队列，只在派发边界换成可控的内存回包。
use super::*;

fn start(w: &mut Window) -> u64 {
    w.state.go_tab(Page::Usage, 1);
    w.idle();
    w.state.usage.threads.open = true;
    w.state.put("对话列表", json!({"target":"custom","items":[
        {"ticket":"合成票据","title":"绝不跨页的标题","shortId":"aa123456","updatedAt":1700000000}
    ]}));
    w.press_text("接续对话");
    let mut job = w.state.modal.take().expect("需要先确认").query;
    assert_eq!(job.params["ticket"], "合成票据");
    w.state.data_epoch += 1;
    job.generation = w.state.data_epoch;
    assert!(thread_activity::begin(&mut w.state, &job));
    w.state.cache.insert(
        job.key,
        Cache {
            busy: true,
            generation: job.generation,
            ..Default::default()
        },
    );
    job.generation
}

fn complete(w: &mut Window, generation: u64, done: crate::Result<Value>) {
    let reply = Reply {
        key: "接续对话".into(),
        path: "/api/desktop/accounts/continue".into(),
        generation,
        success: String::new(),
        refresh: vec![],
        done,
    };
    assert!(w.state.tx.send(reply).is_ok());
    w.idle();
}

fn visible(w: &mut Window) -> String {
    texts(&w.idle())
        .into_iter()
        .map(|(s, _)| s)
        .collect::<Vec<_>>()
        .join("\n")
}

fn leave(w: &mut Window) {
    w.press_text("供应商");
    assert_eq!(w.state.page, Page::Providers);
    assert!(!w.state.usage.threads.open);
    for key in ["文字预览", "对话列表", "接续对话"] {
        assert!(w.state.data(key).is_null());
    }
    assert!(w.state.modal.is_none());
}

#[tokio::test]
async fn thread_status_survives_navigation_without_titles_or_duplicate_forks() {
    for size in [vec2(920., 620.), vec2(1140., 760.)] {
        let mut w = Window::open();
        w.size = size;
        let seq = start(&mut w);
        leave(&mut w);
        w.press_text("账号与对话");
        assert_eq!((w.state.page, w.state.tab), (Page::Usage, 1));
        let labels = visible(&mut w);
        assert!(labels.contains("正在处理中") && !labels.contains("绝不跨页"));
        for _ in 0..3 {
            w.press_text("选择对话");
            let job = Studio::query(
                "接续对话",
                "POST",
                "/api/desktop/accounts/continue",
                json!({}),
                "",
                &[],
            );
            assert!(!thread_activity::begin(&mut w.state, &job));
        }
        assert!(w.state.thread_activity.running() && !w.state.usage.threads.open);
        complete(
            &mut w,
            seq,
            Ok(
                json!({"existing":false,"id":"隐藏分支编号","warning":"旧分支已不含所选末轮。合成私文"}),
            ),
        );
        let labels = visible(&mut w);
        assert!(labels.contains("已创建接续分支") && labels.contains("另建分支"));
        for forbidden in [
            "合成票据",
            "绝不跨页",
            "隐藏分支编号",
            "合成私文",
            "复制新对话链接",
            "复制文字",
        ] {
            assert!(!labels.contains(forbidden));
        }
        assert!(w.state.data("接续对话").is_null() && !w.state.thread_activity.running());
        let seq = start(&mut w);
        leave(&mut w);
        complete(
            &mut w,
            seq,
            Err(crate::Error::bad("创建结果未确认。合成私文")),
        );
        w.press_text("账号与对话");
        let text = visible(&mut w);
        assert!(text.contains("不要立即重复创建") && !text.contains("合成私文"));
        let seq = start(&mut w);
        leave(&mut w);
        complete(&mut w, seq, Err(crate::Error::bad("合成的接续失败内容")));
        w.press_text("账号与对话");
        assert!(visible(&mut w).contains("接续失败"));
        let seq = start(&mut w);
        leave(&mut w);
        complete(
            &mut w,
            seq,
            Ok(json!({"existing":true,"id":"合成旧分支","warning":""})),
        );
        w.press_text("账号与对话");
        assert!(visible(&mut w).contains("已找到原先的接续分支"));
        w.state.core.close().await;
    }
}

#[tokio::test]
async fn thread_status_drops_results_after_account_or_route_changes() {
    for changed in ["accounts", "providers", "fast", "status"] {
        let mut w = Window::open();
        let seq = start(&mut w);
        leave(&mut w);
        let next = if changed == "accounts" {
            json!({"official":true, "accounts":[{"id":"qa-new","current":true,"label":"合成账号"}]})
        } else if changed == "fast" {
            json!({"codexContextWindow":200000})
        } else if changed == "status" {
            json!({"takeover":{"codex":true}})
        } else {
            json!([{"appType":"codex","id":"qa-route","model":"qa-new","isCurrent":true}])
        };
        w.state.put(changed, next);
        w.idle();
        assert!(w.state.thread_activity.running());
        complete(
            &mut w,
            seq,
            Ok(json!({"existing":false,"id":"隐藏分支编号","warning":""})),
        );
        w.state.go_tab(Page::Usage, 1);
        let text = visible(&mut w);
        assert!(!text.contains("已创建接续分支") && !text.contains("隐藏分支编号"));
        assert!(w.state.data("接续对话").is_null() && !w.state.thread_activity.running());
        w.state.core.close().await;
    }
}

#[tokio::test]
async fn thread_status_requires_fresh_local_account_before_revealing_receipt() {
    for case in ["同号", "换号", "无登录", "读取失败", "不可用", "身份不明"] {
        let mut w = Window::open();
        let profile = |id: &str| {
            json!({
                "official":true, "signingIn":false,
                "accounts":[{"id":id,"current":true,"label":"合成用户","quota":null}]
            })
        };
        w.state.put("accounts", profile("qa-a"));
        let fork = start(&mut w);
        leave(&mut w);
        // 仅调用实际导航函数；绘制前就接入合成的未完成读取，不派发账号请求。
        w.state.launch.demo = false;
        w.state.go_tab(Page::Usage, 1);
        w.state.launch.demo = true;
        assert!(
            !w.state.cache.contains_key("accounts"),
            "返回时仍持有旧账号"
        );
        w.state.data_epoch += 1;
        let generation = w.state.data_epoch;
        w.state.cache.insert(
            "accounts".into(),
            Cache {
                busy: true,
                generation,
                ..Default::default()
            },
        );
        assert!(w.state.thread_activity.running());
        assert!(visible(&mut w).contains("接续旧对话：正在处理中"));
        complete(
            &mut w,
            fork,
            Ok(json!({"existing":false,"id":"隔离分支","warning":""})),
        );
        assert!(!visible(&mut w).contains("已创建接续分支"));
        assert!(w.state.busy("accounts") && !w.state.thread_activity.running());
        // 之前的读取迟到不能提前解除本次核对。
        let reply = |generation, done| Reply {
            key: "accounts".into(),
            path: "/api/desktop/accounts/list".into(),
            generation,
            done,
            success: String::new(),
            refresh: vec![],
        };
        assert!(
            w.state
                .tx
                .send(reply(generation - 1, Ok(profile("qa-a"))))
                .is_ok()
        );
        assert!(!visible(&mut w).contains("已创建接续分支"));
        assert!(w.state.busy("accounts"));
        let result = match case {
            "同号" => Ok(profile("qa-a")),
            "换号" => Ok(profile("qa-b")),
            "无登录" => Ok(json!({"official":false,"accounts":[]})),
            "不可用" => {
                Ok(json!({"official":true,"accounts":[],"unavailable":"本机账号不可用"}))
            }
            "身份不明" => Ok(json!({"official":true,"accounts":[]})),
            _ => Err(crate::Error::bad("合成读取失败")),
        };
        assert!(w.state.tx.send(reply(generation, result)).is_ok());
        let text = visible(&mut w);
        assert_eq!(text.contains("已创建接续分支"), case == "同号", "{case}");
        assert!(!text.contains("绝不跨页") && !text.contains("隔离分支"));
        if matches!(case, "读取失败" | "不可用" | "身份不明") {
            assert!(!usage::accounts_ready(&w.state));
            w.state.put("accounts", profile("qa-a"));
            assert!(!visible(&mut w).contains("已创建接续分支"));
        }
        for key in ["对话列表", "接续对话", "文字预览", "读取额度", "新增账号"]
        {
            assert!(
                !w.state.cache.contains_key(key),
                "{case} 不应主动发起 {key}"
            );
        }
        w.state.core.close().await;
    }
}
