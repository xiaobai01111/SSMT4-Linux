# source-rpm.sh 为源码构建写入版本与 ssmt4_from_source，重建 SRPM 无需额外宏。
# 原生多格式构建使用已编译的安装树（opt/ 和 usr/）。
# 将安装树打包为 Source0 后，可在容器外单独构建（示例版本 1.2.3）。
# tar -cf ~/rpmbuild/SOURCES/ssmt4-linux-1.2.3.tar -C tree opt usr
# rpmbuild -bb --define 'ssmt4_version 1.2.3' ssmt4-linux.spec
%{!?ssmt4_version:%{error:Define ssmt4_version with the RPM version of Source0}}

# 保留已核验的二进制文件和 Electron 沙箱权限，固定 RPM v4 和 gzip。
%global _rpmformat 4
%global _binary_payload w6.gzdio
%global _source_filedigest_algorithm 8
%global _binary_filedigest_algorithm 8
%global debug_package %{nil}
%global __os_install_post %{nil}
Name: ssmt4-linux
Version: %{ssmt4_version}
Release: 1
Summary: SSMT4-Linux desktop game and mod manager
License: LicenseRef-SSMT4-Linux
URL: https://github.com/xiaobai01111/SSMT4-Linux
ExclusiveArch: x86_64

%if 0%{?ssmt4_from_source}
Source0: %{name}-%{version}.tar.gz
BuildRequires: cargo, rust, gcc, gcc-c++, make, pkgconf-pkg-config
BuildRequires: glibc-devel(x86-32), libgcc(x86-32), libatomic(x86-32), vulkan-headers
# 归档中的 x86_64 Node 在离线生成前端时需要 64 位 libatomic。
BuildRequires: xz, libstdc++, libatomic.so.1()(64bit)
BuildRequires: python3 >= 3.11
BuildRequires: bash, coreutils, findutils, gzip, jq, tar, unzip, grep, sed
%else
Source0: %{name}-%{version}.tar
%endif

# 让 RPM 按实际编译产物补充 glibc 等符号版本。Electron 自带的库不参与系统依赖推导。
AutoProv: no
%global __requires_exclude_from ^/opt/ssmt4-linux/runtime/.*$
Requires: ca-certificates, /bin/sh, /usr/bin/xdg-open, /usr/bin/bsdtar, /usr/bin/bwrap, /usr/bin/realpath
Requires: (font(liberationsans) or liberation-fonts)
Requires: libc.so.6(GLIBC_2.36)(64bit)
Requires: libgcc_s.so.1()(64bit), libstdc++.so.6()(64bit), libasound.so.2()(64bit)
Requires: libatk-1.0.so.0()(64bit), libatk-bridge-2.0.so.0()(64bit), libatspi.so.0()(64bit)
Requires: libcairo.so.2()(64bit), libcups.so.2()(64bit), libdbus-1.so.3()(64bit)
Requires: libdrm.so.2()(64bit), libexpat.so.1()(64bit), libgbm.so.1()(64bit)
Requires: libgio-2.0.so.0()(64bit), libglib-2.0.so.0()(64bit), libgobject-2.0.so.0()(64bit)
Requires: libgtk-3.so.0()(64bit), libnspr4.so()(64bit), libnss3.so()(64bit)
Requires: libpango-1.0.so.0()(64bit), libpulse.so.0()(64bit), libsecret-1.so.0()(64bit)
Requires: libudev.so.1()(64bit), libX11.so.6()(64bit), libX11-xcb.so.1()(64bit)
Requires: libxcb.so.1()(64bit), libXcomposite.so.1()(64bit), libXdamage.so.1()(64bit)
Requires: libXext.so.6()(64bit), libXfixes.so.3()(64bit), libxkbcommon.so.0()(64bit)
Requires: libXrandr.so.2()(64bit), libxshmfence.so.1()(64bit), libXss.so.1()(64bit)
Requires: libwayland-client.so.0()(64bit), libwayland-egl.so.1()(64bit), libEGL.so.1()(64bit)
Requires: libGL.so.1()(64bit), libvulkan.so.1()(64bit), libarchive.so.13()(64bit)

%description
SSMT4-Linux desktop game and mod manager with its pinned Electron runtime.

%if 0%{?ssmt4_from_source}
%prep
%setup -q

%build
bash scripts/build/linux/native/rebuild.sh "%{version}"
%endif

%install
mkdir -p "%{buildroot}"
%if 0%{?ssmt4_from_source}
bash scripts/build/linux/native/stage-tree.sh "$PWD/target/rpm-app" "%{buildroot}"
# 同版不同构建也能在签名前核对归档。清单中只保留文件名，不写入构建机路径。
(cd "%{_sourcedir}" && sha256sum "%{name}-%{version}.tar.gz") > "%{buildroot}/opt/ssmt4-linux/SOURCE.sha256"
%else
tar --no-same-owner -xpf "%{SOURCE0}" -C "%{buildroot}"
%endif

%check
root="%{buildroot}/opt/ssmt4-linux"
test -x "$root/launch"
test -x "$root/bin/ssmt4-linux"
test -x "$root/runtime/electron"
sandbox="$root/runtime/chrome-sandbox"
if [ ! -f "$sandbox" ] || [ -L "$sandbox" ] || [ "$(stat -c '%%a' "$sandbox")" != 4755 ]; then
    echo 'Expected a regular chrome-sandbox file with mode 4755' >&2
    exit 1
fi
test "$(readlink "%{buildroot}/usr/bin/SSMT4-Linux")" = /opt/ssmt4-linux/launch

%files
%defattr(-,root,root,-)
/opt/ssmt4-linux
/usr/bin/SSMT4-Linux
/usr/share/applications/ssmt4-linux.desktop
/usr/share/pixmaps/ssmt4-linux.png
