#!/usr/bin/env bash
set -euo pipefail

# remote/run/init_env.sh — easySwapCash Linux 发布机四区环境初始化
# 原则：无需 Nginx / 无需域名，不改动已有防火墙与 SSH 规则，绝不覆盖已有数据库或 monerod 区块链数据。
# 用法:
#   bash init_env.sh [--root /opt/easySwapCash] [--user easysite]

RUN_DIR="$(cd "$(dirname "$0")" && pwd)"
REMOTE_DIR="$(dirname "$RUN_DIR")"
APP_USER="${APP_USER:-easysite}"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --root) REMOTE_DIR="${2%/}"; shift 2 ;;
        --user) APP_USER="$2"; shift 2 ;;
        *) shift ;;
    esac
done

install_pkg_if_missing() {
    local bin="$1"
    local apt_pkg="$2"
    local rpm_pkg="${3:-$2}"
    if command -v "$bin" >/dev/null 2>&1; then
        return 0
    fi
    if [[ "$(id -u)" -ne 0 ]]; then
        echo "✗ 缺少 $bin 且当前非 root 用户，请手动安装 $apt_pkg"
        exit 1
    fi
    if command -v apt-get >/dev/null 2>&1; then
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -qq
        apt-get install -y -qq "$apt_pkg"
    elif command -v dnf >/dev/null 2>&1; then
        dnf install -y -q "$rpm_pkg"
    elif command -v yum >/dev/null 2>&1; then
        yum install -y -q "$rpm_pkg"
    else
        echo "✗ 缺少 $bin，且未识别的包管理器，请手动安装"
        exit 1
    fi
}

echo "==> [1/4] 检查基础依赖（bubblewrap / curl）"
install_pkg_if_missing bwrap bubblewrap bubblewrap
install_pkg_if_missing curl curl curl

if ! bwrap --ro-bind / / --unshare-all /bin/true 2>/dev/null; then
    echo "✗ bwrap --unshare-all 测试失败，请检查内核 userns / AppArmor 配置："
    echo "  sysctl -w kernel.unprivileged_userns_clone=1"
    echo "  Ubuntu 24.04+ 请检查 kernel.apparmor_restrict_unprivileged_userns"
    exit 1
fi
echo "  ✓ bubblewrap 与 curl 就绪"

echo "==> [2/4] 初始化非特权运行用户 ($APP_USER)"
if ! id "$APP_USER" >/dev/null 2>&1; then
    useradd --system --no-create-home --shell /usr/sbin/nologin "$APP_USER"
    echo "  ✓ 已创建系统用户 $APP_USER"
else
    echo "  ✓ 用户 $APP_USER 已存在"
fi

echo "==> [3/4] 准备四区隔离目录（无 Web 后台模式，绝不覆盖已有数据或 monerod 区块链）"
mkdir -p \
    "$REMOTE_DIR/secrets/backup" \
    "$REMOTE_DIR/run/var" \
    "$REMOTE_DIR/run/state" \
    "$REMOTE_DIR/host/bin" \
    "$REMOTE_DIR/sandbox/bin"
rm -rf "$REMOTE_DIR/sandbox/web" "$REMOTE_DIR/sandbox/web.new" "$REMOTE_DIR/sandbox/web.bak"
echo "  ✓ 四区目录已就绪: $REMOTE_DIR"

echo "==> [4/4] 设置四区目录属主与最小权限"
USE_APP_USER=0
if id "$APP_USER" >/dev/null 2>&1 \
    && su -s /bin/sh "$APP_USER" -c "test -d '$REMOTE_DIR'" 2>/dev/null \
    && su -s /bin/sh "$APP_USER" -c "bwrap --ro-bind / / --unshare-all /bin/true" 2>/dev/null; then
    USE_APP_USER=1
fi

if [[ "$USE_APP_USER" -eq 1 ]]; then
    chown -R "$APP_USER:$APP_USER" "$REMOTE_DIR/secrets" "$REMOTE_DIR/host" "$REMOTE_DIR/run"
    echo "  ✓ 四区运行目录已归属非特权用户 $APP_USER"
else
    chown -R root:root "$REMOTE_DIR/secrets" "$REMOTE_DIR/host" "$REMOTE_DIR/run"
    echo "  ℹ $APP_USER 无法遍历 $REMOTE_DIR 或受 userns 策略限制，使用 root 运行并保持 bwrap --unshare-all 强隔离"
fi

chmod 700 "$REMOTE_DIR/secrets" "$REMOTE_DIR/secrets/backup" "$REMOTE_DIR/run/var" "$REMOTE_DIR/run/state"
[[ -f "$REMOTE_DIR/secrets/data.db" ]] && chmod 600 "$REMOTE_DIR/secrets/data.db"
chown -R root:root "$REMOTE_DIR/sandbox"
chmod 755 "$REMOTE_DIR/sandbox" "$REMOTE_DIR/sandbox/bin"
[[ -f "$REMOTE_DIR/host/bin/remote-host" ]] && chmod 755 "$REMOTE_DIR/host/bin/remote-host"
[[ -f "$REMOTE_DIR/sandbox/bin/remote-sandbox" ]] && chmod 755 "$REMOTE_DIR/sandbox/bin/remote-sandbox"

date -u +%FT%TZ > "$REMOTE_DIR/run/state/init_done"
echo "✓ 初始化完成（四区根目录: $REMOTE_DIR）"
