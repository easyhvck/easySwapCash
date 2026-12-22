//! 内存钱包任务队列与任务中心注册表（去重、排队、Worker 分配、进度、逐行日志、取消与失败诊断持久化）。

use crate::db::now_iso_utc;
use crate::wallet_pool::{Lease, Target, WalletPool, Worker};
use easyswapcash_local_shared::{JobLogLine, WalletJobInfo};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use uuid::Uuid;

const MAX_HISTORY: usize = 200;
const MAX_LOG_LINES: usize = 100;
pub const DUPLICATE_JOB_MSG: &str = "相同任务已在队列中";

fn lock_unpoison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

#[derive(Clone)]
struct JobEntry {
    dedup_key: Option<String>,
    info: WalletJobInfo,
}

#[derive(Clone, Default)]
pub struct WalletJobs {
    jobs: Arc<Mutex<VecDeque<JobEntry>>>,
    cancels: Arc<Mutex<HashMap<String, Arc<Notify>>>>,
}

pub struct JobGuard {
    jobs: WalletJobs,
    id: String,
    done: bool,
    pub worker: Arc<Worker>,
    _lease: Lease,
}

struct PendingCancelGuard {
    jobs: WalletJobs,
    id: String,
    armed: bool,
}

impl Drop for PendingCancelGuard {
    fn drop(&mut self) {
        lock_unpoison(&self.jobs.cancels).remove(&self.id);
        if self.armed {
            self.jobs.finish(&self.id, "cancelled", "请求已断开，任务未执行");
        }
    }
}

pub struct JobSpec<'a> {
    pub long: bool,
    pub dedup_key: Option<String>,
    pub kind: &'a str,
    pub title: String,
    pub project_id: Option<&'a str>,
}

impl WalletJobs {
    pub fn new() -> Self {
        Self::default()
    }

    fn update_entry(&self, id: &str, f: impl FnOnce(&mut JobEntry)) {
        let mut g = lock_unpoison(&self.jobs);
        if let Some(entry) = g.iter_mut().find(|e| e.info.id == id) {
            f(entry);
        }
    }

    pub fn push_log(&self, id: &str, level: &str, msg: impl Into<String>) {
        let msg_s = msg.into();
        self.update_entry(id, |e| {
            e.info.logs.push(JobLogLine {
                at: now_iso_utc(),
                level: level.to_string(),
                msg: msg_s,
            });
            while e.info.logs.len() > MAX_LOG_LINES {
                e.info.logs.remove(0);
            }
        });
    }

    pub fn set_progress(&self, id: &str, pct: f64, eta_secs: Option<u64>, msg: Option<&str>) {
        self.update_entry(id, |e| {
            e.info.progress = Some(pct.clamp(0.0, 100.0));
            e.info.eta_secs = eta_secs;
            if let Some(m) = msg {
                e.info.message = m.to_string();
            }
        });
    }

    pub fn finish(&self, id: &str, status: &str, msg: &str) {
        self.update_entry(id, |e| {
            if matches!(e.info.status.as_str(), "done" | "failed" | "cancelled") {
                return;
            }
            e.info.status = status.to_string();
            if !msg.is_empty() {
                e.info.message = msg.to_string();
            }
            if status == "done" {
                e.info.progress = Some(100.0);
                e.info.eta_secs = Some(0);
            }
            e.info.finished_at = Some(now_iso_utc());
        });
    }

    pub async fn start(
        &self,
        pool: &WalletPool,
        target: Target,
        spec: JobSpec<'_>,
    ) -> Result<JobGuard, String> {
        let id = Uuid::new_v4().to_string();
        let notify = Arc::new(Notify::new());
        let JobSpec {
            long,
            dedup_key,
            kind,
            title: title_str,
            project_id,
        } = spec;

        {
            let mut g = lock_unpoison(&self.jobs);
            if let Some(ref k) = dedup_key {
                let exists = g.iter().any(|e| {
                    e.dedup_key.as_deref() == Some(k.as_str())
                        && matches!(e.info.status.as_str(), "queued" | "running")
                });
                if exists {
                    return Err(DUPLICATE_JOB_MSG.to_string());
                }
            }
            let now = now_iso_utc();
            g.push_front(JobEntry {
                dedup_key,
                info: WalletJobInfo {
                    id: id.clone(),
                    kind: kind.to_string(),
                    title: title_str,
                    worker: None,
                    project_id: project_id.map(str::to_string),
                    project_name: None,
                    status: "queued".to_string(),
                    message: "排队等待 wallet-rpc Worker".to_string(),
                    progress: None,
                    eta_secs: None,
                    logs: vec![JobLogLine {
                        at: now.clone(),
                        level: "info".to_string(),
                        msg: "任务已加入队列".to_string(),
                    }],
                    created_at: now,
                    started_at: None,
                    finished_at: None,
                },
            });
            while g.len() > MAX_HISTORY {
                g.pop_back();
            }
        }

        lock_unpoison(&self.cancels).insert(id.clone(), Arc::clone(&notify));
        let mut pending_guard = PendingCancelGuard {
            jobs: self.clone(),
            id: id.clone(),
            armed: true,
        };

        let lease = tokio::select! {
            res = pool.acquire(target, long) => res?,
            () = notify.notified() => {
                pending_guard.armed = false;
                self.finish(&id, "cancelled", "任务已被用户取消");
                return Err("任务已取消".to_string());
            }
        };
        pending_guard.armed = false;

        let worker_idx = lease.worker.index;
        self.update_entry(&id, |e| {
            e.info.status = "running".to_string();
            e.info.worker = Some(worker_idx);
            e.info.started_at = Some(now_iso_utc());
            e.info.message = format!("正在 wallet-rpc #{worker_idx} 执行");
        });
        self.push_log(&id, "info", format!("已分配至 wallet-rpc #{worker_idx}"));

        let worker = Arc::clone(&lease.worker);
        Ok(JobGuard {
            jobs: self.clone(),
            id,
            done: false,
            worker,
            _lease: lease,
        })
    }

    pub fn cancel(&self, id: &str) -> bool {
        let notify = lock_unpoison(&self.cancels).remove(id);
        if let Some(n) = notify {
            n.notify_one();
            self.finish(id, "cancelled", "任务已取消");
            return true;
        }
        false
    }

    pub fn list(&self, project_id: Option<&str>) -> Vec<WalletJobInfo> {
        let g = lock_unpoison(&self.jobs);
        g.iter()
            .filter(|e| project_id.is_none_or(|pid| e.info.project_id.as_deref() == Some(pid)))
            .map(|e| e.info.clone())
            .collect()
    }

    pub fn list_with_names(
        &self,
        project_id: Option<&str>,
        names: &HashMap<String, String>,
    ) -> Vec<WalletJobInfo> {
        let mut items = self.list(project_id);
        for item in &mut items {
            if let Some(ref pid) = item.project_id {
                item.project_name = names.get(pid).cloned();
            }
        }
        items
    }

    pub fn logs_of(&self, id: &str) -> Vec<JobLogLine> {
        let g = lock_unpoison(&self.jobs);
        g.iter()
            .find(|e| e.info.id == id)
            .map(|e| e.info.logs.clone())
            .unwrap_or_default()
    }

    pub fn enqueue(&self, spec: JobSpec<'_>) -> Result<(String, Arc<Notify>), String> {
        let id = Uuid::new_v4().to_string();
        let notify = Arc::new(Notify::new());
        let JobSpec {
            dedup_key,
            kind,
            title: title_str,
            project_id,
            ..
        } = spec;
        {
            let mut g = lock_unpoison(&self.jobs);
            if let Some(ref k) = dedup_key {
                let exists = g.iter().any(|e| {
                    e.dedup_key.as_deref() == Some(k.as_str())
                        && matches!(e.info.status.as_str(), "queued" | "running")
                });
                if exists {
                    return Err(DUPLICATE_JOB_MSG.to_string());
                }
            }
            let now = now_iso_utc();
            g.push_front(JobEntry {
                dedup_key,
                info: WalletJobInfo {
                    id: id.clone(),
                    kind: kind.to_string(),
                    title: title_str,
                    worker: None,
                    project_id: project_id.map(str::to_string),
                    project_name: None,
                    status: "queued".to_string(),
                    message: "排队等待 wallet-rpc Worker".to_string(),
                    progress: None,
                    eta_secs: None,
                    logs: vec![JobLogLine {
                        at: now.clone(),
                        level: "info".to_string(),
                        msg: "任务已加入后台队列".to_string(),
                    }],
                    created_at: now,
                    started_at: None,
                    finished_at: None,
                },
            });
            while g.len() > MAX_HISTORY {
                g.pop_back();
            }
        }
        lock_unpoison(&self.cancels).insert(id.clone(), Arc::clone(&notify));
        Ok((id, notify))
    }

    pub async fn acquire_for_enqueued(
        &self,
        id: String,
        notify: Arc<Notify>,
        pool: &WalletPool,
        target: Target,
        long: bool,
    ) -> Result<JobGuard, String> {
        let mut pending_guard = PendingCancelGuard {
            jobs: self.clone(),
            id: id.clone(),
            armed: true,
        };
        let lease = tokio::select! {
            res = pool.acquire(target, long) => res?,
            () = notify.notified() => {
                pending_guard.armed = false;
                self.finish(&id, "cancelled", "任务已被用户取消");
                return Err("任务已取消".to_string());
            }
        };
        pending_guard.armed = false;
        let worker_idx = lease.worker.index;
        self.update_entry(&id, |e| {
            e.info.status = "running".to_string();
            e.info.worker = Some(worker_idx);
            e.info.started_at = Some(now_iso_utc());
            e.info.message = format!("正在 wallet-rpc #{worker_idx} 执行");
        });
        self.push_log(&id, "info", format!("已分配至 wallet-rpc #{worker_idx}"));
        let worker = Arc::clone(&lease.worker);
        Ok(JobGuard {
            jobs: self.clone(),
            id,
            done: false,
            worker,
            _lease: lease,
        })
    }

    pub fn spawn_scan_tracker(
        &self,
        job_id: &str,
        worker: &Arc<Worker>,
        start_height: u64,
        target_height: u64,
    ) -> tokio::task::JoinHandle<()> {
        let jobs = self.clone();
        let id = job_id.to_string();
        let sh = Arc::clone(&worker.scan_height);
        let st = Arc::clone(&worker.scan_target);
        sh.store(start_height, Ordering::Relaxed);
        st.store(target_height, Ordering::Relaxed);
        tokio::spawn(async move {
            let started = Instant::now();
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let cur = sh.load(Ordering::Relaxed);
                let tgt = st.load(Ordering::Relaxed).max(target_height);
                if tgt > start_height && cur > start_height {
                    let done = cur.saturating_sub(start_height);
                    let total = tgt.saturating_sub(start_height).max(1);
                    let pct = ((done as f64) / (total as f64) * 100.0).clamp(0.0, 99.5);
                    let elapsed = started.elapsed().as_secs_f64().max(1.0);
                    let speed = (done as f64) / elapsed;
                    let rem_blocks = total.saturating_sub(done) as f64;
                    #[allow(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "剩余耗时非负且有上限保护"
                    )]
                    let eta = if speed > 0.1 {
                        Some((rem_blocks / speed).round().clamp(0.0, 86_400.0) as u64)
                    } else {
                        None
                    };
                    let msg = format!("扫描区块 {cur}/{tgt} ({pct:.1}%)");
                    jobs.set_progress(&id, pct, eta, Some(&msg));
                }
            }
        })
    }
}

impl JobGuard {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn note(&self, msg: impl Into<String>) {
        self.jobs.push_log(&self.id, "info", msg);
    }

    pub fn progress(&self, pct: f64, eta_secs: Option<u64>, msg: Option<&str>) {
        self.jobs.set_progress(&self.id, pct, eta_secs, msg);
    }

    pub fn ok(mut self, msg: impl Into<String>) {
        let m = msg.into();
        self.jobs.push_log(&self.id, "info", m.clone());
        self.jobs.finish(&self.id, "done", &m);
        self.done = true;
    }

    pub fn fail(mut self, msg: impl Into<String>) -> String {
        let m = msg.into();
        self.jobs.push_log(&self.id, "error", m.clone());
        self.jobs.finish(&self.id, "failed", &m);
        self.done = true;
        m
    }

    pub fn fail_only(self, msg: impl Into<String>) {
        drop(self.fail(msg));
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        if !self.done {
            self.jobs.finish(&self.id, "failed", "任务异常中止");
        }
    }
}
