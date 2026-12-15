#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "$(realpath -- "$0")")/../../../.."
source scripts/build/linux/common/docker-mount.sh
source scripts/build/linux/resources/build-sources.sh
native=scripts/build/linux/native
umask 022
output=$(realpath -e -- "${1:?请指定本轮暂存目录}")
version=${2:?请指定版本号}
shift 2
rpm_version=$(bash "$native/rpm-version.sh" "$version")
prefix=SSMT4-Linux_${version}_
binary=${prefix}x86_64.rpm
sources=${prefix}rpm-source
[[ ! -e $output/$binary && ! -e $output/$sources ]]

# 源码包从提交导出，其余格式读取工作区。拒绝混入不同版本或未提交的构建输入。
commit=$(git rev-parse --verify HEAD)
paths=$(bash scripts/build/linux/common/build-fingerprint.sh --inputs)
mapfile -t inputs <<< "$paths"
changes=$(git status --porcelain -- "${inputs[@]}" LICENSE tests/packaging tests/frontend/tsconfig.json release-resource.rev)
if [[ -n $changes || $(git show "$commit:.version" | jq -er .version) != "$version" ]]; then
    echo 'RPM 源码包要求版本和构建输入与当前提交一致' >&2; exit 1
fi
work=$(mktemp -d -- "$output/.rpm.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
# CI 复用后续签名测试的构建镜像；普通工作站按项目清单选择同一份 Fedora 配方。
image=${SSMT4_RPM_BUILD_IMAGE:-}
if [[ -z $image ]]; then
    base=$(build_source '.images.rpm | container_image')
    image=$(docker build --quiet --platform linux/amd64 --build-arg "BASE_IMAGE=$base" \
        -f "$native/rpm-source.Dockerfile" "$native")
    [[ -n $image ]]
fi
SSMT4_RPM_BUILD_IMAGE=$image bash "$native/source-rpm.sh" "$work/source" "$@"

# 归档已嵌入 SRPM。先核对完整构建材料，再生成只含 SPEC 和 SRPM 的交付清单。
mkdir "$work/$sources"
(
    cd "$work/source"
    sha256sum --check --strict SHA256SUMS
    packages=(ssmt4-linux-"$rpm_version"-*.src.rpm)
    [[ ${#packages[@]} == 1 && -s ${packages[0]} && -s ssmt4-linux.spec ]]
    sha256sum -- ssmt4-linux.spec "${packages[0]}" > "$work/$sources/SHA256SUMS"
    mv -- ssmt4-linux.spec "${packages[0]}" "$work/$sources/"
)
# 只将本轮源码包挂进断网容器，重建产物通过标准输出返回，宿主不需要 root 权限。
docker run --rm --platform linux/amd64 --network none --user builder -e HOME=/home/builder \
    --mount "$(mount_bind "$work/$sources" /source readonly)" "$image" bash -ec '
        cd /source
        sha256sum --check --strict SHA256SUMS >&2
        cd "$HOME"
        rpmbuild --rebuild --define "_pkgverify_level digest" /source/*.src.rpm >&2
        files=("$HOME"/rpmbuild/RPMS/x86_64/*.rpm)
        [[ ${#files[@]} == 1 && -s ${files[0]} ]]
        cat -- "${files[0]}"
    ' > "$work/$binary"
# 构建期间切换分支或容器未输出安装包时，丢弃本次所有暂存文件。
[[ -s $work/$binary && $(git rev-parse HEAD) == "$commit" ]]
mv -T -- "$work/$sources" "$output/$sources"
mv -T -- "$work/$binary" "$output/$binary"
