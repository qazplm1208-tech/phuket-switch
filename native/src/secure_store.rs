//! 系统加密存储。反馈草稿和网站会话使用不同的用途标识，禁止明文回退。
use crate::{Error, Result};

#[derive(Clone, Copy)]
pub(crate) enum Purpose {
    Feedback,
    NewApi,
}

impl Purpose {
    pub(crate) const fn label(self) -> &'static [u8] {
        match self {
            Self::Feedback => b"PhuketSwitch/FeedbackDraft:1\0",
            Self::NewApi => b"PhuketSwitch/NewApiSession:1\0",
        }
    }
}

fn unavailable() -> Error {
    Error::conflict("当前系统用户的本机安全存储不可用。")
}

#[cfg(windows)]
pub(crate) fn protect(kind: Purpose, data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    let blob = |bytes: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
    if data.is_empty() || data.len() > u32::MAX as usize {
        return Err(unavailable());
    }
    let input = blob(data);
    let purpose = blob(kind.label());
    let mut output = CRYPT_INTEGER_BLOB::default();
    // 不启用机器范围；由当前系统用户的 DPAPI 保护。用途参数只做域隔离，不是密钥。
    // 两个只读切片的生命周期覆盖同步调用，输出由系统分配，使用后只释放一次。
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                null(),
                &purpose,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                &purpose,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(unavailable());
    }
    unsafe {
        let bytes = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let result = bytes.to_vec();
        if !encrypt {
            for byte in bytes {
                std::ptr::write_volatile(byte, 0);
            }
        }
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

#[cfg(any(test, target_os = "macos"))]
fn envelope(kind: Purpose, data: &[u8], encrypt: bool, key: &[u8]) -> Result<Vec<u8>> {
    use chacha20poly1305::{
        KeyInit, XChaCha20Poly1305, XNonce,
        aead::{Aead, Payload},
    };
    use rand::TryRngCore;
    let cipher = XChaCha20Poly1305::new_from_slice(key).map_err(|_| unavailable())?;
    if encrypt {
        let mut nonce = [0_u8; 24];
        rand::rngs::OsRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| unavailable())?;
        let sealed = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: data,
                    aad: kind.label(),
                },
            )
            .map_err(|_| unavailable())?;
        Ok([nonce.as_slice(), &sealed].concat())
    } else {
        let (nonce, body) = data.split_at_checked(24).ok_or_else(unavailable)?;
        cipher
            .decrypt(
                XNonce::from_slice(nonce),
                Payload {
                    msg: body,
                    aad: kind.label(),
                },
            )
            .map_err(|_| unavailable())
    }
}

#[cfg(all(target_os = "macos", not(test)))]
pub(crate) fn protect(kind: Purpose, data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use rand::TryRngCore;
    use security_framework::os::macos::keychain::SecKeychain;
    use security_framework_sys::base::{errSecDuplicateItem, errSecItemNotFound};
    use zeroize::Zeroizing;

    let (service, account) = match kind {
        Purpose::Feedback => (
            "com.phuketcore.switch.native.feedback",
            "Phuket Switch Native · 反馈草稿 v1",
        ),
        Purpose::NewApi => (
            "com.phuketcore.switch.native.newapi",
            "Phuket Switch Native · 网站登录 v1",
        ),
    };
    let chain = SecKeychain::default().map_err(|_| unavailable())?;
    let get = || {
        chain
            .find_generic_password(service, account)
            .map(|(value, _)| Zeroizing::new(value.as_ref().to_owned()))
    };
    let key = match get() {
        Ok(key) => key,
        Err(e) if encrypt && e.code() == errSecItemNotFound => {
            let mut key = Zeroizing::new(vec![0_u8; 32]);
            rand::rngs::OsRng
                .try_fill_bytes(&mut key)
                .map_err(|_| unavailable())?;
            match chain.add_generic_password(service, account, key.as_ref()) {
                Ok(()) => key,
                Err(e) if e.code() == errSecDuplicateItem => get().map_err(|_| unavailable())?,
                Err(_) => return Err(unavailable()),
            }
        }
        Err(_) => return Err(unavailable()),
    };
    envelope(kind, data, encrypt, &key)
}

#[cfg(all(not(test), not(any(windows, target_os = "macos"))))]
pub(crate) fn protect(_: Purpose, _: &[u8], _: bool) -> Result<Vec<u8>> {
    Err(unavailable())
}

// 非 Windows 单元测试只用进程内随机密钥，绝不访问本机钥匙串。
#[cfg(all(test, not(windows)))]
pub(crate) fn protect(kind: Purpose, data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    static KEY: std::sync::LazyLock<[u8; 32]> = std::sync::LazyLock::new(rand::random);
    envelope(kind, data, encrypt, &*KEY)
}

#[cfg(test)]
#[test]
fn feedback_envelope_rejects_wrong_key_and_modified_data() {
    let key: [u8; 32] = rand::random();
    let plain = "仅供本机测试的合成正文".as_bytes();
    let mut sealed = envelope(Purpose::Feedback, plain, true, &key).unwrap();
    assert_ne!(
        envelope(Purpose::Feedback, plain, true, &key).unwrap(),
        sealed
    );
    assert_eq!(
        envelope(Purpose::Feedback, &sealed, false, &key).unwrap(),
        plain
    );
    assert!(envelope(Purpose::Feedback, &sealed, false, &[0; 32]).is_err());
    assert!(envelope(Purpose::Feedback, &sealed[..23], false, &key).is_err());
    assert!(envelope(Purpose::NewApi, &sealed, false, &key).is_err());
    sealed[26] ^= 1;
    assert!(envelope(Purpose::Feedback, &sealed, false, &key).is_err());
}
