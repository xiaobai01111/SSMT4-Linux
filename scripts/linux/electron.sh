#!/usr/bin/env bash
set -euo pipefail
root=${1:?请提供应用暂存目录}
source "$(dirname -- "$(realpath -- "$0")")/build-sources.sh"
release=$(build_source '.electron | (.version | ref_part) as $version
    | "electron-v\($version)-linux-x64.zip" as $asset
    | [$asset, (.url | gsub("\\{version\\}"; $version) | asset_url($asset)), (.sha256 | sha256)] | @tsv')
IFS=$'\t' read -r archive url digest <<< "$release"
cache=${XDG_CACHE_HOME:-$HOME/.cache}/ssmt4-linux-build
mkdir -p "$cache" "$root/runtime"
# 使用发行清单里固定的 SHA-256，不把同次下载的一份校验表当作信任来源。
valid() { printf '%s  %s\n' "$digest" "$1" | sha256sum --check --status; }
if [[ ! -f $cache/$archive ]] || ! valid "$cache/$archive"; then
    tmp=$(mktemp "$cache/.electron.XXXXXXXX")
    trap 'rm -f -- "$tmp"' EXIT
    curl --proto '=https' --proto-redir '=https' -fLsS -o "$tmp" -- "$url"
    valid "$tmp" || { echo 'Electron 运行时摘要不符' >&2; exit 1; }
    mv -f -- "$tmp" "$cache/$archive"
fi
unzip -q "$cache/$archive" -d "$root/runtime"
# 系统包在 root 拥有的安装目录内设置沙盒权限；不在用户可写暂存区设置 setuid。
chmod 0755 "$root/runtime/chrome-sandbox"
