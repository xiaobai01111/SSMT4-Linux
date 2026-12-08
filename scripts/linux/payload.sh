#!/usr/bin/env bash
set -euo pipefail
source scripts/linux/time-stage.sh
source scripts/linux/build-sources.sh
work=${1:?请指定绝对临时构建目录}
root=$work/app
# 软件版本与资源快照独立；Cargo 会校验同一文件中的 SemVer、说明和标签。
version=$(jq -er '.version | strings | select(length > 0)' .version) || {
    echo '.version 缺少有效的软件版本号' >&2
    exit 1
}
# 只将冻结的随包资源交给后续步骤。
bash scripts/linux/snapshot-local-resources.sh "$root/resource"
cache=$PWD/target/linux-bookworm
mkdir -p "$root/bin" "$cache/cargo" "$cache/target"
# 使用与安装主机无关的 glibc 基线，不把 Arch 本机编译结果装进 Debian 包。
base_image=$(build_source '.images.rust | container_image')
time_stage 'Rust 工具镜像' docker build --platform linux/amd64 --build-arg "BASE_IMAGE=$base_image" \
    -t ssmt4-linux-rust:bookworm -f scripts/linux/rust.Dockerfile scripts/linux
# 主机和容器使用同一份构建输入清单；资源卷例外，只挂载先前冻结的快照。
mounts=()
while IFS= read -r input; do mounts+=(-v "$PWD/$input:/src/$input:ro"); done < <(bash scripts/linux/build-fingerprint.sh --inputs)
time_stage 'Rust 编译' docker run --rm --platform linux/amd64 --user "$SSMT4_BUILD_UID" \
    -e HOME=/tmp -e CARGO_HOME=/cache/cargo -e CARGO_TARGET_DIR=/cache/target -e SSMT4_LOCAL_PACKAGE_TAG="${SSMT4_RELEASE_TAG:-v$version}" \
    -v "$cache:/cache" -v "$work:/work" "${mounts[@]}" -v "$root/resource:/src/resource:ro" \
    -w /src ssmt4-linux-rust:bookworm \
    bash -ec 'cargo build --locked --release --bin ssmt4-linux && install -m755 /cache/target/release/ssmt4-linux /work/app/bin/'
# Cargo 校验过软件版本后，各安装格式才使用该版本命名。
printf '%s\n' "$version" > "$root/VERSION"
time_stage 'pnpm 安装依赖' pnpm install --frozen-lockfile
time_stage 'Nuxt 静态生成' pnpm run generate
bash scripts/linux/stage-app.sh "$root"
bash scripts/linux/electron.sh "$root"
install -m755 scripts/linux/launch "$root/launch"
install -Dm644 scripts/linux/ssmt4-linux.desktop "$root/integration/ssmt4-linux.desktop"
bash scripts/linux/check-payload.sh "$root" "$version"
