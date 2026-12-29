//! 网站用量只规范白名单读数，不用其他面板推测缺失费用。
use super::*;

#[tokio::test]
async fn dashboard_keeps_reported_zero_and_distinguishes_missing_costs() {
    let f = Fixture::new(|c| match c.path() {
        "/api/v1/usage/dashboard/stats" => Reply::data(json!({
            "today_actual_cost":"0.00", "total_actual_cost":"2.5e-1", "today_cost":0.5,
            "total_cost":"0.8", "total_api_keys":"2", "active_api_keys":"1.00",
            "total_requests":"1.230e2", "today_requests":"5600E-2", "total_tokens":"9007199254740991",
            "today_cache_read_tokens":"0e-50", "total_cache_creation_tokens":null,
            "today_input_tokens":1.5, "total_output_tokens":-1,
            "average_duration_ms":"0.25", "rpm":"2.5", "tpm":1.5, "extra":9
        })),
        "/api/v1/usage/dashboard/trend" => Reply::data(json!({"points":[
            {"date":"2026-01-01","requests":"0","cost":"0.25","actual_cost":"0.000000000001"},
            {"date":"2026-01-02","cost":1,"actual_cost":null}, {"cost":"1.2"}
        ]})),
        "/api/v1/usage/dashboard/models" => Reply::data(json!({"models":[
            {"model":"007","requests":"1.00","input_tokens":10.0,"output_tokens":"00","actual_cost":"0"},
            {"model":"无实扣","cost":"2.50","cache_read_tokens":false}
        ]})),
        "/api/v1/usage" => Reply::data(json!({"items":[{
            "id":"0008","api_key_id":"009","created_at":"2026-01-01","actual_cost":"2e-1",
            "model":"007","cost":3,"duration_ms":"0.125","request_body":"不应返回"
        }]})),
        _ => panic!("面板已有数据，不应补查"),
    }).await;
    f.seed(false, false);
    let result = f.get("/api/phuket/usage").await;
    assert_eq!(f.calls.lock().len(), 4);
    let d = &result["dashboard"];
    assert!(d["keyUsageFallback"].is_null());
    assert_eq!(
        d["stats"],
        json!({
            "today_actual_cost":0, "total_actual_cost":0.25, "today_cost":0.5, "total_cost":0.8,
            "total_api_keys":2, "active_api_keys":1, "total_requests":123, "today_requests":56,
            "total_tokens":9007199254740991u64, "today_cache_read_tokens":0, "total_cache_creation_tokens":null,
            "today_input_tokens":null, "total_output_tokens":null, "average_duration_ms":0.25,"rpm":2.5,"tpm":1.5
        })
    );
    assert_eq!(
        d["trend"],
        json!([
            {"date":"2026-01-01","requests":0,"cost":0.25,"actual_cost":1e-12},
            {"date":"2026-01-02","cost":1,"actual_cost":null}, {"cost":1.2}
        ])
    );
    assert_eq!(
        d["models"],
        json!([
            {"model":"007","requests":1,"input_tokens":10,"output_tokens":0,"actual_cost":0},
            {"model":"无实扣","cost":2.5,"cache_read_tokens":null}
        ])
    );
    assert_eq!(
        d["recentLogs"],
        json!([{
            "id":"0008","api_key_id":"009","created_at":"2026-01-01","actual_cost":0.2,
            "model":"007","duration_ms":0.125
        }])
    );
}

#[tokio::test]
async fn invalid_dashboard_numbers_do_not_become_free_or_trigger_a_fallback() {
    let f = Fixture::new(|c| match c.path() {
        "/api/v1/usage/dashboard/stats" => Reply::data(json!({
            "today_actual_cost":-1,"total_actual_cost":"1e308","total_requests":"1.00000000000000000001",
            "today_tokens":"9007199254740990.99","today_input_tokens":"1e-999","today_output_tokens":9007199254740992u64
        })),
        "/api/v1/usage/dashboard/models" => {
            let cases = json!([null, false, "", "-1", "+1", " 2", "3 ", ".5", "1.", "2点", "NaN", "inf", "1e999", "1e-999", [], {}]);
            let rows: Vec<_> = cases.as_array().unwrap().iter().map(|v| json!({
                "actual_cost":v,"cost":v,"requests":v,"input_tokens":v
            })).collect();
            Reply::data(json!({"models":rows}))
        }
        "/api/v1/usage/dashboard/trend" | "/api/v1/usage" => Reply::data(json!([])),
        _ => panic!("不能因数值非法追加请求"),
    }).await;
    f.seed(false, false);
    let result = f.get("/api/phuket/usage").await;
    assert_eq!(f.calls.lock().len(), 4);
    let d = &result["dashboard"];
    assert!(d["keyUsageFallback"].is_null());
    let stats = d["stats"].as_object().unwrap();
    assert_eq!(stats.len(), 6);
    assert!(stats.values().all(Value::is_null));
    let rows = d["models"].as_array().unwrap();
    assert_eq!(rows.len(), 16);
    assert!(
        rows.iter()
            .all(|row| row.as_object().unwrap().values().all(Value::is_null))
    );
}

#[tokio::test]
async fn fallback_costs_remain_per_key_without_changing_the_key_list() {
    let f = Fixture::new(|c| match c.path() {
        "/api/v1/usage/dashboard/stats" => Reply::raw(503, json!({})),
        "/api/v1/usage/dashboard/trend" | "/api/v1/usage/dashboard/models" | "/api/v1/usage" => {
            Reply::data(json!([]))
        }
        "/api/v1/keys" => {
            assert!(c.uri.query().unwrap().contains("page=1&page_size=100"));
            Reply::data(json!({"items":[{"id":7},{"id":8}],"total":720}))
        }
        "/api/v1/usage/dashboard/api-keys-usage" => {
            assert_eq!(c.method, "POST");
            assert_eq!(c.body, json!({"api_key_ids":[7,8]}));
            Reply::data(json!({"usage":{
                "7":{"today_actual_cost":"0.00","total_actual_cost":"2e-4","extra":1},
                "8":{"today_actual_cost":"-2"}
            }}))
        }
        _ => panic!("不应翻页或发起额外查询"),
    })
    .await;
    f.seed(false, false);
    let result = f.get("/api/phuket/usage").await;
    assert_eq!(f.calls.lock().len(), 6);
    let d = &result["dashboard"];
    assert!(d["stats"].is_null());
    assert_eq!(
        d["keyUsageFallback"],
        json!([
            {"api_key_id":7,"today_actual_cost":0,"total_actual_cost":0.0002},
            {"api_key_id":8,"today_actual_cost":null}
        ])
    );
    let shared = views::key_costs(&json!({"usage":{"7":{"today_actual_cost":"0.00"}}}));
    assert_eq!(shared[0]["today_actual_cost"], "0.00");
}
