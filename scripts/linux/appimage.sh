#!/usr/bin/env bash
set -euo pipefail

payload=$(realpath -e -- "${1:?请指定应用树}")
output=$(realpath -e -- "${2:?请指定已存在的输出目录}")
version=${3:?请指定版本}
scripts=$(dirname -- "$(realpath -- "$0")")
source "$scripts/docker-mount.sh"

# 在 Debian 12 中检查实际 ELF 依赖，避免继承构建机的 glibc 或共享库。
image=$(docker build --platform linux/amd64 --quiet "$scripts/appimage")
exec docker run --rm --platform linux/amd64 --network none --user "${SSMT4_BUILD_UID:-$(id -u):$(id -g)}" \
    --mount "$(mount_bind "$payload" /payload readonly)" \
    --mount "$(mount_bind "$output" /output)" \
    --mount "$(mount_bind "$scripts" /pack readonly)" \
    "$image" bash /pack/appimage/build.sh "$version"
