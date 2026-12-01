#!/usr/bin/env bash
set -euo pipefail
source scripts/linux/time-stage.sh
work=${1:?请指定绝对临时构建目录}
root=$work/app
revision=$(< release-resource.rev)
[[ $revision =~ ^[0-9a-f]{40}$ ]] || { echo 'release-resource.rev 不是完整提交号' >&2; exit 1; }
# 优先使用开发者已有的固定对象；缺失时只在私有构建目录获取，不切换或修改资源工作树。
gitdir=$work/resource.git
git init --quiet --bare "$gitdir"
source=https://github.com/xiaobai01111/SSMT4-Linux-resource.git
if git --no-replace-objects --git-dir=resource/.git cat-file -e "$revision^{commit}" 2>/dev/null; then source=$(realpath resource); fi
git --git-dir="$gitdir" -c fetch.writeCommitGraph=false fetch --quiet --no-tags --depth=1 "$source" "$revision"
version=$(git --no-replace-objects --git-dir="$gitdir" show "$revision:SSMT4-Linux/sources.toml" | python3 -c 'import sys,tomllib; print(tomllib.load(sys.stdin.buffer)["version"])')
cache=$PWD/target/linux-bookworm
mkdir -p "$root/bin" "$cache/cargo" "$cache/target"
# 使用与安装主机无关的 glibc 基线，不把 Arch 本机编译结果装进 Debian 包。
time_stage 'Rust 工具镜像' docker build --platform linux/amd64 -t ssmt4-linux-rust:bookworm -f scripts/linux/rust.Dockerfile scripts/linux
time_stage 'Rust 编译' docker run --rm --platform linux/amd64 --user "$SSMT4_BUILD_UID" \
    -e HOME=/tmp -e CARGO_HOME=/cache/cargo -e CARGO_TARGET_DIR=/cache/target -e SSMT4_RELEASE_TAG="${SSMT4_RELEASE_TAG:-v$version}" \
    -v "$cache:/cache" -v "$PWD/electron/desktop/appearance.json:/src/electron/desktop/appearance.json:ro" \
    -v "$PWD/electron/downloads/limits.json:/src/electron/downloads/limits.json:ro" \
    -v "$PWD/electron/shared/game-runtime-defaults.json:/src/electron/shared/game-runtime-defaults.json:ro" \
    -v "$work:/work" -v "$PWD/src-rust:/src/src-rust:ro" -v "$PWD/Cargo.toml:/src/Cargo.toml:ro" \
    -v "$PWD/Cargo.lock:/src/Cargo.lock:ro" -v "$PWD/release-resource.rev:/src/release-resource.rev:ro" \
    -v "$gitdir:/src/resource/.git:ro" -w /src ssmt4-linux-rust:bookworm \
    bash -ec 'cargo build --locked --release --bin ssmt4-linux && install -m755 /cache/target/release/ssmt4-linux /work/app/bin/'
# Cargo 已校验版本和标签；文件名、版本回执与首启资源由同一提交生成。
printf '%s\n' "$version" > "$root/VERSION"
time_stage 'pnpm 安装依赖' pnpm install --frozen-lockfile
time_stage 'Nuxt 静态生成' pnpm run generate
bash scripts/linux/stage-app.sh "$root" "$gitdir"
bash scripts/linux/electron.sh "$root"
install -m755 scripts/linux/launch "$root/launch"
install -Dm644 scripts/linux/ssmt4-linux.desktop "$root/integration/ssmt4-linux.desktop"
bash scripts/linux/check-payload.sh "$root" "$version"
