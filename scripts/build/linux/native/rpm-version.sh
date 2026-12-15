#!/usr/bin/env bash
set -euo pipefail
# SemVer 的构建元数据不参与包版本比较。结果同时用作 Source0 文件名和 RPM 宏。
version=${1:?请提供版本号}
[[ $version =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$ ]] || exit 1
upstream=${version%%+*}
rpm_version=${upstream%%-*}
if [[ $upstream == *-* ]]; then
  prerelease=${upstream#*-}
  rpm_version+="~${prerelease//-/.}"
fi
printf '%s\n' "$rpm_version"
