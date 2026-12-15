# 复用源码包的版本转换，避免两种打包方式生成不同的升级顺序。
native=$(dirname -- "$(realpath -- "${BASH_SOURCE[0]}")")
rpm_version=$(bash "$native/rpm-version.sh" "$upstream")
spec=$native/ssmt4-linux.spec
mkdir -p "$work/rpm/SOURCES"
tar -cf "$work/rpm/SOURCES/ssmt4-linux-$rpm_version.tar" -C "$tree" opt usr
rpmbuild -bb --define "_topdir $work/rpm" --define "ssmt4_version $rpm_version" \
  --target x86_64 "$spec"
mv -- "$work/rpm/RPMS/x86_64/"*.rpm "$app"
