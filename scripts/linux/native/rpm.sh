# 由 build.sh 加载；这里只安装构建工具，不解析应用的运行依赖。
dnf5 -y --disable-repo=fedora-cisco-openh264 --setopt=install_weak_deps=False install rpm-build

# RPM 的波浪号保证稳定版可覆盖同一上游版本的预发布包。
rpm_version=${upstream%%-*}
if [[ $upstream == *-* ]]; then
  prerelease=${upstream#*-}
  rpm_version+="~${prerelease//-/.}"
fi

# 不让 rpmbuild 重写预构建的二进制文件，Electron 私有库也不作为系统 Provides。
# 用 SONAME 表达系统依赖，不绑定两套不同的库包名。
{
  cat <<EOF
%global debug_package %{nil}
%global __os_install_post %{nil}
Name: ssmt4-linux
Version: $rpm_version
Release: 1
Summary: SSMT4-Linux desktop game and mod manager
License: LicenseRef-SSMT4-Linux
AutoReqProv: no
Requires: ca-certificates, /bin/sh, /usr/bin/xdg-open, /usr/bin/bsdtar, /usr/bin/bwrap, /usr/bin/realpath
Requires: (font(liberationsans) or liberation-fonts)
Requires: libc.so.6(GLIBC_2.36)(64bit)
EOF
  printf 'Requires: %s()(64bit)\n' libgcc_s.so.1 libstdc++.so.6 libasound.so.2 libatk-1.0.so.0 \
    libatk-bridge-2.0.so.0 libatspi.so.0 libcairo.so.2 libcups.so.2 libdbus-1.so.3 \
    libdrm.so.2 libexpat.so.1 libgbm.so.1 libgio-2.0.so.0 libglib-2.0.so.0 libgobject-2.0.so.0 \
    libgtk-3.so.0 libnspr4.so libnss3.so libpango-1.0.so.0 libpulse.so.0 libsecret-1.so.0 \
    libudev.so.1 libX11.so.6 libX11-xcb.so.1 libxcb.so.1 libXcomposite.so.1 libXdamage.so.1 libXext.so.6 \
    libXfixes.so.3 libxkbcommon.so.0 libXrandr.so.2 libxshmfence.so.1 libXss.so.1 \
    libwayland-client.so.0 libwayland-egl.so.1 libEGL.so.1 libGL.so.1 libvulkan.so.1 libarchive.so.13
  cat <<'EOF'

%description
SSMT4-Linux desktop game and mod manager with its pinned Electron runtime.

%install
mkdir -p "%{buildroot}"
cp -a /work/tree/. "%{buildroot}/"

%files
%defattr(-,root,root,-)
/opt/ssmt4-linux
/usr/bin/ssmt4-linux
/usr/share/applications/ssmt4-linux.desktop
/usr/share/pixmaps/ssmt4-linux.png
EOF
} > "$work/ssmt4.spec"
# 固定为通用的 RPM v4 + gzip，不继承构建镜像的格式默认值。
rpmbuild -bb --define "_topdir $work/rpm" --define "_rpmformat 4" \
  --define "_binary_payload w6.gzdio" --target x86_64 "$work/ssmt4.spec"
mv -- "$work/rpm/RPMS/x86_64/"*.rpm "$app"
