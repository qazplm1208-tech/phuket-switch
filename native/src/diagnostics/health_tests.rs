//! 合成数据同时走健康统计、范围报告与原报告，不能只修一处展示。
use super::*;
use crate::diagnostics::{
    report,
    tests::{isolated, patch, row},
};

fn sample(change: Value) -> Value {
    patch(
        patch(
            row("同号"),
            json!({"outcome":"completed","attempts":1,"inference":true,"firstTokenMs":20}),
        ),
        change,
    )
}

#[test]
fn a_terminal_conflict_cannot_be_counted_as_a_model_success() {
    let cases = [
        (json!({"statusCode":502}), "502 失败"),
        (json!({"error":"合成错误"}), "200 失败"),
        (json!({"statusCode":200.1}), "— 结果未知"),
        (json!({"outcome":"waiting"}), "200 失败"),
        (json!({"attempts":"1"}), "200 失败"),
        (json!({"attempts":-1}), "200 失败"),
        (
            json!({"streamInterrupted":true,"streaming":false}),
            "200 流中断",
        ),
        (json!({"outcome":"truncated"}), "200 流中断"),
        (json!({"outcome":"incomplete"}), "200 未完成"),
        (
            json!({"attempts":0.0,"statusCode":499,"serviceTier":"priority"}),
            "499 未发送",
        ),
        (
            json!({"outcome":"not_sent","attempts":null,"statusCode":429}),
            "429 未发送",
        ),
        (
            json!({"statusCode":499.0,"streamInterrupted":true}),
            "499 已取消",
        ),
        (json!({"outcome":"cancelled"}), "200 已取消"),
    ];
    for (change, expected) in cases {
        let r = sample(change);
        let g = health(std::slice::from_ref(&r));
        if expected.ends_with("未发送") {
            assert_eq!(g, json!([]));
        } else {
            assert_eq!(g[0]["completed"], 0);
            assert_eq!(g[0]["firstTokenCount"], 0);
            assert_eq!(g[0]["cancelled"], usize::from(expected.ends_with("已取消")));
            assert_eq!(
                g[0]["interrupted"],
                usize::from(expected.ends_with("流中断"))
            );
            assert_eq!(g[0]["cachePairs"], 0);
            assert!(g[0]["cachePct"].is_null());
        }
        let body = report::render(&[r], &Value::Null, &Value::Null);
        assert!(body.contains("成功 0，") && body.contains(expected));
        assert!(!body.contains("合成错误"));
        if expected.ends_with("未发送") {
            assert!(
                body.contains("→ 未发送")
                    && !body.contains("发出 Fast")
                    && !body.contains("限流窗口")
            );
        }
    }
}

#[test]
fn missing_final_status_is_visible_but_not_a_failure_or_a_reading() {
    let mut rows = vec![
        sample(json!({"fileAction":"list"})),
        sample(json!({"attempts":0})),
    ];
    for code in [
        Value::Null,
        json!(0),
        json!(103),
        json!(199),
        json!(-1),
        json!(600),
        json!(200.1),
        json!("200"),
    ] {
        rows.push(sample(
            json!({"statusCode":code,"streaming":true,"cachedTokens":100,"inputTokens":200}),
        ));
    }
    let all = health(&rows);
    let g = &all[0];
    assert_eq!(g["unknown"], 8);
    assert_eq!(g["sampleIndex"], 2);
    for k in [
        "count",
        "completed",
        "cancelled",
        "firstTokenCount",
        "streams",
        "interrupted",
        "cachePairs",
        "cacheReadTokens",
        "cacheInputTokens",
    ] {
        assert_eq!(g[k], 0, "未知记录不应计入 {k}");
    }
    for k in ["successPct", "firstToken", "interruptionPct", "cachePct"] {
        assert!(g[k].is_null(), "没有可信分母时 {k} 应留空");
    }
    let full = report::render(&rows, &Value::Null, &Value::Null);
    assert!(full.contains("成功 0，异常或未完成 0") && full.contains("结果未知 8"));
    assert_eq!(
        full.lines()
            .filter(|l| l.starts_with("| 2026-") && l.contains("结果未知"))
            .count(),
        8
    );
}

#[test]
fn explicit_terminal_evidence_beats_missing_status_and_real_zeroes_are_preserved() {
    let changes = [
        json!({"statusCode":null,"outcome":null,"error":""}),
        json!({"statusCode":200,"latencyMs":0,"firstTokenMs":0,"cachedTokens":0}),
        json!({"statusCode":504}),
        json!({"statusCode":null,"outcome":"failed"}),
        json!({"statusCode":0,"error":"合成原因"}),
        json!({"statusCode":103,"outcome":"cancelled"}),
        json!({"statusCode":null,"streamInterrupted":true}),
        json!({"statusCode":null,"outcome":"incomplete"}),
        json!({"statusCode":null,"attempts":0}),
    ];
    let rows = changes.map(sample);
    let groups = health(&rows);
    let g = &groups[0];
    assert_eq!(g["unknown"], 1);
    assert_eq!(g["count"], 6);
    assert_eq!(g["completed"], 1);
    assert_eq!(g["cancelled"], 1);
    assert_eq!(g["streams"], 6);
    assert_eq!(g["interrupted"], 1);
    assert_eq!(g["firstToken"], 0);
    assert_eq!(g["firstTokenCount"], 1);
    assert_eq!(g["cachePairs"], 1);
    assert_eq!(g["cachePct"], 0.0);
    let full = report::render(&rows, &Value::Null, &Value::Null);
    let selection =
        report::selection(&json!({"scope":"filtered","items":rows,"matched":rows.len()})).unwrap();
    let filtered = selection["report"].as_str().unwrap();
    let cells = |s: &str| {
        s.lines()
            .filter(|l| l.starts_with("| 2026-"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert!(cells(&full) == cells(filtered));
    let body = cells(filtered);
    for (line, label) in body.iter().zip([
        "结果未知",
        "完成",
        "失败",
        "失败",
        "失败",
        "已取消",
        "流中断",
        "未完成",
        "未发送",
    ]) {
        assert!(line.split('|').nth(6).unwrap().contains(label));
    }
    assert_eq!(body.len(), rows.len());
    assert!(body[1].contains("0 / 0"));
    assert!(!full.contains("合成原因"));
}

#[test]
fn missing_legacy_flags_are_not_the_same_as_non_model_rows() {
    for change in [
        json!({"inference":false}),
        json!({"model":"files:upload"}),
        json!({"effectiveModel":"  files:content"}),
        json!({"fileAction":"upload"}),
        json!({"fileAction":false}),
        json!({"inference":"true"}),
        json!({"inference":null,"effectiveModel":null,"model":"  "}),
    ] {
        assert_eq!(health(&[sample(change)]), json!([]));
    }
    let old = sample(
        json!({"inference":null,"model":null,"effectiveModel":"合成模型","attempts":null,
        "statusCode":200.0,"outcome":null,"firstTokenMs":12.0,"cachedTokens":150.0,"inputTokens":200.0}),
    );
    let g = health(&[old]);
    assert_eq!(g[0]["completed"], 1);
    assert_eq!(g[0]["cachePct"], 75.0);
    assert_eq!(g[0]["firstToken"], 12);
}

#[test]
fn only_verified_pairs_contribute_to_the_weighted_denominator() {
    let mut rows = vec![
        sample(json!({"cachedTokens":0,"inputTokens":200,"cacheHitRatePct":99})),
        sample(json!({"inputTokens":300,"cachedTokens":200})),
        sample(json!({"outcome":"failed"})),
    ];
    for invalid in [
        json!({"cachedTokens":null}),
        json!({"cachedTokens":"0"}),
        json!({"inputTokens":0,"cachedTokens":0}),
        json!({"inputTokens":100,"cachedTokens":101}),
        json!({"inputTokens":-1}),
        json!({"cachedTokens":-1}),
        json!({"inputTokens":9007199254740992u64}),
        json!({"cachedTokens":0.1}),
    ] {
        let row = sample(invalid);
        let g = health(std::slice::from_ref(&row));
        assert_eq!(g[0]["cachePairs"], 0);
        assert_eq!(g[0]["cacheInputTokens"], 0);
        assert_eq!(g[0]["cacheReadTokens"], 0);
        assert!(g[0]["cachePct"].is_null());
        rows.push(row);
    }
    let g = health(&rows[..1]);
    assert_eq!(g[0]["cachePct"], 0.0);
    assert_eq!(g[0]["cachePairs"], 1);
    let g = health(&rows);
    assert_eq!(g[0]["cachePairs"], 2);
    assert_eq!(g[0]["cacheInputTokens"], 500);
    assert_eq!(g[0]["cacheReadTokens"], 200);
    assert_eq!(g[0]["cachePct"], 40.0);
}

#[test]
fn exact_large_sums_distinguish_nearly_full_from_full_and_nearly_empty_from_zero() {
    let max = 9007199254740991u64;
    let full = sample(json!({"inputTokens":max,"cachedTokens":max}));
    let mut rows = vec![full; 4];
    assert_eq!(health(&rows)[0]["cachePct"], 100.0);
    rows[0]["cachedTokens"] = json!(max - 1);
    let g = health(&rows);
    assert_eq!(g[0]["cacheInputTokens"], (4 * max).to_string());
    assert_eq!(g[0]["cacheReadTokens"], (4 * max - 1).to_string());
    assert_eq!(g[0]["cachePairs"], 4);
    let rate = g[0]["cachePct"].as_f64().unwrap();
    assert!(rate > 99.99 && rate < 100.0);
    let g = health(&[sample(json!({"inputTokens":max,"cachedTokens":1}))]);
    let rate = g[0]["cachePct"].as_f64().unwrap();
    assert!(rate > 0.0 && rate < 0.01);
}

#[test]
fn same_labels_do_not_merge_or_expose_channel_ids() {
    let mut rows = vec![];
    for (i, group) in [Some(76543210), Some(76543211), None, None]
        .into_iter()
        .enumerate()
    {
        rows.push(sample(
            json!({"phuketGroupId":group,"providerId":format!("内部编号{i}"),
             "providerName":"同名","phuketGroupName":"同名"}),
        ));
    }
    rows.push(rows[1].clone());
    let g = health(&rows);
    let all = g.as_array().unwrap();
    assert_eq!(all.len(), 4);
    assert_eq!(all[0]["count"], 2);
    assert_eq!(all.iter().filter(|v| v["grouped"] == true).count(), 2);
    assert_eq!(
        all.iter()
            .map(|v| v["key"].as_str().unwrap())
            .collect::<HashSet<_>>()
            .len(),
        4
    );
    let dump = g.to_string();
    assert!(!dump.contains("内部编号") && !dump.contains("7654321"));
    let hidden = health(&[
        sample(json!({"phuketGroupId":null,"providerId":"隐私代号","providerName":"前缀隐私代号"})),
        sample(json!({"phuketGroupId":76543210,"phuketGroupName":"分组 76543210"})),
        sample(json!({"phuketGroupId":76543211,"phuketGroupName":"test@example.invalid"})),
    ])
    .to_string();
    assert!(!hidden.contains("隐私代号") && !hidden.contains("7654321") && !hidden.contains('@'));
}

#[test]
fn sample_index_tracks_the_first_eligible_row_in_each_snapshot_not_the_sorted_position() {
    let make = |id: Option<u64>, extra: Value| {
        patch(
            sample(json!({"providerName":"同名","phuketGroupName":"同名",
            "providerId":"独立通道","phuketGroupId":id})),
            extra,
        )
    };
    let a = make(Some(81427), json!({}));
    let b = make(Some(91538), json!({}));
    let p = make(None, json!({}));
    let before = vec![
        make(Some(81427), json!({"fileAction":"upload"})),
        make(Some(91538), json!({"attempts":0})),
        make(Some(91538), json!({"outcome":"cancelled"})),
        a.clone(),
        p.clone(),
        a.clone(),
        b.clone(),
        p.clone(),
    ];
    // 取消只单列，但已属于该通道；排序比较的是实际计入成功率的请求数。
    let old = health(&before);
    let indices = |g: &Value| {
        g.as_array()
            .unwrap()
            .iter()
            .map(|item| item["sampleIndex"].as_u64().unwrap() as usize)
            .collect::<Vec<_>>()
    };
    assert_eq!(indices(&old), [3, 4, 2]);
    assert_eq!(old[2]["cancelled"], 1);
    assert_eq!(old[2]["count"], 1);
    // 在旧快照中取得真实身份。刷新后原来的下标 3 已经指向另一组。
    let identity = |r: &Value| {
        let group = r["phuketGroupId"].as_u64();
        (
            group,
            group.is_none().then(|| s(r, "providerId").to_owned()),
        )
    };
    let saved = identity(&before[indices(&old)[0]]);
    let after = vec![
        make(None, json!({"inference":false})),
        patch(a, json!({"providerId":"另一供应商"})),
        p,
        b.clone(),
        b.clone(),
        b,
    ];
    let new = health(&after);
    assert_eq!(indices(&new), [3, 1, 2]);
    assert_ne!(identity(&after[3]), saved);
    assert_eq!(identity(&after[indices(&new)[1]]), saved);
    assert_eq!(old[0]["name"], new[0]["name"]);
    assert_eq!(old[0]["name"], new[1]["name"]);
    assert_ne!(old[0]["key"], new[1]["key"]);
    // 同一个显示代号在新快照中甚至可能被另一个同名通道复用。
    assert_eq!(old[2]["key"], new[1]["key"]);
    for group in new.as_array().unwrap() {
        assert!(group.get("providerId").is_none() && group.get("phuketGroupId").is_none());
    }
}

#[tokio::test]
async fn persisted_mixed_rows_keep_scope_and_model_totals_separate() {
    let (_temp, core) = isolated();
    for (i, change) in [
        json!({}),
        json!({"fileAction":"upload"}),
        json!({"model":"files:list","statusCode":503}),
        json!({"statusCode":502}),
        json!({"outcome":"duplicate","statusCode":409}),
        json!({"attempts":0}),
        json!({"statusCode":499}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut r = sample(change);
        r["id"] = json!(format!("合成-{i}"));
        core.db.add_log(&r, None).unwrap();
    }
    let rows = core.db.logs(None, 100).unwrap();
    let g = core
        .call("GET", "/api/desktop/health", json!({}))
        .await
        .unwrap();
    assert_eq!(g[0]["sampleIndex"], 0);
    assert_eq!(g[0]["count"], 2);
    assert_eq!(g[0]["completed"], 1);
    assert_eq!(g[0]["cancelled"], 1);
    assert_eq!(g[0]["cachePairs"], 1);
    assert_eq!(g[0]["cacheReadTokens"], 900);
    let report = core
        .call("GET", "/api/desktop/report", json!({}))
        .await
        .unwrap();
    let text = report.as_str().unwrap();
    assert!(text.contains("共 7 条") && text.contains("成功 1，异常或未完成 1，取消 1，未发送 2"));
    assert!(text.contains("非模型或未识别 2 条"));
    let selected = core
        .call(
            "GET",
            "/api/desktop/report/selection",
            json!({"scope":"filtered","matched":7,"items":rows["items"]}),
        )
        .await
        .unwrap();
    assert_eq!(selected.as_object().unwrap().len(), 5);
    assert_eq!(selected["included"], 7);
    let pick = selected["report"].as_str().unwrap();
    assert!(pick.contains("当前匹配") && !pick.contains("## 最近网络检测"));
    let records = |s: &str| {
        s.lines()
            .filter(|l| l.starts_with("| 2026-"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let all = records(text);
    assert!(all == records(pick));
    assert!(
        all.iter()
            .any(|v| v.contains("（文件）") && v.contains("200 完成"))
    );
    assert!(
        all.iter()
            .any(|v| v.contains("（文件）") && v.contains("503 失败"))
    );
    core.close().await;
}
