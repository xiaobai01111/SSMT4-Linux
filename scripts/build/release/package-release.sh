#!/usr/bin/env bash
set -euo pipefail
source scripts/build/release/release-resource.sh

tag=${SSMT4_RELEASE_TAG:?请设置 Cargo 已校验的发布标签}
[[ $tag =~ ^v[0-9][a-zA-Z0-9.+-]*$ ]] || { echo '发布标签不能用作目录名' >&2; exit 1; }
# GitHub 会重命名带特殊字符的附件；使用 SemVer 本身不允许的下划线代替 +。
bundle=SSMT4-Linux-${tag//+/_}-linux-$(uname -m)
destination=$(realpath -e -- "${1:?请指定已存在的输出目录}")
staging=$(mktemp -d)
trap 'rm -rf -- "$staging"' EXIT
root=$staging/$bundle

install -D -m 755 target/release/ssmt4-linux "$root/target/release/ssmt4-linux"
# 标签工作流保留轻量 tar（系统 Electron），应用文件和日志查看器与离线安装包共用清单。
revision=$(release_resource_revision)
mkdir -p "$root/resource"
git --no-replace-objects --git-dir=resource/.git archive "$revision" -- Game ':(glob)Runtime/**/*.toml' ':(glob)*/sources.toml' | tar -xf - -C "$root/resource"
# 资源快照也只交付索引声明的文件，复用本地打包的同一校验器。
if [[ -d $root/resource/Runtime ]]; then mv "$root/resource/Runtime" "$staging/Runtime"; fi
python3 -I scripts/build/linux/resources/runtime.py "$staging/Runtime" "$root/resource/Runtime"
bash scripts/build/linux/common/stage-app.sh "$root"

# 宿主以当前目录定位 Electron 应用和种子资源，因此从外部启动时也要先切目录。
cat > "$root/SSMT4-Linux" <<'SH'
#!/bin/sh
set -eu
CDPATH= cd -- "$(dirname -- "$0")"
# 轻量包从 PATH 使用系统 Electron，不继承其他安装格式的运行时。
unset SSMT4_INSTALLED_LAUNCHER SSMT4_ELECTRON
if [ "$#" -eq 0 ]; then set -- desktop; fi
exec ./target/release/ssmt4-linux "$@"
SH
chmod +x "$root/SSMT4-Linux"
archive=$destination/$bundle.tar.gz
tar -czf "$archive" -C "$staging" "$bundle"
printf '%s\n' "$archive"
