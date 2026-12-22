//! 受控 `monero-wallet-rpc` Worker 进程池：
//! - 若本机检测到 `monero-wallet-rpc` 二进制，由宿主在 `127.0.0.1` 托管 N 个隔离 worker（剔除危险环境变量）；
//! - 否则回退到 `config.json` 显式配置的外部 `wallet_rpc_url`（仅允许本机回环地址）。
//! - 按钱包维度串行化加锁、按 Worker 复用已打开钱包会话、长扫描任务限制 N-1 并发。

use crate::monero::MoneroRpc;
use easyswapcash_local_shared::WorkerStatusItem;
use std::collections::{HashMap, VecDeque};
use std::net::TcpListener as StdTcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

const LOG_LINES: usize = 200;

fn lock_unpoison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn num_after(line: &str, key: &str) -> Option<u64> {
    let idx = line.find(key)? + key.len();
    let digits: String = line[idx..]
        .chars()
        .skip_while(|c| *c == ' ' || *c == ':')
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

pub fn parse_scan_progress(line: &str) -> Option<(u64, u64)> {
    if line.contains("Pulled blocks") {
        let h = num_after(line, ", height").or_else(|| num_after(line, "blocks_start_height"))?;
        return Some((h, num_after(line, "node height").unwrap_or(0)));
    }
    if line.contains("Processed block") {
        return num_after(line, "height").map(|h| (h, 0));
    }
    None
}

fn pick_free_loopback_port() -> Option<u16> {
    StdTcpListener::bind("127.0.0.1:0")
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
}

fn find_wallet_rpc_binary(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(custom) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(custom);
        if p.is_file() {
            return Some(p);
        }
    }
    let home_candidate = std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join("monero/monero-wallet-rpc"));
    if let Some(p) = home_candidate.filter(|p| p.is_file()) {
        return Some(p);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("monero-wallet-rpc");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn is_loopback_rpc_url(raw: &str) -> bool {
    let Ok(u) = url::Url::parse(raw.trim()) else {
        return false;
    };
    if u.scheme() != "http" && u.scheme() != "https" {
        return false;
    }
    matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "::1" | "[::1]"))
}

pub struct Worker {
    pub index: usize,
    pub rpc: MoneroRpc,
    pub lock: Arc<tokio::sync::Mutex<()>>,
    pub scan_height: Arc<AtomicU64>,
    pub scan_target: Arc<AtomicU64>,
    port: u16,
    child: tokio::sync::Mutex<Option<Child>>,
    log: Arc<Mutex<VecDeque<String>>>,
    started_at: Mutex<Instant>,
    restarts: AtomicU32,
    managed: bool,
}

impl Worker {
    pub fn log_tail(&self, n: usize) -> Vec<String> {
        let g = lock_unpoison(&self.log);
        g.iter().skip(g.len().saturating_sub(n)).cloned().collect()
    }

    fn push_log_line(buf: &Arc<Mutex<VecDeque<String>>>, line: String) {
        let mut g = lock_unpoison(buf);
        g.push_back(line);
        while g.len() > LOG_LINES {
            g.pop_front();
        }
    }
}

pub enum Target {
    Wallet(String),
    Fresh,
}

pub struct Lease {
    pub worker: Arc<Worker>,
    _worker_guard: OwnedMutexGuard<()>,
    _wallet_guard: Option<OwnedMutexGuard<()>>,
    _long_permit: Option<OwnedSemaphorePermit>,
}

pub struct WalletPool {
    pub workers: Vec<Arc<Worker>>,
    wallet_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    long_jobs: Arc<Semaphore>,
    binary: Option<PathBuf>,
    wallet_dir: PathBuf,
    daemon: Mutex<String>,
}

impl WalletPool {
    /// 本地纯管理模式空池：不扫描或拉起本机 `monero-wallet-rpc`，所有业务请求由代理转发至发布服务器
    pub fn inert(wallet_dir: PathBuf, daemon_addr: String) -> Arc<Self> {
        Arc::new(Self {
            workers: Vec::new(),
            wallet_locks: Mutex::new(HashMap::new()),
            long_jobs: Arc::new(Semaphore::new(1)),
            binary: None,
            wallet_dir,
            daemon: Mutex::new(daemon_addr),
        })
    }

    pub async fn start(
        binary_cfg: Option<&str>,
        wallet_dir: PathBuf,
        daemon_addr: String,
        fallback_rpc_url: String,
        worker_count: usize,
    ) -> Arc<Self> {
        let binary = find_wallet_rpc_binary(binary_cfg);
        let n = worker_count.clamp(1, 8);
        let mut workers = Vec::new();

        if binary.is_some() {
            if let Err(e) = tokio::fs::create_dir_all(&wallet_dir).await {
                eprintln!(
                    "✗ [wallet-pool] 创建钱包目录 {} 失败: {e}",
                    wallet_dir.display()
                );
            }
            for i in 0..n {
                let port = pick_free_loopback_port().unwrap_or(18083 + u16::try_from(i).unwrap_or(0));
                let url = format!("http://127.0.0.1:{port}");
                workers.push(Arc::new(Worker {
                    index: i,
                    rpc: MoneroRpc::new(&url),
                    lock: Arc::new(tokio::sync::Mutex::new(())),
                    scan_height: Arc::new(AtomicU64::new(0)),
                    scan_target: Arc::new(AtomicU64::new(0)),
                    port,
                    child: tokio::sync::Mutex::new(None),
                    log: Arc::new(Mutex::new(VecDeque::new())),
                    started_at: Mutex::new(Instant::now()),
                    restarts: AtomicU32::new(0),
                    managed: true,
                }));
            }
        } else {
            let safe_url = if is_loopback_rpc_url(&fallback_rpc_url) {
                fallback_rpc_url
            } else {
                eprintln!(
                    "✗ [wallet-pool] 拒绝非回环 wallet_rpc_url ({fallback_rpc_url})，回退至 http://127.0.0.1:18083"
                );
                "http://127.0.0.1:18083".to_string()
            };
            workers.push(Arc::new(Worker {
                index: 0,
                rpc: MoneroRpc::new(&safe_url),
                lock: Arc::new(tokio::sync::Mutex::new(())),
                scan_height: Arc::new(AtomicU64::new(0)),
                scan_target: Arc::new(AtomicU64::new(0)),
                port: 18083,
                child: tokio::sync::Mutex::new(None),
                log: Arc::new(Mutex::new(VecDeque::new())),
                started_at: Mutex::new(Instant::now()),
                restarts: AtomicU32::new(0),
                managed: false,
            }));
        }

        let long_cap = workers.len().saturating_sub(1).max(1);
        let pool = Arc::new(Self {
            workers,
            wallet_locks: Mutex::new(HashMap::new()),
            long_jobs: Arc::new(Semaphore::new(long_cap)),
            binary,
            wallet_dir,
            daemon: Mutex::new(daemon_addr),
        });

        if pool.binary.is_some() {
            for w in &pool.workers {
                if let Err(e) = pool.spawn_worker(w).await {
                    eprintln!("✗ [wallet-pool] 启动 worker #{} 失败: {e}", w.index);
                }
            }
        }
        pool
    }

    pub fn binary_found(&self) -> bool {
        self.binary.is_some()
    }

    pub fn wallet_dir(&self) -> &Path {
        &self.wallet_dir
    }

    pub async fn apply_daemon_to_workers(&self, daemon_addr: String) {
        *lock_unpoison(&self.daemon) = daemon_addr.clone();
        for w in &self.workers {
            if let Ok(_guard) = w.lock.try_lock() {
                if let Err(e) = w.rpc.set_daemon(&daemon_addr).await {
                    eprintln!(
                        "⚠ [wallet-pool] worker #{} 同步切换 daemon ({daemon_addr}) 失败: {e}",
                        w.index
                    );
                }
            }
        }
    }

    pub async fn close_wallet_if_open(&self, wallet_file: &str) {
        for w in &self.workers {
            if w.rpc.open_wallet_name().as_deref() != Some(wallet_file) {
                continue;
            }
            if let Ok(_guard) = w.lock.try_lock() {
                if let Err(e) = w.rpc.close_wallet().await {
                    eprintln!(
                        "⚠ [wallet-pool] 关闭 worker #{} 钱包 {wallet_file} 失败: {e}",
                        w.index
                    );
                }
                w.rpc.forget_session();
            } else if w.managed {
                let mut cg = w.child.lock().await;
                if let Some(ref mut ch) = *cg {
                    if let Err(e) = ch.kill().await {
                        eprintln!("⚠ [wallet-pool] 销毁强制停止 worker #{} 失败: {e}", w.index);
                    }
                    if let Err(e) = ch.wait().await {
                        eprintln!("⚠ [wallet-pool] 销毁回收 worker #{} 失败: {e}", w.index);
                    }
                }
                *cg = None;
                w.rpc.forget_session();
                drop(cg);
                w.restarts.fetch_add(1, Ordering::SeqCst);
                if let Err(e) = self.spawn_worker(w).await {
                    eprintln!("⚠ [wallet-pool] 销毁后重启 worker #{} 失败: {e}", w.index);
                }
            } else {
                w.rpc.forget_session();
            }
        }
    }

    async fn spawn_worker(&self, w: &Arc<Worker>) -> Result<(), String> {
        let Some(ref bin) = self.binary else {
            return Err("未找到 monero-wallet-rpc 可执行文件".into());
        };
        let daemon = lock_unpoison(&self.daemon).clone();
        let mut cmd = Command::new(bin);
        cmd.arg("--rpc-bind-ip")
            .arg("127.0.0.1")
            .arg("--rpc-bind-port")
            .arg(w.port.to_string())
            .arg("--disable-rpc-login")
            .arg("--trusted-daemon")
            .arg("--wallet-dir")
            .arg(&self.wallet_dir)
            .arg("--daemon-address")
            .arg(daemon)
            .arg("--log-level")
            .arg("0,wallet.wallet2:DEBUG")
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
            .env("LANG", "C.UTF-8")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if let Ok(home) = std::env::var("HOME") {
            cmd.env("HOME", home);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 monero-wallet-rpc 失败: {e}"))?;

        let log_buf = Arc::clone(&w.log);
        let sh = Arc::clone(&w.scan_height);
        let st = Arc::clone(&w.scan_target);
        if let Some(stdout) = child.stdout.take() {
            let log_c = Arc::clone(&log_buf);
            let sh_c = Arc::clone(&sh);
            let st_c = Arc::clone(&st);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    if let Some((h, t)) = parse_scan_progress(&line) {
                        sh_c.store(h, Ordering::Relaxed);
                        if t > 0 {
                            st_c.store(t, Ordering::Relaxed);
                        }
                    }
                    Worker::push_log_line(&log_c, line);
                }
            });
        }
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    if let Some((h, t)) = parse_scan_progress(&line) {
                        sh.store(h, Ordering::Relaxed);
                        if t > 0 {
                            st.store(t, Ordering::Relaxed);
                        }
                    }
                    Worker::push_log_line(&log_buf, line);
                }
            });
        }

        {
            let mut cg = w.child.lock().await;
            *cg = Some(child);
        }
        *lock_unpoison(&w.started_at) = Instant::now();
        w.rpc.forget_session();

        for _ in 0..40 {
            if w.rpc.ping().await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        Err(format!("等待 wallet-rpc #{} 就绪超时", w.index))
    }

    pub async fn restart(&self, index: usize) -> Result<(), String> {
        let Some(w) = self.workers.get(index) else {
            return Err("Worker 索引越界".into());
        };
        if !w.managed {
            w.rpc.forget_session();
            return w.rpc.ping().await.map_err(|e| {
                format!("外部 wallet-rpc（非托管模式）无法由本进程重启，且当前探活失败：{e}")
            });
        }
        let _guard = w.lock.lock().await;
        {
            let mut cg = w.child.lock().await;
            if let Some(ref mut ch) = *cg {
                if let Err(e) = ch.kill().await {
                    eprintln!("✗ [wallet-pool] 终止 worker #{} 失败: {e}", w.index);
                }
                if let Err(e) = ch.wait().await {
                    eprintln!("✗ [wallet-pool] 回收 worker #{} 失败: {e}", w.index);
                }
            }
            *cg = None;
        }
        w.restarts.fetch_add(1, Ordering::SeqCst);
        self.spawn_worker(w).await
    }

    pub async fn ensure_healthy(&self, w: &Arc<Worker>) -> Result<(), String> {
        if !w.managed {
            return Ok(());
        }
        let timed_out = w.rpc.take_timed_out();
        let exited = {
            let mut cg = w.child.lock().await;
            match cg.as_mut() {
                Some(ch) => ch.try_wait().ok().flatten().is_some(),
                None => true,
            }
        };
        if timed_out || exited {
            {
                let mut cg = w.child.lock().await;
                if let Some(ref mut ch) = *cg {
                    if let Err(e) = ch.kill().await {
                        eprintln!("✗ [wallet-pool] 清理异常 worker #{} 失败: {e}", w.index);
                    }
                    if let Err(e) = ch.wait().await {
                        eprintln!("✗ [wallet-pool] 等待异常 worker #{} 失败: {e}", w.index);
                    }
                }
                *cg = None;
            }
            w.restarts.fetch_add(1, Ordering::SeqCst);
            self.spawn_worker(w).await?;
        }
        Ok(())
    }

    pub fn holder(&self, wallet_file: &str) -> Option<Arc<Worker>> {
        self.workers
            .iter()
            .find(|w| w.rpc.open_wallet_name().as_deref() == Some(wallet_file))
            .cloned()
    }

    pub fn forget_wallet(&self, wallet_file: &str) {
        for w in &self.workers {
            if w.rpc.open_wallet_name().as_deref() == Some(wallet_file) {
                w.rpc.forget_session();
            }
        }
    }

    pub async fn acquire(&self, target: Target, long: bool) -> Result<Lease, String> {
        let long_permit = if long {
            Some(
                Arc::clone(&self.long_jobs)
                    .acquire_owned()
                    .await
                    .map_err(|_| "长任务并发信号量已关闭".to_string())?,
            )
        } else {
            None
        };

        let (wallet_guard, preferred) = match target {
            Target::Wallet(ref wf) => {
                let wlock = {
                    let mut map = lock_unpoison(&self.wallet_locks);
                    Arc::clone(
                        map.entry(wf.clone())
                            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
                    )
                };
                let guard = wlock.lock_owned().await;
                (Some(guard), self.holder(wf))
            }
            Target::Fresh => (None, None),
        };

        // 优先使用已打开该钱包且空闲的 worker
        if let Some(ref pref) = preferred {
            if let Ok(g) = Arc::clone(&pref.lock).try_lock_owned() {
                return Ok(Lease {
                    worker: Arc::clone(pref),
                    _worker_guard: g,
                    _wallet_guard: wallet_guard,
                    _long_permit: long_permit,
                });
            }
        }
        // 次选任意空闲 worker
        for w in &self.workers {
            if let Ok(g) = Arc::clone(&w.lock).try_lock_owned() {
                return Ok(Lease {
                    worker: Arc::clone(w),
                    _worker_guard: g,
                    _wallet_guard: wallet_guard,
                    _long_permit: long_permit,
                });
            }
        }
        // 全忙则等待首选或第一个 worker
        let chosen = preferred
            .or_else(|| self.workers.first().cloned())
            .ok_or_else(|| "wallet-rpc worker 池为空".to_string())?;
        let g = Arc::clone(&chosen.lock).lock_owned().await;
        Ok(Lease {
            worker: chosen,
            _worker_guard: g,
            _wallet_guard: wallet_guard,
            _long_permit: long_permit,
        })
    }

    pub async fn status(&self, label_map: &HashMap<String, String>) -> Vec<WorkerStatusItem> {
        let mut out = Vec::with_capacity(self.workers.len());
        for w in &self.workers {
            let pid = {
                let cg = w.child.lock().await;
                cg.as_ref().and_then(Child::id)
            };
            let busy = w.lock.try_lock().is_err();
            let open_wallet = w.rpc.open_wallet_name();
            let open_wallet_label = open_wallet
                .as_ref()
                .and_then(|f| label_map.get(f).cloned());
            let (current_call, call_secs) = match w.rpc.current_call() {
                Some((m, s)) => (Some(m), s),
                None => (None, 0),
            };
            let uptime_secs = lock_unpoison(&w.started_at).elapsed().as_secs();
            out.push(WorkerStatusItem {
                index: w.index,
                url: w.rpc.url().to_string(),
                managed: w.managed,
                pid,
                busy,
                open_wallet,
                open_wallet_label,
                current_call,
                call_secs,
                restarts: w.restarts.load(Ordering::Relaxed),
                uptime_secs,
                log_tail: w.log_tail(40),
            });
        }
        out
    }

    pub async fn shutdown_all(&self) {
        for w in &self.workers {
            if !w.managed {
                continue;
            }
            let mut cg = w.child.lock().await;
            if let Some(ref mut ch) = *cg {
                if let Err(e) = ch.kill().await {
                    eprintln!("✗ [wallet-pool] 停服终止 worker #{} 失败: {e}", w.index);
                }
                if let Err(e) = ch.wait().await {
                    eprintln!("✗ [wallet-pool] 停服回收 worker #{} 失败: {e}", w.index);
                }
            }
            *cg = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wallet2_scan_progress_lines() {
        assert_eq!(
            parse_scan_progress("Pulled blocks: blocks_start_height 3700000, count 1000, height 3701000, node height 3792384"),
            Some((3_701_000, 3_792_384))
        );
        assert_eq!(
            parse_scan_progress("Processed block: abcd, height 3700123"),
            Some((3_700_123, 0))
        );
        assert_eq!(parse_scan_progress("unrelated log"), None);
    }

    #[test]
    fn rejects_non_loopback_wallet_rpc_url() {
        assert!(is_loopback_rpc_url("http://127.0.0.1:18083"));
        assert!(is_loopback_rpc_url("http://localhost:18083"));
        assert!(!is_loopback_rpc_url("http://192.168.1.2:18083"));
        assert!(!is_loopback_rpc_url("https://evil.example:18083"));
    }
}
