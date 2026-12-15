#!/usr/bin/env bash
set -euo pipefail
root=${1:?请提供暂存目录}
# 调用方已选好资源来源；共享的应用暂存步骤不再访问资源工作树或版本指针。
test -s "$root/resource/resource/sources.toml"
test -s "$root/resource/SSMT4-Linux/sources.toml"
python3 -I scripts/build/linux/resources/runtime.py "$root/resource/Runtime"
mkdir -p "$root"/{.output,public,src,electron,locales}
test -s .output/public/index.html
cp -a .output/public "$root/.output/"
cp -a public/icon.png "$root/public/"
cp -a electron/{main.mjs,preload.cjs,entry,ipc,transport} "$root/electron/"
cp -a src/{shared,windows} "$root/src/"
# Electron 直接读取安装目录的 TOML。复制解析器发行文件，不能留下指向构建机的 pnpm 链接。
install -Dm644 -t "$root/node_modules/smol-toml" node_modules/smol-toml/{package.json,LICENSE}
cp -a node_modules/smol-toml/dist "$root/node_modules/smol-toml/"
# 独立窗口只打包编译后的脚本和 HTML 引用的发行文件，不复制开发缓存或整份依赖树。
install -Dm644 -t "$root/.nuxt/windows" .nuxt/windows/{notification.js,live.js,history.js,render.cjs}
cp -a locales/{en.json,zh-CN.json,onboarding} "$root/locales/"
# 这里是应用入口描述，不把仓库的开发脚本和依赖安装钩子交给终端用户。
jq '{name, productName, type, main, desktopName}' package.json > "$root/package.json"
mapfile -t assets < <(grep -hoE '(src|href)="(\.\./){3}node_modules/[^" ]+"' \
  src/windows/{logViewer,startupRescue}/index.html | cut -d'"' -f2 | cut -c10- | sort -u)
((${#assets[@]}))
for asset in "${assets[@]}"; do install -Dm644 "$asset" "$root/$asset"; done
for dep in daisyui element-plus vue; do install -Dm644 "node_modules/$dep/LICENSE" "$root/node_modules/$dep/LICENSE"; done
