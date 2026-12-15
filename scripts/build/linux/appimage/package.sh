#!/usr/bin/env bash
set -euo pipefail

payload=$(realpath -e -- "${1:?请指定应用树}")
output=$(realpath -e -- "${2:?请指定已存在的输出目录}")
version=${3:?请指定版本}
format_dir=$(dirname -- "$(realpath -- "$0")")
linux=${format_dir%/*}
source "$linux/resources/build-sources.sh"
source "$linux/common/docker-mount.sh"
base_image=$(build_source '.images.debian | container_image')
releases=$(build_source 'def release:
    (.asset | ref_part) as $asset
    | {asset: $asset, metadata_url: (.metadata_url | https_url), download_url: (.asset_url | asset_url($asset))};
    .appimage | {tool: (.tool | release), runtime: (.runtime | release)}' -c)

# 宿主机用自己的网络下载并校验附件；Debian 镜像只负责工具运行环境。
image=$(
    # 命令替换默认不继承 errexit，下载或校验失败时不能继续调用 Docker。
    set -e
    context=$(mktemp -d)
    trap 'rm -rf -- "$context"' EXIT
    cp -- "$format_dir/Dockerfile" "$context/"
    APPIMAGE_RELEASES=$releases sh "$format_dir/fetch-tools.sh" "$context" >&2
    docker build --platform linux/amd64 --quiet --build-arg "BASE_IMAGE=$base_image" "$context"
)
exec docker run --rm --platform linux/amd64 --network none --user "${SSMT4_BUILD_UID:-$(id -u):$(id -g)}" \
    --mount "$(mount_bind "$payload" /payload readonly)" \
    --mount "$(mount_bind "$output" /output)" \
    --mount "$(mount_bind "$linux" /pack readonly)" \
    "$image" bash /pack/appimage/build.sh "$version"
