use super::{err_resp, ok_envelope, warn_if_err, AppRuntime};
use crate::db::NewTransactionRow;
use crate::monero::atomic_to_xmr;
use crate::tasks::{JobSpec, DUPLICATE_JOB_MSG};
use crate::wallet_pool::Target;
use easyswapcash_local_shared::{
    AsyncJobData, CashoutQuoteData, HostRpcResp, RefreshTxStatusData, SplitTransferReq, Wallet,
    XmrEstimateData, XmrHistoryAllItem, XmrSendReq, XmrTransferItem,
};
use rand::Rng;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

fn extract_tx_key_from_detail(detail: &str) -> String {
    serde_json::from_str::<serde_json::Value>(detail)
        .ok()
        .and_then(|v| v.get("tx_key").and_then(|k| k.as_str()).map(str::to_string))
        .unwrap_or_default()
}

fn floor_xmr_6(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 {
        return 0.0;
    }
    (v * 1_000_000.0).floor() / 1_000_000.0
}

impl AppRuntime {
    pub(super) async fn refresh_tx_status(&self, project_id: &str) -> HostRpcResp {
        if let Err(resp) = self.ensure_project_exists(project_id).await {
            return resp;
        }
        let txs = match self.db.list_transactions(project_id).await {
            Ok(list) => list,
            Err(e) => return err_resp(500, e),
        };
        let pending: Vec<_> = txs
            .into_iter()
            .filter(|t| t.status == "pending" && t.currency == "XMR" && t.tx_hash.len() == 64)
            .collect();
        if pending.is_empty() {
            return ok_envelope(RefreshTxStatusData {
                updated: 0,
                checked: 0,
                daemon_height: self.current_daemon_height().await,
            });
        }

        let (_, node_url) = self.active_node_pair().await;
        let extra = self.db.extra_enabled_domains().await;
        let daemon_height = self
            .monerod
            .get_info(&node_url, &extra)
            .await
            .map(|i| i.height)
            .unwrap_or(0);
        let hashes: Vec<String> = pending.iter().map(|t| t.tx_hash.clone()).collect();
        let states = match self.monerod.get_tx_status(&node_url, &hashes, &extra).await {
            Ok(s) => s,
            Err(e) => return err_resp(422, format!("查询链上交易状态失败：{e}")),
        };

        let mut updated = 0u64;
        for tx in &pending {
            if let Some(st) = states.iter().find(|s| s.tx_hash == tx.tx_hash) {
                let (new_status, confs) = if st.double_spend_seen {
                    ("failed", 0u64)
                } else if !st.in_pool && st.block_height > 0 {
                    let c = daemon_height
                        .saturating_sub(st.block_height)
                        .saturating_add(1);
                    if c >= 10 {
                        ("confirmed", c)
                    } else {
                        ("pending", c)
                    }
                } else {
                    ("pending", 0u64)
                };
                if new_status != tx.status {
                    let mut detail_v = serde_json::from_str::<serde_json::Value>(&tx.detail)
                        .unwrap_or_else(|_| json!({}));
                    if let Some(obj) = detail_v.as_object_mut() {
                        obj.insert("block_height".to_string(), json!(st.block_height));
                        obj.insert("confirmations".to_string(), json!(confs));
                    }
                    if self
                        .db
                        .update_transaction_status(&tx.id, new_status, &detail_v.to_string())
                        .await
                        .is_ok()
                    {
                        updated += 1;
                    }
                }
            }
        }
        ok_envelope(RefreshTxStatusData {
            updated,
            checked: u64::try_from(pending.len()).unwrap_or(0),
            daemon_height,
        })
    }

    pub(super) async fn split_transfer(
        &self,
        project_id: &str,
        req: SplitTransferReq,
    ) -> HostRpcResp {
        if let Err(resp) = self.ensure_project_exists(project_id).await {
            return resp;
        }
        if req.allocations.is_empty() {
            return err_resp(400, "请至少指定一个目标分配钱包");
        }

        let wallets = match self.db.list_wallets(project_id).await {
            Ok(ws) => ws,
            Err(e) => return err_resp(500, e),
        };
        let src_id = match req.from_wallet_id.as_deref() {
            Some(fid) => {
                if !wallets.iter().any(|w| w.id == fid) {
                    return err_resp(404, "源钱包不存在");
                }
                fid.to_string()
            }
            None => match wallets.iter().find(|w| w.wallet_type == "xmr_dirty") {
                Some(w) => w.id.clone(),
                None => return err_resp(400, "请先生成源 XMR 钱包"),
            },
        };

        let mut plan: Vec<(Wallet, f64, bool)> = Vec::new();
        for alloc in &req.allocations {
            if alloc.wallet_id == src_id {
                return err_resp(400, "源钱包与目标钱包不能相同");
            }
            if !alloc.sweep && (!alloc.amount.is_finite() || alloc.amount <= 0.0) {
                return err_resp(400, "拆分金额必须为大于 0 的有限数值");
            }
            let Some(dst) = wallets.iter().find(|w| w.id == alloc.wallet_id).cloned() else {
                return err_resp(404, format!("目标钱包不存在: {}", alloc.wallet_id));
            };
            plan.push((dst, alloc.amount, alloc.sweep));
        }

        let creds = match self.decode_wallet_creds(project_id, &src_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };

        let title = format!("拆分转账（{} 笔，含时间去关联延迟）", plan.len());
        let (job_id, notify) = match self.jobs.enqueue(JobSpec {
            long: plan.len() > 1,
            dedup_key: Some(format!("split:{src_id}")),
            kind: "split_transfer",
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
            let cancel_for_sleep = std::sync::Arc::clone(&notify);
            let job = match rt
                .jobs
                .acquire_for_enqueued(
                    jid,
                    notify,
                    &rt.wallet_pool,
                    Target::Wallet(creds.file.clone()),
                    plan.len() > 1,
                )
                .await
            {
                Ok(j) => j,
                Err(_) => return,
            };

            if let Err(e) = rt.prepare_worker_for_wallet(&job, &creds).await {
                rt.record_job_failure_only(Some(&pid), job, &e).await;
                return;
            }
            if let Err(e) = job.worker.rpc.refresh_if_stale().await {
                rt.record_job_failure_only(Some(&pid), job, &e).await;
                return;
            }

            // 前置校验可用余额
            let (cur_bal, cur_unl, blocks_to_unlock) = match job.worker.rpc.get_balance_all().await {
                Ok(v) => v,
                Err(e) => {
                    rt.record_job_failure_only(Some(&pid), job, &e).await;
                    return;
                }
            };
            let planned_fixed: f64 = plan
                .iter()
                .filter(|(_, _, sw)| !*sw)
                .map(|(_, a, _)| *a)
                .sum();
            if cur_unl <= 0.0 || planned_fixed > cur_unl + 1e-12 {
                let msg = if blocks_to_unlock > 0 {
                    format!(
                        "可用余额不足（总余额 {cur_bal:.6} XMR，已解锁 {cur_unl:.6} XMR，尚需 {blocks_to_unlock} 区块解锁，计划转出 {planned_fixed:.6} XMR）"
                    )
                } else {
                    format!(
                        "可用余额不足（已解锁 {cur_unl:.6} XMR，计划转出 {planned_fixed:.6} XMR）"
                    )
                };
                rt.record_job_failure_only(Some(&pid), job, &msg).await;
                return;
            }

            let mut succeeded = 0usize;
            let mut failed_legs = 0usize;
            let mut total_sent = 0.0_f64;

            for (i, (dst, amt, sweep)) in plan.iter().enumerate() {
                // 多笔拆分间加入 30–180 秒随机时间去关联延迟，降低链上时间关联风险
                if i > 0 {
                    let delay_secs: u64 = rand::rngs::OsRng.gen_range(30..=180);
                    job.note(format!(
                        "第 {}/{} 笔前执行随机去关联等待 {} 秒（保护时间隐私）",
                        i + 1,
                        plan.len(),
                        delay_secs
                    ));
                    let pct = (i as f64 / plan.len() as f64) * 100.0;
                    job.progress(
                        pct,
                        Some(delay_secs),
                        Some(&format!("时间去关联等待 {delay_secs}s，准备发送至 {}", dst.label)),
                    );
                    let cancelled = tokio::select! {
                        () = tokio::time::sleep(Duration::from_secs(delay_secs)) => false,
                        () = cancel_for_sleep.notified() => true,
                    };
                    if cancelled {
                        job.fail_only(format!(
                            "任务已被用户取消（已完成 {succeeded}/{} 笔，合计 {total_sent:.6} XMR）",
                            plan.len()
                        ));
                        return;
                    }
                    warn_if_err("延迟后刷新源钱包", job.worker.rpc.refresh_if_stale().await);
                }

                let leg_res = if *sweep {
                    job.worker.rpc.sweep_all(&dst.address, true).await
                } else {
                    job.worker
                        .rpc
                        .transfer(&dst.address, *amt)
                        .await
                        .map(|(f, h, k)| (*amt, f, h, k))
                };

                match leg_res {
                    Ok((sent_amt, fee, tx_hash, tx_key)) => {
                        if let Err(e) = rt
                            .db
                            .insert_transaction(NewTransactionRow {
                                project_id: &pid,
                                tx_type: "xmr_split",
                                from_wallet_id: &src_id,
                                to_address: &dst.address,
                                amount: sent_amt,
                                currency: "XMR",
                                tx_hash: &tx_hash,
                                status: "pending",
                                detail: &json!({
                                    "fee": fee,
                                    "tx_key": tx_key,
                                    "sweep": sweep,
                                    "target_wallet_id": dst.id
                                })
                                .to_string(),
                            })
                            .await
                        {
                            job.note(format!("写入交易记录失败: {e}"));
                        }
                        succeeded += 1;
                        total_sent += sent_amt;
                        job.note(format!(
                            "第 {}/{} 笔已广播至 {}：{sent_amt:.6} XMR（费 {fee:.6}，TX {tx_hash}）",
                            i + 1,
                            plan.len(),
                            dst.label
                        ));
                    }
                    Err(e) => {
                        failed_legs += 1;
                        job.note(format!(
                            "第 {}/{} 笔发往 {} 失败（继续处理后续目标）：{e}",
                            i + 1,
                            plan.len(),
                            dst.label
                        ));
                        rt.db
                            .insert_log(
                                Some(&pid),
                                "error",
                                "split_transfer",
                                &format!("拆分转账目标 {} 失败: {e}", dst.label),
                                &json!({ "target_wallet_id": dst.id, "error": e }).to_string(),
                            )
                            .await;
                    }
                }
                let pct = ((i + 1) as f64 / plan.len() as f64) * 100.0;
                job.progress(
                    pct,
                    None,
                    Some(&format!(
                        "进度 {}/{}（成功 {succeeded}，失败 {failed_legs}）",
                        i + 1,
                        plan.len()
                    )),
                );
            }

            if let Ok((bal, unl, _)) = job.worker.rpc.get_balance_all().await {
                let h = i64::try_from(job.worker.rpc.get_height().await.unwrap_or(0)).unwrap_or(0);
                warn_if_err(
                    "更新源钱包余额",
                    rt.db.update_wallet_balance(&src_id, bal, unl, h).await,
                );
            }
            warn_if_err("保存源钱包", job.worker.rpc.store().await);
            if succeeded > 0 {
                warn_if_err(
                    "更新项目状态(splitted)",
                    rt.db.update_project_status(&pid, "splitted").await,
                );
                rt.db
                    .record_audit(
                        "XMR_SPLIT",
                        &format!("project={pid} txs={succeeded} failed={failed_legs} total={total_sent:.6}"),
                    )
                    .await;
            }
            if succeeded == 0 {
                rt.record_job_failure_only(
                    Some(&pid),
                    job,
                    "所有拆分目标均转账失败，请查看错误日志",
                )
                .await;
            } else if failed_legs > 0 {
                job.ok(format!(
                    "拆分部分完成：成功 {succeeded} 笔（{total_sent:.6} XMR），失败 {failed_legs} 笔"
                ));
            } else {
                job.ok(format!(
                    "已广播全部 {succeeded} 笔拆分转账，合计 {total_sent:.6} XMR"
                ));
            }
        });

        ok_envelope(AsyncJobData {
            job_id,
            status: "queued".to_string(),
            title,
            message: "拆分转账已进入后台队列（多笔之间将自动执行 30–180s 随机时间去关联）".to_string(),
        })
    }

    pub(super) async fn xmr_estimate(&self, project_id: &str, req: XmrSendReq) -> HostRpcResp {
        if let Err(resp) = self.ensure_project_exists(project_id).await {
            return resp;
        }
        let to_addr = req.to_address.trim();
        if to_addr.len() < 90 {
            return err_resp(400, "收款 XMR 地址格式无效（标准地址为 95 位或 106 位）");
        }
        let creds = match self.decode_wallet_creds(project_id, &req.wallet_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        let job = match self
            .begin_wallet_job(
                &creds,
                Some(format!("estimate:{}", req.wallet_id)),
                "estimate",
                format!("预估手续费：{}", creds.wallet.label),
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
        let (balance, unlocked, _) = match job.worker.rpc.get_balance_all().await {
            Ok(v) => v,
            Err(e) => return self.record_job_failure(Some(project_id), job, &e).await,
        };
        let (amt, fee) = if req.sweep {
            match job.worker.rpc.sweep_all(to_addr, false).await {
                Ok((a, f, _, _)) => (a, f),
                Err(e) => return self.record_job_failure(Some(project_id), job, &e).await,
            }
        } else {
            if !req.amount.is_finite() || req.amount <= 0.0 {
                job.fail_only("估算金额必须大于 0");
                return err_resp(400, "金额必须为大于 0 的有限数值");
            }
            match job.worker.rpc.estimate_fee(to_addr, req.amount).await {
                Ok(f) => (req.amount, f),
                Err(e) => return self.record_job_failure(Some(project_id), job, &e).await,
            }
        };
        job.ok(format!("预估网络费 {fee:.6} XMR"));
        ok_envelope(XmrEstimateData {
            wallet_id: creds.wallet.id,
            to_address: to_addr.to_string(),
            amount: amt,
            estimated_fee: fee,
            balance,
            unlocked_balance: unlocked,
            sufficient: unlocked >= amt + fee - 1e-12,
        })
    }

    pub(super) async fn xmr_send(&self, project_id: &str, req: XmrSendReq) -> HostRpcResp {
        if let Err(resp) = self.ensure_project_exists(project_id).await {
            return resp;
        }
        let to_addr = req.to_address.trim();
        if to_addr.len() < 90 {
            return err_resp(400, "收款 XMR 地址格式无效（标准地址为 95 位或 106 位）");
        }
        if !req.sweep && (!req.amount.is_finite() || req.amount <= 0.0) {
            return err_resp(400, "转账金额必须为大于 0 的有限数值");
        }

        let creds = match self.decode_wallet_creds(project_id, &req.wallet_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        let job = match self
            .begin_wallet_job(
                &creds,
                Some(format!("send:{}", req.wallet_id)),
                "xmr_send",
                format!("发送 XMR：{}", creds.wallet.label),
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
        let (amt, fee, tx_hash, tx_key) = if req.sweep {
            match job.worker.rpc.sweep_all(to_addr, true).await {
                Ok(v) => v,
                Err(e) => return self.record_job_failure(Some(project_id), job, &e).await,
            }
        } else {
            match job.worker.rpc.transfer(to_addr, req.amount).await {
                Ok((f, h, k)) => (req.amount, f, h, k),
                Err(e) => return self.record_job_failure(Some(project_id), job, &e).await,
            }
        };

        let tx_type = req.tx_type.as_deref().unwrap_or("xmr_send");
        let tx = match self
            .db
            .insert_transaction(NewTransactionRow {
                project_id,
                tx_type,
                from_wallet_id: &creds.wallet.id,
                to_address: to_addr,
                amount: amt,
                currency: "XMR",
                tx_hash: &tx_hash,
                status: "pending",
                detail: &json!({ "fee": fee, "tx_key": tx_key, "sweep": req.sweep }).to_string(),
            })
            .await
        {
            Ok(t) => t,
            Err(e) => {
                job.fail_only(&e);
                return err_resp(500, e);
            }
        };
        if let Ok((bal, unl, _)) = job.worker.rpc.get_balance_all().await {
            let h = i64::try_from(job.worker.rpc.get_height().await.unwrap_or(0)).unwrap_or(0);
            warn_if_err(
                "更新转出钱包余额",
                self.db
                    .update_wallet_balance(&creds.wallet.id, bal, unl, h)
                    .await,
            );
        }
        warn_if_err("保存钱包", job.worker.rpc.store().await);
        self.db
            .record_audit(
                "XMR_SEND",
                &format!("project={project_id} wallet={} amount={amt:.6}", creds.wallet.id),
            )
            .await;
        job.ok(format!("已广播 {amt:.6} XMR，交易哈希 {tx_hash}"));
        ok_envelope(tx)
    }

    pub(super) async fn wallet_incoming(&self, project_id: &str, wallet_id: &str) -> HostRpcResp {
        let creds = match self.decode_wallet_creds(project_id, wallet_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        let job = match self
            .begin_wallet_job(
                &creds,
                Some(format!("incoming:{wallet_id}")),
                "incoming",
                format!("检测入账：{}", creds.wallet.label),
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
        let list = match job.worker.rpc.get_transfers(false).await {
            Ok(v) => v,
            Err(e) => return self.record_job_failure(Some(project_id), job, &e).await,
        };
        job.ok(format!("检测到 {} 条入账记录", list.len()));
        ok_envelope(list)
    }

    pub(super) async fn wallet_history(&self, project_id: &str, wallet_id: &str) -> HostRpcResp {
        let creds = match self.decode_wallet_creds(project_id, wallet_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        let job = match self
            .begin_wallet_job(
                &creds,
                Some(format!("history:{wallet_id}")),
                "history",
                format!("查询链上流水：{}", creds.wallet.label),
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
        let mut items = match job.worker.rpc.get_transfers(true).await {
            Ok(v) => v,
            Err(e) => return self.record_job_failure(Some(project_id), job, &e).await,
        };
        if let Ok(local_txs) = self.db.list_transactions(project_id).await {
            let mut tx_key_map: HashMap<String, String> = HashMap::new();
            for tx in &local_txs {
                if !tx.tx_hash.is_empty() {
                    let key = extract_tx_key_from_detail(&tx.detail);
                    if !key.is_empty() {
                        tx_key_map.insert(tx.tx_hash.clone(), key);
                    }
                }
            }
            let mut seen: BTreeMap<String, bool> = BTreeMap::new();
            for it in &mut items {
                if it.tx_key.is_empty() {
                    if let Some(k) = tx_key_map.get(&it.txid) {
                        it.tx_key = k.clone();
                    }
                }
                seen.insert(it.txid.clone(), true);
            }
            for tx in local_txs {
                if (tx.from_wallet_id == creds.wallet.id || tx.to_address == creds.wallet.address)
                    && !tx.tx_hash.is_empty()
                    && !seen.contains_key(&tx.tx_hash)
                {
                    let key = extract_tx_key_from_detail(&tx.detail);
                    items.push(XmrTransferItem {
                        txid: tx.tx_hash,
                        direction: if tx.from_wallet_id == creds.wallet.id {
                            "out".to_string()
                        } else {
                            "in".to_string()
                        },
                        amount: tx.amount,
                        fee: 0.0,
                        height: 0,
                        confirmations: 0,
                        timestamp: 0,
                        unlock_time: 0,
                        address: tx.to_address,
                        tx_key: key,
                        status: tx.status,
                    });
                }
            }
        }
        job.ok(format!("已加载 {} 条交易历史", items.len()));
        ok_envelope(items)
    }

    pub(super) async fn project_history_all(&self, project_id: &str) -> HostRpcResp {
        if let Err(resp) = self.ensure_project_exists(project_id).await {
            return resp;
        }
        let wallets = match self.db.list_wallets(project_id).await {
            Ok(ws) => ws,
            Err(e) => return err_resp(500, e),
        };
        let xmr_wallets: Vec<Wallet> = wallets
            .iter()
            .filter(|w| w.wallet_type.starts_with("xmr_"))
            .cloned()
            .collect();
        let addr_to_label: HashMap<String, String> = xmr_wallets
            .iter()
            .map(|w| (w.address.clone(), w.label.clone()))
            .collect();
        let local_txs = self.db.list_transactions(project_id).await.unwrap_or_default();
        let mut tx_key_map: HashMap<String, String> = HashMap::new();
        for tx in &local_txs {
            if !tx.tx_hash.is_empty() {
                let k = extract_tx_key_from_detail(&tx.detail);
                if !k.is_empty() {
                    tx_key_map.insert(tx.tx_hash.clone(), k);
                }
            }
        }

        let mut all_items: Vec<XmrHistoryAllItem> = Vec::new();
        for w in &xmr_wallets {
            let Ok(creds) = self.decode_wallet_creds(project_id, &w.id).await else {
                continue;
            };
            let Ok(job) = self
                .begin_wallet_job(
                    &creds,
                    Some(format!("history_all:{}", w.id)),
                    "history",
                    format!("汇总流水：{}", w.label),
                    project_id,
                    false,
                )
                .await
            else {
                continue;
            };
            warn_if_err(
                "history_all.refresh_if_stale",
                job.worker.rpc.refresh_if_stale().await,
            );
            if let Ok(list) = job.worker.rpc.get_transfers(true).await {
                for t in list {
                    let peer_label = addr_to_label
                        .get(&t.address)
                        .filter(|lbl| lbl.as_str() != w.label.as_str())
                        .cloned()
                        .unwrap_or_default();
                    let tx_key = if !t.tx_key.is_empty() {
                        t.tx_key
                    } else {
                        tx_key_map.get(&t.txid).cloned().unwrap_or_default()
                    };
                    all_items.push(XmrHistoryAllItem {
                        wallet_id: w.id.clone(),
                        wallet_label: w.label.clone(),
                        txid: t.txid,
                        direction: t.direction,
                        amount: t.amount,
                        fee: t.fee,
                        height: t.height,
                        confirmations: t.confirmations,
                        timestamp: t.timestamp,
                        unlock_time: t.unlock_time,
                        address: t.address,
                        peer_label,
                        tx_key,
                        status: t.status,
                    });
                }
                job.ok(format!("已汇总 {}", w.label));
            } else {
                job.fail_only("汇总查询失败");
            }
        }
        all_items.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then(b.height.cmp(&a.height)));
        ok_envelope(all_items)
    }

    pub(super) async fn wallet_rescan(
        &self,
        project_id: &str,
        wallet_id: &str,
        restore_height: Option<u64>,
    ) -> HostRpcResp {
        let creds = match self.decode_wallet_creds(project_id, wallet_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        if let Some(rh) = restore_height {
            warn_if_err(
                "更新重扫恢复高度",
                self.db
                    .update_wallet_restore_height(project_id, wallet_id, i64::try_from(rh).unwrap_or(0))
                    .await,
            );
        }

        let title = format!("重新扫描区块链：{}", creds.wallet.label);
        let (job_id, notify) = match self.jobs.enqueue(JobSpec {
            long: true,
            dedup_key: Some(format!("rescan:{wallet_id}")),
            kind: "rescan",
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
        let wid = wallet_id.to_string();
        let jid = job_id.clone();
        let start_h = restore_height.unwrap_or_else(|| u64::try_from(creds.wallet.restore_height).unwrap_or(0));
        tokio::spawn(async move {
            let job = match rt
                .jobs
                .acquire_for_enqueued(
                    jid,
                    notify,
                    &rt.wallet_pool,
                    Target::Wallet(creds.file.clone()),
                    true,
                )
                .await
            {
                Ok(j) => j,
                Err(_) => return,
            };
            if let Err(e) = rt.prepare_worker_for_wallet(&job, &creds).await {
                rt.record_job_failure_only(Some(&pid), job, &e).await;
                return;
            }
            warn_if_err("关闭自动刷新", job.worker.rpc.disable_auto_refresh().await);
            let target_h = rt.current_daemon_height().await;
            job.note(format!("开始从高度 {start_h} 重新扫描至 {target_h}"));
            let tracker = rt
                .jobs
                .spawn_scan_tracker(job.id(), &job.worker, start_h, target_h);
            let res = job.worker.rpc.rescan_blockchain().await;
            tracker.abort();
            if let Err(e) = res {
                rt.record_job_failure_only(Some(&pid), job, &e).await;
                return;
            }
            warn_if_err("保存重扫钱包", job.worker.rpc.store().await);
            let h = i64::try_from(job.worker.rpc.get_height().await.unwrap_or(0)).unwrap_or(0);
            let (balance, unlocked, _) = match job.worker.rpc.get_balance_all().await {
                Ok(v) => v,
                Err(e) => {
                    rt.record_job_failure_only(Some(&pid), job, &e).await;
                    return;
                }
            };
            warn_if_err(
                "更新重扫后余额",
                rt.db
                    .update_wallet_balance(&wid, balance, unlocked, h)
                    .await,
            );
            job.ok(format!("重扫完成，当前高度 {h}，余额 {balance:.6} XMR"));
        });

        ok_envelope(AsyncJobData {
            job_id,
            status: "queued".to_string(),
            title,
            message: "重扫任务已加入后台队列，可在任务中心查看实时进度与预计剩余时间".to_string(),
        })
    }

    pub(super) async fn cashout_quote(&self, project_id: &str, wallet_id: &str) -> HostRpcResp {
        let creds = match self.decode_wallet_creds(project_id, wallet_id).await {
            Ok(c) => c,
            Err(resp) => return resp,
        };
        let job = match self
            .begin_wallet_job(
                &creds,
                Some(format!("quote:{wallet_id}")),
                "cashout_quote",
                format!("计算精确兑出金额：{}", creds.wallet.label),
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
        let (balance, unlocked, blocks_to_unlock) = match job.worker.rpc.get_balance_all().await {
            Ok(v) => v,
            Err(e) => return self.record_job_failure(Some(project_id), job, &e).await,
        };
        let locked = unlocked < balance - 1e-12 || blocks_to_unlock > 0;
        let (raw_recv, fee, note) = if unlocked > 0.0 && !locked {
            match job.worker.rpc.sweep_all(&creds.wallet.address, false).await {
                Ok((amt, f, _, _)) => (amt, f, "已通过 sweep_all 预演并预留网络费安全余量".to_string()),
                Err(e) => return self.record_job_failure(Some(project_id), job, &e).await,
            }
        } else {
            let outputs = job.worker.rpc.unspent_total_count().await.unwrap_or(1).max(1);
            let (_, node_url) = self.active_node_pair().await;
            let extra = self.db.extra_enabled_domains().await;
            let per_byte = self
                .monerod
                .fee_per_byte(&node_url, &extra)
                .await
                .unwrap_or(20_000);
            let est_bytes = 1500u64.saturating_add(u64::try_from(outputs).unwrap_or(1).saturating_mul(700));
            let est_fee = atomic_to_xmr(per_byte.saturating_mul(est_bytes));
            let recv = (balance - est_fee).max(0.0);
            (
                recv,
                est_fee,
                format!("部分资金仍在 10 区块解锁期内（剩余约 {blocks_to_unlock} 块），此为含安全余量的暂估值"),
            )
        };
        // 手续费波动安全缓冲 + 向下 6 位小数取整，避免兑出下单超出余额
        let safety_margin = fee.max(0.00002);
        let receive = floor_xmr_6((raw_recv - safety_margin).max(0.0));
        let left_in_wallet = (balance - receive - fee).max(0.0);
        job.ok(format!(
            "建议下单 {receive:.6} XMR，预估网络费 {fee:.6} XMR，余留 {left_in_wallet:.6} XMR"
        ));
        ok_envelope(CashoutQuoteData {
            wallet_id: creds.wallet.id,
            balance,
            unlocked,
            locked,
            blocks_to_unlock,
            receive,
            fee,
            left_in_wallet,
            provisional: locked,
            note,
        })
    }
}
