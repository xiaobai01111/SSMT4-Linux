#!/usr/bin/env bash
set -euo pipefail
# 临时工作区只替换编译器、容器和其他格式的打包器，运行真实 Linux 入口及 RPM 交付逻辑。
repo=$(realpath -- "$(dirname -- "$0")/../..")
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
unset SSMT4_RELEASE_TAG SSMT4_RPM_BUILD_IMAGE
# 只复制打包脚本。夹具使用预发布版本，覆盖文件名中的连字符和 RPM 版本中的波浪号。
git init -q --template= --initial-branch=development
mkdir -p bin src-rust/databases/dev scripts
cp -r "$repo/scripts/build" scripts/
linux=scripts/build/linux
printf '{"version":"1.2.3-rc.1"}\n' > .version
cat > "$linux/common/payload.sh" <<'SH'
mkdir -p "$1/app/resource"
jq -r .version .version > "$1/app/VERSION"
SH
for pair in appimage:x86_64.AppImage flatpak:x86_64.flatpak snap:amd64.snap; do
    printf 'echo fixture > "$2/SSMT4-Linux_${3}_%s"\n' "${pair#*:}" > "$linux/${pair%:*}/package.sh"
done

# 固定和本地两种构建必须显式区分，未选中源码构建时不能调用本脚本。
cat > "$linux/native/source-rpm.sh" <<'SH'
set -eu
[[ -d $SSMT4_RPM_EXPECTED_RESOURCE ]]
if [[ -f release-resource.rev ]]; then [[ $# == 1 ]]; else [[ $2 == --local ]]; fi
mkdir "$1"
cd "$1"
echo spec > ssmt4-linux.spec
echo archive > ssmt4-linux-1.2.3~rc.1.tar.gz
echo source > ssmt4-linux-1.2.3~rc.1-1.src.rpm
sha256sum -- ssmt4-linux.spec *.tar.gz *.src.rpm > SHA256SUMS
if [[ ${FAULT:-} == digest ]]; then echo broken >> ssmt4-linux.spec; fi
SH
# 仅断网的重建命令可以产出 rebuilt。失败时模拟先写出一段数据再报错。
cat > bin/docker <<'SH'
#!/usr/bin/env bash
set -eu
case $1 in
    info) echo '[]' ;;
    build) echo image ;;
    run)
        if [[ " $* " == *' --user builder '* ]]; then
            [[ " $* " == *' --network none '* && " $* " == *'target=/source,readonly'* ]]
            echo rebuilt
            if [[ ${FAULT:-} == rebuild ]]; then exit 41; fi
        else echo prebuilt; fi ;;
esac
SH
chmod +x bin/docker
# 工具存在性检测可通过，实际误用这些工具则立即失败。
for tool in flatpak magick cargo; do ln -s /usr/bin/false "bin/$tool"; done
export PATH=$work/bin:$PATH
commit_fixture() {
    git add -- scripts .version
    if [[ -e release-resource.rev ]]; then git add -- release-resource.rev; fi
    git -c user.name=Test -c user.email=test@example.invalid commit -qm fixture
}
reject() {
    if bash "$linux/build.sh" "$@" >error.log 2>&1; then echo '构建本应失败' >&2; exit 1; fi
}
prefix=build/SSMT4-Linux_1.2.3-rc.1_
sources=${prefix}rpm-source
binary=${prefix}x86_64.rpm
# 普通开发分支保留快速构建，也可以显式选择源码包。
commit_fixture
bash "$linux/build.sh"
[[ ! -e $sources && $(<"$binary") == prebuilt ]]
bash "$linux/build.sh" --local-rpm
[[ $(<"$binary") == rebuilt && $(find "$sources" -type f | wc -l) == 3 ]]

# master 不传参数也必须重新生成六个安装包和源码材料，不能沿用上一次的文件。
git switch -qc master
mv build previous-build
SSMT4_RELEASE_TAG=v1.2.3-rc.1 reject
FAULT=rebuild reject
[[ ! -e $sources && ! -e $binary ]]
bash "$linux/build.sh"
[[ $(find build -maxdepth 1 -type f | wc -l) == 6 && $(<"$binary") == rebuilt ]]
[[ $(find "$sources" -type f | wc -l) == 3 ]]
(cd "$sources" && sha256sum -- ssmt4-linux.spec ssmt4-linux-1.2.3~rc.1-1.src.rpm | cmp - SHA256SUMS)

# 公开构建必须自动重建。资源指针缺失、摘要错误或只收到半个包都不得覆盖旧文件。
printf '%040d\n' 1 > release-resource.rev
commit_fixture
reject --local-rpm
echo previous > "$binary"
FAULT=digest reject
FAULT=rebuild reject
echo keep > "$sources/old.src.rpm"
reject
grep -Fxq keep "$sources/old.src.rpm"
mv "$sources/old.src.rpm" saved.rpm
[[ $(<"$binary") == previous ]]
bash "$linux/build.sh"
[[ $(<"$binary") == rebuilt ]]
# 不允许工作区删除了固定文件的提交变成本地构建。
mv release-resource.rev saved.rev
reject
echo 'Linux 默认打包、开发试打、固定资源构建和失败保护通过'
