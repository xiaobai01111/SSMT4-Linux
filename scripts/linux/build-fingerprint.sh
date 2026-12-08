#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
# 此清单同时控制 Cargo 监听和打包容器的只读挂载；不遍历 HOME、Git、缓存或构建产物。
inputs=(Cargo.toml Cargo.lock src-rust electron src public locales nuxt.config.ts tsconfig.json
        package.json pnpm-lock.yaml pnpm-workspace.yaml .version scripts/linux)
if [[ ${1-} == --inputs ]]; then printf '%s\n' "${inputs[@]}"; exit 0; fi
if [[ $PROFILE == release ]]; then
    if [[ -n ${SSMT4_LOCAL_PACKAGE_TAG:-} ]]; then inputs+=(resource); else inputs+=(release-resource.rev); fi
fi
printf 'cargo:rerun-if-changed=%s\n' "${inputs[@]}"
# 归档结构区分路径和内容；忽略时钟、所有者和取出位置，未提交的源码仍参与 SHA-256。
digest=$({ printf '%s\0' "$PROFILE" "$TARGET"; tar --format=gnu --sort=name --mtime=@0 --owner=0 --group=0 \
    --numeric-owner --mode='u=rwX,go=rX' --hard-dereference --exclude-vcs --exclude=electron/tests \
    --exclude=src-rust/tests --exclude='src-rust/*/tests.rs' -cf - "${inputs[@]}"; } | sha256sum)
printf 'cargo:rustc-env=SSMT4_BUILD_HASH=%.7s\n' "$digest"
