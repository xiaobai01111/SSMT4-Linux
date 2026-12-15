#!/usr/bin/env bash
set -euo pipefail

# 构建器日志不能混进发往宿主的原生包字节流。
exec 3>&1 >&2
export LC_ALL=C
umask 022

version=$1 ext=$2
work=/work
app=$work/ssmt4-linux.$ext
tree=$work/tree
bash /scripts/stage-tree.sh /payload "$tree"

# 原生包修订号独立于上游版本；构建元数据不参与 SemVer 优先级。
upstream=${version%%+*}
if [ "$ext" = deb ]; then
  source /scripts/deb.sh
elif [ "$ext" = rpm ]; then
  source /scripts/rpm.sh
elif [ "$ext" = pkg.tar.zst ]; then
  source /scripts/arch.sh
fi

[[ -s $app ]]
cat -- "$app" >&3
