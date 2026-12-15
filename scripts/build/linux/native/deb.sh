# 由 build.sh 加载；各库优先选择 t64 真包（Ubuntu 的 libasound2 是虚包）。
mkdir "$tree/DEBIAN"
# dpkg 以 ~ 将预发布排在正式版之前；依赖字段的续行必须保留前导空格。
cat > "$tree/DEBIAN/control" <<EOF
Package: ssmt4-linux
Version: ${upstream/-/\~}-1
Architecture: amd64
Maintainer: SSMT4-Linux contributors
Section: games
Priority: optional
Depends: libc6 (>= 2.36), libgcc-s1, libstdc++6,
 libasound2t64 | libasound2, libatk1.0-0t64 | libatk1.0-0,
 libatk-bridge2.0-0t64 | libatk-bridge2.0-0, libatspi2.0-0t64 | libatspi2.0-0,
 libcairo2, libcups2t64 | libcups2, libdbus-1-3, libdrm2, libexpat1, libgbm1,
 libglib2.0-0t64 | libglib2.0-0, libgtk-3-0t64 | libgtk-3-0, libnspr4, libnss3,
 libpango-1.0-0, libpulse0, libsecret-1-0, libudev1, libx11-6, libx11-xcb1, libxcb1,
 libxcomposite1, libxdamage1, libxext6, libxfixes3, libxkbcommon0, libxrandr2,
 libxshmfence1, libxss1, libwayland-client0, libwayland-egl1, libegl1, libgl1, libvulkan1,
 libarchive13t64 | libarchive13, libarchive-tools, ca-certificates, fonts-liberation,
 xdg-utils, bubblewrap
Description: SSMT4-Linux desktop game and mod manager
EOF
# 打包时明确写入 root 归属，沿用暂存树已核验的沙箱模式位。
dpkg-deb --root-owner-group --build "$tree" "$app"
