#!/usr/bin/env bash
set -euo pipefail
# 所有原生构建使用同一批桌面文件、Electron 和启动检查。
root=${1:?请提供应用暂存目录}
version=$(< "$root/VERSION")
install -m644 LICENSE "$root/LICENSE"
bash scripts/build/linux/common/stage-app.sh "$root"
bash scripts/build/linux/runtime/electron.sh "$root" "${2-}"
install -m755 scripts/build/linux/runtime/launch "$root/launch"
install -Dm644 scripts/build/linux/runtime/ssmt4-linux.desktop "$root/integration/ssmt4-linux.desktop"
bash tests/packaging/check-payload.sh "$root" "$version"
