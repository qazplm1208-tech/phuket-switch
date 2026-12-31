//! 保留原有反馈草稿的密文标识和密钥，不接受网站登录密文。
use crate::{
    Error, Result,
    secure_store::{self, Purpose},
};

pub(super) const MAGIC: &[u8] = Purpose::Feedback.label();

pub(super) fn protect(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    secure_store::protect(Purpose::Feedback, data, encrypt)
        .map_err(|_| Error::conflict("系统安全存储不可用，无法安全读写反馈草稿。"))
}
