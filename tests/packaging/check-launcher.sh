#!/usr/bin/env bash
set -euo pipefail
launcher=$(realpath -es -- "${1:?请提供公开启动器路径}")
version=${2:?请提供发行版本}
home=$(mktemp -d)
trap 'rm -rf -- "$home"' EXIT
cd "$home"
# 不继承显示、会话或应用环境；从包外运行也不能触碰用户已有数据。
run() { env -i HOME="$home" PATH="$PATH" "$launcher" "$@"; }
help=$(run --help)
[[ $help == *'SSMT4-Linux --help'* ]]
actual=$(run --version)
hash=${actual#"$version"-}
[[ $actual == "$version-$hash" && $hash =~ ^[0-9a-f]{7}$ ]] || { echo "构建号与发行版本不符：$actual" >&2; exit 1; }
if [ -n "$(find . -mindepth 1 -print -quit)" ]; then
    echo '帮助或版本查询写入了 HOME。' >&2
    exit 1
fi

status=$(run db status)
grep -Fxq 'mode: production' <<< "$status"
if run db status '' >/dev/null 2>&1; then
    echo '启动器丢弃了空参数。' >&2
    exit 1
fi
# 生产宿主拒绝旧日志开关；若把空首参当成无参，开关会被 desktop 吞掉。
if diagnostic=$(run '' --rust-logs=debug 2>&1) || [[ $diagnostic != *'日志等级由开发或生产启动方式决定'* ]]; then
    printf '空首参未按普通参数传给宿主：%s\n' "$diagnostic" >&2
    exit 1
fi
