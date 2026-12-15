#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "$(realpath -- "$0")")/../../.."
source scripts/build/linux/common/time-stage.sh
[[ $# == 0 || ( $# == 1 && $1 == --local-rpm ) ]] || {
    echo '用法：pnpm build:linux [--local-rpm]' >&2; exit 2
}
# 发布候选始终按固定提交构建，不得因丢失固定文件或传入开发参数切回本地快照。
rpm_mode=prebuilt
if [[ -e release-resource.rev || -n ${SSMT4_RELEASE_TAG:-} ]] || git cat-file -e HEAD:release-resource.rev 2>/dev/null; then
    [[ $# == 0 ]] || { echo '发布构建不能使用 --local-rpm' >&2; exit 2; }
    source scripts/build/release/release-resource.sh
    release_resource_revision >/dev/null
    git show HEAD:release-resource.rev | cmp - release-resource.rev
    rpm_mode=source
elif [[ ${1-} == --local-rpm || $(git branch --show-current) == master ]]; then
    # 本地主分支默认构建完整材料，其他开发分支仍可显式选择。
    rpm_mode=local
    echo 'RPM 使用本地主仓和资源仓的提交构建，未固定公开发布资源。'
fi
# 先指出阻止发布的文件，不等到下载资源和构建 Docker 镜像后才由 Cargo 报错。
pending=$(find src-rust/databases/dev -mindepth 1 -maxdepth 1 ! \( -name .keep -type f \) -print)
if [[ -n $pending ]]; then
    printf '错误：开发数据库目录仍有待处理文件，已停止构建 Linux 安装包：\n%s\n' "$pending" >&2
    printf '%s\n' '请将确认要发布的 SQL 移入 src-rust/databases/migrations/。若已有同版本迁移，请先核对文件名和内容，不要覆盖。' \
        '发布时 dev/ 只保留 .keep。处理后重新运行 pnpm build:linux；本命令不会自动移动文件或修改数据库。' >&2
    exit 1
fi
if ! machine=$(uname -sm) || ! [ "$machine" = 'Linux x86_64' ] || [ "$EUID" -eq 0 ]; then
    echo '请在 x86_64 Linux 下用普通用户构建' >&2
    exit 1
fi
tools=(docker flatpak flock curl git tar unzip jq python3 pnpm)
if [[ $rpm_mode != prebuilt ]]; then tools+=(cargo diff gzip); fi
for tool in "${tools[@]}"; do
    command -v "$tool" >/dev/null || { echo "缺少 Linux 发布工具：$tool" >&2; exit 1; }
done
security=$(docker info --format '{{json .SecurityOptions}}') || { echo '构建 Linux 安装包需要可访问的 Docker Engine。' >&2; exit 1; }
# rootless 容器中的 0 映射回当前桌面用户；普通 daemon 则直接使用调用者的 UID/GID。
export SSMT4_BUILD_UID="$(id -u):$(id -g)"
if [[ $security == *name=rootless* ]]; then SSMT4_BUILD_UID=0:0; fi
command -v magick >/dev/null || command -v convert >/dev/null || { echo '构建 Flatpak 图标需要 ImageMagick' >&2; exit 1; }
# 先在暂存目录生成所有格式。源码 RPM 单独重建，并核对共享运行树冻结的资源。
mkdir -p build target
work=$(mktemp -d "$PWD/target/linux-build.XXXXXXXX")
output=$(mktemp -d "$PWD/build/.staging.XXXXXXXX")
trap 'rm -rf -- "$work" "$output"' EXIT
bash scripts/build/linux/common/payload.sh "$work"
version=$(< "$work/app/VERSION")
for format in native appimage flatpak snap; do
    printf '\n=== %s (%s) ===\n' "$format" "$version"
    args=("$work/app" "$output" "$version")
    if [[ $format == native ]]; then args+=("$rpm_mode"); fi
    time_stage "$format" bash "scripts/build/linux/$format/package.sh" "${args[@]}"
done
# 先核实本次六个安装包均已生成，再交付；不把缓存、清单或临时文件当作产物。
packages=(amd64.deb x86_64.rpm x86_64.pkg.tar.zst x86_64.AppImage x86_64.flatpak amd64.snap)
prefix=SSMT4-Linux_${version}_
for suffix in "${packages[@]}"; do
    [[ -s $output/$prefix$suffix ]] || { echo "缺少安装包：$prefix$suffix" >&2; exit 1; }
done
if [[ $rpm_mode != prebuilt ]]; then
    # 只收本轮的源码材料，校验后再交付，不能从上次构建的 build/ 补齐。
    sources=${prefix}rpm-source
    (cd "$output/$sources" && sha256sum -- ssmt4-linux.spec *.src.rpm | cmp - SHA256SUMS)
    # 允许重复构建同版本，但不能把旧修订或用户文件混入新的交付目录。
    dest=build/$sources
    [[ ! -L $dest ]]
    if [[ -d $dest ]]; then
        for old in "$dest"/*; do
            [[ -e $old || -L $old ]] || continue
            [[ -f $old && ! -L $old && -f $output/$sources/${old##*/} ]] || {
                echo "源码交付目录有其他文件，请先移出：$old" >&2; exit 1
            }
        done
    fi
    mkdir -p -- "$dest"
    mv -f -- "$output/$sources/"{ssmt4-linux.spec,*.src.rpm,SHA256SUMS} "$dest/"
    printf 'RPM 源码材料：%s/build/%s\n' "$PWD" "$sources"
fi
for suffix in "${packages[@]}"; do mv -fT -- "$output/$prefix$suffix" "build/$prefix$suffix"; done
printf '发布目录：%s/build\n' "$PWD"
