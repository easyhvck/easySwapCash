# EasySwapCash

[English](README.md) | 简体中文

一个自托管的 Monero（XMR）钱包与隐私资金流程管理控制台，基于你自己的 Monero 节点运行。

EasySwapCash 部署在一台 Linux 服务器上，运行本地 `monerod` 节点和一组 `monero-wallet-rpc` 工作进程，并提供中英双语 Web 界面，用于创建钱包、收款转账以及跟踪所有后台操作。

## 功能

- **XMR 钱包管理**：生成新钱包，或用 25 词助记词 + 恢复高度导入钱包；钱包可改名、添加备注；收款、转账、全部转出；查看收款记录与完整交易记录；从恢复高度重新扫描。
- **资金流程项目**：分步引导（配置环境 → 资金分配 → 兑出 → 销毁），将资金拆分到多个目标钱包。
- **加密保险库**：钱包凭据使用 AES-256-GCM 加密，数据密钥由主密码经 Argon2id 派生的密钥包裹；主密码本身从不存储。
- **安全销毁**：销毁项目时擦除钱包文件（优先使用 `shred`）并删除相关记录。
- **自建节点，不依赖第三方钱包服务**：本地裁剪 `monerod`，带同步监控、磁盘空间与同步卡顿检测，可选远程节点池。
- **任务中心**：所有 wallet-rpc 操作以排队后台任务执行，显示实时进度、预计剩余时间和日志。
- **错误日志** 与 **隐私原理** 页面（介绍环签名、隐身地址、RingCT 如何保护交易）。
- **中英双语界面**：右上角切换语言。

## 架构（Web 仅在本机后端，远端节点纯功能运行）

| 组件 | 技术栈与职责 |
| --- | --- |
| 本机控制端（唯一 Web） | `local/` 四区硬隔离：`local-host`（Axum + Turso WAL + Argon2id/AES-256-GCM 保险库 + 受控出站代理）+ 强沙箱 `local-sandbox`（Dioxus 0.7 Web 白天风格控制台），仅监听 `127.0.0.1:9016` |
| 远端功能节点（无 Web） | `remote/node_setup.sh`：仅运行裁剪 `monerod`（及按需回环 `monero-wallet-rpc`），不安装 Node.js、不构建也不暴露任何 Web 页面 |
| 统一入口 | 根目录唯一 `main.py`（仅 Python 标准库，支持 `python3 main.py` 与 `python3 main.py --stop`，绝不自动触发远程发布） |

```
main.py                    本机唯一启动/停止入口（外置构建 + 强沙箱 + 原子备份）
local/run/source_code/     Rust Workspace（shared / host/func / sandbox/func / sandbox/font）
remote/node_setup.sh       远端 Linux 纯功能 Monero 节点脚本（无 Web）
```

## 快速开始

### 1. 本机启动 Web 控制台（唯一 Web 入口）

```bash
python3 main.py          # 构建并启动本机四区隔离服务，访问 http://127.0.0.1:9016
python3 main.py --stop   # 停止本机服务并清理 Socket
```

### 2. 远端 Linux 节点（仅运行 Monero，无 Web）

将 `remote/node_setup.sh` 上传至 Linux 节点并手动运行：

```bash
bash node_setup.sh                   # 启动裁剪 monerod（127.0.0.1:18081）
bash node_setup.sh --with-wallet-rpc # 可选启用回环 monero-wallet-rpc（127.0.0.1:18083）
bash node_setup.sh status            # 节点同步、磁盘与 OOM 诊断
bash node_setup.sh fix-sync 500      # 同步卡顿时回退区块并重启
bash node_setup.sh stop              # 停止远端 Monero 服务
```

推荐通过 SSH 隧道连接本机控制台（零公网 RPC 暴露）：

```bash
ssh -N -L 18081:127.0.0.1:18081 -L 18083:127.0.0.1:18083 <user>@<remote-node-ip>
```

若通过内网、WireGuard 或受限 HTTPS 反代直连远端 `monerod`，可在外置 `config.json` 的 `monero.nodes` 中显式登记对应节点地址（如 `http://10.8.0.2:18081`）。

## 配置

`config.json`（由 `config.example.json` 复制而来，不会提交到仓库）：

| 字段 | 说明 |
| --- | --- |
| `listen` | HTTP 端口（默认 `3000`） |
| `auth.username` / `auth.password` | Web 控制台登录账号密码，**务必修改默认值** |
| `monero.daemon_rpc_url` | `monerod` RPC 地址 |
| `monero.wallet_rpc_url` | wallet-rpc 工作进程基础地址 |
| `monero.nodes` | 节点页面展示的节点池 |
| `monero.wallet_workers` | 并行 wallet-rpc 进程数（默认 `3`） |
| `swap` | 兑出步骤中展示的兑换服务商列表 |

## 安全提示

- Web 控制台使用 HTTP Basic 认证，请勿直接暴露在公网；建议通过 VPN、SSH 隧道，或带额外访问控制的 HTTPS 反向代理访问。
- 请离线备份助记词。遗忘主密码将导致已加密的钱包凭据无法恢复。
- `config.json`、`data/`、钱包文件和数据库已在 `.gitignore` 中排除，推送前请再检查一遍提交内容。

## 免责声明

本软件按“现状”提供，仅用于自我托管与学习研究。资金安全及遵守所在地法律法规由使用者自行负责。请先用小额测试。

## 许可证

发布前请添加许可证（例如 MIT）。
