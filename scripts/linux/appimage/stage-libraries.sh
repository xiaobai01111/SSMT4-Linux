#!/usr/bin/env bash
set -euo pipefail

app=${1:?请指定应用暂存目录}
lib="$app/runtime/lib"
# 输入树可能只读；只调整 AppImage 或 Snap 的暂存副本，并确保安装用户可读。
chmod -R u+rwX,go+rX,go-w,ug-s -- "$app"
mkdir -p -- "$lib" "$app/licenses"

# NSS 会加载未列在 ELF NEEDED 中的模块；整套保留，包括完整性 .chk 文件。
for package in libnss3 libnspr4; do
    files=$(dpkg-query -L "$package")
    while IFS= read -r path; do
        if [[ $path =~ ^/usr/lib/x86_64-linux-gnu/.*\.(so|chk)$ ]]; then
            cp -L -- "$path" "$lib/"
        fi
    done <<< "$files"
    install -m 644 "/usr/share/doc/$package/copyright" "$app/licenses/$package"
done

# 不设置全局 LD_LIBRARY_PATH，以免污染 Electron 调用的 Rust 宿主和系统 Wine/Proton。
# glibc、GTK、Mesa、ALSA 等与宿主桌面/驱动的 ABI 保持一致，不混装进私有目录。
electron="$app/runtime/electron"
rpath=$(patchelf --print-rpath "$electron")
patchelf --force-rpath --set-rpath "${rpath:+$rpath:}\$ORIGIN/lib" "$electron"
for binary in "$app/bin/ssmt4-linux" "$electron" "$app/runtime/chrome_crashpad_handler"; do
    if ! dependencies=$(ldd "$binary" 2>&1) || [[ $dependencies == *'not found'* ]]; then
        printf '不满足基线 ELF 依赖：%s\n%s\n' "$binary" "$dependencies" >&2
        exit 1
    fi
done
