#!/usr/bin/env bash
set -euo pipefail

version=${1:?请指定版本}
[[ $version =~ ^[a-zA-Z0-9][a-zA-Z0-9.+-]*$ ]] || { echo 'Snap 需要有效的应用版本' >&2; exit 2; }
snap_version=$version
snap_version_re='^[a-zA-Z0-9]([a-zA-Z0-9.+-]{0,30}[a-zA-Z0-9+])?$'
# Snap 元数据有长度和末字符限制；摘要可区分前缀相同的长版本。
if [[ ! $snap_version =~ $snap_version_re ]]; then
    checksum=$(printf '%s' "$version" | sha256sum)
    snap_version=${version:0:19}-${checksum:0:12}
    printf 'Snap 包版本：%s（完整应用版本：%s）\n' "$snap_version" "$version" >&2
fi
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
stage=$work/snap
name=SSMT4-Linux_${version}
mkdir -p "$stage/app" "$stage/meta/gui"
cp -a --no-preserve=ownership /payload/. "$stage/app/"
bash /pack/appimage/stage-libraries.sh "$stage/app"

# snap pack 会将文件归 root；保留真正的 SUID 沙箱作为受限 userns 宿主的后备。
chmod 4755 "$stage/app/runtime/chrome-sandbox"
install -m 755 /pack/snap/run "$stage/run"
{
    printf "version: '%s'\n" "$snap_version"
    cat /pack/snap/snap.yaml
} > "$stage/meta/snap.yaml"
awk '/^Exec=/{print "Exec=ssmt4-linux"; next} /^Icon=/{print "Icon=${SNAP}/app/public/icon.png"; next} {print}' \
    /payload/integration/ssmt4-linux.desktop > "$stage/meta/gui/ssmt4-linux.desktop"
snap pack --filename="${name}_amd64.snap" "$stage" /output
