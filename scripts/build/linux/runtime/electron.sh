#!/usr/bin/env bash
set -euo pipefail
root=${1:?请提供应用暂存目录}
linux=$(dirname -- "$(realpath -- "$0")")/..
archive=$(bash "$linux/resources/verified-archive.sh" electron "${2-}")
mkdir -p "$root/runtime"
unzip -q "$archive" -d "$root/runtime"
[[ -x $root/runtime/electron && ! -L $root/runtime/electron ]]
[[ -f $root/runtime/chrome-sandbox && ! -L $root/runtime/chrome-sandbox ]]
# 系统包在 root 拥有的安装目录内设置沙盒权限；不在用户可写暂存区设置 setuid。
chmod 0755 "$root/runtime/chrome-sandbox"
