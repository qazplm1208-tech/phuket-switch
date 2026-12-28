//! 仅在预览且用户勾选时取值。请求日志的标识、模型、账号、错误原文和路由均不进入反馈。
use super::Draft;
use crate::{Core, Error, Result};
use serde_json::Value;

const RECENT: usize = 20;
const UNKNOWN: &str = "未报告";

fn model_request(row: &Value) -> bool {
    // 老日志没有 inference 标记；文件、模型列表、未转发和用户取消不算推理结果。
    let inference = row["inference"].as_bool().unwrap_or_else(|| {
        row["model"]
            .as_str()
            .is_some_and(|value| !value.trim().is_empty())
    });
    inference
        && row["fileAction"].is_null()
        && row["attempts"] != 0
        && row["statusCode"] != 499
        && !matches!(
            row["outcome"].as_str(),
            Some("cancelled" | "not_sent" | "duplicate" | "rate_limited")
        )
}

fn succeeded(row: &Value) -> Option<bool> {
    let status = row["statusCode"].as_u64();
    if status.is_some_and(|s| (300..600).contains(&s))
        || row["streamInterrupted"] == true
        || row["error"].as_str().is_some_and(|e| !e.is_empty())
        || matches!(
            row["outcome"].as_str(),
            Some("failed" | "incomplete" | "truncated")
        )
    {
        return Some(false);
    }
    match row["outcome"].as_str() {
        Some("completed") => Some(true),
        None if status.is_some_and(|s| (200..300).contains(&s)) => Some(true),
        _ => None,
    }
}

#[derive(Default)]
struct Sum {
    tokens: u128,
    samples: usize,
}
impl Sum {
    fn add(&mut self, count: Option<u64>) {
        if let Some(n) = count {
            self.tokens += u128::from(n);
            self.samples += 1;
        }
    }
    fn display(&self, total: usize) -> String {
        if self.samples == 0 {
            UNKNOWN.to_owned()
        } else if self.samples == total {
            self.tokens.to_string()
        } else {
            format!("{}（{}/{} 条有读数）", self.tokens, self.samples, total)
        }
    }
}

#[derive(Default)]
struct Stats {
    count: usize,
    success: usize,
    failure: usize,
    first: Vec<u64>,
    input: Sum,
    output: Sum,
    total: Sum,
    cached: Sum,
    paired_input: u128,
    paired_read: u128,
    pairs: usize,
}
impl Stats {
    fn observe(&mut self, row: &Value, draft: &Draft) {
        self.count += 1;
        let result = succeeded(row);
        if draft.performance {
            match result {
                Some(true) => {
                    self.success += 1;
                    // ttftMs 有时只是首字节，不能用作首字读数。
                    if let Some(n) = row["firstTokenMs"].as_u64() {
                        self.first.push(n);
                    }
                }
                Some(false) => self.failure += 1,
                None => {}
            }
        }
        if !draft.usage {
            return;
        }
        let input = row["inputTokens"].as_u64();
        let output = row["outputTokens"].as_u64();
        let cached = row["cachedTokens"]
            .as_u64()
            .filter(|&c| input.is_none_or(|n| c <= n));
        self.input.add(input);
        self.output.add(output);
        self.total.add(
            row["totalTokens"]
                .as_u64()
                .or_else(|| input?.checked_add(output?)),
        );
        self.cached.add(cached);
        // 和本机用量页一致，只按成功、同时报告缓存和输入量的样本加权。
        if result == Some(true)
            && let (Some(n), Some(c)) = (input, cached)
            && n > 0
        {
            self.paired_input += u128::from(n);
            self.paired_read += u128::from(c);
            self.pairs += 1;
        }
    }

    fn read(core: &Core, draft: &Draft) -> Result<Self> {
        let mut stats = Self::default();
        let mut cursor = None::<String>;
        // 按需向前翻页，不能把最近 20 条管理/文件请求当成 20 次模型调用。
        for _ in 0..crate::db::LOG_CAPACITY.div_ceil(RECENT) {
            let page = core
                .db
                .logs(cursor.as_deref(), RECENT)
                .map_err(|_| Error::internal("无法读取本机请求统计，请稍后重试或取消勾选。"))?;
            let Some(rows) = page["items"].as_array() else {
                break;
            };
            for row in rows.iter().filter(|row| model_request(row)) {
                stats.observe(row, draft);
                if stats.count == RECENT {
                    return Ok(stats);
                }
            }
            if rows.len() < RECENT {
                break;
            }
            let Some(id) = rows.last().and_then(|r| r["id"].as_str()) else {
                break;
            };
            if cursor.as_deref() == Some(id) {
                break;
            }
            cursor = Some(id.to_owned());
        }
        Ok(stats)
    }

    fn performance(&mut self) -> String {
        if self.count == 0 {
            return "性能：暂无近期模型请求记录".to_owned();
        }
        let result = match self.count - self.success - self.failure {
            0 => format!("成功 {} 条，失败 {} 条", self.success, self.failure),
            unknown if unknown == self.count => "请求结果未报告".to_owned(),
            unknown => format!(
                "已知成功 {} 条，失败 {} 条，结果未知 {unknown} 条",
                self.success, self.failure
            ),
        };
        let n = self.first.len();
        let first = if n == 0 {
            UNKNOWN.to_owned()
        } else {
            self.first.sort_unstable();
            let twice = u128::from(self.first[(n - 1) / 2]) + u128::from(self.first[n / 2]);
            let fraction = if twice % 2 == 1 { ".5" } else { "" };
            format!("{}{fraction} 毫秒（{n} 条成功请求）", twice / 2)
        };
        format!(
            "性能（最近 {} 条模型请求）：{result}；首字延迟中位数：{first}",
            self.count
        )
    }

    fn usage(&self) -> String {
        if self.count == 0 {
            return "用量：暂无近期模型请求记录".to_owned();
        }
        let rate = if let Some(tenth) =
            (self.paired_read * 1000 + self.paired_input / 2).checked_div(self.paired_input)
        {
            format!(
                "{}.{:01}%（{} 条成功请求加权）",
                tenth / 10,
                tenth % 10,
                self.pairs
            )
        } else {
            UNKNOWN.to_owned()
        };
        format!(
            "用量（最近 {} 条模型请求，单位 Token）：输入 {}，输出 {}，合计 {}，缓存读取 {}；缓存命中率：{rate}",
            self.count,
            self.input.display(self.count),
            self.output.display(self.count),
            self.total.display(self.count),
            self.cached.display(self.count)
        )
    }
}

pub(super) fn selected(core: &Core, draft: &Draft) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    if draft.version {
        lines.push(format!(
            "版本环境：Phuket Switch 原生版 {} · {} · {}",
            crate::VERSION,
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
    }
    if draft.performance || draft.usage {
        let mut stats = Stats::read(core, draft)?;
        if draft.performance {
            lines.push(stats.performance());
        }
        if draft.usage {
            lines.push(stats.usage());
        }
    }
    if draft.update {
        lines.push(format!("更新状态：{}", core.updates.feedback_status()));
    }
    Ok(lines)
}
