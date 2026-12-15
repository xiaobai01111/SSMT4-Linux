#!/usr/bin/env bash
set -euo pipefail
# 以普通用户在虚拟桌面启动真实安装入口，使用隔离 HOME。保留 Electron 自身沙箱。
(( EUID != 0 )) || { echo '桌面验收不能使用 root' >&2; exit 1; }
home=$(mktemp -d)
trap 'rm -rf -- "$home"' EXIT
export HOME=$home XDG_RUNTIME_DIR=$home/run XDG_CONFIG_HOME=$home/config
export XDG_DATA_HOME=$home/data XDG_STATE_HOME=$home/state XDG_CACHE_HOME=$home/cache
mkdir -m700 "$XDG_RUNTIME_DIR"
cd "$home"
SSMT4-Linux --version
# 等到前端渲染出页面标题，忽略只有应用名的空白窗口。进程提前退出或超时均失败。
timeout -k 5 60 dbus-run-session -- xvfb-run -a bash -ec '
    SSMT4-Linux > app.log 2>&1 &
    app=$!
    # 等应用结束写入后再清理临时 HOME，避免残留子进程和退出时的日志竞争。
    trap "kill $app 2>/dev/null || true; wait $app || true" EXIT
    for step in {1..100}; do
        kill -0 "$app" 2>/dev/null || break
        if xdotool search --onlyvisible --name ".+ · SSMT4-Linux$" getwindowname; then
            kill -0 "$app"
            exit 0
        fi
        sleep 0.5
    done
    tail -40 app.log >&2
    exit 1
'
