#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "$(realpath -- "$0")")/../../../.."
source scripts/build/release/release-resource.sh
[[ $# == 1 || ( $# == 2 && $2 == --local ) ]] || {
    echo '用法：bash scripts/build/linux/native/source-rpm.sh 新输出目录 [--local]' >&2
    exit 2
}
output=$(realpath -m -- "$1")
[[ ! -e $output && ! -L $output ]] || { echo '输出目录已存在，请选择新目录' >&2; exit 1; }
# 先在同一文件系统完成检查和摘要生成，成功后再整体交付。
mkdir -p -- "$(dirname -- "$output")"
work=$(mktemp -d -- "$output.tmp.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work"/{source,release,rpm/SOURCES}

# 只从提交导出构建清单列出的文件，排除工作区、密钥、本地依赖和用户数据。
commit=$(git rev-parse --verify 'HEAD^{commit}')
paths=$(bash scripts/build/linux/common/build-fingerprint.sh --inputs)
mapfile -t inputs <<< "$paths"
git archive "$commit" -- "${inputs[@]}" LICENSE tests/packaging tests/frontend/tsconfig.json | tar -xf - -C "$work/source"
printf '%s\n' "$commit" > "$work/source/application.rev"

# 公开构建必须匹配固定的完整 SHA。本地开发快照只能显式选择并记录实际提交。
if [[ ${2-} == --local ]]; then
    [[ -e resource/.git ]] || { echo "本地快照要求独立的资源仓库" >&2; exit 1; }
    git -C resource rev-parse --verify 'HEAD^{commit}' > "$work/source/release-resource.rev"
else
    git cat-file -e "$commit:release-resource.rev" 2>/dev/null || {
        echo '当前提交没有 release-resource.rev。请使用公开快照，或用 --local 测试本地资源提交。' >&2
        exit 1
    }
    git show "$commit:release-resource.rev" > "$work/source/release-resource.rev"
fi
revision=$(cd "$work/source" && release_resource_revision)
repo=$PWD/resource
if [[ ! -e $repo/.git ]] || ! git --no-replace-objects -C "$repo" cat-file -e "$revision^{commit}" 2>/dev/null; then
    repo=$work/upstream
    git init --quiet "$repo"
    (export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1; fetch_release_resource "$repo/.git" "$revision")
fi
mkdir "$work/resource"
git --no-replace-objects -C "$repo" archive "$revision" -- Game ':(glob)Runtime/**/*.toml' ':(glob)*/sources.toml' |
    tar -xf - -C "$work/resource"
(cd "$work" && bash source/scripts/build/linux/resources/snapshot-local-resources.sh "$work/source/resource")
# 多格式打包已经冻结了一份资源。逐个对比文件，避免 RPM 和其余安装包使用不同内容。
if [[ -n ${SSMT4_RPM_EXPECTED_RESOURCE:-} ]]; then
    diff -qr --no-dereference -- "$SSMT4_RPM_EXPECTED_RESOURCE" "$work/source/resource" || {
        echo '随包资源与源码快照不一致，请核对资源提交和本地改动' >&2; exit 1
    }
fi

# 新目录内按锁文件备齐第三方依赖。跳过依赖安装脚本，应用在重建阶段编译。
cd "$work/source"
native=scripts/build/linux/native
version=$(bash "$native/rpm-version.sh" "$(jq -er .version .version)")
[[ pnpm@$(pnpm --version) == "$(jq -er .packageManager package.json)" ]] || {
    echo '请安装 package.json 中指定的 pnpm 版本' >&2
    exit 1
}
mkdir -p .cargo archives/ssmt4-linux-build
cargo vendor --locked --versioned-dirs vendor > .cargo/config.toml
pnpm install --frozen-lockfile --ignore-scripts --config.package-import-method=copy
for kind in node electron; do
    archive=$(bash scripts/build/linux/resources/verified-archive.sh "$kind")
    cp -- "$archive" archives/ssmt4-linux-build/
done

# 固化宏，保证拿到源码包的机器无需原构建命令或本地工作目录。
spec=ssmt4-linux.spec
{
    printf '%%global ssmt4_version %s\n%%global ssmt4_from_source 1\n' "$version"
    cat "$native/$spec"
} > "$work/release/$spec"
name=ssmt4-linux-$version
mv -- "$work/source" "$work/$name"
cd "$work"
# 排除记录了准备机器的缓存位置和项目路径的 pnpm 状态文件。
tar --sort=name --owner=0 --group=0 --numeric-owner --exclude=node_modules/.modules.yaml \
    --exclude=node_modules/.pnpm-workspace-state-v1.json -cf - "$name" | gzip -1n > "rpm/SOURCES/$name.tar.gz"
# 多格式打包复用重建镜像，无需在宿主安装 RPM 工具。单独调用仍可直接使用 rpmbuild。
if [[ -n ${SSMT4_RPM_BUILD_IMAGE:-} ]]; then
    source "$name/scripts/build/linux/common/docker-mount.sh"
    docker run --rm --platform linux/amd64 --network none --user "${SSMT4_BUILD_UID:?}" -e HOME=/tmp \
        --mount "$(mount_bind "$work/rpm" /work)" --mount "$(mount_bind "$work/release" /spec readonly)" \
        "$SSMT4_RPM_BUILD_IMAGE" rpmbuild -bs --define '_topdir /work' "/spec/$spec"
else
    rpmbuild -bs --define "_topdir $work/rpm" "release/$spec"
fi
mv -- "rpm/SOURCES/$name.tar.gz" rpm/SRPMS/*.src.rpm release/
(cd release && sha256sum -- "$spec" "$name.tar.gz" *.src.rpm > SHA256SUMS)
mv -T -- release "$output"
printf '源码包目录 %s\n主仓 %s\n资源 %s\n' "$output" "$commit" "$revision"
