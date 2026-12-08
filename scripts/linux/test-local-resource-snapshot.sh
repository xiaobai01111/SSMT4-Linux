#!/usr/bin/env bash
set -euo pipefail
snapshot=$(realpath -- "$(dirname -- "$0")/snapshot-local-resources.sh")
fingerprint=$(realpath -- "$(dirname -- "$0")/build-fingerprint.sh")
work=$(realpath -- "$(mktemp -d)")
trap 'rm -rf -- "$work"' EXIT
cd "$work"
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null

# 外层仓库模拟主项目；资源目录既可能有独立的 Git 索引，也可能没有。
git init --quiet
git init --quiet resource
mkdir -p resource/{Game/demo,Game/replaced,resource,SSMT4-Linux,Tool/nested,scripts} outside
printf 'sources = []\n' > resource/resource/sources.toml
printf 'version = "1.0.0"\n' > resource/SSMT4-Linux/sources.toml
printf '%s\n' committed > resource/Game/demo/asset
printf '%s\n' deleted > resource/Game/demo/deleted
printf '%s\n' replaced > resource/Game/replaced/asset
printf '%s\n' .env '*.log' > resource/Game/demo/.gitignore
printf '%s\n' tool > resource/Tool/sources.toml
printf '%s\n' unrelated | tee resource/{sources.toml,Tool/nested/sources.toml,scripts/maintain.sh} >/dev/null
git -C resource add .
git -C resource -c user.name=Test -c user.email=test@example.org -c commit.gpgSign=false commit --quiet -m fixture

# 同一路径在提交、暂存区和工作树中各有不同字节，从未创建版本固定文件。
printf '%s\n' staged > resource/Game/demo/asset
git -C resource add Game/demo/asset
printf '%s\n' dirty > resource/Game/demo/asset
printf 'version = "1.0.1"\n' > resource/SSMT4-Linux/sources.toml
printf '%s\n' new > 'resource/Game/demo/new asset'
printf '%s\n' secret | tee resource/Game/demo/{.env,debug.log} outside/asset >/dev/null
rm -- resource/Game/{demo/deleted,replaced/asset}
rmdir resource/Game/replaced
ln -s "$work/outside" resource/Game/replaced
ln -s "$work/outside/asset" resource/Game/demo/linked

# 即使 Git 子模块目录下有普通文件，也不能当作游戏资产导出。
git -C resource update-index --add --cacheinfo "160000,$(git -C resource rev-parse HEAD),Game/submodule"
mkdir resource/Game/submodule
printf '%s\n' submodule > resource/Game/submodule/asset
bash "$snapshot" "$work/frozen"
[[ $(< frozen/SSMT4-Linux/sources.toml) = 'version = "1.0.1"' ]]
[[ $(< frozen/resource/sources.toml) = 'sources = []' ]]
[[ $(< frozen/Tool/sources.toml) = tool ]]
[[ $(< frozen/Game/demo/asset) = dirty && $(< 'frozen/Game/demo/new asset') = new ]]
for path in .git scripts sources.toml Tool/nested Game/{replaced,submodule,demo/{deleted,.gitignore,.env,debug.log,linked}}; do
    [[ ! -e frozen/$path && ! -L frozen/$path ]]
done
[[ ! -e release-resource.rev ]]

# 原地覆盖而不是重命名，确保会发现指向原文件的硬链接。
printf '%s\n' later > resource/Game/demo/asset
printf 'version = "1.0.2"\n' > resource/SSMT4-Linux/sources.toml
[[ $(< frozen/Game/demo/asset) = dirty && $(< frozen/SSMT4-Linux/sources.toml) = 'version = "1.0.1"' ]]

# 解包目录不应误用外层主项目的索引。
mv resource checkout
cp -a frozen resource
ln -s "$work/outside" resource/Game/replaced
mkdir -p resource/Game/submodule/.git
printf '%s\n' submodule > resource/Game/submodule/asset
bash "$snapshot" "$work/plain"
diff -r --no-dereference frozen plain

# 每个必需路径缺失时，错误应定位到资源目录中的原始路径。
for missing in Game resource/sources.toml SSMT4-Linux/sources.toml; do
    mv -- "resource/$missing" absent
    if bash "$snapshot" "$work/incomplete" 2> error; then
        printf '缺少 resource/%s 时不应生成快照\n' "$missing" >&2
        exit 1
    fi
    grep -Fq "resource/$missing" error
    mv -- absent "resource/$missing"
done

# 同一版本冻结两次得到同一构建号；时间戳不能改变它，实际交付文件或程序内容变化必须改变它。
mkdir build-inputs
cd build-inputs
while IFS= read -r input; do mkdir -p -- "$input"; done < <(bash "$fingerprint" --inputs)
cp -a ../frozen resource
build_id() {
    local output
    output=$(PROFILE=release TARGET=x86_64-unknown-linux-gnu SSMT4_LOCAL_PACKAGE_TAG=v1.0.1 bash "$fingerprint")
    printf '1.0.1-%s\n' "${output##*=}"
}
first=$(build_id)
[[ $first =~ ^1\.0\.1-[0-9a-f]{7}$ ]]
touch -d @10 resource/Game/demo/asset
[[ $(build_id) == "$first" ]]
printf 'uncommitted source\n' > src/changed.ts
second=$(build_id)
[[ $second != "$first" ]]
printf 'changed resource\n' > resource/Game/demo/asset
[[ $(build_id) != "$second" ]]
