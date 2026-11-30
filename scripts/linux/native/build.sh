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
root=$tree/opt/ssmt4-linux
mkdir -p "$root" "$tree/usr/bin"
cp -a -- /payload/. "$root/"
# 应用树由 root 管理；只给官方 Electron 的沙箱文件设置 setuid。
chown -hR 0:0 "$root"
chmod -R a-s,go-w,u+rwX,a+rX "$root"
sandbox=$root/runtime/chrome-sandbox
[[ -d $root/runtime && ! -L $root/runtime && -f $sandbox && ! -L $sandbox ]]
links=$(stat -c %h -- "$sandbox")
[ "$links" = 1 ]
chmod 4755 "$sandbox"
ln -s /opt/ssmt4-linux/launch "$tree/usr/bin/ssmt4-linux"
install -Dm644 "$root/integration/ssmt4-linux.desktop" "$tree/usr/share/applications/ssmt4-linux.desktop"
# 原图尺寸不属于 hicolor 的固定分辨率目录，使用桌面图标的 pixmaps 回退路径。
install -Dm644 "$root/public/icon.png" "$tree/usr/share/pixmaps/ssmt4-linux.png"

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
