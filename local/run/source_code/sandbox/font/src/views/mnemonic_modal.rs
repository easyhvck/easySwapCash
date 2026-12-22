use crate::api::{build_txt_data_uri, copy_secret_with_auto_clear, copy_to_clipboard};
use crate::state::AppState;
use dioxus::prelude::*;
use easyswapcash_local_shared::MnemonicExportData;

#[component]
pub fn MnemonicDialog(
    state: AppState,
    data: MnemonicExportData,
    on_close: EventHandler<()>,
) -> Element {
    let mut revealed = use_signal(|| false);
    let words: Vec<String> = data
        .mnemonic
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let backup_txt = format!(
        "EasySwapCash Monero Wallet Backup\nLabel: {}\nWallet ID: {}\nAddress: {}\nRestore Height: {}\nMnemonic ({} words):\n{}\n",
        data.label,
        data.wallet_id,
        data.address,
        data.restore_height,
        words.len(),
        data.mnemonic
    );
    let download_href = build_txt_data_uri(&backup_txt);
    let download_name = format!(
        "xmr-backup-{}.txt",
        data.wallet_id.chars().take(8).collect::<String>()
    );
    let mnemonic_for_copy = data.mnemonic.clone();
    let addr_for_copy = data.address.clone();

    let title_prefix = state.tr("助记词安全备份", "Secure Mnemonic Backup");
    let warn_text = state.tr(
        "请离线抄写或保存为加密文件；切勿截图、上传云盘或通过聊天工具发送。默认模糊遮罩以防肩窥，复制后 60 秒自动清空剪贴板。",
        "Write down offline or save in encrypted storage. Never screenshot or upload. Masked by default; clipboard auto-clears 60s after copy.",
    );

    rsx! {
        div { class: "modal-backdrop",
            dialog { class: "modal", open: true, aria_modal: "true", aria_labelledby: "mnemonic-modal-title",
                h3 { id: "mnemonic-modal-title", "{title_prefix} · {data.label}" }
                p { class: "muted mb-sm", "{warn_text}" }
                div { class: "stat-list",
                    div { class: "muted", {state.tr("钱包地址：", "Wallet Address:")} }
                    div { class: "mono", "{data.address}" }
                    div { class: "muted",
                        {state.tr("恢复区块高度（Restore Height）：", "Restore Height: ")}
                        strong { class: "mono", "{data.restore_height}" }
                    }
                }
                if !words.is_empty() {
                    div { class: if revealed() { "word-grid" } else { "word-grid mnemonic-masked" },
                        for (idx, word) in words.iter().enumerate() {
                            div { class: "word-chip", key: "{idx}",
                                span { class: "idx", "{idx + 1}." }
                                span { "{word}" }
                            }
                        }
                    }
                } else {
                    div {
                        class: if revealed() { "secret-box" } else { "secret-box mnemonic-masked" },
                        "{data.mnemonic}"
                    }
                }
                div { class: "actions-cell mt-sm",
                    button {
                        class: "btn sm",
                        r#type: "button",
                        onclick: move |_| revealed.set(!revealed()),
                        if revealed() {
                            {state.tr("隐藏遮罩", "Hide Words")}
                        } else {
                            {state.tr("显示明文助记词", "Reveal Mnemonic")}
                        }
                    }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        onclick: move |_| {
                            if copy_secret_with_auto_clear(&mnemonic_for_copy, 60) {
                                state.set_notice(
                                    "info",
                                    state.tr(
                                        "助记词已复制，60 秒后将自动清空剪贴板",
                                        "Mnemonic copied; clipboard will auto-clear in 60s",
                                    ),
                                );
                            } else {
                                state.set_notice(
                                    "error",
                                    state.tr("浏览器限制剪贴板访问，请手动复制", "Clipboard blocked by browser"),
                                );
                            }
                        },
                        {state.tr("复制助记词 (60s清空)", "Copy Mnemonic (60s clear)")}
                    }
                    button {
                        class: "btn sm",
                        r#type: "button",
                        onclick: move |_| {
                            if copy_to_clipboard(&addr_for_copy) {
                                state.set_notice("info", state.tr("钱包地址已复制", "Address copied"));
                            }
                        },
                        {state.tr("复制地址", "Copy Address")}
                    }
                    a {
                        class: "btn sm primary",
                        href: "{download_href}",
                        download: "{download_name}",
                        {state.tr("下载 .txt 备份", "Download .txt Backup")}
                    }
                }
                div { class: "modal-actions",
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| on_close.call(()),
                        {state.tr("我已安全备份并关闭", "Backed Up & Close")}
                    }
                }
            }
        }
    }
}
