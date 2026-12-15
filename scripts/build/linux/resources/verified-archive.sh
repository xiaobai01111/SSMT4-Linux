#!/usr/bin/env bash
set -euo pipefail
source "$(dirname -- "$(realpath -- "$0")")/build-sources.sh"
# 文件名按目标平台构造，清单只能配置来源、版本和完整摘要。
release=$(build_source '
    (if $kind == "node" then .node elif $kind == "electron" then .electron
     else error("未知构建依赖") end) |
    (.version | ref_part) as $version |
    (if $kind == "node" then "node-v\($version)-linux-x64.tar.xz"
     else "electron-v\($version)-linux-x64.zip" end) as $asset |
    [$asset, (.url | gsub("\\{version\\}"; $version) | asset_url($asset)), (.sha256 | sha256)] | @tsv' \
    --arg kind "${1:?请指定归档类型}")
IFS=$'\t' read -r archive url digest <<< "$release"
cache=${XDG_CACHE_HOME:-$HOME/.cache}/ssmt4-linux-build
mkdir -p "$cache"
# 使用发行清单里固定的 SHA-256，不把同次下载的一份校验表当作信任来源。
valid() { printf '%s  %s\n' "$digest" "$1" | sha256sum --check --status; }
if [[ ! -f $cache/$archive ]] || ! valid "$cache/$archive"; then
    [[ ${2-} != --offline ]] || { echo "离线归档缺失或校验失败：$archive" >&2; exit 1; }
    tmp=$(mktemp "$cache/.download.XXXXXXXX")
    trap 'rm -f -- "$tmp"' EXIT
    curl --proto '=https' --proto-redir '=https' -fLsS -o "$tmp" -- "$url"
    valid "$tmp" || { echo "归档摘要不符：$archive" >&2; exit 1; }
    mv -f -- "$tmp" "$cache/$archive"
fi
printf '%s\n' "$cache/$archive"
