#!/bin/sh
set -eu

tools=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
case "$#:${1-}" in
    0:) mode=project ;;
    1:--upstream) mode=upstream ;;
    *) echo '用法：pnpm check:quality [--upstream]' >&2; exit 2 ;;
esac

# 每次保留独立的原始报告，失败时也能逐项核对，不允许透传参数改变扫描范围。
mkdir -p target/quality-checks
run=$(mktemp -d target/quality-checks/run-XXXXXXXX)
report=$run/$mode.json
echo "报告：$report"
sh "$tools/quality-tool.sh" "$@" analyze . --format json > "$report"
jq -r '"受检文件 \(.files | length)，总分 \(.overallScore)"' "$report"
# 复用前后端的原值门禁。原版的拒绝结果不能被项目版的成功覆盖。
exec jq -ers -f "$tools/quality-gate.jq" "$report"
