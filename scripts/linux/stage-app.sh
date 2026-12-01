#!/usr/bin/env bash
set -euo pipefail
root=${1:?请提供暂存目录}
gitdir=${2:?请提供固定资源对象库}
revision=$(< release-resource.rev)
[[ $revision =~ ^[0-9a-f]{40}$ ]]
mkdir -p "$root"/{.output,resource,public,src,electron,locales}
test -s .output/public/index.html
cp -a .output/public "$root/.output/"
cp -a public/icon.png "$root/public/"
cp -a electron/{*.mjs,*.cjs,desktop,downloads,library,shared} "$root/electron/"
cp -a src/shared "$root/src/"
cp -a locales/{translate.mjs,en.json,zh-CN.json,onboarding} "$root/locales/"
# 这里是应用入口描述，不把仓库的开发脚本和依赖安装钩子交给终端用户。
jq '{name, productName, type, main, desktopName}' package.json > "$root/package.json"
# 独立日志窗口不经过 Nuxt；只复制其 HTML 引用的发行文件，而非整份 pnpm 依赖树。
mapfile -t assets < <(grep -oE '(src|href)="(\.\./){3}node_modules/[^" ]+"' electron/desktop/log-viewer/index.html | cut -d'"' -f2 | cut -c10-)
((${#assets[@]}))
for asset in "${assets[@]}"; do install -Dm644 "$asset" "$root/$asset"; done
for dep in daisyui element-plus vue; do install -Dm644 "node_modules/$dep/LICENSE" "$root/node_modules/$dep/LICENSE"; done
# 不复制可变的资源工作树和仓库维护脚本；播种、版本信息都取同一个 Git 对象。
git --no-replace-objects --git-dir="$gitdir" archive "$revision" -- Game ':(glob)*/sources.toml' | tar -xf - -C "$root/resource"
test -s "$root/resource/resource/sources.toml"
test -s "$root/resource/SSMT4-Linux/sources.toml"
