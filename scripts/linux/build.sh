#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "$(realpath -- "$0")")/../.."
source scripts/linux/time-stage.sh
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
for tool in docker flatpak flock curl git tar unzip jq python3 pnpm; do
    command -v "$tool" >/dev/null || { echo "缺少 Linux 发布工具：$tool" >&2; exit 1; }
done
security=$(docker info --format '{{json .SecurityOptions}}') || { echo '构建 Linux 安装包需要可访问的 Docker Engine。' >&2; exit 1; }
# rootless 容器中的 0 映射回当前桌面用户；普通 daemon 则直接使用调用者的 UID/GID。
export SSMT4_BUILD_UID="$(id -u):$(id -g)"
if [[ $security == *name=rootless* ]]; then SSMT4_BUILD_UID=0:0; fi
command -v magick >/dev/null || command -v convert >/dev/null || { echo '构建 Flatpak 图标需要 ImageMagick' >&2; exit 1; }
# 各格式共享只读运行树；任何格式失败都不发布半份新版本，也不清空旧版本。
mkdir -p build target
work=$(mktemp -d "$PWD/target/linux-build.XXXXXXXX")
output=$(mktemp -d "$PWD/build/.staging.XXXXXXXX")
trap 'rm -rf -- "$work" "$output"' EXIT
bash scripts/linux/payload.sh "$work"
version=$(< "$work/app/VERSION")
for format in native appimage flatpak snap; do
    printf '\n=== %s (%s) ===\n' "$format" "$version"
    time_stage "$format" bash "scripts/linux/$format.sh" "$work/app" "$output" "$version"
done
# 先核实本次六个安装包均已生成，再交付；不把缓存、清单或临时文件当作产物。
packages=(amd64.deb x86_64.rpm x86_64.pkg.tar.zst x86_64.AppImage x86_64.flatpak amd64.snap)
prefix=SSMT4-Linux_${version}_
for suffix in "${packages[@]}"; do
    [[ -s $output/$prefix$suffix ]] || { echo "缺少安装包：$prefix$suffix" >&2; exit 1; }
done
for suffix in "${packages[@]}"; do mv -fT -- "$output/$prefix$suffix" "build/$prefix$suffix"; done
printf '发布目录：%s/build\n' "$PWD"
