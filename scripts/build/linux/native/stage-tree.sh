#!/usr/bin/env bash
set -euo pipefail
# 容器可直接设置所有权。非特权用户重建源码包时，归属由 SPEC 的 %defattr 指定。
payload=${1:?请提供应用目录}
tree=${2:?请提供原生安装树目录}
root=$tree/opt/ssmt4-linux
mkdir -p "$root" "$tree/usr/bin"
cp -a -- "$payload/." "$root/"
# 应用树由 root 管理；只给官方 Electron 的沙箱文件设置 setuid。
if (( EUID == 0 )); then chown -hR 0:0 "$root"; fi
chmod -R a-s,go-w,u+rwX,a+rX "$root"
sandbox=$root/runtime/chrome-sandbox
[[ -d $root/runtime && ! -L $root/runtime && -f $sandbox && ! -L $sandbox ]]
links=$(stat -c %h -- "$sandbox")
[ "$links" = 1 ]
chmod 4755 "$sandbox"
ln -s /opt/ssmt4-linux/launch "$tree/usr/bin/SSMT4-Linux"
install -Dm644 "$root/integration/ssmt4-linux.desktop" "$tree/usr/share/applications/ssmt4-linux.desktop"
# 原图尺寸不属于 hicolor 的固定分辨率目录，使用桌面图标的 pixmaps 回退路径。
install -Dm644 "$root/public/icon.png" "$tree/usr/share/pixmaps/ssmt4-linux.png"
