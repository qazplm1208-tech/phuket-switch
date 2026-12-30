//! 只回应桌面用户发起的核查；不输出文件路径、编号、正文、归属、文件摘要或库内凭据。
use super::*;
use hmac::{Hmac, Mac};
use serde_json::json;
use std::sync::Arc;

fn stale() -> Error {
    Error::conflict("待核查记录或日志状态已变化，请重新核查后再确认。")
}

fn blocked(post: bool, state: &str, file: &str, message: &str) -> Result<Value> {
    if post {
        return Err(stale());
    }
    Ok(json!({"version":1,"state":state,"count":0,"fileState":file,
        "canRestore":false,"canDiscard":false,"revision":"","message":message}))
}

impl Db {
    pub(crate) fn pending_log_review(&self, core: &Core) -> Result<Value> {
        self.review_pending(core, None)
    }

    pub(crate) fn resolve_pending_logs(
        &self,
        core: &Core,
        action: &str,
        revision: &str,
    ) -> Result<Value> {
        self.review_pending(core, Some((action, revision)))
    }

    fn review_pending(&self, core: &Core, request: Option<(&str, &str)>) -> Result<Value> {
        if !Arc::ptr_eq(&self.1, &core.db.1) || core.shutdown.is_cancelled() {
            return Err(stale());
        }
        let post = request.is_some();
        let db = self.0.lock();
        let mode = if post {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        };
        let tx = Transaction::new_unchecked(&db.conn, mode)?;
        let extras = extra::Inventory::scan(&tx, core)?;
        let primary = read_slot(&tx);
        let original = files::pending_snapshot(core);
        let primary_stamp = original.as_ref().ok().map(|f| f.as_ref().map(|v| v.stamp));
        let has_main = !matches!((&primary, &original), (Ok(None), Ok(None)));
        let blocked_main = primary.is_err()
            || original.is_err()
            || matches!((&primary,&original),(Ok(None),Ok(Some(f))) if !f.bytes.starts_with(LOG_HEADER)
                || extras.more(None) && !matches!(project(&f.bytes[LOG_HEADER.len()..]),Ok(Some(_))));
        let selected = if !has_main || blocked_main {
            extras.select()
        } else {
            None
        };
        let remaining = extras.more(selected) || (selected.is_some() && has_main);
        let (slot, original) = if let Some(index) = selected {
            let (receipt, file) = extras.selected(core, index)?;
            (Ok(receipt), Ok(file))
        } else {
            if !has_main && remaining {
                return blocked(
                    post,
                    "unavailable",
                    "unavailable",
                    "附加暂存无法核对，请检查原件、链接和目录权限。",
                );
            }
            (primary, original)
        };
        let Ok(file) = original else {
            return blocked(
                post,
                "unavailable",
                "unavailable",
                "暂存路径不可读、正被占用或含链接。请核对数据目录和权限后再试。",
            );
        };
        let place = if file.is_some() {
            "untracked"
        } else {
            "missing"
        };
        let ordinary = matches!(&slot, Ok(None));
        let hold = match slot {
            Err(_) => {
                return blocked(
                    post,
                    "damaged",
                    place,
                    "未能核对本库的隔离结构。请先检查数据目录和数据库，未导入或删除任何记录。",
                );
            }
            Ok(None) if file.is_some() => {
                // 普通暂存没有第二份正文；只在当前核查中构造过滤后的视图，确认时从原件重新核对。
                let file = file.as_ref().ok_or_else(stale)?;
                let Some(data) = file.bytes.strip_prefix(LOG_HEADER) else {
                    return blocked(
                        post,
                        "file_only",
                        place,
                        "原位置还有无法识别的文件，请核对数据目录。",
                    );
                };
                let Ok(Some(batch)) = project(data) else {
                    return blocked(
                        post,
                        "damaged",
                        place,
                        "暂存内容无法安全核对，未导入。请检查原件。",
                    );
                };
                let origin = origin::classify(&tx, &file.bytes);
                let witnessed = origin == Origin::Known;
                Hold {
                    source: file.stamp,
                    witnessed,
                    seal: seal(&file.stamp, witnessed, &batch),
                    batch: (origin != Origin::Cleared).then_some(batch),
                }
            }
            Ok(None) => return blocked(post, "none", place, "没有待核查的暂存批次。"),
            Ok(Some(hold)) => hold,
        };
        let valid = hold.valid();
        let file_state = match &file {
            None => "missing",
            Some(_) if ordinary || !valid => "untracked",
            Some(f) if f.stamp == hold.source => "same",
            Some(_) => "different",
        };
        {
            let q = self.1.buffer.lock();
            if q.closing || !q.pending.is_empty() {
                return blocked(
                    post,
                    "busy",
                    file_state,
                    "还有日志等待写入或正在退出，请稍后重新核查。",
                );
            }
        }
        let checked = if valid {
            hold.batch
                .as_deref()
                .map(|data| plan(&tx, data))
                .transpose()
        } else {
            Err(review())
        };
        let damaged = checked.is_err();
        let plan = checked.ok().flatten().unwrap_or_default();
        let disabled = state(&tx, "proxySettings")?["logRequests"] == false;
        let (status, message) = if damaged {
            (
                "damaged",
                "隔离数据未通过校验，不能恢复。若原位置仍有文件，请先移开并保管，再确认是否仅放弃库内隔离记录。",
            )
        } else if hold.consumed() {
            (
                "consumed",
                "上次暂存已处理，不会再次导入。可清理核对一致的原件及残留标记，不删除已入库日志或后来文件。",
            )
        } else if hold.batch.is_none() {
            (
                "cleared",
                "原库历史已清空或代次已变，不再恢复。可确认清理核对一致的残留，后来文件不会被删除。",
            )
        } else if file_state == "different" {
            (
                "different",
                "原位置是另一文件，未导入或改动。要恢复旧批次，请先移开后来文件并重新核查；放弃只会删除旧隔离记录。",
            )
        } else if disabled {
            (
                "disabled",
                "请求日志已关闭，不会导入。可放弃这批记录，或启用日志后重新核查。",
            )
        } else if plan.conflict {
            (
                "conflict",
                "有相同编号但内容或归属不同的记录，不会覆盖或合并。可确认放弃这批暂存。",
            )
        } else if plan.full {
            (
                "capacity",
                "剩余位置不足，不会挤掉已有日志。可确认放弃这批暂存。",
            )
        } else if !hold.witnessed || !any_rows(&tx)? {
            (
                "ambiguous",
                "暂存缺少可核对的原库见证，无法判定是否曾清空。恢复可能让旧记录重新出现。",
            )
        } else {
            (
                "ready",
                "已核对内容、归属和余量，可重试恢复。相同记录不会重复入账。",
            )
        };
        let can_restore = matches!(status, "ready" | "ambiguous");
        let can_discard = !damaged || file.is_none();
        // 与日志快照分域。库内外写入、批次、开关和文件身份均参与判等，跨实例不能复用。
        let mut mac = Hmac::<Sha256>::new_from_slice(self.1.snapshot_key.get_or_init(rand::random))
            .expect("核查密钥长度固定");
        let version: i64 = tx.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        mac.update(b"pending-review-v1");
        mac.update(&[selected.map_or(0, |i| (i + 1) as u8)]);
        extras.token(&mut mac);
        if selected.is_some() {
            match primary_stamp {
                Some(Some(stamp)) => {
                    mac.update(&[1]);
                    mac.update(&stamp);
                }
                Some(None) => mac.update(&[0]),
                None => mac.update(&[2]),
            }
        }
        mac.update(&version.to_le_bytes());
        mac.update(&tx.total_changes().to_le_bytes());
        mac.update(&hold.seal);
        mac.update(&hold.source);
        mac.update(&[u8::from(disabled), u8::from(hold.batch.is_some())]);
        if let Some(data) = &hold.batch {
            mac.update(&seal(&hold.source, hold.witnessed, data));
        }
        if let Some(file) = &file {
            mac.update(&file.stamp);
        }
        mac.update(&[u8::from(ordinary)]);
        mac.update(file_state.as_bytes());
        mac.update(status.as_bytes());
        let revision = hex::encode(mac.finalize().into_bytes());
        let Some((action, expected)) = request else {
            return Ok(
                json!({"version":1,"state":status,"count":plan.count,"fileState":file_state,
                "canRestore":can_restore,"canDiscard":can_discard,"message":message,
                "revision":if can_discard { revision.as_str() } else { "" }}),
            );
        };
        if revision != expected {
            return Err(stale());
        }
        let restore = match action {
            "restore" if can_restore => true,
            "discard" if can_discard => false,
            _ => {
                return Err(Error::new(
                    403,
                    "REVIEW_REQUIRED",
                    "当前核查结果不允许执行此操作。",
                ));
            }
        };
        if restore {
            import(&tx, &plan)?;
        }
        if selected.is_none() && read_slot(&tx)?.as_ref() != (!ordinary).then_some(&hold)
            || selected.is_some()
                && files::pending_snapshot(core)
                    .ok()
                    .map(|f| f.map(|v| v.stamp))
                    != primary_stamp
            || extra::Inventory::scan(&tx, core)? != extras
            || !self.1.buffer.lock().pending.is_empty()
            || core.shutdown.is_cancelled()
        {
            return Err(stale());
        }
        if let Some(index) = selected {
            let waiting = extras.decide(&db.conn, tx, core, index)? || remaining;
            self.1.buffer.lock().recovery_failed = waiting;
            return Ok(
                json!({"ok":true,"action":action,"pendingRecoveryError":waiting,
                "visibleChanged":restore&&!plan.missing.is_empty()}),
            );
        }
        if ordinary {
            if files::pending_snapshot(core)?.is_none_or(|f| f.stamp != hold.source) {
                return Err(stale());
            }
            let receipt = consume(&tx, hold.source)?;
            #[cfg(test)]
            super::super::clear_tests::cut("普通核查待提交");
            tx.commit()?;
            #[cfg(test)]
            super::super::clear_tests::cut("普通核查已提交");
            // 已核准的决定与凭据同库提交，不能把随后清理原件失败误报为本次确认未生效。
            let waiting = recover(&db.conn, core, &receipt).is_err() || remaining;
            self.1.buffer.lock().recovery_failed = waiting;
            return Ok(
                json!({"ok":true,"action":action,"pendingRecoveryError":waiting,
                "visibleChanged":restore&&!plan.missing.is_empty()}),
            );
        }
        remove(&tx)?;
        let separate = file_state == "different";
        #[cfg(test)]
        super::super::clear_tests::cut(if restore {
            "手动恢复待提交"
        } else {
            "手动放弃待提交"
        });
        if separate {
            // 放弃旧批次不是授权清空后来文件。二次核对后只提交本库变更。
            if files::pending_snapshot(core)?.map(|f| f.stamp) != file.as_ref().map(|f| f.stamp) {
                return Err(stale());
            }
            tx.commit()?;
        } else {
            commit(&db.conn, tx, core, file.as_ref(), Some(&hold))?;
        }
        #[cfg(test)]
        super::super::clear_tests::cut(if restore {
            "手动恢复已提交"
        } else {
            "手动放弃已提交"
        });
        let separate = separate || remaining;
        self.1.buffer.lock().recovery_failed = separate;
        Ok(
            json!({"ok":true,"action":action,"pendingRecoveryError":separate,
            "visibleChanged":restore&&!plan.missing.is_empty()}),
        )
    }
}
