#!/usr/bin/env bash
set -euo pipefail

payload=$(realpath -e -- "${1:?请指定应用树}")
output=$(realpath -e -- "${2:?请指定已存在的输出目录}")
version=${3:?请指定版本}
scripts=$(dirname -- "$(realpath -- "$0")")
source "$scripts/docker-mount.sh"

# snap pack 只封装应用；不访问 Snap Store，也不另行交付目标系统的 base。
image=$(docker build --platform linux/amd64 --quiet "$scripts/snap")
exec docker run --rm --network none --platform linux/amd64 --user "${SSMT4_BUILD_UID:-$(id -u):$(id -g)}" \
    --mount "$(mount_bind "$payload" /payload readonly)" \
    --mount "$(mount_bind "$output" /output)" \
    --mount "$(mount_bind "$scripts" /pack readonly)" \
    "$image" bash /pack/snap/build.sh "$version"
