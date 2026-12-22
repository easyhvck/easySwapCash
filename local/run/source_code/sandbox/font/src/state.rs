use crate::api::{api_get_data, api_put_data, encode_query_component, set_location_hash};
use dioxus::prelude::*;
use easyswapcash_local_shared::{
    AuditEventItem, EgressDomainItem, ErrorLog, NodePoolSnapshot, NodeSyncInfoData,
    NodeSyncStatus, Project, ProjectDetailData, ServerIpData, SetUiPrefReq, SwapConfigData,
    UiPrefData, VaultStatus, WalletJobInfo, WalletRpcStatusData,
};
use gloo_timers::future::TimeoutFuture;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    SwapProjects,
    TradeZone,
    NodePool,
    Tasks,
    Security,
    Deploy,
    Principle,
}

impl Tab {
    pub fn hash_slug(self) -> &'static str {
        match self {
            Tab::SwapProjects => "swap",
            Tab::TradeZone => "trade",
            Tab::NodePool => "nodes",
            Tab::Tasks => "tasks",
            Tab::Security => "security",
            Tab::Deploy => "deploy",
            Tab::Principle => "principle",
        }
    }

    pub fn from_hash(hash: &str) -> (Tab, Option<String>) {
        let trimmed = hash.trim_start_matches('#').trim_start_matches('/');
        let mut parts = trimmed.splitn(2, '/');
        let head = parts.next().unwrap_or("");
        let rest = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        match head {
            "trade" => (Tab::TradeZone, rest),
            "nodes" => (Tab::NodePool, None),
            "tasks" => (Tab::Tasks, None),
            "security" | "logs" => (Tab::Security, None),
            "deploy" => (Tab::Deploy, None),
            "principle" => (Tab::Principle, None),
            _ => (Tab::SwapProjects, rest),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct AppState {
    pub lang: Signal<Lang>,
    pub active_tab: Signal<Tab>,
    pub swap_projects: Signal<Vec<Project>>,
    pub trade_projects: Signal<Vec<Project>>,
    pub selected_project: Signal<Option<ProjectDetailData>>,
    pub selected_trade_project: Signal<Option<ProjectDetailData>>,
    pub vault: Signal<VaultStatus>,
    pub node_status: Signal<Option<NodeSyncStatus>>,
    pub node_sync_info: Signal<Option<NodeSyncInfoData>>,
    pub node_pool: Signal<Option<NodePoolSnapshot>>,
    pub server_ip: Signal<Option<ServerIpData>>,
    pub swap_config: Signal<SwapConfigData>,
    pub tasks: Signal<Vec<WalletJobInfo>>,
    pub wallet_rpc: Signal<Option<WalletRpcStatusData>>,
    pub logs: Signal<Vec<ErrorLog>>,
    pub egress_domains: Signal<Vec<EgressDomainItem>>,
    pub audit_events: Signal<Vec<AuditEventItem>>,
    pub sync_banner_dismissed: Signal<bool>,
    pub toast: Signal<Option<(String, String)>>,
}

impl AppState {
    pub fn use_init() -> Self {
        Self {
            lang: use_signal(|| Lang::Zh),
            active_tab: use_signal(|| Tab::SwapProjects),
            swap_projects: use_signal(Vec::new),
            trade_projects: use_signal(Vec::new),
            selected_project: use_signal(|| None),
            selected_trade_project: use_signal(|| None),
            vault: use_signal(|| VaultStatus {
                initialized: false,
                unlocked: false,
                remaining_secs: 0,
                retry_after: 0,
            }),
            node_status: use_signal(|| None),
            node_sync_info: use_signal(|| None),
            node_pool: use_signal(|| None),
            server_ip: use_signal(|| None),
            swap_config: use_signal(|| SwapConfigData {
                swap: Vec::new(),
                fixedfloat_configured: false,
            }),
            tasks: use_signal(Vec::new),
            wallet_rpc: use_signal(|| None),
            logs: use_signal(Vec::new),
            egress_domains: use_signal(Vec::new),
            audit_events: use_signal(Vec::new),
            sync_banner_dismissed: use_signal(|| false),
            toast: use_signal(|| None),
        }
    }

    pub fn tr(&self, zh: &'static str, en: &'static str) -> &'static str {
        match (self.lang)() {
            Lang::Zh => zh,
            Lang::En => en,
        }
    }

    pub fn active_jobs_count(&self) -> usize {
        (self.tasks)()
            .iter()
            .filter(|j| matches!(j.status.as_str(), "queued" | "running"))
            .count()
    }

    pub fn set_notice(mut self, kind: &str, msg: impl Into<String>) {
        self.toast.set(Some((kind.to_string(), msg.into())));
    }

    pub fn navigate(mut self, tab: Tab) {
        self.active_tab.set(tab);
        set_location_hash(tab.hash_slug());
    }

    pub async fn load_ui_pref(&self, key: &str) -> Option<String> {
        let url = format!("/api/ui-prefs/{}", encode_query_component(key));
        api_get_data::<UiPrefData>(&url)
            .await
            .ok()
            .map(|d| d.value)
            .filter(|s| !s.is_empty())
    }

    pub async fn save_ui_pref(&self, key: &str, value: String) {
        let url = format!("/api/ui-prefs/{}", encode_query_component(key));
        if let Err(err) = api_put_data::<_, UiPrefData>(&url, &SetUiPrefReq { value }).await {
            self.set_notice("error", err);
        }
    }

    pub async fn refresh_all(mut self) {
        if let Ok(v) = api_get_data::<Vec<Project>>("/api/projects?kind=swap").await {
            self.swap_projects.set(v);
        }
        if let Ok(v) = api_get_data::<Vec<Project>>("/api/projects?kind=trade").await {
            self.trade_projects.set(v);
        }
        if let Ok(v) = api_get_data::<VaultStatus>("/api/vault/status").await {
            self.vault.set(v);
        }
        self.refresh_node().await;
        if let Ok(v) = api_get_data::<SwapConfigData>("/api/config/swap").await {
            self.swap_config.set(v);
        }
        if let Ok(v) = api_get_data::<Vec<WalletJobInfo>>("/api/tasks").await {
            self.tasks.set(v);
        }
        if let Ok(v) = api_get_data::<WalletRpcStatusData>("/api/wallet-rpc/status").await {
            self.wallet_rpc.set(Some(v));
        }
        if let Ok(v) = api_get_data::<Vec<ErrorLog>>("/api/logs?limit=50&offset=0").await {
            self.logs.set(v);
        }
        if let Ok(v) = api_get_data::<Vec<EgressDomainItem>>("/api/egress/domains").await {
            self.egress_domains.set(v);
        }
        if let Ok(v) = api_get_data::<Vec<AuditEventItem>>("/api/audit/events?limit=80").await {
            self.audit_events.set(v);
        }
    }

    pub async fn refresh_vault(mut self) {
        if let Ok(v) = api_get_data::<VaultStatus>("/api/vault/status").await {
            self.vault.set(v);
        }
    }

    pub async fn refresh_node(mut self) {
        match api_get_data::<NodeSyncStatus>("/api/node/status").await {
            Ok(v) => {
                self.node_status.set(Some(v));
            }
            Err(err) => {
                self.node_status.set(Some(NodeSyncStatus {
                    online: false,
                    height: 0,
                    target_height: 0,
                    progress: 0.0,
                    synchronized: false,
                    busy_syncing: false,
                    peers: 0,
                    nettype: "unknown".to_string(),
                    version: String::new(),
                    difficulty: 0,
                    tx_count: 0,
                    tx_pool_size: 0,
                    database_size: 0,
                    free_space: 0,
                    uptime: 0,
                    active_node: "发布服务器".to_string(),
                    active_node_url: String::new(),
                    status_text: err,
                    stalled: false,
                }));
                self.node_sync_info.set(None);
                self.node_pool.set(None);
                return;
            }
        }
        if let Ok(v) = api_get_data::<NodeSyncInfoData>("/api/node/sync-info").await {
            self.node_sync_info.set(Some(v));
        }
        if let Ok(v) = api_get_data::<NodePoolSnapshot>("/api/node/pool").await {
            self.node_pool.set(Some(v));
        }
    }

    pub async fn refresh_tasks(mut self) {
        if let Ok(v) = api_get_data::<Vec<WalletJobInfo>>("/api/tasks").await {
            self.tasks.set(v);
        }
        if let Ok(v) = api_get_data::<WalletRpcStatusData>("/api/wallet-rpc/status").await {
            self.wallet_rpc.set(Some(v));
        }
    }

    pub async fn refresh_security(mut self) {
        if let Ok(v) = api_get_data::<Vec<EgressDomainItem>>("/api/egress/domains").await {
            self.egress_domains.set(v);
        }
        if let Ok(v) = api_get_data::<Vec<AuditEventItem>>("/api/audit/events?limit=80").await {
            self.audit_events.set(v);
        }
    }

    pub async fn refresh_logs(mut self, level: &str, q: &str, limit: i64, offset: i64) {
        let mut url = format!("/api/logs?limit={limit}&offset={offset}");
        if !level.is_empty() && level != "all" {
            url.push_str("&level=");
            url.push_str(&encode_query_component(level));
        }
        if !q.trim().is_empty() {
            url.push_str("&q=");
            url.push_str(&encode_query_component(q.trim()));
        }
        if let Ok(v) = api_get_data::<Vec<ErrorLog>>(&url).await {
            self.logs.set(v);
        }
    }

    pub async fn load_project(mut self, id: String) {
        set_location_hash(&format!("swap/{id}"));
        match api_get_data::<ProjectDetailData>(&format!("/api/projects/{id}")).await {
            Ok(detail) => self.selected_project.set(Some(detail)),
            Err(e) => self.set_notice("error", e),
        }
    }

    pub async fn load_trade_project(mut self, id: String) {
        set_location_hash(&format!("trade/{id}"));
        match api_get_data::<ProjectDetailData>(&format!("/api/projects/{id}")).await {
            Ok(detail) => self.selected_trade_project.set(Some(detail)),
            Err(e) => self.set_notice("error", e),
        }
    }

    /// 轮询后台异步任务直到结束，自动刷新项目与任务中心
    pub fn watch_async_job(
        mut self,
        job_id: String,
        project_id: String,
        is_trade: bool,
    ) {
        if job_id.is_empty() {
            spawn(async move {
                if is_trade {
                    self.load_trade_project(project_id).await;
                } else {
                    self.load_project(project_id).await;
                }
            });
            return;
        }
        spawn(async move {
            for _ in 0..3600 {
                TimeoutFuture::new(1500).await;
                if let Ok(list) = api_get_data::<Vec<WalletJobInfo>>("/api/tasks").await {
                    let found = list.iter().find(|j| j.id == job_id).cloned();
                    self.tasks.set(list);
                    if let Some(j) = found {
                        if matches!(j.status.as_str(), "done" | "error" | "cancelled") {
                            if j.status == "done" {
                                self.set_notice("info", format!("{}：{}", j.title, j.message));
                            } else {
                                self.set_notice("error", format!("{}：{}", j.title, j.message));
                            }
                            if is_trade {
                                self.load_trade_project(project_id).await;
                            } else {
                                self.load_project(project_id).await;
                            }
                            self.refresh_tasks().await;
                            return;
                        }
                    }
                }
            }
        });
    }
}
