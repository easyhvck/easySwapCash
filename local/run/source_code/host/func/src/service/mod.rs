mod swap_node;
mod vault_api;
mod wallet;
mod wallet_transfer;

use crate::db::{now_iso_utc, EgressOpError, HostDb};
use crate::deploy::env::{check_host_env, spawn_init_host};
use crate::deploy::DeployRuntime;
use crate::egress::EgressClient;
use crate::monerod::MonerodRpc;
use crate::tasks::WalletJobs;
use crate::vault::Vault;
use crate::wallet_pool::WalletPool;
use easyswapcash_local_shared::{
    ApiEnvelope, CancelTaskData, CreateProjectReq, DeleteEgressData, DeployActionData,
    DestroyProjectData, HostRpcReq, HostRpcResp, NodePoolItem, ProjectDetailData, SwapConfigData,
    SwapProvider, UiPrefData, UpdateResultData, UpdateWalletReq, WalletRpcNodeBrief,
    WalletRpcRestartData, WalletRpcStatusData,
};
use rand::RngCore;
use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize, Default)]
struct ExternalConfigFile {
    #[serde(default)]
    swap: Vec<SwapProvider>,
    #[serde(default)]
    monero: ExternalMoneroCfg,
    #[serde(default)]
    tron: ExternalTronCfg,
    #[serde(default)]
    fixedfloat: Option<ExternalFfCfg>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct ExternalMoneroCfg {
    #[serde(default)]
    daemon_rpc_url: Option<String>,
    #[serde(default)]
    wallet_rpc_url: Option<String>,
    #[serde(default)]
    wallet_dir: Option<String>,
    #[serde(default)]
    wallet_rpc_bin: Option<String>,
    #[serde(default)]
    nodes: Vec<ExternalNodeEntry>,
    #[serde(default = "default_workers")]
    wallet_workers: usize,
}

fn default_workers() -> usize {
    3
}

#[derive(Debug, Clone, Deserialize)]
struct ExternalNodeEntry {
    url: String,
    name: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct ExternalTronCfg {
    #[serde(default)]
    api_url: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ExternalFfCfg {
    api_key: String,
    api_secret: String,
}

#[derive(Clone)]
pub struct AppRuntime {
    pub db: HostDb,
    pub vault: Vault,
    pub egress: EgressClient,
    pub monerod: MonerodRpc,
    pub wallet_pool: Arc<WalletPool>,
    pub jobs: WalletJobs,
    pub deploy: DeployRuntime,
    pub(super) swap_providers: Arc<Vec<SwapProvider>>,
    pub(super) nodes: Arc<RwLock<Vec<NodePoolItem>>>,
    pub(super) active_node_idx: Arc<RwLock<usize>>,
    pub(super) tron_api_url: String,
    pub(super) tron_api_key: Option<String>,
    pub(super) ff_creds: Option<(String, String)>,
}

fn default_swap_providers() -> Vec<SwapProvider> {
    vec![
        SwapProvider {
            name: "FixedFloat".into(),
            url: "https://ff.io/".into(),
        },
        SwapProvider {
            name: "ChangeNOW".into(),
            url: "https://changenow.io/".into(),
        },
        SwapProvider {
            name: "Exolix".into(),
            url: "https://exolix.com/".into(),
        },
        SwapProvider {
            name: "StealthEX".into(),
            url: "https://stealthex.io/".into(),
        },
        SwapProvider {
            name: "Quickex".into(),
            url: "https://quickex.io/".into(),
        },
        SwapProvider {
            name: "CCE".into(),
            url: "https://cce.cash/".into(),
        },
    ]
}

pub(super) fn ok_envelope<T: serde::Serialize>(data: T) -> HostRpcResp {
    match serde_json::to_value(ApiEnvelope::ok(data)) {
        Ok(v) => HostRpcResp::Json { data: v },
        Err(_) => HostRpcResp::Err {
            code: 500,
            error: "响应序列化失败".into(),
        },
    }
}

pub(super) fn err_resp(code: u16, msg: impl Into<String>) -> HostRpcResp {
    HostRpcResp::Err {
        code,
        error: msg.into(),
    }
}

pub(super) fn warn_if_err<T, E: std::fmt::Display>(ctx: &str, res: Result<T, E>) {
    if let Err(e) = res {
        eprintln!("✗ [local-host] {ctx} 失败: {e}");
    }
}

impl AppRuntime {
    pub async fn new(
        db: HostDb,
        secrets_dir: PathBuf,
        deploy: DeployRuntime,
        remote_mode: bool,
    ) -> Self {
        let cfg_path = secrets_dir.join("config.json");
        let parsed: ExternalConfigFile = match tokio::fs::read_to_string(&cfg_path).await {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|e| {
                eprintln!(
                    "✗ [local-host] 解析 {} 失败，回退默认配置: {e}",
                    cfg_path.display()
                );
                ExternalConfigFile::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => ExternalConfigFile::default(),
            Err(e) => {
                eprintln!(
                    "✗ [local-host] 读取 {} 失败，回退默认配置: {e}",
                    cfg_path.display()
                );
                ExternalConfigFile::default()
            }
        };

        let swap_providers = parsed
            .swap
            .into_iter()
            .filter_map(|p| {
                let u = url::Url::parse(p.url.trim()).ok()?;
                if u.scheme() != "https" || u.host_str().is_none() {
                    return None;
                }
                Some(SwapProvider {
                    name: p.name.trim().to_string(),
                    url: u.to_string(),
                })
            })
            .collect::<Vec<_>>();
        let swap_providers = if swap_providers.is_empty() {
            default_swap_providers()
        } else {
            swap_providers
        };

        let now = now_iso_utc();
        let default_daemon = parsed
            .monero
            .daemon_rpc_url
            .clone()
            .unwrap_or_else(|| "http://127.0.0.1:18081".to_string());
        let daemon_host_port = default_daemon
            .trim()
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .trim_end_matches('/')
            .to_string();

        let node_entries: Vec<NodePoolItem> = if parsed.monero.nodes.is_empty() {
            vec![NodePoolItem {
                index: 0,
                name: "Local Pruned Node".into(),
                url: daemon_host_port.clone(),
                online: false,
                synced: false,
                height: 0,
                target_height: 0,
                latency_ms: 0,
                version: None,
                nettype: "unknown".into(),
                last_checked: now,
                error: Some("待探测（本地 monerod 未启动或未连接）".into()),
            }]
        } else {
            parsed
                .monero
                .nodes
                .into_iter()
                .enumerate()
                .map(|(i, n)| NodePoolItem {
                    index: i,
                    name: n.name,
                    url: n.url,
                    online: false,
                    synced: false,
                    height: 0,
                    target_height: 0,
                    latency_ms: 0,
                    version: None,
                    nettype: "unknown".into(),
                    last_checked: now.clone(),
                    error: Some("待探测".into()),
                })
                .collect()
        };

        let ff_creds = parsed
            .fixedfloat
            .filter(|f| !f.api_key.is_empty() && !f.api_secret.is_empty())
            .map(|f| (f.api_key, f.api_secret));

        let wallet_dir = parsed
            .monero
            .wallet_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| secrets_dir.join("wallets"));
        let fallback_rpc_url = parsed
            .monero
            .wallet_rpc_url
            .unwrap_or_else(|| "http://127.0.0.1:18083".to_string());
        let active_daemon_addr = node_entries
            .first()
            .map(|n| n.url.clone())
            .unwrap_or(daemon_host_port);

        let egress = EgressClient::new();
        let monerod = MonerodRpc::new(egress.clone());
        let wallet_pool = if remote_mode {
            WalletPool::start(
                parsed.monero.wallet_rpc_bin.as_deref(),
                wallet_dir,
                active_daemon_addr,
                fallback_rpc_url,
                parsed.monero.wallet_workers.max(1),
            )
            .await
        } else {
            WalletPool::inert(wallet_dir, active_daemon_addr)
        };

        let tron_api_url = parsed
            .tron
            .api_url
            .filter(|s| s.starts_with("https://"))
            .unwrap_or_else(|| "https://api.trongrid.io".to_string())
            .trim_end_matches('/')
            .to_string();

        Self {
            db,
            vault: Vault::new(),
            egress,
            monerod,
            wallet_pool,
            jobs: WalletJobs::new(),
            deploy,
            swap_providers: Arc::new(swap_providers),
            nodes: Arc::new(RwLock::new(node_entries)),
            active_node_idx: Arc::new(RwLock::new(0)),
            tron_api_url,
            tron_api_key: parsed.tron.api_key,
            ff_creds,
        }
    }

    pub fn start_background_node_probe(&self) {
        let rt = self.clone();
        tokio::spawn(async move {
            drop(rt.probe_nodes_internal().await);
            let mut ticker = tokio::time::interval(Duration::from_secs(300));
            ticker.tick().await;
            loop {
                ticker.tick().await;
                drop(rt.probe_nodes_internal().await);
            }
        });
    }

    pub async fn shutdown(&self) {
        self.wallet_pool.shutdown_all().await;
    }

    pub(super) async fn active_node_pair(&self) -> (String, String) {
        let pool = self.nodes.read().await;
        let idx = *self.active_node_idx.read().await;
        match pool.get(idx).or_else(|| pool.first()) {
            Some(n) => (n.name.clone(), n.url.clone()),
            None => ("Local Pruned Node".to_string(), "127.0.0.1:18081".to_string()),
        }
    }

    pub async fn handle_rpc(&self, req: HostRpcReq) -> HostRpcResp {
        match req {
            HostRpcReq::Health => HostRpcResp::Json {
                data: json!({ "ok": true, "service": "easyswapcash-host" }),
            },
            HostRpcReq::ListProjects { kind } => match self.db.list_projects(kind.as_deref()).await {
                Ok(list) => ok_envelope(list),
                Err(e) => err_resp(500, e),
            },
            HostRpcReq::CreateProject { req } => self.create_project(req).await,
            HostRpcReq::GetProject { id } => self.get_project(&id).await,
            HostRpcReq::UpdateProject { id, req } => self.update_project(&id, req).await,
            HostRpcReq::DestroyProject { id } => self.destroy_project(&id).await,
            HostRpcReq::UpdateWallet {
                project_id,
                wallet_id,
                req,
            } => self.update_wallet(&project_id, &wallet_id, req).await,
            HostRpcReq::CreateDirtyWallet { project_id } => {
                self.create_dirty_wallet(&project_id).await
            }
            HostRpcReq::CreateCleanWallets { project_id, count } => {
                self.create_clean_wallets(&project_id, count).await
            }
            HostRpcReq::CreateTradeWallet { project_id, req } => {
                self.create_trade_wallet(&project_id, req).await
            }
            HostRpcReq::SetUsdtAddress { project_id, req } => {
                self.set_usdt_address(&project_id, req).await
            }
            HostRpcReq::GetUsdtBalance { project_id } => self.get_usdt_balance(&project_id).await,
            HostRpcReq::GetXmrBalance {
                project_id,
                wallet_id,
            } => self.get_xmr_balance(&project_id, &wallet_id).await,
            HostRpcReq::SplitTransfer { project_id, req } => {
                self.split_transfer(&project_id, req).await
            }
            HostRpcReq::XmrEstimate { project_id, req } => {
                self.xmr_estimate(&project_id, req).await
            }
            HostRpcReq::XmrSend { project_id, req } => self.xmr_send(&project_id, req).await,
            HostRpcReq::RefreshTxStatus { project_id } => self.refresh_tx_status(&project_id).await,
            HostRpcReq::ExportMnemonic {
                project_id,
                wallet_id,
            } => self.export_mnemonic(&project_id, &wallet_id).await,
            HostRpcReq::WalletIncoming {
                project_id,
                wallet_id,
            } => self.wallet_incoming(&project_id, &wallet_id).await,
            HostRpcReq::WalletHistory {
                project_id,
                wallet_id,
            } => self.wallet_history(&project_id, &wallet_id).await,
            HostRpcReq::ProjectHistoryAll { project_id } => {
                self.project_history_all(&project_id).await
            }
            HostRpcReq::WalletRescan {
                project_id,
                wallet_id,
                restore_height,
            } => {
                self.wallet_rescan(&project_id, &wallet_id, restore_height)
                    .await
            }
            HostRpcReq::CashoutQuote {
                project_id,
                wallet_id,
            } => self.cashout_quote(&project_id, &wallet_id).await,
            HostRpcReq::GetUiPref { key } => self.get_ui_pref(&key).await,
            HostRpcReq::SetUiPref { key, value } => self.set_ui_pref(&key, &value).await,
            HostRpcReq::GetProjectTasks { project_id } => {
                match self.db.list_tasks(Some(&project_id)).await {
                    Ok(list) => ok_envelope(list),
                    Err(e) => err_resp(500, e),
                }
            }
            HostRpcReq::ListTasks => {
                let names = self.db.project_name_map().await;
                ok_envelope(self.jobs.list_with_names(None, &names))
            }
            HostRpcReq::CancelTask { id } => {
                let cancelled_mem = self.jobs.cancel(&id);
                let cancelled_db = self.db.cancel_task(&id).await.unwrap_or(false);
                if cancelled_mem || cancelled_db {
                    ok_envelope(CancelTaskData { cancelled: true })
                } else {
                    err_resp(404, "任务不存在或已结束")
                }
            }
            HostRpcReq::WalletRpcStatus => self.wallet_rpc_status().await,
            HostRpcReq::WalletRpcRestart { index } => self.wallet_rpc_restart(index).await,
            HostRpcReq::VaultStatus => self.vault_status().await,
            HostRpcReq::VaultSetup { password } => self.vault_setup(password).await,
            HostRpcReq::VaultUnlock { password } => self.vault_unlock(password).await,
            HostRpcReq::VaultLock => {
                self.vault.lock();
                self.db.record_audit("VAULT_LOCK", "manual lock").await;
                self.vault_status().await
            }
            HostRpcReq::VaultChangePassword {
                old_password,
                new_password,
            } => self.vault_change_password(old_password, new_password).await,
            HostRpcReq::GetSwapConfig => ok_envelope(SwapConfigData {
                swap: (*self.swap_providers).clone(),
                fixedfloat_configured: self.ff_creds.is_some(),
            }),
            HostRpcReq::GetSwapPrice { from, to, amount } => {
                self.get_swap_price(&from, &to, amount).await
            }
            HostRpcReq::StartSwap { project_id, req } => self.start_swap(&project_id, req).await,
            HostRpcReq::SwapStatus {
                project_id,
                order_id,
                token,
            } => self.swap_status(&project_id, &order_id, &token).await,
            HostRpcReq::NodeStatus => self.node_status().await,
            HostRpcReq::NodeSyncInfo => self.node_sync_info().await,
            HostRpcReq::NodeInfo => self.node_info().await,
            HostRpcReq::NodePoolList => self.node_pool_list().await,
            HostRpcReq::NodePoolSwitch { index } => self.node_pool_switch(index).await,
            HostRpcReq::NodePoolProbe => self.node_pool_probe().await,
            HostRpcReq::ServerIp => self.server_ip().await,
            HostRpcReq::GetLogs {
                project_id,
                level,
                q,
                limit,
                offset,
            } => match self
                .db
                .list_logs(
                    project_id.as_deref(),
                    level.as_deref(),
                    q.as_deref(),
                    limit.unwrap_or(100),
                    offset.unwrap_or(0),
                )
                .await
            {
                Ok(logs) => ok_envelope(logs),
                Err(e) => err_resp(500, e),
            },
            HostRpcReq::ListEgressDomains => match self.db.list_egress_domains().await {
                Ok(list) => ok_envelope(list),
                Err(e) => err_resp(500, e),
            },
            HostRpcReq::AddEgressDomain { domain, note } => {
                match self.db.add_egress_domain(&domain, &note).await {
                    Ok(item) => ok_envelope(item),
                    Err(EgressOpError::BadInput(e)) => err_resp(400, e),
                    Err(EgressOpError::Db(e)) => err_resp(500, e),
                }
            }
            HostRpcReq::DeleteEgressDomain { id } => match self.db.delete_egress_domain(id).await {
                Ok(true) => ok_envelope(DeleteEgressData { deleted: id }),
                Ok(false) => err_resp(404, "白名单记录不存在"),
                Err(EgressOpError::BadInput(e)) => err_resp(400, e),
                Err(EgressOpError::Db(e)) => err_resp(500, e),
            },
            HostRpcReq::ListAuditEvents { limit } => {
                match self.db.list_audit_events(limit.unwrap_or(100)).await {
                    Ok(events) => ok_envelope(events),
                    Err(e) => err_resp(500, e),
                }
            }
            HostRpcReq::DeployStatus => match self.deploy.status().await {
                Ok(st) => ok_envelope(st),
                Err(e) => err_resp(500, e),
            },
            HostRpcReq::DeploySaveHosts { req } => {
                if !self.deploy.enabled {
                    return err_resp(403, "远端后台模式不支持修改发布主机配置");
                }
                match self.deploy.save_hosts(&req).await {
                    Ok(()) => ok_envelope(DeployActionData {
                        ok: true,
                        message: "主机配置已保存".into(),
                    }),
                    Err(e) => err_resp(400, e),
                }
            }
            HostRpcReq::DeployEnvCheck => {
                if !self.deploy.enabled {
                    return err_resp(403, "远端后台模式不支持发布主机环境检测");
                }
                ok_envelope(check_host_env(&self.deploy).await)
            }
            HostRpcReq::DeployInitHost => {
                if !self.deploy.enabled {
                    return err_resp(403, "远端后台模式不支持触发主机初始化");
                }
                match spawn_init_host(self.deploy.clone()).await {
                    Ok(()) => ok_envelope(DeployActionData {
                        ok: true,
                        message: "已启动发布机环境初始化".into(),
                    }),
                    Err((code, msg)) => err_resp(code, msg),
                }
            }
            HostRpcReq::DeployInitStatus => ok_envelope(self.deploy.init_status().await),
            HostRpcReq::DeployAll => {
                if !self.deploy.enabled {
                    return err_resp(403, "远端后台模式不支持触发一键编译并发布");
                }
                match self.deploy.spawn_deploy().await {
                    Ok(()) => ok_envelope(DeployActionData {
                        ok: true,
                        message: "已启动一键编译并发布".into(),
                    }),
                    Err((code, msg)) => err_resp(code, msg),
                }
            }
            HostRpcReq::DeployCancel => {
                if !self.deploy.enabled {
                    return err_resp(403, "远端后台模式不支持取消发布任务");
                }
                match self.deploy.cancel().await {
                    Ok(()) => ok_envelope(DeployActionData {
                        ok: true,
                        message: "已发送取消指令".into(),
                    }),
                    Err(e) => err_resp(400, e),
                }
            }
        }
    }

    async fn wallet_rpc_status(&self) -> HostRpcResp {
        let labels = self.db.list_wallet_file_labels().await;
        let workers = self.wallet_pool.status(&labels).await;
        let (node_name, node_url) = self.active_node_pair().await;
        let extra = self.db.extra_enabled_domains().await;
        let node = match self.monerod.get_info(&node_url, &extra).await {
            Ok(info) => Some(WalletRpcNodeBrief {
                online: true,
                url: node_url,
                name: node_name,
                height: info.height,
                synchronized: info.synchronized,
            }),
            Err(_) => Some(WalletRpcNodeBrief {
                online: false,
                url: node_url,
                name: node_name,
                height: 0,
                synchronized: false,
            }),
        };
        let mode = if self.wallet_pool.binary_found() {
            "managed-pool".to_string()
        } else {
            "external-wallet-rpc".to_string()
        };
        ok_envelope(WalletRpcStatusData {
            workers,
            mode,
            binary_found: self.wallet_pool.binary_found(),
            node,
        })
    }

    async fn wallet_rpc_restart(&self, index: usize) -> HostRpcResp {
        match self.wallet_pool.restart(index).await {
            Ok(()) => {
                self.db
                    .record_audit("WALLET_RPC_RESTART", &format!("worker={index}"))
                    .await;
                ok_envelope(WalletRpcRestartData { restarted: index })
            }
            Err(e) => err_resp(422, e),
        }
    }

    async fn create_project(&self, req: CreateProjectReq) -> HostRpcResp {
        let name = req.name.trim();
        if name.is_empty() || name.chars().count() > 80 {
            return err_resp(400, "项目名称长度需为 1-80 个字符");
        }
        let note = req.note.as_deref().unwrap_or("").trim();
        let kind = req.kind.as_deref().unwrap_or("swap");
        match self.db.create_project(name, note, kind).await {
            Ok(p) => {
                self.db
                    .record_audit("PROJECT_CREATE", &format!("id={} kind={}", p.id, p.kind))
                    .await;
                ok_envelope(p)
            }
            Err(e) => err_resp(500, e),
        }
    }

    async fn get_project(&self, id: &str) -> HostRpcResp {
        let project = match self.db.get_project(id).await {
            Ok(Some(p)) => p,
            Ok(None) => return err_resp(404, "项目不存在"),
            Err(e) => return err_resp(500, e),
        };
        let wallets = match self.db.list_wallets(id).await {
            Ok(w) => w,
            Err(e) => return err_resp(500, e),
        };
        let transactions = match self.db.list_transactions(id).await {
            Ok(t) => t,
            Err(e) => return err_resp(500, e),
        };
        ok_envelope(ProjectDetailData {
            project,
            wallets,
            transactions,
        })
    }

    async fn update_project(&self, id: &str, req: CreateProjectReq) -> HostRpcResp {
        let name = req.name.trim();
        if name.is_empty() || name.chars().count() > 80 {
            return err_resp(400, "项目名称长度需为 1-80 个字符");
        }
        match self
            .db
            .update_project(id, name, req.note.as_deref().unwrap_or("").trim())
            .await
        {
            Ok(true) => ok_envelope(UpdateResultData { updated: true }),
            Ok(false) => err_resp(404, "项目不存在"),
            Err(e) => err_resp(500, e),
        }
    }

    async fn destroy_project(&self, id: &str) -> HostRpcResp {
        if Uuid::parse_str(id).is_err() {
            return err_resp(400, "无效的项目 ID");
        }
        match self.db.get_project(id).await {
            Ok(Some(_)) => {}
            Ok(None) => return err_resp(404, "项目不存在或已被删除"),
            Err(e) => return err_resp(500, e),
        }
        let wallet_ids: Vec<String> = match self.db.list_wallets(id).await {
            Ok(ws) => ws.into_iter().map(|w| w.id).collect(),
            Err(e) => return err_resp(500, e),
        };
        for wid in &wallet_ids {
            self.wallet_pool
                .close_wallet_if_open(&format!("xmr_{wid}"))
                .await;
            self.wallet_pool.forget_wallet(&format!("xmr_{wid}"));
        }
        let wallets_dir = self.wallet_pool.wallet_dir().to_path_buf();
        let id_owned = id.to_string();
        let erased = tokio::task::spawn_blocking(move || {
            wipe_project_wallet_files(&wallets_dir, &id_owned, &wallet_ids)
        })
        .await
        .unwrap_or(0);

        match self.db.delete_project(id).await {
            Ok(true) => {
                self.db
                    .insert_log(
                        None,
                        "info",
                        "project",
                        &format!("项目 {id} 已安全销毁（擦除 {erased} 个钱包文件）"),
                        "",
                    )
                    .await;
                self.db
                    .record_audit("PROJECT_DESTROY", &format!("id={id} erased_files={erased}"))
                    .await;
                ok_envelope(DestroyProjectData {
                    destroyed: true,
                    erased_files: erased,
                })
            }
            Ok(false) => err_resp(404, "项目不存在或已被删除"),
            Err(e) => err_resp(500, e),
        }
    }

    async fn update_wallet(
        &self,
        project_id: &str,
        wallet_id: &str,
        req: UpdateWalletReq,
    ) -> HostRpcResp {
        let label = req.label.trim();
        if label.is_empty() || label.chars().count() > 40 {
            return err_resp(400, "钱包名称长度需为 1-40 个字符");
        }
        let note = req.note.trim();
        if note.chars().count() > 500 {
            return err_resp(400, "备注长度不能超过 500 个字符");
        }
        match self
            .db
            .update_wallet_meta(project_id, wallet_id, label, note)
            .await
        {
            Ok(true) => ok_envelope(UpdateResultData { updated: true }),
            Ok(false) => err_resp(404, "钱包不存在"),
            Err(e) => err_resp(500, e),
        }
    }

    pub(super) async fn ensure_project_exists(&self, project_id: &str) -> Result<(), HostRpcResp> {
        match self.db.get_project(project_id).await {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(err_resp(404, "项目不存在")),
            Err(e) => Err(err_resp(500, e)),
        }
    }

    async fn get_ui_pref(&self, key: &str) -> HostRpcResp {
        let cleaned = key.trim();
        if cleaned.is_empty()
            || cleaned.len() > 128
            || !cleaned
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
        {
            return err_resp(400, "非法偏好键名");
        }
        match self.db.get_ui_pref(cleaned).await {
            Ok(value) => ok_envelope(UiPrefData {
                key: cleaned.to_string(),
                value,
            }),
            Err(e) => err_resp(500, e),
        }
    }

    async fn set_ui_pref(&self, key: &str, value: &str) -> HostRpcResp {
        let cleaned = key.trim();
        if cleaned.is_empty()
            || cleaned.len() > 128
            || !cleaned
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
        {
            return err_resp(400, "非法偏好键名");
        }
        if value.len() > 64 * 1024 {
            return err_resp(400, "偏好值体积超过 64 KiB 限制");
        }
        match self.db.set_ui_pref(cleaned, value).await {
            Ok(()) => ok_envelope(UiPrefData {
                key: cleaned.to_string(),
                value: value.to_string(),
            }),
            Err(e) => err_resp(500, e),
        }
    }
}

fn wipe_project_wallet_files(wallets_dir: &Path, project_id: &str, wallet_ids: &[String]) -> usize {
    let mut erased = 0usize;
    let Ok(rd) = std::fs::read_dir(wallets_dir) else {
        return 0;
    };
    let pid_prefix = format!("xmr_{project_id}_");
    for entry in rd.flatten() {
        if let Ok(fname) = entry.file_name().into_string() {
            let matches_project = fname.starts_with(&pid_prefix)
                || wallet_ids.iter().any(|wid| {
                    fname == format!("xmr_{wid}")
                        || fname == format!("xmr_{wid}.keys")
                        || fname == format!("xmr_{wid}.address.txt")
                });
            if matches_project && secure_wipe_file(&entry.path()) {
                erased += 1;
            }
        }
    }
    erased
}

fn secure_wipe_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    let len = usize::try_from(meta.len())
        .unwrap_or(0)
        .min(16 * 1024 * 1024);
    let mut buf = vec![0u8; len];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    if let Err(e) = std::fs::write(path, &buf) {
        eprintln!("✗ [local-host] 安全覆写文件 {} 失败: {e}", path.display());
    }
    std::fs::remove_file(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_wipe_overwrites_and_deletes_matching_project_files() {
        let dir = std::env::temp_dir().join(format!(
            "easyswapcash_wipe_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("xmr_proj-99_keys");
        let keep = dir.join("xmr_other_keys");
        std::fs::write(&target, b"sensitive-key-material").unwrap();
        std::fs::write(&keep, b"unrelated").unwrap();

        let count = wipe_project_wallet_files(&dir, "proj-99", &[]);
        assert_eq!(count, 1);
        assert!(!target.exists());
        assert!(keep.exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
