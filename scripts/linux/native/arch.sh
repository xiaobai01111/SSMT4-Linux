# 由 build.sh 加载；构建工具由官方 base-devel 镜像提供。
arch_version=${upstream%%-*}
if [[ $upstream == *-* ]]; then
  prerelease=${upstream#*-}
  # vercmp 中紧接数字的字母后缀早于无后缀的正式版本。
  arch_version+=pre.${prerelease//-/.}
  release_order=$(vercmp "$arch_version-1" "${upstream%%-*}-1")
  [ "$release_order" = -1 ]
fi
deps=(glibc libgcc libstdc++ alsa-lib at-spi2-core cairo libcups dbus libdrm expat glib2 gtk3
  nspr nss pango libpulse libsecret systemd-libs libx11 libxcb libxcomposite libxdamage libxext
  libxfixes libxkbcommon libxrandr libxshmfence libxss wayland libglvnd mesa vulkan-icd-loader
  libarchive ca-certificates ttf-liberation xdg-utils bubblewrap)

# makepkg 以普通用户执行，fakeroot 在包里写入 root 所有权。
mkdir "$work/arch"
{
  printf 'pkgname=ssmt4-linux\npkgver=%s\npkgrel=1\n' "$arch_version"
  printf "pkgdesc='SSMT4-Linux desktop game and mod manager'\narch=('x86_64')\n"
  printf 'depends=('; printf "'%s' " "${deps[@]}"; printf ')\n'
  # 不重新 strip 或拆调试包，避免 makepkg 改写已核验摘要的 Electron 运行时。
  cat <<'EOF'
license=('LicenseRef-SSMT4-Linux')
options=('!strip' '!debug')
package() {
  cp -a --no-preserve=ownership /work/tree/. "$pkgdir/"
  chown -hR 0:0 "$pkgdir"
  chmod 4755 "$pkgdir/opt/ssmt4-linux/runtime/chrome-sandbox"
}
EOF
} > "$work/arch/PKGBUILD"
chown -R nobody "$work/arch"
(
  cd -- "$work/arch"
  runuser -u nobody -- env HOME="$work/arch" makepkg --nodeps --noconfirm
)
mv -- "$work/arch/"*.pkg.tar.zst "$app"
