#!/usr/bin/env bash
set -euo pipefail

version=${1:?请指定版本}
[[ $version =~ ^[a-zA-Z0-9][a-zA-Z0-9.+-]*$ ]]
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
appdir=$work/SSMT4.AppDir
name=SSMT4-Linux_${version}_x86_64.AppImage
mkdir -p "$appdir/app" "$work/home"
cp -a --no-preserve=ownership /payload/. "$appdir/app/"
bash /pack/appimage/stage-libraries.sh "$appdir/app"

# FUSE 挂载不支持 setuid；便携包使用 Chromium 的用户命名空间沙箱。
rm -f -- "$appdir/app/runtime/chrome-sandbox"
install -m 755 /pack/appimage/AppRun "$appdir/AppRun"
# 桌面集成工具会将 AppDir 入口替换为宿主上的 AppImage 路径。
sed 's/^Exec=.*/Exec=AppRun/' /payload/integration/ssmt4-linux.desktop > "$appdir/ssmt4-linux.desktop"
ln -s app/public/icon.png "$appdir/ssmt4-linux.png"
ln -s ssmt4-linux.png "$appdir/.DirIcon"

# 无须给 Docker 开放 FUSE，也禁止打包工具联网下载用户运行时。
cd "$work"
HOME=$work/home ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 appimagetool --no-appstream \
    --runtime-file /usr/local/share/appimage-runtime-x86_64 "$appdir" "$name"
# 检查 AppImage Type 2 的 41 49 02 标记，避免发布非镜像文件。
magic=$(od -An -tx1 -j8 -N3 "$name" | tr -d ' \n')
[ "$magic" = 414902 ]
install -m 755 "$name" "/output/$name"
