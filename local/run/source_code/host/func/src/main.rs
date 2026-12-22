mod db;
mod deploy;
mod egress;
mod monero;
mod monerod;
mod proxy;
mod service;
mod tasks;
mod vault;
mod wallet_pool;

use axum::Router;
use db::HostDb;
use deploy::config::is_safe_remote_listen;
use deploy::DeployRuntime;
use easyswapcash_local_shared::{HostRpcReq, HostRpcResp};
use proxy::{build_remote_http_client, forward_to_sandbox, ProxyState};
use serde::Deserialize;
use service::AppRuntime;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener, UnixStream};

const MAX_RPC_LINE_BYTES: usize = 2 * 1024 * 1024;
const RPC_READ_TIMEOUT: Duration = Duration::from_secs(180);
const EXTERNAL_VOLUME_PREFIXES: &[&str] = &["/Volumes/", "/mnt/", "/media/"];

#[derive(Debug)]
struct CliArgs {
    listen: String,
    host_sock: PathBuf,
    sandbox_sock: PathBuf,
    secrets_dir: Option<PathBuf>,
    remote_mode: bool,
    extra_allowed_hosts: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ProjectConfigFile {
    #[serde(default)]
    local: ProjectLocalCfg,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectLocalCfg {
    #[serde(default)]
    secrets_path: Option<String>,
    #[serde(default)]
    secrets_path_project: Option<String>,
}

fn parse_args() -> CliArgs {
    let mut listen = "127.0.0.1:9016".to_string();
    let mut var_dir = PathBuf::from("../run/var");
    let mut host_sock_override: Option<PathBuf> = None;
    let mut sandbox_sock_override: Option<PathBuf> = None;
    let mut secrets_dir = None;
    let mut remote_mode = false;
    let mut extra_allowed_hosts = Vec::new();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" => {
                if let Some(v) = args.next() {
                    listen = v;
                }
            }
            "--var-dir" => {
                if let Some(v) = args.next() {
                    var_dir = PathBuf::from(v);
                }
            }
            "--host-sock" => {
                if let Some(v) = args.next() {
                    host_sock_override = Some(PathBuf::from(v));
                }
            }
            "--sandbox-sock" | "--app-sock" => {
                if let Some(v) = args.next() {
                    sandbox_sock_override = Some(PathBuf::from(v));
                }
            }
            "--secrets-dir" => {
                if let Some(v) = args.next() {
                    secrets_dir = Some(PathBuf::from(v));
                }
            }
            "--remote-mode" => {
                remote_mode = true;
            }
            "--allowed-hosts" => {
                if let Some(v) = args.next() {
                    for part in v.split(',') {
                        let h = part.trim().to_ascii_lowercase();
                        if !h.is_empty() && !extra_allowed_hosts.contains(&h) {
                            extra_allowed_hosts.push(h);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    CliArgs {
        listen,
        host_sock: host_sock_override.unwrap_or_else(|| var_dir.join("host.sock")),
        sandbox_sock: sandbox_sock_override.unwrap_or_else(|| var_dir.join("app.sock")),
        secrets_dir,
        remote_mode,
        extra_allowed_hosts,
    }
}

fn is_loopback_listen(listen: &str) -> bool {
    let lower = listen.trim().to_ascii_lowercase();
    lower.starts_with("127.0.0.1:") || lower.starts_with("localhost:") || lower.starts_with("[::1]:")
}

async fn is_dir_async(path: &Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false)
}

async fn exists_async(path: &Path) -> bool {
    tokio::fs::metadata(path).await.is_ok()
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(raw)
}

async fn find_project_root() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.parent() {
            candidates.push(p.to_path_buf());
        }
    }
    for start in candidates {
        let mut cur = Some(start.as_path());
        while let Some(dir) = cur {
            if exists_async(&dir.join("project.json")).await {
                return Some(dir.to_path_buf());
            }
            cur = dir.parent();
        }
    }
    None
}

async fn resolve_secrets_from_project_json() -> Result<PathBuf, String> {
    let root = find_project_root()
        .await
        .ok_or_else(|| "未找到 project.json，且未提供 EASYSWAPCASH_SECRETS_DIR".to_string())?;
    let pj_path = root.join("project.json");
    let raw = tokio::fs::read_to_string(&pj_path)
        .await
        .map_err(|e| format!("读取 {} 失败: {e}", pj_path.display()))?;
    let parsed: ProjectConfigFile =
        serde_json::from_str(&raw).map_err(|e| format!("解析 project.json 失败: {e}"))?;

    let sp = parsed
        .local
        .secrets_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let spp = parsed
        .local
        .secrets_path_project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if sp.is_some() && spp.is_some() {
        return Err(
            "[P0-1] project.json 中 local.secrets_path 与 local.secrets_path_project 严格互斥"
                .to_string(),
        );
    }
    if sp == Some("here") || spp == Some("here") {
        return Err("[P0-1] project.json 敏感路径禁止设为 \"here\"".to_string());
    }

    let resolved = if let Some(spp_val) = spp {
        let base = expand_tilde(spp_val);
        let marker = base.file_name().map(|s| s.to_os_string());
        let root_parts: Vec<std::ffi::OsString> = root
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_os_string()),
                _ => None,
            })
            .collect();
        if let Some(m) = marker {
            if let Some(pos) = root_parts.iter().rposition(|p| p == &m) {
                let mut rel = PathBuf::new();
                for seg in root_parts.iter().skip(pos + 1) {
                    rel.push(seg);
                }
                if rel.as_os_str().is_empty() {
                    if let Some(name) = root.file_name() {
                        rel.push(name);
                    }
                }
                base.join(rel).join("local").join("secrets")
            } else {
                let name = root.file_name().unwrap_or_default();
                base.join(name).join("local").join("secrets")
            }
        } else {
            let name = root.file_name().unwrap_or_default();
            base.join(name).join("local").join("secrets")
        }
    } else if let Some(sp_val) = sp {
        let p = expand_tilde(sp_val);
        if p.is_absolute() {
            p
        } else {
            root.join(p)
        }
    } else {
        return Err("[P0-1] project.json 缺少 local.secrets_path_project 或 local.secrets_path".into());
    };

    let resolved_str = resolved.to_string_lossy();
    for prefix in EXTERNAL_VOLUME_PREFIXES {
        if resolved_str.starts_with(prefix) {
            let comps: Vec<Component<'_>> = resolved.components().collect();
            if comps.len() >= 3 {
                let mut mount_point = PathBuf::new();
                for c in &comps[..3] {
                    mount_point.push(c.as_os_str());
                }
                if !exists_async(&mount_point).await {
                    return Err(format!(
                        "[P0-1] 外置卷未挂载: {}（目标敏感目录: {}）",
                        mount_point.display(),
                        resolved.display()
                    ));
                }
            }
        }
    }

    if !is_dir_async(&resolved).await {
        return Err(format!(
            "[P0-1] 敏感目录不存在（禁止自动建空库）: {}",
            resolved.display()
        ));
    }
    Ok(resolved)
}

async fn resolve_secrets_dir(cli_override: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(p) = cli_override {
        if !is_dir_async(&p).await {
            return Err(format!("--secrets-dir 目录不存在: {}", p.display()));
        }
        return Ok(p);
    }
    if let Ok(env_p) = std::env::var("EASYSWAPCASH_SECRETS_DIR") {
        let p = PathBuf::from(env_p);
        if is_dir_async(&p).await {
            return Ok(p);
        }
        return Err(format!(
            "环境变量 EASYSWAPCASH_SECRETS_DIR 目录不存在: {}",
            p.display()
        ));
    }
    resolve_secrets_from_project_json().await
}

async fn remove_stale_socket(path: &Path) {
    if let Err(e) = tokio::fs::remove_file(path).await {
        if e.kind() != std::io::ErrorKind::NotFound {
            eprintln!("✗ [local-host] 清理旧 socket {} 失败: {e}", path.display());
        }
    }
}

async fn read_bounded_line(stream: &mut UnixStream) -> Result<Option<String>, String> {
    let mut limited = BufReader::new(stream.take((MAX_RPC_LINE_BYTES + 1) as u64));
    let mut line = String::new();
    let n = tokio::time::timeout(RPC_READ_TIMEOUT, limited.read_line(&mut line))
        .await
        .map_err(|_| "RPC 读取超时".to_string())?
        .map_err(|e| format!("RPC 读取失败: {e}"))?;
    if n == 0 {
        return Ok(None);
    }
    if line.len() > MAX_RPC_LINE_BYTES {
        return Err("RPC 单帧超过 2 MiB 上限".into());
    }
    Ok(Some(line))
}

async fn handle_uds_conn(mut stream: UnixStream, rt: AppRuntime) {
    let line = match read_bounded_line(&mut stream).await {
        Ok(Some(l)) => l,
        Ok(None) => return,
        Err(msg) => {
            let err_json = serde_json::to_string(&HostRpcResp::Err {
                code: 400,
                error: msg,
            })
            .unwrap_or_else(|_| r#"{"ok":false,"code":400,"error":"bad rpc frame"}"#.to_string());
            if let Err(e) = stream.write_all(format!("{err_json}\n").as_bytes()).await {
                eprintln!("✗ [local-host] 写回 RPC 错误帧失败: {e}");
            }
            return;
        }
    };

    let resp = match serde_json::from_str::<HostRpcReq>(line.trim()) {
        Ok(req) => rt.handle_rpc(req).await,
        Err(e) => HostRpcResp::Err {
            code: 400,
            error: format!("无效的 RPC 请求: {e}"),
        },
    };
    let mut out = serde_json::to_string(&resp).unwrap_or_else(|_| {
        r#"{"ok":false,"code":500,"error":"rpc encode failed"}"#.to_string()
    });
    out.push('\n');
    if let Err(e) = stream.write_all(out.as_bytes()).await {
        eprintln!("✗ [local-host] 写回 UDS RPC 响应失败: {e}");
    }
}

async fn serve_host_sock(sock_path: PathBuf, rt: AppRuntime) -> Result<(), String> {
    if let Some(parent) = sock_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建 host.sock 目录失败: {e}"))?;
    }
    remove_stale_socket(&sock_path).await;
    let listener =
        UnixListener::bind(&sock_path).map_err(|e| format!("绑定 host.sock 失败: {e}"))?;
    match tokio::fs::metadata(&sock_path).await {
        Ok(meta) => {
            let mut perms = meta.permissions();
            perms.set_mode(0o600);
            if let Err(e) = tokio::fs::set_permissions(&sock_path, perms).await {
                eprintln!("✗ [local-host] 设置 host.sock 0600 权限失败: {e}");
            }
        }
        Err(e) => eprintln!("✗ [local-host] 读取 host.sock 元数据失败: {e}"),
    }
    eprintln!("✓ [local-host] 监听内部 RPC UDS: {}", sock_path.display());

    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let rt_c = rt.clone();
                tokio::spawn(async move { handle_uds_conn(stream, rt_c).await });
            }
            Err(e) => {
                eprintln!("✗ [local-host] UDS accept 失败: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            eprintln!("✗ [local-host] 注册 Ctrl+C 信号失败: {e}");
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(e) => eprintln!("✗ [local-host] 注册 SIGTERM 信号失败: {e}"),
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

async fn resolve_project_root() -> PathBuf {
    if let Ok(raw) = std::env::var("EASYSWAPCASH_PROJECT_ROOT") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    find_project_root()
        .await
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

#[tokio::main]
async fn main() {
    let args = parse_args();
    if args.remote_mode {
        if !is_safe_remote_listen(&args.listen) {
            eprintln!("✗ [remote-host] 监听地址不合法: {}", args.listen);
            std::process::exit(1);
        }
    } else if !is_loopback_listen(&args.listen) {
        eprintln!(
            "✗ [local-host] 拒绝监听非本机回环地址: {}（仅允许 127.0.0.1 / localhost / [::1]）",
            args.listen
        );
        std::process::exit(1);
    }
    let secrets_dir = match resolve_secrets_dir(args.secrets_dir).await {
        Ok(p) => p,
        Err(e) => {
            eprintln!("✗ [local-host] {e}");
            std::process::exit(1);
        }
    };
    let role_tag = if args.remote_mode {
        "remote-host"
    } else {
        "local-host"
    };
    eprintln!("✓ [{role_tag}] 敏感目录: {}", secrets_dir.display());

    let db_path = secrets_dir.join("data.db");
    let db = match HostDb::open(&db_path).await {
        Ok(d) => d,
        Err(e) => {
            eprintln!("✗ [{role_tag}] 打开 Turso 数据库失败: {e}");
            std::process::exit(1);
        }
    };
    let project_root = resolve_project_root().await;
    let deploy = DeployRuntime::new(
        secrets_dir.clone(),
        project_root,
        db.clone(),
        !args.remote_mode,
    );
    let remote_target = deploy.remote_target_handle();
    if !args.remote_mode {
        match deploy.refresh_remote_target().await {
            Some(url) => eprintln!("✓ [{role_tag}] 本地管理端模式：业务接口代理至发布服务器 {url}"),
            None => eprintln!("ℹ [{role_tag}] 本地管理端模式：尚未配置发布服务器，请在「线上发布」页面配置"),
        }
    }
    let rt = AppRuntime::new(db.clone(), secrets_dir, deploy, args.remote_mode).await;
    if args.remote_mode {
        rt.start_background_node_probe();
    }

    let host_sock_path = args.host_sock.clone();
    let host_sock_cleanup = host_sock_path.clone();
    let rt_rpc = rt.clone();
    let uds_handle = tokio::spawn(async move {
        if let Err(e) = serve_host_sock(host_sock_path, rt_rpc).await {
            eprintln!("✗ [{role_tag}] host.sock 致命错误: {e}");
            std::process::exit(1);
        }
    });

    let port = args.listen.rsplit(':').next().unwrap_or("9016");
    let local_port = port.parse::<u16>().unwrap_or(9016);
    let mut allowed = vec![
        args.listen.to_ascii_lowercase(),
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
        "127.0.0.1".to_string(),
        "localhost".to_string(),
    ];
    for extra in args.extra_allowed_hosts {
        if !allowed.contains(&extra) {
            allowed.push(extra);
        }
    }

    let db_shutdown = db.clone();
    let rt_shutdown = rt.clone();
    let proxy_state = ProxyState {
        sandbox_sock: args.sandbox_sock,
        db,
        allowed_hosts: Arc::new(allowed),
        remote_mode: args.remote_mode,
        local_port,
        remote_target,
        remote_client: build_remote_http_client(),
    };
    let app = Router::new()
        .fallback(forward_to_sandbox)
        .with_state(proxy_state);

    let listener = match TcpListener::bind(&args.listen).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("✗ [{role_tag}] 绑定 TCP {} 失败: {e}", args.listen);
            std::process::exit(1);
        }
    };
    eprintln!(
        "✓ [{role_tag}] 监听 HTTP 入口: http://{}",
        args.listen
    );

    if let Err(e) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        eprintln!("✗ [local-host] HTTP 服务异常退出: {e}");
    }

    uds_handle.abort();
    rt_shutdown.shutdown().await;
    db_shutdown.checkpoint_passive().await;
    remove_stale_socket(&host_sock_cleanup).await;
    eprintln!("✓ [local-host] 已优雅退出");
}
