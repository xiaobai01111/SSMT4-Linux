#!/usr/bin/env bash
set -euo pipefail
# 在有 rpm、rpmbuild 和 GNU tar 的 x86_64 Linux 上运行。
# 仅在临时根内安装。普通用户用私有命名空间取得 rpm 切换根目录所需的权限。
if (( EUID != 0 )); then
    exec unshare --user --map-root-user bash "$0"
fi
native=$(realpath -- "$(dirname -- "$0")/../../scripts/build/linux/native")
work=$(realpath -- "$(mktemp -d)")
trap 'rm -rf -- "$work"' EXIT
cd "$work"

# 构建元数据不能改变版本排序。离线重建不允许下载缺失的依赖或继续使用损坏的缓存。
[[ $(bash "$native/rpm-version.sh" '1.2.3-rc.1+ci.99') == '1.2.3~rc.1' ]]
# 源码构建需要同时满足 32 位探针与 64 位 Node，不能依赖构建机恰好安装了两套库。
requirements=$(rpmspec -q --buildrequires --define 'ssmt4_version 1.2.3' \
    --define 'ssmt4_from_source 1' "$native/ssmt4-linux.spec")
grep -Fxq 'libatomic(x86-32)' <<< "$requirements"
grep -Fxq 'libatomic.so.1()(64bit)' <<< "$requirements"
export XDG_CACHE_HOME="$work/cache"
for kind in node electron; do
    if bash "$native/../resources/verified-archive.sh" "$kind" --offline 2>missing.log; then exit 1; fi
    grep -Fq '离线归档缺失或校验失败' missing.log
done

# 只提供 native/build.sh 交给 RPM 的安装树，不使用开发者的实际游戏或运行时。
tree=$work/tree
root=$tree/opt/ssmt4-linux
mkdir -p "$root"/{bin,runtime} "$tree/usr"/{bin,share/applications,share/pixmaps}
touch "$root"/{launch,runtime/electron,runtime/chrome-sandbox}
# 使用真实 ELF 验证自动依赖。跨发行版重建时，实际 glibc 符号可能高于手工基线。
cp -- /usr/bin/true "$root/bin/ssmt4-linux"
chmod 755 "$root"/{launch,bin/ssmt4-linux,runtime/electron}
chmod 4755 "$root/runtime/chrome-sandbox"
ln -s /opt/ssmt4-linux/launch "$tree/usr/bin/SSMT4-Linux"
touch "$tree/usr/share/applications/ssmt4-linux.desktop" "$tree/usr/share/pixmaps/ssmt4-linux.png"

# 从临时目录直接调用生产打包器，核对版本转换和离线安装所需的依赖。
build_package() (
    upstream=$1 app=$work/$1.rpm
    printf '%s\n' "$upstream" > "$root/VERSION"
    source "$native/rpm.sh"
    actual=$(rpm -qp --qf '%{NAME} %{VERSION}-%{RELEASE} %{ARCH} %{PAYLOADCOMPRESSOR}' "$app")
    [[ $actual == "ssmt4-linux $2-1 x86_64 gzip" ]]
    scripts=$(rpm -qp --scripts "$app")
    [[ -z $scripts ]]
    requires=$(rpm -qpR "$app")
    grep -Fxq '/usr/bin/bsdtar' <<< "$requires"
    grep -Fxq 'libc.so.6(GLIBC_2.36)(64bit)' <<< "$requires"
    grep -Fxq 'libc.so.6()(64bit)' <<< "$requires"
)

# 临时根没有系统依赖和签名密钥。只对上方刚构建的夹具验证摘要和真实升级顺序。
sysroot=$work/installed
mkdir -p "$sysroot/home/player"
printf 'keep\n' > "$sysroot/home/player/settings"
rpm_in_root() {
    rpm --root "$sysroot" --dbpath /var/lib/rpm --define '_pkgverify_level digest' \
        --nodeps --noscripts --notriggers "$@"
}
build_package 1.2.3-rc.1 1.2.3~rc.1
rpm_in_root -i "$work/1.2.3-rc.1.rpm"
installed=$sysroot/opt/ssmt4-linux
grep -Fxq '1.2.3-rc.1' "$installed/VERSION"
build_package 1.2.3 1.2.3
# 不允许降级，版本排序出错时此处必须失败。
rpm_in_root -U "$work/1.2.3.rpm"
grep -Fxq '1.2.3' "$installed/VERSION"
[[ $(stat -c '%a %u %g' "$installed/runtime/chrome-sandbox") == '4755 0 0' ]]
[[ $(readlink "$sysroot/usr/bin/SSMT4-Linux") == /opt/ssmt4-linux/launch ]]
rpm_in_root -e ssmt4-linux
[[ ! -e $installed && ! -L $sysroot/usr/bin/SSMT4-Linux ]]
grep -Fxq keep "$sysroot/home/player/settings"

# 分发给第三方的归档如果丢了沙箱权限，单独构建 SPEC 时也要拒绝。
chmod 755 "$root/runtime/chrome-sandbox"
tar -cf "$work/rpm/SOURCES/ssmt4-linux-1.2.3.tar" -C "$tree" opt usr
if rpmbuild -bb --define "_topdir $work/rpm" --define 'ssmt4_version 1.2.3' \
    "$native/ssmt4-linux.spec" > invalid.log 2>&1; then
    echo '错误：沙箱权限丢失时仍生成了 RPM' >&2
    exit 1
fi
grep -Fq 'chrome-sandbox file with mode 4755' invalid.log
echo 'RPM 安装、升级、卸载和权限检查通过'
