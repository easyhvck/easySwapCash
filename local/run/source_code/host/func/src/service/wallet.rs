use super::{err_resp, ok_envelope, warn_if_err, AppRuntime};
use crate::db::{now_iso_utc, NewTaskRow, NewTransactionRow, NewWalletRow};
use crate::tasks::{JobGuard, JobSpec, DUPLICATE_JOB_MSG};
use crate::vault::{decrypt_secret, encrypt_secret};
use crate::wallet_pool::Target;
use easyswapcash_local_shared::{
    AsyncJobData, HostRpcResp, MnemonicExportData, SetUsdtAddressReq, TradeWalletReq,
    UsdtBalanceData, Wallet, XmrBalanceData,
};
use rand::RngCore;
use serde_json::json;
use std::time::Duration;
use uuid::Uuid;
use zeroize::Zeroizing;

pub(super) fn random_wallet_password() -> Zeroizing<String> {
    let mut buf = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    Zeroizing::new(hex::encode(buf))
}

fn is_valid_tron_address(addr: &str) -> bool {
    addr.len() == 34
        && addr.starts_with('T')
        && addr
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() && b != b'0' && b != b'O' && b != b'I' && b != b'l')
}

pub(super) struct OpenedWalletCreds {
    pub(super) wallet: Wallet,
    pub(super) file: String,
    pub(super) password: Zeroizing<String>,
}

impl AppRuntime {
    pub(super) async fn current_daemon_height(&self) -> u64 {
        let (_, node_url) = self.active_node_pair().await;
        let extra = self.db.extra_enabled_domains().await;
        if let Ok(info) = self.monerod.get_info(&node_url, &extra).await {
            return info.height;
        }
        let nodes = self.nodes.read().await;
        let idx = *self.active_node_idx.read().await;
        nodes
            .get(idx)
            .or_else(|| nodes.first())
            .map(|n| n.height)
            .unwrap_or(0)
    }

    pub(super) async fn protect_wallet_creds(
        &self,
        wallet_id: &str,
        file: &str,
        password: &str,
    ) -> Result<String, HostRpcResp> {
        let plain = Zeroizing::new(format!("{file}:{password}"));
        let initialized = match self.db.load_vault_meta().await {
            Ok(meta) => meta.is_some(),
            Err(e) => return Err(err_resp(500, e)),
        };
        if !initialized {
            return Ok(plain.to_string());
        }
        match self.vault.with_dek(|dek| encrypt_secret(dek, wallet_id, &plain)) {
            Some(Ok(enc)) => Ok(enc),
            Some(Err(e)) => Err(err_resp(500, e)),
            None => Err(err_resp(423, "保险库已锁定，请先输入主密码解锁后再操作钱包")),
        }
    }

    pub(super) async fn decode_wallet_creds(
        &self,
        project_id: &str,
        wallet_id: &str,
    ) -> Result<OpenedWalletCreds, HostRpcResp> {
        let Some(row) = (match self
            .db
            .get_wallet_with_secret(project_id, wallet_id)
            .await
        {
            Ok(v) => v,
            Err(e) => return Err(err_resp(500, e)),
        }) else {
            return Err(err_resp(404, "钱包不存在"));
        };

        let vault_initialized = match self.db.load_vault_meta().await {
            Ok(meta) => meta.is_some(),
            Err(e) => return Err(err_resp(500, e)),
        };
        if row.private_key.starts_with(crate::vault::ENC_TAG) && self.vault.remaining().is_none() {
            return Err(err_resp(423, "保险库已锁定，请先输入主密码解锁"));
        }
        if vault_initialized && self.vault.remaining().is_none() && row.wallet.wallet_type == "xmr_trade" {
            return Err(err_resp(423, "保险库已锁定，请先输入主密码解锁交易区"));
        }

        let plain = if row.private_key.starts_with(crate::vault::ENC_TAG) {
            match self
                .vault
                .with_dek(|dek| decrypt_secret(dek, wallet_id, &row.private_key))
            {
                Some(Ok(pt)) => pt,
                Some(Err(e)) => return Err(err_resp(500, e)),
                None => return Err(err_resp(423, "保险库已锁定，请先解锁")),
            }
        } else {
            Zeroizing::new(row.private_key)
        };

        let (file, pw) = match plain.split_once(':') {
            Some((f, p)) if !f.is_empty() => (f.to_string(), Zeroizing::new(p.to_string())),
            _ => (format!("xmr_{wallet_id}"), Zeroizing::new(String::new())),
        };
        Ok(OpenedWalletCreds {
            wallet: row.wallet,
            file,
            password: pw,
        })
    }

    pub(super) async fn record_job_failure_only(
        &self,
        project_id: Option<&str>,
        job: JobGuard,
        err: &str,
    ) -> String {
        let rpc_diag = job.worker.rpc.take_last_failure();
        let job_logs = self.jobs.logs_of(job.id());
        let detail = json!({
            "job_id": job.id(),
            "worker": job.worker.index,
            "rpc_failure": rpc_diag,
            "job_logs": job_logs,
            "error": err,
        })
        .to_string();
        let msg = job.fail(err);
        self.db
            .insert_log(project_id, "error", "monero", &msg, &detail)
            .await;
        msg
    }

    pub(super) async fn record_job_failure(
        &self,
        project_id: Option<&str>,
        job: JobGuard,
        err: &str,
    ) -> HostRpcResp {
        let msg = self.record_job_failure_only(project_id, job, err).await;
        err_resp(422, msg)
    }

    pub(super) async fn prepare_worker_for_wallet(
        &self,
        job: &JobGuard,
        creds: &OpenedWalletCreds,
    ) -> Result<(), String> {
        self.wallet_pool.ensure_healthy(&job.worker).await?;
        job.worker.rpc.ping().await?;
        if let Some(prev) = self
            .wallet_pool
            .holder(&creds.file)
            .filter(|w| w.index != job.worker.index)
        {
            if let Ok(_g) = tokio::time::timeout(
                Duration::from_secs(10),
                std::sync::Arc::clone(&prev.lock).lock_owned(),
            )
            .await
            {
                if prev.rpc.open_wallet_name().as_deref() == Some(creds.file.as_str()) {
                    job.note(format!(
                        "钱包从 wallet-rpc #{} 迁移至 #{}",
                        prev.index, job.worker.index
                    ));
                    if let Err(e) = prev.rpc.close_wallet().await {
                        eprintln!("✗ [local-host] 迁移关闭旧钱包会话失败: {e}");
                    }
                }
            }
        }
        if job.worker.rpc.open_wallet_name().as_deref() != Some(creds.file.as_str()) {
            job.note(format!(
                "在 wallet-rpc #{} 打开钱包 {}",
                job.worker.index, creds.wallet.label
            ));
        }
        job.worker
            .rpc
            .open_wallet(&creds.file, &creds.password)
            .await
            .map_err(|e| {
                if e.contains("No wallet file") || e.contains("Failed to open") {
                    format!("打开钱包文件失败（请确认 wallet-dir 一致且钱包文件存在）：{e}")
                } else {
                    e
                }
            })
    }

    pub(super) async fn begin_wallet_job(
        &self,
        creds: &OpenedWalletCreds,
        dedup_key: Option<String>,
        kind: &str,
        title: impl Into<String>,
        project_id: &str,
        long: bool,
    ) -> Result<JobGuard, HostRpcResp> {
        let job = self
            .jobs
            .start(
                &self.wallet_pool,
                Target::Wallet(creds.file.clone()),
                JobSpec {
                    long,
                    dedup_key,
                    kind,
                    title: title.into(),
                    project_id: Some(project_id),
                },
            )
            .await
            .map_err(|e| {
                let code = if e == DUPLICATE_JOB_MSG { 409 } else { 502 };
                err_resp(code, e)
            })?;
        if let Err(e) = self.prepare_worker_for_wallet(&job, creds).await {
            return Err(self.record_job_failure(Some(project_id), job, &e).await);
        }
        Ok(job)
    }

    pub(super) async fn create_dirty_wallet(&self, project_id: &str) -> HostRpcResp {
        if let Err(resp) = self.ensure_project_exists(project_id).await {
            return resp;
        }
        let existing = match self.db.list_wallets(project_id).await {
            Ok(ws) => ws,
            Err(e) => return err_resp(500, e),
        };
        if let Some(w) = existing.into_iter().find(|w| w.wallet_type == "xmr_dirty") {
            return ok_envelope(AsyncJobData {
                job_id: String::new(),
                status: "done".to_string(),
                title: "源 XMR 钱包已存在".to_string(),
                message: format!("源 XMR 钱包已就绪：{}", w.address),
            });
        }

        let wallet_id = Uuid::new_v4().to_string();
        let wallet_file = format!("xmr_{wallet_id}");
        let wallet_pw = random_wallet_password();
        let stored_secret = match self
            .protect_wallet_creds(&wallet_id, &wallet_file, &wallet_pw)
            .await
        {
            Ok(s) => s,
            Err(resp) => return resp,
        };

        let title = "生成源 XMR 钱包".to_string();
        let (job_id, notify) = match self.jobs.enqueue(JobSpec {
            long: false,
            dedup_key: Some(format!("dirty:{project_id}")),
            kind: "dirty_wallet",
            title: title.clone(),
            project_id: Some(project_id),
        }) {
            Ok(v) => v,
            Err(e) => {
                let code = if e == DUPLICATE_JOB_MSG { 409 } else { 502 };
                return err_resp(code, e);
            }
        };

        let rt = self.clone();
        let pid = project_id.to_string();
        let jid = job_id.clone();
        tokio::spawn(async move {
            let job = match rt
                .jobs
                .acquire_for_enqueued(jid, notify, &rt.wallet_pool, Target::Fresh, false)
                .await
            {
                Ok(j) => j,
                Err(_) => return,
            };
            if let Err(e) = rt.wallet_pool.ensure_healthy(&job.worker).await {
                rt.record_job_failure_only(Some(&pid), job, &e).await;
                return;
            }
            if let Err(e) = job.worker.rpc.ping().await {
                rt.record_job_failure_only(Some(&pid), job, &e).await;
                return;
            }
            if let Err(e) = job
                .worker
                .rpc
                .create_wallet(&wallet_file, &wallet_pw)
                .await
            {
                rt.record_job_failure_only(Some(&pid), job, &e).await;
                return;
            }
            let address = match job.worker.rpc.get_address().await {
                Ok(a) => a,
                Err(e) => {
                    rt.record_job_failure_only(Some(&pid), job, &e).await;
                    return;
                }
            };
            warn_if_err("关闭自动刷新", job.worker.rpc.disable_auto_refresh().await);
            warn_if_err("保存新建源钱包", job.worker.rpc.store().await);

            let chain_h = rt.current_daemon_height().await;
            let restore_height = i64::try_from(chain_h).unwrap_or(0);
            match rt
                .db
                .insert_wallet(NewWalletRow {
                    id: &wallet_id,
                    project_id: &pid,
                    wallet_type: "xmr_dirty",
                    label: "源 XMR 钱包",
                    address: &address,
                    private_key: &stored_secret,
                    balance: 0.0,
                    restore_height,
                    synced_height: restore_height,
                    note: "",
                })
                .await
            {
                Ok(w) => {
                    warn_if_err(
                        "更新项目状态(dirty_created)",
                        rt.db.update_project_status(&pid, "dirty_created").await,
                    );
                    rt.db
                        .insert_log(Some(&pid), "info", "wallet", "源 XMR 钱包已生成", &w.address)
                        .await;
                    rt.db
                        .record_audit("WALLET_CREATE", &format!("project={pid} type=xmr_dirty"))
                        .await;
                    warn_if_err(
                        "记录后台任务(dirty_wallet)",
                        rt.db
                            .create_task(NewTaskRow {
                                project_id: &pid,
                                task_type: "dirty_wallet",
                                status: "completed",
                                progress: 1,
                                total: 1,
                                message: "源 XMR 钱包已生成",
                                result: &json!({ "wallet_id": w.id, "address": w.address }).to_string(),
                            })
                            .await,
                    );
                    job.ok("源 XMR 钱包已通过 monero-wallet-rpc 生成");
                }
                Err(e) => {
                    job.fail_only(&e);
                }
            }
        });

        ok_envelope(AsyncJobData {
            job_id,
            status: "queued".to_string(),
            title,
            message: "已加入后台队列，正在生成源 XMR 钱包".to_string(),
        })
    }

    pub(super) async fn create_clean_wallets(&self, project_id: &str, count: u32) -> HostRpcResp {
        if let Err(resp) = self.ensure_project_exists(project_id).await {
            return resp;
        }
        let count = count.clamp(1, 20);
        let existing = match self.db.list_wallets(project_id).await {
            Ok(ws) => ws,
            Err(e) => return err_resp(500, e),
        };
        let existing_clean = existing
            .iter()
            .filter(|w| w.wallet_type == "xmr_clean")
            .count();

        // 提前在当前上下文加密所有待创建钱包的凭证，校验保险库解锁状态
        let mut prepared = Vec::with_capacity(usize::try_from(count).unwrap_or(1));
        for idx in 1..=count {
            let wid = Uuid::new_v4().to_string();
            let wfile = format!("xmr_{wid}");
            let wpw = random_wallet_password();
            let stored = match self.protect_wallet_creds(&wid, &wfile, &wpw).await {
                Ok(s) => s,
                Err(resp) => return resp,
            };
            let label = format!(
                "目标钱包 #{}",
                existing_clean + usize::try_from(idx).unwrap_or(1)
            );
            prepared.push((wid, wfile, wpw, stored, label));
        }

        let title = format!("批量生成 {count} 个目标 XMR 钱包");
        let (job_id, notify) = match self.jobs.enqueue(JobSpec {
            long: count >= 5,
            dedup_key: Some(format!("clean:{project_id}")),
            kind: "clean_wallets",
            title: title.clone(),
            project_id: Some(project_id),
        }) {
            Ok(v) => v,
            Err(e) => {
                let code = if e == DUPLICATE_JOB_MSG { 409 } else { 502 };
                return err_resp(code, e);
            }
        };

        let rt = self.clone();
        let pid = project_id.to_string();
        let jid = job_id.clone();
        tokio::spawn(async move {
            let job = match rt
                .jobs
                .acquire_for_enqueued(jid, notify, &rt.wallet_pool, Target::Fresh, count >= 5)
                .await
            {
                Ok(j) => j,
                Err(_) => return,
            };
            if let Err(e) = rt.wallet_pool.ensure_healthy(&job.worker).await {
                rt.record_job_failure_only(Some(&pid), job, &e).await;
                return;
            }
            if let Err(e) = job.worker.rpc.ping().await {
                rt.record_job_failure_only(Some(&pid), job, &e).await;
                return;
            }

            let chain_h = rt.current_daemon_height().await;
            let restore_height = i64::try_from(chain_h).unwrap_or(0);
            let mut created_count = 0u32;
            for (i, (wallet_id, wallet_file, wallet_pw, stored_secret, label)) in
                prepared.into_iter().enumerate()
            {
                if let Err(e) = job
                    .worker
                    .rpc
                    .create_wallet(&wallet_file, &wallet_pw)
                    .await
                {
                    rt.record_job_failure_only(Some(&pid), job, &e).await;
                    return;
                }
                let address = match job.worker.rpc.get_address().await {
                    Ok(a) => a,
                    Err(e) => {
                        rt.record_job_failure_only(Some(&pid), job, &e).await;
                        return;
                    }
                };
                warn_if_err("关闭自动刷新", job.worker.rpc.disable_auto_refresh().await);
                warn_if_err("保存目标钱包", job.worker.rpc.store().await);

                match rt
                    .db
                    .insert_wallet(NewWalletRow {
                        id: &wallet_id,
                        project_id: &pid,
                        wallet_type: "xmr_clean",
                        label: &label,
                        address: &address,
                        private_key: &stored_secret,
                        balance: 0.0,
                        restore_height,
                        synced_height: restore_height,
                        note: "",
                    })
                    .await
                {
                    Ok(_) => {
                        created_count += 1;
                        let idx = i + 1;
                        let pct = (idx as f64 / f64::from(count)) * 100.0;
                        job.progress(pct, None, Some(&format!("已生成 {idx}/{count} 个目标钱包")));
                    }
                    Err(e) => {
                        job.fail_only(&e);
                        return;
                    }
                }
            }

            warn_if_err(
                "更新项目状态(clean_created)",
                rt.db.update_project_status(&pid, "clean_created").await,
            );
            rt.db
                .record_audit(
                    "WALLET_CREATE",
                    &format!("project={pid} type=xmr_clean count={created_count}"),
                )
                .await;
            warn_if_err(
                "记录后台任务(clean_wallets)",
                rt.db
                    .create_task(NewTaskRow {
                        project_id: &pid,
                        task_type: "clean_wallets",
                        status: "completed",
                        progress: created_count,
                        total: count,
                        message: &format!("已生成 {created_count} 个目标钱包"),
                        result: &json!({ "count": created_count }).to_string(),
                    })
                    .await,
            );
            job.ok(format!("已批量生成 {created_count} 个目标 XMR 钱包"));
        });

        ok_envelope(AsyncJobData {
            job_id,
            status: "queued".to_string(),
            title,
            message: format!("已加入后台队列，正在批量生成 {count} 个目标钱包"),
        })
    }

    pub(super) async fn create_trade_wallet(
        &self,
        project_id: &str,
        req: TradeWalletReq,
    ) -> HostRpcResp {
        if let Err(resp) = self.ensure_project_exists(project_id).await {
            return resp;
        }
        let existing = match self.db.list_wallets(project_id).await {
            Ok(ws) => ws,
            Err(e) => return err_resp(500, e),
        };
        let seed_opt = req
            .mnemonic
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| Zeroizing::new(s.to_string()));
        if let Some(ref m) = seed_opt {
            let wc = m.split_whitespace().count();
            if wc != 25 && wc != 16 {
                return err_resp(400, "导入的 Monero 助记词必须为 25 或 16 个英文单词");
            }
        }

        let wallet_id = Uuid::new_v4().to_string();
        let wallet_file = format!("xmr_{wallet_id}");
        let wallet_pw = random_wallet_password();
        let stored_secret = match self
            .protect_wallet_creds(&wallet_id, &wallet_file, &wallet_pw)
            .await
        {
            Ok(s) => s,
            Err(resp) => return resp,
        };

        let is_import = seed_opt.is_some();
        let label = req
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("交易钱包 #{}", existing.len() + 1));
        let note = req.note.as_deref().map(str::trim).unwrap_or("").to_string();
        let req_restore_height = req.restore_height;

        let title = if is_import {
            format!("导入交易区钱包：{label}")
        } else {
            format!("创建交易区钱包：{label}")
        };
        let (job_id, notify) = match self.jobs.enqueue(JobSpec {
            long: is_import,
            dedup_key: Some(format!("trade_wallet:{project_id}:{label}")),
            kind: "trade_wallet",
            title: title.clone(),
            project_id: Some(project_id),
        }) {
            Ok(v) => v,
            Err(e) => {
                let code = if e == DUPLICATE_JOB_MSG { 409 } else { 502 };
                return err_resp(code, e);
            }
        };

        let rt = self.clone();
        let pid = project_id.to_string();
        let jid = job_id.clone();
        tokio::spawn(async move {
            let job = match rt
                .jobs
                .acquire_for_enqueued(jid, notify, &rt.wallet_pool, Target::Fresh, is_import)
                .await
            {
                Ok(j) => j,
                Err(_) => return,
            };
            if let Err(e) = rt.wallet_pool.ensure_healthy(&job.worker).await {
                rt.record_job_failure_only(Some(&pid), job, &e).await;
                return;
            }
            if let Err(e) = job.worker.rpc.ping().await {
                rt.record_job_failure_only(Some(&pid), job, &e).await;
                return;
            }

            let chain_h = rt.current_daemon_height().await;
            let restore_h = if req_restore_height > 0 {
                req_restore_height
            } else {
                chain_h
            };

            let address = if let Some(ref sd) = seed_opt {
                job.note(format!("从区块高度 {restore_h} 恢复助记词钱包（链高 {chain_h}）"));
                let tracker = rt
                    .jobs
                    .spawn_scan_tracker(job.id(), &job.worker, restore_h, chain_h);
                let res = job
                    .worker
                    .rpc
                    .restore_wallet(&wallet_file, &wallet_pw, sd, restore_h)
                    .await;
                tracker.abort();
                match res {
                    Ok(addr) => addr,
                    Err(e) => {
                        rt.record_job_failure_only(Some(&pid), job, &e).await;
                        return;
                    }
                }
            } else {
                if let Err(e) = job
                    .worker
                    .rpc
                    .create_wallet(&wallet_file, &wallet_pw)
                    .await
                {
                    rt.record_job_failure_only(Some(&pid), job, &e).await;
                    return;
                }
                match job.worker.rpc.get_address().await {
                    Ok(addr) => addr,
                    Err(e) => {
                        rt.record_job_failure_only(Some(&pid), job, &e).await;
                        return;
                    }
                }
            };

            warn_if_err("关闭自动刷新", job.worker.rpc.disable_auto_refresh().await);
            warn_if_err("保存交易区钱包", job.worker.rpc.store().await);
            let synced_h = job.worker.rpc.get_height().await.unwrap_or(restore_h);
            let (balance, unlocked, _) = job
                .worker
                .rpc
                .get_balance_all()
                .await
                .unwrap_or((0.0, 0.0, 0));

            match rt
                .db
                .insert_wallet(NewWalletRow {
                    id: &wallet_id,
                    project_id: &pid,
                    wallet_type: "xmr_trade",
                    label: &label,
                    address: &address,
                    private_key: &stored_secret,
                    balance,
                    restore_height: i64::try_from(restore_h).unwrap_or(0),
                    synced_height: i64::try_from(synced_h).unwrap_or(0),
                    note: &note,
                })
                .await
            {
                Ok(w) => {
                    warn_if_err(
                        "同步交易钱包已解锁余额",
                        rt.db
                            .update_wallet_balance(
                                &w.id,
                                balance,
                                unlocked,
                                i64::try_from(synced_h).unwrap_or(0),
                            )
                            .await,
                    );
                    rt.db
                        .record_audit(
                            "TRADE_WALLET_CREATE",
                            &format!("project={pid} wallet={wallet_id} import={is_import}"),
                        )
                        .await;
                    job.ok(if is_import {
                        format!("交易区钱包 {label} 已导入，当前余额 {balance:.6} XMR")
                    } else {
                        format!("交易区钱包 {label} 已创建")
                    });
                }
                Err(e) => {
                    job.fail_only(&e);
                }
            }
        });

        ok_envelope(AsyncJobData {
            job_id,
            status: "queued".to_string(),
            title,
            message: if is_import {
                "已加入后台队列，正在从助记词恢复并扫描区块".to_string()
            } else {
                "已加入后台队列，正在创建交易区钱包".to_string()
            },
        })
    }

    pub(super) async fn set_usdt_address(
        &self,
        project_id: &str,
        req: SetUsdtAddressReq,
    ) -> HostRpcResp {
        if let Err(resp) = self.ensure_project_exists(project_id).await {
            return resp;
        }
        let addr = req.address.trim();
        if !is_valid_tron_address(addr) {
            return err_resp(400, "请输入有效的 TRC20 (TRON) 地址（T 开头，34 位 Base58）");
        }
        let label = req
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("USDT TRC20 监控地址");
        match self.db.upsert_usdt_wallet(project_id, addr, label).await {
            Ok(w) => {
                self.db
                    .record_audit("USDT_ADDRESS_SET", &format!("project={project_id} addr={addr}"))
                    .await;
                ok_envelope(w)
            }
            Err(e) => err_resp(500, e),
        }
    }

    pub(super) async fn get_usdt_balance(&self, project_id: &str) -> HostRpcResp {
        let wallets = match self.db.list_wallets(project_id).await {
            Ok(ws) => ws,
            Err(e) => return err_resp(500, e),
        };
        let Some(usdt) = wallets.into_iter().find(|w| w.wallet_type == "usdt_trc20") else {
            return err_resp(404, "项目尚未登记 USDT TRC20 地址");
        };
        if !is_valid_tron_address(&usdt.address) {
            return err_resp(400, "已登记的 USDT TRC20 地址格式非法");
        }
        let extra = self.db.extra_enabled_domains().await;
        let url = format!("{}/v1/accounts/{}", self.tron_api_url, usdt.address);
        let mut headers: Vec<(&str, &str)> = Vec::new();
        if let Some(ref k) = self.tron_api_key {
            headers.push(("TRON-PRO-API-KEY", k.as_str()));
        }
        match self.egress.get(&url, &extra, &headers).await {
            Ok(resp) if resp.is_success() => {
                let mut balance = usdt.balance;
                let mut parsed_ok = false;
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&resp.body) {
                    if let Some(arr) = v.get("data").and_then(|d| d.as_array()) {
                        parsed_ok = true;
                        if let Some(trc20) = arr
                            .first()
                            .and_then(|a| a.get("trc20"))
                            .and_then(|t| t.as_array())
                        {
                            for entry in trc20 {
                                if let Some(raw) = entry
                                    .get("TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t")
                                    .and_then(|x| x.as_str())
                                    .and_then(|s| s.parse::<f64>().ok())
                                {
                                    balance = raw / 1_000_000.0;
                                }
                            }
                        }
                    }
                }
                if parsed_ok {
                    warn_if_err(
                        "更新 USDT 余额",
                        self.db
                            .update_wallet_balance(&usdt.id, balance, balance, 0)
                            .await,
                    );
                }
                // 同步拉取最近 TRC20 USDT 链上入账记录（按 tx_hash 去重写入本地流水）
                let tx_url = format!(
                    "{}/v1/accounts/{}/transactions/trc20?limit=20&contract_address=TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t",
                    self.tron_api_url, usdt.address
                );
                if let Ok(tx_resp) = self.egress.get(&tx_url, &extra, &headers).await {
                    if tx_resp.is_success() {
                        if let Ok(tv) = serde_json::from_str::<serde_json::Value>(&tx_resp.body) {
                            if let Some(list) = tv.get("data").and_then(|d| d.as_array()) {
                                for item in list {
                                    let tx_hash = item
                                        .get("transaction_id")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("");
                                    let to_addr = item
                                        .get("to")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("");
                                    let from_addr = item
                                        .get("from")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("");
                                    let raw_val = item
                                        .get("value")
                                        .and_then(|x| x.as_str())
                                        .and_then(|s| s.parse::<f64>().ok())
                                        .unwrap_or(0.0);
                                    if tx_hash.is_empty() || raw_val <= 0.0 {
                                        continue;
                                    }
                                    if to_addr == usdt.address
                                        && !self.db.tx_exists_by_hash(project_id, tx_hash).await
                                    {
                                        warn_if_err(
                                            "自动登记 USDT TRC20 入账",
                                            self.db
                                                .insert_transaction(NewTransactionRow {
                                                    project_id,
                                                    tx_type: "usdt_deposit",
                                                    from_wallet_id: "",
                                                    to_address: to_addr,
                                                    amount: raw_val / 1_000_000.0,
                                                    currency: "USDT",
                                                    tx_hash,
                                                    status: "confirmed",
                                                    detail: &json!({
                                                        "from": from_addr,
                                                        "network": "TRC20",
                                                        "block_timestamp": item.get("block_timestamp").and_then(|x| x.as_u64()).unwrap_or(0)
                                                    })
                                                    .to_string(),
                                                })
                                                .await,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                ok_envelope(UsdtBalanceData {
                    address: usdt.address,
                    balance,
                    synced: parsed_ok,
                    status: resp.status,
                    note: String::new(),
                })
            }
            Ok(resp) => ok_envelope(UsdtBalanceData {
                address: usdt.address,
                balance: usdt.balance,
                synced: false,
                status: resp.status,
                note: format!("TronGrid 返回 HTTP {}", resp.status),
            }),
            Err(e) => ok_envelope(UsdtBalanceData {
                address: usdt.address,
                balance: usdt.balance,
                synced: false,
                status: 0,
                note: e,
            }),
        }
    }

    pub(super) async fn get_xmr_balance(&self, project_id: &str, wallet_id: &str) -> HostRpcResp {
        let creds = match self.decode_wallet_creds(project_id, wallet_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        let job = match self
            .begin_wallet_job(
                &creds,
                Some(format!("balance:{wallet_id}")),
                "balance",
                format!("同步余额：{}", creds.wallet.label),
                project_id,
                false,
            )
            .await
        {
            Ok(j) => j,
            Err(resp) => return resp,
        };

        if let Err(e) = job.worker.rpc.refresh_if_stale().await {
            return self.record_job_failure(Some(project_id), job, &e).await;
        }
        let wallet_height = job.worker.rpc.get_height().await.unwrap_or(0);
        let daemon_height = self.current_daemon_height().await;
        let (balance, unlocked_balance, blocks_to_unlock) =
            match job.worker.rpc.get_balance_all().await {
                Ok(v) => v,
                Err(e) => return self.record_job_failure(Some(project_id), job, &e).await,
            };
        warn_if_err("保存钱包状态", job.worker.rpc.store().await);
        let synced_h = i64::try_from(wallet_height).unwrap_or(creds.wallet.synced_height);
        warn_if_err(
            "更新钱包余额缓存",
            self.db
                .update_wallet_balance(&creds.wallet.id, balance, unlocked_balance, synced_h)
                .await,
        );
        let synced_at = now_iso_utc();
        job.ok(format!(
            "余额 {balance:.6} XMR（可用 {unlocked_balance:.6} XMR）"
        ));
        ok_envelope(XmrBalanceData {
            wallet_id: creds.wallet.id,
            address: creds.wallet.address,
            balance,
            unlocked_balance,
            wallet_height,
            daemon_height,
            blocks_to_unlock,
            synced_height: synced_h,
            restore_height: creds.wallet.restore_height,
            synced_at,
        })
    }

    pub(super) async fn export_mnemonic(&self, project_id: &str, wallet_id: &str) -> HostRpcResp {
        let creds = match self.decode_wallet_creds(project_id, wallet_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        let job = match self
            .begin_wallet_job(
                &creds,
                Some(format!("mnemonic:{wallet_id}")),
                "export_mnemonic",
                format!("导出助记词：{}", creds.wallet.label),
                project_id,
                false,
            )
            .await
        {
            Ok(j) => j,
            Err(resp) => return resp,
        };
        let mnemonic = match job.worker.rpc.query_mnemonic().await {
            Ok(m) => m,
            Err(e) => return self.record_job_failure(Some(project_id), job, &e).await,
        };
        self.db
            .record_audit(
                "MNEMONIC_EXPORT",
                &format!("project={project_id} wallet={wallet_id}"),
            )
            .await;
        job.ok("已导出 25 词助记词");
        ok_envelope(MnemonicExportData {
            wallet_id: creds.wallet.id,
            label: creds.wallet.label,
            address: creds.wallet.address,
            restore_height: creds.wallet.restore_height,
            height: creds.wallet.restore_height,
            mnemonic,
        })
    }
}
