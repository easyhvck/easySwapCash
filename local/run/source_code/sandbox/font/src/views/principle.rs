use crate::state::AppState;
use dioxus::prelude::*;

#[component]
pub fn PrincipleView(state: AppState) -> Element {
    rsx! {
        div { class: "card",
            h3 { {state.tr("核心场景对比：透明公链直转 vs Monero 隐私中转", "Scenario Comparison: Transparent Direct Transfer vs Monero Relay")} }
            div { class: "grid-2",
                article { class: "metric-box",
                    div { class: "badge danger mb-sm", {state.tr("直转（透明账本完全可追踪）", "Direct Transfer (Fully Traceable)")} }
                    p { class: "muted",
                        {state.tr(
                            "USDT-TRC20（Tron）与 BTC / ETH 均为完全公开账本：源地址、目标地址、精确金额与时间戳永久上链。链上分析公司（Chainalysis / TRM / Elliptic）可通过聚类、找零追踪与时间关联一键画出完整资金链路。",
                            "USDT-TRC20, BTC, and ETH are public ledgers where source, destination, exact amount, and timestamp remain on-chain forever. Analytics firms trivially link funds via clustering and timing correlation.",
                        )}
                    }
                }
                article { class: "metric-box",
                    div { class: "badge ok mb-sm", {state.tr("Monero (XMR) 隐私中转 + 拆分错峰", "Monero (XMR) Relay + Split & Time Decorrelation")} }
                    p { class: "muted",
                        {state.tr(
                            "资金经入口兑换进入源 XMR 钱包后，在 Monero 协议层通过环签名 + 隐身地址 + RingCT 隐藏来源、去向与金额；随后以非均匀金额拆分至多个目标 XMR 钱包（自动叠加 30–180s 随机延迟），再间隔 24 小时以上、通过不同无 KYC 兑换商分批兑出，切断金额、时间与 IP 三重关联。",
                            "Funds enter a source XMR wallet protected by Ring Signatures, Stealth Addresses, and RingCT; split in non-uniform amounts into multiple target XMR wallets with random timing decorrelation; then cashed out 24h+ apart across different no-KYC swap providers.",
                        )}
                    }
                }
            }
        }

        section { class: "grid-3", aria_label: "Monero Cryptography",
            article { class: "card",
                h3 { {state.tr("1. 环签名（Ring Signatures）", "1. Ring Signatures")} }
                p { class: "muted",
                    {state.tr(
                        "每笔 XMR 交易输入都会混入 15 个链上诱饵输出（环大小 = 16），外界无法判断真实花费来自哪笔历史输出，发送者身份在协议层不可区分。",
                        "Every input mixes 15 on-chain decoy outputs (ring size = 16), making the real spender cryptographically indistinguishable.",
                    )}
                }
            }
            article { class: "card",
                h3 { {state.tr("2. 隐身地址（Stealth Addresses）", "2. Stealth Addresses")} }
                p { class: "muted",
                    {state.tr(
                        "每次收款都会为接收方派生一次性链上公钥，真实主地址永远不会出现在区块链账本中，外界无法聚合同一个收款人的所有入账。",
                        "Each payment derives a one-time on-chain public key so the recipient's real address never appears on the ledger.",
                    )}
                }
            }
            article { class: "card",
                h3 { {state.tr("3. 环机密交易（RingCT + Bulletproofs+）", "3. RingCT + Bulletproofs+")} }
                p { class: "muted",
                    {state.tr(
                        "所有转账金额均以 Pedersen 承诺加密，零知识范围证明在不暴露具体数值的前提下校验输入总额等于输出总额，杜绝按金额精确匹配。",
                        "Pedersen commitments and Bulletproofs+ zero-knowledge range proofs hide every transfer amount while verifying balance integrity.",
                    )}
                }
            }
        }

        div { class: "card",
            h3 { {state.tr("对抗威胁模型：各观察者视角下「可见 vs 不可见」", "Adversarial Threat Model: Visible vs Hidden")} }
            div { class: "table-wrap",
                table { class: "table",
                    thead {
                        tr {
                            th { {state.tr("观察者角色", "Observer")} }
                            th { {state.tr("可见信息", "What They See")} }
                            th { {state.tr("不可见信息（协议 + SOP 隔离）", "What Stays Hidden")} }
                        }
                    }
                    tbody {
                        tr {
                            td { {state.tr("链上分析公司（Tron / EVM）", "On-chain Analytics (Tron/EVM)")} }
                            td { {state.tr("源 USDT 进入兑换商热钱包；目标地址在另一时间收到不同金额的 USDT", "Source USDT hits Swap A; target receives different USDT later from Swap B")} }
                            td { {state.tr("两笔交易在 XMR 链上的中间流转、拆分结构以及它们之间的归属关系", "Intermediate XMR hops, split structure, and ownership link")} }
                        }
                        tr {
                            td { {state.tr("入口兑换商（Swap A）", "Entry Provider (Swap A)")} }
                            td { {state.tr("来源 USDT 交易与发往源 XMR 钱包的金额/时间", "Source USDT tx and XMR amount/time sent to dirty wallet")} }
                            td { {state.tr("源 XMR 后续拆分到哪些目标钱包、何时由哪家兑换商兑出、最终目标地址", "Subsequent XMR splits, cashout timing, exit providers, final destination")} }
                        }
                        tr {
                            td { {state.tr("出口兑换商（Swap B / C）", "Exit Provider (Swap B/C)")} }
                            td { {state.tr("收到一笔 XMR 并按指示向某个目标地址发送 USDT", "Receives one XMR leg and sends USDT to target")} }
                            td { {state.tr("该笔 XMR 最初的资金来源（环签名 + RingCT 隐藏）以及其他批次的兑出记录", "Original source (hidden by RingCT) and other cashout legs")} }
                        }
                        tr {
                            td { {state.tr("公共 Monero 远程节点", "Public Remote Monero Node")} }
                            td { {state.tr("若使用公共节点，节点可看到你的出口 IP 与广播交易的时间点", "If used, sees your egress IP and broadcast timestamps")} }
                            td { {state.tr("使用本地剪枝全节点或自建远端纯节点 + SSH 隧道后，第三方零可见", "Zero third-party visibility with local or self-hosted SSH-tunneled node")} }
                        }
                    }
                }
            }
            details { class: "fold",
                summary { {state.tr("为何不同于 Tornado Cash 等混币器？", "How does this differ from Tornado Cash mixers?")} }
                p { class: "muted mt-sm",
                    {state.tr(
                        "以太坊混币器依赖单一智能合约池，合约地址容易被 OFAC 列入制裁名单导致进出资金被直接标记。Monero 是默认隐私的独立基础货币，所有普通转账与隐私中转共享同一匿名集，不存在可被单独标记的「混币合约」。",
                        "Contract mixers rely on a single smart-contract pool that can be sanctioned and tainted. Monero enforces protocol-level privacy by default across the entire network anonymity set with no distinguishable mixer contract.",
                    )}
                }
            }
        }

        div { class: "grid-2",
            article { class: "card",
                h3 { {state.tr("操作 SOP：必须执行（MUST DO）", "Operational SOP: MUST DO")} }
                ul { class: "sop-list",
                    li { {state.tr("三环境严格隔离：源地址环境、中转宿主机与目标地址环境使用各自独立的网络/IP 与设备。", "Isolate source, relay host, and destination across separate IPs/devices.")} }
                    li { {state.tr("非整数随机拆分：拆分为 2-5 个不同金额的目标钱包，避免凑整或等分造成金额指纹。", "Split into 2-5 non-uniform amounts to avoid amount fingerprinting.")} }
                    li { {state.tr("错峰分批兑出：每笔兑出间隔至少 24-72 小时，并轮换使用不同的无 KYC 兑换服务商。", "Space cashouts 24-72h+ apart and rotate distinct no-KYC swap providers.")} }
                    li { {state.tr("优先自建节点：使用本机剪枝节点或自建远端无 Web 节点（SSH 隧道），减少第三方元数据暴露。", "Prefer local pruned node or self-hosted headless remote node over SSH tunnel.")} }
                    li { {state.tr("项目结束后安全销毁：确认目标到账后执行安全销毁，随机覆写并擦除钱包密钥文件。", "Securely destroy project once complete to overwrite and wipe local wallet files.")} }
                }
            }
            article { class: "card",
                h3 { {state.tr("操作禁忌：严禁执行（NEVER DO）", "Operational Taboos: NEVER DO")} }
                ul { class: "sop-list",
                    li { {state.tr("严禁使用同一 IP、同一浏览器会话或同一兑换商账号同时操作源端与目标端。", "Never operate source and target from the same IP, browser session, or swap account.")} }
                    li { {state.tr("严禁将整笔 XMR 不拆分、不间隔地原额立即兑出（时间 + 金额双重关联可直接击穿隐私）。", "Never cash out the full untouched XMR immediately (breaks privacy via time + amount correlation).")} }
                    li { {state.tr("严禁截图、云同步或明文传输 25 词助记词；仅在离线安全介质保存。", "Never screenshot, cloud-sync, or share 25-word mnemonics in plaintext.")} }
                    li { {state.tr("严禁在未解锁 10 区块前反复强行重复发币或复用同一历史目标地址。", "Never reuse target addresses or spam sends before the 10-block unlock completes.")} }
                }
            }
        }

        div { class: "card",
            h3 { {state.tr("本工具安全基线：本机四区硬隔离 + 远端无 Web 节点", "Security Baseline: Local Four-Zone Isolation + Headless Remote Node")} }
            p { class: "muted",
                {state.tr(
                    "Web 控制台唯一运行在本机 `local/` 四区强沙箱架构内（沙箱无盘、无公网、仅与宿主 UDS 通信）；主密码保险库（Argon2id + AES-256-GCM + Zeroizing）、Turso WAL 数据库、wallet-rpc 进程池与域名白名单出站客户端全部收口在本机宿主侧；远端服务器（`remote/`）仅托管无 Web 的 `monerod` 节点，零私钥、零控制面暴露。",
                    "The Web console runs solely inside the local four-zone sandbox (`local/`). Vault encryption, Turso WAL DB, wallet-rpc pool, and whitelisted egress live on the local host; remote servers (`remote/`) run only headless `monerod` with zero keys and zero Web surface.",
                )}
            }
        }
    }
}
