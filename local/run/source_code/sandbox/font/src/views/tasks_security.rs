use crate::api::{
    api_delete_data, api_post_data, api_post_empty, copy_to_clipboard, format_duration,
};
use crate::state::{AppState, Tab};
use dioxus::prelude::*;
use easyswapcash_local_shared::{
    AddEgressDomainReq, CancelTaskData, DeleteEgressData, EgressDomainItem, WalletRpcRestartData,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize)]
struct RpcFailureDiag {
    method: Option<String>,
    http_status: Option<u64>,
    elapsed_ms: Option<u64>,
    error: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct StructuredDiag {
    job_id: Option<String>,
    worker: Option<u64>,
    rpc_failure: Option<RpcFailureDiag>,
}

#[derive(Debug, Serialize)]
struct ErrorLogDump<'a> {
    id: &'a str,
    level: &'a str,
    source: &'a str,
    message: &'a str,
    detail: &'a str,
    created_at: &'a str,
}

fn format_structured_diag(raw: &str) -> Vec<(String, String)> {
    let Ok(diag) = serde_json::from_str::<StructuredDiag>(raw) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    if let Some(jid) = diag.job_id {
        rows.push(("Job ID".to_string(), jid));
    }
    if let Some(w) = diag.worker {
        rows.push(("Worker".to_string(), format!("#{w}")));
    }
    if let Some(rpc) = diag.rpc_failure {
        if let Some(m) = rpc.method {
            rows.push(("RPC Method".to_string(), m));
        }
        if let Some(st) = rpc.http_status {
            rows.push(("HTTP Status".to_string(), st.to_string()));
        }
        if let Some(ms) = rpc.elapsed_ms {
            rows.push(("Elapsed".to_string(), format!("{ms} ms")));
        }
        if let Some(err) = rpc.error {
            rows.push(("RPC Error".to_string(), err));
        }
    }
    rows
}

#[component]
pub fn TaskCenterView(state: AppState) -> Element {
    let tasks = (state.tasks)();
    let rpc = (state.wallet_rpc)();
    let running = tasks.iter().filter(|t| t.status == "running").count();
    let queued = tasks.iter().filter(|t| t.status == "queued").count();
    let done = tasks.iter().filter(|t| t.status == "done").count();
    let failed = tasks
        .iter()
        .filter(|t| matches!(t.status.as_str(), "error" | "failed"))
        .count();

    let trade_ids: Vec<String> = (state.trade_projects)()
        .into_iter()
        .map(|p| p.id)
        .collect();

    rsx! {
        div { class: "card",
            div { class: "card-header",
                h3 { {state.tr("Wallet-RPC Worker 进程池监控", "Wallet-RPC Worker Pool Monitor")} }
                button {
                    class: "btn sm",
                    r#type: "button",
                    onclick: move |_| {
                        spawn(async move {
                            state.refresh_tasks().await;
                            state.set_notice(
                                "info",
                                state.tr("任务队列与 Worker 状态已刷新", "Task queue and worker status refreshed"),
                            );
                        });
                    },
                    {state.tr("刷新监控", "Refresh")}
                }
            }

            if let Some(ref info) = rpc {
                div { class: "badge-row mb-sm",
                    span {
                        class: if info.binary_found { "badge ok" } else { "badge warn" },
                        if info.binary_found {
                            {state.tr("模式：宿主托管进程池", "Mode: Managed Local Pool")}
                        } else {
                            {state.tr("模式：外部回环 wallet-rpc（未检测到本机二进制）", "Mode: External Loopback wallet-rpc")}
                        }
                    }
                    if let Some(ref nd) = info.node {
                        span {
                            class: if nd.online { "badge ok" } else { "badge danger" },
                            if nd.online {
                                "Daemon: {nd.name} (#{nd.height})"
                            } else {
                                "Daemon Offline: {nd.name} ({nd.url})"
                            }
                        }
                    }
                }
                div { class: "wallet-grid",
                    for w in info.workers.iter() {
                        div { class: "wallet-card", key: "{w.index}",
                            div { class: "card-header",
                                strong { "Worker #{w.index}" }
                                span {
                                    class: if w.busy { "badge warn" } else { "badge ok" },
                                    if w.busy {
                                        {state.tr("忙碌", "Busy")}
                                    } else {
                                        {state.tr("空闲", "Idle")}
                                    }
                                }
                            }
                            div { class: "stat-list muted",
                                div { "RPC: {w.url}" }
                                div { {format!("Managed: {} · PID: {}", if w.managed { "yes" } else { "external" }, w.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into()))} }
                                div { {format!("{}: {}", state.tr("当前钱包", "Wallet"), w.open_wallet_label.as_deref().or(w.open_wallet.as_deref()).unwrap_or("-"))} }
                                div { {format!("{}: {} ({}s)", state.tr("当前调用", "Call"), w.current_call.as_deref().unwrap_or("idle"), w.call_secs)} }
                                div { {format!("{}: {} · {}: {}", state.tr("重启", "Restarts"), w.restarts, state.tr("运行", "Uptime"), format_duration(w.uptime_secs))} }
                            }
                            div { class: "actions-cell",
                                button {
                                    class: "btn sm",
                                    r#type: "button",
                                    onclick: {
                                        let idx = w.index;
                                        move |_| {
                                            spawn(async move {
                                                match api_post_empty::<WalletRpcRestartData>(&format!("/api/wallet-rpc/{idx}/restart")).await {
                                                    Ok(_) => {
                                                        state.refresh_tasks().await;
                                                        state.set_notice("info", format!("Worker #{idx} restarted"));
                                                    }
                                                    Err(e) => state.set_notice("error", e),
                                                }
                                            });
                                        }
                                    },
                                    {state.tr("重启 / 重连", "Restart / Reconnect")}
                                }
                            }
                            if !w.log_tail.is_empty() {
                                details { class: "fold",
                                    summary { {format!("{} ({})", state.tr("查看最近日志", "Recent Logs"), w.log_tail.len())} }
                                    pre { class: "log-pre", {w.log_tail.join("\n")} }
                                }
                            }
                        }
                    }
                }
            } else {
                p { class: "muted", {state.tr("正在加载 Wallet-RPC Worker 状态...", "Loading Wallet-RPC workers...")} }
            }
        }

        div { class: "card",
            div { class: "card-header",
                h3 { {state.tr("后台钱包任务队列", "Background Wallet Task Queue")} }
                div { class: "badge-row",
                    span { class: "badge warn", {format!("{}: {running}", state.tr("运行中", "Running"))} }
                    span { class: "badge", {format!("{}: {queued}", state.tr("排队中", "Queued"))} }
                    span { class: "badge ok", {format!("{}: {done}", state.tr("已完成", "Done"))} }
                    span { class: "badge danger", {format!("{}: {failed}", state.tr("失败", "Error"))} }
                }
            }
            div { class: "table-wrap",
                table { class: "table",
                    thead {
                        tr {
                            th { {state.tr("任务 / 所属项目", "Task / Project")} }
                            th { "Worker" }
                            th { {state.tr("状态", "Status")} }
                            th { {state.tr("进度 / 说明", "Progress / Message")} }
                            th { {state.tr("时间", "Created")} }
                            th { {state.tr("操作", "Action")} }
                        }
                    }
                    tbody {
                        if tasks.is_empty() {
                            tr {
                                td { colspan: "6", class: "empty-cell", {state.tr("暂无后台任务记录", "No background tasks yet")} }
                            }
                        } else {
                            for t in tasks.iter() {
                                tr { key: "{t.id}",
                                    td {
                                        div { strong { "{t.title}" } }
                                        div { class: "badge-row mt-sm",
                                            span { class: "badge mono", "{t.kind}" }
                                            if let Some(ref pid) = t.project_id {
                                                button {
                                                    class: "btn sm",
                                                    r#type: "button",
                                                    onclick: {
                                                        let pid_c = pid.clone();
                                                        let is_trade = trade_ids.iter().any(|x| x == pid);
                                                        move |_| {
                                                            let pid_run = pid_c.clone();
                                                            if is_trade {
                                                                state.navigate(Tab::TradeZone);
                                                                spawn(async move { state.load_trade_project(pid_run).await; });
                                                            } else {
                                                                state.navigate(Tab::SwapProjects);
                                                                spawn(async move { state.load_project(pid_run).await; });
                                                            }
                                                        }
                                                    },
                                                    {t.project_name.as_deref().unwrap_or(pid.as_str())}
                                                }
                                            }
                                        }
                                        if !t.logs.is_empty() {
                                            details { class: "fold",
                                                summary { {format!("{} ({})", state.tr("执行日志", "Logs"), t.logs.len())} }
                                                pre { class: "log-pre",
                                                    for l in t.logs.iter() {
                                                        "[{l.at}] [{l.level}] {l.msg}\n"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    td { {t.worker.map(|i| format!("#{i}")).unwrap_or_else(|| "-".into())} }
                                    td {
                                        span {
                                            class: match t.status.as_str() {
                                                "done" => "badge ok",
                                                "running" | "queued" => "badge warn",
                                                "error" | "failed" => "badge danger",
                                                _ => "badge",
                                            },
                                            "{t.status}"
                                        }
                                    }
                                    td {
                                        if let Some(pct) = t.progress {
                                            div { "{pct:.1}% · {t.message}" }
                                            progress { class: "progress-bar-inline", value: "{pct}", max: "100" }
                                        } else {
                                            div { "{t.message}" }
                                        }
                                        if let Some(eta) = t.eta_secs {
                                            div { class: "muted", {format!("ETA: {}", format_duration(eta))} }
                                        }
                                    }
                                    td { class: "muted", "{t.created_at}" }
                                    td {
                                        if t.status == "queued" || t.status == "running" {
                                            button {
                                                class: "btn sm danger",
                                                r#type: "button",
                                                onclick: {
                                                    let tid = t.id.clone();
                                                    move |_| {
                                                        let tid_c = tid.clone();
                                                        spawn(async move {
                                                            match api_post_empty::<CancelTaskData>(&format!("/api/tasks/{tid_c}/cancel")).await {
                                                                Ok(_) => {
                                                                    state.refresh_tasks().await;
                                                                    state.set_notice("info", state.tr("任务已取消", "Task cancelled"));
                                                                }
                                                                Err(e) => state.set_notice("error", e),
                                                            }
                                                        });
                                                    }
                                                },
                                                {state.tr("取消", "Cancel")}
                                            }
                                        } else {
                                            span { class: "muted", "-" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn SecurityLogsView(state: AppState) -> Element {
    let mut new_domain = use_signal(String::new);
    let mut new_note = use_signal(String::new);
    let mut domain_composing = use_signal(|| false);
    let mut domain_err = use_signal(|| Option::<String>::None);

    let mut log_level = use_signal(|| String::from("all"));
    let mut log_q = use_signal(String::new);
    let mut log_offset = use_signal(|| 0_i64);
    let page_size: i64 = 30;

    let domains = (state.egress_domains)();
    let logs = (state.logs)();
    let audits = (state.audit_events)();

    rsx! {
        div { class: "card",
            div { class: "card-header",
                h3 { {state.tr("受控出站域名白名单（HTTPS + DNS Pinning + 私网拦截 + 禁 3xx）", "Controlled Egress Domain Whitelist (HTTPS + DNS Pinning + No 3xx)")} }
                button {
                    class: "btn sm",
                    r#type: "button",
                    onclick: move |_| {
                        spawn(async move {
                            state.refresh_security().await;
                            state.set_notice("info", state.tr("白名单与审计日志已刷新", "Whitelist & audit events refreshed"));
                        });
                    },
                    {state.tr("刷新安全状态", "Refresh")}
                }
            }
            form {
                class: "form-row mb-sm",
                onsubmit: move |e| {
                    e.prevent_default();
                    if domain_composing() {
                        return;
                    }
                    let d = new_domain().trim().to_string();
                    if d.is_empty() || !d.contains('.') {
                        domain_err.set(Some(state.tr("请输入合法的域名（如 node.example.com）", "Enter a valid domain (e.g. node.example.com)").to_string()));
                        return;
                    }
                    domain_err.set(None);
                    let note = new_note().trim().to_string();
                    spawn(async move {
                        match api_post_data::<AddEgressDomainReq, EgressDomainItem>(
                            "/api/egress/domains",
                            &AddEgressDomainReq { domain: d, note },
                        )
                        .await
                        {
                            Ok(_) => {
                                new_domain.set(String::new());
                                new_note.set(String::new());
                                state.refresh_security().await;
                                state.set_notice("info", state.tr("出站白名单域名已添加", "Egress domain added"));
                            }
                            Err(err) => state.set_notice("error", err),
                        }
                    });
                },
                div { class: "field",
                    label { r#for: "egress-domain", {state.tr("允许访问的域名", "Allowed Domain")} }
                    input {
                        id: "egress-domain",
                        value: "{new_domain()}",
                        placeholder: "node.example.com",
                        aria_invalid: if domain_err().is_some() { "true" } else { "false" },
                        oncompositionstart: move |_| domain_composing.set(true),
                        oncompositionend: move |_| domain_composing.set(false),
                        oninput: move |e| {
                            new_domain.set(e.value());
                            domain_err.set(None);
                        },
                    }
                }
                div { class: "field",
                    label { r#for: "egress-note", {state.tr("用途说明", "Purpose Note")} }
                    input {
                        id: "egress-note",
                        value: "{new_note()}",
                        placeholder: state.tr("例如 自建远程 Monero 节点", "e.g. Self-hosted remote Monero node"),
                        oninput: move |e| new_note.set(e.value()),
                    }
                }
                button { class: "btn primary", r#type: "submit", {state.tr("加入白名单", "Add Domain")} }
            }
            if let Some(err) = domain_err() {
                p { class: "field-error mb-sm", "{err}" }
            }
            div { class: "table-wrap",
                table { class: "table",
                    thead {
                        tr {
                            th { {state.tr("域名", "Domain")} }
                            th { {state.tr("类型", "Type")} }
                            th { {state.tr("说明", "Note")} }
                            th { {state.tr("操作", "Action")} }
                        }
                    }
                    tbody {
                        if domains.is_empty() {
                            tr {
                                td { colspan: "4", class: "empty-cell", {state.tr("暂无出站白名单记录", "No egress domains")} }
                            }
                        } else {
                            for item in domains.iter() {
                                tr { key: "{item.id}",
                                    td { class: "mono", "{item.domain}" }
                                    td {
                                        if item.builtin {
                                            span { class: "badge ok", {state.tr("内置", "Built-in")} }
                                        } else {
                                            span { class: "badge", {state.tr("自定义", "Custom")} }
                                        }
                                    }
                                    td { "{item.note}" }
                                    td {
                                        if !item.builtin {
                                            button {
                                                class: "btn sm danger",
                                                r#type: "button",
                                                onclick: {
                                                    let did = item.id;
                                                    move |_| {
                                                        spawn(async move {
                                                            match api_delete_data::<DeleteEgressData>(&format!("/api/egress/domains/{did}")).await {
                                                                Ok(_) => {
                                                                    state.refresh_security().await;
                                                                    state.set_notice("info", state.tr("白名单域名已删除", "Egress domain removed"));
                                                                }
                                                                Err(e) => state.set_notice("error", e),
                                                            }
                                                        });
                                                    }
                                                },
                                                {state.tr("移除", "Remove")}
                                            }
                                        } else {
                                            span { class: "muted", {state.tr("受保护", "Protected")} }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        div { class: "card",
            div { class: "card-header",
                h3 { {state.tr("诊断与错误日志", "Diagnostic & Error Logs")} }
                div { class: "actions-cell",
                    button {
                        class: "btn sm",
                        r#type: "button",
                        disabled: log_offset() == 0,
                        onclick: move |_| {
                            let next = (log_offset() - page_size).max(0);
                            log_offset.set(next);
                            let lv = log_level();
                            let q = log_q();
                            spawn(async move { state.refresh_logs(&lv, &q, page_size, next).await; });
                        },
                        {state.tr("上一页", "Prev")}
                    }
                    span { class: "muted", {format!("Offset {}", log_offset())} }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        disabled: (logs.len() as i64) < page_size,
                        onclick: move |_| {
                            let next = log_offset() + page_size;
                            log_offset.set(next);
                            let lv = log_level();
                            let q = log_q();
                            spawn(async move { state.refresh_logs(&lv, &q, page_size, next).await; });
                        },
                        {state.tr("下一页", "Next")}
                    }
                }
            }
            form {
                class: "form-row mb-sm",
                onsubmit: move |e| {
                    e.prevent_default();
                    log_offset.set(0);
                    let lv = log_level();
                    let q = log_q();
                    spawn(async move { state.refresh_logs(&lv, &q, page_size, 0).await; });
                },
                div { class: "field compact",
                    label { r#for: "log-level-select", {state.tr("级别", "Level")} }
                    select {
                        id: "log-level-select",
                        value: "{log_level()}",
                        onchange: move |e| {
                            let lv = e.value();
                            log_level.set(lv.clone());
                            log_offset.set(0);
                            let q = log_q();
                            spawn(async move { state.refresh_logs(&lv, &q, page_size, 0).await; });
                        },
                        option { value: "all", {state.tr("全部", "All")} }
                        option { value: "error", "error" }
                        option { value: "warn", "warn" }
                        option { value: "info", "info" }
                    }
                }
                div { class: "field",
                    label { r#for: "log-q-input", {state.tr("关键词搜索", "Search")} }
                    input {
                        id: "log-q-input",
                        value: "{log_q()}",
                        placeholder: state.tr("按来源、消息或详情搜索", "Search source, message or payload"),
                        oninput: move |e| log_q.set(e.value()),
                    }
                }
                button { class: "btn sm primary", r#type: "submit", {state.tr("筛选", "Filter")} }
            }
            div { class: "table-wrap",
                table { class: "table",
                    thead {
                        tr {
                            th { {state.tr("时间", "Time")} }
                            th { {state.tr("级别 / 来源", "Level / Source")} }
                            th { {state.tr("消息与完整诊断", "Message & Structured Diagnostics")} }
                            th { {state.tr("操作", "Action")} }
                        }
                    }
                    tbody {
                        if logs.is_empty() {
                            tr {
                                td { colspan: "4", class: "empty-cell", {state.tr("暂无匹配日志", "No matching logs")} }
                            }
                        } else {
                            for l in logs.iter() {
                                {
                                    let structured = format_structured_diag(&l.detail);
                                    rsx! {
                                        tr { key: "{l.id}",
                                            td { class: "muted", "{l.created_at}" }
                                            td {
                                                span {
                                                    class: if l.level == "error" { "badge danger" } else if l.level == "warn" { "badge warn" } else { "badge" },
                                                    "{l.level}"
                                                }
                                                " {l.source}"
                                            }
                                            td {
                                                div { "{l.message}" }
                                                if !structured.is_empty() {
                                                    div { class: "badge-row mt-sm",
                                                        for (k, v) in structured.iter() {
                                                            span { class: "badge mono", "{k}: {v}" }
                                                        }
                                                    }
                                                }
                                                if !l.detail.is_empty() {
                                                    details { class: "fold",
                                                        summary { {state.tr("展开完整诊断 JSON", "Expand Full Diagnostic JSON")} }
                                                        pre { class: "log-pre", "{l.detail}" }
                                                    }
                                                }
                                            }
                                            td {
                                                button {
                                                    class: "btn sm",
                                                    r#type: "button",
                                                    onclick: {
                                                        let dump = serde_json::to_string_pretty(&ErrorLogDump {
                                                            id: &l.id,
                                                            level: &l.level,
                                                            source: &l.source,
                                                            message: &l.message,
                                                            detail: &l.detail,
                                                            created_at: &l.created_at,
                                                        })
                                                        .unwrap_or_else(|_| l.message.clone());
                                                        move |_| {
                                                            if copy_to_clipboard(&dump) {
                                                                state.set_notice("info", state.tr("诊断 JSON 已复制", "Diagnostic JSON copied"));
                                                            }
                                                        }
                                                    },
                                                    {state.tr("复制诊断", "Copy JSON")}
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        div { class: "card",
            h3 { {state.tr("安全审计事件", "Security Audit Events")} }
            div { class: "table-wrap",
                table { class: "table",
                    thead {
                        tr {
                            th { {state.tr("时间", "Time")} }
                            th { {state.tr("动作", "Action")} }
                            th { {state.tr("摘要", "Summary")} }
                        }
                    }
                    tbody {
                        if audits.is_empty() {
                            tr {
                                td { colspan: "3", class: "empty-cell", {state.tr("暂无审计记录", "No audit events yet")} }
                            }
                        } else {
                            for ev in audits.iter() {
                                tr { key: "{ev.id}",
                                    td { class: "muted", "{ev.created_at}" }
                                    td { class: "mono", "{ev.action}" }
                                    td { "{ev.detail}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
