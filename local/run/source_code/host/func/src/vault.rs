//! 主密码加密保险库（Argon2id + AES-256-GCM 信封加密 + Zeroizing 内存清零）。
//! 主密码绝不落盘，数据库仅存随机盐、KDF 参数与被 KEK 包裹的 DEK。

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::RngCore;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub const ENC_TAG: &str = "enc1:";
const DEK_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const SALT_LEN: usize = 16;

pub const ARGON_M_KIB: u32 = 65_536;
pub const ARGON_T: u32 = 3;
pub const ARGON_P: u32 = 1;

const SESSION_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_FAILED_ATTEMPTS: u32 = 5;
const BASE_LOCKOUT_SECS: u64 = 30;
const MAX_LOCKOUT_SECS: u64 = 900;
const WRAP_AAD_CANONICAL: &[u8] = b"easyswapcash/vault/dek/v1";
const WRAP_AAD_COMPAT: &[u8] = b"easyswapcash:dek:v1";

#[derive(Debug, Clone, Copy)]
pub struct KdfParams {
    pub m_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

pub struct PreparedVault {
    pub salt: Vec<u8>,
    pub wrapped_dek: Vec<u8>,
    pub dek: Zeroizing<[u8; DEK_LEN]>,
}

struct SessionState {
    dek: Option<Zeroizing<[u8; DEK_LEN]>>,
    expires_at: Option<Instant>,
    failed_attempts: u32,
    locked_until: Option<Instant>,
}

impl SessionState {
    fn new() -> Self {
        Self {
            dek: None,
            expires_at: None,
            failed_attempts: 0,
            locked_until: None,
        }
    }

    fn clear_dek(&mut self) {
        self.dek = None;
        self.expires_at = None;
    }

    fn check_expired(&mut self) {
        if let Some(exp) = self.expires_at {
            if Instant::now() >= exp {
                self.clear_dek();
            }
        }
    }
}

fn lock_state(state: &Mutex<SessionState>) -> std::sync::MutexGuard<'_, SessionState> {
    match state.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[derive(Clone)]
pub struct Vault {
    state: Arc<Mutex<SessionState>>,
    op_guard: Arc<tokio::sync::Mutex<()>>,
}

impl Default for Vault {
    fn default() -> Self {
        Self::new()
    }
}

impl Vault {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(SessionState::new())),
            op_guard: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub async fn lock_op(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.op_guard.lock().await
    }

    pub fn retry_after(&self) -> Option<u64> {
        let mut s = lock_state(&self.state);
        if let Some(until) = s.locked_until {
            let now = Instant::now();
            if now < until {
                return Some((until - now).as_secs().max(1));
            }
            s.locked_until = None;
            s.failed_attempts = 0;
        }
        None
    }

    fn record_failure(&self) {
        let mut s = lock_state(&self.state);
        s.failed_attempts = s.failed_attempts.saturating_add(1);
        if s.failed_attempts >= MAX_FAILED_ATTEMPTS {
            let exp = (s.failed_attempts - MAX_FAILED_ATTEMPTS).min(5);
            let secs = (BASE_LOCKOUT_SECS << exp).min(MAX_LOCKOUT_SECS);
            s.locked_until = Some(Instant::now() + Duration::from_secs(secs));
        }
    }

    fn reset_failures(&self) {
        let mut s = lock_state(&self.state);
        s.failed_attempts = 0;
        s.locked_until = None;
    }

    pub fn activate_dek(&self, dek: Zeroizing<[u8; DEK_LEN]>) {
        let mut s = lock_state(&self.state);
        s.dek = Some(dek);
        s.expires_at = Some(Instant::now() + SESSION_TTL);
        s.failed_attempts = 0;
        s.locked_until = None;
    }

    pub fn lock(&self) {
        let mut s = lock_state(&self.state);
        s.clear_dek();
    }

    pub fn remaining(&self) -> Option<u64> {
        let mut s = lock_state(&self.state);
        s.check_expired();
        let exp = s.expires_at?;
        Some(exp.saturating_duration_since(Instant::now()).as_secs())
    }

    pub fn with_dek<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&[u8; DEK_LEN]) -> R,
    {
        let mut s = lock_state(&self.state);
        s.check_expired();
        let dek = s.dek.as_ref()?;
        let res = f(dek);
        s.expires_at = Some(Instant::now() + SESSION_TTL);
        Some(res)
    }

    pub fn prepare_setup(password: &str) -> Result<PreparedVault, String> {
        let mut salt = vec![0u8; SALT_LEN];
        let mut dek = Zeroizing::new([0u8; DEK_LEN]);
        rand::rngs::OsRng.fill_bytes(&mut salt);
        rand::rngs::OsRng.fill_bytes(&mut *dek);
        let kdf = KdfParams {
            m_kib: ARGON_M_KIB,
            t_cost: ARGON_T,
            p_cost: ARGON_P,
        };
        let kek = derive_kek(password, &salt, kdf)?;
        let wrapped_dek = wrap_dek(&kek, &dek)?;
        Ok(PreparedVault {
            salt,
            wrapped_dek,
            dek,
        })
    }

    pub fn unlock(
        &self,
        password: &str,
        salt: &[u8],
        kdf: KdfParams,
        wrapped: &[u8],
    ) -> Result<bool, String> {
        let kek = derive_kek(password, salt, kdf)?;
        match unwrap_dek(&kek, wrapped) {
            Some(dek) => {
                self.activate_dek(dek);
                Ok(true)
            }
            None => {
                self.record_failure();
                Ok(false)
            }
        }
    }

    pub fn prepare_rewrap(
        &self,
        old_pw: &str,
        new_pw: &str,
        salt: &[u8],
        kdf: KdfParams,
        wrapped: &[u8],
    ) -> Result<Option<PreparedVault>, String> {
        let old_kek = derive_kek(old_pw, salt, kdf)?;
        let Some(dek) = unwrap_dek(&old_kek, wrapped) else {
            self.record_failure();
            return Ok(None);
        };
        self.reset_failures();
        let mut new_salt = vec![0u8; SALT_LEN];
        rand::rngs::OsRng.fill_bytes(&mut new_salt);
        let new_kdf = KdfParams {
            m_kib: ARGON_M_KIB,
            t_cost: ARGON_T,
            p_cost: ARGON_P,
        };
        let new_kek = derive_kek(new_pw, &new_salt, new_kdf)?;
        let new_wrapped = wrap_dek(&new_kek, &dek)?;
        Ok(Some(PreparedVault {
            salt: new_salt,
            wrapped_dek: new_wrapped,
            dek,
        }))
    }
}

fn derive_kek(password: &str, salt: &[u8], kdf: KdfParams) -> Result<Zeroizing<[u8; DEK_LEN]>, String> {
    let params = Params::new(kdf.m_kib, kdf.t_cost, kdf.p_cost, Some(DEK_LEN))
        .map_err(|e| format!("Argon2 参数非法: {e}"))?;
    let a2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = Zeroizing::new([0u8; DEK_LEN]);
    a2.hash_password_into(password.as_bytes(), salt, &mut *out)
        .map_err(|e| format!("Argon2 派生失败: {e}"))?;
    Ok(out)
}

fn wrap_dek(kek: &[u8; DEK_LEN], dek: &[u8; DEK_LEN]) -> Result<Vec<u8>, String> {
    let cipher = Aes256Gcm::new_from_slice(kek).map_err(|_| "初始化 KEK 失败".to_string())?;
    let mut nonce = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: dek.as_slice(),
                aad: WRAP_AAD_CANONICAL,
            },
        )
        .map_err(|_| "DEK 包裹失败".to_string())?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

fn unwrap_dek(kek: &[u8; DEK_LEN], wrapped: &[u8]) -> Option<Zeroizing<[u8; DEK_LEN]>> {
    if wrapped.len() <= NONCE_LEN {
        return None;
    }
    let (nonce, ct) = wrapped.split_at(NONCE_LEN);
    let cipher = Aes256Gcm::new_from_slice(kek).ok()?;
    let pt = cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ct,
                aad: WRAP_AAD_CANONICAL,
            },
        )
        .or_else(|_| {
            cipher.decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ct,
                    aad: WRAP_AAD_COMPAT,
                },
            )
        })
        .ok()?;
    if pt.len() != DEK_LEN {
        return None;
    }
    let mut dek = Zeroizing::new([0u8; DEK_LEN]);
    dek.copy_from_slice(&pt);
    Some(dek)
}

fn wallet_aad(wallet_id: &str) -> Vec<u8> {
    format!("easyswapcash/wallet/{wallet_id}").into_bytes()
}

pub fn encrypt_secret(dek: &[u8; DEK_LEN], wallet_id: &str, plaintext: &str) -> Result<String, String> {
    let cipher = Aes256Gcm::new_from_slice(dek).map_err(|_| "初始化加密器失败".to_string())?;
    let mut nonce = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let aad = wallet_aad(wallet_id);
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext.as_bytes(),
                aad: &aad,
            },
        )
        .map_err(|_| "助记词加密失败".to_string())?;
    let mut combined = Vec::with_capacity(NONCE_LEN + ct.len());
    combined.extend_from_slice(&nonce);
    combined.extend_from_slice(&ct);
    Ok(format!("{ENC_TAG}{}", hex::encode(combined)))
}

pub fn decrypt_secret(
    dek: &[u8; DEK_LEN],
    wallet_id: &str,
    stored: &str,
) -> Result<Zeroizing<String>, String> {
    let Some(hex_str) = stored.strip_prefix(ENC_TAG) else {
        return Ok(Zeroizing::new(stored.to_string()));
    };
    let raw = hex::decode(hex_str).map_err(|_| "密文十六进制解码失败".to_string())?;
    if raw.len() <= NONCE_LEN {
        return Err("密文长度损坏".into());
    }
    let (nonce, ct) = raw.split_at(NONCE_LEN);
    let cipher = Aes256Gcm::new_from_slice(dek).map_err(|_| "初始化解密器失败".to_string())?;
    let aad = wallet_aad(wallet_id);
    let pt = cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ct,
                aad: &aad,
            },
        )
        .or_else(|_| {
            cipher.decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ct,
                    aad: wallet_id.as_bytes(),
                },
            )
        })
        .map_err(|_| "解密助记词失败（AAD 校验不匹配或密文被篡改）".to_string())?;
    let text = String::from_utf8(pt).map_err(|_| "助记词 UTF-8 解码失败".to_string())?;
    Ok(Zeroizing::new(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_envelope_encrypt_decrypt_roundtrip_and_aad_binding() {
        let vault = Vault::new();
        let prepared = Vault::prepare_setup("Master#Pass2026!").unwrap();
        vault.activate_dek(prepared.dek);

        let ct = vault
            .with_dek(|dek| encrypt_secret(dek, "wallet-1", "abbey abduct ability"))
            .unwrap()
            .unwrap();
        assert!(ct.starts_with(ENC_TAG));

        let pt = vault
            .with_dek(|dek| decrypt_secret(dek, "wallet-1", &ct))
            .unwrap()
            .unwrap();
        assert_eq!(pt.as_str(), "abbey abduct ability");

        // Wrong wallet_id (AAD mismatch) must fail decryption
        let wrong_aad = vault
            .with_dek(|dek| decrypt_secret(dek, "wallet-2", &ct))
            .unwrap();
        assert!(wrong_aad.is_err());

        // Locking immediately erases in-memory DEK
        vault.lock();
        assert!(vault.remaining().is_none());
        assert!(vault.with_dek(|_| ()).is_none());

        // Unlock with wrong password fails, right password succeeds
        let kdf = KdfParams {
            m_kib: ARGON_M_KIB,
            t_cost: ARGON_T,
            p_cost: ARGON_P,
        };
        assert!(!vault.unlock("wrong-pass", &prepared.salt, kdf, &prepared.wrapped_dek).unwrap());
        assert!(vault
            .unlock("Master#Pass2026!", &prepared.salt, kdf, &prepared.wrapped_dek)
            .unwrap());
        assert!(vault.remaining().is_some());
    }

    #[test]
    fn vault_rewrap_preserves_existing_ciphertext_and_throttles_bruteforce() {
        let vault = Vault::new();
        let prepared = Vault::prepare_setup("OldSecret#1").unwrap();
        vault.activate_dek(prepared.dek);
        let ct = vault
            .with_dek(|dek| encrypt_secret(dek, "w-9", "seed words here"))
            .unwrap()
            .unwrap();

        let kdf = KdfParams {
            m_kib: ARGON_M_KIB,
            t_cost: ARGON_T,
            p_cost: ARGON_P,
        };
        let rewrapped = vault
            .prepare_rewrap("OldSecret#1", "NewSecret#2", &prepared.salt, kdf, &prepared.wrapped_dek)
            .unwrap()
            .unwrap();
        vault.activate_dek(rewrapped.dek);
        vault.lock();

        assert!(vault
            .unlock("NewSecret#2", &rewrapped.salt, kdf, &rewrapped.wrapped_dek)
            .unwrap());
        let pt = vault
            .with_dek(|dek| decrypt_secret(dek, "w-9", &ct))
            .unwrap()
            .unwrap();
        assert_eq!(pt.as_str(), "seed words here");

        for _ in 0..MAX_FAILED_ATTEMPTS {
            let _ok = vault
                .unlock("bad", &rewrapped.salt, kdf, &rewrapped.wrapped_dek)
                .unwrap();
        }
        assert!(vault.retry_after().is_some());
    }
}
