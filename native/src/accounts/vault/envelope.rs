//! macOS 钥匙串只保存本应用随机生成的密钥，受保护内容沿用账号库的原子替换与备份策略。
use super::{Error, MAGIC, Result, UNAVAILABLE};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use zeroize::Zeroizing;

const NONCE: usize = 24;

pub(super) fn new_key() -> Result<Zeroizing<Vec<u8>>> {
    let mut key = Zeroizing::new(vec![0; 32]);
    rand::rngs::OsRng
        .try_fill_bytes(&mut key)
        .map_err(|_| Error::conflict(UNAVAILABLE))?;
    Ok(key)
}
use rand::TryRngCore;

pub(super) fn protect(data: &[u8], encrypt: bool, key: &[u8]) -> Result<Vec<u8>> {
    let unavailable = || Error::conflict(UNAVAILABLE);
    let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(|_| unavailable())?;
    if encrypt {
        let mut nonce = [0u8; NONCE];
        rand::rngs::OsRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| unavailable())?;
        let bytes = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: data,
                    aad: MAGIC,
                },
            )
            .map_err(|_| unavailable())?;
        Ok([&nonce[..], &bytes].concat())
    } else {
        let (nonce, body) = data.split_at_checked(NONCE).ok_or_else(unavailable)?;
        cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: body,
                    aad: MAGIC,
                },
            )
            .map_err(|_| unavailable())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthetic_vault_roundtrip_never_needs_real_keychain() {
        let key = new_key().unwrap();
        let fixture = "仅供离线测试的合成账号数据".as_bytes();
        let bytes = protect(fixture, true, &key).unwrap();
        assert_eq!(protect(&bytes, false, &key).unwrap(), fixture);
        assert_ne!(bytes, protect(fixture, true, &key).unwrap());
        assert!(protect(&bytes[..NONCE], false, &key).is_err());
        assert!(protect(&bytes, false, &new_key().unwrap()).is_err());
    }
}
