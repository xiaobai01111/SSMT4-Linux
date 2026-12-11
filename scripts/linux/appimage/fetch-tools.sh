#!/bin/sh
set -eu

context=${1:?请指定 AppImage 工具镜像上下文}
filter=$(dirname -- "$0")/release-digest.jq
cache=${XDG_CACHE_HOME:-$HOME/.cache}/ssmt4-linux-build
mkdir -p -- "$cache"

fetch_asset() (
    target=$context/$2
    cached=$cache/$2
    release=$(printf '%s\n' "${APPIMAGE_RELEASES:?}" | jq -er --arg kind "$1" \
        '.[$kind] | [.asset, .metadata_url, .download_url] | @tsv')
    IFS="$(printf '\t')" read -r asset metadata_url download_url <<EOF
$release
EOF
    printf 'AppImage：读取 %s 的发布元数据\n' "$asset"
    metadata=$(curl --proto '=https' --proto-redir '=https' --connect-timeout 15 --max-time 60 -fsSL -- "$metadata_url")
    # SHA-256 必须来自同一发布中名称和下载 URL 都精确匹配的唯一附件。
    digest=$(printf '%s' "$metadata" | jq -er --arg asset "$asset" --arg url "$download_url" -f "$filter")
    valid() { printf '%s  %s\n' "${digest#sha256:}" "$1" | sha256sum --check --status; }
    # 校验实际暂存的文件，避免另一个构建替换缓存后混入旧版附件。
    if [ -f "$cached" ] && cp --reflink=auto -- "$cached" "$target" && valid "$target"; then
        printf 'AppImage：复用已校验的 %s\n' "$asset"
        return
    fi
    tmp=$(mktemp "$cache/.appimage.XXXXXXXX")
    trap 'rm -f -- "$tmp"' EXIT
    printf 'AppImage：下载附件 %s\n' "$asset"
    curl --proto '=https' --proto-redir '=https' --connect-timeout 15 --max-time 300 -fsSL -o "$tmp" -- "$download_url"
    valid "$tmp" || { printf 'AppImage：附件 %s 的 SHA-256 不符\n' "$asset" >&2; exit 1; }
    cp --reflink=auto -- "$tmp" "$target"
    mv -fT -- "$tmp" "$cached"
)

# 构建工具和交付镜像的运行时分别校验，后者随成品离线分发。
fetch_asset tool appimagetool
fetch_asset runtime appimage-runtime-x86_64
# 最终打包容器以普通用户运行，运行时文件也必须可读。
chmod 755 "$context/appimagetool"
chmod 644 "$context/appimage-runtime-x86_64"
