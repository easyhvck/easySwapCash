use crate::api::{api_delete_data, api_post_data, api_post_empty, api_put_data};
use crate::state::AppState;
use crate::views::trade_workspace::TradeDetailWorkspace;
use dioxus::prelude::*;
use easyswapcash_local_shared::{
    CreateProjectReq, DestroyProjectData, Project, UpdateResultData, VaultChangePasswordData,
    VaultChangePasswordReq, VaultPasswordReq, VaultSetupData, VaultStatus, VaultUnlockData,
};

#[component]
pub fn TradeZoneView(state: AppState) -> Element {
    let vault = (state.vault)();
    let selected = (state.selected_trade_project)();

    rsx! {
        VaultGateCard { state }

        if vault.initialized && !vault.unlocked {
            div { class: "card",
                h3 { {state.tr("交易区已锁定", "Trade Zone Locked")} }
                p { class: "muted",
                    {state.tr(
                        "主密码保险库已启用，请先在上方输入主密码解锁后再访问交易区钱包、助记词与转账功能。",
                        "Master vault is enabled. Enter your master password above to unlock wallets, mnemonics, and transfers.",
                    )}
                }
            }
        } else if let Some(detail) = selected {
            TradeDetailWorkspace { state, detail }
        } else {
            TradeProjectListCard { state }
        }
    }
}

#[component]
fn VaultGateCard(state: AppState) -> Element {
    let vault = (state.vault)();
    let mut pw = use_signal(String::new);
    let mut pw2 = use_signal(String::new);
    let mut old_pw = use_signal(String::new);
    let mut new_pw = use_signal(String::new);
    let mut show_change = use_signal(|| false);

    rsx! {
        div { class: "card",
            div { class: "card-header",
                h3 { {state.tr("主密码加密保险库（Argon2id + AES-256-GCM）", "Master Password Vault (Argon2id + AES-256-GCM)")} }
                div { class: "actions-cell",
                    if vault.unlocked {
                        button {
                            class: "btn sm",
                            r#type: "button",
                            onclick: move |_| show_change.set(!show_change()),
                            if show_change() {
                                {state.tr("收起修改密码", "Hide Password Form")}
                            } else {
                                {state.tr("修改主密码", "Change Password")}
                            }
                        }
                        button {
                            class: "btn sm danger",
                            r#type: "button",
                            onclick: move |_| {
                                spawn(async move {
                                    match api_post_empty::<VaultStatus>("/api/vault/lock").await {
                                        Ok(_) => {
                                            state.refresh_vault().await;
                                            state.set_notice("info", state.tr("保险库已立即锁定并清零内存密钥", "Vault locked and memory keys zeroized"));
                                        }
                                        Err(e) => state.set_notice("error", e),
                                    }
                                });
                            },
                            {state.tr("立即锁定", "Lock Now")}
                        }
                    }
                }
            }

            if !vault.initialized {
                p { class: "muted mb-sm",
                    {state.tr(
                        "首次使用建议设置主密码（至少 8 位），设置后将自动加密所有钱包凭证。",
                        "Set a master password (min 8 chars) to encrypt all wallet credentials with AES-256-GCM.",
                    )}
                }
                form {
                    class: "form-row",
                    onsubmit: move |e| {
                        e.prevent_default();
                        let p1 = pw();
                        let p2 = pw2();
                        if p1.chars().count() < 8 {
                            state.set_notice("error", state.tr("主密码长度至少 8 位", "Password must be at least 8 characters"));
                            return;
                        }
                        if p1 != p2 {
                            state.set_notice("error", state.tr("两次输入的主密码不一致", "Passwords do not match"));
                            return;
                        }
                        spawn(async move {
                            match api_post_data::<VaultPasswordReq, VaultSetupData>(
                                "/api/vault/setup",
                                &VaultPasswordReq { password: p1 },
                            )
                            .await
                            {
                                Ok(res) => {
                                    pw.set(String::new());
                                    pw2.set(String::new());
                                    state.refresh_vault().await;
                                    state.set_notice("info", format!("Vault initialized ({} wallets encrypted)", res.migrated));
                                }
                                Err(err) => state.set_notice("error", err),
                            }
                        });
                    },
                    div { class: "field",
                        label { r#for: "vault-setup-pw", {state.tr("设置主密码（>= 8 位）", "Master Password (>= 8 chars)")} }
                        input {
                            id: "vault-setup-pw",
                            r#type: "password",
                            value: "{pw()}",
                            oninput: move |e| pw.set(e.value()),
                        }
                    }
                    div { class: "field",
                        label { r#for: "vault-setup-pw2", {state.tr("确认主密码", "Confirm Password")} }
                        input {
                            id: "vault-setup-pw2",
                            r#type: "password",
                            value: "{pw2()}",
                            oninput: move |e| pw2.set(e.value()),
                        }
                    }
                    button { class: "btn primary", r#type: "submit", {state.tr("初始化并加密", "Initialize Vault")} }
                }
            } else if !vault.unlocked {
                if vault.retry_after > 0 {
                    p { class: "field-error mb-sm",
                        {format!("{} {}s", state.tr("密码错误次数过多，请等待", "Too many failed attempts, retry in"), vault.retry_after)}
                    }
                }
                form {
                    class: "form-row",
                    onsubmit: move |e| {
                        e.prevent_default();
                        let p = pw();
                        spawn(async move {
                            match api_post_data::<VaultPasswordReq, VaultUnlockData>(
                                "/api/vault/unlock",
                                &VaultPasswordReq { password: p },
                            )
                            .await
                            {
                                Ok(_) => {
                                    pw.set(String::new());
                                    state.refresh_vault().await;
                                    state.set_notice("info", state.tr("保险库已解锁（会话有效期 30 分钟）", "Vault unlocked (30m session)"));
                                }
                                Err(err) => {
                                    state.refresh_vault().await;
                                    state.set_notice("error", err);
                                }
                            }
                        });
                    },
                    div { class: "field",
                        label { r#for: "vault-unlock-pw", {state.tr("输入主密码解锁", "Enter Master Password")} }
                        input {
                            id: "vault-unlock-pw",
                            r#type: "password",
                            value: "{pw()}",
                            oninput: move |e| pw.set(e.value()),
                        }
                    }
                    button { class: "btn primary", r#type: "submit", {state.tr("解锁保险库", "Unlock Vault")} }
                }
            } else {
                p { class: "muted",
                    {format!("{} {} min", state.tr("保险库已解锁，剩余会话约", "Vault unlocked; session remaining ~"), (vault.remaining_secs / 60).max(1))}
                }
                if show_change() {
                    form {
                        class: "form-row mt-sm",
                        onsubmit: move |e| {
                            e.prevent_default();
                            let op = old_pw();
                            let np = new_pw();
                            if np.chars().count() < 8 {
                                state.set_notice("error", state.tr("新主密码长度至少 8 位", "New password must be >= 8 chars"));
                                return;
                            }
                            spawn(async move {
                                match api_post_data::<VaultChangePasswordReq, VaultChangePasswordData>(
                                    "/api/vault/change-password",
                                    &VaultChangePasswordReq {
                                        old_password: op,
                                        new_password: np,
                                    },
                                )
                                .await
                                {
                                    Ok(_) => {
                                        old_pw.set(String::new());
                                        new_pw.set(String::new());
                                        show_change.set(false);
                                        state.set_notice("info", state.tr("主密码已更新", "Master password updated"));
                                    }
                                    Err(err) => state.set_notice("error", err),
                                }
                            });
                        },
                        div { class: "field",
                            label { r#for: "vault-old-pw", {state.tr("原主密码", "Current Password")} }
                            input { id: "vault-old-pw", r#type: "password", value: "{old_pw()}", oninput: move |e| old_pw.set(e.value()) }
                        }
                        div { class: "field",
                            label { r#for: "vault-new-pw", {state.tr("新主密码（>= 8 位）", "New Password (>= 8)")} }
                            input { id: "vault-new-pw", r#type: "password", value: "{new_pw()}", oninput: move |e| new_pw.set(e.value()) }
                        }
                        button { class: "btn primary", r#type: "submit", {state.tr("保存新主密码", "Save Password")} }
                    }
                }
            }
        }
    }
}

#[component]
fn TradeProjectListCard(state: AppState) -> Element {
    let mut name = use_signal(String::new);
    let mut note = use_signal(String::new);
    let mut search = use_signal(String::new);
    let mut composing = use_signal(|| false);
    let mut editing = use_signal(|| Option::<(String, String, String)>::None);
    let mut destroy_target = use_signal(|| Option::<(String, String)>::None);

    let list = (state.trade_projects)();
    let kw = search().trim().to_ascii_lowercase();
    let filtered: Vec<Project> = list
        .into_iter()
        .filter(|p| {
            kw.is_empty()
                || p.name.to_ascii_lowercase().contains(&kw)
                || p.note.to_ascii_lowercase().contains(&kw)
        })
        .collect();

    rsx! {
        div { class: "card",
            h3 { {state.tr("新建交易区钱包组", "Create Trade Wallet Group")} }
            form {
                class: "form-row",
                onsubmit: move |e| {
                    e.prevent_default();
                    if composing() {
                        return;
                    }
                    let n = name().trim().to_string();
                    if n.is_empty() {
                        state.set_notice("error", state.tr("请输入交易项目名称", "Project name is required"));
                        return;
                    }
                    let nt = note().trim().to_string();
                    spawn(async move {
                        match api_post_data::<CreateProjectReq, Project>(
                            "/api/projects",
                            &CreateProjectReq {
                                name: n,
                                note: Some(nt),
                                kind: Some("trade".to_string()),
                            },
                        )
                        .await
                        {
                            Ok(proj) => {
                                name.set(String::new());
                                note.set(String::new());
                                state.refresh_all().await;
                                state.load_trade_project(proj.id).await;
                                state.set_notice("info", state.tr("交易项目已创建", "Trade project created"));
                            }
                            Err(err) => state.set_notice("error", err),
                        }
                    });
                },
                div { class: "field",
                    label { r#for: "trade-proj-name", {state.tr("项目名称", "Project Name")} }
                    input {
                        id: "trade-proj-name",
                        value: "{name()}",
                        placeholder: state.tr("例如 OTC 收付款账户组", "e.g. OTC Trading Accounts"),
                        oncompositionstart: move |_| composing.set(true),
                        oncompositionend: move |_| composing.set(false),
                        oninput: move |e| name.set(e.value()),
                    }
                }
                div { class: "field",
                    label { r#for: "trade-proj-note", {state.tr("备注", "Note")} }
                    input {
                        id: "trade-proj-note",
                        value: "{note()}",
                        placeholder: state.tr("选填", "Optional"),
                        oninput: move |e| note.set(e.value()),
                    }
                }
                button { class: "btn primary", r#type: "submit", {state.tr("新建并进入", "Create & Open")} }
            }
        }

        div { class: "card",
            div { class: "card-header",
                h3 { {format!("{} ({})", state.tr("XMR 交易区项目列表", "XMR Trade Projects"), filtered.len())} }
                div { class: "field compact",
                    input {
                        value: "{search()}",
                        placeholder: state.tr("搜索项目...", "Search..."),
                        oninput: move |e| search.set(e.value()),
                    }
                }
            }
            div { class: "table-wrap",
                table { class: "table",
                    thead {
                        tr {
                            th { {state.tr("名称", "Name")} }
                            th { {state.tr("备注", "Note")} }
                            th { {state.tr("创建时间", "Created")} }
                            th { {state.tr("操作", "Actions")} }
                        }
                    }
                    tbody {
                        if filtered.is_empty() {
                            tr {
                                td { colspan: "4", class: "empty-cell", {state.tr("暂无 XMR 交易区项目", "No trade projects yet")} }
                            }
                        } else {
                            for p in filtered.iter() {
                                tr { key: "{p.id}",
                                    td { strong { "{p.name}" } }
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
                                                    spawn(async move { state.load_trade_project(pid_c).await; });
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
                    h3 { {state.tr("编辑交易项目", "Edit Trade Project")} }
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
                            "此操作将关闭打开的钱包句柄、随机覆写擦除该项目下所有本地钱包文件并永久删除数据库记录，请确保助记词已离线备份！",
                            "This closes open wallet handles, overwrites/wipes all local wallet files, and permanently deletes DB records. Ensure mnemonics are backed up!",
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
