#!/usr/bin/env bash
set -euo pipefail

payload=$(realpath -e -- "${1:?请指定应用树}")
output=$(realpath -e -- "${2:?请指定已存在的输出目录}")
version=${3:?请指定版本}
format_dir=$(dirname -- "$(realpath -- "$0")")
linux=${format_dir%/*}
source "$linux/resources/build-sources.sh"
source "$linux/common/docker-mount.sh"

# snap pack 只封装应用；不访问 Snap Store，也不另行交付目标系统的 base。
base_image=$(build_source '.images.snap | container_image')
image=$(docker build --platform linux/amd64 --quiet --build-arg "BASE_IMAGE=$base_image" "$format_dir")
exec docker run --rm --network none --platform linux/amd64 --user "${SSMT4_BUILD_UID:-$(id -u):$(id -g)}" \
    --mount "$(mount_bind "$payload" /payload readonly)" \
    --mount "$(mount_bind "$output" /output)" \
    --mount "$(mount_bind "$linux" /pack readonly)" \
    "$image" bash /pack/snap/build.sh "$version"
