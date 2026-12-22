use crate::deploy::config::HostEntry;
use crate::deploy::DeployRuntime;
use chrono::Local;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

pub(crate) fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// 临时 SSH_ASKPASS 文件句柄（纯 async `tokio::fs`，用毕显式 `cleanup().await` 删除）
pub(crate) struct AskpassFile {
    path: Option<PathBuf>,
}

impl AskpassFile {
    pub(crate) async fn create(password: &str) -> Result<Self, String> {
        if password.is_empty() {
            return Ok(Self { path: None });
        }
        let pid = std::process::id();
        let ts = Local::now().timestamp_nanos_opt().unwrap_or(0);
        let path = std::env::temp_dir().join(format!("easyswapcash_askpass_{pid}_{ts}.sh"));
        let escaped = password.replace('\'', "'\\''");
        let script = format!("#!/bin/sh\nprintf '%s\\n' '{escaped}'\n");
        tokio::fs::write(&path, script)
            .await
            .map_err(|e| format!("创建临时 askpass 失败: {e}"))?;
        tokio::fs::set_permissions(&path, Permissions::from_mode(0o700))
            .await
            .map_err(|e| format!("设置 askpass 权限失败: {e}"))?;
        Ok(Self { path: Some(path) })
    }

    pub(crate) async fn cleanup(&self) {
        if let Some(p) = &self.path {
            if let Err(e) = tokio::fs::remove_file(p).await {
                if e.kind() != std::io::ErrorKind::NotFound {
                    eprintln!(
                        "✗ [local-host] 清理临时 askpass 失败 ({}): {e}",
                        p.display()
                    );
                }
            }
        }
    }
}

/// TOFU：首次连接通过 ssh-keyscan 写入 known_hosts，后续强制 StrictHostKeyChecking=yes
pub(crate) async fn ensure_known_host(
    secrets_dir: &Path,
    h: &HostEntry,
) -> Result<PathBuf, String> {
    if h.host.trim().is_empty() || h.username.trim().is_empty() {
        return Err("请先在「主机配置」中填写主机地址与 SSH 用户名".into());
    }
    let kh = secrets_dir.join("known_hosts");
    if !tokio::fs::try_exists(&kh).await.unwrap_or(false) {
        tokio::fs::write(&kh, "")
            .await
            .map_err(|e| format!("初始化 known_hosts 失败: {e}"))?;
        tokio::fs::set_permissions(&kh, Permissions::from_mode(0o600))
            .await
            .map_err(|e| format!("设置 known_hosts 权限失败: {e}"))?;
    }
    let port = if h.port == 0 { 22 } else { h.port };
    let host_pattern = if port == 22 {
        h.host.trim().to_string()
    } else {
        format!("[{}]:{port}", h.host.trim())
    };
    let existing = tokio::fs::read_to_string(&kh).await.unwrap_or_default();
    if !existing.lines().any(|l| l.starts_with(&host_pattern)) {
        let out = Command::new("ssh-keyscan")
            .args(["-T", "8", "-p", &port.to_string(), h.host.trim()])
            .output()
            .await
            .map_err(|e| format!("执行 ssh-keyscan 失败: {e}"))?;
        if !out.status.success() || out.stdout.is_empty() {
            return Err(format!(
                "无法获取远端主机指纹: {}:{}",
                h.host.trim(),
                port
            ));
        }
        let mut content = existing;
        content.push_str(&String::from_utf8_lossy(&out.stdout));
        tokio::fs::write(&kh, content)
            .await
            .map_err(|e| format!("写入 known_hosts 失败: {e}"))?;
        tokio::fs::set_permissions(&kh, Permissions::from_mode(0o600))
            .await
            .map_err(|e| format!("更新 known_hosts 权限失败: {e}"))?;
    }
    Ok(kh)
}

pub(crate) fn build_ssh_cmd(
    h: &HostEntry,
    known_hosts: &Path,
    askpass: &AskpassFile,
) -> Command {
    let port = if h.port == 0 { 22 } else { h.port };
    let mut cmd = Command::new("ssh");
    cmd.args([
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        &format!("UserKnownHostsFile={}", known_hosts.display()),
        "-o",
        "ConnectTimeout=12",
        "-o",
        "ServerAliveInterval=20",
        "-o",
        "ServerAliveCountMax=3",
        "-p",
        &port.to_string(),
    ]);
    if !h.key_path.trim().is_empty() {
        cmd.args(["-i", h.key_path.trim(), "-o", "BatchMode=yes"]);
    } else if let Some(ap) = &askpass.path {
        cmd.env("SSH_ASKPASS", ap)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("DISPLAY", "none");
    }
    cmd.arg(format!("{}@{}", h.username.trim(), h.host.trim()));
    cmd
}

pub(crate) async fn ssh_capture(
    h: &HostEntry,
    known_hosts: &Path,
    askpass: &AskpassFile,
    remote_cmd: &str,
) -> Result<String, String> {
    let mut cmd = build_ssh_cmd(h, known_hosts, askpass);
    let out = cmd
        .arg(remote_cmd)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("执行远端命令失败: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("远端命令失败: {}", err.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub(crate) async fn run_ssh_logged(
    rt: &DeployRuntime,
    h: &HostEntry,
    known_hosts: &Path,
    askpass: &AskpassFile,
    remote_cmd: &str,
    desc: &str,
) -> Result<i32, String> {
    if rt.is_cancelled() {
        return Err("任务已取消".into());
    }
    if !desc.is_empty() {
        rt.log_append(&format!("── {desc} ──")).await;
    }
    let mut cmd = build_ssh_cmd(h, known_hosts, askpass);
    cmd.arg(remote_cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("启动 ssh 失败: {e}"))?;
    rt.set_active_pid(child.id()).await;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(256);
    if let Some(stdout) = child.stdout.take() {
        let tx_out = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx_out.send(line).await.is_err() {
                    break;
                }
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let tx_err = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx_err.send(line).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    loop {
        if rt.is_cancelled() {
            if let Err(e) = child.kill().await {
                eprintln!("✗ [local-host] 终止 ssh 子进程失败: {e}");
            }
            rt.set_active_pid(None).await;
            return Err("任务已取消".into());
        }
        match tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv()).await {
            Ok(Some(line)) => {
                if !line.trim().is_empty() {
                    rt.log_append(&format!("  {line}")).await;
                }
            }
            Ok(None) => break,
            Err(_) => {}
        }
    }
    let status = child
        .wait()
        .await
        .map_err(|e| format!("等待 ssh 退出失败: {e}"))?;
    rt.set_active_pid(None).await;
    Ok(status.code().unwrap_or(-1))
}

pub(crate) async fn run_ssh_init_logged(
    rt: &DeployRuntime,
    h: &HostEntry,
    known_hosts: &Path,
    askpass: &AskpassFile,
    remote_cmd: &str,
) -> Result<i32, String> {
    let mut cmd = build_ssh_cmd(h, known_hosts, askpass);
    cmd.arg(remote_cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("启动 ssh 失败: {e}"))?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(256);
    if let Some(stdout) = child.stdout.take() {
        let tx_out = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx_out.send(line).await.is_err() {
                    break;
                }
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let tx_err = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if tx_err.send(line).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    while let Some(line) = rx.recv().await {
        if !line.trim().is_empty() {
            rt.init_log_append(&line).await;
        }
    }
    let status = child
        .wait()
        .await
        .map_err(|e| format!("等待 ssh 初始化退出失败: {e}"))?;
    Ok(status.code().unwrap_or(-1))
}

pub(crate) async fn ssh_put_bytes(
    rt: Option<&DeployRuntime>,
    h: &HostEntry,
    known_hosts: &Path,
    askpass: &AskpassFile,
    remote_cmd: &str,
    data: &[u8],
) -> Result<(), String> {
    let mut cmd = build_ssh_cmd(h, known_hosts, askpass);
    cmd.arg(remote_cmd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 ssh 上传失败: {e}"))?;
    if let Some(r) = rt {
        r.set_active_pid(child.id()).await;
    }
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(data)
            .await
            .map_err(|e| format!("写入 ssh stdin 失败: {e}"))?;
        stdin
            .shutdown()
            .await
            .map_err(|e| format!("关闭 ssh stdin 失败: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| format!("等待 ssh 上传完成失败: {e}"))?;
    if let Some(r) = rt {
        r.set_active_pid(None).await;
    }
    if !out.status.success() {
        return Err(format!(
            "远端接收数据失败: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

pub(crate) async fn ssh_put_text(
    h: &HostEntry,
    known_hosts: &Path,
    askpass: &AskpassFile,
    remote_path: &str,
    content: &[u8],
    mode: &str,
) -> Result<(), String> {
    let q_path = shell_quote(remote_path);
    let q_mode = shell_quote(mode);
    let remote_cmd = format!(
        "mkdir -p \"$(dirname {q_path})\" && cat > {q_path} && chmod {q_mode} {q_path}"
    );
    ssh_put_bytes(None, h, known_hosts, askpass, &remote_cmd, content).await
}

pub(crate) async fn local_sha256(path: &Path) -> Result<String, String> {
    let out = Command::new("shasum")
        .args(["-a", "256"])
        .arg(path)
        .output()
        .await;
    let out = match out {
        Ok(o) if o.status.success() => o,
        _ => Command::new("sha256sum")
            .arg(path)
            .output()
            .await
            .map_err(|e| format!("计算本地 SHA-256 失败: {e}"))?,
    };
    if !out.status.success() {
        return Err("计算本地 SHA-256 返回非零".into());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string())
}

pub(crate) async fn ssh_get_gzip_binary(
    rt: &DeployRuntime,
    h: &HostEntry,
    known_hosts: &Path,
    askpass: &AskpassFile,
    remote_path: &str,
    local_path: &Path,
) -> Result<u64, String> {
    if let Some(parent) = local_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("创建制品目录失败: {e}"))?;
    }
    let q_remote = shell_quote(remote_path);
    let expected_sha = ssh_capture(
        h,
        known_hosts,
        askpass,
        &format!("sha256sum {q_remote} | awk '{{print $1}}'"),
    )
    .await?;

    let mut ssh_cmd = build_ssh_cmd(h, known_hosts, askpass);
    ssh_cmd
        .arg(format!("gzip -c -1 {q_remote}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut ssh_child = ssh_cmd
        .spawn()
        .map_err(|e| format!("启动远端 gzip 下载失败: {e}"))?;
    rt.set_active_pid(ssh_child.id()).await;

    let mut gz_cmd = Command::new("gzip");
    gz_cmd
        .args(["-dc"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut gz_child = gz_cmd
        .spawn()
        .map_err(|e| format!("启动本地 gzip 解压失败: {e}"))?;

    let mut ssh_stdout = ssh_child
        .stdout
        .take()
        .ok_or_else(|| "获取 ssh stdout 失败".to_string())?;
    let mut gz_stdin = gz_child
        .stdin
        .take()
        .ok_or_else(|| "获取 gzip stdin 失败".to_string())?;
    let mut gz_stdout = gz_child
        .stdout
        .take()
        .ok_or_else(|| "获取 gzip stdout 失败".to_string())?;

    let tmp_path = local_path.with_extension("downloading");
    let mut file = tokio::fs::File::create(&tmp_path)
        .await
        .map_err(|e| format!("创建本地制品临时文件失败: {e}"))?;

    let pipe_in = tokio::spawn(async move {
        let mut buf = vec![0_u8; 65536];
        loop {
            match ssh_stdout.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if gz_stdin.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        if let Err(e) = gz_stdin.shutdown().await {
            eprintln!("✗ [local-host] 关闭 gzip stdin 失败: {e}");
        }
    });

    let mut total: u64 = 0;
    let mut buf = vec![0_u8; 65536];
    loop {
        let n = gz_stdout
            .read(&mut buf)
            .await
            .map_err(|e| format!("读取解压流失败: {e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .await
            .map_err(|e| format!("写入本地制品失败: {e}"))?;
        total += n as u64;
    }
    file.flush()
        .await
        .map_err(|e| format!("刷新本地制品失败: {e}"))?;
    drop(file);

    if let Err(e) = pipe_in.await {
        eprintln!("✗ [local-host] gzip 管道任务异常: {e}");
    }
    let ssh_st = ssh_child
        .wait()
        .await
        .map_err(|e| format!("等待 ssh 下载结束失败: {e}"))?;
    rt.set_active_pid(None).await;
    let gz_st = gz_child
        .wait()
        .await
        .map_err(|e| format!("等待 gzip 解压结束失败: {e}"))?;
    if !ssh_st.success() || !gz_st.success() {
        if let Err(e) = tokio::fs::remove_file(&tmp_path).await {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("✗ [local-host] 删除临时下载文件失败: {e}");
            }
        }
        return Err(format!("下载二进制 {remote_path} 失败"));
    }

    let got_sha = local_sha256(&tmp_path).await?;
    if !expected_sha.is_empty() && got_sha != expected_sha {
        if let Err(e) = tokio::fs::remove_file(&tmp_path).await {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("✗ [local-host] 删除校验失败临时文件失败: {e}");
            }
        }
        return Err(format!(
            "SHA-256 校验失败: 期望 {expected_sha}，实得 {got_sha}"
        ));
    }

    tokio::fs::set_permissions(&tmp_path, Permissions::from_mode(0o755))
        .await
        .map_err(|e| format!("设置制品权限失败: {e}"))?;
    tokio::fs::rename(&tmp_path, local_path)
        .await
        .map_err(|e| format!("原子落盘制品失败: {e}"))?;
    Ok(total)
}

pub(crate) async fn ssh_put_gzip_binary(
    rt: &DeployRuntime,
    h: &HostEntry,
    known_hosts: &Path,
    askpass: &AskpassFile,
    local_path: &Path,
    remote_path: &str,
) -> Result<(), String> {
    let expected_sha = local_sha256(local_path).await?;
    let gz_out = Command::new("gzip")
        .args(["-c", "-1"])
        .arg(local_path)
        .output()
        .await
        .map_err(|e| format!("本地 gzip 压缩失败: {e}"))?;
    if !gz_out.status.success() {
        return Err(format!("压缩 {} 失败", local_path.display()));
    }
    let q_remote = shell_quote(remote_path);
    let remote_cmd = format!(
        "mkdir -p \"$(dirname {q_remote})\" && gzip -dc > {q_remote} && chmod 755 {q_remote}"
    );
    ssh_put_bytes(Some(rt), h, known_hosts, askpass, &remote_cmd, &gz_out.stdout).await?;

    let remote_sha = ssh_capture(
        h,
        known_hosts,
        askpass,
        &format!("sha256sum {q_remote} | awk '{{print $1}}'"),
    )
    .await?;
    if !expected_sha.is_empty() && remote_sha != expected_sha {
        return Err(format!(
            "远端上传 SHA-256 不一致 ({remote_path}): 本地 {expected_sha} != 远端 {remote_sha}"
        ));
    }
    Ok(())
}
