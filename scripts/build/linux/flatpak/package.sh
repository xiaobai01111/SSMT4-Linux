#!/usr/bin/env bash
# 单文件只封装应用；目标机需要已安装的 Flatpak 运行时。
# app 使用 stable 分支，发行版本取自公共暂存；平台和 BaseApp 必须使用同一 SDK 分支。
set -euo pipefail

payload=$(realpath -e -- "${1:?请指定已暂存的应用目录}")
output=$(realpath -e -- "${2:?请指定已存在的输出目录}")
version=${3:?请指定版本}
[[ $version =~ ^v?[0-9][a-zA-Z0-9.+_-]*$ && -d $output ]] || { printf '%s\n' '无效的版本或输出目录。' >&2; exit 2; }
format_dir=$(dirname -- "$(realpath -- "$0")")
linux=${format_dir%/*}
source "$linux/resources/build-sources.sh"
arch=x86_64
id=io.github.SSMT4Linux.SSMT4

fail() { printf '%s\n' "$*" >&2; exit 1; }
command -v flatpak >/dev/null || fail '构建 Flatpak 需要 flatpak CLI。'
command -v jq >/dev/null || fail '组装 Electron 入口需要 jq。'
components=$(build_source '.flatpak | [.branch, .platform, .base, .sdk] | map(ref_part) | @tsv')
IFS=$'\t' read -r branch platform base sdk <<< "$components"
convert=$(command -v magick || command -v convert) || fail '导出桌面图标需要 ImageMagick。'
if ! host_arch=$(flatpak --default-arch) || ! [ "$host_arch" = "$arch" ]; then
  fail 'Flatpak 只支持在 x86_64 上打包。'
fi
[[ -x $payload/launch && -x $payload/bin/ssmt4-linux && -x $payload/runtime/electron ]] || fail '暂存目录缺少可执行文件。'

# 在输出卷创建临时目录，打包完成后可直接移动单文件。
work=$(mktemp -d -- "$output/.flatpak.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
filename=SSMT4-Linux_${version}_${arch}.flatpak
repo=$work/repo
build=$work/app

# 数 GB 的上游对象按平台分支缓存在 target；下载中断不删除已验签对象，也不污染用户的软件源。
cache=$(realpath -m -- "$format_dir/../../../../target/linux-flatpak-$branch")
mkdir -p -- "$cache"
exec 9>"$cache/build.lock"
flock 9
export FLATPAK_USER_DIR=$cache/user FLATPAK_SYSTEM_DIR=$work/system XDG_CACHE_HOME=$cache/cache
# 只安装初始化缺少的部署；已有缓存可直接用于断网构建。
missing_refs=()
for ref in "runtime/$platform/$arch/$branch" "app/$base/$arch/$branch"; do
  if ! flatpak info --user "$ref" >/dev/null 2>&1; then
    missing_refs+=("$ref")
  fi
done
if ((${#missing_refs[@]})); then
  url=$(build_source '.flatpak.remote_url | https_url')
  # 配置切换时不能误用已登记的旧远端；仍复用同一分支已安装的本地部署。
  remote=$(printf '%s' "$url" | sha256sum)
  remote=ssmt4-build-${remote%% *}
  flatpak remote-add --user --if-not-exists "$remote" "$url"
  flatpak install --user --noninteractive --no-deps --no-related --no-auto-pin "$remote" "${missing_refs[@]}"
fi

# 不在沙箱里编译；复用现有 Platform checkout 初始化，结束时登记真正的 SDK。
flatpak build-init --arch="$arch" --base="$base" --base-version="$branch" \
  "$build" "$id" "$platform" "$platform" "$branch"
files=$build/files
app=$files/ssmt4
# 公共暂存由各格式共享，只在 Flatpak 私有副本中替换 Electron 和应用菜单标识。
cp -a -- "$payload" "$app"
chmod u+w -- "$app" "$app/runtime"
[[ -x $files/bin/zypak-wrapper.sh ]] || fail 'Electron BaseApp 未提供 Zypak。'
install -Dm755 -- "$format_dir/electron-wrapper" "$app/runtime/electron-wrapper"
install -Dm755 -- "$format_dir/launch" "$files/bin/ssmt4-linux"

# Wayland 按 Flatpak 应用 ID 匹配窗口与桌面条目。
jq --arg desktop "$id.desktop" '.desktopName = $desktop' "$app/package.json" > "$work/package.json"
install -m644 -- "$work/package.json" "$app/package.json"

# 复用共同桌面条目；图标和文件名遵循 Flatpak 应用 ID 导出规则。
mkdir -p -- "$files/share/applications" "$files/share/icons/hicolor/256x256/apps"
awk -v id="$id" '/^Exec=/ { print "Exec=ssmt4-linux"; next } /^Icon=/ { print "Icon=" id; next } !/^(TryExec|Path)=/' \
  "$app/integration/ssmt4-linux.desktop" > "$files/share/applications/$id.desktop"
grep -Fxq 'Exec=ssmt4-linux' "$files/share/applications/$id.desktop" || fail '桌面启动命令不符合 Flatpak 入口。'
"$convert" "$app/public/icon.png" -resize 256x256 "$files/share/icons/hicolor/256x256/apps/$id.png"

# 32 位库及驱动需声明沙箱挂载点；只下载它们并不会让动态链接器找到它们。
compat=$platform.Compat.i386
gl32=$platform.GL32
gl_merge='vulkan/icd.d;glvnd/egl_vendor.d;egl/egl_external_platform.d;OpenCL/vendors;lib/dri;lib/d3d;lib/gbm;vulkan/explicit_layer.d;vulkan/implicit_layer.d;vdpau'
mkdir -p -- "$files/lib/i386-linux-gnu/GL" "$files/lib/i386-linux-gnu/dri/intel-vaapi-driver"
install -Dm644 -- "$format_dir/ld.so.conf" "$files/etc/ld.so.conf"

# 把应用私有目录映射为沙盒 HOME：新旧索引在同一挂载内才能原子改名，不开放宿主 HOME。
flatpak build-finish --sdk="$sdk/$arch/$branch" --command=ssmt4-linux \
  --require-version=1.14.0 --no-inherit-permissions \
  --share=ipc --share=network --socket=wayland --socket=fallback-x11 --socket=pulseaudio \
  --device=dri --allow=multiarch --persist=. \
  --env=XCURSOR_PATH=/run/host/user-share/icons:/run/host/share/icons \
  --env=SSMT4_INSTALLED_LAUNCHER=/app/bin/ssmt4-linux \
  --extension="$compat=directory=lib/i386-linux-gnu" --extension="$compat=version=$branch" \
  --extension="$gl32=directory=lib/i386-linux-gnu/GL" --extension="$gl32=version=1.4" \
  --extension="$gl32=versions=$branch;$branch-extra;1.4" --extension="$gl32=subdirectories=true" \
  --extension="$gl32=no-autodownload=true" --extension="$gl32=enable-if=active-gl-driver" \
  --extension="$gl32=add-ld-path=lib" --extension="$gl32=merge-dirs=$gl_merge" \
  --extension="$platform.VAAPI.Intel.i386=directory=lib/i386-linux-gnu/dri/intel-vaapi-driver" \
  --extension="$platform.VAAPI.Intel.i386=version=$branch" \
  --extension="$platform.VAAPI.Intel.i386=add-ld-path=lib" "$build"
[[ -s $build/export/share/applications/$id.desktop ]] || fail 'Flatpak 未导出应用菜单项。'
[[ -s $build/export/share/icons/hicolor/256x256/apps/$id.png ]] || fail 'Flatpak 未导出应用图标。'

flatpak build-export --arch="$arch" --no-update-summary "$repo" "$build" stable
flatpak build-bundle --arch="$arch" "$repo" "$work/$filename" "$id" stable

mv -- "$work/$filename" "$output/"
printf '%s\n' "$output/$filename"
