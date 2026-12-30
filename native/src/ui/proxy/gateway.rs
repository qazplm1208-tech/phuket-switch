//! 只解释本机模型请求的 502，不改变终态、重试和计费。与报告按同一组末次尝试证据核对。
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Missing,
    Disconnected,
    AfterCompletion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stream {
    end: End,
    output: bool,
    tool: bool,
    usage: bool,
    http: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Diagnosis {
    Unknown,
    ConnectFailed,
    BeforeHeaders,
    Upstream,
    Partial,
    Response200,
    Stream(Stream),
}

impl Diagnosis {
    // 尝试计数早于实际发送。仅有传输中断或证据不足时，也不能把它称为送达次数。
    pub(super) fn uncertain_delivery(self) -> bool {
        match self {
            Self::Unknown | Self::ConnectFailed | Self::BeforeHeaders => true,
            Self::Stream(s) => {
                s.http.is_none()
                    && s.end != End::AfterCompletion
                    && !s.output
                    && !s.tool
                    && !s.usage
            }
            Self::Upstream | Self::Partial | Self::Response200 => false,
        }
    }

    pub(super) fn local(self) -> bool {
        !matches!(self, Self::Unknown | Self::Upstream)
    }

    fn title(self) -> &'static str {
        match self {
            Self::Unknown => "无法确认上游状态",
            Self::ConnectFailed => "未建立上游连接",
            Self::BeforeHeaders => "未取到响应头，送达未知",
            Self::Upstream => "上游返回 HTTP 502",
            Self::Partial => "收到部分输出后中断",
            Self::Response200 => "上游 HTTP 200，响应异常",
            Self::Stream(s) => match s.end {
                End::AfterCompletion => "上游报完成后断开",
                End::Disconnected => "上游传输中断",
                End::Missing => "响应流未完整结束",
            },
        }
    }

    fn advice(self) -> &'static str {
        match self {
            Self::Stream(s) if s.tool => "重发可能重复操作",
            Self::Stream(s) if s.end == End::AfterCompletion => "重发前核对是否收全",
            Self::Stream(s) if s.output => "重发前先查已有回复",
            Self::Stream(s) if s.usage => "重发前先查账单",
            Self::ConnectFailed => "先查网络或代理，重试前核对回复与用量",
            Self::BeforeHeaders => "先核对请求记录和账单",
            Self::Upstream => "重发前先查上游记录",
            Self::Partial => "先核对已有回复和实扣",
            _ => "重发前核对结果和实扣",
        }
    }

    // 只分组绘制固定短语；不会修改原日志、报告预览或复制文本。
    pub(super) fn show(self, ui: &mut Ui, repeated: bool) {
        let p = palette(ui);
        ui.spacing_mut().item_spacing = vec2(9., 2.);
        let title = if repeated {
            format!("末次尝试 · {}", self.title())
        } else {
            self.title().to_owned()
        };
        ui.add(Label::new(RichText::new(title).color(p.bad)).extend());
        // 先读主因和重发风险，再看支撑证据，窄窗不把提醒孤零零挤到下一行。
        let risk = matches!(self, Self::Stream(s) if s.tool);
        let advice = RichText::new(self.advice()).size(12.5).color(if risk {
            p.warn
        } else {
            p.secondary()
        });
        ui.add(Label::new(advice).extend());
        if let Self::Stream(s) = self {
            let signals = [
                s.output.then_some("已见回复"),
                s.tool.then_some("工具请求（执行未知）"),
                s.usage.then_some("已报用量（实扣待核）"),
            ];
            // 可整组放下时一起换行；比证据组更窄时，仍保持每条证据完整。
            let gap = ui.spacing().item_spacing.x;
            let lines = signals.map(|s| {
                s.map(|text| {
                    ui.painter().layout_no_wrap(
                        text.into(),
                        FontId::proportional(12.5),
                        p.secondary(),
                    )
                })
            });
            let width = lines
                .iter()
                .flatten()
                .fold(-gap, |sum, line| sum + line.size().x + gap);
            if width > ui.available_size_before_wrap().x && width <= ui.max_rect().width() {
                ui.end_row();
            }
            for line in lines.into_iter().flatten() {
                ui.add(Label::new(line).extend());
            }
        }
    }

    pub(super) fn http(self) -> Option<u64> {
        match self {
            Self::Stream(s) => s.http,
            _ => None,
        }
    }

    pub(super) fn detail(self) -> Option<&'static str> {
        let Self::Stream(s) = self else { return None };
        if s.tool && s.end == End::AfterCompletion {
            Some("上游报完成不代表客户端已收全。工具是否执行，请查工具记录。")
        } else if s.tool {
            Some("模型提出了工具请求。工具是否执行，请查工具记录。")
        } else if s.end == End::AfterCompletion || s.output {
            Some("客户端是否收全，请核对原对话。")
        } else if s.usage {
            Some("上游报告了非零词元用量。实际扣费以账单为准。")
        } else {
            None
        }
    }
}

pub(super) fn read(row: &Value) -> Option<Diagnosis> {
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
    Some(evidence(row, outcome).unwrap_or(Diagnosis::Unknown))
}

fn evidence(row: &Value, outcome: usage::Outcome) -> Option<Diagnosis> {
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
    let partial = stage == Some("stream_interrupted")
        && interrupted
        && row["streamInterrupted"] == true
        && row["retryBlocked"] != "uncertain";
    // 只有本次上游流的明确观察才补充细节。请求词元总数、重试历史、错误文案和正文均不参与。
    if row["streaming"] == true
        && (failed || interrupted)
        && (!http || matches!(status, Some(200..=203 | 206..=299)))
        && (stage.is_none() || partial)
    {
        let disconnected = row["transportInterrupted"] == true;
        let terminal = row["terminalBeforeDisconnect"] == true;
        let output = row["observedOutput"] == true;
        let tool = row["observedToolRequest"] == true;
        let usage = row["observedUsage"] == true;
        if terminal && partial {
            // 接到终态后断开与终态前的部分输出中断不能同时成立。
            return None;
        }
        let incomplete = interrupted
            && row["streamInterrupted"] != false
            && !terminal
            && (output || tool || usage);
        if disconnected || incomplete {
            let end = if terminal {
                End::AfterCompletion
            } else if disconnected {
                End::Disconnected
            } else {
                End::Missing
            };
            return Some(Diagnosis::Stream(Stream {
                end,
                output,
                tool,
                usage,
                http: status,
            }));
        }
    }
    match (stage, status) {
        (Some(phase @ ("before_headers" | "connect_failed")), None)
            if http && failed && row["retryBlocked"] != "result" =>
        {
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
            if phase == "before_headers" {
                return Some(Diagnosis::BeforeHeaders);
            }
            // 只有内核明确记录的末次建连失败才缩小诊断范围。旧记录缺字段或观察冲突时不猜。
            if row["inference"] != true
                || row.get("retryBlocked").is_some()
                || [
                    "observedOutput",
                    "observedToolRequest",
                    "observedUsage",
                    "transportInterrupted",
                    "terminalBeforeDisconnect",
                ]
                .iter()
                .any(|&key| row.get(key).is_some_and(|v| v != false))
            {
                return None;
            }
            Some(Diagnosis::ConnectFailed)
        }
        (Some("upstream_status"), Some(502)) if failed => Some(Diagnosis::Upstream),
        (Some("stream_interrupted"), None | Some(200..=203 | 206..=299)) if partial => {
            Some(Diagnosis::Partial)
        }
        (None, Some(200)) if failed || interrupted => Some(Diagnosis::Response200),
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
    fn independent_signals_only_describe_the_last_attempt() {
        for (client, upstream, status) in [
            ("http", "http", Some(200)),
            ("websocket", "http", Some(206)),
            ("websocket", "websocket", None),
        ] {
            for end in [End::Missing, End::Disconnected, End::AfterCompletion] {
                for mask in 0..8 {
                    let mut r = row(
                        json!({"attempts":2,"transport":client,"upstreamTransport":upstream,
                        "streaming":true,"inputTokens":400,"outputTokens":20,"firstTokenMs":5,
                        "retryEvents":[{"observedToolRequest":true,"observedUsage":true,"observedOutput":true}]}),
                    );
                    if let Some(status) = status {
                        r["upstreamStatus"] = json!(status);
                    }
                    if end == End::Missing {
                        r["outcome"] = json!("truncated");
                        r["streamInterrupted"] = json!(true);
                    } else {
                        r["transportInterrupted"] = json!(true);
                    }
                    if end == End::AfterCompletion {
                        r["terminalBeforeDisconnect"] = json!(true);
                    }
                    for (bit, key) in [
                        (1, "observedOutput"),
                        (2, "observedToolRequest"),
                        (4, "observedUsage"),
                    ] {
                        if mask & bit != 0 {
                            r[key] = json!(true);
                        }
                    }
                    let result = read(&r);
                    if end == End::Missing && mask == 0 {
                        assert!(!matches!(result, Some(Diagnosis::Stream(_))));
                    } else {
                        assert_eq!(
                            result,
                            Some(Diagnosis::Stream(Stream {
                                end,
                                output: mask & 1 != 0,
                                tool: mask & 2 != 0,
                                usage: mask & 4 != 0,
                                http: status
                            }))
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn absent_malformed_or_conflicting_observations_are_not_proof() {
        let base = json!({"streaming":true,"upstreamStatus":200,"transportInterrupted":true,
            "observedToolRequest":true,"observedOutput":true,"observedUsage":true});
        for invalid in [
            json!({"attempts":0}),
            json!({"attempts":"1"}),
            json!({"inference":false}),
            json!({"fileAction":"upload"}),
            json!({"streaming":false}),
            json!({"streaming":1}),
            json!({"outcome":"cancelled"}),
            json!({"outcome":"not_sent"}),
            json!({"outcome":"completed"}),
            json!({"statusCode":499}),
            json!({"statusCode":502.0}),
            json!({"statusCode":503}),
            json!({"upstreamStatus":204}),
            json!({"upstreamStatus":205}),
            json!({"upstreamStatus":"200"}),
            json!({"upstreamStatus":502}),
            json!({"failureStage":"upstream_status","upstreamStatus":502}),
            json!({"failureStage":null}),
            json!({"failureStage":"before_headers"}),
            json!({"failureStage":"stream_interrupted"}),
            json!({"failureStage":"附加字段"}),
            json!({"transport":"websocket","upstreamTransport":"websocket"}),
            json!({"transportInterrupted":false,"terminalBeforeDisconnect":true}),
            json!({"failureStage":"stream_interrupted","streamInterrupted":true,"terminalBeforeDisconnect":true}),
        ] {
            let mut r = row(base.clone());
            r.as_object_mut()
                .unwrap()
                .extend(invalid.as_object().unwrap().clone());
            assert!(!matches!(read(&r), Some(Diagnosis::Stream(_))));
        }
        for field in [
            "observedOutput",
            "observedToolRequest",
            "observedUsage",
            "transportInterrupted",
            "terminalBeforeDisconnect",
        ] {
            for bad in [
                json!(1),
                json!("true"),
                json!(false),
                json!(null),
                json!({"value":true}),
            ] {
                let mut r = row(
                    json!({"streaming":true,"upstreamStatus":200,"outcome":"truncated",
                    "streamInterrupted":true, "retryBlocked":"result"}),
                );
                r[field] = bad;
                assert_eq!(read(&r), Some(Diagnosis::Response200));
            }
        }
        let mut valid = row(base);
        valid["streamInterrupted"] = json!(true);
        valid["failureStage"] = json!("stream_interrupted");
        assert_eq!(read(&valid).unwrap().title(), "上游传输中断");
        valid.as_object_mut().unwrap().remove("upstreamStatus");
        assert!(!matches!(read(&valid), Some(Diagnosis::Stream(_))));
    }

    #[test]
    fn connection_failure_requires_an_explicit_last_http_attempt() {
        let valid = row(json!({"failureStage":"connect_failed","inference":true}));
        for entry in [
            valid.clone(),
            {
                let mut fallback = valid.clone();
                fallback["transport"] = json!("websocket");
                fallback["streaming"] = json!(true);
                fallback["fallbackReason"] = json!("ws_unavailable");
                fallback
            },
            row(
                json!({"failureStage":"connect_failed","inference":true,"attempts":2,"firstTokenMs":88,
                "ttftMs":74,"inputTokens":200,"outputTokens":13,"totalTokens":213,
                "retryEvents":[{"status":429,"reason":"retry"}]}),
            ),
        ] {
            let diagnosis = read(&entry).unwrap();
            assert_eq!(diagnosis, Diagnosis::ConnectFailed);
            assert!(diagnosis.local() && diagnosis.http().is_none());
            assert_eq!(diagnosis.title(), "未建立上游连接");
            assert!(diagnosis.advice().contains("网络或代理"));
        }
        for key in [
            "statusCode",
            "attempts",
            "inference",
            "outcome",
            "transport",
            "upstreamTransport",
            "failureStage",
        ] {
            let mut incomplete = valid.clone();
            incomplete.as_object_mut().unwrap().remove(key);
            assert_ne!(read(&incomplete), Some(Diagnosis::ConnectFailed));
        }
        for wrong in [
            json!({"inference":false}),
            json!({"inference":1}),
            json!({"model":"files:upload"}),
            json!({"effectiveModel":"files:content"}),
            json!({"fileAction":"upload"}),
            json!({"outcome":"cancelled"}),
            json!({"outcome":"truncated"}),
            json!({"outcome":"incomplete"}),
            json!({"statusCode":499}),
            json!({"statusCode":502.0}),
            json!({"attempts":0}),
            json!({"attempts":1.0}),
            json!({"attempts":"2"}),
            json!({"attempts":1000000000}),
            json!({"transport":"websocket","upstreamTransport":"websocket"}),
            json!({"streaming":"true"}),
            json!({"upstreamStatus":null}),
            json!({"upstreamStatus":200}),
            json!({"upstreamStatus":502}),
            json!({"retryBlocked":"uncertain"}),
            json!({"retryBlocked":"result"}),
            json!({"retryBlocked":null}),
            json!({"streaming":true,"streamInterrupted":true}),
            json!({"firstTokenMs":0}),
            json!({"ttftMs":7}),
            json!({"inputTokens":1}),
            json!({"outputTokens":2}),
            json!({"cachedTokens":2}),
            json!({"totalTokens":"0"}),
        ] {
            let mut r = valid.clone();
            r.as_object_mut()
                .unwrap()
                .extend(wrong.as_object().unwrap().clone());
            assert_ne!(read(&r), Some(Diagnosis::ConnectFailed));
        }
        for flag in [
            "observedOutput",
            "observedToolRequest",
            "observedUsage",
            "transportInterrupted",
            "terminalBeforeDisconnect",
        ] {
            for value in [json!(true), json!(null), json!("false"), json!(1)] {
                let mut r = valid.clone();
                r["attempts"] = json!(2);
                r[flag] = value;
                assert_eq!(read(&r), Some(Diagnosis::Unknown));
            }
        }
        let old = row(
            json!({"inference":true,"error":"未建立上游连接","body":{"failureStage":"connect_failed"}}),
        );
        assert_eq!(read(&old), Some(Diagnosis::Unknown));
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
            let text = read(&row(extra)).unwrap().title();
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
            assert_eq!(read(&row(extra)), Some(Diagnosis::Unknown));
        }
        for extra in [
            json!({"statusCode":429}),
            json!({"statusCode":200}),
            json!({"attempts":0}),
            json!({"outcome":"cancelled"}),
            json!({"inference":false}),
            json!({"fileAction":"upload"}),
        ] {
            assert!(read(&row(extra)).is_none());
        }
    }
}
