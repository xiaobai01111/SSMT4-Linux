#!/usr/bin/env bash
# 用真实部署验证只读挂载及包管理器创建的硬链接。解压后复制文件会掩盖此类问题。
set -euo pipefail
bundle=$(realpath -e -- "${1:?请提供 Flatpak 单文件}")
version=${2:?请提供发行版本}
root=$(realpath -e -- "$(dirname -- "$0")/../..")
source "$root/scripts/build/linux/resources/build-sources.sh"
branch=$(build_source '.flatpak.branch | ref_part')
cache=$root/target/linux-flatpak-$branch/user
id=io.github.SSMT4Linux.SSMT4
[[ -d $cache/runtime ]] || { echo '缺少平台缓存，请先构建 Flatpak。' >&2; exit 1; }

# 只操作临时安装目录，平台沿用本地构建缓存，不注册远端或更改用户已有安装。
work=$(mktemp -d -- "$root/target/flatpak-check.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export HOME=$work/home FLATPAK_USER_DIR=$work/installation FLATPAK_SYSTEM_DIR=$work/system
export XDG_DATA_HOME=$HOME/data XDG_CONFIG_HOME=$HOME/config XDG_CACHE_HOME=$HOME/cache XDG_STATE_HOME=$HOME/state
mkdir "$HOME"
# 保留缓存内部的硬链接关系，不能把可写的测试仓库硬链接回原缓存。
cp -a --reflink=auto -- "$cache" "$FLATPAK_USER_DIR"
# 构建缓存可能留有旧版，强制在副本中重装并核实实际部署位置。
flatpak install --user --noninteractive --reinstall --no-deps --no-related --bundle "$bundle"
location=$(flatpak info --user --show-location "$id")
[[ $location == "$FLATPAK_USER_DIR"/app/* ]]

# 在同一沙箱内从空档案连续初始化两次，再检查宿主和桌面实际使用的声明。
flatpak run --user --unshare=network --command=sh "$id" -ec '
    HOME=$(mktemp -d)
    export HOME
    export XDG_CONFIG_HOME=$HOME/config XDG_CACHE_HOME=$HOME/cache XDG_DATA_HOME=$HOME/data XDG_STATE_HOME=$HOME/state
    cd "$HOME"
    stat -c "随包索引硬链接数 %h" /app/ssmt4/resource/Runtime/sources.toml >&2
    run() { /app/bin/ssmt4-linux "$@"; echo; }
    run storage-bootstrap
    run storage-bootstrap
    run ui-version read
    run resource-update games
    run resource-update runtime-status
    run runtime-snapshot
    # 桌面主进程还会单独解析安装目录，宿主快照成功不能代表桌面也可启动。
    cd /app/ssmt4
    ELECTRON_RUN_AS_NODE=1 runtime/electron --input-type=module <<"JS"
import { runtimeSnapshot, config } from "./src/shared/toml.ts"
const { version, modulePaths } = runtimeSnapshot()
const settings = config("src/shared/limits.toml")
console.log(JSON.stringify({ version, modulePaths, limits: Object.keys(settings).length }))
JS
' | jq -es --arg version "$version" '
    length == 7 and
    (.[0:2] | all(.resourceMissing != true and (.active.data | type == "string"))) and
    .[0].active.data == .[1].active.data and
    .[2].local == $version and (.[2].sources | length > 0) and
    (.[3] | type == "array" and length > 0) and
    .[4].sourceError == null and .[4].bundledVersion != null and .[4].bundledVersion == .[5].version and
    (.[5].modulePaths | length > 0) and (.[5].data | length > 0) and
    .[6].version == .[5].version and .[6].modulePaths == .[5].modulePaths and .[6].limits > 0
' >/dev/null
