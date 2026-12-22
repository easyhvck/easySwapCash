#!/usr/bin/env bash
set -euo pipefail

# remote/run/start.sh — easySwapCash 发布机四区隔离拉起与停止脚本（remote-host + bwrap remote-sandbox）
# 原则：无需 Nginx / 无需域名，仅以四区无 Web 后台运行并连接本机 monerod；核心业务数据保留在本地主控端。
# 用法:
#   bash remote/run/start.sh [--listen 0.0.0.0:3000] [--allowed-hosts ...]              # 后台启动并健康检查
#   bash remote/run/start.sh --foreground [--listen 0.0.0.0:3000] [--allowed-hosts ...] # systemd 前台托管
#   bash remote/run/start.sh --stop                                                     # 停止并清理 socket

RUN_DIR="$(cd "$(dirname "$0")" && pwd)"
REMOTE_DIR="$(dirname "$RUN_DIR")"
VAR_DIR="$REMOTE_DIR/run/var"
STATE_DIR="$REMOTE_DIR/run/state"
SECRETS_DIR="$REMOTE_DIR/secrets"
HOST_BIN="$REMOTE_DIR/host/bin/remote-host"
SANDBOX_BIN="$REMOTE_DIR/sandbox/bin/remote-sandbox"
APP_USER="${APP_USER:-easysite}"
LISTEN_ADDR="${LISTEN_ADDR:-0.0.0.0:3000}"
ALLOWED_HOSTS="${ALLOWED_HOSTS:-}"
FOREGROUND=0
STOP_ONLY=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --stop) STOP_ONLY=1; shift ;;
        --foreground) FOREGROUND=1; shift ;;
        --listen) LISTEN_ADDR="$2"; shift 2 ;;
        --allowed-hosts) ALLOWED_HOSTS="$2"; shift 2 ;;
        *) echo "✗ 不支持的参数: $1（支持 --foreground / --listen / --allowed-hosts / --stop）" >&2; exit 2 ;;
    esac
done

HOST_PID_FILE="$STATE_DIR/host.pid"
SITE_PID_FILE="$STATE_DIR/sandbox.pid"

stop_pid_file() {
    local pid_file="$1"
    local expect_substr="$2"
    if [[ -f "$pid_file" ]]; then
        local pid
        pid="$(tr -d '[:space:]' < "$pid_file" || true)"
        if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
            if [[ ! -r "/proc/$pid/cmdline" ]] || tr '\0' ' ' < "/proc/$pid/cmdline" | grep -Eq "$expect_substr|bwrap|runuser"; then
                kill -TERM "$pid" 2>/dev/null || true
                for _ in $(seq 1 30); do
                    kill -0 "$pid" 2>/dev/null || break
                    sleep 0.1
                done
                kill -0 "$pid" 2>/dev/null && kill -KILL "$pid" 2>/dev/null || true
            fi
        fi
        rm -f "$pid_file"
    fi
}

stop_all() {
    stop_pid_file "$SITE_PID_FILE" "remote-sandbox"
    stop_pid_file "$HOST_PID_FILE" "remote-host"
    rm -f "$VAR_DIR/app.sock" "$VAR_DIR/host.sock"
}

if [[ "$STOP_ONLY" -eq 1 ]]; then
    echo "==> 停止 remote 服务..."
    stop_all
    echo "✓ 已停止"
    exit 0
fi

command -v bwrap >/dev/null 2>&1 || { echo "✗ 缺少 bwrap，请先运行 init_env.sh" >&2; exit 1; }
[[ -d "$SECRETS_DIR" ]] || { echo "✗ [P0-1] 敏感目录不存在（禁止自动建空库）: $SECRETS_DIR" >&2; exit 1; }
[[ -x "$HOST_BIN" ]] || { echo "✗ remote-host 二进制不存在或不可执行: $HOST_BIN" >&2; exit 1; }
[[ -x "$SANDBOX_BIN" ]] || { echo "✗ remote-sandbox 二进制不存在或不可执行: $SANDBOX_BIN" >&2; exit 1; }

mkdir -p "$VAR_DIR" "$STATE_DIR"
chmod 700 "$VAR_DIR" "$STATE_DIR"
stop_all

RUN_AS_APP_USER=0
if [[ "$(id -u)" -eq 0 ]] && id "$APP_USER" >/dev/null 2>&1; then
    if su -s /bin/sh "$APP_USER" -c "test -x '$HOST_BIN' && test -x '$SANDBOX_BIN' && bwrap --ro-bind / / --unshare-all /bin/true" 2>/dev/null; then
        RUN_AS_APP_USER=1
        chown -R "$APP_USER:$APP_USER" "$VAR_DIR" "$STATE_DIR" "$SECRETS_DIR"
    else
        chown -R "$(id -u):$(id -g)" "$VAR_DIR" "$STATE_DIR"
    fi
else
    chown -R "$(id -u):$(id -g)" "$VAR_DIR" "$STATE_DIR" 2>/dev/null || true
fi

HOST_CMD=(
    "$HOST_BIN"
    --listen "$LISTEN_ADDR"
    --var-dir "$VAR_DIR"
    --secrets-dir "$SECRETS_DIR"
    --remote-mode
)
if [[ -n "$ALLOWED_HOSTS" ]]; then
    HOST_CMD+=(--allowed-hosts "$ALLOWED_HOSTS")
fi

BWRAP_CMD=(
    env -i PATH="/usr/local/bin:/usr/bin:/bin" LANG="C.UTF-8"
    bwrap
    --unshare-all
    --die-with-parent
    --new-session
    --ro-bind /usr /usr
    --ro-bind /lib /lib
    --ro-bind-try /lib64 /lib64
    --ro-bind-try /etc/ssl/certs /etc/ssl/certs
    --ro-bind "$REMOTE_DIR/sandbox/bin" /app
    --bind "$VAR_DIR" /var_run
    --proc /proc
    --dev /dev
    --tmpfs /tmp
    --chdir /app
    /app/remote-sandbox
    --app-sock /var_run/app.sock
    --host-sock /var_run/host.sock
    --allowed-listen "$LISTEN_ADDR"
)
if [[ -n "$ALLOWED_HOSTS" ]]; then
    BWRAP_CMD+=(--allowed-hosts "$ALLOWED_HOSTS")
fi

HOST_LOG="$STATE_DIR/host.log"
SITE_LOG="$STATE_DIR/sandbox.log"

start_proc() {
    local log_file="$1"
    shift
    if [[ "$RUN_AS_APP_USER" -eq 1 ]]; then
        if command -v runuser >/dev/null 2>&1; then
            if [[ "$FOREGROUND" -eq 1 ]]; then
                runuser -u "$APP_USER" -- "$@" >>"$log_file" 2>&1 &
            else
                nohup runuser -u "$APP_USER" -- "$@" >>"$log_file" 2>&1 &
            fi
        else
            local quoted
            quoted="$(printf '%q ' "$@")"
            if [[ "$FOREGROUND" -eq 1 ]]; then
                su -s /bin/sh "$APP_USER" -c "exec $quoted" >>"$log_file" 2>&1 &
            else
                nohup su -s /bin/sh "$APP_USER" -c "exec $quoted" >>"$log_file" 2>&1 &
            fi
        fi
    else
        if [[ "$FOREGROUND" -eq 1 ]]; then
            "$@" >>"$log_file" 2>&1 &
        else
            nohup "$@" >>"$log_file" 2>&1 &
        fi
    fi
    LAST_PID=$!
}

echo "==> 启动 remote-host ($LISTEN_ADDR) ..."
start_proc "$HOST_LOG" "${HOST_CMD[@]}"
HOST_PID="$LAST_PID"
echo "$HOST_PID" > "$HOST_PID_FILE"

for _ in $(seq 1 50); do
    [[ -S "$VAR_DIR/host.sock" ]] && break
    kill -0 "$HOST_PID" 2>/dev/null || break
    sleep 0.1
done
if [[ ! -S "$VAR_DIR/host.sock" ]] || ! kill -0 "$HOST_PID" 2>/dev/null; then
    echo "✗ remote-host 启动失败或 host.sock 超时" >&2
    tail -20 "$HOST_LOG" >&2 || true
    stop_all
    exit 1
fi

echo "==> 以 bwrap --unshare-all 强沙箱启动 remote-sandbox ..."
start_proc "$SITE_LOG" "${BWRAP_CMD[@]}"
SANDBOX_PID="$LAST_PID"
echo "$SANDBOX_PID" > "$SITE_PID_FILE"

if [[ "$FOREGROUND" -eq 1 ]]; then
    trap 'stop_all; exit 0' SIGTERM SIGINT
    wait -n "$HOST_PID" "$SANDBOX_PID"
    echo "[run] 检测到核心进程退出，正在清理..." >&2
    stop_all
    exit 1
fi

LISTEN_PORT="${LISTEN_ADDR##*:}"
HEALTH_URL="http://127.0.0.1:${LISTEN_PORT}/health"

health_ok() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsS --max-time 1 "$HEALTH_URL" >/dev/null 2>&1
    else
        python3 -c "import urllib.request; urllib.request.urlopen('$HEALTH_URL', timeout=1).read()" >/dev/null 2>&1
    fi
}

for _ in $(seq 1 50); do
    if ! kill -0 "$HOST_PID" 2>/dev/null; then
        echo "✗ remote-host 已意外退出" >&2
        tail -20 "$HOST_LOG" >&2 || true
        stop_all
        exit 1
    fi
    if kill -0 "$SANDBOX_PID" 2>/dev/null && health_ok; then
        echo "✓ easySwapCash remote 已就绪: http://$LISTEN_ADDR"
        exit 0
    fi
    sleep 0.2
done

echo "✗ 健康检查超时 ($HEALTH_URL)" >&2
tail -20 "$SITE_LOG" >&2 || true
stop_all
exit 1
