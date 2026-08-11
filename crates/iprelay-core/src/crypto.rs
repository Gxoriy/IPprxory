//! 上游代理密码的静态加密（AES-256-GCM）。
//!
//! 密钥来自配置 `security.master_key`（任意长度字符串，经 SHA-256 派生 32 字节）。
//! 落盘格式：`v1:` + base64(nonce(12) || ciphertext||tag)

use crate::{Error, Result};
use aes_gcm::aead::{Aead, KeyInit, OsRng};
use aes_gcm::{AeadCore, Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use sha2::{Digest, Sha256};

const PREFIX: &str = "v1:";

#[derive(Clone)]
pub struct Cipher {
    key: Key<Aes256Gcm>,
}

impl std::fmt::Debug for Cipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cipher(***)")
    }
}

impl Cipher {
    pub fn from_master_key(master: &str) -> Self {
        let mut h = Sha256::new();
        h.update(b"iprelay-v1|");
        h.update(master.as_bytes());
        let digest = h.finalize();
        let key = Key::<Aes256Gcm>::from_slice(&digest).to_owned();
        Cipher { key }
    }

    pub fn encrypt(&self, plaintext: &str) -> Result<String> {
        let cipher = Aes256Gcm::new(&self.key);
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let ct = cipher
            .encrypt(&nonce, plaintext.as_bytes())
            .map_err(|e| Error::Crypto(format!("加密失败: {e}")))?;
        let mut buf = Vec::with_capacity(12 + ct.len());
        buf.extend_from_slice(nonce.as_slice());
        buf.extend_from_slice(&ct);
        Ok(format!("{PREFIX}{}", B64.encode(buf)))
    }

    pub fn decrypt(&self, encoded: &str) -> Result<String> {
        let body = encoded
            .strip_prefix(PREFIX)
            .ok_or_else(|| Error::Crypto("密文缺少版本前缀".into()))?;
        let raw = B64
            .decode(body)
            .map_err(|e| Error::Crypto(format!("base64 解码失败: {e}")))?;
        if raw.len() < 13 {
            return Err(Error::Crypto("密文长度不足".into()));
        }
        let (nonce_bytes, ct) = raw.split_at(12);
        let cipher = Aes256Gcm::new(&self.key);
        let pt = cipher
            .decrypt(Nonce::from_slice(nonce_bytes), ct)
            .map_err(|e| Error::Crypto(format!("解密失败(密钥不匹配?): {e}")))?;
        String::from_utf8(pt).map_err(|e| Error::Crypto(format!("非法 UTF-8: {e}")))
    }

    /// 兼容：若不是密文（无前缀）则原样返回，便于灰度迁移
    pub fn decrypt_lenient(&self, s: &str) -> String {
        if s.starts_with(PREFIX) {
            self.decrypt(s).unwrap_or_default()
        } else {
            s.to_string()
        }
    }
}

/// 展示脱敏：保留首尾各 1 字符
pub fn mask(secret: &str) -> String {
    let n = secret.chars().count();
    match n {
        0 => String::new(),
        1..=2 => "**".to_string(),
        _ => {
            let first: String = secret.chars().take(1).collect();
            let last: String = secret.chars().skip(n - 1).collect();
            format!("{first}{}{last}", "*".repeat(n.min(8) - 2))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let c = Cipher::from_master_key("test-master-key");
        let enc = c.encrypt("s3cr3t-p@ss").unwrap();
        assert!(enc.starts_with("v1:"));
        assert_eq!(c.decrypt(&enc).unwrap(), "s3cr3t-p@ss");
    }

    #[test]
    fn wrong_key_fails() {
        let a = Cipher::from_master_key("key-a");
        let b = Cipher::from_master_key("key-b");
        let enc = a.encrypt("hello").unwrap();
        assert!(b.decrypt(&enc).is_err());
    }

    #[test]
    fn nonce_is_random() {
        let c = Cipher::from_master_key("k");
        assert_ne!(c.encrypt("same").unwrap(), c.encrypt("same").unwrap());
    }

    #[test]
    fn lenient_passthrough() {
        let c = Cipher::from_master_key("k");
        assert_eq!(c.decrypt_lenient("plain"), "plain");
    }

    #[test]
    fn masking() {
        assert_eq!(mask(""), "");
        assert_eq!(mask("ab"), "**");
        assert!(mask("password").starts_with('p'));
        assert!(mask("password").ends_with('d'));
    }
}
