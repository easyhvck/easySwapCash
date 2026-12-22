use super::{err_resp, ok_envelope, AppRuntime};
use crate::vault::{encrypt_secret, KdfParams, Vault, ARGON_M_KIB, ARGON_P, ARGON_T};
use easyswapcash_local_shared::{
    HostRpcResp, VaultChangePasswordData, VaultSetupData, VaultStatus, VaultUnlockData,
};

impl AppRuntime {
    pub(super) async fn vault_status(&self) -> HostRpcResp {
        let initialized = match self.db.load_vault_meta().await {
            Ok(meta) => meta.is_some(),
            Err(e) => return err_resp(500, e),
        };
        let rem = self.vault.remaining();
        let retry = self.vault.retry_after();
        ok_envelope(VaultStatus {
            initialized,
            unlocked: rem.is_some(),
            remaining_secs: rem.unwrap_or(0),
            retry_after: retry.unwrap_or(0),
        })
    }

    pub(super) async fn vault_setup(&self, password: String) -> HostRpcResp {
        let pw = password.trim().to_string();
        if pw.chars().count() < 8 {
            return err_resp(400, "主密码长度至少 8 个字符");
        }
        let _op = self.vault.lock_op().await;
        match self.db.load_vault_meta().await {
            Ok(Some(_)) => return err_resp(409, "保险库已初始化，请使用解锁或修改密码"),
            Ok(None) => {}
            Err(e) => return err_resp(500, e),
        }

        let prepared = match tokio::task::spawn_blocking(move || Vault::prepare_setup(&pw)).await {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => return err_resp(500, e),
            Err(e) => return err_resp(500, format!("保险库初始化任务异常: {e}")),
        };

        let _tx_lock = self.db.lock_tx().await;
        if let Err(e) = self.db.begin_immediate().await {
            return err_resp(500, e);
        }

        if let Err(e) = self
            .db
            .insert_vault_meta_strict(
                &prepared.salt,
                ARGON_M_KIB,
                ARGON_T,
                ARGON_P,
                &prepared.wrapped_dek,
            )
            .await
        {
            self.db.rollback_tx().await;
            return err_resp(500, e);
        }
        self.vault.activate_dek(prepared.dek);

        let mut migrated = 0usize;
        let unencrypted = match self.db.list_unencrypted_wallets().await {
            Ok(ws) => ws,
            Err(e) => {
                self.db.rollback_tx().await;
                self.vault.lock();
                return err_resp(500, e);
            }
        };
        for (wid, plain) in unencrypted {
            match self.vault.with_dek(|dek| encrypt_secret(dek, &wid, &plain)) {
                Some(Ok(enc)) => {
                    if let Err(e) = self.db.update_wallet_secret(&wid, &enc).await {
                        self.db.rollback_tx().await;
                        self.vault.lock();
                        return err_resp(500, e);
                    }
                    migrated += 1;
                }
                Some(Err(e)) => {
                    self.db.rollback_tx().await;
                    self.vault.lock();
                    return err_resp(500, e);
                }
                None => {
                    self.db.rollback_tx().await;
                    return err_resp(500, "保险库会话意外失效");
                }
            }
        }
        if let Err(e) = self.db.commit_tx().await {
            self.db.rollback_tx().await;
            self.vault.lock();
            return err_resp(500, e);
        }
        self.db
            .record_audit("VAULT_SETUP", &format!("migrated={migrated}"))
            .await;
        ok_envelope(VaultSetupData {
            initialized: true,
            unlocked: true,
            migrated,
        })
    }

    pub(super) async fn vault_unlock(&self, password: String) -> HostRpcResp {
        let _op = self.vault.lock_op().await;
        if let Some(sec) = self.vault.retry_after() {
            return err_resp(429, format!("密码错误次数过多，请 {sec} 秒后再试"));
        }
        let meta = match self.db.load_vault_meta().await {
            Ok(Some(m)) => m,
            Ok(None) => return err_resp(400, "保险库尚未初始化"),
            Err(e) => return err_resp(500, e),
        };
        let vault_c = self.vault.clone();
        let kdf = KdfParams {
            m_kib: meta.kdf_m,
            t_cost: meta.kdf_t,
            p_cost: meta.kdf_p,
        };
        let ok = match tokio::task::spawn_blocking(move || {
            vault_c.unlock(&password, &meta.salt, kdf, &meta.wrapped_dek)
        })
        .await
        {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => return err_resp(500, e),
            Err(e) => return err_resp(500, format!("解锁任务异常: {e}")),
        };
        if !ok {
            self.db.record_audit("VAULT_UNLOCK_FAIL", "wrong password").await;
            return err_resp(403, "主密码错误");
        }
        self.db.record_audit("VAULT_UNLOCK_OK", "unlocked").await;
        ok_envelope(VaultUnlockData {
            unlocked: true,
            remaining_secs: self.vault.remaining().unwrap_or(0),
        })
    }

    pub(super) async fn vault_change_password(
        &self,
        old_password: String,
        new_password: String,
    ) -> HostRpcResp {
        let new_pw = new_password.trim().to_string();
        if new_pw.chars().count() < 8 {
            return err_resp(400, "新主密码长度至少 8 个字符");
        }
        let _op = self.vault.lock_op().await;
        if let Some(sec) = self.vault.retry_after() {
            return err_resp(429, format!("密码错误次数过多，请 {sec} 秒后再试"));
        }
        let meta = match self.db.load_vault_meta().await {
            Ok(Some(m)) => m,
            Ok(None) => return err_resp(400, "保险库尚未初始化"),
            Err(e) => return err_resp(500, e),
        };
        let vault_c = self.vault.clone();
        let kdf = KdfParams {
            m_kib: meta.kdf_m,
            t_cost: meta.kdf_t,
            p_cost: meta.kdf_p,
        };
        let rewrapped = match tokio::task::spawn_blocking(move || {
            vault_c.prepare_rewrap(&old_password, &new_pw, &meta.salt, kdf, &meta.wrapped_dek)
        })
        .await
        {
            Ok(Ok(Some(p))) => p,
            Ok(Ok(None)) => {
                self.db
                    .record_audit("VAULT_REWRAP_FAIL", "wrong old password")
                    .await;
                return err_resp(403, "原主密码错误");
            }
            Ok(Err(e)) => return err_resp(500, e),
            Err(e) => return err_resp(500, format!("修改密码任务异常: {e}")),
        };

        if let Err(e) = self
            .db
            .save_vault_meta(
                &rewrapped.salt,
                ARGON_M_KIB,
                ARGON_T,
                ARGON_P,
                &rewrapped.wrapped_dek,
            )
            .await
        {
            return err_resp(500, e);
        }
        self.vault.activate_dek(rewrapped.dek);
        self.db.record_audit("VAULT_REWRAP_OK", "password rotated").await;
        ok_envelope(VaultChangePasswordData { changed: true })
    }
}
