#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
cache=$root/target/check-tools
prefix=$cache/eff-u-code-2.2.2-bash-0.23.3-r1
command=$prefix/lib/node_modules/eff-u-code/bin/fuck-u-code.js

if [ ! -f "$command" ]; then
    (
        mkdir -p -- "$cache"
        pending=$(mktemp -d "$cache/install.XXXXXXXX")
        trap 'rm -rf -- "$pending"' 0
        # 安装输出不能混入质量报告；专用前缀不改写用户安装或应用依赖。
        npm install --global --prefix "$pending" --ignore-scripts --no-audit --no-fund \
            --registry=https://registry.npmjs.org eff-u-code@2.2.2 tree-sitter-bash@0.23.3 >&2
        modules=$pending/lib/node_modules
        # 内置 Bash WASM 引用运行时未导出的 isalpha；上游同 ABI 语法不会退回正则解析。
        cp -- "$modules/tree-sitter-bash/tree-sitter-bash.wasm" \
            "$modules/eff-u-code/node_modules/tree-sitter-wasms/out/tree-sitter-bash.wasm"
        # 分析器仍输出原始 JSON；安装时修正语法识别，不在门禁层改分或排除文件。
        git -C "$root" apply --directory="target/check-tools/${pending##*/}/lib/node_modules/eff-u-code" \
            "$root/scripts/checks/eff-u-code-2.2.2.patch" >&2
        # 两个门禁可同时准备工具，只能发布已经装好语法模块的目录。
        mv -nT -- "$pending" "$prefix"
    )
fi
exec node "$command" "$@"
