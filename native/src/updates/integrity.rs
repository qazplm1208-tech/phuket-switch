//! 只记当前安装目标已经失败的完整校验次数。记录不参与验签、安装授权或设置导出。
use super::{Issue, Mode, Offer, Outcome, Platform, feed, storage};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

pub(super) const PAUSED: &str = "连续两次未通过完整性校验，已暂停此安装包的自动下载，可手动重试。";
const FILE: &str = "integrity-v1.bin";
const LIMIT: u8 = 2;

#[derive(Default, Clone, Copy)]
pub(super) struct Failures {
    target: Option<[u8; 32]>,
    count: u8,
}

fn fingerprint(offer: &Offer) -> Option<[u8; 32]> {
    let file = offer.file.as_ref()?;
    // 长度分隔版本和文件名，发布标题、说明、请求入口均不属于目标身份。
    let mut hash = Sha256::new();
    for field in [&offer.version, &file.name] {
        hash.update((field.len() as u64).to_le_bytes());
        hash.update(field.as_bytes());
    }
    hash.update(file.size.to_le_bytes());
    hash.update(file.digest);
    Some(hash.finalize().into())
}

fn path(data: &Path) -> Outcome<PathBuf> {
    if !data.is_absolute() {
        return Err(Issue::storage());
    }
    storage::directory(data)?;
    let root = data.join("native-updates");
    storage::directory(&root)?;
    Ok(root.join(FILE))
}

impl Failures {
    fn load(data: &Path) -> Option<Self> {
        let file = path(data).ok()?;
        if storage::size(&file).ok()? != Some(33) {
            return None;
        }
        let bytes = storage::read(&file, 33).ok()?;
        let (&count, raw) = bytes.split_first()?;
        if !(1..=LIMIT).contains(&count) {
            return None;
        }
        Some(Self {
            target: Some(raw.try_into().ok()?),
            count,
        })
    }

    // 只在选择正式安装目标时读一次；空缓存不建目录，轮询不碰磁盘。
    pub(super) fn select(&mut self, data: &Path, platform: &Platform, offer: &Offer) {
        if platform.mode != Mode::Nsis
            || !feed::eligible(&offer.version, &platform.current)
            || offer
                .file
                .as_ref()
                .is_none_or(|file| file.name != platform.name(&offer.version))
        {
            return;
        }
        let key = fingerprint(offer);
        if self.target.is_none() {
            *self = Self::load(data).unwrap_or_default();
        }
        if self.target != key {
            if self.count != 0 {
                let _ = path(data).and_then(|file| storage::remove(&file));
            }
            self.target = key;
            self.count = 0;
        }
    }

    pub(super) fn paused(&self, offer: &Offer) -> bool {
        self.count == LIMIT && self.target == fingerprint(offer)
    }

    // 只处理 prepare 的最终结果，内部坏块、分段失败及其成功回退不单独计次。
    pub(super) fn finish(&mut self, verified: bool) -> Option<Self> {
        self.target?;
        let next = if verified {
            0
        } else {
            (self.count + 1).min(LIMIT)
        };
        if self.count == next {
            return None;
        }
        self.count = next;
        Some(*self)
    }

    // 持任务门、释放状态锁后才写。只在现有更新缓存内原子替换；写失败仍保留内存保护。
    pub(super) fn persist(self, data: &Path) -> Outcome<()> {
        let file = path(data)?;
        if self.count == 0 {
            return storage::remove(&file);
        }
        storage::size(&file)?; // 拒绝已有的重解析点、多硬链接和非普通文件
        let mut temp = tempfile::Builder::new()
            .prefix(".integrity-")
            .tempfile_in(file.parent().ok_or_else(Issue::storage)?)?;
        temp.write_all(&[self.count])?;
        temp.write_all(&self.target.ok_or_else(Issue::storage)?)?;
        temp.as_file().sync_all()?;
        temp.persist(file).map_err(|_| Issue::storage())?;
        Ok(())
    }
}
