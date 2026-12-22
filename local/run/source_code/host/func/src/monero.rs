//! 真实 `monero-wallet-rpc` JSON-RPC 2.0 客户端（仅允许宿主内部连接本机回环 wallet-rpc）。

use easyswapcash_local_shared::XmrTransferItem;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 20 秒内已同步的钱包视为新鲜，避免重复 refresh 往返
pub const FRESH_SECS: u64 = 20;

pub fn xmr_to_atomic(x: f64) -> u64 {
    if !x.is_finite() || x <= 0.0 {
        return 0;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "已前置校验 finite 且 > 0，piconero 转换在 u64 安全范围内"
    )]
    {
        (x * 1e12).round().max(0.0) as u64
    }
}

pub fn atomic_to_xmr(a: u64) -> f64 {
    (a as f64) / 1e12
}

fn lock_unpoison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn explain_rpc_error(code: i64, msg: &str) -> String {
    let hint = match code {
        -17 => "余额不足（金额 + 网络费超过已解锁余额；新到账或找零需 10 个区块解锁）",
        -16 => "交易被节点拒绝",
        -2 => "收款地址无效",
        -13 => "wallet-rpc 当前没有打开钱包",
        -1 => "钱包内部错误",
        -20 => "金额为 0",
        -21 => "钱包文件已存在",
        -22 => "钱包密码错误或文件损坏",
        -38 => "钱包未与节点连接",
        _ => "",
    };
    if hint.is_empty() {
        format!("wallet-rpc 错误 {code}：{msg}")
    } else {
        format!("{hint}（wallet-rpc {code}: {msg}）")
    }
}

fn redact_value(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, val)| {
                    let lower = k.to_ascii_lowercase();
                    let secret = [
                        "password", "seed", "key", "mnemonic", "spendkey", "viewkey",
                    ]
                    .iter()
                    .any(|s| lower.contains(s));
                    (
                        k.clone(),
                        if secret {
                            json!("***")
                        } else {
                            redact_value(val)
                        },
                    )
                })
                .collect(),
        ),
        Value::Array(arr) => Value::Array(arr.iter().map(redact_value).collect()),
        other => other.clone(),
    }
}

struct CallMark(Arc<Mutex<Option<(String, Instant)>>>);
impl Drop for CallMark {
    fn drop(&mut self) {
        *lock_unpoison(&self.0) = None;
    }
}

#[derive(Debug, Deserialize)]
struct RpcResponse<T> {
    result: Option<T>,
    error: Option<RpcError>,
}

#[derive(Debug, Deserialize)]
struct RpcError {
    code: i64,
    message: String,
}

#[derive(Debug, Deserialize)]
struct BalanceResult {
    balance: u64,
    unlocked_balance: u64,
    #[serde(default)]
    blocks_to_unlock: u64,
}

#[derive(Debug, Deserialize)]
struct AddressResult {
    address: String,
}

#[derive(Debug, Deserialize)]
struct HeightResult {
    height: u64,
}

#[derive(Debug, Deserialize)]
struct QueryKeyResult {
    key: String,
}

#[derive(Debug, Deserialize)]
struct TransferResult {
    #[serde(default)]
    fee: u64,
    #[serde(default)]
    tx_hash: String,
    #[serde(default)]
    tx_key: String,
}

#[derive(Debug, Deserialize)]
struct SweepAllResult {
    #[serde(default)]
    amount_list: Vec<u64>,
    #[serde(default)]
    fee_list: Vec<u64>,
    #[serde(default)]
    tx_hash_list: Vec<String>,
    #[serde(default)]
    tx_key_list: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawTransferDestination {
    #[serde(default)]
    address: String,
}

#[derive(Debug, Deserialize)]
struct RawTransferEntry {
    #[serde(default)]
    txid: String,
    #[serde(default)]
    amount: u64,
    #[serde(default)]
    fee: u64,
    #[serde(default)]
    height: u64,
    #[serde(default)]
    confirmations: u64,
    #[serde(default)]
    timestamp: u64,
    #[serde(default)]
    unlock_time: u64,
    #[serde(default)]
    address: String,
    #[serde(default)]
    destinations: Vec<RawTransferDestination>,
}

#[derive(Debug, Deserialize)]
struct GetTransfersResult {
    #[serde(default, rename = "in")]
    incoming: Vec<RawTransferEntry>,
    #[serde(default)]
    out: Vec<RawTransferEntry>,
    #[serde(default)]
    pending: Vec<RawTransferEntry>,
    #[serde(default)]
    pool: Vec<RawTransferEntry>,
    #[serde(default)]
    failed: Vec<RawTransferEntry>,
}

#[derive(Debug, Deserialize)]
struct IncomingTransfersResult {
    #[serde(default)]
    transfers: Vec<IncomingOutput>,
}

#[derive(Debug, Deserialize)]
struct IncomingOutput {
    #[serde(default)]
    spent: bool,
}

type WalletSessionState = Arc<Mutex<Option<(String, Option<Instant>)>>>;

#[derive(Clone)]
pub struct MoneroRpc {
    url: String,
    client: Client,
    session: WalletSessionState,
    current: Arc<Mutex<Option<(String, Instant)>>>,
    timed_out: Arc<AtomicBool>,
    last_failure: Arc<Mutex<Option<Value>>>,
}

impl MoneroRpc {
    pub fn new(url: &str) -> Self {
        let client = Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            url: url.trim_end_matches('/').to_string(),
            client,
            session: Arc::new(Mutex::new(None)),
            current: Arc::new(Mutex::new(None)),
            timed_out: Arc::new(AtomicBool::new(false)),
            last_failure: Arc::new(Mutex::new(None)),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn current_call(&self) -> Option<(String, u64)> {
        lock_unpoison(&self.current)
            .as_ref()
            .map(|(m, started)| (m.clone(), started.elapsed().as_secs()))
    }

    pub fn take_timed_out(&self) -> bool {
        self.timed_out.swap(false, Ordering::SeqCst)
    }

    pub fn take_last_failure(&self) -> Option<Value> {
        lock_unpoison(&self.last_failure).take()
    }

    pub fn forget_session(&self) {
        *lock_unpoison(&self.session) = None;
    }

    pub fn open_wallet_name(&self) -> Option<String> {
        lock_unpoison(&self.session).as_ref().map(|(n, _)| n.clone())
    }

    pub fn mark_stale(&self) {
        if let Some((_, ref mut synced)) = *lock_unpoison(&self.session) {
            *synced = None;
        }
    }

    pub fn is_fresh(&self, max_age_secs: u64) -> bool {
        lock_unpoison(&self.session)
            .as_ref()
            .and_then(|(_, synced)| *synced)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(max_age_secs))
    }

    async fn call_timeout<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<T, String> {
        let started = Instant::now();
        *lock_unpoison(&self.current) = Some((method.to_string(), started));
        let _mark = CallMark(Arc::clone(&self.current));

        let payload = json!({
            "jsonrpc": "2.0",
            "id": "0",
            "method": method,
            "params": params
        });
        let endpoint = format!("{}/json_rpc", self.url);
        let resp = match self
            .client
            .post(&endpoint)
            .timeout(timeout)
            .json(&payload)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                if e.is_timeout() {
                    self.timed_out.store(true, Ordering::SeqCst);
                }
                let msg = if e.is_connect() {
                    format!(
                        "无法连接 monero-wallet-rpc ({})，请确认已启动 monero-wallet-rpc 或已在系统中安装该程序",
                        self.url
                    )
                } else if e.is_timeout() {
                    format!("wallet-rpc 调用 {method} 超时（{}s）", timeout.as_secs())
                } else {
                    format!("wallet-rpc 网络错误 ({method}): {e}")
                };
                *lock_unpoison(&self.last_failure) = Some(json!({
                    "method": method,
                    "params": redact_value(&params),
                    "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(0),
                    "error": msg
                }));
                return Err(msg);
            }
        };

        let status = resp.status().as_u16();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("读取 wallet-rpc 响应失败 ({method}): {e}"))?;
        if !(200..300).contains(&status) {
            let excerpt: String = body.chars().take(300).collect();
            let msg = format!("wallet-rpc HTTP {status} ({method})");
            *lock_unpoison(&self.last_failure) = Some(json!({
                "method": method,
                "params": redact_value(&params),
                "status": status,
                "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(0),
                "raw": excerpt,
                "error": msg
            }));
            return Err(msg);
        }

        let parsed: RpcResponse<T> = serde_json::from_str(&body).map_err(|e| {
            let excerpt: String = body.chars().take(300).collect();
            let msg = format!("解析 wallet-rpc 响应失败 ({method}): {e}");
            *lock_unpoison(&self.last_failure) = Some(json!({
                "method": method,
                "params": redact_value(&params),
                "status": status,
                "raw": excerpt,
                "error": msg
            }));
            msg
        })?;

        if let Some(err) = parsed.error {
            let msg = explain_rpc_error(err.code, &err.message);
            *lock_unpoison(&self.last_failure) = Some(json!({
                "method": method,
                "params": redact_value(&params),
                "rpc_code": err.code,
                "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(0),
                "error": msg
            }));
            return Err(msg);
        }

        parsed
            .result
            .ok_or_else(|| format!("wallet-rpc 响应缺少 result ({method})"))
    }

    pub async fn ping(&self) -> Result<(), String> {
        let _v: Value = self
            .call_timeout("get_version", json!({}), Duration::from_secs(5))
            .await?;
        Ok(())
    }

    pub async fn create_wallet(&self, filename: &str, password: &str) -> Result<(), String> {
        let _v: Value = self
            .call_timeout(
                "create_wallet",
                json!({
                    "filename": filename,
                    "password": password,
                    "language": "English"
                }),
                Duration::from_secs(30),
            )
            .await?;
        *lock_unpoison(&self.session) = Some((filename.to_string(), Some(Instant::now())));
        Ok(())
    }

    pub async fn restore_wallet(
        &self,
        filename: &str,
        password: &str,
        seed: &str,
        restore_height: u64,
    ) -> Result<String, String> {
        let res: AddressResult = self
            .call_timeout(
                "restore_deterministic_wallet",
                json!({
                    "filename": filename,
                    "password": password,
                    "seed": seed,
                    "restore_height": restore_height,
                    "language": "English",
                    "autosave_current": true
                }),
                Duration::from_secs(3600),
            )
            .await?;
        *lock_unpoison(&self.session) = Some((filename.to_string(), Some(Instant::now())));
        Ok(res.address)
    }

    pub async fn open_wallet(&self, filename: &str, password: &str) -> Result<(), String> {
        if self.open_wallet_name().as_deref() == Some(filename) {
            return Ok(());
        }
        let _v: Value = self
            .call_timeout(
                "open_wallet",
                json!({
                    "filename": filename,
                    "password": password
                }),
                Duration::from_secs(30),
            )
            .await?;
        *lock_unpoison(&self.session) = Some((filename.to_string(), None));
        Ok(())
    }

    pub async fn close_wallet(&self) -> Result<(), String> {
        let res: Result<Value, String> = self
            .call_timeout("close_wallet", json!({}), Duration::from_secs(15))
            .await;
        self.forget_session();
        res.map(|_| ())
    }

    pub async fn store(&self) -> Result<(), String> {
        let _v: Value = self
            .call_timeout("store", json!({}), Duration::from_secs(20))
            .await?;
        Ok(())
    }

    pub async fn disable_auto_refresh(&self) -> Result<(), String> {
        let _v: Value = self
            .call_timeout(
                "auto_refresh",
                json!({ "enable": false }),
                Duration::from_secs(10),
            )
            .await?;
        Ok(())
    }

    pub async fn get_address(&self) -> Result<String, String> {
        let res: AddressResult = self
            .call_timeout(
                "get_address",
                json!({ "account_index": 0 }),
                Duration::from_secs(15),
            )
            .await?;
        Ok(res.address)
    }

    pub async fn get_height(&self) -> Result<u64, String> {
        let res: HeightResult = self
            .call_timeout("get_height", json!({}), Duration::from_secs(15))
            .await?;
        Ok(res.height)
    }

    pub async fn get_balance_all(&self) -> Result<(f64, f64, u64), String> {
        let res: BalanceResult = self
            .call_timeout(
                "get_balance",
                json!({ "account_index": 0, "all_accounts": true }),
                Duration::from_secs(20),
            )
            .await?;
        Ok((
            atomic_to_xmr(res.balance),
            atomic_to_xmr(res.unlocked_balance),
            res.blocks_to_unlock,
        ))
    }

    pub async fn set_daemon(&self, address: &str) -> Result<(), String> {
        let _v: Value = self
            .call_timeout(
                "set_daemon",
                json!({ "address": address, "trusted": true }),
                Duration::from_secs(10),
            )
            .await?;
        Ok(())
    }

    pub async fn refresh_if_stale(&self) -> Result<(), String> {
        if self.is_fresh(FRESH_SECS) {
            return Ok(());
        }
        let _v: Value = self
            .call_timeout("refresh", json!({}), Duration::from_secs(600))
            .await?;
        if let Some((_, ref mut synced)) = *lock_unpoison(&self.session) {
            *synced = Some(Instant::now());
        }
        Ok(())
    }

    pub async fn rescan_blockchain(&self) -> Result<(), String> {
        let _v: Value = self
            .call_timeout("rescan_blockchain", json!({}), Duration::from_secs(3600))
            .await?;
        if let Some((_, ref mut synced)) = *lock_unpoison(&self.session) {
            *synced = Some(Instant::now());
        }
        Ok(())
    }

    pub async fn query_mnemonic(&self) -> Result<String, String> {
        let res: QueryKeyResult = self
            .call_timeout(
                "query_key",
                json!({ "key_type": "mnemonic" }),
                Duration::from_secs(15),
            )
            .await?;
        Ok(res.key)
    }

    pub async fn transfer(&self, address: &str, amount_xmr: f64) -> Result<(f64, String, String), String> {
        let atomic = xmr_to_atomic(amount_xmr);
        if atomic == 0 {
            return Err("转账金额过小（转换后为 0 piconero）".into());
        }
        let res: TransferResult = self
            .call_timeout(
                "transfer",
                json!({
                    "destinations": [{ "amount": atomic, "address": address }],
                    "account_index": 0,
                    "priority": 1,
                    "get_tx_key": true
                }),
                Duration::from_secs(90),
            )
            .await?;
        self.mark_stale();
        Ok((atomic_to_xmr(res.fee), res.tx_hash, res.tx_key))
    }

    pub async fn estimate_fee(&self, address: &str, amount_xmr: f64) -> Result<f64, String> {
        let atomic = xmr_to_atomic(amount_xmr);
        if atomic == 0 {
            return Err("估算金额必须大于 0".into());
        }
        let res: TransferResult = self
            .call_timeout(
                "transfer",
                json!({
                    "destinations": [{ "amount": atomic, "address": address }],
                    "account_index": 0,
                    "priority": 1,
                    "do_not_relay": true
                }),
                Duration::from_secs(60),
            )
            .await?;
        Ok(atomic_to_xmr(res.fee))
    }

    pub async fn sweep_all(
        &self,
        address: &str,
        relay: bool,
    ) -> Result<(f64, f64, String, String), String> {
        let res: SweepAllResult = self
            .call_timeout(
                "sweep_all",
                json!({
                    "address": address,
                    "account_index": 0,
                    "priority": 1,
                    "do_not_relay": !relay,
                    "get_tx_key": relay
                }),
                Duration::from_secs(90),
            )
            .await?;
        if relay {
            self.mark_stale();
        }
        let total_amt: u64 = res.amount_list.iter().copied().sum();
        let total_fee: u64 = res.fee_list.iter().copied().sum();
        let tx_hash = res.tx_hash_list.join(",");
        let tx_key = res.tx_key_list.join(",");
        Ok((atomic_to_xmr(total_amt), atomic_to_xmr(total_fee), tx_hash, tx_key))
    }

    pub async fn unspent_total_count(&self) -> Result<usize, String> {
        let res: IncomingTransfersResult = self
            .call_timeout(
                "incoming_transfers",
                json!({ "transfer_type": "all", "account_index": 0 }),
                Duration::from_secs(20),
            )
            .await?;
        Ok(res.transfers.iter().filter(|t| !t.spent).count())
    }

    pub async fn get_transfers(&self, include_out: bool) -> Result<Vec<XmrTransferItem>, String> {
        let res: GetTransfersResult = self
            .call_timeout(
                "get_transfers",
                json!({
                    "in": true,
                    "out": include_out,
                    "pending": include_out,
                    "pool": true,
                    "failed": include_out,
                    "account_index": 0
                }),
                Duration::from_secs(30),
            )
            .await?;
        let mut items = Vec::new();
        let mut push_list = |list: Vec<RawTransferEntry>, dir: &str, status: &str| {
            for t in list {
                let addr = if dir == "out" {
                    t.destinations
                        .first()
                        .map(|d| d.address.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(t.address)
                } else {
                    t.address
                };
                items.push(XmrTransferItem {
                    txid: t.txid,
                    direction: dir.to_string(),
                    amount: atomic_to_xmr(t.amount),
                    fee: atomic_to_xmr(t.fee),
                    height: t.height,
                    confirmations: t.confirmations,
                    timestamp: t.timestamp,
                    unlock_time: t.unlock_time,
                    address: addr,
                    tx_key: String::new(),
                    status: status.to_string(),
                });
            }
        };
        push_list(res.pool, "in", "mempool");
        push_list(res.incoming, "in", "confirmed");
        if include_out {
            push_list(res.pending, "out", "pending");
            push_list(res.out, "out", "confirmed");
            push_list(res.failed, "out", "failed");
        }
        items.sort_by_key(|a| std::cmp::Reverse(a.timestamp));
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xmr_atomic_conversion_and_redaction() {
        assert_eq!(xmr_to_atomic(0.004949), 4_949_000_000);
        assert_eq!(xmr_to_atomic(-1.0), 0);
        assert!((atomic_to_xmr(1_500_000_000_000) - 1.5).abs() < 1e-12);
        let redacted = redact_value(&json!({ "filename": "w1", "password": "secret", "seed": "abc" }));
        assert_eq!(redacted["filename"], "w1");
        assert_eq!(redacted["password"], "***");
        assert_eq!(redacted["seed"], "***");
    }
}
