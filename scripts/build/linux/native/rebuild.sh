#!/usr/bin/env bash
set -euo pipefail
# 仅从 SRPM 解开的快照构建，资源、前端依赖和 Electron 不访问外部来源。
version=$(jq -er .version .version)
[[ $(bash scripts/build/linux/native/rpm-version.sh "$version") == "$1" ]]
source scripts/build/release/release-resource.sh
release_resource_revision >/dev/null
export SSMT4_RELEASE_TAG="v$version" CARGO_NET_OFFLINE=true NUXT_TELEMETRY_DISABLED=1
export CARGO_HOME="$PWD/.cargo-home" CARGO_TARGET_DIR="$PWD/target" XDG_CACHE_HOME="$PWD/archives"
# 保留发行版加固选项。关闭调试信息，避免生产包携带本机构建路径。
export RUSTFLAGS="${RUSTFLAGS:-} -Cdebuginfo=0 -Cstrip=debuginfo -Ccodegen-units=16"
unset SSMT4_LOCAL_PACKAGE_TAG
root=$PWD/target/rpm-app
# Node 只供编译器使用，解压到 target/bin，和待安装的 rpm-app 分开。
node=$(bash scripts/build/linux/resources/verified-archive.sh node --offline)
mkdir -p target/bin
tar -xJf "$node" -C target --strip-components=1 --wildcards 'node-*/bin/node'
export PATH="$PWD/target/bin:$PATH"
cargo build --frozen --release --bin ssmt4-linux
test -n "$(find target/release/build -name vulkan-compat-probe -type f -print -quit)"
install -Dm755 target/release/ssmt4-linux "$root/bin/ssmt4-linux"
printf '%s\n' "$version" > "$root/VERSION"
cp -a resource "$root/"
# 直接调用锁定的 Nuxt，不调用会自动安装依赖的包管理器。
node node_modules/nuxt/bin/nuxt.mjs generate
bash scripts/build/linux/common/finish-payload.sh "$root" --offline
