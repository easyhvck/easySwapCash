use crate::api::{
    api_delete_data, api_get_data, api_post_data, api_post_empty, api_put_data, build_txt_data_uri,
    copy_to_clipboard, encode_query_component, set_location_hash, short_id,
};
use crate::state::AppState;
use dioxus::prelude::*;
use easyswapcash_local_shared::{
    AsyncJobData, CashoutQuoteData, CreateCleanWalletsReq, DestroyProjectData, ProjectDetailData,
    RefreshTxStatusData, SetUsdtAddressReq, SplitAllocation, SplitTransferReq, StartSwapReq,
    SwapOrderData, SwapPriceData, Transaction, UsdtBalanceData, Wallet, XmrSendReq,
};
use std::collections::HashMap;

/// 生成非均匀、非整数的随机分配份额（避免等分或凑整的金额指纹）
fn compute_non_uniform_split(total_xmr: f64, count: usize) -> Vec<f64> {
    if count == 0 || !total_xmr.is_finite() || total_xmr <= 0.0 {
        return Vec::new();
    }
    if count == 1 {
        return vec![(total_xmr * 0.995 * 10_000.0).floor() / 10_000.0];
    }
    // 预留少量网络费余量，按黄金比例抖动构造非均匀权重（避免整数和等分）
    let usable = (total_xmr - 0.0005 * (count as f64)).max(total_xmr * 0.96).max(0.0);
    let mut weights = Vec::with_capacity(count);
    for i in 0..count {
        let phase = ((i as f64) * 0.618_03 + 0.37).fract();
        weights.push(0.55 + phase * 0.9);
    }
    let wsum: f64 = weights.iter().sum();
    let mut out = Vec::with_capacity(count);
    for w in weights {
        let raw = usable * (w / wsum);
        // 保留 4 位小数且故意加一个微小非零尾数避免凑整
        let rounded = ((raw * 10_000.0).floor() / 10_000.0).max(0.0001);
        out.push(rounded);
    }
    out
}

#[component]
pub fn SwapStepContent(
    mut state: AppState,
    detail: ProjectDetailData,
    mut step: Signal<u8>,
) -> Element {
    let project_id = detail.project.id.clone();
    let wallets = detail.wallets.clone();
    let transactions = detail.transactions.clone();
    let swap_cfg = (state.swap_config)();

    let usdt_wallet = wallets.iter().find(|w| w.wallet_type == "usdt_trc20").cloned();
    let dirty_wallet = wallets.iter().find(|w| w.wallet_type == "xmr_dirty").cloned();
    let clean_wallets: Vec<Wallet> = wallets
        .iter()
        .filter(|w| w.wallet_type == "xmr_clean")
        .cloned()
        .collect();

    // Step 1 state
    let mut usdt_addr_input = use_signal(|| {
        usdt_wallet
            .as_ref()
            .map(|w| w.address.clone())
            .unwrap_or_default()
    });
    let mut usdt_info = use_signal(|| Option::<UsdtBalanceData>::None);
    let mut quote_from = use_signal(|| String::from("USDTTRC"));
    let mut quote_to = use_signal(|| String::from("XMR"));
    let mut quote_amount = use_signal(|| String::from("100"));
    let mut quote_res = use_signal(|| Option::<SwapPriceData>::None);
    let mut swap_order = use_signal(|| Option::<SwapOrderData>::None);

    // Step 2 state
    let mut clean_count = use_signal(|| String::from("3"));
    let mut split_inputs = use_signal(HashMap::<String, String>::new);
    let mut split_sweep_id = use_signal(|| Option::<String>::None);

    // Step 3 state
    let mut cashout_providers = use_signal(HashMap::<String, String>::new);
    let mut cashout_addrs = use_signal(HashMap::<String, String>::new);
    let mut cashout_amts = use_signal(HashMap::<String, String>::new);
    let mut cashout_sweeps = use_signal(HashMap::<String, bool>::new);
    let mut cashout_quotes = use_signal(HashMap::<String, CashoutQuoteData>::new);
    let mut cashout_confirm = use_signal(|| Option::<(String, String, String, f64, bool)>::None);

    // Step 4 state
    let mut confirm_destroy = use_signal(|| false);

    let dirty_unlocked = dirty_wallet
        .as_ref()
        .map(|w| w.unlocked_balance)
        .unwrap_or(0.0);
    let dirty_id = dirty_wallet.as_ref().map(|w| w.id.clone());

    let planned_sum: f64 = clean_wallets
        .iter()
        .filter(|w| split_sweep_id().as_deref() != Some(w.id.as_str()))
        .filter_map(|w| split_inputs().get(&w.id).and_then(|s| s.trim().parse::<f64>().ok()))
        .filter(|v| *v > 0.0)
        .sum();

    let audit_json = serde_json::to_string_pretty(&detail).unwrap_or_default();
    let audit_href = build_txt_data_uri(&audit_json);
    let audit_filename = format!("easyswapcash-audit-{}.json", short_id(&project_id, 8, 0));

    rsx! {
        // ═══ STEP 1: USDT 登记 + 源 XMR 钱包 + 入口兑换 ═══
        if step() == 1 {
            div { class: "card",
                h3 { {state.tr("步骤 1A：登记 USDT-TRC20 监控地址并查询余额/链上入账", "Step 1A: Register USDT-TRC20 Address & Sync")} }
                form {
                    class: "form-row mb-sm",
                    onsubmit: {
                        let pid = project_id.clone();
                        move |e| {
                            e.prevent_default();
                            let pid_c = pid.clone();
                            let addr = usdt_addr_input().trim().to_string();
                            spawn(async move {
                                match api_put_data::<SetUsdtAddressReq, Wallet>(
                                    &format!("/api/projects/{pid_c}/usdt-address"),
                                    &SetUsdtAddressReq { address: addr, label: None },
                                )
                                .await
                                {
                                    Ok(_) => {
                                        state.load_project(pid_c).await;
                                        state.set_notice("info", state.tr("USDT-TRC20 地址已登记", "USDT-TRC20 address saved"));
                                    }
                                    Err(err) => state.set_notice("error", err),
                                }
                            });
                        }
                    },
                    div { class: "field",
                        label { {state.tr("TRC20 (TRON) 地址（T 开头 34 位，仅用于只读余额与入账监控）", "TRON TRC20 Address (T..., read-only monitoring)")} }
                        input {
                            value: "{usdt_addr_input()}",
                            placeholder: "T...",
                            oninput: move |e| usdt_addr_input.set(e.value()),
                        }
                    }
                    button { class: "btn primary", r#type: "submit", {state.tr("保存 USDT 地址", "Save USDT Address")} }
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: {
                            let pid = project_id.clone();
                            move |_| {
                                let pid_c = pid.clone();
                                spawn(async move {
                                    match api_get_data::<UsdtBalanceData>(&format!("/api/projects/{pid_c}/usdt-balance")).await {
                                        Ok(u) => {
                                            usdt_info.set(Some(u));
                                            state.load_project(pid_c).await;
                                        }
                                        Err(e) => state.set_notice("error", e),
                                    }
                                });
                            }
                        },
                        {state.tr("同步 USDT 余额与入账", "Sync USDT & Deposits")}
                    }
                }
                if let Some(u) = usdt_info() {
                    div { class: "quote-box",
                        {format!("USDT-TRC20 ({}) · {:.2} USDT ({})", u.address, u.balance, if u.synced { "TronGrid OK" } else { &u.note })}
                    }
                }
            }

            div { class: "card",
                div { class: "card-header",
                    h3 { {state.tr("步骤 1B：生成源 XMR 钱包并通过无 KYC 服务商换入 XMR", "Step 1B: Source XMR Wallet & Entry Swap")} }
                    div { class: "actions-cell",
                        if dirty_wallet.is_none() {
                            button {
                                class: "btn primary",
                                r#type: "button",
                                onclick: {
                                    let pid = project_id.clone();
                                    move |_| {
                                        let pid_c = pid.clone();
                                        spawn(async move {
                                            match api_post_empty::<AsyncJobData>(&format!("/api/projects/{pid_c}/dirty-wallet")).await {
                                                Ok(job) => {
                                                    state.set_notice("info", job.message);
                                                    state.watch_async_job(job.job_id, pid_c, false);
                                                }
                                                Err(e) => state.set_notice("error", e),
                                            }
                                        });
                                    }
                                },
                                {state.tr("生成源 XMR 钱包", "Generate Source XMR Wallet")}
                            }
                        }
                        button { class: "btn", r#type: "button", onclick: move |_| step.set(2), {state.tr("下一步：拆分 →", "Next: Split →")} }
                    }
                }
                if let Some(ref dw) = dirty_wallet {
                    div { class: "quote-box",
                        div { strong { {state.tr("源 XMR 收款地址（提供给入口兑换商）：", "Source XMR Address (give to entry swap):")} } }
                        div { class: "mono mt-sm", "{dw.address}" }
                        div { class: "actions-cell mt-sm",
                            button {
                                class: "btn sm",
                                r#type: "button",
                                onclick: {
                                    let addr = dw.address.clone();
                                    move |_| {
                                        if copy_to_clipboard(&addr) {
                                            state.set_notice("info", state.tr("源钱包地址已复制", "Source address copied"));
                                        }
                                    }
                                },
                                {state.tr("复制地址", "Copy Address")}
                            }
                            span { class: "muted", {format!("Balance: {:.6} XMR · Unlocked: {:.6} XMR", dw.balance, dw.unlocked_balance)} }
                        }
                    }
                }

                div { class: "section-title", {state.tr("推荐无 KYC 兑换商入口 & FixedFloat 实时报价/下单", "No-KYC Swap Providers & FixedFloat API")} }
                div { class: "provider-list",
                    for p in swap_cfg.swap.iter() {
                        a { class: "provider-link", href: "{p.url}", target: "_blank", rel: "noopener noreferrer", "{p.name}" }
                    }
                }
                div { class: "form-row mt-sm",
                    div { class: "field compact",
                        label { {state.tr("卖出币种", "From")} }
                        input { value: "{quote_from()}", oninput: move |e| quote_from.set(e.value()) }
                    }
                    div { class: "field compact",
                        label { {state.tr("买入币种", "To")} }
                        input { value: "{quote_to()}", oninput: move |e| quote_to.set(e.value()) }
                    }
                    div { class: "field compact",
                        label { {state.tr("数量", "Amount")} }
                        input { value: "{quote_amount()}", oninput: move |e| quote_amount.set(e.value()) }
                    }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        onclick: move |_| {
                            let f = encode_query_component(&quote_from());
                            let t = encode_query_component(&quote_to());
                            let a = quote_amount().trim().parse::<f64>().unwrap_or(100.0);
                            spawn(async move {
                                match api_get_data::<SwapPriceData>(&format!("/api/swap/price?from={f}&to={t}&amount={a}")).await {
                                    Ok(q) => quote_res.set(Some(q)),
                                    Err(e) => state.set_notice("error", e),
                                }
                            });
                        },
                        {state.tr("查询报价", "Get Quote")}
                    }
                    if swap_cfg.fixedfloat_configured {
                        button {
                            class: "btn sm primary",
                            r#type: "button",
                            onclick: {
                                let pid = project_id.clone();
                                move |_| {
                                    let pid_c = pid.clone();
                                    let a = quote_amount().trim().parse::<f64>().unwrap_or(100.0);
                                    let f = quote_from();
                                    let t = quote_to();
                                    spawn(async move {
                                        match api_post_data::<StartSwapReq, SwapOrderData>(
                                            &format!("/api/projects/{pid_c}/start-swap"),
                                            &StartSwapReq { amount: Some(a), from_ccy: Some(f), to_ccy: Some(t) },
                                        )
                                        .await
                                        {
                                            Ok(ord) => {
                                                swap_order.set(Some(ord));
                                                state.load_project(pid_c).await;
                                                state.set_notice("info", state.tr("FixedFloat 订单已创建", "FixedFloat order created"));
                                            }
                                            Err(e) => state.set_notice("error", e),
                                        }
                                    });
                                }
                            },
                            {state.tr("FixedFloat 创建订单", "Create FixedFloat Order")}
                        }
                    }
                }
                if let Some(q) = quote_res() {
                    div { class: "quote-box",
                        div { "Mode: {q.mode} · {q.note}" }
                        if let (Some(f), Some(t)) = (q.from, q.to) {
                            div { class: "mono", "{f.amount} {f.code} ≈ {t.amount} {t.code} (rate {f.rate})" }
                        }
                    }
                }
                if let Some(ord) = swap_order() {
                    div { class: "quote-box",
                        div { strong { "Order {ord.id} · Status: {ord.status}" } }
                        if let Some(ref f) = ord.from {
                            div { class: "mono", "Deposit {f.amount} {f.code} → {f.address}" }
                        }
                        button {
                            class: "btn sm mt-sm",
                            r#type: "button",
                            onclick: {
                                let pid = project_id.clone();
                                let oid = ord.id.clone();
                                let tok = ord.token;
                                move |_| {
                                    let pid_c = pid.clone();
                                    let url = format!(
                                        "/api/projects/{pid_c}/swap-status/{}/{}",
                                        encode_query_component(&oid),
                                        encode_query_component(&tok)
                                    );
                                    spawn(async move {
                                        match api_get_data::<SwapOrderData>(&url).await {
                                            Ok(next) => swap_order.set(Some(next)),
                                            Err(e) => state.set_notice("error", e),
                                        }
                                    });
                                }
                            },
                            {state.tr("刷新订单状态", "Refresh Order Status")}
                        }
                    }
                }
            }
        }

        // ═══ STEP 2: 批量生成目标钱包 + 非均匀随机拆分 ═══
        if step() == 2 {
            div { class: "card",
                h3 { {state.tr("步骤 2：生成目标 XMR 钱包并执行非均匀拆分转账（含 30-180s 时间去关联）", "Step 2: Target XMR Wallets & Non-Uniform Split (30-180s Decorrelation)")} }
                div { class: "form-row mb-sm",
                    div { class: "field compact",
                        label { {state.tr("新增目标钱包数 (1-20)", "New Target Wallets (1-20)")} }
                        input { value: "{clean_count()}", oninput: move |e| clean_count.set(e.value()) }
                    }
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: {
                            let pid = project_id.clone();
                            move |_| {
                                let pid_c = pid.clone();
                                let c = clean_count().trim().parse::<u32>().unwrap_or(3).clamp(1, 20);
                                spawn(async move {
                                    match api_post_data::<CreateCleanWalletsReq, AsyncJobData>(
                                        &format!("/api/projects/{pid_c}/clean-wallets"),
                                        &CreateCleanWalletsReq { count: c },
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
                        {state.tr("批量生成目标钱包", "Generate Target Wallets")}
                    }
                    if !clean_wallets.is_empty() && dirty_unlocked > 0.0 {
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: {
                                let cws = clean_wallets.clone();
                                move |_| {
                                    let shares = compute_non_uniform_split(dirty_unlocked, cws.len());
                                    let mut map = HashMap::new();
                                    let last_idx = cws.len().saturating_sub(1);
                                    for (i, w) in cws.iter().enumerate() {
                                        if i == last_idx && cws.len() > 1 {
                                            split_sweep_id.set(Some(w.id.clone()));
                                        } else if let Some(amt) = shares.get(i) {
                                            map.insert(w.id.clone(), format!("{amt:.4}"));
                                        }
                                    }
                                    split_inputs.set(map);
                                    state.set_notice("info", state.tr("已填充非均匀随机拆分金额（最后一笔设为扫空）", "Filled non-uniform random split (last target Sweep All)"));
                                }
                            },
                            {state.tr("智能非均匀随机分配", "Auto Non-Uniform Split")}
                        }
                    }
                }

                if !clean_wallets.is_empty() {
                    p { class: "muted mb-sm",
                        {format!("{}: {dirty_unlocked:.6} XMR · {}: {planned_sum:.6} XMR", state.tr("源钱包可用余额", "Source Unlocked"), state.tr("已填固定总额", "Planned Fixed Sum"))}
                    }
                    div { class: "table-wrap mb-sm",
                        table { class: "table",
                            thead {
                                tr {
                                    th { {state.tr("目标钱包", "Target Wallet")} }
                                    th { {state.tr("拆分金额 (XMR)", "Split Amount (XMR)")} }
                                    th { {state.tr("扫空剩余", "Sweep Remaining")} }
                                }
                            }
                            tbody {
                                for cw in clean_wallets.iter() {
                                    {
                                        let wid = cw.id.clone();
                                        let is_sw = split_sweep_id().as_deref() == Some(wid.as_str());
                                        let val = split_inputs().get(&wid).cloned().unwrap_or_default();
                                        rsx! {
                                            tr { key: "{cw.id}",
                                                td {
                                                    strong { "{cw.label}" }
                                                    div { class: "mono muted", "{short_id(&cw.address, 10, 8)}" }
                                                }
                                                td {
                                                    input {
                                                        value: "{val}",
                                                        disabled: is_sw,
                                                        placeholder: "0.3712",
                                                        oninput: {
                                                            let wid_c = wid.clone();
                                                            move |e| {
                                                                let mut m = split_inputs();
                                                                m.insert(wid_c.clone(), e.value());
                                                                split_inputs.set(m);
                                                            }
                                                        },
                                                    }
                                                }
                                                td {
                                                    label { class: "check-row",
                                                        input {
                                                            r#type: "checkbox",
                                                            checked: is_sw,
                                                            onchange: {
                                                                let wid_c = wid;
                                                                move |e| {
                                                                    if e.checked() {
                                                                        split_sweep_id.set(Some(wid_c.clone()));
                                                                    } else if split_sweep_id().as_deref() == Some(wid_c.as_str()) {
                                                                        split_sweep_id.set(None);
                                                                    }
                                                                }
                                                            },
                                                        }
                                                        "Sweep All"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "actions-cell",
                        button {
                            class: "btn primary",
                            r#type: "button",
                            onclick: {
                                let pid = project_id.clone();
                                let from_id = dirty_id;
                                let cws = clean_wallets.clone();
                                move |_| {
                                    let pid_c = pid.clone();
                                    let inputs = split_inputs();
                                    let sw_id = split_sweep_id();
                                    let mut allocs = Vec::new();
                                    for cw in &cws {
                                        if sw_id.as_deref() == Some(cw.id.as_str()) {
                                            continue;
                                        }
                                        if let Some(raw) = inputs.get(&cw.id) {
                                            if let Ok(a) = raw.trim().parse::<f64>() {
                                                if a > 0.0 {
                                                    allocs.push(SplitAllocation {
                                                        wallet_id: cw.id.clone(),
                                                        amount: a,
                                                        sweep: false,
                                                    });
                                                }
                                            }
                                        }
                                    }
                                    if let Some(sw) = sw_id {
                                        allocs.push(SplitAllocation {
                                            wallet_id: sw,
                                            amount: 0.0,
                                            sweep: true,
                                        });
                                    }
                                    if allocs.is_empty() {
                                        state.set_notice("error", state.tr("请至少为一个目标钱包填写金额或勾选 Sweep All", "Enter at least one amount or Sweep All"));
                                        return;
                                    }
                                    let fid = from_id.clone();
                                    spawn(async move {
                                        match api_post_data::<SplitTransferReq, AsyncJobData>(
                                            &format!("/api/projects/{pid_c}/split-transfer"),
                                            &SplitTransferReq {
                                                allocations: allocs,
                                                from_wallet_id: fid,
                                            },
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
                            {state.tr("执行后台拆分转账（含时间去关联）", "Run Background Split Transfer")}
                        }
                        button { class: "btn", r#type: "button", onclick: move |_| step.set(3), {state.tr("进入步骤 3：分批兑出 →", "Next: Cashout →")} }
                    }
                }
            }
        }

        // ═══ STEP 3: 分批独立兑出 ═══
        if step() == 3 {
            div { class: "card",
                div { class: "card-header",
                    h3 { {state.tr("步骤 3：目标钱包错峰分批兑出（间隔 >= 24h · 轮换不同服务商）", "Step 3: Staggered Cashout (24h+ apart · Rotate Providers)")} }
                    button { class: "btn sm", r#type: "button", onclick: move |_| step.set(4), {state.tr("进入步骤 4：审计与销毁 →", "Next: Audit & Destroy →")} }
                }
                if clean_wallets.is_empty() {
                    p { class: "muted", {state.tr("尚未生成目标钱包，请先返回步骤 2 创建并拆分资金。", "No target wallets yet. Return to Step 2.")} }
                } else {
                    for cw in clean_wallets.iter() {
                        {
                            let wid = cw.id.clone();
                            let chosen_prov = cashout_providers().get(&wid).cloned().unwrap_or_default();
                            let dup_provider = !chosen_prov.is_empty()
                                && cashout_providers()
                                    .iter()
                                    .filter(|(k, v)| *k != &wid && *v == &chosen_prov)
                                    .count()
                                    > 0;
                            let prov_url = swap_cfg
                                .swap
                                .iter()
                                .find(|p| p.name == chosen_prov)
                                .map(|p| p.url.clone());
                            let to_addr_val = cashout_addrs().get(&wid).cloned().unwrap_or_default();
                            let amt_val = cashout_amts().get(&wid).cloned().unwrap_or_default();
                            let sweep_val = cashout_sweeps().get(&wid).copied().unwrap_or(true);
                            let quote_opt = cashout_quotes().get(&wid).cloned();
                            rsx! {
                                div { class: "wallet-card mb-sm", key: "{cw.id}",
                                    div { class: "card-header",
                                        strong { "{cw.label} ({cw.balance:.6} / unlocked {cw.unlocked_balance:.6} XMR)" }
                                        div { class: "actions-cell",
                                            if let Some(url) = prov_url {
                                                a { class: "provider-link", href: "{url}", target: "_blank", rel: "noopener noreferrer", "Open {chosen_prov} ↗" }
                                            }
                                            button {
                                                class: "btn sm",
                                                r#type: "button",
                                                onclick: {
                                                    let pid = project_id.clone();
                                                    let wid_c = wid.clone();
                                                    move |_| {
                                                        let pid_c = pid.clone();
                                                        let wid_c2 = wid_c.clone();
                                                        spawn(async move {
                                                            match api_get_data::<CashoutQuoteData>(&format!("/api/projects/{pid_c}/wallets/{wid_c2}/cashout-quote")).await {
                                                                Ok(q) => {
                                                                    let mut m = cashout_quotes();
                                                                    m.insert(wid_c2, q);
                                                                    cashout_quotes.set(m);
                                                                }
                                                                Err(e) => state.set_notice("error", e),
                                                            }
                                                        });
                                                    }
                                                },
                                                {state.tr("精确兑出报价", "Exact Quote")}
                                            }
                                        }
                                    }
                                    if dup_provider {
                                        div { class: "notice error",
                                            {format!("{} ({chosen_prov})", state.tr("隐私警告：该服务商已被另一目标钱包选用，建议更换不同服务商！", "Privacy warning: provider already used by another wallet!"))}
                                        }
                                    }
                                    if let Some(q) = quote_opt {
                                        div { class: "quote-box mb-sm",
                                            div {
                                                strong { {format!("{}: {:.6} XMR", state.tr("建议下单金额", "Suggested Order"), q.receive)} }
                                                {format!(" · Fee: {:.6} · Left: {:.6} · {}", q.fee, q.left_in_wallet, if q.provisional { "Provisional (Locked)" } else { "Exact (Unlocked)" })}
                                            }
                                            div { class: "muted", "{q.note}" }
                                            button {
                                                class: "btn sm mt-sm",
                                                r#type: "button",
                                                onclick: {
                                                    let wid_c = wid.clone();
                                                    let rec = q.receive;
                                                    move |_| {
                                                        let mut ma = cashout_amts();
                                                        ma.insert(wid_c.clone(), format!("{rec:.6}"));
                                                        cashout_amts.set(ma);
                                                        let mut ms = cashout_sweeps();
                                                        ms.insert(wid_c.clone(), false);
                                                        cashout_sweeps.set(ms);
                                                    }
                                                },
                                                {state.tr("应用建议下单金额", "Apply Suggested Amount")}
                                            }
                                        }
                                    }
                                    div { class: "form-row",
                                        div { class: "field compact",
                                            label { {state.tr("兑换服务商", "Provider")} }
                                            select {
                                                value: "{chosen_prov}",
                                                onchange: {
                                                    let wid_c = wid.clone();
                                                    move |e| {
                                                        let mut m = cashout_providers();
                                                        m.insert(wid_c.clone(), e.value());
                                                        cashout_providers.set(m);
                                                    }
                                                },
                                                option { value: "", {state.tr("请选择...", "Select...")} }
                                                for p in swap_cfg.swap.iter() {
                                                    option { value: "{p.name}", "{p.name}" }
                                                }
                                            }
                                        }
                                        div { class: "field",
                                            label { {state.tr("服务商 XMR 充值地址", "Provider XMR Deposit Address")} }
                                            input {
                                                value: "{to_addr_val}",
                                                placeholder: "4... or 8...",
                                                oninput: {
                                                    let wid_c = wid.clone();
                                                    move |e| {
                                                        let mut m = cashout_addrs();
                                                        m.insert(wid_c.clone(), e.value());
                                                        cashout_addrs.set(m);
                                                    }
                                                },
                                            }
                                        }
                                        div { class: "field compact",
                                            label { {state.tr("金额 (XMR)", "Amount")} }
                                            input {
                                                value: "{amt_val}",
                                                disabled: sweep_val,
                                                placeholder: "Sweep All",
                                                oninput: {
                                                    let wid_c = wid.clone();
                                                    move |e| {
                                                        let mut m = cashout_amts();
                                                        m.insert(wid_c.clone(), e.value());
                                                        cashout_amts.set(m);
                                                    }
                                                },
                                            }
                                        }
                                        label { class: "check-row",
                                            input {
                                                r#type: "checkbox",
                                                checked: sweep_val,
                                                onchange: {
                                                    let wid_c = wid.clone();
                                                    move |e| {
                                                        let mut m = cashout_sweeps();
                                                        m.insert(wid_c.clone(), e.checked());
                                                        cashout_sweeps.set(m);
                                                    }
                                                },
                                            }
                                            {state.tr("扫空", "Sweep")}
                                        }
                                        button {
                                            class: "btn sm primary",
                                            r#type: "button",
                                            onclick: {
                                                let wid_c = wid;
                                                let lbl = cw.label.clone();
                                                let addr_c = to_addr_val;
                                                let amt_f = amt_val.trim().parse::<f64>().unwrap_or(0.0);
                                                move |_| cashout_confirm.set(Some((wid_c.clone(), lbl.clone(), addr_c.clone(), amt_f, sweep_val)))
                                            },
                                            {state.tr("发起兑出", "Cash Out")}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some((wid, lbl, addr, amt, sw)) = cashout_confirm() {
                div { class: "modal-backdrop",
                    dialog { class: "modal", open: true, aria_modal: "true",
                        h3 { {format!("{} · {lbl}", state.tr("确认广播兑出转账", "Confirm Cashout Transfer"))} }
                        div { class: "stat-list",
                            div { class: "mono", "To: {addr}" }
                            div {
                                if sw {
                                    "Mode: Sweep All"
                                } else {
                                    "Amount: {amt:.6} XMR"
                                }
                            }
                        }
                        div { class: "modal-actions",
                            button { class: "btn", r#type: "button", onclick: move |_| cashout_confirm.set(None), {state.tr("取消", "Cancel")} }
                            button {
                                class: "btn danger-solid",
                                r#type: "button",
                                onclick: {
                                    let pid = project_id.clone();
                                    move |_| {
                                        let pid_c = pid.clone();
                                        let wid_c = wid.clone();
                                        let addr_c = addr.clone();
                                        cashout_confirm.set(None);
                                        spawn(async move {
                                            match api_post_data::<XmrSendReq, Transaction>(
                                                &format!("/api/projects/{pid_c}/xmr-send"),
                                                &XmrSendReq {
                                                    wallet_id: wid_c,
                                                    to_address: addr_c,
                                                    amount: amt,
                                                    sweep: sw,
                                                    tx_type: Some("xmr_cashout".to_string()),
                                                },
                                            )
                                            .await
                                            {
                                                Ok(tx) => {
                                                    state.load_project(pid_c).await;
                                                    state.set_notice("info", format!("Cashout TX: {}", tx.tx_hash));
                                                }
                                                Err(e) => state.set_notice("error", e),
                                            }
                                        });
                                    }
                                },
                                {state.tr("确认广播", "Confirm Broadcast")}
                            }
                        }
                    }
                }
            }
        }

        // ═══ STEP 4: 流水审计与安全销毁 ═══
        if step() == 4 {
            div { class: "card",
                div { class: "card-header",
                    h3 { {format!("{} ({})", state.tr("步骤 4：交易台账审计、导出与安全销毁", "Step 4: Audit Ledger, Export & Secure Destroy"), transactions.len())} }
                    div { class: "actions-cell",
                        button {
                            class: "btn sm",
                            r#type: "button",
                            onclick: {
                                let pid = project_id.as_str().to_string();
                                move |_| {
                                    let pid_c = pid.clone();
                                    spawn(async move {
                                        match api_post_empty::<RefreshTxStatusData>(&format!("/api/projects/{pid_c}/tx-status")).await {
                                            Ok(res) => {
                                                state.load_project(pid_c).await;
                                                state.set_notice("info", format!("Checked {} pending txs, {} updated (#{})", res.checked, res.updated, res.daemon_height));
                                            }
                                            Err(e) => state.set_notice("error", e),
                                        }
                                    });
                                }
                            },
                            {state.tr("刷新链上确认状态", "Refresh On-Chain Status")}
                        }
                        a {
                            class: "btn sm",
                            href: "{audit_href}",
                            download: "{audit_filename}",
                            {state.tr("导出审计 JSON", "Export Audit JSON")}
                        }
                        button {
                            class: "btn sm danger",
                            r#type: "button",
                            onclick: move |_| confirm_destroy.set(true),
                            {state.tr("安全销毁本项目", "Secure Destroy Project")}
                        }
                    }
                }
                div { class: "table-wrap",
                    table { class: "table",
                        thead {
                            tr {
                                th { {state.tr("时间", "Time")} }
                                th { {state.tr("类型", "Type")} }
                                th { {state.tr("金额", "Amount")} }
                                th { {state.tr("目标地址", "To")} }
                                th { "TX Hash" }
                                th { {state.tr("状态", "Status")} }
                            }
                        }
                        tbody {
                            if transactions.is_empty() {
                                tr {
                                    td { colspan: "6", class: "empty-cell", {state.tr("暂无交易记录", "No transactions recorded yet")} }
                                }
                            } else {
                                for tx in transactions.iter() {
                                    tr { key: "{tx.id}",
                                        td { class: "muted", "{tx.created_at}" }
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

            if confirm_destroy() {
                div { class: "modal-backdrop",
                    dialog { class: "modal", open: true, aria_modal: "true",
                        h3 { {state.tr("确认永久安全销毁本项目？", "Permanently Destroy This Project?")} }
                        p { class: "muted",
                            {state.tr(
                                "将先关闭对应 wallet-rpc 钱包句柄，再用随机数据覆写擦除所有本地钱包文件并删除数据库记录。请确保所有资金已到账且必要助记词已离线备份！",
                                "This closes open wallet handles, overwrites/wipes all wallet files on disk, and deletes all DB records. Confirm all funds arrived and seeds are backed up!",
                            )}
                        }
                        div { class: "modal-actions",
                            button { class: "btn", r#type: "button", onclick: move |_| confirm_destroy.set(false), {state.tr("取消", "Cancel")} }
                            button {
                                class: "btn danger-solid",
                                r#type: "button",
                                onclick: {
                                    let pid = project_id.as_str().to_string();
                                    move |_| {
                                        let pid_c = pid.clone();
                                        confirm_destroy.set(false);
                                        spawn(async move {
                                            match api_delete_data::<DestroyProjectData>(&format!("/api/projects/{pid_c}")).await {
                                                Ok(res) => {
                                                    state.selected_project.set(None);
                                                    set_location_hash("swap");
                                                    state.refresh_all().await;
                                                    state.set_notice("info", format!("Project destroyed ({} files wiped)", res.erased_files));
                                                }
                                                Err(e) => state.set_notice("error", e),
                                            }
                                        });
                                    }
                                },
                                {state.tr("确认永久销毁", "Confirm Permanent Destroy")}
                            }
                        }
                    }
                }
            }
        }
    }
}
