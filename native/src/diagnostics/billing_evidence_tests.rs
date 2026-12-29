//! 只使用合成日志与合成账单，核对入选、金额以及同一笔在行与会话里的归属。
use super::super::{
    conversation_costs,
    tests::{patch, row},
};
use super::{
    Index, count, page_total,
    tests::{bill, reconcile},
};
use serde_json::{Value, json};
use std::collections::HashMap;

#[test]
fn unsent_and_non_model_rows_never_compete_for_a_receipt() {
    let valid = patch(row("实发"), json!({"inference":true,"attempts":1}));
    for change in [
        json!({"attempts":0.0}),
        json!({"attempts":"0"}),
        json!({"attempts":-1}),
        json!({"attempts":1.5}),
        json!({"attempts":true}),
        json!({"outcome":"not_sent","attempts":null}),
        json!({"outcome":"not_sent","attempts":1}),
        json!({"fileAction":"download","inference":true}),
        json!({"fileAction":"upload"}),
        json!({"model":"files:content"}),
        json!({"inference":false}),
    ] {
        let bad = patch(row("排除"), change);
        assert_eq!(
            reconcile(std::slice::from_ref(&bad), &[bill()])["eligible"],
            json!([])
        );
        let logs = [bad, valid.clone()];
        let result = reconcile(&logs, &[bill()]);
        assert_eq!(result["eligible"], json!(["实发"]));
        assert_eq!(result["ambiguous"], json!([]));
        assert_eq!(result["items"][0]["logId"], "实发");
        assert_eq!(conversation_costs(&logs, &result)["actual"], 0.001);
    }
}

#[test]
fn unique_charge_survives_cancellation_interruption_failure_and_legacy_records() {
    for change in [
        json!({"attempts":1.0}),
        json!({"attempts":"1"}),
        json!({"outcome":"cancelled","statusCode":499,"attempts":1}),
        json!({"outcome":"failed","statusCode":502}),
        json!({"streamInterrupted":true}),
        json!({"outcome":"incomplete"}),
        json!({"statusCode":null}),
        json!({"attempts":null}),
    ] {
        let logs = [patch(row("实发"), change)];
        let result = reconcile(&logs, &[bill(), bill()]);
        assert_eq!(result["items"].as_array().unwrap().len(), 1);
        assert_eq!(result["items"][0]["actualCost"], 0.001);
        assert_eq!(conversation_costs(&logs, &result)["matched"], 1);
    }
    let logs = [
        patch(row("旧版"), json!({"phuketGroupId":null})),
        patch(row("新版"), json!({"phuketGroupId":null,"attempts":1})),
        patch(
            row("无来源"),
            json!({"phuketGroupId":null,"providerId":"","providerName":"供应商甲"}),
        ),
    ];
    let mut index = Index::new(&logs, &HashMap::from([("供应商甲", 37)]));
    index.observe(&bill());
    assert_eq!(index.finish(false)["eligible"], json!(["旧版"]));
}

#[test]
fn counts_are_exact_before_matching_and_do_not_change_pagination() {
    for (text, expected) in [
        ("7.5e1", 75),
        ("7500E-2", 75),
        ("0.0750e3", 75),
        ("00075.000", 75),
        ("0.00e-9999", 0),
        ("9007199254740991", 9_007_199_254_740_991),
    ] {
        assert_eq!(count(&json!(text)), Some(expected));
    }
    for text in [
        "75.0000000000000001",
        "37.000000000000001",
        "9007199254740990.99",
        "9007199254740992",
        "1e-500",
        "1e2147483647",
        "1e-2147483648",
        "1e9999999999999",
    ] {
        assert_eq!(count(&json!(text)), None);
    }
    assert_eq!(count(&Value::String("0".repeat(100_000))), None);
    assert_eq!(count(&json!(0.0)), Some(0));
    assert_eq!(page_total(&json!("1.0000000000000001")), Some(1));
    for change in [
        json!({"phuketGroupId":"37.000000000000001"}),
        json!({"outputTokens":"11.0000000000000001"}),
        json!({"cachedTokens":"900.00000000000001"}),
    ] {
        assert_eq!(
            reconcile(&[patch(row("甲"), change)], &[bill()])["eligible"],
            json!([])
        );
    }
    for change in [
        json!({"input_tokens":"75.0000000000000001"}),
        json!({"cache_creation_tokens":"25.0000000000000001"}),
        json!({"group_id":"37.000000000000001"}),
    ] {
        assert_eq!(
            reconcile(&[row("甲")], &[patch(bill(), change)])["items"],
            json!([])
        );
    }
    let receipt = patch(
        bill(),
        json!({"input_tokens":"7.5e1","group_id":"3.700e1","actual_cost":"1e-3"}),
    );
    assert_eq!(
        reconcile(&[row("甲")], &[receipt])["items"][0]["actualCost"],
        0.001
    );
}

#[test]
fn actual_cost_requires_a_reliable_display_unit_including_true_zero() {
    let logs = [row("甲")];
    for raw in [
        json!("1e-500"),
        json!("1e300"),
        json!(90071993),
        json!("1e-12"),
        json!("90071992.54740990"),
        json!("0.000000004999999999999999999"),
        json!(false),
    ] {
        let result = reconcile(&logs, &[patch(bill(), json!({"actual_cost":raw}))]);
        assert_eq!(result["items"], json!([]));
        let summary = conversation_costs(&logs, &result);
        assert!(summary["actual"].is_null());
        assert_eq!(summary["pending"], 1);
    }
    for (raw, expected) in [
        (json!("0.0e-5"), 0.0),
        (json!(0.0), 0.0),
        (json!("5e-9"), 1e-8),
        (json!("1e-8"), 1e-8),
    ] {
        let result = reconcile(&logs, &[patch(bill(), json!({"actual_cost":raw}))]);
        assert_eq!(conversation_costs(&logs, &result)["actual"], expected);
    }
}

#[test]
fn rounded_cache_components_must_fit_the_verified_receipt() {
    let logs = [row("甲")];
    let tiny = patch(
        bill(),
        json!({"actual_cost":1e-8,"input_cost":0,"output_cost":0,
        "cache_read_cost":1e-8,"cache_creation_cost":0,"rate_multiplier":1}),
    );
    for change in [
        json!({"cache_read_cost":2e-8}),
        json!({"output_cost":1e-8}),
        json!({"cache_creation_cost":1e-8}),
        json!({"rate_multiplier":0.5,"cache_creation_cost":1e-8}),
    ] {
        let result = reconcile(&logs, &[patch(tiny.clone(), change)]);
        let item = &result["items"][0];
        assert_eq!(item["actualCost"], 1e-8);
        assert!(item.get("cacheReadCost").is_none() && item.get("cacheWriteCost").is_none());
        let summary = conversation_costs(&logs, &result);
        assert_eq!(summary["actual"], 1e-8);
        assert!(summary["read"].is_null() && summary["write"].is_null());
    }
    for (receipt, read) in [
        (tiny, 1e-8),
        (bill(), 0.0006),
        (patch(bill(), json!({"actual_cost":0.002})), 0.0012),
        (
            patch(bill(), json!({"rate_multiplier":0,"actual_cost":0})),
            0.0,
        ),
    ] {
        let result = reconcile(&logs, &[receipt]);
        assert_eq!(result["items"][0]["cacheReadCost"].as_f64(), Some(read));
    }
    let zero = [patch(row("甲"), json!({"cachedTokens":0}))];
    let no_cache = patch(
        bill(),
        json!({"input_tokens":1000,"cache_read_tokens":0,"cache_creation_tokens":0,
        "cache_read_cost":null,"cache_creation_cost":null}),
    );
    let ok = reconcile(&zero, std::slice::from_ref(&no_cache));
    assert_eq!(ok["items"][0]["cacheReadCost"], 0);
    let bad = reconcile(
        &zero,
        &[patch(no_cache, json!({"cache_read_cost":"1e-500"}))],
    );
    assert!(bad["items"][0].get("cacheReadCost").is_none());
    assert_eq!(bad["items"][0]["actualCost"], 0.001);
}

#[test]
fn one_log_id_is_never_billed_twice_or_given_to_a_conflicting_dialogue() {
    let real = row("同号");
    let result = reconcile(std::slice::from_ref(&real), &[bill()]);
    let hidden = patch(
        real.clone(),
        json!({"outcome":"not_sent","conversationTag":"错误归属"}),
    );
    let rows = [hidden, real.clone(), real.clone()];
    let summary = conversation_costs(&rows, &result);
    assert_eq!(summary["matched"], 1);
    assert_eq!(summary["actual"], 0.001);
    assert_eq!(summary["groups"].as_array().unwrap().len(), 1);
    assert_eq!(summary["groups"][0]["tag"], real["conversationTag"]);
    let different = patch(
        real.clone(),
        json!({"outputTokens":22,"conversationTag":"另一轮"}),
    );
    let conflict = reconcile(&[real.clone(), different], &[bill()]);
    assert_eq!(conflict["items"], json!([]));
    assert_eq!(conflict["ambiguous"], json!(["同号"]));
    for change in [
        json!({"ambiguous":["同号"]}),
        json!({"items":[result["items"][0],result["items"][0]]}),
    ] {
        let costs = conversation_costs(&rows, &patch(result.clone(), change));
        assert_eq!(costs["matched"], 0);
        assert_eq!(costs["uncertain"], 1);
        assert_eq!(costs["pending"], 1);
    }
}

#[test]
fn costs_are_summed_in_display_units_without_rounding_an_already_rounded_part_again() {
    fn calculate(fees: &[f64]) -> (Value, Value) {
        let mut local = Vec::new();
        let mut receipts = Vec::new();
        for (i, fee) in fees.iter().enumerate() {
            local.push(patch(row(&i.to_string()), json!({"outputTokens":10+i})));
            receipts.push(patch(
                bill(),
                json!({
                    "id":i+1,"output_tokens":10+i,"actual_cost":fee,"rate_multiplier":1,
                    "input_cost":0,"output_cost":0,"cache_read_cost":fee,"cache_creation_cost":0
                }),
            ));
        }
        let result = reconcile(&local, &receipts);
        assert_eq!(result["items"].as_array().unwrap().len(), fees.len());
        let summary = conversation_costs(&local, &result);
        (result, summary)
    }

    // 这些大额的原始浮点能显示正确，先取整再除以 1e8 则会被页面多算一单位。
    for n in [36_885_897.776_094_176, 41_143_834.900_598_615] {
        let (result, summary) = calculate(&[n]);
        let item = &result["items"][0];
        let to_units = |v: &Value| (v.as_f64().unwrap() * 1e8).round() as u64;
        assert_eq!(
            to_units(&item["cacheReadCost"]),
            to_units(&item["actualCost"])
        );
        assert_eq!(to_units(&summary["read"]), to_units(&item["actualCost"]));
        assert_eq!(to_units(&summary["actual"]), to_units(&item["actualCost"]));
    }
    let small = calculate(&[5e-9, 5e-9, 5e-9]).1;
    assert_eq!(small["actual"], 3e-8);
    // 每笔均可靠，合计却不一定可用现有 JSON 数字精确表达。不能少算一单位。
    let hidden = calculate(&[45_035_997.0, 45_035_997.0, 1e-8]).1;
    assert_eq!(hidden["matched"], 3);
    assert!(hidden["actual"].is_null() && hidden["read"].is_null() && hidden["write"].is_null());
    let exact = calculate(&[45_035_997.0, 45_035_997.0, 1e-8, 1e-8]).1;
    assert_eq!(
        (exact["actual"].as_f64().unwrap() * 1e8).round() as u64,
        9_007_199_400_000_002
    );
}
