#!/usr/bin/env bash
set -euo pipefail

[[ $# == 3 || $# == 4 ]] || { echo '用法：bash scripts/build/linux/native/package.sh PAYLOAD OUTPUT VERSION [prebuilt|source|local]' >&2; exit 2; }
payload=$(realpath -e -- "$1")
output=$(realpath -e -- "$2")
version=$3
format_dir=$(dirname -- "$(realpath -- "$0")")
bash "$format_dir/rpm-version.sh" "$version" >/dev/null || {
  echo '原生包需要 SemVer 版本号' >&2; exit 2;
}
[[ -d $payload && -d $output ]]
linux=${format_dir%/*}
source "$linux/resources/build-sources.sh"
source "$linux/common/docker-mount.sh"
source "$linux/common/time-stage.sh"
# 输出先写入同一文件系统的临时目录，失败时不交付半套原生包。
staging=$(mktemp -d -- "$output/.native.XXXXXX")
trap 'rm -rf -- "$staging"' EXIT

package_target() {
  local arch=$1 image=$2 ext=$3
  shift 3
  local file=SSMT4-Linux_${version}_$arch.$ext
  printf '构建 %s 原生包\n' "$file" >&2
  # 只输出包字节，宿主侧不产生 root 所有的文件。
  time_stage "$ext 打包" docker run --rm --platform linux/amd64 "$@" --mount "$(mount_bind "$format_dir" /scripts readonly)" \
    --mount "$(mount_bind "$payload" /payload readonly)" \
    "$image" bash /scripts/build.sh "$version" "$ext" > "$staging/$file"
}

deb_image=$(build_source '.images.debian | container_image')
package_target amd64 "$deb_image" deb
# 发布时只生成从本轮 SRPM 重建的安装包，避免再用预编译目录覆盖它。
case ${4-prebuilt} in
  prebuilt)
    rpm_base=$(build_source '.images.rpm | container_image')
    rpm_image=$(time_stage 'RPM 工具镜像' docker build --platform linux/amd64 --quiet \
      --build-arg "BASE_IMAGE=$rpm_base" -f "$format_dir/rpm.Dockerfile" "$format_dir")
    package_target x86_64 "$rpm_image" rpm --network none ;;
  source|local)
    args=()
    if [[ $4 == local ]]; then args+=(--local); fi
    export SSMT4_RPM_EXPECTED_RESOURCE="$payload/resource"
    time_stage 'RPM 源码打包和重建' bash "$format_dir/rpm-bundle.sh" "$staging" "$version" "${args[@]}" ;;
  *) echo '未知 RPM 构建方式' >&2; exit 2 ;;
esac
arch_image=$(build_source '.images.arch | container_image')
package_target x86_64 "$arch_image" pkg.tar.zst

# 全部原生包构建成功后再交付。
for artifact in "$staging"/*; do
  mv -fT -- "$artifact" "$output/${artifact##*/}"
  printf '%s/%s\n' "$output" "${artifact##*/}"
done
