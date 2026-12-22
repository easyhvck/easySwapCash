use crate::api::{api_get_data, api_post_data, api_post_empty, format_duration};
use crate::state::AppState;
use dioxus::prelude::*;
use easyswapcash_local_shared::{NodePoolSnapshot, ServerIpData, SwitchNodeReq};

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeSubTab {
    Monitor,
    Analysis,
}

fn fmt_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "-".to_string();
    }
    let gb = (bytes as f64) / (1024.0 * 1024.0 * 1024.0);
    if gb >= 1.0 {
        format!("{gb:.2} GB")
    } else {
        let mb = (bytes as f64) / (1024.0 * 1024.0);
        format!("{mb:.1} MB")
    }
}

#[component]
pub fn NodePoolView(state: AppState) -> Element {
    let mut sub_tab = use_signal(|| NodeSubTab::Monitor);
    let mut probing = use_signal(|| false);

    let ns = (state.node_status)();
    let sync_info = (state.node_sync_info)();
    let pool = (state.node_pool)();
    let ip_now = (state.server_ip)();

    rsx! {
        div { class: "sub-tabs",
            button {
                class: if sub_tab() == NodeSubTab::Monitor { "btn sm primary" } else { "btn sm" },
                r#type: "button",
                onclick: move |_| sub_tab.set(NodeSubTab::Monitor),
                {state.tr("节点池与实时同步监控", "Node Pool & Live Sync Monitor")}
            }
            button {
                class: if sub_tab() == NodeSubTab::Analysis { "btn sm primary" } else { "btn sm" },
                r#type: "button",
                onclick: move |_| sub_tab.set(NodeSubTab::Analysis),
                {state.tr("节点方案深度分析（本地剪枝 vs 远端无Web节点 vs 公共节点）", "Node Solution Deep Analysis")}
            }
        }

        if sub_tab() == NodeSubTab::Monitor {
            div { class: "card",
                div { class: "card-header",
                    h3 { {state.tr("当前活跃 Monero 节点监控", "Active Monero Node Monitor")} }
                    div { class: "actions-cell",
                        button {
                            class: "btn sm",
                            r#type: "button",
                            onclick: move |_| {
                                spawn(async move {
                                    state.refresh_node().await;
                                    state.set_notice("info", state.tr("节点状态与 sync_info 已刷新", "Node status & sync_info refreshed"));
                                });
                            },
                            {state.tr("刷新状态", "Refresh")}
                        }
                        button {
                            class: "btn sm primary",
                            r#type: "button",
                            disabled: probing(),
                            onclick: move |_| {
                                probing.set(true);
                                spawn(async move {
                                    match api_post_empty::<NodePoolSnapshot>("/api/node/pool/probe").await {
                                        Ok(_) => {
                                            state.refresh_node().await;
                                            state.set_notice("info", state.tr("节点池探测完成，已自动择优并同步至 wallet-rpc", "Node pool probed & switched"));
                                        }
                                        Err(e) => state.set_notice("error", e),
                                    }
                                    probing.set(false);
                                });
                            },
                            if probing() {
                                {state.tr("探测中...", "Probing...")}
                            } else {
                                {state.tr("探测全部候选节点", "Probe All Nodes")}
                            }
                        }
                        button {
                            class: "btn sm",
                            r#type: "button",
                            onclick: move |_| {
                                spawn(async move {
                                    match api_get_data::<ServerIpData>("/api/node/server-ip").await {
                                        Ok(d) => {
                                            let msg = format!("Egress IP: {}", d.ip);
                                            state.server_ip.set(Some(d));
                                            state.set_notice("info", msg);
                                        }
                                        Err(e) => state.set_notice("error", e),
                                    }
                                });
                            },
                            {state.tr("检测宿主机出口 IP", "Check Egress IP")}
                        }
                    }
                }

                if let Some(ref s) = ns {
                    div { class: "badge-row mb-sm",
                        span {
                            class: if s.online && s.synchronized { "badge ok" } else if s.online { "badge warn" } else { "badge danger" },
                            "{s.status_text}"
                        }
                        if s.stalled {
                            span { class: "badge danger", {state.tr("同步停滞告警（>30 分钟无进展）", "Sync Stalled (>30m)")} }
                        }
                        span { class: "badge", {format!("{}: {}", state.tr("网络", "Net"), s.nettype)} }
                        if !s.version.is_empty() {
                            span { class: "badge", "v{s.version}" }
                        }
                        span { class: "badge mono",
                            if let Some(ref ip) = ip_now {
                                {format!("Egress IP: {}", ip.ip)}
                            } else {
                                {state.tr("出口 IP: 尚未探测", "Egress IP: Not checked")}
                            }
                        }
                    }

                    progress {
                        class: "sync-progress",
                        value: "{s.progress:.1}",
                        max: "100",
                        "{s.progress:.1}%"
                    }

                    div { class: "metrics-grid",
                        div { class: "metric-box",
                            div { class: "metric-label", {state.tr("区块高度 / 目标", "Height / Target")} }
                            div { class: "metric-val mono", "{s.height} / {s.target_height}" }
                        }
                        div { class: "metric-box",
                            div { class: "metric-label", {state.tr("P2P 连接节点数", "P2P Peers")} }
                            div { class: "metric-val", "{s.peers}" }
                        }
                        div { class: "metric-box",
                            div { class: "metric-label", {state.tr("全网难度", "Difficulty")} }
                            div { class: "metric-val mono", "{s.difficulty}" }
                        }
                        div { class: "metric-box",
                            div { class: "metric-label", {state.tr("链上交易 / 交易池", "TX Count / Pool")} }
                            div { class: "metric-val mono", "{s.tx_count} / {s.tx_pool_size}" }
                        }
                        div { class: "metric-box",
                            div { class: "metric-label", {state.tr("区块库体积", "DB Size")} }
                            div { class: "metric-val", "{fmt_bytes(s.database_size)}" }
                        }
                        div { class: "metric-box",
                            div { class: "metric-label", {state.tr("磁盘剩余空间", "Free Space")} }
                            div { class: "metric-val", "{fmt_bytes(s.free_space)}" }
                        }
                        div { class: "metric-box",
                            div { class: "metric-label", {state.tr("节点运行时长", "Uptime")} }
                            div { class: "metric-val", "{format_duration(s.uptime)}" }
                        }
                        div { class: "metric-box",
                            div { class: "metric-label", {state.tr("活跃节点地址", "Active Daemon")} }
                            div { class: "metric-val mono", "{s.active_node_url}" }
                        }
                    }
                } else {
                    p { class: "muted", {state.tr("正在获取节点状态...", "Loading node status...")} }
                }
            }

            div { class: "card",
                h3 { {state.tr("候选节点池（本地回环直连 + 自建远端无Web节点 + 公共白名单 HTTPS）", "Candidate Node Pool (Local + Self-Hosted Remote + Whitelisted HTTPS)")} }
                if let Some(ref p) = pool {
                    div { class: "table-wrap",
                        table { class: "table",
                            thead {
                                tr {
                                    th { {state.tr("名称", "Name")} }
                                    th { {state.tr("地址", "URL")} }
                                    th { {state.tr("状态", "Status")} }
                                    th { {state.tr("高度", "Height")} }
                                    th { {state.tr("延迟", "Latency")} }
                                    th { {state.tr("版本 / 网络", "Version / Net")} }
                                    th { {state.tr("操作", "Action")} }
                                }
                            }
                            tbody {
                                for n in p.nodes.iter() {
                                    tr { key: "{n.index}",
                                        td {
                                            "{n.name} "
                                            if n.index == p.active_index {
                                                span { class: "badge ok", {state.tr("当前活跃", "Active")} }
                                            }
                                        }
                                        td { class: "mono", "{n.url}" }
                                        td {
                                            if n.online {
                                                span { class: "badge ok", {state.tr("在线", "Online")} }
                                            } else {
                                                span { class: "badge danger", {n.error.as_deref().unwrap_or("Offline")} }
                                            }
                                        }
                                        td { class: "mono", "{n.height}" }
                                        td { "{n.latency_ms} ms" }
                                        td { class: "muted", {format!("{} / {}", n.version.as_deref().unwrap_or("-"), n.nettype)} }
                                        td {
                                            button {
                                                class: "btn sm",
                                                r#type: "button",
                                                disabled: n.index == p.active_index,
                                                onclick: {
                                                    let idx = n.index;
                                                    move |_| {
                                                        spawn(async move {
                                                            match api_post_data::<SwitchNodeReq, NodePoolSnapshot>(
                                                                "/api/node/pool/switch",
                                                                &SwitchNodeReq { index: idx },
                                                            )
                                                            .await
                                                            {
                                                                Ok(_) => {
                                                                    state.refresh_node().await;
                                                                    state.set_notice("info", state.tr("已切换活跃节点并即时同步所有 wallet-rpc worker", "Switched active node & updated wallet-rpc workers"));
                                                                }
                                                                Err(e) => state.set_notice("error", e),
                                                            }
                                                        });
                                                    }
                                                },
                                                {state.tr("设为活跃", "Activate")}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref si) = sync_info {
                div { class: "grid-2",
                    div { class: "card",
                        h3 { {format!("{} ({})", state.tr("P2P 连接详情", "P2P Peers"), si.peers.len())} }
                        div { class: "table-wrap",
                            table { class: "table",
                                thead {
                                    tr {
                                        th { {state.tr("对端地址", "Peer Address")} }
                                        th { {state.tr("方向", "Dir")} }
                                        th { {state.tr("高度", "Height")} }
                                        th { {state.tr("状态", "State")} }
                                    }
                                }
                                tbody {
                                    if si.peers.is_empty() {
                                        tr {
                                            td { colspan: "4", class: "empty-cell", {state.tr("暂无 P2P 对端数据（仅本地/自建完整 RPC 开放 sync_info）", "No P2P peer data")} }
                                        }
                                    } else {
                                        for peer in si.peers.iter().take(20) {
                                            tr {
                                                td { class: "mono", "{peer.address}" }
                                                td { if peer.incoming { "IN" } else { "OUT" } }
                                                td { class: "mono", "{peer.height}" }
                                                td { "{peer.state}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "card",
                        h3 { {format!("{} ({})", state.tr("区块下载任务队列", "Download Spans"), si.spans.len())} }
                        div { class: "table-wrap",
                            table { class: "table",
                                thead {
                                    tr {
                                        th { {state.tr("起始高度", "Start Height")} }
                                        th { {state.tr("块数", "Blocks")} }
                                        th { "B/s" }
                                        th { {state.tr("来源对端", "Remote Peer")} }
                                    }
                                }
                                tbody {
                                    if si.spans.is_empty() {
                                        tr {
                                            td { colspan: "4", class: "empty-cell", {state.tr("当前无同步中的区块段（已同步或节点离线）", "No active sync spans")} }
                                        }
                                    } else {
                                        for sp in si.spans.iter().take(20) {
                                            tr {
                                                td { class: "mono", "{sp.start_block_height}" }
                                                td { "{sp.nblocks}" }
                                                td { "{sp.speed}" }
                                                td { class: "mono", "{sp.remote_address}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            NodeAnalysisContent { state }
        }
    }
}

#[component]
fn NodeAnalysisContent(state: AppState) -> Element {
    rsx! {
        div { class: "card",
            h3 { {state.tr("1. 架构分工：本机唯一 Web 控制台 + 远端无 Web 纯功能节点", "1. Topology: Local-Only Web Console + Headless Remote Node")} }
            p { class: "muted",
                {state.tr(
                    "本系统的 Web 控制台、主密码保险库（Argon2id + AES-256-GCM）、本地数据库与助记词密钥文件全部严格限定在本机 local/ 四区硬隔离环境中。远端服务器（remote/node_setup.sh）仅作为无 Web、无前端的纯功能 Monero 剪枝节点运行，通过 SSH 隧道（ssh -N -L 18081:127.0.0.1:18081）或 TLS/白名单供本机接入，彻底消除公网暴露控制面的风险。",
                    "The Web console, master vault, database, and wallet keys stay strictly on the local four-zone host (`local/`). Remote Linux servers (`remote/node_setup.sh`) run ONLY a headless pruned `monerod` daemon with zero Web/UI exposure, accessed via SSH tunnel (`ssh -N -L 18081:127.0.0.1:18081`) or whitelisted TLS.",
                )}
            }
        }

        div { class: "card",
            h3 { {state.tr("2. 本地剪枝节点 vs 自建远端纯节点 vs 第三方公共节点对比", "2. Local Pruned vs Self-Hosted Headless Remote vs Public Remote Nodes")} }
            div { class: "table-wrap",
                table { class: "table",
                    thead {
                        tr {
                            th { {state.tr("对比维度", "Dimension")} }
                            th { {state.tr("本地剪枝节点（最优隐私）", "Local Pruned (Best Privacy)")} }
                            th { {state.tr("自建远端纯节点 + SSH 隧道（推荐平衡）", "Self-Hosted Remote + SSH Tunnel")} }
                            th { {state.tr("第三方公共节点（仅应急降级）", "Public Remote (Fallback Only)")} }
                        }
                    }
                    tbody {
                        tr {
                            td { {state.tr("隐私等级", "Privacy")} }
                            td { span { class: "badge ok", {state.tr("最高（查询与广播不离本机）", "Highest (stays on localhost)")} } }
                            td { span { class: "badge ok", {state.tr("高（节点归己所有，SSH 加密传输）", "High (self-owned + SSH encrypted)")} } }
                            td { span { class: "badge warn", {state.tr("中低（运营者可见 IP 与广播时间）", "Low-Med (operator sees IP & timing)")} } }
                        }
                        tr {
                            td { {state.tr("本机磁盘占用", "Local Disk")} }
                            td { "70-95 GB (pruned) / 220+ GB (full)" }
                            td { {state.tr("0 GB（账本在远端服务器）", "0 GB (chain lives on remote VPS)")} }
                            td { "0 GB" }
                        }
                        tr {
                            td { {state.tr("扫描速度", "Scan Speed")} }
                            td { {state.tr("极快（127.0.0.1 无 RTT）", "Fastest (loopback)")} }
                            td { {state.tr("快（无公共限流，稳定高吞吐）", "Fast (dedicated, no rate limits)")} }
                            td { {state.tr("慢且易限流/超时", "Slow, frequently throttled")} }
                        }
                        tr {
                            td { {state.tr("密钥存放位置", "Key Custody")} }
                            td { {state.tr("仅在本机外置加密目录", "Local external secrets dir only")} }
                            td { {state.tr("仅在本机外置加密目录（远端零密钥）", "Local only (zero keys on remote)")} }
                            td { {state.tr("仅在本机外置加密目录", "Local only")} }
                        }
                    }
                }
            }
        }

        div { class: "grid-2",
            div { class: "card",
                h3 { {state.tr("3. 为何 Monero 钱包必须逐块扫描？", "3. Why Monero Wallets Must Scan Blocks")} }
                p { class: "muted",
                    {state.tr(
                        "由于隐身地址（Stealth Address）与 RingCT 加密，区块链账本中不存在「按地址查余额」的索引。wallet-rpc 必须使用你的私有查看密钥（Private View Key）逐块拉取交易输出并做椭圆曲线校验，才能解密出属于你的入账与金额。因此记录准确的 Restore Height（恢复高度）可将重扫时间从数小时缩短到数十秒。",
                        "Because of Stealth Addresses and RingCT, Monero has no address-balance index. `wallet-rpc` downloads outputs block-by-block and checks them locally with your Private View Key. Recording an accurate Restore Height reduces rescans from hours to seconds.",
                    )}
                }
            }
            div { class: "card",
                h3 { {state.tr("4. 剪枝节点（--prune-blockchain）的安全性", "4. Pruned Node Security")} }
                p { class: "muted",
                    {state.tr(
                        "剪枝节点仍完整验证创世块以来的全部共识规则与 RingCT 证明，仅在验证完成后丢弃 7/8 历史见证数据，将磁盘占用从 220+ GB 压缩至 ~75-90 GB，安全保证与未剪枝全节点完全等价。",
                        "Pruned nodes still verify 100% of consensus rules and RingCT proofs from genesis, then discard 7/8 of historical prunable witness data—cutting disk usage from 220+ GB to ~75-90 GB with identical security.",
                    )}
                }
            }
            div { class: "card",
                h3 { {state.tr("5. 硬件规格与带宽估算", "5. Hardware & Bandwidth Guidelines")} }
                ul { class: "sop-list",
                    li { {state.tr("CPU：2-4 核（支持 AES-NI / SHA-NI 可显著加速区块校验与钱包扫描）。", "CPU: 2-4 cores (AES-NI / SHA-NI speeds up verification & wallet scanning).")} }
                    li { {state.tr("内存：最低 2 GB，推荐 4 GB+（避免同步高峰期 LMDB 换页抖动）。", "RAM: 2 GB min, 4 GB+ recommended for smooth LMDB syncing.")} }
                    li { {state.tr("存储：120 GB+ NVMe SSD（强烈避免 HDD 机械盘，随机 I/O 会导致同步耗时暴增）。", "Storage: 120 GB+ NVMe SSD (avoid HDD; random I/O stalls sync).")} }
                }
            }
            div { class: "card",
                h3 { {state.tr("6. 远端无 Web 纯节点一键部署与 SSH 隧道命令", "6. Headless Remote Node Setup & SSH Tunnel")} }
                pre { class: "log-pre",
                    "# On remote Linux server (headless monerod only, NO Web):\n"
                    "sudo bash remote/node_setup.sh --prune --rpc-bind-ip 127.0.0.1 --rpc-port 18081\n\n"
                    "# On local machine (tunnel remote monerod to localhost:18081):\n"
                    "ssh -N -L 18081:127.0.0.1:18081 user@your-remote-server\n"
                }
            }
            div { class: "card",
                h3 { {state.tr("7. 多节点自动故障切换与并发隔离", "7. Multi-Node Failover & Concurrency")} }
                p { class: "muted",
                    {state.tr(
                        "宿主机节点池自动探测本地节点与白名单远端节点的延迟与同步高度；切换活跃节点时，系统会实时向全部 wallet-rpc Worker 发送 set_daemon 指令，无需重启即可完成无感切换。",
                        "The host node pool probes latency and sync height across local and whitelisted remote nodes. Switching nodes broadcasts `set_daemon` to all live `wallet-rpc` workers immediately.",
                    )}
                }
            }
            div { class: "card",
                h3 { {state.tr("8. 常见同步停滞与扫描故障排查", "8. Troubleshooting Stalls & Scan Timeouts")} }
                ul { class: "sop-list",
                    li { {state.tr("若节点停滞超过 30 分钟：检查磁盘剩余空间、P2P 入出站连接数，或在节点池临时切换至已同步节点。", "If stalled >30m: verify disk space, P2P peer count, or switch to a synced node.")} }
                    li { {state.tr("若 wallet-rpc 卡在单个任务：在「任务中心」查看对应 Worker 日志并点击「重启 / 重连」。", "If wallet-rpc hangs: inspect worker logs in Task Center and click Restart / Reconnect.")} }
                    li { {state.tr("若余额未更新：确认交易已过 10 区块解锁期，必要时在交易区指定准确 Restore Height 执行重扫。", "If balance lags: wait for 10-block unlock or trigger Rescan with an accurate Restore Height.")} }
                }
            }
        }
    }
}
