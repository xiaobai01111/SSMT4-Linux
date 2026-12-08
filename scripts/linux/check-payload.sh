#!/usr/bin/env bash
set -euo pipefail
root=$(realpath -e "${1:?请提供已组装的应用目录}")
version=${2:?请提供发行版本}
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
home=$work/home
mkdir "$home"
launcher=$work/SSMT4-Linux
ln -s -- "$root/launch" "$launcher"
bash "$(dirname -- "$0")/check-launcher.sh" "$launcher" "$version"
# 从空 HOME 而非源码树运行，无需联网；不允许用开发者已有的账本通过检查。
cd "$home"
export HOME=$home XDG_CONFIG_HOME=$home/config XDG_DATA_HOME=$home/data XDG_STATE_HOME=$home/state
"$launcher" storage-bootstrap |
    jq -e '(.resourceMissing != true) and (.active.data | type == "string")' >/dev/null
"$launcher" ui-version read |
    jq -e --arg version "$version" --arg build "$("$launcher" --version)" \
        '.local == $version and .build == $build and (.sources | length > 0)' >/dev/null
"$launcher" resource-update games |
    jq -e 'type == "array" and length > 0' >/dev/null
# 用随包解释器而不是 Node 验证加载 worker 的完整模块链，并核对一个实际校验回执。
printf '%s' '{"args":"","env":[]}' |
    ELECTRON_RUN_AS_NODE=1 "$root/runtime/electron" "$root/electron/library/game-runtime/worker.mjs" validate |
    jq -es '. == [null]' >/dev/null
