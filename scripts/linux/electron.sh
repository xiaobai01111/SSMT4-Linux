#!/usr/bin/env bash
set -euo pipefail
root=${1:?请提供应用暂存目录}
version=44.11.1
archive=electron-v$version-linux-x64.zip
digest=83fedb27d97c6bdd09af862cdce2ecaffe490791d8c97312a9be10e0dcb8034d
cache=${XDG_CACHE_HOME:-$HOME/.cache}/ssmt4-linux-build
mkdir -p "$cache" "$root/runtime"
# 使用发行清单里固定的 SHA-256，不把同次下载的一份校验表当作信任来源。
valid() { printf '%s  %s\n' "$digest" "$1" | sha256sum --check --status; }
if [[ ! -f $cache/$archive ]] || ! valid "$cache/$archive"; then
    tmp=$(mktemp "$cache/.electron.XXXXXXXX")
    trap 'rm -f -- "$tmp"' EXIT
    curl --proto '=https' --proto-redir '=https' -fLsS -o "$tmp" "https://github.com/electron/electron/releases/download/v$version/$archive"
    valid "$tmp" || { echo 'Electron 运行时摘要不符' >&2; exit 1; }
    mv -f -- "$tmp" "$cache/$archive"
fi
unzip -q "$cache/$archive" -d "$root/runtime"
# 系统包在 root 拥有的安装目录内设置沙盒权限；不在用户可写暂存区设置 setuid。
chmod 0755 "$root/runtime/chrome-sandbox"
