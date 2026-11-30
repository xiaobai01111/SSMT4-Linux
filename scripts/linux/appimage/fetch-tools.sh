#!/bin/sh
set -eu

fetch_asset() {
    repo=$1 asset=$2 target=$3
    metadata=$(curl -fsSL "https://api.github.com/repos/AppImage/$repo/releases/tags/continuous")
    # 只接受官方发布 API 给出的 SHA-256；元数据没有摘要时拒绝继续。
    digest=$(printf '%s' "$metadata" | jq -er --arg asset "$asset" \
        '.assets[] | select(.name == $asset) | .digest | select(test("^sha256:[a-f0-9]{64}$"))')
    curl -fsSL "https://github.com/AppImage/$repo/releases/download/continuous/$asset" -o "$target"
    printf '%s  %s\n' "${digest#sha256:}" "$target" | sha256sum --check
}

# 构建工具和交付镜像的运行时分别校验，后者随成品离线分发。
fetch_asset appimagetool appimagetool-x86_64.AppImage /usr/local/bin/appimagetool
fetch_asset type2-runtime runtime-x86_64 /usr/local/share/appimage-runtime-x86_64
chmod 755 /usr/local/bin/appimagetool
