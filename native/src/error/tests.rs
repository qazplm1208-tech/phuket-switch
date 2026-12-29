//! 各用例只在内存中组装检测标记。断言不输出原文。
use super::*;

fn marker() -> String {
    crate::id().replace('-', "")
}

#[test]
fn credentials_in_headers_quotes_and_old_fragments_are_hidden_whole() {
    let value = marker();
    let fields = [
        format!("Authorization: Bearer  {value}"),
        format!("aUThoRIZAtioN:\tbaSic\t{value}=="),
        format!(r#""proxy-authorization":"Bearer {value}""#),
        format!(r#"'Authorization' = "Bearer '{value}'""#),
        format!(r#"\"authorization\": \"Bearer {value}\""#),
        format!("Authorization：Bearer {value}"),
        format!("Basic {value}=="),
        format!("X-API-Key: {value}"),
        format!("X-API-Key: '  {value}'"),
        format!("X-API-Key: <{value}>"),
        format!("[已隐藏] {value}.suffix"),
        format!("?key={value}&format=json"),
        format!("?access_token={value}"),
        format!("?signature={value}"),
        format!("[已隐藏] {value}"),
        format!("[已隐藏]{value}.invalid/path"),
    ];
    for (index, field) in fields.iter().enumerate() {
        let text = format!("HTTP 429；{field}；请求限流，等待 9 秒。");
        let clean = redact(&text);
        assert!(!clean.contains(&value), "字段类别 {index} 仍有残留");
        assert!(clean.contains("[已隐藏]") && clean.contains("429") && clean.contains("等待 9 秒"));
        assert!(redact(&clean) == clean, "字段类别 {index} 重复处理不稳定");
    }
}

#[tokio::test]
async fn errors_hide_addresses_and_paths_before_returning_to_callers() {
    let value = marker();
    for field in [
        format!("https://host.invalid/path/{value}"),
        format!("https://{value}.invalid/route?user={value}"),
        format!(r"https:\/\/{value}.invalid\/test?user={value}"),
        format!("https://user:{value}@{value}.invalid/path"),
        format!("https://host.invalid/path#user={value}"),
        format!("{value}@mail.invalid"),
        format!(r"C:\Users\{value}\file"),
        format!("C:/Users/{value}/file"),
        format!(r#""C:\Program Files\{value}\cache""#),
        format!(r"\\host\share\{value}\file"),
        format!("/home/{value}/data"),
        format!("/Users/{value}/Documents"),
        format!("~/.config/{value}"),
    ] {
        let error = Error::new(429, "LIMIT", format!("已限流：{field}；请等待 9 秒。"));
        assert!(!error.message.contains(&value));
        assert!(!error.to_string().contains(&value));
        assert!(!serde_json::to_string(&error).unwrap().contains(&value));
        let response = error.into_response();
        assert_eq!(response.status(), 429);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(!data.to_string().contains(&value));
        assert!(
            data["error"]["message"]
                .as_str()
                .unwrap()
                .contains("请等待 9 秒")
        );
    }
}

#[test]
fn ordinary_models_prices_routes_and_wait_times_are_unchanged() {
    for message in [
        "HTTP 429 请求过多，9 秒后重试；Retry-After: 9",
        "gpt-6.3-astra / claude-sonnet-4-5 / deepseek-v4.1",
        "vendor/model-name:fast",
        "vendor/users/model-v2",
        "POST /v1/responses；输入 2.00 元/百万，输出 0.05 USD/1M",
        "上下文过长，剩余额度不足。请切换分组。",
        "Basic plan: rate_limit_exceeded",
        "[已隐藏] 429 请求限流，等待 9 秒",
        "[已隐藏] gpt-6.3-astra",
        "[已隐藏] 0.125/USD",
        "[已隐藏] Retry-After: 9",
        "max_output_tokens: 8192",
    ] {
        assert!(redact(message) == message);
        assert!(Error::upstream(message).message == message);
    }
    // 非错误内容中的公开路由仍可用于已有校验及说明。
    assert!(redact("https://example.invalid/v1") == "https://example.invalid/v1");
}
