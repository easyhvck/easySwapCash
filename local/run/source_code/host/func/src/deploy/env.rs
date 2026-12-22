use crate::deploy::config::{is_safe_remote_path, DeployConfig, HostEntry};
use crate::deploy::ssh::{
    ensure_known_host, run_ssh_init_logged, shell_quote, ssh_capture, ssh_put_text, AskpassFile,
};
use crate::deploy::DeployRuntime;
use easyswapcash_local_shared::{EnvCheckItem, HostEnvStatusResp};
use std::collections::BTreeMap;

/// 单次 SSH 探测 Linux 发布机运行环境（无需 Nginx / 无需域名）
pub async fn check_host_env(rt: &DeployRuntime) -> HostEnvStatusResp {
    let cfg = match DeployConfig::load(&rt.secrets_dir).await {
        Ok(c) => c,
        Err(e) => {
            return HostEnvStatusResp {
                ready: None,
                error: Some(e),
                checks: Vec::new(),
            };
        }
    };
    let dh = cfg.deploy_host.as_ssh_host();
    if dh.host.trim().is_empty() || dh.username.trim().is_empty() {
        return HostEnvStatusResp {
            ready: None,
            error: Some("未配置 Linux 发布服务器".into()),
            checks: Vec::new(),
        };
    }
    let kh = match ensure_known_host(&rt.secrets_dir, &dh).await {
        Ok(k) => k,
        Err(e) => {
            return HostEnvStatusResp {
                ready: None,
                error: Some(e),
                checks: Vec::new(),
            };
        }
    };
    let askpass = match AskpassFile::create(&dh.password).await {
        Ok(a) => a,
        Err(e) => {
            return HostEnvStatusResp {
                ready: None,
                error: Some(e),
                checks: Vec::new(),
            };
        }
    };

    let rdir = cfg.deploy_host.effective_remote_dir();
    let svc = cfg.deploy_host.effective_service_name();
    let q_rdir = shell_quote(&rdir);
    let q_svc = shell_quote(&svc);

    let probe = format!(
        "printf 'init=%s\\nbwrap=%s\\nbwrap_ok=%s\\nsystemd=%s\\nsvc_active=%s\\nmonerod=%s\\nwallet_rpc=%s\\narch=%s\\nmem=%s\\ndisk=%s\\n' \
\"$(test -f {q_rdir}/run/state/init_done && echo 1 || echo 0)\" \
\"$(command -v bwrap >/dev/null 2>&1 && echo 1 || echo 0)\" \
\"$(bwrap --ro-bind / / --unshare-all /bin/true >/dev/null 2>&1 && echo 1 || echo 0)\" \
\"$(test -d /run/systemd/system && echo 1 || echo 0)\" \
\"$(systemctl is-active --quiet {q_svc} 2>/dev/null && echo 1 || echo 0)\" \
\"$(systemctl is-active --quiet monerod 2>/dev/null && echo 1 || echo 0)\" \
\"$(test -x /root/monero/monero-wallet-rpc && echo 1 || (command -v monero-wallet-rpc >/dev/null 2>&1 && echo 1 || echo 0))\" \
\"$(uname -m 2>/dev/null || echo unknown)\" \
\"$(free -m 2>/dev/null | awk '/^Mem:/{{print $2}}' || echo 0)\" \
\"$(df -BG / 2>/dev/null | awk 'NR==2{{gsub(/G/,\"\",$4); print $4}}' || echo 0)\""
    );

    let res = ssh_capture(&dh, &kh, &askpass, &probe).await;
    askpass.cleanup().await;

    match res {
        Ok(out) => {
            let mut kv = BTreeMap::<String, String>::new();
            for line in out.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    kv.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
            let flag = |k: &str| kv.get(k).is_some_and(|v| v == "1");
            let init_ok = flag("init");
            let bwrap_ok = flag("bwrap") && flag("bwrap_ok");
            let systemd_ok = flag("systemd");
            let svc_active = flag("svc_active");
            let monerod_ok = flag("monerod");
            let wallet_rpc_ok = flag("wallet_rpc");
            let arch = kv.get("arch").cloned().unwrap_or_else(|| "unknown".into());
            let arch_ok = matches!(arch.as_str(), "x86_64" | "amd64" | "aarch64" | "arm64");
            let mem_mb: u64 = kv.get("mem").and_then(|s| s.parse().ok()).unwrap_or(0);
            let disk_gb: u64 = kv.get("disk").and_then(|s| s.parse().ok()).unwrap_or(0);

            let checks = vec![
                EnvCheckItem {
                    name: "环境初始化".into(),
                    ok: init_ok,
                    info: if init_ok {
                        "已执行 init_env.sh".into()
                    } else {
                        "未初始化".into()
                    },
                },
                EnvCheckItem {
                    name: "bubblewrap 强沙箱".into(),
                    ok: bwrap_ok,
                    info: if bwrap_ok {
                        "--unshare-all 测试通过".into()
                    } else if flag("bwrap") {
                        "已安装但 --unshare-all 不可用".into()
                    } else {
                        "未安装".into()
                    },
                },
                EnvCheckItem {
                    name: "systemd 托管".into(),
                    ok: systemd_ok,
                    info: if !systemd_ok {
                        "未检测到 systemd".into()
                    } else if svc_active {
                        format!("{svc} 运行中")
                    } else {
                        format!("{svc} 未运行")
                    },
                },
                EnvCheckItem {
                    name: "Monero 节点 (monerod)".into(),
                    ok: monerod_ok,
                    info: if monerod_ok {
                        "monerod.service 运行中 (127.0.0.1:18081)".into()
                    } else {
                        "monerod 未运行".into()
                    },
                },
                EnvCheckItem {
                    name: "Monero Wallet RPC".into(),
                    ok: wallet_rpc_ok,
                    info: if wallet_rpc_ok {
                        "已安装可执行文件".into()
                    } else {
                        "未检测到 monero-wallet-rpc".into()
                    },
                },
                EnvCheckItem {
                    name: "CPU 架构".into(),
                    ok: arch_ok,
                    info: arch,
                },
                EnvCheckItem {
                    name: "内存".into(),
                    ok: mem_mb >= 512,
                    info: format!("{mem_mb} MB"),
                },
                EnvCheckItem {
                    name: "磁盘可用".into(),
                    ok: disk_gb >= 2,
                    info: format!("{disk_gb} GB"),
                },
            ];
            let ready = init_ok && bwrap_ok && systemd_ok;
            HostEnvStatusResp {
                ready: Some(ready),
                error: None,
                checks,
            }
        }
        Err(e) => HostEnvStatusResp {
            ready: None,
            error: Some(e),
            checks: Vec::new(),
        },
    }
}

/// 异步触发发布机初始化（上传并执行 remote/run/init_env.sh）
pub async fn spawn_init_host(rt: DeployRuntime) -> Result<(), (u16, String)> {
    let cfg = DeployConfig::load(&rt.secrets_dir)
        .await
        .map_err(|e| (500, e))?;
    let dh = cfg.deploy_host.as_ssh_host();
    if dh.host.trim().is_empty() || dh.username.trim().is_empty() {
        return Err((400, "请先在「主机配置」中配置 Linux 发布服务器".into()));
    }
    let rdir = cfg.deploy_host.effective_remote_dir();
    if !is_safe_remote_path(&rdir) {
        return Err((400, format!("发布目录不合法: {rdir}")));
    }
    if !rt.try_begin_init().await {
        return Err((409, "发布机环境初始化正在执行中".into()));
    }
    tokio::spawn(async move {
        let res = exec_init_host(&rt, &dh, &rdir).await;
        match res {
            Ok(0) => {
                rt.init_log_append("✓ 发布主机环境初始化完成").await;
                rt.db
                    .record_audit("DEPLOY_HOST_INIT_OK", &format!("host={}", dh.host))
                    .await;
                rt.set_init_status("done").await;
            }
            Ok(rc) => {
                rt.init_log_append(&format!("✗ 初始化脚本退出码: {rc}"))
                    .await;
                rt.set_init_status("error").await;
            }
            Err(e) => {
                rt.init_log_append(&format!("✗ 初始化失败: {e}")).await;
                rt.set_init_status("error").await;
            }
        }
    });
    Ok(())
}

async fn exec_init_host(
    rt: &DeployRuntime,
    dh: &HostEntry,
    rdir: &str,
) -> Result<i32, String> {
    let script = tokio::fs::read(rt.project_root.join("remote/run/init_env.sh"))
        .await
        .map_err(|e| format!("读取 remote/run/init_env.sh 失败: {e}"))?;
    rt.init_log_append(&format!("连接 Linux 发布主机 {}:{} ...", dh.host, dh.port))
        .await;
    let kh = ensure_known_host(&rt.secrets_dir, dh).await?;
    let askpass = AskpassFile::create(&dh.password).await?;
    let put_res = ssh_put_text(
        dh,
        &kh,
        &askpass,
        "/tmp/easyswapcash_init.sh",
        &script,
        "755",
    )
    .await;
    if let Err(e) = put_res {
        askpass.cleanup().await;
        return Err(e);
    }
    rt.init_log_append("✓ init_env.sh 已上传，开始执行（无需 Nginx / 域名，绝不覆盖已有数据）")
        .await;
    let cmd = format!(
        "export DEBIAN_FRONTEND=noninteractive; bash /tmp/easyswapcash_init.sh --root {} && rm -f /tmp/easyswapcash_init.sh",
        shell_quote(rdir)
    );
    let rc = run_ssh_init_logged(rt, dh, &kh, &askpass, &cmd).await;
    askpass.cleanup().await;
    rc
}
