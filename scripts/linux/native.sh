#!/usr/bin/env bash
set -euo pipefail

[ "$#" -eq 3 ] || { echo '用法：bash scripts/linux/native.sh PAYLOAD OUTPUT VERSION' >&2; exit 2; }
payload=$(realpath -e -- "$1")
output=$(realpath -e -- "$2")
version=$3
[[ $version =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$ ]] || {
  echo '原生包需要 SemVer 版本号' >&2; exit 2;
}
[[ -d $payload && -d $output ]]
scripts=$(dirname -- "$(realpath -- "$0")")
source "$scripts/build-sources.sh"
source "$scripts/docker-mount.sh"
source "$scripts/time-stage.sh"
# 输出先写入同一文件系统的临时目录，失败时不交付半套原生包。
staging=$(mktemp -d -- "$output/.native.XXXXXX")
trap 'rm -rf -- "$staging"' EXIT

package_target() {
  local arch=$1 image=$2 ext=$3
  shift 3
  local file=SSMT4-Linux_${version}_$arch.$ext
  printf '构建 %s 原生包\n' "$file" >&2
  # 只输出包字节，宿主侧不产生 root 所有的文件。
  time_stage "$ext 打包" docker run --rm --platform linux/amd64 "$@" --mount "$(mount_bind "$scripts/native" /scripts readonly)" \
    --mount "$(mount_bind "$payload" /payload readonly)" \
    "$image" bash /scripts/build.sh "$version" "$ext" > "$staging/$file"
}

deb_image=$(build_source '.images.debian | container_image')
package_target amd64 "$deb_image" deb
rpm_base=$(build_source '.images.rpm | container_image')
rpm_image=$(time_stage 'RPM 工具镜像' docker build --platform linux/amd64 --quiet \
  --build-arg "BASE_IMAGE=$rpm_base" -f "$scripts/native/rpm.Dockerfile" "$scripts/native")
package_target x86_64 "$rpm_image" rpm --network none
arch_image=$(build_source '.images.arch | container_image')
package_target x86_64 "$arch_image" pkg.tar.zst

# 全部原生包构建成功后再交付。
for artifact in "$staging"/*; do
  mv -fT -- "$artifact" "$output/${artifact##*/}"
  printf '%s/%s\n' "$output" "${artifact##*/}"
done
