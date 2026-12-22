mod api;
mod state;
mod views;

use api::{api_post_empty, get_location_hash};
use dioxus::prelude::*;
use easyswapcash_local_shared::VaultStatus;
use gloo_timers::future::TimeoutFuture;
use state::{AppState, Lang, Tab};
use views::deploy::DeployView;
use views::node_pool::NodePoolView;
use views::principle::PrincipleView;
use views::swap_projects::SwapProjectsView;
use views::tasks_security::{SecurityLogsView, TaskCenterView};
use views::trade_zone::TradeZoneView;

const FAVICON: Asset = asset!("/assets/favicon.svg");
const MAIN_CSS: Asset = asset!("/assets/style.css");

fn main() {
    dioxus::launch(App);
}

#[component]
fn App() -> Element {
    let mut state = AppState::use_init();

    // 启动初始化：恢复语言偏好 + 解析 URL hash 路由 + 加载全局状态
    use_effect(move || {
        spawn(async move {
            if let Some(pref_lang) = state.load_ui_pref("lang").await {
                if pref_lang == "en" {
                    state.lang.set(Lang::En);
                } else {
                    state.lang.set(Lang::Zh);
                }
            }
            let (init_tab, init_pid) = Tab::from_hash(&get_location_hash());
            state.active_tab.set(init_tab);
            state.refresh_all().await;
            if let Some(pid) = init_pid {
                match init_tab {
                    Tab::SwapProjects => state.load_project(pid).await,
                    Tab::TradeZone => state.load_trade_project(pid).await,
                    _ => {}
                }
            }
        });
    });

    // 后台轮询 1：节点状态与同步进度（同步中每 5s，已同步每 20s）
    use_effect(move || {
        spawn(async move {
            loop {
                let fast = (state.node_status)()
                    .map(|n| !n.online || !n.synchronized)
                    .unwrap_or(true);
                TimeoutFuture::new(if fast { 5_000 } else { 20_000 }).await;
                state.refresh_node().await;
            }
        });
    });

    // 后台轮询 2：任务中心 + Wallet-RPC（有活跃任务或在任务页时每 3s，否则 15s）
    use_effect(move || {
        spawn(async move {
            loop {
                let busy = state.active_jobs_count() > 0 || (state.active_tab)() == Tab::Tasks;
                TimeoutFuture::new(if busy { 3_000 } else { 15_000 }).await;
                state.refresh_tasks().await;
            }
        });
    });

    // 后台轮询 3：保险库解锁倒计时（每 5s 本地递减并定期与后端对齐）
    use_effect(move || {
        spawn(async move {
            let mut ticks = 0u32;
            loop {
                TimeoutFuture::new(5_000).await;
                ticks = ticks.wrapping_add(1);
                let cur = (state.vault)();
                if cur.unlocked {
                    if cur.remaining_secs <= 5 || ticks.is_multiple_of(6) {
                        state.refresh_vault().await;
                    } else {
                        let mut next = cur;
                        next.remaining_secs = next.remaining_secs.saturating_sub(5);
                        state.vault.set(next);
                    }
                } else if ticks.is_multiple_of(12) {
                    state.refresh_vault().await;
                }
            }
        });
    });

    let active = (state.active_tab)();
    let vault_now = (state.vault)();
    let node_now = (state.node_status)();
    let current_lang = (state.lang)();
    let active_jobs = state.active_jobs_count();

    let page_title = match active {
        Tab::SwapProjects => state.tr("隐私资金流程管理", "Privacy Swap Projects"),
        Tab::TradeZone => state.tr("XMR 交易区与保险库", "XMR Trade Zone & Vault"),
        Tab::NodePool => state.tr("Monero 节点池与方案分析", "Monero Node Pool & Analysis"),
        Tab::Tasks => state.tr("后台任务中心与 Wallet-RPC", "Task Center & Wallet-RPC"),
        Tab::Security => state.tr("出站安全白名单与诊断日志", "Egress Security & Logs"),
        Tab::Deploy => state.tr("线上发布（编译机与发布机）", "Online Deployment"),
        Tab::Principle => state.tr("Monero 隐私原理与安全 SOP", "Privacy Principle & SOP"),
    };

    let skip_label = state.tr("跳到主要内容", "Skip to content");
    let subtitle = state.tr("四区硬隔离 · Monero 隐私中转台", "Four-Zone Isolation · Monero Relay");
    let nav_swap = state.tr("资金流程项目", "Swap Projects");
    let nav_trade = state.tr("XMR 交易区", "XMR Trade Zone");
    let nav_node = state.tr("节点监控与分析", "Nodes & Analysis");
    let nav_tasks = state.tr("任务中心", "Task Center");
    let nav_sec = state.tr("出站安全与日志", "Security & Logs");
    let nav_deploy = state.tr("线上发布", "Online Deploy");
    let nav_prin = state.tr("隐私原理与 SOP", "Privacy & SOP");
    let vault_locked_txt = state.tr("保险库已锁定", "Vault Locked");
    let vault_uninit_txt = state.tr("保险库未初始化", "Vault Uninitialized");
    let refresh_txt = state.tr("全局刷新", "Refresh");
    let dismiss_txt = state.tr("关闭", "Dismiss");
    let lock_now_txt = state.tr("立即锁定", "Lock");
    let rem_mins = (vault_now.remaining_secs / 60).max(1);

    let show_sync_banner = node_now.as_ref().is_some_and(|n| {
        n.online && !n.synchronized && n.target_height > 0 && !(state.sync_banner_dismissed)()
    });

    rsx! {
        document::Link { rel: "icon", r#type: "image/svg+xml", href: FAVICON }
        document::Stylesheet { href: MAIN_CSS }
        a { class: "skip-link", href: "#main-content", "{skip_label}" }
        div { class: "app-shell",
            aside { class: "sidebar", aria_label: "主导航",
                div { class: "brand",
                    h1 { "easySwapCash" }
                    small { "{subtitle}" }
                }
                nav { class: "nav-list",
                    button {
                        class: if active == Tab::SwapProjects { "nav-btn active" } else { "nav-btn" },
                        aria_current: if active == Tab::SwapProjects { "page" } else { "false" },
                        onclick: move |_| state.navigate(Tab::SwapProjects),
                        "{nav_swap}"
                    }
                    button {
                        class: if active == Tab::TradeZone { "nav-btn active" } else { "nav-btn" },
                        aria_current: if active == Tab::TradeZone { "page" } else { "false" },
                        onclick: move |_| state.navigate(Tab::TradeZone),
                        "{nav_trade}"
                    }
                    button {
                        class: if active == Tab::NodePool { "nav-btn active" } else { "nav-btn" },
                        aria_current: if active == Tab::NodePool { "page" } else { "false" },
                        onclick: move |_| state.navigate(Tab::NodePool),
                        "{nav_node}"
                    }
                    button {
                        class: if active == Tab::Tasks { "nav-btn active" } else { "nav-btn" },
                        aria_current: if active == Tab::Tasks { "page" } else { "false" },
                        onclick: move |_| state.navigate(Tab::Tasks),
                        span { class: "nav-row-inner",
                            span { "{nav_tasks}" }
                            if active_jobs > 0 {
                                span { class: "badge ok", "{active_jobs}" }
                            }
                        }
                    }
                    button {
                        class: if active == Tab::Security { "nav-btn active" } else { "nav-btn" },
                        aria_current: if active == Tab::Security { "page" } else { "false" },
                        onclick: move |_| state.navigate(Tab::Security),
                        "{nav_sec}"
                    }
                    button {
                        class: if active == Tab::Deploy { "nav-btn active" } else { "nav-btn" },
                        aria_current: if active == Tab::Deploy { "page" } else { "false" },
                        onclick: move |_| state.navigate(Tab::Deploy),
                        "{nav_deploy}"
                    }
                    button {
                        class: if active == Tab::Principle { "nav-btn active" } else { "nav-btn" },
                        aria_current: if active == Tab::Principle { "page" } else { "false" },
                        onclick: move |_| state.navigate(Tab::Principle),
                        "{nav_prin}"
                    }
                }
            }

            main { id: "main-content", class: "main-area",
                header { class: "topbar",
                    h2 { "{page_title}" }
                    div { class: "badge-row",
                        if let Some(ns) = node_now.clone() {
                            span {
                                class: if ns.online && ns.synchronized { "badge ok" } else if ns.online { "badge warn" } else { "badge danger" },
                                if ns.online {
                                    if current_lang == Lang::Zh {
                                        "节点: {ns.active_node} · #{ns.height}"
                                    } else {
                                        "Node: {ns.active_node} · #{ns.height}"
                                    }
                                } else if current_lang == Lang::Zh {
                                    "节点离线 · {ns.active_node}"
                                } else {
                                    "Node Offline · {ns.active_node}"
                                }
                            }
                        }
                        span {
                            class: if vault_now.unlocked { "badge ok" } else if vault_now.initialized { "badge warn" } else { "badge" },
                            if vault_now.unlocked {
                                if current_lang == Lang::Zh {
                                    "保险库已解锁（余 {rem_mins} 分钟）"
                                } else {
                                    "Vault Unlocked ({rem_mins}m left)"
                                }
                            } else if vault_now.initialized {
                                "{vault_locked_txt}"
                            } else {
                                "{vault_uninit_txt}"
                            }
                        }
                        if vault_now.unlocked {
                            button {
                                class: "btn sm",
                                r#type: "button",
                                onclick: move |_| {
                                    spawn(async move {
                                        if let Ok(v) = api_post_empty::<VaultStatus>("/api/vault/lock").await {
                                            state.vault.set(v);
                                            state.set_notice("info", state.tr("保险库已锁定", "Vault locked"));
                                        }
                                    });
                                },
                                "{lock_now_txt}"
                            }
                        }
                        button {
                            class: "btn sm",
                            r#type: "button",
                            onclick: move |_| {
                                let next = if current_lang == Lang::Zh { Lang::En } else { Lang::Zh };
                                state.lang.set(next);
                                let val = if next == Lang::En { "en" } else { "zh" }.to_string();
                                spawn(async move { state.save_ui_pref("lang", val).await; });
                            },
                            if current_lang == Lang::Zh { "EN" } else { "中文" }
                        }
                        button {
                            class: "btn sm",
                            r#type: "button",
                            onclick: move |_| {
                                spawn(async move { state.refresh_all().await; });
                            },
                            "{refresh_txt}"
                        }
                    }
                }

                if show_sync_banner {
                    if let Some(ns) = node_now {
                        div { class: "card sync-banner",
                            div { class: "card-header",
                                h3 {
                                    {state.tr("Monero 节点正在同步区块链", "Monero Node Syncing Blockchain")}
                                    " · {ns.progress:.2}%"
                                }
                                div { class: "actions-cell",
                                    button {
                                        class: "btn sm primary",
                                        r#type: "button",
                                        onclick: move |_| state.navigate(Tab::NodePool),
                                        {state.tr("查看节点池 / 切换已同步节点", "View Node Pool / Switch Node")}
                                    }
                                    button {
                                        class: "btn sm",
                                        r#type: "button",
                                        onclick: move |_| state.sync_banner_dismissed.set(true),
                                        {state.tr("暂忽略并继续浏览", "Dismiss & Continue")}
                                    }
                                }
                            }
                            progress { class: "sync-progress", value: "{ns.progress}", max: "100" }
                            p { class: "muted",
                                "{ns.active_node} · #{ns.height} / #{ns.target_height} · "
                                {state.tr("剩余区块", "Remaining")}
                                " {ns.target_height.saturating_sub(ns.height)} · "
                                {state.tr("节点同步完成后余额与转账结果将保持最新。", "Balances and transfers will be fully up-to-date once synced.")}
                            }
                        }
                    }
                }

                if let Some((kind, msg)) = (state.toast)() {
                    div {
                        class: if kind == "error" { "notice error" } else { "notice info" },
                        role: "status",
                        aria_live: "polite",
                        span { "{msg}" }
                        button {
                            class: "btn sm",
                            r#type: "button",
                            onclick: move |_| state.toast.set(None),
                            "{dismiss_txt}"
                        }
                    }
                }

                match active {
                    Tab::SwapProjects => rsx! { SwapProjectsView { state } },
                    Tab::TradeZone => rsx! { TradeZoneView { state } },
                    Tab::NodePool => rsx! { NodePoolView { state } },
                    Tab::Tasks => rsx! { TaskCenterView { state } },
                    Tab::Security => rsx! { SecurityLogsView { state } },
                    Tab::Deploy => rsx! { DeployView { state } },
                    Tab::Principle => rsx! { PrincipleView { state } },
                }
            }
        }
    }
}
