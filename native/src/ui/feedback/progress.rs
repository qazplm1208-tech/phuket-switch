//! 稿件的投递记录与本次进度授权分开。凭条可以继续使用，但失败后不能恢复旧操作。
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DeliveryState {
    Pending,
    Known,
    Missing,
}

pub(super) struct Submission {
    code: String,
    pub(super) state: DeliveryState,
}

pub(super) fn code_valid(code: &str) -> bool {
    code.strip_prefix("FB1-").is_some_and(|rest| {
        rest.len() == 43
            && rest
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    })
}

pub(super) fn safe_message(message: &str) -> String {
    if message.to_ascii_lowercase().contains("fb1-") {
        "提示含查询码，已隐藏。请重新核对本机凭条。".into()
    } else {
        message.into()
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    id.strip_prefix("CS-").is_some_and(|rest| {
        rest.len() == 16
            && rest
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    })
}

fn valid_receipt(delivery: &Value) -> bool {
    let receipt = &delivery["receipt"];
    delivery["state"] == "sent"
        && receipt["ok"] == true
        && receipt["product"] == "switch"
        && valid_id(s(receipt, "id"))
        && !s(receipt, "message").to_ascii_lowercase().contains("fb1-")
        && matches!(
            s(receipt, "status"),
            "received" | "reviewing" | "working" | "resolved" | "open" | "closed"
        )
}

impl State {
    pub(super) fn switch_tab(&mut self) {
        // 返回查询后可切换凭条，不能让另一张凭条沿用之前的同码重试预览。
        if self.pending_retry {
            self.pending_retry = false;
            self.preview = None;
            self.exported = None;
        }
        self.tracking = !self.tracking;
        self.revealed = false;
        self.message = None;
        self.stored = None;
    }

    pub(super) fn forget_authorization(&mut self) {
        self.receipt = Value::Null;
        self.ask = None;
        self.revealed = false;
        self.stored = None;
        self.message = None;
        self.failed_check = None;
        self.updating = None;
    }

    pub(super) fn failed(&mut self, op: &'static str) {
        self.forget_authorization();
        self.failed_check = Some(op);
    }

    pub(super) fn has_progress(&self) -> bool {
        code_valid(&self.code) && self.receipt["code"] == self.code && valid_receipt(&self.receipt)
    }

    pub(super) fn can_reopen(&self) -> bool {
        code_valid(&self.code)
            && self.receipt["code"] == self.code
            && self.receipt["state"] == "not_found"
            && self.receipt["retryable"] == true
    }

    pub(super) fn can_submit(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|(ticket, text)| !ticket.is_empty() && !text.is_empty())
            && if self.pending_retry {
                self.can_reopen()
            } else {
                self.submission.is_none()
            }
    }

    pub(super) fn confirm_result(&mut self, action: &'static str) -> Option<Value> {
        let receipt = &self.receipt["receipt"];
        if !self.has_progress()
            || !matches!(action, "resolved" | "open")
            || receipt["status"] == action
        {
            return None;
        }
        let id = s(receipt, "id").to_owned();
        self.forget_authorization();
        self.updating = Some((id, action));
        Some(json!({"code":self.code,"result":action,"confirm":true}))
    }

    pub(super) fn delivered(&mut self, op: &'static str, delivery: Value) {
        let code = s(&delivery, "code");
        let progress = &delivery["receipt"];
        let state = match s(&delivery, "state") {
            "pending" if progress.is_null() => Some(DeliveryState::Pending),
            "known" if op == SUBMIT && progress.is_null() => Some(DeliveryState::Known),
            "sent" if valid_receipt(&delivery) => Some(DeliveryState::Known),
            "not_found" if progress.is_null() => Some(DeliveryState::Missing),
            _ => None,
        };
        let matches_intent = op != RESULT
            || self
                .updating
                .as_ref()
                .is_some_and(|(id, action)| progress["id"] == *id && progress["status"] == *action);
        let same_code = (op == SUBMIT && !self.pending_retry) || code == self.code;
        let Some(state) = state.filter(|_| code_valid(code) && matches_intent && same_code) else {
            self.failed(op);
            self.message = Some(("回执与本次操作不符，请用原码手动查询进度。".into(), true));
            return;
        };
        let original = op == SUBMIT && !self.pending_retry;
        if original
            || self
                .submission
                .as_ref()
                .is_some_and(|previous| previous.code == code)
        {
            self.submission = Some(Submission {
                code: code.to_owned(),
                state,
            });
        }
        if original && state == DeliveryState::Known {
            self.body.clear();
            self.fields = [false; 4];
            self.dirty = false;
        }
        if op == SUBMIT {
            self.preview = None;
            self.exported = None;
            self.pending_retry = false;
        }
        self.forget_authorization();
        self.tracking = true;
        self.code = code.to_owned();
        self.receipt = delivery;
    }

    pub(super) fn writer_label(&self) -> &'static str {
        if self.pending_retry {
            return "核对同码重试";
        }
        match &self.submission {
            Some(previous) if previous.state == DeliveryState::Pending => "送达待核实",
            Some(previous) if previous.code == self.code && self.failed_check.is_some() => {
                "进度待核实"
            }
            Some(previous) if previous.state == DeliveryState::Known => "已有回执",
            Some(_) => "未查到记录",
            None if self.receipt["state"] == "pending" => "上次送达待核实",
            None => "仅本机 · 未发送",
        }
    }
}
