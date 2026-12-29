use aes_gcm::aead::{Aead, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use directories::ProjectDirs;
use rand::RngCore;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const ENC_PREFIX: &str = "enc:v1:";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;

static MASTER_KEY: OnceLock<[u8; KEY_LEN]> = OnceLock::new();

fn master_key_path() -> PathBuf {
    if let Some(proj_dirs) = ProjectDirs::from("com", "rust-mssh", "rust-mssh") {
        let dir = proj_dirs.data_local_dir();
        let _ = fs::create_dir_all(dir);
        return dir.join("master.key");
    }
    PathBuf::from(".rust-mssh-master.key")
}

fn load_or_create_key_at(path: &Path) -> Result<[u8; KEY_LEN]> {
    if path.exists() {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("读取主密钥失败: {}", path.display()))?;
        let bytes = BASE64
            .decode(raw.trim())
            .context("主密钥格式损坏")?;
        if bytes.len() == KEY_LEN {
            let mut key = [0u8; KEY_LEN];
            key.copy_from_slice(&bytes);
            return Ok(key);
        }
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let mut key = [0u8; KEY_LEN];
    OsRng.fill_bytes(&mut key);
    let encoded = BASE64.encode(key);
    fs::write(path, encoded)
        .with_context(|| format!("写入主密钥失败: {}", path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }

    Ok(key)
}

fn get_master_key() -> Result<[u8; KEY_LEN]> {
    if let Some(k) = MASTER_KEY.get() {
        return Ok(*k);
    }
    let path = master_key_path();
    let key = load_or_create_key_at(&path)?;
    let _ = MASTER_KEY.set(key);
    Ok(key)
}

pub fn is_encrypted(val: &str) -> bool {
    val.starts_with(ENC_PREFIX)
}

pub fn encrypt_with_key(plaintext: &str, key: &[u8; KEY_LEN]) -> Result<String> {
    if plaintext.is_empty() || is_encrypted(plaintext) {
        return Ok(plaintext.to_string());
    }
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| anyhow!("初始化 AES-256-GCM 失败: {e}"))?;
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(nonce, plaintext.as_bytes())
        .map_err(|e| anyhow!("加密凭据失败: {e}"))?;

    let mut combined = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&ciphertext);

    Ok(format!("{ENC_PREFIX}{}", BASE64.encode(combined)))
}

pub fn decrypt_with_key(stored: &str, key: &[u8; KEY_LEN]) -> Result<String> {
    if stored.is_empty() {
        return Ok(String::new());
    }
    let Some(b64) = stored.strip_prefix(ENC_PREFIX) else {
        // Legacy plaintext secret — returned as-is for automatic migration on next save
        return Ok(stored.to_string());
    };
    let combined = BASE64
        .decode(b64.trim())
        .context("解码加密凭据失败")?;
    if combined.len() <= NONCE_LEN {
        return Err(anyhow!("加密凭据长度无效"));
    }
    let (nonce_bytes, ciphertext) = combined.split_at(NONCE_LEN);
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| anyhow!("初始化 AES-256-GCM 失败: {e}"))?;
    let plain_bytes = cipher
        .decrypt(Nonce::from_slice(nonce_bytes), ciphertext)
        .map_err(|_| anyhow!("解密凭据失败（密钥不匹配或密文已被篡改）"))?;
    String::from_utf8(plain_bytes).context("解密后的凭据不是有效 UTF-8")
}

pub fn encrypt_secret(plaintext: &str) -> Result<String> {
    let key = get_master_key()?;
    encrypt_with_key(plaintext, &key)
}

pub fn decrypt_secret(stored: &str) -> Result<String> {
    let key = get_master_key()?;
    decrypt_with_key(stored, &key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encrypt_decrypt_roundtrip_and_random_nonce() {
        let key = [0x42u8; KEY_LEN];
        let secret = "P@ss,word!中文123";
        let c1 = encrypt_with_key(secret, &key).unwrap();
        let c2 = encrypt_with_key(secret, &key).unwrap();

        assert!(is_encrypted(&c1));
        assert!(!c1.contains(secret));
        assert_ne!(c1, c2, "random nonce should yield unique ciphertexts");
        assert_eq!(decrypt_with_key(&c1, &key).unwrap(), secret);
        assert_eq!(decrypt_with_key(&c2, &key).unwrap(), secret);
    }

    #[test]
    fn test_tampered_ciphertext_fails_gcm_auth() {
        let key = [0x11u8; KEY_LEN];
        let mut enc = encrypt_with_key("super-secret", &key).unwrap();
        // Flip last char
        let last = enc.pop().unwrap();
        enc.push(if last == 'A' { 'B' } else { 'A' });
        assert!(decrypt_with_key(&enc, &key).is_err());
    }

    #[test]
    fn test_legacy_plaintext_passes_through_for_migration() {
        let key = [0x22u8; KEY_LEN];
        assert_eq!(decrypt_with_key("plain-old-pass", &key).unwrap(), "plain-old-pass");
        assert_eq!(decrypt_with_key("", &key).unwrap(), "");
    }
}
