#!/usr/bin/env bash
set -euo pipefail
root=${1:?请提供暂存目录}
# 调用方已选好资源来源；共享的应用暂存步骤不再访问资源工作树或版本指针。
test -s "$root/resource/resource/sources.toml"
test -s "$root/resource/SSMT4-Linux/sources.toml"
mkdir -p "$root"/{.output,public,src,electron,locales}
test -s .output/public/index.html
cp -a .output/public "$root/.output/"
cp -a public/icon.png "$root/public/"
cp -a electron/{*.mjs,*.cjs,desktop,downloads,library,shared} "$root/electron/"
cp -a src/shared "$root/src/"
cp -a locales/{translate.mjs,en.json,zh-CN.json,onboarding} "$root/locales/"
# 这里是应用入口描述，不把仓库的开发脚本和依赖安装钩子交给终端用户。
jq '{name, productName, type, main, desktopName}' package.json > "$root/package.json"
# 独立窗口不经过 Nuxt；只复制其 HTML 引用的发行文件，而非整份 pnpm 依赖树。
mapfile -t assets < <(grep -hoE '(src|href)="(\.\./){3}node_modules/[^" ]+"' \
  electron/desktop/{log-viewer,startup-rescue}/index.html | cut -d'"' -f2 | cut -c10- | sort -u)
((${#assets[@]}))
for asset in "${assets[@]}"; do install -Dm644 "$asset" "$root/$asset"; done
for dep in daisyui element-plus vue; do install -Dm644 "node_modules/$dep/LICENSE" "$root/node_modules/$dep/LICENSE"; done
