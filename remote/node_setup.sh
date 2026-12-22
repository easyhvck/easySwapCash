#!/usr/bin/env bash
set -euo pipefail

# ══════════════════════════════════════════════════════════════
# EasySwapCash — 远端纯功能 Monero 节点脚本（无 Web / 无前端）
# 架构约束：
#   - 本机控制端 (local/) 唯一承载 Web 控制台与业务逻辑
#   - 远端节点 (remote/) 仅运行 monerod（及可选回环 monero-wallet-rpc）
#   - 严禁在远端节点构建或暴露任何 Web 页面 / Node.js / HTTP 控制台
#
# 用法：
#   bash node_setup.sh                   # 安装并启动裁剪 monerod（仅监听 127.0.0.1:18081）
#   bash node_setup.sh --with-wallet-rpc # 同时启用仅回环 monero-wallet-rpc（127.0.0.1:18083）
#   bash node_setup.sh status|diagnose   # 节点同步、peers/spans、磁盘与 OOM 诊断
#   bash node_setup.sh fix-sync [N]      # 同步卡顿时回退最近 N 块并重启 monerod
#   bash node_setup.sh stop              # 停止远端 Monero 服务
# ══════════════════════════════════════════════════════════════

MONERO_VERSION="${MONERO_VERSION:-0.18.4.6}"
MONERO_DIR="${MONERO_DIR:-$HOME/monero}"
DATA_DIR="${DATA_DIR:-$HOME/easyswapcash-node-data}"
MONERO_DATA_DIR="${MONERO_DATA_DIR:-$DATA_DIR/monero-blockchain}"
WALLETS_DIR="${WALLETS_DIR:-$DATA_DIR/wallets}"
RPC_BIND_IP="${RPC_BIND_IP:-127.0.0.1}"
RPC_BIND_PORT="${RPC_BIND_PORT:-18081}"
WALLET_RPC_PORT="${WALLET_RPC_PORT:-18083}"

RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[1;33m'
CYAN='\033[0;36m'; BOLD='\033[1m'; NC='\033[0m'

STEP=0
log()  { STEP=$((STEP+1)); echo -e "\n${GREEN}[$STEP]${NC} $1"; }
info() { echo -e "  ${CYAN}→${NC} $1"; }
ok()   { echo -e "  ${GREEN}✓${NC} $1"; }
warn() { echo -e "  ${YELLOW}⚠${NC} $1"; }
fail() { echo -e "  ${RED}✗${NC} $1"; }
die()  { echo -e "  ${RED}✗${NC} $1"; exit 1; }

rpc() {
    curl -s --max-time 10 "http://${RPC_BIND_IP}:${RPC_BIND_PORT}/json_rpc" \
        -H 'Content-Type: application/json' \
        -d "{\"jsonrpc\":\"2.0\",\"id\":\"0\",\"method\":\"$1\"}" 2>/dev/null || true
}

diagnose() {
    echo -e "\n${BOLD}== monerod 服务（纯功能节点 / 无 Web） ==${NC}"
    systemctl is-active monerod || true
    systemctl show monerod -p NRestarts -p ActiveEnterTimestamp 2>/dev/null || true

    echo -e "\n${BOLD}== monero-wallet-rpc 服务 ==${NC}"
    systemctl is-active monero-wallet-rpc 2>/dev/null || echo "inactive (按需启用)"

    echo -e "\n${BOLD}== get_info ==${NC}"
    rpc get_info | python3 -c "
import sys, json
r = json.load(sys.stdin).get('result', {})
for k in ('height','target_height','synchronized','busy_syncing','outgoing_connections_count',
          'white_peerlist_size','grey_peerlist_size','database_size','free_space','offline','status'):
    print(f'  {k}: {r.get(k)}')" 2>/dev/null || fail "RPC 无响应（monerod 可能未启动或正在恢复）"

    echo -e "\n${BOLD}== 同步 peers / spans ==${NC}"
    rpc sync_info | python3 -c "
import sys, json
r = json.load(sys.stdin).get('result', {})
ps = r.get('peers', [])
print(f'  peers: {len(ps)}  spans: {len(r.get(\"spans\", []))}')
hs = sorted((p.get('info', {}).get('height', 0) for p in ps), reverse=True)
print(f'  peer 最高高度: {hs[:5]}')" 2>/dev/null || true

    echo -e "\n${BOLD}== 磁盘空间 ==${NC}"
    if [[ -d "$MONERO_DATA_DIR" ]]; then
        df -h "$MONERO_DATA_DIR" | tail -1
        local avail_kb
        avail_kb=$(df --output=avail "$MONERO_DATA_DIR" 2>/dev/null | tail -1 | tr -d ' ')
        if [[ "${avail_kb:-0}" -lt 5242880 ]]; then
            fail "可用空间 < 5GB，monerod 无法写入新区块"
        fi
    else
        warn "区块链目录尚未创建: $MONERO_DATA_DIR"
    fi

    echo -e "\n${BOLD}== 最近错误日志 ==${NC}"
    journalctl -u monerod --since "-2h" --no-pager 2>/dev/null \
        | grep -iE "error|fail|corrupt|MDB_|out of memory|No space|Killed|verification" | tail -20 || true
    local log_file="$MONERO_DATA_DIR/bitmonero.log"
    if [[ -f "$log_file" ]]; then
        grep -iE "ERROR|failed to|verification" "$log_file" | tail -20 || true
    fi

    echo -e "\n${BOLD}== OOM 记录 ==${NC}"
    (dmesg 2>/dev/null || sudo dmesg 2>/dev/null) | grep -iE "killed process.*monerod" | tail -3 || true
}

fix_sync() {
    local n="${1:-1000}"
    [[ "$n" =~ ^[0-9]+$ ]] || die "回退块数必须是数字"
    info "回退最近 $n 个区块 (pop_blocks)..."
    curl -s --max-time 600 "http://${RPC_BIND_IP}:${RPC_BIND_PORT}/pop_blocks" \
        -H 'Content-Type: application/json' \
        -d "{\"nblocks\":$n}" || warn "pop_blocks 调用失败"
    echo
    info "清空交易池并重启 monerod..."
    curl -s --max-time 30 "http://${RPC_BIND_IP}:${RPC_BIND_PORT}/json_rpc" \
        -H 'Content-Type: application/json' \
        -d '{"jsonrpc":"2.0","id":"0","method":"flush_txpool"}' >/dev/null || true
    sudo systemctl restart monerod
    ok "已完成，请稍后运行 bash node_setup.sh status 观察高度增长"
}

stop_node() {
    info "停止远端纯功能 Monero 服务..."
    sudo systemctl stop monero-wallet-rpc 2>/dev/null || true
    sudo systemctl stop monerod 2>/dev/null || true
    ok "已停止"
}

WITH_WALLET_RPC=0
case "${1:-}" in
    status|diagnose) diagnose; exit 0 ;;
    fix-sync)        fix_sync "${2:-1000}"; exit 0 ;;
    stop)            stop_node; exit 0 ;;
    --with-wallet-rpc) WITH_WALLET_RPC=1 ;;
    "") ;;
    *) die "未知参数: $1（支持: [空] | --with-wallet-rpc | status | diagnose | fix-sync [N] | stop）" ;;
esac

[[ "$(uname)" == "Linux" ]] || die "远端节点脚本仅支持 Linux（Ubuntu/Debian）。Web 控制台请在本机运行 python3 main.py。"

ARCH=$(uname -m)
case "$ARCH" in
    x86_64)  MONERO_ARCH="x64" ;;
    aarch64) MONERO_ARCH="armv8" ;;
    *)       die "不支持的 CPU 架构: $ARCH" ;;
esac

mkdir -p "$MONERO_DIR" "$DATA_DIR" "$WALLETS_DIR" "$MONERO_DATA_DIR"
chmod 700 "$DATA_DIR" "$WALLETS_DIR"

echo -e "\n${GREEN}  ╔══════════════════════════════════════════════╗${NC}"
echo -e "${GREEN}  ║  EasySwapCash 远端纯功能 Monero 节点（无 Web）║${NC}"
echo -e "${GREEN}  ╚══════════════════════════════════════════════╝${NC}"

log "安装基础工具（不安装 Node.js / 不构建任何前端）"
if dpkg -s curl wget bzip2 ca-certificates python3 &>/dev/null; then
    ok "基础工具已就绪"
else
    sudo apt-get update -qq
    sudo apt-get install -y -qq curl wget bzip2 ca-certificates python3
    ok "基础工具已安装"
fi

log "检查/下载 Monero CLI v${MONERO_VERSION} (${MONERO_ARCH})"
if [[ -x "$MONERO_DIR/monerod" && -x "$MONERO_DIR/monero-wallet-rpc" ]]; then
    ok "已存在: $MONERO_DIR/monerod"
else
    TARBALL="monero-linux-${MONERO_ARCH}-v${MONERO_VERSION}.tar.bz2"
    URL="https://downloads.getmonero.org/cli/${TARBALL}"
    TMP_DIR="$(mktemp -d)"
    trap 'rm -rf "$TMP_DIR"' EXIT
    info "下载 ${URL}..."
    curl -fL --retry 3 "$URL" -o "$TMP_DIR/$TARBALL"
    tar -xjf "$TMP_DIR/$TARBALL" -C "$TMP_DIR"
    EXTRACTED="$(find "$TMP_DIR" -maxdepth 1 -type d -name 'monero-*' | head -1)"
    [[ -n "$EXTRACTED" ]] || die "解压 Monero 安装包失败"
    cp "$EXTRACTED/monerod" "$EXTRACTED/monero-wallet-rpc" "$MONERO_DIR/"
    chmod +x "$MONERO_DIR/monerod" "$MONERO_DIR/monero-wallet-rpc"
    ok "已安装 monerod 与 monero-wallet-rpc 到 $MONERO_DIR"
fi

log "检查磁盘空间（裁剪节点建议 >= 130 GB）"
AVAIL_GB=$(df -BG --output=avail "$MONERO_DATA_DIR" | tail -1 | tr -dc '0-9')
EXIST_GB=$(du -sBG "$MONERO_DATA_DIR" 2>/dev/null | awk '{print $1}' | tr -dc '0-9')
TOTAL_GB=$(( ${AVAIL_GB:-0} + ${EXIST_GB:-0} ))
if [[ "$TOTAL_GB" -lt 130 ]]; then
    warn "当前可用+已占空间约 ${TOTAL_GB} GB（低于建议 130 GB），同步后期可能磁盘不足"
else
    ok "磁盘空间充足（约 ${TOTAL_GB} GB）"
fi

log "配置 monerod.service（纯 RPC 裁剪节点，监听 ${RPC_BIND_IP}:${RPC_BIND_PORT}）"
EXTRA_RPC_FLAGS=""
if [[ "$RPC_BIND_IP" != "127.0.0.1" && "$RPC_BIND_IP" != "::1" ]]; then
    EXTRA_RPC_FLAGS="--confirm-external-bind --restricted-rpc"
    warn "检测到非回环监听 ${RPC_BIND_IP}，已启用 --restricted-rpc；强烈建议仍改用 127.0.0.1 + SSH 隧道"
fi

sudo tee /etc/systemd/system/monerod.service >/dev/null <<EOF
[Unit]
Description=EasySwapCash Headless Monero Daemon (No Web)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${USER}
ExecStart=${MONERO_DIR}/monerod \\
    --non-interactive \\
    --data-dir=${MONERO_DATA_DIR} \\
    --prune-blockchain \\
    --sync-pruned-blocks \\
    --rpc-bind-ip=${RPC_BIND_IP} \\
    --rpc-bind-port=${RPC_BIND_PORT} \\
    ${EXTRA_RPC_FLAGS} \\
    --in-peers=0 \\
    --out-peers=16 \\
    --hide-my-port \\
    --no-zmq \\
    --no-igd \\
    --limit-rate-up=16 \\
    --db-sync-mode=fast:async:250000000bytes \\
    --add-priority-node=node.moneroworld.com:18080 \\
    --add-priority-node=nodes.hashvault.pro:18080 \\
    --add-priority-node=xmr-node.cakewallet.com:18080
Restart=on-failure
RestartSec=15
TimeoutStopSec=300
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
EOF

sudo systemctl daemon-reload
sudo systemctl enable monerod >/dev/null
if systemctl is-active --quiet monerod; then
    ok "monerod 已在运行（保持现有同步不中断）"
else
    sudo systemctl start monerod
    ok "monerod 已启动"
fi

log "配置可选回环 monero-wallet-rpc.service（默认关闭，仅供 SSH 隧道转发）"
sudo tee /etc/systemd/system/monero-wallet-rpc.service >/dev/null <<EOF
[Unit]
Description=EasySwapCash Headless Monero Wallet RPC (Loopback Only)
After=monerod.service
Requires=monerod.service

[Service]
Type=simple
User=${USER}
ExecStart=${MONERO_DIR}/monero-wallet-rpc \\
    --rpc-bind-ip=127.0.0.1 \\
    --rpc-bind-port=${WALLET_RPC_PORT} \\
    --disable-rpc-login \\
    --trusted-daemon \\
    --daemon-address=${RPC_BIND_IP}:${RPC_BIND_PORT} \\
    --wallet-dir=${WALLETS_DIR} \\
    --log-level=0,wallet.wallet2:DEBUG
Restart=on-failure
RestartSec=10

[Install]
WantedBy=multi-user.target
EOF

sudo systemctl daemon-reload
if [[ "$WITH_WALLET_RPC" -eq 1 ]]; then
    sudo systemctl enable --now monero-wallet-rpc >/dev/null
    ok "已启用回环 monero-wallet-rpc (127.0.0.1:${WALLET_RPC_PORT})"
else
    sudo systemctl disable --now monero-wallet-rpc 2>/dev/null || true
    ok "monero-wallet-rpc 保持关闭（本机 local-host 默认自行托管本地 worker 池）"
fi

echo ""
ok "远端纯功能节点已就绪（无 Web 服务、无前端产物）"
info "推荐在本机建立 SSH 隧道后使用本机 Web 控制台 (http://127.0.0.1:9016):"
info "  ssh -N -L 18081:127.0.0.1:${RPC_BIND_PORT} -L 18083:127.0.0.1:${WALLET_RPC_PORT} ${USER}@<此服务器IP>"
info "节点诊断: bash node_setup.sh status"
