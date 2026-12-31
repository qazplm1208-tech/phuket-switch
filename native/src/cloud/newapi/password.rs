//! 网站开启密码加密时使用 BA81 的公钥入口。获取或校验失败绝不回退到明文提交。
use super::{Core, Error, Result, Value, http, wire};
use aws_lc_rs::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    rsa::{OAEP_SHA256_MGF1SHA256, OaepPublicEncryptingKey, PublicEncryptingKey},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rand::TryRngCore;
use serde_json::json;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

fn failure() -> Error {
    Error::new(
        502,
        "NEW_API_ENCRYPTION",
        "未能核实站点登录公钥或完成密码加密，未提交密码。",
    )
}

fn encrypt(raw: &str, key: &Value) -> Result<String> {
    let kid = key["kid"].as_str().ok_or_else(failure)?;
    let pem = key["public_key"]
        .as_str()
        .filter(|p| p.len() <= 8192)
        .ok_or_else(failure)?;
    let text = pem
        .trim()
        .strip_prefix("-----BEGIN PUBLIC KEY-----")
        .and_then(|p| p.strip_suffix("-----END PUBLIC KEY-----"))
        .ok_or_else(failure)?;
    let der = STANDARD
        .decode(text.split_ascii_whitespace().collect::<String>())
        .map_err(|_| failure())?;
    if key["enabled"] == false || kid != hex::encode(&Sha256::digest(&der)[..16]) {
        return Err(failure());
    }
    let public = PublicEncryptingKey::from_der(&der).map_err(|_| failure())?;
    if !(2048..=8192).contains(&public.key_size_bits()) {
        return Err(failure());
    }
    let key = OaepPublicEncryptingKey::new(public).map_err(|_| failure())?;
    let alg = &OAEP_SHA256_MGF1SHA256;
    let mut buf = vec![0; key.ciphertext_size()];
    if raw.len() <= key.max_plaintext_size(alg) {
        return Ok(STANDARD.encode(
            key.encrypt(alg, raw.as_bytes(), &mut buf, None)
                .map_err(|_| failure())?,
        ));
    }
    // 长口令沿用网站的 v2 信封，单次使用的对称密钥和随机数不复用。
    let mut secret = Zeroizing::new([0u8; 32]);
    let mut nonce = [0u8; 12];
    let mut rng = rand::rngs::OsRng;
    rng.try_fill_bytes(&mut *secret).map_err(|_| failure())?;
    rng.try_fill_bytes(&mut nonce).map_err(|_| failure())?;
    let wrapped = key
        .encrypt(alg, &*secret, &mut buf, Some(b"password-v2"))
        .map_err(|_| failure())?;
    let aes = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &*secret).map_err(|_| failure())?);
    let mut body = Zeroizing::new(raw.as_bytes().to_vec());
    let aad = format!("password-v2:{kid}");
    aes.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(aad.as_bytes()),
        &mut *body,
    )
    .map_err(|_| failure())?;
    let value = format!(
        "v2.{}.{}.{}",
        STANDARD.encode(wrapped),
        STANDARD.encode(nonce),
        STANDARD.encode(&*body)
    );
    if value.len() > 4096 {
        return Err(Error::bad("密码超过站点加密登录长度限制。"));
    }
    Ok(value)
}

pub(super) async fn protect(core: &Core, body: &mut Value) -> Result<()> {
    let (reply, _) = wire::request(
        core,
        "GET",
        "user/login/encryption-key",
        &Value::Null,
        wire::Auth::None,
    )
    .await?;
    let key = http::unwrap_data(reply);
    let Some(Value::String(raw)) = body.as_object_mut().and_then(|obj| obj.remove("password"))
    else {
        return Err(failure());
    };
    let raw = Zeroizing::new(raw);
    body["password_encrypted"] = json!(encrypt(&raw, &key)?);
    body["encryption_key_id"] = key["kid"].clone();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::{
        encoding::{AsDer, PublicKeyX509Der},
        rsa::{KeySize, OaepPrivateDecryptingKey, PrivateDecryptingKey},
    };

    #[test]
    fn ba81_public_key_accepts_short_and_long_passwords_without_plaintext_fallback() {
        let private = PrivateDecryptingKey::generate(KeySize::Rsa2048).unwrap();
        let der = AsDer::<PublicKeyX509Der>::as_der(&private.public_key()).unwrap();
        let hash = hex::encode(&Sha256::digest(der.as_ref())[..16]);
        let mut info = json!({"enabled":true,"kid":hash,"public_key":format!("-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----",STANDARD.encode(der.as_ref()))});
        let private = OaepPrivateDecryptingKey::new(private).unwrap();
        let mut buf = vec![0; private.min_output_size()];
        let sample = "合成验证";
        let short = STANDARD.decode(encrypt(sample, &info).unwrap()).unwrap();
        assert!(
            private
                .decrypt(&OAEP_SHA256_MGF1SHA256, &short, &mut buf, None)
                .unwrap()
                == sample.as_bytes()
        );
        let long = sample.repeat(28);
        let cipher = encrypt(&long, &info).unwrap();
        let mut parts = cipher.split('.');
        assert_eq!(parts.next(), Some("v2"));
        let mut part = || STANDARD.decode(parts.next().unwrap()).unwrap();
        let wrapped = part();
        let nonce = part();
        let mut body = part();
        let k = private
            .decrypt(
                &OAEP_SHA256_MGF1SHA256,
                &wrapped,
                &mut buf,
                Some(b"password-v2"),
            )
            .unwrap();
        let aes = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, k).unwrap());
        let result = aes
            .open_in_place(
                Nonce::try_assume_unique_for_key(&nonce).unwrap(),
                Aad::from(format!("password-v2:{hash}").as_bytes()),
                &mut body,
            )
            .unwrap();
        assert!(result == long.as_bytes());
        info["kid"] = json!("无效编号");
        assert!(encrypt(sample, &info).is_err());
    }
}
