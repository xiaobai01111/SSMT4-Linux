#!/bin/sh
set -eu

fetch_asset() {
    target=$2
    release=$(printf '%s\n' "${APPIMAGE_RELEASES:?}" | jq -er --arg kind "$1" \
        '.[$kind] | [.asset, .metadata_url, .download_url] | @tsv')
    IFS="$(printf '\t')" read -r asset metadata_url download_url <<EOF
$release
EOF
    metadata=$(curl --proto '=https' --proto-redir '=https' -fsSL -- "$metadata_url")
    # SHA-256 必须来自同一发布中名称和下载 URL 都精确匹配的唯一附件。
    digest=$(printf '%s' "$metadata" | jq -er --arg asset "$asset" --arg url "$download_url" \
        -f /tmp/release-digest.jq)
    curl --proto '=https' --proto-redir '=https' -fsSL -o "$target" -- "$download_url"
    printf '%s  %s\n' "${digest#sha256:}" "$target" | sha256sum --check
}

# 构建工具和交付镜像的运行时分别校验，后者随成品离线分发。
fetch_asset tool /usr/local/bin/appimagetool
fetch_asset runtime /usr/local/share/appimage-runtime-x86_64
chmod 755 /usr/local/bin/appimagetool
