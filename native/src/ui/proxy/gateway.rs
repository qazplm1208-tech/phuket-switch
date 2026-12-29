//! 只解释本机模型请求的 502，不改变终态、重试和计费。与报告按同一组末次尝试证据核对。
use super::*;

const UNKNOWN: &str = "网关或响应异常，无法确认上游状态。";

pub(super) fn message(row: &Value) -> Option<&'static str> {
    if usage::counter(&row["statusCode"]) != Some(502) || !usage::model_request(row) {
        return None;
    }
    let outcome = usage::outcome(row);
    if !matches!(
        outcome,
        usage::Outcome::Failed | usage::Outcome::Interrupted
    ) {
        return None;
    }
    Some(evidence(row, outcome).unwrap_or(UNKNOWN))
}

fn evidence(row: &Value, outcome: usage::Outcome) -> Option<&'static str> {
    let attempts = row["attempts"].as_u64()?;
    if row["statusCode"].as_u64() != Some(502)
        || !(1..1_000_000_000).contains(&attempts)
        || ["streaming", "streamInterrupted"]
            .iter()
            .any(|&k| row.get(k).is_some_and(|v| !v.is_boolean()))
        || row["streamInterrupted"] == true && row["streaming"] != true
        || row
            .get("retryBlocked")
            .is_some_and(|v| !matches!(v.as_str(), Some("result" | "uncertain")))
    {
        return None;
    }
    let http = match (s(row, "transport"), s(row, "upstreamTransport")) {
        ("http" | "websocket", "http") => true,
        ("websocket", "websocket") => false,
        _ => return None,
    };
    // 字段缺省与空值、错误类型不同。原生 WS 没有本次 HTTP 响应状态。
    let stage = match row.get("failureStage") {
        Some(stage) => Some(stage.as_str()?),
        None => None,
    };
    let status = match row.get("upstreamStatus") {
        Some(status) if http => Some(status.as_u64()?),
        Some(_) => return None,
        None => None,
    };
    let failed = outcome == usage::Outcome::Failed && row["outcome"] == "failed";
    let interrupted = outcome == usage::Outcome::Interrupted
        && matches!(row["outcome"].as_str(), Some("truncated" | "failed"));
    match (stage, status) {
        (Some("before_headers"), None) if http && failed && row["retryBlocked"] != "result" => {
            // 多次尝试时，首字或用量可能来自前一次，不能当成本次已送达的凭据。
            if attempts == 1
                && (!row["firstTokenMs"].is_null()
                    || !row["ttftMs"].is_null()
                    || ["inputTokens", "outputTokens", "totalTokens", "cachedTokens"]
                        .iter()
                        .any(|&k| !row[k].is_null() && row[k].as_u64() != Some(0)))
            {
                return None;
            }
            Some("本机 502：未取到响应头，送达未知。")
        }
        (Some("upstream_status"), Some(502)) if failed => Some("上游返回 HTTP 502。"),
        (Some("stream_interrupted"), None | Some(200..=203 | 206..=299))
            if interrupted
                && row["streamInterrupted"] == true
                && row["retryBlocked"] != "uncertain" =>
        {
            Some("本机 502：收到部分输出后中断。")
        }
        (None, Some(200)) if failed || interrupted => Some("本机 502：上游 HTTP 200，响应异常。"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(extra: Value) -> Value {
        let mut row = json!({
            "model":"示例","transport":"http","upstreamTransport":"http","attempts":1,
            "statusCode":502,"outcome":"failed","error":"伪造上游返回 HTTP 502",
            "retryEvents":[{"status":502}],"body":{"failureStage":"upstream_status","upstreamStatus":502}
        });
        row.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        row
    }

    #[test]
    fn only_last_attempt_evidence_explains_a_gateway_failure() {
        for (extra, clue) in [
            (json!({"failureStage":"before_headers"}), "送达未知"),
            (
                json!({"failureStage":"before_headers","attempts":2,"firstTokenMs":4}),
                "送达未知",
            ),
            (
                json!({"failureStage":"upstream_status","upstreamStatus":502}),
                "上游返回 HTTP 502",
            ),
            (
                json!({"streaming":true,"streamInterrupted":true,"outcome":"truncated",
                "upstreamStatus":200,"failureStage":"stream_interrupted"}),
                "部分输出后中断",
            ),
            (
                json!({"streaming":true,"streamInterrupted":true,"failureStage":"stream_interrupted",
                "transport":"websocket","upstreamTransport":"websocket"}),
                "部分输出后中断",
            ),
            (json!({"upstreamStatus":200}), "上游 HTTP 200，响应异常"),
            (
                json!({"upstreamStatus":200,"streaming":true,"streamInterrupted":true,
                "outcome":"truncated"}),
                "上游 HTTP 200，响应异常",
            ),
        ] {
            let text = message(&row(extra)).unwrap();
            assert!(text.contains(clue) && !text.contains("伪造"));
        }
        for extra in [
            json!({}),
            json!({"failureStage":"before_headers","upstreamStatus":null}),
            json!({"failureStage":"before_headers","outputTokens":1}),
            json!({"failureStage":"before_headers","retryBlocked":"result"}),
            json!({"failureStage":"upstream_status","upstreamStatus":"502"}),
            json!({"failureStage":"upstream_status","upstreamStatus":502.0}),
            json!({"failureStage":"upstream_status","upstreamStatus":200}),
            json!({"failureStage":"stream_interrupted","upstreamStatus":200}),
            json!({"failureStage":"stream_interrupted","streaming":true,"streamInterrupted":true,
                "upstreamStatus":502}),
            json!({"failureStage":"任意后缀","upstreamStatus":200}),
            json!({"failureStage":null,"upstreamStatus":200}),
            json!({"upstreamStatus":502}),
            json!({"upstreamStatus":200,"attempts":"1"}),
            json!({"upstreamStatus":200,"transport":"websocket","upstreamTransport":"websocket"}),
        ] {
            assert_eq!(message(&row(extra)), Some(UNKNOWN));
        }
        for extra in [
            json!({"statusCode":429}),
            json!({"statusCode":200}),
            json!({"attempts":0}),
            json!({"outcome":"cancelled"}),
            json!({"inference":false}),
            json!({"fileAction":"upload"}),
        ] {
            assert!(message(&row(extra)).is_none());
        }
    }
}
