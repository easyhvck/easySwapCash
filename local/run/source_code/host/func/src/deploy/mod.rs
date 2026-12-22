pub mod config;
pub mod env;
pub(crate) mod ssh;

use crate::db::HostDb;
use chrono::{DateTime, Local};
use config::{is_safe_remote_listen, is_safe_remote_path, is_safe_service_name, DeployConfig};
use easyswapcash_local_shared::{
    DeployStatusResp, DeployTaskStatus, InitTaskStatusResp, SaveDeployHostsReq,
};
use ssh::{
    ensure_known_host, run_ssh_logged, shell_quote, ssh_capture, ssh_get_gzip_binary,
    ssh_put_bytes, ssh_put_gzip_binary, ssh_put_text, AskpassFile,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock};

const MAX_LOG_LINES: usize = 1200;

struct TaskState {
    status: DeployTaskStatus,
    logs: Vec<String>,
    started_at: Option<String>,
    finished_at: Option<String>,
    run_url: Option<String>,
    active_pid: Option<u32>,
}

struct InitState {
    status: String,
    logs: Vec<String>,
}

#[derive(Clone)]
pub struct DeployRuntime {
    pub secrets_dir: PathBuf,
    pub project_root: PathBuf,
    pub db: HostDb,
    pub enabled: bool,
    state: Arc<Mutex<TaskState>>,
    init_state: Arc<Mutex<InitState>>,
    remote_target: Arc<RwLock<Option<String>>>,
    cancel_flag: Arc<AtomicBool>,
    cancel_allowed: Arc<AtomicBool>,
}

impl DeployRuntime {
    pub fn new(secrets_dir: PathBuf, project_root: PathBuf, db: HostDb, enabled: bool) -> Self {
        Self {
            secrets_dir,
            project_root,
            db,
            enabled,
            state: Arc::new(Mutex::new(TaskState {
                status: DeployTaskStatus::Idle,
                logs: Vec::new(),
                started_at: None,
                finished_at: None,
                run_url: None,
                active_pid: None,
            })),
            init_state: Arc::new(Mutex::new(InitState {
                status: "idle".into(),
                logs: Vec::new(),
            })),
            remote_target: Arc::new(RwLock::new(None)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            cancel_allowed: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn remote_target_handle(&self) -> Arc<RwLock<Option<String>>> {
        self.remote_target.clone()
    }

    pub async fn refresh_remote_target(&self) -> Option<String> {
        let next = match DeployConfig::load(&self.secrets_dir).await {
            Ok(cfg) => cfg.deploy_host.effective_api_base_url(),
            Err(e) => {
                eprintln!("✗ [local-host] 加载 deploy_config.json 解析发布机地址失败: {e}");
                None
            }
        };
        let mut guard = self.remote_target.write().await;
        *guard = next.clone();
        next
    }

    pub fn artifacts_dir(&self) -> PathBuf {
        self.project_root.join("remote/run/state/artifacts")
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::SeqCst)
    }

    pub async fn set_active_pid(&self, pid: Option<u32>) {
        let mut st = self.state.lock().await;
        st.active_pid = pid;
    }

    pub async fn set_status(&self, status: DeployTaskStatus) {
        let mut st = self.state.lock().await;
        st.status = status;
    }

    pub async fn log_append(&self, line: &str) {
        let ts = Local::now().format("%H:%M:%S");
        let entry = format!("[{ts}] {line}");
        let mut st = self.state.lock().await;
        st.logs.push(entry);
        if st.logs.len() > MAX_LOG_LINES {
            let overflow = st.logs.len() - MAX_LOG_LINES;
            st.logs.drain(0..overflow);
        }
    }

    pub async fn finish_task(&self, status: DeployTaskStatus, run_url: Option<String>) {
        let mut st = self.state.lock().await;
        st.status = status;
        st.finished_at = Some(Local::now().format("%Y-%m-%d %H:%M:%S").to_string());
        if let Some(u) = run_url {
            st.run_url = Some(u);
        }
        st.active_pid = None;
        self.cancel_allowed.store(true, Ordering::SeqCst);
    }

    pub async fn try_begin_init(&self) -> bool {
        let mut st = self.init_state.lock().await;
        if st.status == "running" {
            return false;
        }
        st.status = "running".into();
        st.logs.clear();
        true
    }

    pub async fn init_log_append(&self, line: &str) {
        let ts = Local::now().format("%H:%M:%S");
        let mut st = self.init_state.lock().await;
        st.logs.push(format!("[{ts}] {line}"));
        if st.logs.len() > 600 {
            let overflow = st.logs.len() - 600;
            st.logs.drain(0..overflow);
        }
    }

    pub async fn set_init_status(&self, status: &str) {
        let mut st = self.init_state.lock().await;
        st.status = status.to_string();
    }

    pub async fn init_status(&self) -> InitTaskStatusResp {
        let st = self.init_state.lock().await;
        InitTaskStatusResp {
            status: st.status.clone(),
            log: st.logs.join("\n"),
        }
    }

    async fn try_begin_task(&self, initial: DeployTaskStatus) -> bool {
        let mut st = self.state.lock().await;
        if st.status.is_busy() {
            return false;
        }
        st.status = initial;
        st.logs.clear();
        st.started_at = Some(Local::now().format("%Y-%m-%d %H:%M:%S").to_string());
        st.finished_at = None;
        st.active_pid = None;
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.cancel_allowed.store(true, Ordering::SeqCst);
        true
    }

    pub async fn cancel(&self) -> Result<(), String> {
        if !self.cancel_allowed.load(Ordering::SeqCst) {
            return Err("当前正处于服务原子切换与健康检查阶段，暂不允许强制中断".into());
        }
        self.cancel_flag.store(true, Ordering::SeqCst);
        let pid = {
            let st = self.state.lock().await;
            if !st.status.is_busy() {
                return Err("当前没有正在运行的发布任务".into());
            }
            st.active_pid
        };
        if let Some(p) = pid {
            let out = Command::new("kill")
                .args(["-TERM", &p.to_string()])
                .output()
                .await;
            if let Err(e) = out {
                eprintln!("✗ [local-host] 取消任务终止子进程 {p} 失败: {e}");
            }
        }
        self.log_append("⚠ 已收到人工取消指令，正在终止当前任务...")
            .await;
        Ok(())
    }

    pub async fn status(&self) -> Result<DeployStatusResp, String> {
        let cfg = DeployConfig::load(&self.secrets_dir).await?;
        let art_dir = self.artifacts_dir();
        let host_bin = art_dir.join("remote-host");
        let sb_bin = art_dir.join("remote-sandbox");

        let (artifact, artifact_size, artifact_built_at) =
            if tokio::fs::try_exists(&host_bin).await.unwrap_or(false)
                && tokio::fs::try_exists(&sb_bin).await.unwrap_or(false)
            {
                let m_host = tokio::fs::metadata(&host_bin).await.ok();
                let m_sb = tokio::fs::metadata(&sb_bin).await.ok();
                let total_bytes = m_host.as_ref().map_or(0, |m| m.len())
                    + m_sb.as_ref().map_or(0, |m| m.len());
                let built_at = m_host.and_then(|m| m.modified().ok()).map(|t| {
                    let dt: DateTime<Local> = t.into();
                    dt.format("%Y-%m-%d %H:%M:%S").to_string()
                });
                (
                    Some("remote-host + remote-sandbox（无 Web 后台）".to_string()),
                    Some(format_bytes(total_bytes)),
                    built_at,
                )
            } else {
                (None, None, None)
            };

        let st = self.state.lock().await;
        Ok(DeployStatusResp {
            enabled: self.enabled,
            status: st.status.clone(),
            log: st.logs.join("\n"),
            started_at: st.started_at.clone(),
            finished_at: st.finished_at.clone(),
            artifact,
            artifact_size,
            artifact_built_at,
            run_url: st.run_url.clone(),
            build_host: cfg.build_host_view(),
            deploy_host: cfg.deploy_host_view(),
        })
    }

    pub async fn save_hosts(&self, req: &SaveDeployHostsReq) -> Result<(), String> {
        let mut cfg = DeployConfig::load(&self.secrets_dir).await?;
        cfg.apply_update(req)?;
        cfg.save(&self.secrets_dir).await?;
        let next_target = cfg.deploy_host.effective_api_base_url();
        {
            let mut guard = self.remote_target.write().await;
            *guard = next_target;
        }
        self.db
            .record_audit(
                "DEPLOY_HOSTS_SAVE",
                &format!(
                    "build={}:{} deploy={}:{} listen={}",
                    cfg.build_host.host,
                    cfg.build_host.port,
                    cfg.deploy_host.host,
                    cfg.deploy_host.port,
                    cfg.deploy_host.effective_listen()
                ),
            )
            .await;
        Ok(())
    }

    pub async fn spawn_deploy(&self) -> Result<(), (u16, String)> {
        if !self.try_begin_task(DeployTaskStatus::Syncing).await {
            return Err((409, "已有发布或编译任务正在运行".into()));
        }
        let rt = self.clone();
        tokio::spawn(async move {
            if let Err(e) = exec_build(&rt).await {
                rt.log_append(&format!("✗ 编译阶段失败: {e}")).await;
                rt.finish_task(DeployTaskStatus::Error, None).await;
                return;
            }
            if rt.is_cancelled() {
                rt.log_append("⚠ 任务已取消，未执行线上发布").await;
                rt.finish_task(DeployTaskStatus::Error, None).await;
                return;
            }
            rt.set_status(DeployTaskStatus::Publishing).await;
            match exec_publish(&rt).await {
                Ok(url) => {
                    rt.log_append("✓ 一键编译并发布全部完成").await;
                    rt.finish_task(DeployTaskStatus::PublishOk, url).await;
                }
                Err(e) => {
                    rt.log_append(&format!("✗ 发布阶段失败: {e}")).await;
                    rt.finish_task(DeployTaskStatus::PublishError, None).await;
                }
            }
        });
        Ok(())
    }
}

fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn normalize_arch(raw: &str) -> &'static str {
    match raw.trim() {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        _ => "unknown",
    }
}

fn build_allowed_hosts_csv(deploy_host: &config::DeployHostEntry) -> String {
    let listen = deploy_host.effective_listen();
    let port = listen.rsplit(':').next().unwrap_or("3000");
    let mut items = vec![
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        "127.0.0.1".to_string(),
        "localhost".to_string(),
    ];
    let host = deploy_host.host.trim().to_ascii_lowercase();
    if !host.is_empty() {
        let with_port = format!("{host}:{port}");
        if !items.contains(&with_port) {
            items.push(with_port);
        }
        if !items.contains(&host) {
            items.push(host);
        }
    }
    if let Ok(parsed) = url::Url::parse(deploy_host.public_url.trim()) {
        if let Some(h) = parsed.host_str() {
            let hl = h.to_ascii_lowercase();
            if let Some(p) = parsed.port() {
                let hp = format!("{hl}:{p}");
                if !items.contains(&hp) {
                    items.push(hp);
                }
            }
            if !items.contains(&hl) {
                items.push(hl);
            }
        }
    }
    items.join(",")
}

async fn exec_build(rt: &DeployRuntime) -> Result<(), String> {
    let cfg = DeployConfig::load(&rt.secrets_dir).await?;
    let bh = cfg.build_host.clone();
    if bh.host.trim().is_empty() || bh.username.trim().is_empty() {
        return Err("请先在「主机配置」中填写编译机地址与 SSH 用户名".into());
    }
    let build_dir = if bh.remote_dir.trim().is_empty() {
        config::DEFAULT_BUILD_DIR.to_string()
    } else {
        bh.remote_dir.trim().trim_end_matches('/').to_string()
    };
    if !is_safe_remote_path(&build_dir) {
        return Err(format!("编译机工作目录不合法: {build_dir}"));
    }

    let kh_build = ensure_known_host(&rt.secrets_dir, &bh).await?;
    let askpass_build = AskpassFile::create(&bh.password).await?;

    let result = exec_build_inner(rt, &cfg, &bh, &build_dir, &kh_build, &askpass_build).await;
    askpass_build.cleanup().await;
    result
}

async fn exec_build_inner(
    rt: &DeployRuntime,
    cfg: &DeployConfig,
    bh: &config::HostEntry,
    build_dir: &str,
    kh_build: &Path,
    askpass_build: &AskpassFile,
) -> Result<(), String> {
    rt.set_status(DeployTaskStatus::Syncing).await;
    rt.log_append(&format!(
        "==> [1/4] 探测编译机与目标发布机架构 ({}:{})",
        bh.host, bh.port
    ))
    .await;

    let build_arch_raw = ssh_capture(bh, kh_build, askpass_build, "uname -m").await?;
    let build_arch = normalize_arch(&build_arch_raw);

    let mut deploy_arch = build_arch;
    let dh = cfg.deploy_host.as_ssh_host();
    if !dh.host.trim().is_empty() && !dh.username.trim().is_empty() {
        if dh.host.trim() == bh.host.trim() && dh.port == bh.port {
            deploy_arch = build_arch;
        } else if let Ok(kh_dep) = ensure_known_host(&rt.secrets_dir, &dh).await {
            if let Ok(ap_dep) = AskpassFile::create(&dh.password).await {
                if let Ok(raw) = ssh_capture(&dh, &kh_dep, &ap_dep, "uname -m").await {
                    let norm = normalize_arch(&raw);
                    if norm != "unknown" {
                        deploy_arch = norm;
                    }
                }
                ap_dep.cleanup().await;
            }
        }
    }
    rt.log_append(&format!(
        "  ✓ 编译机架构: {build_arch} | 目标发布机架构: {deploy_arch}"
    ))
    .await;

    let cross_target: Option<&'static str> = if deploy_arch != build_arch {
        match deploy_arch {
            "x86_64" => Some("x86_64-unknown-linux-gnu"),
            "aarch64" => Some("aarch64-unknown-linux-gnu"),
            _ => None,
        }
    } else {
        None
    };

    rt.log_append("==> [2/4] 打包并同步 Rust 工作区源码到编译机")
        .await;
    let src_dir = rt.project_root.join("local/run/source_code");
    let tar_out = Command::new("tar")
        .args([
            "--exclude=target",
            "--exclude=dist",
            "--exclude=.git",
            "--exclude=.cargo",
            "-czf",
            "-",
            "-C",
        ])
        .arg(&src_dir)
        .arg(".")
        .output()
        .await
        .map_err(|e| format!("打包源码失败: {e}"))?;
    if !tar_out.status.success() {
        return Err(format!(
            "tar 打包源码失败: {}",
            String::from_utf8_lossy(&tar_out.stderr).trim()
        ));
    }

    let q_bdir = shell_quote(build_dir);
    let sync_cmd = format!(
        "mkdir -p {q_bdir}/src {q_bdir}/target && rm -rf {q_bdir}/src/* && tar -xzf - -C {q_bdir}/src"
    );
    ssh_put_bytes(Some(rt), bh, kh_build, askpass_build, &sync_cmd, &tar_out.stdout).await?;
    rt.log_append(&format!(
        "  ✓ 源码同步完成 ({})",
        format_bytes(tar_out.stdout.len() as u64)
    ))
    .await;

    rt.set_status(DeployTaskStatus::Building).await;
    rt.log_append("==> [3/4] 远程编译 Linux 四区二进制（local-host + local-sandbox）")
        .await;

    let (cargo_cmd, release_subdir) = if let Some(target) = cross_target {
        (
            format!(
                "export PATH=\"$HOME/.cargo/bin:$PATH\" CARGO_TARGET_DIR={q_bdir}/target; \
cd {q_bdir}/src && rustup target add {target} >/dev/null 2>&1 || true; \
cargo build --release --locked --target {target} -p easyswapcash-local-host -p easyswapcash-local-sandbox"
            ),
            format!("{build_dir}/target/{target}/release"),
        )
    } else {
        (
            format!(
                "export PATH=\"$HOME/.cargo/bin:$PATH\" CARGO_TARGET_DIR={q_bdir}/target; \
cd {q_bdir}/src && cargo build --release --locked -p easyswapcash-local-host -p easyswapcash-local-sandbox"
            ),
            format!("{build_dir}/target/release"),
        )
    };

    let rc = run_ssh_logged(
        rt,
        bh,
        kh_build,
        askpass_build,
        &cargo_cmd,
        "cargo build --release",
    )
    .await?;
    if rc != 0 {
        return Err(format!("远程 cargo 编译失败 (退出码 {rc})"));
    }

    rt.set_status(DeployTaskStatus::Downloading).await;
    rt.log_append("==> [4/4] 拉取 Linux 四区制品并执行 SHA-256 校验")
        .await;

    let art_dir = rt.artifacts_dir();
    tokio::fs::create_dir_all(&art_dir)
        .await
        .map_err(|e| format!("创建本地制品目录失败: {e}"))?;

    let host_bytes = ssh_get_gzip_binary(
        rt,
        bh,
        kh_build,
        askpass_build,
        &format!("{release_subdir}/local-host"),
        &art_dir.join("remote-host"),
    )
    .await?;
    rt.log_append(&format!(
        "  ✓ 已拉取并校验 remote-host ({})",
        format_bytes(host_bytes)
    ))
    .await;

    let sb_bytes = ssh_get_gzip_binary(
        rt,
        bh,
        kh_build,
        askpass_build,
        &format!("{release_subdir}/local-sandbox"),
        &art_dir.join("remote-sandbox"),
    )
    .await?;
    rt.log_append(&format!(
        "  ✓ 已拉取并校验 remote-sandbox ({})",
        format_bytes(sb_bytes)
    ))
    .await;

    // 远端采用无 Web 后台模式，清理可能残留的旧 web 制品目录
    let art_web = art_dir.join("web");
    if tokio::fs::try_exists(&art_web).await.unwrap_or(false) {
        if let Err(e) = tokio::fs::remove_dir_all(&art_web).await {
            rt.log_append(&format!("  ⚠ 清理旧 web 制品目录失败: {e}"))
                .await;
        }
    }
    rt.log_append("  ✓ 无 Web 后台模式：远端仅部署 remote-host + remote-sandbox，数据保留本地")
        .await;
    Ok(())
}

async fn exec_publish(rt: &DeployRuntime) -> Result<Option<String>, String> {
    let cfg = DeployConfig::load(&rt.secrets_dir).await?;
    let dh = cfg.deploy_host.as_ssh_host();
    if dh.host.trim().is_empty() || dh.username.trim().is_empty() {
        return Err("请先在「主机配置」中填写 Linux 发布服务器地址与 SSH 用户名".into());
    }
    let rdir = cfg.deploy_host.effective_remote_dir();
    let listen = cfg.deploy_host.effective_listen();
    let svc = cfg.deploy_host.effective_service_name();
    if !is_safe_remote_path(&rdir) {
        return Err(format!("发布目录不合法: {rdir}"));
    }
    if !is_safe_remote_listen(&listen) {
        return Err(format!("监听地址不合法: {listen}"));
    }
    if !is_safe_service_name(&svc) {
        return Err(format!("systemd 服务名不合法: {svc}"));
    }

    let art_dir = rt.artifacts_dir();
    let host_bin = art_dir.join("remote-host");
    let sb_bin = art_dir.join("remote-sandbox");
    if !tokio::fs::try_exists(&host_bin).await.unwrap_or(false)
        || !tokio::fs::try_exists(&sb_bin).await.unwrap_or(false)
    {
        return Err("本地缺少完整 Linux 四区编译制品，请先点击「一键编译并发布」".into());
    }

    let kh = ensure_known_host(&rt.secrets_dir, &dh).await?;
    let askpass = AskpassFile::create(&dh.password).await?;
    let ctx = PublishCtx {
        cfg: &cfg,
        dh: &dh,
        rdir: &rdir,
        listen: &listen,
        svc: &svc,
        host_bin: &host_bin,
        sb_bin: &sb_bin,
        kh: &kh,
        askpass: &askpass,
    };
    let res = exec_publish_inner(rt, &ctx).await;
    askpass.cleanup().await;
    res
}

struct PublishCtx<'a> {
    cfg: &'a DeployConfig,
    dh: &'a config::HostEntry,
    rdir: &'a str,
    listen: &'a str,
    svc: &'a str,
    host_bin: &'a Path,
    sb_bin: &'a Path,
    kh: &'a Path,
    askpass: &'a AskpassFile,
}

async fn exec_publish_inner(
    rt: &DeployRuntime,
    ctx: &PublishCtx<'_>,
) -> Result<Option<String>, String> {
    let cfg = ctx.cfg;
    let dh = ctx.dh;
    let rdir = ctx.rdir;
    let listen = ctx.listen;
    let svc = ctx.svc;
    let host_bin = ctx.host_bin;
    let sb_bin = ctx.sb_bin;
    let kh = ctx.kh;
    let askpass = ctx.askpass;

    rt.log_append(&format!(
        "==> [1/4] 上传运行脚本并校验发布机初始化 ({}:{})",
        dh.host, dh.port
    ))
    .await;
    let init_script = tokio::fs::read(rt.project_root.join("remote/run/init_env.sh"))
        .await
        .map_err(|e| format!("读取 remote/run/init_env.sh 失败: {e}"))?;
    let start_script = tokio::fs::read(rt.project_root.join("remote/run/start.sh"))
        .await
        .map_err(|e| format!("读取 remote/run/start.sh 失败: {e}"))?;

    ssh_put_text(
        dh,
        kh,
        askpass,
        &format!("{rdir}/run/init_env.sh"),
        &init_script,
        "755",
    )
    .await?;
    ssh_put_text(
        dh,
        kh,
        askpass,
        &format!("{rdir}/run/start.sh"),
        &start_script,
        "755",
    )
    .await?;

    let q_rdir = shell_quote(rdir);
    let init_exists = ssh_capture(
        dh,
        kh,
        askpass,
        &format!("test -f {q_rdir}/run/state/init_done && echo 1 || echo 0"),
    )
    .await?;
    if init_exists.trim() != "1" {
        rt.log_append("  → 发布机尚未初始化，自动执行 init_env.sh")
            .await;
        let rc = run_ssh_logged(
            rt,
            dh,
            kh,
            askpass,
            &format!(
                "export DEBIAN_FRONTEND=noninteractive; bash {q_rdir}/run/init_env.sh --root {q_rdir}"
            ),
            "自动初始化发布机",
        )
        .await?;
        if rc != 0 {
            return Err(format!("自动初始化发布机失败 (退出码 {rc})"));
        }
    }

    rt.log_append("==> [2/4] 上传四区编译制品（零源码）与 SHA-256 校验")
        .await;
    ssh_put_gzip_binary(
        rt,
        dh,
        kh,
        askpass,
        host_bin,
        &format!("{rdir}/host/bin/remote-host.new"),
    )
    .await?;
    rt.log_append("  ✓ remote-host.new 上传并校验完成").await;

    ssh_put_gzip_binary(
        rt,
        dh,
        kh,
        askpass,
        sb_bin,
        &format!("{rdir}/sandbox/bin/remote-sandbox.new"),
    )
    .await?;
    rt.log_append("  ✓ remote-sandbox.new 上传并校验完成").await;

    rt.log_append("==> [3/4] 写入 systemd 托管配置（无 Web 后台模式，无需域名 / Nginx）")
        .await;
    let allowed_hosts = build_allowed_hosts_csv(&cfg.deploy_host);
    let unit_content = format!(
        "[Unit]\n\
Description=easySwapCash Four-Zone Headless Worker ({svc})\n\
After=network-online.target\n\
Wants=network-online.target\n\
\n\
[Service]\n\
Type=simple\n\
WorkingDirectory={rdir}\n\
ExecStart=/usr/bin/env bash {rdir}/run/start.sh --foreground --listen {listen} --allowed-hosts {allowed_hosts}\n\
ExecStop=/usr/bin/env bash {rdir}/run/start.sh --stop\n\
Restart=on-failure\n\
RestartSec=3\n\
LimitNOFILE=65536\n\
\n\
[Install]\n\
WantedBy=multi-user.target\n"
    );
    ssh_put_text(
        dh,
        kh,
        askpass,
        &format!("/etc/systemd/system/{svc}.service"),
        unit_content.as_bytes(),
        "644",
    )
    .await?;

    rt.log_append("==> [4/4] 原子切换四区二进制并重启 systemd 后台服务（不可中断）")
        .await;
    rt.cancel_allowed.store(false, Ordering::SeqCst);

    let q_svc = shell_quote(svc);
    let port = listen.rsplit(':').next().unwrap_or("3000");
    let health_url = format!("http://127.0.0.1:{port}/health");
    let q_health = shell_quote(&health_url);

    let swap_and_verify = format!(
        "set -euo pipefail; \
systemctl daemon-reload; \
systemctl enable {q_svc} >/dev/null 2>&1 || true; \
test -f {q_rdir}/host/bin/remote-host && cp -a {q_rdir}/host/bin/remote-host {q_rdir}/host/bin/remote-host.bak || true; \
test -f {q_rdir}/sandbox/bin/remote-sandbox && cp -a {q_rdir}/sandbox/bin/remote-sandbox {q_rdir}/sandbox/bin/remote-sandbox.bak || true; \
rm -rf {q_rdir}/sandbox/web {q_rdir}/sandbox/web.new {q_rdir}/sandbox/web.bak; \
mv -f {q_rdir}/host/bin/remote-host.new {q_rdir}/host/bin/remote-host; \
mv -f {q_rdir}/sandbox/bin/remote-sandbox.new {q_rdir}/sandbox/bin/remote-sandbox; \
chmod 755 {q_rdir}/host/bin/remote-host {q_rdir}/sandbox/bin/remote-sandbox; \
systemctl restart {q_svc}; \
OK=0; \
for _ in $(seq 1 40); do \
  if curl -fsS --max-time 2 {q_health} >/dev/null 2>&1; then OK=1; break; fi; \
  sleep 0.25; \
done; \
if [ \"$OK\" != \"1\" ]; then \
  echo '✗ 新版本健康检查失败，触发自动回滚...' >&2; \
  tail -n 30 {q_rdir}/run/state/host.log {q_rdir}/run/state/sandbox.log 2>/dev/null || true; \
  if test -f {q_rdir}/host/bin/remote-host.bak && test -f {q_rdir}/sandbox/bin/remote-sandbox.bak; then \
    mv -f {q_rdir}/host/bin/remote-host.bak {q_rdir}/host/bin/remote-host; \
    mv -f {q_rdir}/sandbox/bin/remote-sandbox.bak {q_rdir}/sandbox/bin/remote-sandbox; \
    systemctl restart {q_svc} || true; \
  fi; \
  exit 1; \
fi; \
echo '✓ 新版本健康检查通过 ({health_url})'"
    );

    let rc = run_ssh_logged(
        rt,
        dh,
        kh,
        askpass,
        &swap_and_verify,
        "原子切换与健康检查",
    )
    .await?;
    rt.cancel_allowed.store(true, Ordering::SeqCst);
    if rc != 0 {
        return Err(format!(
            "原子切换或健康检查失败 (退出码 {rc})，已自动尝试回滚"
        ));
    }

    rt.db
        .record_audit(
            "DEPLOY_PUBLISH_OK",
            &format!("host={} svc={} listen={} headless=true", dh.host, svc, listen),
        )
        .await;
    Ok(Some(format!("http://{}:{port}", dh.host.trim())))
}
