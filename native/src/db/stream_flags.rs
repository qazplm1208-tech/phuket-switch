//! 写入和读取（含旧库、退出暂存恢复）都只接受相容的 502 正向布尔证据。
use serde_json::Value;

const FLAGS: [&str; 5] = [
    "observedOutput",
    "observedToolRequest",
    "observedUsage",
    "transportInterrupted",
    "terminalBeforeDisconnect",
];

fn allowed(row: &Value) -> [bool; 5] {
    let [output, tool, usage, cut, terminal] = FLAGS.map(|key| row[key] == true);
    let interrupted = row["streamInterrupted"] == true;
    let stage = row.get("failureStage");
    let truncated = row["outcome"] == "truncated" && interrupted;
    let failed = row["outcome"] == "failed";
    let lane = match (row["transport"].as_str(), row["upstreamTransport"].as_str()) {
        (Some("http" | "websocket"), Some("http")) => {
            matches!(row["upstreamStatus"].as_u64(), Some(200..=203 | 206..=299))
        }
        (Some("websocket"), Some("websocket")) => row.get("upstreamStatus").is_none(),
        _ => false,
    };
    if !lane
        || row["statusCode"].as_u64() != Some(502)
        || row["inference"] != true
        || row["streaming"] != true
        || !matches!(row["attempts"].as_u64(), Some(1..=999_999_999))
        || !row["fileAction"].is_null()
        || ["model", "effectiveModel"]
            .iter()
            .any(|&key| row[key].as_str().is_some_and(|v| v.starts_with("files:")))
        || !failed && !truncated
        || row
            .get("streamInterrupted")
            .is_some_and(|v| !v.is_boolean())
        || match stage {
            Some(v) => v != "stream_interrupted" || !interrupted,
            None => !truncated && !cut,
        }
    {
        return [false; 5];
    }
    [
        output,
        tool,
        usage,
        cut,
        terminal && cut && failed && !interrupted && stage.is_none(),
    ]
}

pub(super) fn append(src: &Value, target: &mut Value) {
    if src["statusCode"] != 502 || !FLAGS.iter().any(|&k| src.get(k).is_some()) {
        return;
    }
    for (k, yes) in FLAGS.into_iter().zip(allowed(src)) {
        if yes {
            target[k] = Value::Bool(true);
        }
    }
}
pub(super) fn sanitize(row: &mut Value) {
    if FLAGS.iter().any(|&k| row.get(k).is_some()) {
        let keep = allowed(row);
        if let Some(map) = row.as_object_mut() {
            for (k, yes) in FLAGS.into_iter().zip(keep) {
                if !yes {
                    map.remove(k);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use serde_json::json;

    fn row() -> Value {
        json!({"id":"本机样本","inference":true,"streaming":true,"upstreamStatus":200,
            "statusCode":502,"attempts":1,"transport":"http","upstreamTransport":"http",
            "streamInterrupted":true,"outcome":"failed","failureStage":"stream_interrupted",
            "observedOutput":true,"observedToolRequest":true,"observedUsage":true,"transportInterrupted":true})
    }
    fn stored(value: &Value) -> Value {
        let raw = Db::log_record(value, None).unwrap().body;
        assert!(!raw.contains("不可保留"));
        serde_json::from_str(&raw).unwrap()
    }
    fn empty(v: &Value) {
        assert!(FLAGS.iter().all(|key| v.get(key).is_none()));
    }

    #[test]
    fn writer_and_legacy_reader_reject_false_non_boolean_or_conflicting_evidence() {
        let good = row();
        for key in &FLAGS[..4] {
            assert!(stored(&good)[key] == true);
        }
        for patch in [
            json!({"statusCode":200}),
            json!({"statusCode":403}),
            json!({"statusCode":504}),
            json!({"statusCode":"502"}),
            json!({"statusCode":502.0}),
            json!({"attempts":0}),
            json!({"inference":false}),
            json!({"fileAction":"list"}),
            json!({"model":"files:get"}),
            json!({"streaming":false}),
            json!({"streamInterrupted":"true"}),
            json!({"outcome":"completed"}),
            json!({"outcome":"not_sent"}),
            json!({"outcome":"cancelled"}),
            json!({"transport":"无效"}),
            json!({"upstreamTransport":"websocket"}),
            json!({"upstreamStatus":502}),
            json!({"upstreamStatus":204}),
            json!({"upstreamStatus":200.0}),
            json!({"failureStage":"upstream_status"}),
            json!({"failureStage":"before_headers"}),
            json!({"failureStage":"不可保留"}),
            json!({"failureStage":null}),
            json!({"failureStage":{"任意":true}}),
        ] {
            let mut value = good.clone();
            value
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            empty(&stored(&value));
            empty(&crate::db::read_log(&value.to_string()).unwrap().1);
        }
        for bad in [
            Value::Null,
            json!(false),
            json!(1),
            json!("true"),
            json!(["不可保留"]),
            json!({"不可保留":true}),
        ] {
            let mut value = good.clone();
            for key in FLAGS {
                value[key] = bad.clone();
            }
            empty(&stored(&value));
            empty(&crate::db::read_log(&value.to_string()).unwrap().1);
        }
        let mut value = good.clone();
        value["terminalBeforeDisconnect"] = true.into();
        assert!(stored(&value).get("terminalBeforeDisconnect").is_none());
        for key in ["failureStage", "streamInterrupted"] {
            value.as_object_mut().unwrap().remove(key);
        }
        assert!(stored(&value)["terminalBeforeDisconnect"] == true);
        value
            .as_object_mut()
            .unwrap()
            .remove("transportInterrupted");
        empty(&stored(&value));
    }

    #[tokio::test]
    async fn staged_shutdown_and_reopen_protect_the_same_true_bits_and_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let core = crate::Core::isolated(tmp.path()).unwrap();
        let lock = rusqlite::Connection::open(core.data.join("phuket-switch.db")).unwrap();
        lock.execute_batch("BEGIN IMMEDIATE").unwrap();
        let mut good = row();
        let mut bad = good.clone();
        bad["id"] = json!("非法样本");
        for key in FLAGS {
            bad[key] = json!({"任意":"不可保留"});
        }
        core.db.record_response(&bad, Some(37));
        good["arguments"] = json!("不可保留");
        good["headers"] = json!({"任意":"不可保留"});
        core.db.record_response(&good, Some(37));
        core.close().await;
        let path = core.data.join("native-pending-logs.jsonl");
        let pending = std::fs::read_to_string(&path).unwrap();
        assert!(!pending.contains("不可保留"));
        lock.execute_batch("ROLLBACK").unwrap();
        drop(lock);
        drop(core);
        for index in 0..2 {
            let next = crate::Core::isolated(tmp.path()).unwrap();
            if index == 0 {
                // 空库没有旧版清空与否的证据。先核对，再在合成库内确认一次，不能自动恢复。
                let review = next.db.pending_log_review(&next).unwrap();
                assert!(
                    review["state"] == "ambiguous" && next.db.billing_logs(37).unwrap().is_empty()
                );
                next.call(
                    "POST",
                    "/api/desktop/logs/recovery",
                    json!({
                        "action":"restore","revision":review["revision"],"confirm":true
                    }),
                )
                .await
                .unwrap();
            }
            let items = next.db.billing_logs(37).unwrap();
            assert_eq!(items.len(), 2);
            assert!(next.db.billing_logs(38).unwrap().is_empty());
            assert!(!path.exists());
            for k in &FLAGS[..4] {
                assert!(items[0][k] == true);
            }
            empty(&items[1]);
            next.close().await;
        }
    }
}
