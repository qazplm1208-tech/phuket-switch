//! 体检报告只读当前代次内核提供的两份白名单快照。近期全局报告单独发起、单独核验。
use super::*;
use std::sync::LazyLock;

pub(in crate::ui) const GLOBAL: &str = "助手.报告";
const FULL: &str = "/api/desktop/report";
const NOTE: &str =
    "所有时间为 UTC。代号只在本报告内有效。未包含账号、地址、密钥、对话正文及原始错误文本。";

const ATTEMPT_NOTE: &str =
    "发送次数按尝试计，不代表送达或扣费。502 描述末次尝试，首字耗时可能来自此前的尝试。";

// 注释必须原位相连。只有本份表格内已核验的故障结果格能支持新增说明。
// 重试链、耗时、网络段里的 502，以及未发送或已取消的旧记录都不是依据。
fn valid_note(note: &str, rows: &[[&str; 9]]) -> bool {
    match note.strip_prefix(NOTE) {
        Some("") => true,
        Some(ATTEMPT_NOTE) => rows.iter().any(|row| match row[5] {
            // 文件与非模型也可能收到 502。通用结果不需要模型、具体传输或尝试数作旁证。
            "502 失败 网关或响应异常" | "502 流中断 网关或响应异常" => true,
            "502 失败 未建立上游连接"
            | "502 失败 未取到响应头，送达未知"
            | "502 失败 上游返回 HTTP 502"
            | "502 流中断 部分输出后中断"
            | "502 失败 上游 HTTP 200，响应异常"
            | "502 流中断 上游 HTTP 200，响应异常" => !row[1].contains('（'),
            _ => false,
        }),
        _ => false,
    }
}

pub(in crate::ui) struct Batch {
    pub sampled: String,
    pub inspected: usize,
    pub pending: usize,
    pub unknown: usize,
    all: Option<String>,
    unresolved: Option<String>,
}

fn checked_rows(body: &str, count: usize) -> Option<Vec<[&str; 9]>> {
    static RULES: LazyLock<Vec<regex::Regex>> = LazyLock::new(|| {
        [
        r"(?:未记录|[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2})",
        r"(?:Codex|Claude Code|Claude 桌面端|OpenAI|Gemini|Antigravity|DeepSeek Harness|未知)(?:（文件）|（非模型或未识别）)? (?:P[1-9][0-9]{0,2}|—) (?:G[1-9][0-9]{0,2}|—)",
        r"(?:C[1-9][0-9]{0,2}|—) / (?:M[1-9][0-9]{0,2}|—)",
        r"(?:HTTP|WS|未知) → (?:HTTP|WS|未知|未发送)",
        r"(?:未记录|(?:客户端 (?:标准|Fast|UltraFast|自动|Flex|未指定|其他|未知) → )?(?:未发出|发出 (?:标准|Fast|UltraFast|自动|Flex|未指定|其他|未知) → 上游 (?:标准|Fast|UltraFast|自动|Flex|未指定|其他|未知)))",
        r"(?:[0-9]{1,9}|—) (?:未发送|已取消|流中断|未完成|结果未知|完成|失败)(?: (?:参数被拒|认证失败|余额或额度|无权访问|请求超时|冲突|限流|客户端断开|服务内部错误|网关或响应异常|暂不可用|网关超时|服务繁忙))?",
        r"(?:[0-9]{1,9}|—)",
        r"(?:—|(?:(?:[0-9]{1,10}|—) )?(?:Fast 回退|切换供应商|同供应商重试|缓存参数回退|媒体兼容回退|补全续接历史|WS 转 HTTP|未知)|重试 (?:[0-9]{1,10}|—) 次|WS 无可用账号|WS 握手未成功|WS 中断后临时回退|协议转换|WS 已关闭|已有输出或用量，或已触发工具调用，不自动重发|结果不确定，不自动重发|限流等待 (?:[0-9]{1,10}|—) ms|未附加缓存扩展|自动对照|客户端对照|对照被拒|自动断点|客户端断点|断点被拒)",
        r"(?:[0-9]{1,9}|—) / (?:[0-9]{1,9}|—)",
    ].iter().map(|rule|regex::Regex::new(&format!("^{rule}$")).expect("报告字段规则无效")).collect()
    });
    let mut lines = body.strip_prefix("## 请求记录\n\n")?.lines();
    if lines.next()? != readable::COLUMNS || lines.next()? != readable::RULE {
        return None;
    }
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        let line = lines.next()?.strip_prefix("| ")?.strip_suffix(" |")?;
        let fields: [&str; 9] = line.split(" | ").collect::<Vec<_>>().try_into().ok()?;
        for (i, &part) in fields.iter().enumerate() {
            let valid = match i {
                // 只为新结果格复核报告中可见的矛盾。多次发送时首字可来自前次。
                5 if part == "502 失败 未建立上游连接" => {
                    !fields[1].contains('（')
                        && matches!(fields[3], "HTTP → HTTP" | "WS → HTTP")
                        && !fields[4].contains("未发出")
                        && matches!(fields[6].as_bytes().first(), Some(b'1'..=b'9'))
                        && !fields[7].contains("不自动重发")
                        && (fields[6] != "1" || fields[8].ends_with(" / —"))
                }
                // 新诊断只认完整结果格，不能与旧状态码、终态或任意后缀组合。
                5 => {
                    matches!(
                        part,
                        "502 失败 未取到响应头，送达未知"
                            | "502 失败 上游返回 HTTP 502"
                            | "502 流中断 部分输出后中断"
                            | "502 失败 上游 HTTP 200，响应异常"
                            | "502 流中断 上游 HTTP 200，响应异常"
                    ) || RULES[i].is_match(part)
                }
                7 => part
                    .split(" → ")
                    .flat_map(|s| s.split('、'))
                    .all(|s| RULES[i].is_match(s)),
                _ => RULES[i].is_match(part),
            };
            if !valid {
                return None;
            }
        }
        rows.push(fields);
    }
    lines.next().is_none().then_some(rows)
}

// 单条、当前匹配和最近记录的正式九列表也核对结果格，不能把伪造行降级为可复制原文。
// 无此表头的旧摘要、表格之后的独立扩展章节仍由原有纯文本预览处理。
pub(super) fn valid_selection(body: &str, count: usize) -> bool {
    // 新说明不能借旧摘要、未知列或扩展章节降级为可复制的纯文本。
    let marked = body.contains("发送次数按尝试计") || body.contains("502 描述末次尝试");
    // 没有正式表格的旧摘要仍作纯文本处理，不能借此给完整注释续写任意尾句。
    if !marked && !body.contains("## 请求记录\n\n") {
        return !body.lines().any(|line| {
            line.split_once(NOTE)
                .is_some_and(|(_, tail)| !tail.is_empty())
        });
    }
    if marked
        || body.contains(NOTE)
        || body.starts_with("# Phuket Switch 故障报告 · ") && body.contains(readable::COLUMNS)
    {
        let mut parts = body.splitn(4, "\n\n");
        let (Some(title), Some(generated), Some(summary), Some(table)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let Some((counts, note)) = summary.split_once('\n') else {
            return false;
        };
        if !table.starts_with("## 请求记录\n\n") || body.matches(NOTE).count() != 1 {
            return false;
        }
        if marked {
            let Some(matched) = counts
                .strip_prefix("命中 ")
                .and_then(|s| s.split_once(" 条，"))
                .and_then(|(n, _)| n.parse::<usize>().ok())
            else {
                return false;
            };
            let limit = if matched > LIMIT {
                "，仅含最近 100 条"
            } else {
                ""
            };
            let Some(stamp) = generated
                .strip_prefix("生成于 ")
                .and_then(|s| s.strip_suffix(&format!(" UTC，版本 {VERSION}")))
            else {
                return false;
            };
            return matched.min(LIMIT) == count
                && counts == format!("命中 {matched} 条，实际收录 {count} 条{limit}。")
                && [Scope::Single, Scope::Filtered, Scope::Recent]
                    .into_iter()
                    .any(|s| {
                        title == format!("# Phuket Switch 故障报告 · {}", s.title())
                            && (s != Scope::Single || matched == 1)
                    })
                && chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S")
                    .is_ok_and(|at| at.format("%Y-%m-%d %H:%M:%S").to_string() == stamp)
                && !body.contains('\r')
                && table.ends_with('\n')
                && note != NOTE
                && body.matches(ATTEMPT_NOTE).count() == 1
                && checked_rows(table, count).is_some_and(|rows| valid_note(note, &rows));
        }
        if note != NOTE {
            return false;
        }
    }
    let Some(start) = body.find("## 请求记录\n\n") else {
        return true;
    };
    let table = &body[start..];
    if table.lines().nth(2) != Some(readable::COLUMNS) {
        return true;
    }
    let table = table.split_once("\n\n## ").map_or(table, |(rows, _)| rows);
    !table.contains('\r') && checked_rows(table, count).is_some()
}

fn receipt(value: Value, scope: Scope, n: usize, generated: &str) -> Option<Option<String>> {
    if n == 0 {
        return value.is_null().then_some(None);
    }
    let candidate = Preview {
        owner: None,
        origin: (Page::Assistant, 0),
        original: false,
        scope,
        matched: n,
        generation: 0,
        local_badge: None,
        stale: None,
        phase: Phase::Empty,
    };
    let body = candidate.checked_body(value)?;
    if body.len() > 128 * 1024
        || !body.ends_with('\n')
        || body.contains('\r')
        || !body.starts_with(&format!(
            "# Phuket Switch 故障报告 · {}\n\n{generated}\n\n命中 {n} 条，实际收录 {n} 条。\n",
            scope.title()
        ))
        || readable::Table::parse(&body, scope, n).is_none()
    {
        return None;
    }
    Some(Some(body))
}

impl Batch {
    pub(in crate::ui) fn read(mut v: Value) -> Option<Self> {
        if v.as_object()?.len() != 7 || v["version"].as_u64()? != 1 {
            return None;
        }
        let stamp = v["sampledAt"].as_str()?;
        if !stamp.ends_with('Z') || stamp.len() > 40 {
            return None;
        }
        let sampled = chrono::DateTime::parse_from_rfc3339(stamp)
            .ok()?
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        let generated = format!("生成于 {sampled} UTC，版本 {VERSION}");
        let count = |k: &str| v[k].as_u64().filter(|&n| n <= 25).map(|n| n as usize);
        let (inspected, pending, unknown) =
            (count("inspected")?, count("pending")?, count("unknown")?);
        if pending + unknown > inspected || v.get("all").is_none() || v.get("unresolved").is_none()
        {
            return None;
        }
        let all = receipt(v["all"].take(), Scope::Inspection, inspected, &generated)?;
        let unresolved = receipt(
            v["unresolved"].take(),
            Scope::Unresolved,
            pending,
            &generated,
        )?;
        if let Some(body) = &all {
            fn table(s: &str, n: usize) -> Option<Vec<[&str; 9]>> {
                // 全部与待核实各按自己的九列表核对，不能借另一份的 502 放行。
                let mut parts = s.splitn(4, "\n\n");
                let note = parts.nth(2)?.split_once('\n')?.1;
                let rows = checked_rows(parts.next()?, n)?;
                valid_note(note, &rows).then_some(rows)
            }
            let whole = table(body, inspected)?;
            if let Some(part) = &unresolved {
                // 代号仅在各自的报告内有效。只核对非代号列及有序子集，不能按编号重查日志。
                let mut it = whole.iter();
                for row in table(part, pending)? {
                    if !readable::abnormal(row[5])
                        || !it.any(|candidate| {
                            candidate[0] == row[0]
                                && candidate[1].rsplitn(3, ' ').nth(2)
                                    == row[1].rsplitn(3, ' ').nth(2)
                                && candidate[3..] == row[3..]
                        })
                    {
                        return None;
                    }
                }
            }
        }
        Some(Self {
            sampled,
            inspected,
            pending,
            unknown,
            all,
            unresolved,
        })
    }

    pub(in crate::ui) fn open(&self, app: &mut Studio, pending: bool) {
        let (scope, n, body) = if pending {
            (Scope::Unresolved, self.pending, &self.unresolved)
        } else {
            (Scope::Inspection, self.inspected, &self.all)
        };
        let Some(body) = body else {
            return;
        };
        let Some(table) = readable::Table::parse(body, scope, n) else {
            return;
        };
        if app.page != Page::Assistant || app.busy("清空日志") || app.proxy.report.is_some() {
            return;
        }
        forget_copy(app);
        app.data_epoch += 1;
        app.proxy.report = Some(Preview {
            origin: (app.page, app.tab),
            owner: usage::owner(&app.data("auth")),
            original: false,
            scope,
            matched: n,
            generation: app.data_epoch,
            local_badge: None,
            stale: None,
            phase: Phase::Ready {
                body: body.clone(),
                table: Some(table),
            },
        });
    }
}

fn global_table(body: &str) -> Option<readable::Table> {
    if body.len() > 512 * 1024
        || body.contains(['@', '\0', '\r', '[', ']', '<', '>', '`', '\\'])
        || body.contains("://")
        || crate::redact(body) != body
    {
        return None;
    }
    let rest = body.strip_prefix("# Phuket Switch 故障报告\n\n生成于 ")?;
    let (stamp, rest) =
        rest.split_once(&format!(" UTC，版本 {VERSION}\n\n仅含本机最近的请求概要，"))?;
    let (note, rest) = rest.split_once("\n\n## 本地代理\n\n")?;
    let time = chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S").ok()?;
    if time.format("%Y-%m-%d %H:%M:%S").to_string() != stamp {
        return None;
    }
    let (proxy, rest) = rest.split_once("\n\n共 ")?;
    let (counts, rest) = rest.split_once("\n\n## 最近网络检测\n\n")?;
    let (network, table) =
        rest.split_once("\n\n入口可达不代表模型推理成功。导出期间没有执行新测试。\n\n")?;
    let (table, advice) = table.split_once("\n\n## 排查建议\n\n")?;
    static SERVICE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^(?:未取得代理状态|(?:未启动|运行中)，WS (?:已开启|已关闭)，同供应商重试上限 (?:[0-9]{1,10}|—))$").expect("监听规则无效")
    });
    static COUNTS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^([0-9]{1,3}) 条。模型请求：成功 ([0-9]+)，异常或未完成 ([0-9]+)，取消 ([0-9]+)，未发送 ([0-9]+)(?:（其中旧版未发送 [0-9]+）)?(?:，结果未知 ([0-9]+))?；非模型或未识别 ([0-9]+) 条。$").expect("报告计数规则无效")
    });
    let cap = COUNTS.captures(counts)?;
    let n = cap[1].parse::<usize>().ok()?;
    let sum = (2..=7).try_fold(0usize, |a, i| {
        a.checked_add(cap.get(i).map_or("0", |v| v.as_str()).parse().ok()?)
    })?;
    if n>LIMIT||sum!=n||!SERVICE.is_match(proxy)||!network_lines(network) || !advice.ends_with('\n')
        || !advice.lines().all(|line|matches!(line,
            "- 临时切换到 HTTP 后，请用同一分组及模型后续的 WS → WS 完成记录确认恢复。"|
            "- 先核对上次请求和实扣明细，避免重复提交。"|
            "- 核查账户余额、分组权限及密钥状态。"|
            "- 核对分组、模型和请求参数。如果只有续聊失败，请注明是否刚压缩上下文、切换模型或添加附件。缓存字段记录仅说明发送情况。"|
            "- 等待限流窗口结束，检查并发请求。"|
            "- 对照通道健康度与网络检测，确认失败集中在哪个分组或连接方式。"|
            "- 当前记录未指向特定故障。请保留故障时的时间和操作步骤。")){return None;}
    // 只有整份全局报告通过核对才开放预览。表后的建议不属于请求，不能从末尾倒数行数。
    let rows = checked_rows(table, n)?;
    if !valid_note(note, &rows) {
        return None;
    }
    readable::Table::global(body, rows)
}

#[cfg(test)]
fn global_count(body: &str) -> Option<usize> {
    global_table(body).map(|table| table.row_count())
}

// 全局报告独有的网络章节只接受本机脱敏渲染器的静态选项、时间、序号和耗时。
fn network_lines(text: &str) -> bool {
    if text == "尚未取得网络检测结果。" {
        return true;
    }
    static RULES: LazyLock<Vec<regex::Regex>> = LazyLock::new(|| {
        [
        r"选路模式 (?:应用直连|已有代理|跟随原设置|无允许线路|自动择优|未知)，当前出口 (?:应用直连|已有代理|跟随原设置|无允许线路|自动择优|未知)(?:，强制代理)?。应用直连可能仍经过系统隧道。",
        r"完成时间 (?:未记录|[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2})，DNS (?:公网记录|虚拟地址|非公网地址|混合地址|无记录|超时|解析失败|未检测|未测)(?:，存在隧道迹象)?",
        r"- (?:应用直连|已有代理)(?:未测或未配置|(?:可达|未通过)，状态 {读数}，耗时 {读数} ms)",
        r"  - (?:API [12]|网页) (?:复用连接|新连接)，状态 {读数}，建连 {读数}，TLS {读数}，等待 {读数} ms(?:，失败阶段 (?:DNS|建连|隧道|TLS|等待响应|读取|未知))?",
        r"- (?:(?:物理网卡|直连|代理)已缓存 {来源} 的入口 {数字}(?:，首次响应合计 {数字} ms)?|正在预选(?:物理网卡|直连|代理)入口，当前请求无需等待|(?:物理网卡|直连|代理)缓存已失效，下一次使用时重新检测|当前出口策略不使用(?:物理网卡|直连|代理)缓存|发现隧道或虚拟地址，跳过系统直连预选|当前解析无法确认是公网入口，未缓存|暂未验证可用的(?:物理网卡|直连|代理)入口，保留原连接方式)。",
        r"  - {来源} · 解析 (?:{数字} ms|含在隧道内|未知) · (?:入口 {数字}(?: · IPv[46])?|超时|非公网，跳过|超出等待时间|未确认|无记录) · API (?:—|{数字} ms · 合计 {数字} ms) · (?:未知|检测中|(?:≤ )?{跳数} 跳)(?: · 已选)?",
    ].iter().map(|rule|{
        let rule=rule.replace("{读数}", "(?:[0-9]{1,10}|—)")
            .replace("{数字}", "[0-9]{1,7}")
            .replace("{跳数}","(?:[1-9]|[12][0-9]|30)")
            .replace("{来源}","(?:原有解析|代理原有解析|阿里 DNS|腾讯 DNSPod|Cloudflare|Google|未选择|未知)");
        regex::Regex::new(&format!("^{rule}$")).expect("网络报告规则无效")
    }).collect()
    });
    text.starts_with("选路模式 ")
        && text.contains("\n完成时间 ")
        && text.contains("\n- 应用直连")
        && text.contains("\n- 已有代理")
        && text
            .lines()
            .all(|line| line.is_empty() || RULES.iter().any(|r| r.is_match(line)))
}

pub(in crate::ui) fn global(app: &mut Studio) {
    if app.page != Page::Assistant
        || app.proxy.report.is_some()
        || app.busy(GLOBAL)
        || app.busy("清空日志")
    {
        return;
    }
    forget_copy(app);
    app.reload(GLOBAL, FULL);
    let Some(job) = app.cache.get(GLOBAL).filter(|job| job.busy) else {
        return;
    };
    app.proxy.report = Some(Preview {
        owner: usage::owner(&app.data("auth")),
        origin: (app.page, app.tab),
        original: false,
        scope: Scope::Global,
        matched: 0,
        generation: job.generation,
        local_badge: None,
        stale: None,
        phase: Phase::Pending(Instant::now()),
    });
}

pub(in crate::ui) fn receive(app: &mut Studio, reply: Reply) {
    if !app
        .cache
        .get(GLOBAL)
        .is_some_and(|c| c.busy && c.generation == reply.generation)
    {
        return;
    }
    app.cache.remove(GLOBAL);
    let Some(preview) = app
        .proxy
        .report
        .as_mut()
        .filter(|p| p.scope == Scope::Global && p.generation == reply.generation)
    else {
        return;
    };
    let Phase::Pending(start) = preview.phase else {
        return;
    };
    preview.phase = if reply.path != FULL || start.elapsed() >= TIMEOUT {
        Phase::Failed(FAILED)
    } else if let Ok(Value::String(body)) = reply.done {
        match global_table(&body) {
            None => Phase::Failed(INVALID),
            Some(table) if table.row_count() == 0 => Phase::Empty,
            Some(table) => {
                preview.matched = table.row_count();
                Phase::Ready {
                    body,
                    table: Some(table),
                }
            }
        }
    } else {
        Phase::Failed(FAILED)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_gateway_note_is_bound_to_checked_results() {
        let make = |note: &str, result: &str| {
            format!(
                "# Phuket Switch 故障报告 · 单条请求\n\n生成于 2026-12-30 01:02:03 UTC，版本 {VERSION}\n\n命中 1 条，实际收录 1 条。\n{note}\n\n## 请求记录\n\n{}\n{}\n| 未记录 | Codex P1 G1 | C1 / M1 | HTTP → HTTP | 未记录 | {result} | 2 | 502 同供应商重试 | 502 / 88 |\n",
                readable::COLUMNS,
                readable::RULE
            )
        };
        let note = format!("{NOTE}{ATTEMPT_NOTE}");
        for channel in ["Codex（文件）", "Codex（非模型或未识别）"] {
            for cell in ["502 失败 网关或响应异常", "502 流中断 网关或响应异常"]
            {
                let body = make(&note, cell).replace("Codex P1", &format!("{channel} P1"));
                assert!(valid_selection(&body, 1));
                assert!(valid_selection(&body.replace("| 2 |", "| — |"), 1));
                assert!(!valid_selection(
                    &body.replace(cell, "502 失败 未建立上游连接"),
                    1
                ));
            }
        }
        let legacy = "# 请求摘要 · 单条请求\n生成于 2026-12-30 01:02:03 UTC\n所有时间为 UTC。旧版摘要。\n| 第 1 条 | 状态 502 |\n";
        assert!(valid_selection(legacy, 1));
        assert!(!valid_selection(&format!("{legacy}{ATTEMPT_NOTE}"), 1));
        assert!(!valid_selection(&format!("{legacy}{NOTE}任意后缀"), 1));
        for cell in [
            "502 失败 未建立上游连接",
            "502 失败 未取到响应头，送达未知",
            "502 失败 上游返回 HTTP 502",
            "502 流中断 部分输出后中断",
            "502 失败 上游 HTTP 200，响应异常",
            "502 流中断 上游 HTTP 200，响应异常",
            "502 失败 网关或响应异常",
            "502 流中断 网关或响应异常",
        ] {
            assert!(valid_selection(&make(NOTE, cell), 1));
            assert!(valid_selection(&make(&note, cell), 1));
        }
        let cell = "502 失败 未建立上游连接";
        for forged in [
            format!("{NOTE} 任意说明"),
            format!("{NOTE} {ATTEMPT_NOTE}"),
            format!("{NOTE}\n{ATTEMPT_NOTE}"),
            format!("{NOTE}\r\n{ATTEMPT_NOTE}"),
            format!("{note}。"),
            format!("{note} "),
            format!("{note}{ATTEMPT_NOTE}"),
            note.replace("扣费", "免费"),
            note.replace("502", "503"),
            note.replace("有效。", "有效。\u{200b}"),
            note.replace("文本。", "文本。 "),
        ] {
            assert!(!valid_selection(&make(&forged, cell), 1));
        }
        for wrong in [
            "200 完成",
            "429 失败 限流",
            "503 失败 暂不可用",
            "502 未发送",
            "502 已取消 网关或响应异常",
            "502 完成 网关或响应异常",
            "502 失败 限流",
            "0502 失败 网关或响应异常",
            "502 失败 未建立上游连接，未扣费",
        ] {
            assert!(!valid_selection(&make(&note, wrong), 1));
        }
        let full = make(&note, cell);
        for bad in [
            full.replace("发送次数 |", "次数 |"),
            full.replace("HTTP → HTTP", "WS → WS"),
            full.replace("| 2 |", "| 0 |"),
            full.replace("命中 1", "命中 2"),
            full.replace("Codex P1", "Codex（文件） P1"),
            full.replace("## 请求记录", "## 未知章节"),
            full.replace("2026-12-30", "2026-12-30 任意说明"),
            format!("{full}\n## 未知章节\n"),
            format!("{}\n{ATTEMPT_NOTE}\n", make(NOTE, cell)),
        ] {
            assert!(!valid_selection(&bad, 1));
        }
    }

    #[test]
    fn global_sections_require_the_current_renderer_and_the_complete_envelope() {
        let body = format!(
            "# Phuket Switch 故障报告\n\n生成于 2026-12-30 01:02:03 UTC，版本 {VERSION}\n\n仅含本机最近的请求概要，{NOTE}\n\n## 本地代理\n\n未取得代理状态\n\n共 1 条。模型请求：成功 0，异常或未完成 1，取消 0，未发送 0；非模型或未识别 0 条。\n\n## 最近网络检测\n\n尚未取得网络检测结果。\n\n入口可达不代表模型推理成功。导出期间没有执行新测试。\n\n## 请求记录\n\n{}\n{}\n| 未记录 | Codex — — | — / — | HTTP → HTTP | 未记录 | 502 失败 网关或响应异常 | 2 | — | 125 / 88 |\n\n## 排查建议\n\n- 对照通道健康度与网络检测，确认失败集中在哪个分组或连接方式。\n",
            readable::COLUMNS,
            readable::RULE
        );
        assert_eq!(global_count(&body), Some(1));
        let extended = body.replace(NOTE, &format!("{NOTE}{ATTEMPT_NOTE}"));
        assert_eq!(global_count(&extended), Some(1));
        for invalid in [
            extended.replace("仅含本机最近的请求概要，", ""),
            extended.replace("502 失败 网关或响应异常", "429 失败 限流"),
            extended.replace(ATTEMPT_NOTE, &format!(" {ATTEMPT_NOTE}")),
            extended.replace(ATTEMPT_NOTE, &format!("\n{ATTEMPT_NOTE}")),
            extended.replace(ATTEMPT_NOTE, &format!("{ATTEMPT_NOTE}额外内容")),
        ] {
            assert_eq!(global_count(&invalid), None);
        }
        for (from, to) in [
            ("版本 ", "版本 旧版"),
            ("未取得代理状态", "来源不明"),
            ("共 1 条", "共 2 条"),
            ("尚未取得网络检测结果。", "网络检测已通过。"),
            ("发送次数", "未知列"),
            ("网关或响应异常", "上游返回 HTTP 599"),
            ("## 排查建议", "## 附言"),
            ("确认失败", "另加说明，确认失败"),
        ] {
            assert_eq!(
                global_count(&body.replace(from, to)),
                None,
                "异常全局回执不应通过：{from}"
            );
        }
    }

    #[test]
    fn gateway_cells_require_the_exact_code_outcome_and_whole_phrase() {
        let accepted = |cell: &str| {
            let table = format!(
                "## 请求记录\n\n{}\n{}\n| 未记录 | Codex — — | — / — | HTTP → HTTP | 未记录 | {cell} | 1 | — | — / — |\n",
                readable::COLUMNS,
                readable::RULE
            );
            let ok = checked_rows(&table, 1).is_some();
            assert_eq!(ok, valid_selection(&table, 1));
            ok
        };
        for cell in [
            "502 失败 未建立上游连接",
            "502 失败 未取到响应头，送达未知",
            "502 失败 上游返回 HTTP 502",
            "502 流中断 部分输出后中断",
            "502 失败 上游 HTTP 200，响应异常",
            "502 流中断 上游 HTTP 200，响应异常",
        ] {
            assert!(accepted(cell));
            for forged in [
                cell.replacen("502", "503", 1),
                cell.replacen("502", "200", 1),
                cell.replacen(' ', "  ", 1),
                format!("{cell}。"),
                format!("{cell}\n附注"),
                format!("{cell}\0502 失败"),
                format!("{cell} | 原文"),
            ] {
                assert!(!accepted(&forged));
            }
        }
        for invalid in [
            "502 流中断 未建立上游连接",
            "502 完成 未建立上游连接",
            "502 失败 未建立上游连接，未扣费",
            "502 失败 部分输出后中断",
            "502 流中断 上游返回 HTTP 502",
            "502 流中断 未取到响应头，送达未知",
            "502 失败 上游返回 HTTP 503",
            "502 失败 上游 HTTP 204，响应异常",
            "502 失败 上游 HTTP 200,响应异常",
        ] {
            assert!(!accepted(invalid));
        }
        assert!(accepted("502 失败 网关或响应异常"));
        assert!(accepted("502 流中断 网关或响应异常"));
        assert!(accepted("429 失败 限流"));
    }

    #[test]
    fn connection_cell_checks_only_compatible_request_columns() {
        let table = format!(
            "## 请求记录\n\n{}\n{}\n| 未记录 | Codex P1 G1 | C1 / M1 | HTTP → HTTP | 未记录 | 502 失败 未建立上游连接 | 1 | — | 480 / — |\n",
            readable::COLUMNS,
            readable::RULE
        );
        assert!(valid_selection(&table, 1));
        assert!(valid_selection(
            &table
                .replace("HTTP → HTTP", "WS → HTTP")
                .replace("1 | — | 480 / —", "2 | 429 同供应商重试 | 480 / 88"),
            1
        ));
        for (was, now) in [
            ("Codex P1", "Codex（文件） P1"),
            ("Codex P1", "Codex（非模型或未识别） P1"),
            ("HTTP → HTTP", "WS → WS"),
            ("HTTP → HTTP", "HTTP → 未发送"),
            ("| 1 |", "| 0 |"),
            ("| 1 |", "| — |"),
            ("| 1 |", "| 01 |"),
            ("| — | 480", "| 结果不确定，不自动重发 | 480"),
            ("480 / —", "480 / 0"),
        ] {
            assert!(
                !valid_selection(&table.replace(was, now), 1),
                "矛盾字段未拒绝：{now}"
            );
        }
    }

    #[test]
    fn cached_paths_and_network_failures_use_the_exact_renderer_vocabulary() {
        let network = "选路模式 自动择优，当前出口 已有代理，强制代理。应用直连可能仍经过系统隧道。\n\n完成时间 2026-12-29 20:12:34，DNS 公网记录\n\n- 应用直连未通过，状态 502，耗时 305 ms\n  - API 1 新连接，状态 502，建连 111，TLS 171，等待 432 ms，失败阶段 DNS\n- 已有代理未测或未配置\n- 物理网卡已缓存 腾讯 DNSPod 的入口 1，首次响应合计 155 ms。\n  - 腾讯 DNSPod · 解析 22 ms · 入口 1 · IPv6 · API 133 ms · 合计 155 ms · 6 跳 · 已选\n  - 阿里 DNS · 解析 未知 · 非公网，跳过 · API — · 未知";
        for stage in ["DNS", "建连", "隧道", "TLS", "等待响应", "读取", "未知"] {
            let valid = network.replace("失败阶段 DNS", &format!("失败阶段 {stage}"));
            assert!(network_lines(&valid));
            assert!(network_lines(&valid.replace("6 跳", "≤ 30 跳")));
        }
        for (old, new) in [
            ("6 跳", "31 跳"),
            ("6 跳", "N 跳"),
            ("22 ms", "旁注 ms"),
            ("腾讯 DNSPod", "未知网址"),
            ("失败阶段 DNS", "失败阶段 任意内容"),
            ("已选", "已选。额外指令"),
        ] {
            assert!(!network_lines(&network.replace(old, new)));
        }
    }
}
