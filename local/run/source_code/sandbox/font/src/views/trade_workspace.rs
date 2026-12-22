use crate::api::{
    api_get_data, api_post_data, api_post_empty, api_put_data, copy_secret_with_auto_clear,
    copy_to_clipboard, set_location_hash, short_id,
};
use crate::state::AppState;
use crate::views::mnemonic_modal::MnemonicDialog;
use dioxus::prelude::*;
use easyswapcash_local_shared::{
    AsyncJobData, MnemonicExportData, ProjectDetailData, RefreshTxStatusData, RescanWalletReq,
    TradeWalletReq, Transaction, UpdateResultData, UpdateWalletReq, XmrBalanceData,
    XmrEstimateData, XmrHistoryAllItem, XmrSendReq, XmrTransferItem,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryTab {
    WalletHistory,
    AllWalletsHistory,
    LocalTxs,
}

#[component]
pub fn TradeDetailWorkspace(mut state: AppState, detail: ProjectDetailData) -> Element {
    let project_id = detail.project.id.clone();
    let wallets = detail.wallets.clone();
    let transactions = detail.transactions.clone();

    let mut active_wallet_id = use_signal(|| wallets.first().map(|w| w.id.clone()).unwrap_or_default());
    let mut new_label = use_signal(String::new);
    let mut new_note = use_signal(String::new);
    let mut import_mnemonic = use_signal(String::new);
    let mut restore_height = use_signal(|| String::from("0"));

    let mut send_to = use_signal(String::new);
    let mut send_amount = use_signal(String::new);
    let mut send_sweep = use_signal(|| false);
    let mut fee_preview = use_signal(|| Option::<XmrEstimateData>::None);
    let mut confirm_send = use_signal(|| false);

    let mut rescan_height_input = use_signal(String::new);
    let mut history_tab = use_signal(|| HistoryTab::WalletHistory);
    let mut incoming_list = use_signal(Vec::<XmrTransferItem>::new);
    let mut history_list = use_signal(Vec::<XmrTransferItem>::new);
    let mut all_history_list = use_signal(Vec::<XmrHistoryAllItem>::new);
    let mut mnemonic_data = use_signal(|| Option::<MnemonicExportData>::None);
    let mut edit_wallet = use_signal(|| Option::<(String, String, String)>::None);

    let current_wid = {
        let cur = active_wallet_id();
        if wallets.iter().any(|w| w.id == cur) {
            cur
        } else {
            wallets.first().map(|w| w.id.clone()).unwrap_or_default()
        }
    };
    let active_wallet = wallets.iter().find(|w| w.id == current_wid).cloned();
    let total_bal: f64 = wallets.iter().map(|w| w.balance).sum();
    let total_unl: f64 = wallets.iter().map(|w| w.unlocked_balance).sum();

    rsx! {
        div { class: "card",
            div { class: "card-header",
                div {
                    h3 { "{detail.project.name}" }
                    p { class: "muted",
                        {format!("{}: {} · {}: {total_bal:.6} XMR · {}: {total_unl:.6} XMR", state.tr("钱包数", "Wallets"), wallets.len(), state.tr("总余额", "Total"), state.tr("可用", "Unlocked"))}
                    }
                }
                div { class: "actions-cell",
                    button {
                        class: "btn sm",
                        r#type: "button",
                        onclick: {
                            let pid = project_id.clone();
                            move |_| {
                                let pid_c = pid.clone();
                                spawn(async move {
                                    match api_post_empty::<RefreshTxStatusData>(&format!("/api/projects/{pid_c}/tx-status")).await {
                                        Ok(res) => {
                                            state.load_trade_project(pid_c).await;
                                            state.set_notice("info", format!("Checked {} pending txs, {} updated (#{})", res.checked, res.updated, res.daemon_height));
                                        }
                                        Err(e) => state.set_notice("error", e),
                                    }
                                });
                            }
                        },
                        {state.tr("刷新链上确认", "Refresh Confirmations")}
                    }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        onclick: move |_| {
                            state.selected_trade_project.set(None);
                            set_location_hash("trade");
                        },
                        {state.tr("返回项目列表", "Back to List")}
                    }
                }
            }
        }

        div { class: "card",
            h3 { {state.tr("新建或助记词导入 XMR 交易钱包", "Create or Restore XMR Trade Wallet")} }
            form {
                class: "form-row",
                onsubmit: {
                    let pid = project_id.as_str().to_string();
                    move |e| {
                        e.prevent_default();
                        let pid_c = pid.clone();
                        let lbl = new_label().trim().to_string();
                        let nt = new_note().trim().to_string();
                        let mn = import_mnemonic().trim().to_string();
                        let rh = restore_height().trim().parse::<u64>().unwrap_or(0);
                        spawn(async move {
                            match api_post_data::<TradeWalletReq, AsyncJobData>(
                                &format!("/api/projects/{pid_c}/trade-wallet"),
                                &TradeWalletReq {
                                    label: if lbl.is_empty() { None } else { Some(lbl) },
                                    note: if nt.is_empty() { None } else { Some(nt) },
                                    mnemonic: if mn.is_empty() { None } else { Some(mn) },
                                    restore_height: rh,
                                },
                            )
                            .await
                            {
                                Ok(job) => {
                                    new_label.set(String::new());
                                    new_note.set(String::new());
                                    import_mnemonic.set(String::new());
                                    restore_height.set(String::from("0"));
                                    state.set_notice("info", job.message);
                                    state.watch_async_job(job.job_id, pid_c, true);
                                }
                                Err(err) => state.set_notice("error", err),
                            }
                        });
                    }
                },
                div { class: "field compact",
                    label { {state.tr("标签", "Label")} }
                    input { value: "{new_label()}", placeholder: "Main OTC", oninput: move |e| new_label.set(e.value()) }
                }
                div { class: "field",
                    label { {state.tr("备注", "Note")} }
                    input { value: "{new_note()}", placeholder: state.tr("选填", "Optional"), oninput: move |e| new_note.set(e.value()) }
                }
                div { class: "field compact",
                    label { {state.tr("恢复高度", "Restore Height")} }
                    input { value: "{restore_height()}", placeholder: "0 = chain tip", oninput: move |e| restore_height.set(e.value()) }
                }
                div { class: "field",
                    label { {state.tr("导入 25/16 词助记词（留空则新建）", "25/16-word Seed (blank = new)")} }
                    input { value: "{import_mnemonic()}", placeholder: "word1 word2 ...", oninput: move |e| import_mnemonic.set(e.value()) }
                }
                button { class: "btn primary", r#type: "submit", {state.tr("创建 / 导入", "Create / Import")} }
            }
        }

        div { class: "card",
            h3 { {format!("{} ({})", state.tr("交易区钱包列表", "Trade Wallets"), wallets.len())} }
            if wallets.is_empty() {
                p { class: "muted", {state.tr("请先在上方创建或导入至少一个交易钱包。", "Create or import a wallet above first.")} }
            } else {
                div { class: "wallet-grid",
                    for w in wallets.iter() {
                        div {
                            class: if w.id == current_wid { "wallet-card selected" } else { "wallet-card" },
                            key: "{w.id}",
                            div { class: "card-header",
                                strong { "{w.label}" }
                                button {
                                    class: "btn sm",
                                    r#type: "button",
                                    onclick: {
                                        let wid = w.id.clone();
                                        move |_| active_wallet_id.set(wid.clone())
                                    },
                                    if w.id == current_wid { {state.tr("当前选中", "Selected")} } else { {state.tr("选中操作", "Select")} }
                                }
                            }
                            div { class: "mono mb-sm", "{short_id(&w.address, 14, 12)}" }
                            div { class: "stat-list muted",
                                div { {format!("{}: {:.6} XMR · {}: {:.6} XMR", state.tr("总余额", "Balance"), w.balance, state.tr("可用", "Unlocked"), w.unlocked_balance)} }
                                div { {format!("Height: {} (Restore: {})", w.synced_height, w.restore_height)} }
                                if !w.note.is_empty() {
                                    div { "{w.note}" }
                                }
                            }
                            div { class: "actions-cell",
                                button {
                                    class: "btn sm",
                                    r#type: "button",
                                    onclick: {
                                        let addr = w.address.clone();
                                        move |_| {
                                            if copy_to_clipboard(&addr) {
                                                state.set_notice("info", state.tr("钱包地址已复制", "Address copied"));
                                            }
                                        }
                                    },
                                    {state.tr("复制地址", "Copy")}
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
                                                match api_get_data::<XmrBalanceData>(&format!("/api/projects/{pid_c}/xmr-balance/{wid_c}")).await {
                                                    Ok(b) => {
                                                        state.load_trade_project(pid_c).await;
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
                                        let wid = w.id.clone();
                                        let lbl = w.label.clone();
                                        let nt = w.note.clone();
                                        move |_| edit_wallet.set(Some((wid.clone(), lbl.clone(), nt.clone())))
                                    },
                                    {state.tr("编辑", "Edit")}
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(aw) = active_wallet {
            div { class: "card",
                div { class: "card-header",
                    h3 { {format!("{} · {}", state.tr("发送 XMR", "Send XMR"), aw.label)} }
                    div { class: "actions-cell",
                        input {
                            class: "mono",
                            style: "width: 9rem; min-height: 2.25rem;",
                            value: "{rescan_height_input()}",
                            placeholder: {format!("Height ({})", aw.restore_height)},
                            oninput: move |e| rescan_height_input.set(e.value()),
                        }
                        button {
                            class: "btn sm",
                            r#type: "button",
                            onclick: {
                                let pid = project_id.clone();
                                let wid = aw.id.clone();
                                move |_| {
                                    let pid_c = pid.clone();
                                    let wid_c = wid.clone();
                                    let rh = rescan_height_input().trim().parse::<u64>().ok();
                                    spawn(async move {
                                        match api_post_data::<RescanWalletReq, AsyncJobData>(
                                            &format!("/api/projects/{pid_c}/wallets/{wid_c}/rescan"),
                                            &RescanWalletReq { restore_height: rh },
                                        )
                                        .await
                                        {
                                            Ok(job) => {
                                                state.set_notice("info", job.message);
                                                state.watch_async_job(job.job_id, pid_c, true);
                                            }
                                            Err(e) => state.set_notice("error", e),
                                        }
                                    });
                                }
                            },
                            {state.tr("重扫区块", "Rescan")}
                        }
                        button {
                            class: "btn sm",
                            r#type: "button",
                            onclick: {
                                let pid = project_id.clone();
                                let wid = aw.id.clone();
                                move |_| {
                                    let pid_c = pid.clone();
                                    let wid_c = wid.clone();
                                    spawn(async move {
                                        match api_get_data::<Vec<XmrTransferItem>>(&format!("/api/projects/{pid_c}/wallets/{wid_c}/incoming")).await {
                                            Ok(v) => {
                                                state.set_notice("info", format!("Loaded {} incoming transfers", v.len()));
                                                incoming_list.set(v);
                                            }
                                            Err(e) => state.set_notice("error", e),
                                        }
                                    });
                                }
                            },
                            {state.tr("检测入账", "Incoming")}
                        }
                    }
                }
                div { class: "form-row",
                    div { class: "field",
                        label { {state.tr("收款 XMR 地址（95/106 位）", "Recipient XMR Address")} }
                        input {
                            value: "{send_to()}",
                            placeholder: "4... or 8...",
                            oninput: move |e| send_to.set(e.value()),
                        }
                    }
                    div { class: "field compact",
                        label { {state.tr("金额 (XMR)", "Amount (XMR)")} }
                        input {
                            value: "{send_amount()}",
                            disabled: send_sweep(),
                            placeholder: "0.25",
                            oninput: move |e| send_amount.set(e.value()),
                        }
                    }
                    label { class: "check-row",
                        input {
                            r#type: "checkbox",
                            checked: send_sweep(),
                            onchange: move |e| send_sweep.set(e.checked()),
                        }
                        {state.tr("扫空 (Sweep All)", "Sweep All")}
                    }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        onclick: {
                            let pid = project_id.as_str().to_string();
                            let wid = aw.id.as_str().to_string();
                            move |_| {
                                let pid_c = pid.clone();
                                let wid_c = wid.clone();
                                let to = send_to().trim().to_string();
                                let amt = send_amount().trim().parse::<f64>().unwrap_or(0.0);
                                let sw = send_sweep();
                                spawn(async move {
                                    match api_post_data::<XmrSendReq, XmrEstimateData>(
                                        &format!("/api/projects/{pid_c}/xmr-estimate"),
                                        &XmrSendReq {
                                            wallet_id: wid_c,
                                            to_address: to,
                                            amount: amt,
                                            sweep: sw,
                                            tx_type: None,
                                        },
                                    )
                                    .await
                                    {
                                        Ok(est) => fee_preview.set(Some(est)),
                                        Err(e) => state.set_notice("error", e),
                                    }
                                });
                            }
                        },
                        {state.tr("预估手续费", "Estimate Fee")}
                    }
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| confirm_send.set(true),
                        {state.tr("广播转账", "Send XMR")}
                    }
                }
                if let Some(est) = fee_preview() {
                    div { class: "quote-box",
                        div {
                            {format!(
                                "{}: {:.6} XMR · {}: {:.6} XMR · {}: {:.6} XMR · {}",
                                state.tr("实发", "Amount"),
                                est.amount,
                                state.tr("网络费", "Fee"),
                                est.estimated_fee,
                                state.tr("可用余额", "Unlocked"),
                                est.unlocked_balance,
                                if est.sufficient { state.tr("余额充足", "Sufficient") } else { state.tr("可用余额不足", "Insufficient") }
                            )}
                        }
                    }
                }
                if !incoming_list().is_empty() {
                    div { class: "section-title", {format!("{} ({})", state.tr("最近入账记录", "Incoming Transfers"), incoming_list().len())} }
                    div { class: "table-wrap",
                        table { class: "table",
                            thead {
                                tr {
                                    th { "TXID" }
                                    th { {state.tr("金额 (XMR)", "Amount")} }
                                    th { {state.tr("确认数", "Confs")} }
                                    th { {state.tr("状态", "Status")} }
                                }
                            }
                            tbody {
                                for it in incoming_list().iter() {
                                    tr {
                                        td { class: "mono", "{short_id(&it.txid, 10, 8)}" }
                                        td { class: "mono", "{it.amount:.6}" }
                                        td { "{it.confirmations}" }
                                        td { span { class: "badge ok", "{it.status}" } }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if confirm_send() {
                div { class: "modal-backdrop",
                    dialog { class: "modal", open: true, aria_modal: "true",
                        h3 { {state.tr("确认广播 XMR 链上转账", "Confirm On-Chain XMR Transfer")} }
                        div { class: "stat-list",
                            div { strong { "{aw.label}" } }
                            div { class: "mono", "To: {send_to()}" }
                            div {
                                if send_sweep() {
                                    "Mode: Sweep All"
                                } else {
                                    "Amount: {send_amount()} XMR"
                                }
                            }
                        }
                        div { class: "modal-actions",
                            button { class: "btn", r#type: "button", onclick: move |_| confirm_send.set(false), {state.tr("取消", "Cancel")} }
                            button {
                                class: "btn danger-solid",
                                r#type: "button",
                                onclick: {
                                    let pid = project_id.as_str().to_string();
                                    let wid = aw.id.as_str().to_string();
                                    move |_| {
                                        let pid_c = pid.clone();
                                        let wid_c = wid.clone();
                                        let to = send_to().trim().to_string();
                                        let amt = send_amount().trim().parse::<f64>().unwrap_or(0.0);
                                        let sw = send_sweep();
                                        confirm_send.set(false);
                                        spawn(async move {
                                            match api_post_data::<XmrSendReq, Transaction>(
                                                &format!("/api/projects/{pid_c}/xmr-send"),
                                                &XmrSendReq {
                                                    wallet_id: wid_c,
                                                    to_address: to,
                                                    amount: amt,
                                                    sweep: sw,
                                                    tx_type: Some("xmr_trade_send".to_string()),
                                                },
                                            )
                                            .await
                                            {
                                                Ok(tx) => {
                                                    send_to.set(String::new());
                                                    send_amount.set(String::new());
                                                    fee_preview.set(None);
                                                    state.load_trade_project(pid_c).await;
                                                    state.set_notice("info", format!("Broadcast TX: {}", tx.tx_hash));
                                                }
                                                Err(e) => state.set_notice("error", e),
                                            }
                                        });
                                    }
                                },
                                {state.tr("确认发送", "Confirm Send")}
                            }
                        }
                    }
                }
            }
        }

        div { class: "card",
            div { class: "card-header",
                div { class: "actions-cell",
                    button {
                        class: if history_tab() == HistoryTab::WalletHistory { "btn sm primary" } else { "btn sm" },
                        r#type: "button",
                        onclick: move |_| history_tab.set(HistoryTab::WalletHistory),
                        {state.tr("当前钱包链上流水", "Active Wallet History")}
                    }
                    button {
                        class: if history_tab() == HistoryTab::AllWalletsHistory { "btn sm primary" } else { "btn sm" },
                        r#type: "button",
                        onclick: move |_| history_tab.set(HistoryTab::AllWalletsHistory),
                        {state.tr("全部钱包汇总流水", "All-Wallets Unified History")}
                    }
                    button {
                        class: if history_tab() == HistoryTab::LocalTxs { "btn sm primary" } else { "btn sm" },
                        r#type: "button",
                        onclick: move |_| history_tab.set(HistoryTab::LocalTxs),
                        {format!("{} ({})", state.tr("本地流水台账", "Local TX Ledger"), transactions.len())}
                    }
                }
                div { class: "actions-cell",
                    if history_tab() == HistoryTab::WalletHistory {
                        button {
                            class: "btn sm",
                            r#type: "button",
                            disabled: current_wid.is_empty(),
                            onclick: {
                                let pid = project_id.clone();
                                let wid = current_wid;
                                move |_| {
                                    let pid_c = pid.clone();
                                    let wid_c = wid.clone();
                                    spawn(async move {
                                        match api_get_data::<Vec<XmrTransferItem>>(&format!("/api/projects/{pid_c}/wallets/{wid_c}/history")).await {
                                            Ok(v) => {
                                                state.set_notice("info", format!("Loaded {} history rows", v.len()));
                                                history_list.set(v);
                                            }
                                            Err(e) => state.set_notice("error", e),
                                        }
                                    });
                                }
                            },
                            {state.tr("拉取当前钱包流水", "Load Wallet History")}
                        }
                    } else if history_tab() == HistoryTab::AllWalletsHistory {
                        button {
                            class: "btn sm primary",
                            r#type: "button",
                            onclick: {
                                let pid = project_id.clone();
                                move |_| {
                                    let pid_c = pid.clone();
                                    spawn(async move {
                                        match api_get_data::<Vec<XmrHistoryAllItem>>(&format!("/api/projects/{pid_c}/history")).await {
                                            Ok(v) => {
                                                state.set_notice("info", format!("Loaded {} unified transfers across wallets", v.len()));
                                                all_history_list.set(v);
                                            }
                                            Err(e) => state.set_notice("error", e),
                                        }
                                    });
                                }
                            },
                            {state.tr("拉取全部钱包汇总流水", "Load All-Wallets History")}
                        }
                    }
                }
            }

            if history_tab() == HistoryTab::WalletHistory {
                div { class: "table-wrap",
                    table { class: "table",
                        thead {
                            tr {
                                th { {state.tr("方向", "Dir")} }
                                th { {state.tr("金额 / 费", "Amount / Fee")} }
                                th { {state.tr("对手地址", "Counterparty")} }
                                th { "TXID" }
                                th { {state.tr("确认 / 状态", "Confs / Status")} }
                                th { "tx_key" }
                            }
                        }
                        tbody {
                            if history_list().is_empty() {
                                tr {
                                    td { colspan: "6", class: "empty-cell", {state.tr("点击上方「拉取当前钱包流水」从 wallet-rpc 加载", "Click Load Wallet History above")} }
                                }
                            } else {
                                for it in history_list().iter() {
                                    tr {
                                        td { span { class: if it.direction == "in" { "badge ok" } else { "badge warn" }, "{it.direction}" } }
                                        td { class: "mono", "{it.amount:.6} (fee {it.fee:.6})" }
                                        td { class: "mono", "{short_id(&it.address, 10, 8)}" }
                                        td { class: "mono", "{short_id(&it.txid, 10, 8)}" }
                                        td { "{it.confirmations} · {it.status}" }
                                        td {
                                            if !it.tx_key.is_empty() {
                                                button {
                                                    class: "btn sm",
                                                    r#type: "button",
                                                    onclick: {
                                                        let k = it.tx_key.clone();
                                                        move |_| {
                                                            if copy_secret_with_auto_clear(&k, 60) {
                                                                state.set_notice("info", state.tr("tx_key 已复制（60s 自动清空）", "tx_key copied (auto-clears in 60s)"));
                                                            }
                                                        }
                                                    },
                                                    "Copy tx_key"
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
            } else if history_tab() == HistoryTab::AllWalletsHistory {
                div { class: "table-wrap",
                    table { class: "table",
                        thead {
                            tr {
                                th { {state.tr("所属钱包", "Wallet")} }
                                th { {state.tr("方向", "Dir")} }
                                th { {state.tr("金额 (XMR)", "Amount")} }
                                th { {state.tr("对手方 / 内部标签", "Peer / Label")} }
                                th { "TXID" }
                                th { "tx_key" }
                            }
                        }
                        tbody {
                            if all_history_list().is_empty() {
                                tr {
                                    td { colspan: "6", class: "empty-cell", {state.tr("点击上方「拉取全部钱包汇总流水」聚合所有钱包记录", "Click Load All-Wallets History above")} }
                                }
                            } else {
                                for it in all_history_list().iter() {
                                    tr {
                                        td { strong { "{it.wallet_label}" } }
                                        td { span { class: if it.direction == "in" { "badge ok" } else { "badge warn" }, "{it.direction}" } }
                                        td { class: "mono", "{it.amount:.6}" }
                                        td {
                                            if !it.peer_label.is_empty() {
                                                span { class: "badge ok", "{it.peer_label}" }
                                                " "
                                            }
                                            span { class: "mono muted", "{short_id(&it.address, 8, 6)}" }
                                        }
                                        td { class: "mono", "{short_id(&it.txid, 10, 8)}" }
                                        td {
                                            if !it.tx_key.is_empty() {
                                                button {
                                                    class: "btn sm",
                                                    r#type: "button",
                                                    onclick: {
                                                        let k = it.tx_key.clone();
                                                        move |_| {
                                                            if copy_secret_with_auto_clear(&k, 60) {
                                                                state.set_notice("info", state.tr("tx_key 已复制（60s 自动清空）", "tx_key copied (60s clear)"));
                                                            }
                                                        }
                                                    },
                                                    "Copy"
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
            } else {
                div { class: "table-wrap",
                    table { class: "table",
                        thead {
                            tr {
                                th { {state.tr("类型", "Type")} }
                                th { {state.tr("金额", "Amount")} }
                                th { {state.tr("目标地址", "Destination")} }
                                th { "TX Hash" }
                                th { {state.tr("状态", "Status")} }
                            }
                        }
                        tbody {
                            if transactions.is_empty() {
                                tr {
                                    td { colspan: "5", class: "empty-cell", {state.tr("暂无本地交易记录", "No local transactions yet")} }
                                }
                            } else {
                                for tx in transactions.iter() {
                                    tr { key: "{tx.id}",
                                        td { class: "mono", "{tx.tx_type}" }
                                        td { class: "mono", "{tx.amount:.6} {tx.currency}" }
                                        td { class: "mono", "{short_id(&tx.to_address, 10, 8)}" }
                                        td { class: "mono", "{short_id(&tx.tx_hash, 10, 8)}" }
                                        td {
                                            span {
                                                class: if tx.status == "confirmed" { "badge ok" } else if tx.status == "failed" { "badge danger" } else { "badge warn" },
                                                "{tx.status}"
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

        if let Some((wid, wlbl, wnote)) = edit_wallet() {
            div { class: "modal-backdrop",
                dialog { class: "modal", open: true, aria_modal: "true",
                    h3 { {state.tr("编辑钱包标签与备注", "Edit Wallet Label & Note")} }
                    div { class: "field mb-sm",
                        label { {state.tr("标签", "Label")} }
                        input {
                            value: "{wlbl}",
                            oninput: {
                                let wid_c = wid.clone();
                                let wnote_c = wnote.clone();
                                move |e| edit_wallet.set(Some((wid_c.clone(), e.value(), wnote_c.clone())))
                            },
                        }
                    }
                    div { class: "field",
                        label { {state.tr("备注", "Note")} }
                        input {
                            value: "{wnote}",
                            oninput: {
                                let wid_c = wid.clone();
                                let wlbl_c = wlbl.clone();
                                move |e| edit_wallet.set(Some((wid_c.clone(), wlbl_c.clone(), e.value())))
                            },
                        }
                    }
                    div { class: "modal-actions",
                        button { class: "btn", r#type: "button", onclick: move |_| edit_wallet.set(None), {state.tr("取消", "Cancel")} }
                        button {
                            class: "btn primary",
                            r#type: "button",
                            onclick: {
                                let pid = project_id.clone();
                                move |_| {
                                    let pid_c = pid.clone();
                                    let wid_c = wid.clone();
                                    let lbl = wlbl.trim().to_string();
                                    let nt = wnote.trim().to_string();
                                    spawn(async move {
                                        match api_put_data::<UpdateWalletReq, UpdateResultData>(
                                            &format!("/api/projects/{pid_c}/wallets/{wid_c}"),
                                            &UpdateWalletReq {
                                                label: lbl,
                                                note: nt,
                                            },
                                        )
                                        .await
                                        {
                                            Ok(_) => {
                                                edit_wallet.set(None);
                                                state.load_trade_project(pid_c).await;
                                                state.set_notice("info", state.tr("钱包信息已更新", "Wallet updated"));
                                            }
                                            Err(e) => state.set_notice("error", e),
                                        }
                                    });
                                }
                            },
                            {state.tr("保存", "Save")}
                        }
                    }
                }
            }
        }

        if let Some(m) = mnemonic_data() {
            MnemonicDialog {
                state,
                data: m,
                on_close: move |_| mnemonic_data.set(None),
            }
        }
    }
}
