use crate::api::{
    api_delete_data, api_get_data, api_post_data, api_put_data, copy_to_clipboard,
    set_location_hash, short_id,
};
use crate::state::AppState;
use crate::views::mnemonic_modal::MnemonicDialog;
use crate::views::swap_steps::SwapStepContent;
use dioxus::prelude::*;
use easyswapcash_local_shared::{
    AsyncJobData, CreateProjectReq, DestroyProjectData, MnemonicExportData, Project,
    ProjectDetailData, RescanWalletReq, UpdateResultData, XmrBalanceData,
};

#[component]
pub fn SwapProjectsView(state: AppState) -> Element {
    let selected = (state.selected_project)();
    if let Some(detail) = selected {
        rsx! { SwapDetailShell { state, detail } }
    } else {
        rsx! { SwapProjectListCard { state } }
    }
}

#[component]
fn SwapProjectListCard(state: AppState) -> Element {
    let mut name = use_signal(String::new);
    let mut note = use_signal(String::new);
    let mut search = use_signal(String::new);
    let mut composing = use_signal(|| false);
    let mut editing = use_signal(|| Option::<(String, String, String)>::None);
    let mut destroy_target = use_signal(|| Option::<(String, String)>::None);

    let list = (state.swap_projects)();
    let kw = search().trim().to_ascii_lowercase();
    let filtered: Vec<Project> = list
        .into_iter()
        .filter(|p| {
            kw.is_empty()
                || p.name.to_ascii_lowercase().contains(&kw)
                || p.note.to_ascii_lowercase().contains(&kw)
                || p.status.to_ascii_lowercase().contains(&kw)
        })
        .collect();

    rsx! {
        div { class: "card",
            h3 { {state.tr("新建隐私资金流转项目", "Create Privacy Swap Project")} }
            form {
                class: "form-row",
                onsubmit: move |e| {
                    e.prevent_default();
                    if composing() {
                        return;
                    }
                    let n = name().trim().to_string();
                    if n.is_empty() {
                        state.set_notice("error", state.tr("请输入项目名称", "Project name is required"));
                        return;
                    }
                    let nt = note().trim().to_string();
                    spawn(async move {
                        match api_post_data::<CreateProjectReq, Project>(
                            "/api/projects",
                            &CreateProjectReq {
                                name: n,
                                note: Some(nt),
                                kind: Some("swap".to_string()),
                            },
                        )
                        .await
                        {
                            Ok(proj) => {
                                name.set(String::new());
                                note.set(String::new());
                                state.refresh_all().await;
                                state.load_project(proj.id).await;
                                state.set_notice("info", state.tr("资金流转项目已创建", "Swap project created"));
                            }
                            Err(err) => state.set_notice("error", err),
                        }
                    });
                },
                div { class: "field",
                    label { r#for: "swap-proj-name", {state.tr("项目名称", "Project Name")} }
                    input {
                        id: "swap-proj-name",
                        value: "{name()}",
                        placeholder: state.tr("例如 2026-Q4 批次中转", "e.g. Batch Relay 2026-Q4"),
                        oncompositionstart: move |_| composing.set(true),
                        oncompositionend: move |_| composing.set(false),
                        oninput: move |e| name.set(e.value()),
                    }
                }
                div { class: "field",
                    label { r#for: "swap-proj-note", {state.tr("备注", "Note")} }
                    input {
                        id: "swap-proj-note",
                        value: "{note()}",
                        placeholder: state.tr("选填", "Optional"),
                        oninput: move |e| note.set(e.value()),
                    }
                }
                button { class: "btn primary", r#type: "submit", {state.tr("新建并进入四步向导", "Create & Start Wizard")} }
            }
        }

        div { class: "card",
            div { class: "card-header",
                h3 { {format!("{} ({})", state.tr("隐私资金流程项目列表", "Privacy Swap Projects"), filtered.len())} }
                div { class: "field compact",
                    input {
                        value: "{search()}",
                        placeholder: state.tr("搜索名称/状态...", "Search..."),
                        oninput: move |e| search.set(e.value()),
                    }
                }
            }
            div { class: "table-wrap",
                table { class: "table",
                    thead {
                        tr {
                            th { {state.tr("名称", "Name")} }
                            th { {state.tr("阶段状态", "Status")} }
                            th { {state.tr("备注", "Note")} }
                            th { {state.tr("创建时间", "Created")} }
                            th { {state.tr("操作", "Actions")} }
                        }
                    }
                    tbody {
                        if filtered.is_empty() {
                            tr {
                                td { colspan: "5", class: "empty-cell", {state.tr("暂无隐私资金流程项目", "No swap projects yet")} }
                            }
                        } else {
                            for p in filtered.iter() {
                                tr { key: "{p.id}",
                                    td { strong { "{p.name}" } }
                                    td { span { class: "badge", "{p.status}" } }
                                    td { class: "muted", "{p.note}" }
                                    td { class: "muted", "{p.created_at}" }
                                    td { class: "actions-cell",
                                        button {
                                            class: "btn sm primary",
                                            r#type: "button",
                                            onclick: {
                                                let pid = p.id.clone();
                                                move |_| {
                                                    let pid_c = pid.clone();
                                                    spawn(async move { state.load_project(pid_c).await; });
                                                }
                                            },
                                            {state.tr("进入工作台", "Open")}
                                        }
                                        button {
                                            class: "btn sm",
                                            r#type: "button",
                                            onclick: {
                                                let pid = p.id.clone();
                                                let pname = p.name.clone();
                                                let pnote = p.note.clone();
                                                move |_| editing.set(Some((pid.clone(), pname.clone(), pnote.clone())))
                                            },
                                            {state.tr("编辑", "Edit")}
                                        }
                                        button {
                                            class: "btn sm danger",
                                            r#type: "button",
                                            onclick: {
                                                let pid = p.id.clone();
                                                let pname = p.name.clone();
                                                move |_| destroy_target.set(Some((pid.clone(), pname.clone())))
                                            },
                                            {state.tr("安全销毁", "Destroy")}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some((eid, ename, enote)) = editing() {
            div { class: "modal-backdrop",
                dialog { class: "modal", open: true, aria_modal: "true",
                    h3 { {state.tr("编辑项目", "Edit Project")} }
                    div { class: "field mb-sm",
                        label { {state.tr("项目名称", "Name")} }
                        input {
                            value: "{ename}",
                            oninput: {
                                let eid_c = eid.clone();
                                let enote_c = enote.clone();
                                move |e| editing.set(Some((eid_c.clone(), e.value(), enote_c.clone())))
                            },
                        }
                    }
                    div { class: "field",
                        label { {state.tr("备注", "Note")} }
                        input {
                            value: "{enote}",
                            oninput: {
                                let eid_c = eid.clone();
                                let ename_c = ename.clone();
                                move |e| editing.set(Some((eid_c.clone(), ename_c.clone(), e.value())))
                            },
                        }
                    }
                    div { class: "modal-actions",
                        button { class: "btn", r#type: "button", onclick: move |_| editing.set(None), {state.tr("取消", "Cancel")} }
                        button {
                            class: "btn primary",
                            r#type: "button",
                            onclick: move |_| {
                                let eid_c = eid.clone();
                                let n = ename.trim().to_string();
                                let nt = enote.trim().to_string();
                                spawn(async move {
                                    match api_put_data::<CreateProjectReq, UpdateResultData>(
                                        &format!("/api/projects/{eid_c}"),
                                        &CreateProjectReq { name: n, note: Some(nt), kind: None },
                                    )
                                    .await
                                    {
                                        Ok(_) => {
                                            editing.set(None);
                                            state.refresh_all().await;
                                            state.set_notice("info", state.tr("项目已更新", "Project updated"));
                                        }
                                        Err(err) => state.set_notice("error", err),
                                    }
                                });
                            },
                            {state.tr("保存", "Save")}
                        }
                    }
                }
            }
        }

        if let Some((did, dname)) = destroy_target() {
            div { class: "modal-backdrop",
                dialog { class: "modal", open: true, aria_modal: "true",
                    h3 { {format!("{}: {dname}", state.tr("确认安全销毁项目", "Confirm Secure Destroy"))} }
                    p { class: "muted",
                        {state.tr(
                            "此操作将关闭活跃钱包句柄、随机覆写擦除该项目下所有本地钱包文件并永久删除数据库记录！",
                            "This closes open wallet handles, overwrites & wipes all local wallet files, and permanently removes DB records!",
                        )}
                    }
                    div { class: "modal-actions",
                        button { class: "btn", r#type: "button", onclick: move |_| destroy_target.set(None), {state.tr("取消", "Cancel")} }
                        button {
                            class: "btn danger-solid",
                            r#type: "button",
                            onclick: move |_| {
                                let did_c = did.clone();
                                spawn(async move {
                                    match api_delete_data::<DestroyProjectData>(&format!("/api/projects/{did_c}")).await {
                                        Ok(res) => {
                                            destroy_target.set(None);
                                            state.refresh_all().await;
                                            state.set_notice("info", format!("Destroyed ({} files wiped)", res.erased_files));
                                        }
                                        Err(e) => state.set_notice("error", e),
                                    }
                                });
                            },
                            {state.tr("确认销毁", "Confirm Destroy")}
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn SwapDetailShell(mut state: AppState, detail: ProjectDetailData) -> Element {
    let project_id = detail.project.id.clone();
    let wallets = detail.wallets.clone();
    let has_dirty = wallets.iter().any(|w| w.wallet_type == "xmr_dirty");
    let has_clean = wallets.iter().any(|w| w.wallet_type == "xmr_clean");
    let has_split = detail.transactions.iter().any(|t| t.tx_type == "xmr_split");
    let has_cashout = detail
        .transactions
        .iter()
        .any(|t| t.tx_type == "xmr_cashout" || t.tx_type == "xmr_send");

    let mut step = use_signal(|| 1u8);
    let mut mnemonic_data = use_signal(|| Option::<MnemonicExportData>::None);

    rsx! {
        div { class: "card",
            div { class: "card-header",
                div {
                    h3 { "{detail.project.name}" }
                    div { class: "badge-row mt-sm",
                        span { class: "badge", "{detail.project.status}" }
                        span { class: "muted", "{detail.project.note}" }
                    }
                }
                div { class: "actions-cell",
                    button {
                        class: "btn sm",
                        r#type: "button",
                        onclick: {
                            let pid = project_id.as_str().to_string();
                            move |_| {
                                let pid_c = pid.clone();
                                spawn(async move { state.load_project(pid_c).await; });
                            }
                        },
                        {state.tr("刷新项目", "Refresh")}
                    }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        onclick: move |_| {
                            state.selected_project.set(None);
                            set_location_hash("swap");
                        },
                        {state.tr("返回列表", "Back to List")}
                    }
                }
            }

            div { class: "step-tabs",
                button {
                    class: if step() == 1 { "step-btn active" } else if has_dirty { "step-btn done" } else { "step-btn" },
                    r#type: "button",
                    onclick: move |_| step.set(1),
                    {state.tr("1. 入口 USDT → 源 XMR", "1. Entry USDT → Source XMR")}
                }
                button {
                    class: if step() == 2 { "step-btn active" } else if has_split { "step-btn done" } else { "step-btn" },
                    r#type: "button",
                    onclick: move |_| step.set(2),
                    {state.tr("2. 目标钱包与随机拆分", "2. Targets & Random Split")}
                }
                button {
                    class: if step() == 3 { "step-btn active" } else if has_cashout { "step-btn done" } else { "step-btn" },
                    r#type: "button",
                    onclick: move |_| step.set(3),
                    {state.tr("3. 错峰分批兑出", "3. Staggered Cashout")}
                }
                button {
                    class: if step() == 4 { "step-btn active" } else if has_clean && has_cashout { "step-btn done" } else { "step-btn" },
                    r#type: "button",
                    onclick: move |_| step.set(4),
                    {state.tr("4. 流水审计与安全销毁", "4. Audit & Secure Destroy")}
                }
            }
        }

        if !wallets.is_empty() {
            div { class: "card",
                h3 { {format!("{} ({})", state.tr("项目钱包总览", "Project Wallets"), wallets.len())} }
                div { class: "table-wrap",
                    table { class: "table",
                        thead {
                            tr {
                                th { {state.tr("标签 / 类型", "Label / Type")} }
                                th { {state.tr("地址", "Address")} }
                                th { {state.tr("余额 / 可用", "Balance / Unlocked")} }
                                th { {state.tr("操作", "Actions")} }
                            }
                        }
                        tbody {
                            for w in wallets.iter() {
                                tr { key: "{w.id}",
                                    td {
                                        strong { "{w.label}" }
                                        " "
                                        span { class: "badge mono", "{w.wallet_type}" }
                                    }
                                    td { class: "mono", "{short_id(&w.address, 12, 10)}" }
                                    td { class: "mono",
                                        if w.wallet_type == "usdt_trc20" {
                                            "{w.balance:.2} USDT"
                                        } else {
                                            "{w.balance:.6} / {w.unlocked_balance:.6} XMR"
                                        }
                                    }
                                    td { class: "actions-cell",
                                        button {
                                            class: "btn sm",
                                            r#type: "button",
                                            onclick: {
                                                let addr = w.address.clone();
                                                move |_| {
                                                    if copy_to_clipboard(&addr) {
                                                        state.set_notice("info", state.tr("地址已复制", "Address copied"));
                                                    }
                                                }
                                            },
                                            {state.tr("复制", "Copy")}
                                        }
                                        if w.wallet_type.starts_with("xmr_") {
                                            button {
                                                class: "btn sm",
                                                r#type: "button",
                                                onclick: {
                                                    let pid = project_id.clone();
                                                    let wid = w.id.clone();
                                                    move |_| {
                                                        let pid_c = pid.clone();
                                                        let wid_c = wid.clone();
                                                        spawn(async move {
                                                            match api_get_data::<XmrBalanceData>(&format!("/api/projects/{pid_c}/xmr-balance/{wid_c}")).await {
                                                                Ok(b) => {
                                                                    state.load_project(pid_c).await;
                                                                    state.set_notice("info", format!("Balance: {:.6} XMR (unlocked {:.6})", b.balance, b.unlocked_balance));
                                                                }
                                                                Err(e) => state.set_notice("error", e),
                                                            }
                                                        });
                                                    }
                                                },
                                                {state.tr("同步余额", "Sync")}
                                            }
                                            button {
                                                class: "btn sm",
                                                r#type: "button",
                                                onclick: {
                                                    let pid = project_id.clone();
                                                    let wid = w.id.clone();
                                                    move |_| {
                                                        let pid_c = pid.clone();
                                                        let wid_c = wid.clone();
                                                        spawn(async move {
                                                            match api_get_data::<MnemonicExportData>(&format!("/api/projects/{pid_c}/wallets/{wid_c}/mnemonic")).await {
                                                                Ok(m) => mnemonic_data.set(Some(m)),
                                                                Err(e) => state.set_notice("error", e),
                                                            }
                                                        });
                                                    }
                                                },
                                                {state.tr("助记词", "Seed")}
                                            }
                                            button {
                                                class: "btn sm",
                                                r#type: "button",
                                                onclick: {
                                                    let pid = project_id.clone();
                                                    let wid = w.id.clone();
                                                    move |_| {
                                                        let pid_c = pid.clone();
                                                        let wid_c = wid.clone();
                                                        spawn(async move {
                                                            match api_post_data::<RescanWalletReq, AsyncJobData>(
                                                                &format!("/api/projects/{pid_c}/wallets/{wid_c}/rescan"),
                                                                &RescanWalletReq { restore_height: None },
                                                            )
                                                            .await
                                                            {
                                                                Ok(job) => {
                                                                    state.set_notice("info", job.message);
                                                                    state.watch_async_job(job.job_id, pid_c, false);
                                                                }
                                                                Err(e) => state.set_notice("error", e),
                                                            }
                                                        });
                                                    }
                                                },
                                                {state.tr("重扫", "Rescan")}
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

        SwapStepContent { state, detail, step }

        if let Some(m) = mnemonic_data() {
            MnemonicDialog {
                state,
                data: m,
                on_close: move |_| mnemonic_data.set(None),
            }
        }
    }
}
