use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub note: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

fn default_kind() -> String {
    "swap".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Wallet {
    pub id: String,
    pub project_id: String,
    pub wallet_type: String,
    pub label: String,
    pub address: String,
    #[serde(default)]
    pub balance: f64,
    pub created_at: String,
    #[serde(default)]
    pub restore_height: i64,
    #[serde(default)]
    pub synced_height: i64,
    #[serde(default)]
    pub unlocked_balance: f64,
    #[serde(default)]
    pub synced_at: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Transaction {
    pub id: String,
    pub project_id: String,
    pub tx_type: String,
    pub from_wallet_id: String,
    pub to_address: String,
    pub amount: f64,
    pub currency: String,
    pub tx_hash: String,
    pub status: String,
    pub detail: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackgroundTask {
    pub id: String,
    pub project_id: String,
    pub task_type: String,
    pub status: String,
    pub progress: u32,
    pub total: u32,
    pub message: String,
    pub result: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JobLogLine {
    pub at: String,
    pub level: String,
    pub msg: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WalletJobInfo {
    pub id: String,
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub worker: Option<usize>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
    pub status: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub progress: Option<f64>,
    #[serde(default)]
    pub eta_secs: Option<u64>,
    #[serde(default)]
    pub logs: Vec<JobLogLine>,
    pub created_at: String,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkerStatusItem {
    pub index: usize,
    pub url: String,
    pub managed: bool,
    #[serde(default)]
    pub pid: Option<u32>,
    pub busy: bool,
    #[serde(default)]
    pub open_wallet: Option<String>,
    #[serde(default)]
    pub open_wallet_label: Option<String>,
    #[serde(default)]
    pub current_call: Option<String>,
    #[serde(default)]
    pub call_secs: u64,
    #[serde(default)]
    pub restarts: u32,
    #[serde(default)]
    pub uptime_secs: u64,
    #[serde(default)]
    pub log_tail: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WalletRpcNodeBrief {
    pub online: bool,
    pub url: String,
    pub name: String,
    pub height: u64,
    pub synchronized: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WalletRpcStatusData {
    pub workers: Vec<WorkerStatusItem>,
    pub mode: String,
    #[serde(default)]
    pub binary_found: bool,
    #[serde(default)]
    pub node: Option<WalletRpcNodeBrief>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ErrorLog {
    pub id: String,
    pub project_id: Option<String>,
    pub level: String,
    pub source: String,
    pub message: String,
    pub detail: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SwapProvider {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SwapConfigData {
    #[serde(default)]
    pub swap: Vec<SwapProvider>,
    #[serde(default)]
    pub fixedfloat_configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SwapQuoteLeg {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub amount: String,
    #[serde(default)]
    pub rate: String,
    #[serde(default)]
    pub min: String,
    #[serde(default)]
    pub max: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SwapPriceData {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub from: Option<SwapQuoteLeg>,
    #[serde(default)]
    pub to: Option<SwapQuoteLeg>,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SwapOrderCurrency {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub amount: String,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub tag: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SwapOrderData {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub order_type: String,
    #[serde(default)]
    pub from: Option<SwapOrderCurrency>,
    #[serde(default)]
    pub to: Option<SwapOrderCurrency>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MnemonicExportData {
    pub wallet_id: String,
    pub label: String,
    pub address: String,
    #[serde(default)]
    pub restore_height: i64,
    #[serde(default)]
    pub height: i64,
    pub mnemonic: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServerIpData {
    pub ip: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DestroyProjectData {
    pub destroyed: bool,
    pub erased_files: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RefreshTxStatusData {
    pub updated: u64,
    #[serde(default)]
    pub checked: u64,
    #[serde(default)]
    pub daemon_height: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UsdtBalanceData {
    pub address: String,
    pub balance: f64,
    pub synced: bool,
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct XmrBalanceData {
    pub wallet_id: String,
    pub address: String,
    pub balance: f64,
    pub unlocked_balance: f64,
    #[serde(default)]
    pub wallet_height: u64,
    #[serde(default)]
    pub daemon_height: u64,
    #[serde(default)]
    pub blocks_to_unlock: u64,
    #[serde(default)]
    pub synced_height: i64,
    #[serde(default)]
    pub restore_height: i64,
    #[serde(default)]
    pub synced_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct XmrEstimateData {
    pub wallet_id: String,
    pub to_address: String,
    pub amount: f64,
    pub estimated_fee: f64,
    pub balance: f64,
    pub unlocked_balance: f64,
    pub sufficient: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SplitTransferData {
    pub transactions: Vec<Transaction>,
    pub total_sent: f64,
    pub total_fee: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WalletRescanData {
    pub wallet_id: String,
    pub synced_height: i64,
    pub balance: f64,
    pub unlocked_balance: f64,
    pub rescanned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CashoutQuoteData {
    pub wallet_id: String,
    pub balance: f64,
    pub unlocked: f64,
    pub locked: bool,
    pub blocks_to_unlock: u64,
    pub receive: f64,
    pub fee: f64,
    #[serde(default)]
    pub left_in_wallet: f64,
    #[serde(default)]
    pub provisional: bool,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct XmrTransferItem {
    pub txid: String,
    pub direction: String,
    pub amount: f64,
    #[serde(default)]
    pub fee: f64,
    #[serde(default)]
    pub height: u64,
    #[serde(default)]
    pub confirmations: u64,
    #[serde(default)]
    pub timestamp: u64,
    #[serde(default)]
    pub unlock_time: u64,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub tx_key: String,
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct XmrHistoryAllItem {
    pub wallet_id: String,
    pub wallet_label: String,
    pub txid: String,
    pub direction: String,
    pub amount: f64,
    #[serde(default)]
    pub fee: f64,
    #[serde(default)]
    pub height: u64,
    #[serde(default)]
    pub confirmations: u64,
    #[serde(default)]
    pub timestamp: u64,
    #[serde(default)]
    pub unlock_time: u64,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub peer_label: String,
    #[serde(default)]
    pub tx_key: String,
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AsyncJobData {
    pub job_id: String,
    pub status: String,
    pub title: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UiPrefData {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetUiPrefReq {
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetUsdtAddressReq {
    pub address: String,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpdateResultData {
    pub updated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CancelTaskData {
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WalletRpcRestartData {
    pub restarted: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeleteEgressData {
    pub deleted: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VaultSetupData {
    pub initialized: bool,
    pub unlocked: bool,
    pub migrated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VaultUnlockData {
    pub unlocked: bool,
    pub remaining_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VaultChangePasswordData {
    pub changed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VaultStatus {
    pub initialized: bool,
    pub unlocked: bool,
    pub remaining_secs: u64,
    pub retry_after: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodePoolItem {
    pub index: usize,
    pub name: String,
    pub url: String,
    pub online: bool,
    pub synced: bool,
    pub height: u64,
    pub target_height: u64,
    pub latency_ms: u64,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub nettype: String,
    pub last_checked: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodePoolSnapshot {
    pub nodes: Vec<NodePoolItem>,
    pub active_index: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeSyncStatus {
    pub online: bool,
    pub height: u64,
    pub target_height: u64,
    pub progress: f64,
    pub synchronized: bool,
    #[serde(default)]
    pub busy_syncing: bool,
    #[serde(default)]
    pub peers: u64,
    #[serde(default)]
    pub nettype: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub difficulty: u64,
    #[serde(default)]
    pub tx_count: u64,
    #[serde(default)]
    pub tx_pool_size: u64,
    #[serde(default)]
    pub database_size: u64,
    #[serde(default)]
    pub free_space: u64,
    #[serde(default)]
    pub uptime: u64,
    pub active_node: String,
    #[serde(default)]
    pub active_node_url: String,
    pub status_text: String,
    pub stalled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SyncPeerInfo {
    pub address: String,
    pub height: u64,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub incoming: bool,
    #[serde(default)]
    pub live_time: u64,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub recv_count: u64,
    #[serde(default)]
    pub send_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SyncSpanInfo {
    #[serde(default)]
    pub connection_id: String,
    pub nblocks: u64,
    #[serde(default)]
    pub rate: u64,
    pub remote_address: String,
    pub size: u64,
    pub speed: u64,
    pub start_block_height: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeSyncInfoData {
    pub online: bool,
    pub height: u64,
    pub target_height: u64,
    #[serde(default)]
    pub peers: Vec<SyncPeerInfo>,
    #[serde(default)]
    pub spans: Vec<SyncSpanInfo>,
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EgressDomainItem {
    pub id: i64,
    pub domain: String,
    pub note: String,
    pub enabled: bool,
    pub builtin: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AuditEventItem {
    pub id: i64,
    pub action: String,
    pub detail: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectDetailData {
    pub project: Project,
    pub wallets: Vec<Wallet>,
    pub transactions: Vec<Transaction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProjectReq {
    pub name: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateWalletReq {
    pub label: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateCleanWalletsReq {
    pub count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradeWalletReq {
    pub mnemonic: Option<String>,
    #[serde(default)]
    pub restore_height: u64,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescanWalletReq {
    #[serde(default)]
    pub restore_height: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SplitAllocation {
    pub wallet_id: String,
    #[serde(default)]
    pub amount: f64,
    #[serde(default)]
    pub sweep: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SplitTransferReq {
    pub allocations: Vec<SplitAllocation>,
    #[serde(default)]
    pub from_wallet_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XmrSendReq {
    pub wallet_id: String,
    pub to_address: String,
    #[serde(default)]
    pub amount: f64,
    #[serde(default)]
    pub sweep: bool,
    #[serde(default)]
    pub tx_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultPasswordReq {
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultChangePasswordReq {
    pub old_password: String,
    pub new_password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwitchNodeReq {
    pub index: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddEgressDomainReq {
    pub domain: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartSwapReq {
    #[serde(default)]
    pub amount: Option<f64>,
    #[serde(default)]
    pub from_ccy: Option<String>,
    #[serde(default)]
    pub to_ccy: Option<String>,
}

pub const PASSWORD_MASK: &str = "********";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployTaskStatus {
    Idle,
    Syncing,
    Building,
    Downloading,
    Publishing,
    Done,
    PublishOk,
    Error,
    PublishError,
}

impl DeployTaskStatus {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Syncing | Self::Building | Self::Downloading | Self::Publishing
        )
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Idle => "空闲",
            Self::Syncing => "同步源码中",
            Self::Building => "远程编译中",
            Self::Downloading => "拉取制品中",
            Self::Publishing => "线上发布中",
            Self::Done => "编译完成",
            Self::PublishOk => "发布成功",
            Self::Error => "编译失败",
            Self::PublishError => "发布失败",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildHostView {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub has_password: bool,
    pub remote_dir: String,
    pub note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployHostView {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub has_password: bool,
    pub remote_dir: String,
    pub listen: String,
    pub service_name: String,
    pub public_url: String,
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildHostUpdate {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub remote_dir: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeployHostUpdate {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub remote_dir: String,
    #[serde(default)]
    pub listen: String,
    #[serde(default)]
    pub service_name: String,
    #[serde(default)]
    pub public_url: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveDeployHostsReq {
    pub build_host: BuildHostUpdate,
    pub deploy_host: DeployHostUpdate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployStatusResp {
    pub enabled: bool,
    pub status: DeployTaskStatus,
    pub log: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub artifact: Option<String>,
    pub artifact_size: Option<String>,
    pub artifact_built_at: Option<String>,
    pub run_url: Option<String>,
    pub build_host: BuildHostView,
    pub deploy_host: DeployHostView,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvCheckItem {
    pub name: String,
    pub ok: bool,
    pub info: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEnvStatusResp {
    pub ready: Option<bool>,
    pub error: Option<String>,
    pub checks: Vec<EnvCheckItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitTaskStatusResp {
    pub status: String,
    pub log: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployActionData {
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiEnvelope<T> {
    pub success: bool,
    pub data: Option<T>,
    pub error: Option<String>,
}

impl<T> ApiEnvelope<T> {
    pub fn ok(data: T) -> Self {
        Self {
            success: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            success: false,
            data: None,
            error: Some(msg.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HostRpcReq {
    Health,
    // Projects
    ListProjects { kind: Option<String> },
    CreateProject { req: CreateProjectReq },
    GetProject { id: String },
    UpdateProject { id: String, req: CreateProjectReq },
    DestroyProject { id: String },
    UpdateWallet { project_id: String, wallet_id: String, req: UpdateWalletReq },
    // Wallets & Transfers
    CreateDirtyWallet { project_id: String },
    CreateCleanWallets { project_id: String, count: u32 },
    CreateTradeWallet { project_id: String, req: TradeWalletReq },
    SetUsdtAddress { project_id: String, req: SetUsdtAddressReq },
    GetUsdtBalance { project_id: String },
    GetXmrBalance { project_id: String, wallet_id: String },
    SplitTransfer { project_id: String, req: SplitTransferReq },
    XmrEstimate { project_id: String, req: XmrSendReq },
    XmrSend { project_id: String, req: XmrSendReq },
    RefreshTxStatus { project_id: String },
    ExportMnemonic { project_id: String, wallet_id: String },
    WalletIncoming { project_id: String, wallet_id: String },
    WalletHistory { project_id: String, wallet_id: String },
    ProjectHistoryAll { project_id: String },
    WalletRescan { project_id: String, wallet_id: String, restore_height: Option<u64> },
    CashoutQuote { project_id: String, wallet_id: String },
    // UI Prefs (replaces browser localStorage cleanly in external DB)
    GetUiPref { key: String },
    SetUiPref { key: String, value: String },
    // Tasks & Wallet RPC
    GetProjectTasks { project_id: String },
    ListTasks,
    CancelTask { id: String },
    WalletRpcStatus,
    WalletRpcRestart { index: usize },
    // Vault
    VaultStatus,
    VaultSetup { password: String },
    VaultUnlock { password: String },
    VaultLock,
    VaultChangePassword { old_password: String, new_password: String },
    // Swap
    GetSwapConfig,
    GetSwapPrice { from: String, to: String, amount: f64 },
    StartSwap { project_id: String, req: StartSwapReq },
    SwapStatus { project_id: String, order_id: String, token: String },
    // Node
    NodeStatus,
    NodeSyncInfo,
    NodeInfo,
    NodePoolList,
    NodePoolSwitch { index: usize },
    NodePoolProbe,
    ServerIp,
    // Logs & Security Egress
    GetLogs {
        project_id: Option<String>,
        level: Option<String>,
        q: Option<String>,
        limit: Option<i64>,
        offset: Option<i64>,
    },
    ListEgressDomains,
    AddEgressDomain { domain: String, note: String },
    DeleteEgressDomain { id: i64 },
    ListAuditEvents { limit: Option<i64> },
    // Deploy (Remote Linux Build & Publish)
    DeployStatus,
    DeploySaveHosts { req: Box<SaveDeployHostsReq> },
    DeployEnvCheck,
    DeployInitHost,
    DeployInitStatus,
    DeployAll,
    DeployCancel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostRpcResp {
    Json { data: Value },
    Err { code: u16, error: String },
}

pub fn mask_secret(s: &str) -> String {
    let trimmed = s.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "********".to_string();
    }
    let head: String = chars.iter().take(4).collect();
    let tail: String = chars.iter().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("{head}****{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_short_and_long_secrets() {
        assert_eq!(mask_secret("abc"), "********");
        assert_eq!(mask_secret("1234567890abcdef"), "1234****cdef");
    }
}
