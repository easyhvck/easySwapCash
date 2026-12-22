//! 真实 `monerod` 守护进程 JSON-RPC 客户端（双通道隔离）：
//! - 显式配置的本机回环节点（127.0.0.1 / localhost / [::1]）：使用专用本机回环 HTTP 客户端；
//! - 远程公网节点：强制经受控 `EgressClient`（HTTPS + 白名单域名 + DNS Pinning + 私网拦截 + 禁 3xx）。

use crate::egress::EgressClient;
use easyswapcash_local_shared::{NodeSyncInfoData, NodeSyncStatus, SyncPeerInfo, SyncSpanInfo};
use reqwest::redirect::Policy;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const STALL_SECS: u64 = 1800;
const MAX_DAEMON_BODY_BYTES: usize = 4 * 1024 * 1024;

fn lock_unpoison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn normalize_node_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if is_loopback_host_port(trimmed) || is_bare_ip_host_port(trimmed) {
        format!("http://{trimmed}")
    } else {
        format!("https://{trimmed}")
    }
}

fn is_bare_ip_host_port(raw: &str) -> bool {
    let host_part = raw.split('/').next().unwrap_or("");
    if let Some(rest) = host_part.strip_prefix('[') {
        if let Some((ip_s, _)) = rest.split_once(']') {
            return ip_s.parse::<IpAddr>().is_ok();
        }
        return false;
    }
    let ip_s = host_part.split(':').next().unwrap_or("");
    ip_s.parse::<IpAddr>().is_ok()
}

fn is_link_local_or_metadata(host: &str) -> bool {
    let trimmed = host.trim_matches(['[', ']']);
    let Ok(ip) = trimmed.parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(v4) => v4.is_link_local() || v4.is_unspecified() || v4.is_broadcast(),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_unspecified() || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

pub fn is_loopback_host_port(raw: &str) -> bool {
    let s = raw
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    s == "127.0.0.1"
        || s.starts_with("127.0.0.1:")
        || s == "localhost"
        || s.starts_with("localhost:")
        || s == "[::1]"
        || s.starts_with("[::1]:")
}

#[derive(Debug, Deserialize, Clone)]
pub struct DaemonInfo {
    #[serde(default)]
    pub height: u64,
    #[serde(default)]
    pub target_height: u64,
    #[serde(default)]
    pub synchronized: bool,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub nettype: String,
    #[serde(default)]
    pub mainnet: bool,
    #[serde(default)]
    pub testnet: bool,
    #[serde(default)]
    pub stagenet: bool,
    #[serde(default)]
    pub difficulty: u64,
    #[serde(default)]
    pub tx_count: u64,
    #[serde(default)]
    pub tx_pool_size: u64,
    #[serde(default)]
    pub outgoing_connections_count: u64,
    #[serde(default)]
    pub incoming_connections_count: u64,
    #[serde(default)]
    pub database_size: u64,
    #[serde(default)]
    pub free_space: u64,
    #[serde(default)]
    pub start_time: u64,
    #[serde(default)]
    pub busy_syncing: bool,
}

#[derive(Debug, Deserialize)]
struct DaemonRpcResp<T> {
    result: Option<T>,
}

#[derive(Debug, Deserialize)]
struct RawSyncInfo {
    #[serde(default)]
    height: u64,
    #[serde(default)]
    target_height: u64,
    #[serde(default)]
    peers: Vec<RawSyncPeer>,
    #[serde(default)]
    spans: Vec<SyncSpanInfo>,
    #[serde(default)]
    status: String,
}

#[derive(Debug, Deserialize)]
struct RawSyncPeer {
    info: SyncPeerInfo,
}

#[derive(Debug, Deserialize)]
struct FeeEstimateResp {
    #[serde(default)]
    fee: u64,
}

#[derive(Debug, Deserialize)]
struct GetTxsResp {
    #[serde(default)]
    txs: Vec<TxEntry>,
}

#[derive(Debug, Deserialize)]
struct TxEntry {
    #[serde(default)]
    tx_hash: String,
    #[serde(default)]
    in_pool: bool,
    #[serde(default)]
    block_height: u64,
    #[serde(default)]
    double_spend_seen: bool,
}

#[derive(Debug, Clone)]
pub struct ChainTxState {
    pub tx_hash: String,
    pub in_pool: bool,
    pub block_height: u64,
    pub double_spend_seen: bool,
}

#[derive(Clone)]
pub struct MonerodRpc {
    egress: EgressClient,
    loopback_client: Client,
    last_progress: Arc<Mutex<(u64, u64)>>,
}

impl MonerodRpc {
    pub fn new(egress: EgressClient) -> Self {
        let loopback_client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            egress,
            loopback_client,
            last_progress: Arc::new(Mutex::new((0, unix_now()))),
        }
    }

    async fn direct_monerod_post(&self, base: &str, full: &str, body: String) -> Result<String, String> {
        let parsed = url::Url::parse(full).map_err(|e| format!("节点 URL 格式无效: {e}"))?;
        if let Some(host) = parsed.host_str() {
            if is_link_local_or_metadata(host) {
                return Err(format!("拦截非法元数据/链路本地地址: {host}"));
            }
        }
        let resp = self
            .loopback_client
            .post(full)
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| {
                if e.is_connect() {
                    format!("节点未启动或拒绝连接 ({base})")
                } else if e.is_timeout() {
                    format!("节点请求超时 ({base})")
                } else {
                    format!("节点请求失败 ({base}): {e}")
                }
            })?;
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            return Err(format!("已拦截节点 3xx 重定向响应 (HTTP {status})"));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("读取节点响应失败: {e}"))?;
        if bytes.len() > MAX_DAEMON_BODY_BYTES {
            return Err("节点响应体积超过 4 MiB 安全上限".into());
        }
        if !(200..300).contains(&status) {
            return Err(format!("节点返回 HTTP {status}"));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn post_json(
        &self,
        node_url: &str,
        path: &str,
        body: String,
        extra_domains: &[String],
    ) -> Result<String, String> {
        let base = normalize_node_base_url(node_url);
        let full = format!("{base}{path}");
        // 本机回环或外置 config.json 显式登记的远端纯功能 Monero HTTP/IP 节点：走专用直连通道（禁代理/禁3xx/禁元数据IP）
        if is_loopback_host_port(&base) || base.starts_with("http://") {
            return self.direct_monerod_post(&base, &full, body).await;
        }

        let headers = [("Content-Type", "application/json")];
        let resp = self
            .egress
            .post_body(&full, extra_domains, &headers, body)
            .await?;
        if !resp.is_success() {
            return Err(format!("远程节点返回 HTTP {}", resp.status));
        }
        Ok(resp.body)
    }

    pub async fn get_info(
        &self,
        node_url: &str,
        extra_domains: &[String],
    ) -> Result<DaemonInfo, String> {
        let body = json!({ "jsonrpc": "2.0", "id": "0", "method": "get_info" }).to_string();
        let text = self
            .post_json(node_url, "/json_rpc", body, extra_domains)
            .await?;
        let parsed: DaemonRpcResp<DaemonInfo> =
            serde_json::from_str(&text).map_err(|e| format!("解析 get_info 响应失败: {e}"))?;
        parsed
            .result
            .ok_or_else(|| "get_info 响应缺少 result 字段".to_string())
    }

    pub async fn sync_info(
        &self,
        node_url: &str,
        extra_domains: &[String],
    ) -> Result<NodeSyncInfoData, String> {
        let body = json!({ "jsonrpc": "2.0", "id": "0", "method": "sync_info" }).to_string();
        let text = self
            .post_json(node_url, "/json_rpc", body, extra_domains)
            .await?;
        let parsed: DaemonRpcResp<RawSyncInfo> =
            serde_json::from_str(&text).map_err(|e| format!("解析 sync_info 响应失败: {e}"))?;
        let raw = parsed
            .result
            .ok_or_else(|| "sync_info 响应缺少 result 字段".to_string())?;
        Ok(NodeSyncInfoData {
            online: true,
            height: raw.height,
            target_height: raw.target_height,
            peers: raw.peers.into_iter().map(|p| p.info).collect(),
            spans: raw.spans,
            status: raw.status,
        })
    }

    pub async fn fee_per_byte(
        &self,
        node_url: &str,
        extra_domains: &[String],
    ) -> Result<u64, String> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": "0",
            "method": "get_fee_estimate",
            "params": { "grace_blocks": 10 }
        })
        .to_string();
        let text = self
            .post_json(node_url, "/json_rpc", body, extra_domains)
            .await?;
        let parsed: DaemonRpcResp<FeeEstimateResp> = serde_json::from_str(&text)
            .map_err(|e| format!("解析 get_fee_estimate 响应失败: {e}"))?;
        Ok(parsed.result.map(|r| r.fee).unwrap_or(20_000))
    }

    pub async fn get_tx_status(
        &self,
        node_url: &str,
        tx_hashes: &[String],
        extra_domains: &[String],
    ) -> Result<Vec<ChainTxState>, String> {
        if tx_hashes.is_empty() {
            return Ok(Vec::new());
        }
        let body = json!({
            "txs_hashes": tx_hashes,
            "decode_as_json": false
        })
        .to_string();
        let text = self
            .post_json(node_url, "/get_transactions", body, extra_domains)
            .await?;
        let parsed: GetTxsResp = serde_json::from_str(&text)
            .map_err(|e| format!("解析 get_transactions 响应失败: {e}"))?;
        Ok(parsed
            .txs
            .into_iter()
            .map(|t| ChainTxState {
                tx_hash: t.tx_hash,
                in_pool: t.in_pool,
                block_height: t.block_height,
                double_spend_seen: t.double_spend_seen,
            })
            .collect())
    }

    pub async fn build_sync_status(
        &self,
        node_name: &str,
        node_url: &str,
        extra_domains: &[String],
    ) -> NodeSyncStatus {
        match self.get_info(node_url, extra_domains).await {
            Ok(info) => {
                let target = if info.target_height > info.height {
                    info.target_height
                } else {
                    info.height
                };
                let progress = if info.synchronized || target == 0 {
                    100.0
                } else {
                    ((info.height as f64) / (target as f64) * 100.0).min(99.99)
                };
                let now = unix_now();
                let stalled = if info.synchronized {
                    let mut p = lock_unpoison(&self.last_progress);
                    *p = (info.height, now);
                    false
                } else {
                    let mut p = lock_unpoison(&self.last_progress);
                    if info.height > p.0 {
                        *p = (info.height, now);
                        false
                    } else {
                        now.saturating_sub(p.1) > STALL_SECS
                    }
                };
                let nettype = if !info.nettype.is_empty() {
                    info.nettype.clone()
                } else if info.mainnet {
                    "mainnet".to_string()
                } else if info.testnet {
                    "testnet".to_string()
                } else if info.stagenet {
                    "stagenet".to_string()
                } else {
                    "unknown".to_string()
                };
                let uptime = if info.start_time > 0 && now >= info.start_time {
                    now - info.start_time
                } else {
                    0
                };
                let status_text = if info.synchronized {
                    format!("{node_name} 已同步（高度 {}）", info.height)
                } else if stalled {
                    format!("{node_name} 同步停滞（高度 {}/{target}）", info.height)
                } else {
                    format!("{node_name} 同步中（{progress:.1}%）")
                };
                NodeSyncStatus {
                    online: true,
                    height: info.height,
                    target_height: target,
                    progress,
                    synchronized: info.synchronized,
                    busy_syncing: info.busy_syncing,
                    peers: info
                        .outgoing_connections_count
                        .saturating_add(info.incoming_connections_count),
                    nettype,
                    version: info.version,
                    difficulty: info.difficulty,
                    tx_count: info.tx_count,
                    tx_pool_size: info.tx_pool_size,
                    database_size: info.database_size,
                    free_space: info.free_space,
                    uptime,
                    active_node: node_name.to_string(),
                    active_node_url: node_url.to_string(),
                    status_text,
                    stalled,
                }
            }
            Err(err) => NodeSyncStatus {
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
                active_node: node_name.to_string(),
                active_node_url: node_url.to_string(),
                status_text: err,
                stalled: false,
            },
        }
    }

    pub fn raw_info_to_json(info: &DaemonInfo) -> Value {
        json!({
            "online": true,
            "height": info.height,
            "target_height": info.target_height,
            "synchronized": info.synchronized,
            "status": info.status,
            "version": info.version,
            "nettype": info.nettype,
            "difficulty": info.difficulty,
            "tx_count": info.tx_count,
            "tx_pool_size": info.tx_pool_size,
            "peers": info.outgoing_connections_count.saturating_add(info.incoming_connections_count),
            "database_size": info.database_size,
            "free_space": info.free_space,
            "busy_syncing": info.busy_syncing,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_loopback_and_remote_node_urls() {
        assert_eq!(normalize_node_base_url("127.0.0.1:18081"), "http://127.0.0.1:18081");
        assert_eq!(
            normalize_node_base_url("node.moneroworld.com:18089"),
            "https://node.moneroworld.com:18089"
        );
        assert!(is_loopback_host_port("http://127.0.0.1:18081"));
        assert!(!is_loopback_host_port("https://node.moneroworld.com:18089"));
    }
}
