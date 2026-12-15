#!/usr/bin/env bash
set -euo pipefail
# 仅对明确指定的候选副本签名。私钥由本地 GnuPG 管理，构建和 CI 都不读取发布密钥。
[[ $# == 4 ]] || { echo '用法：sign-rpm.sh 源码包目录 二进制RPM 新输出目录 主密钥指纹' >&2; exit 2; }
native=$(dirname -- "$(realpath -- "$0")")
source_dir=$(realpath -e -- "$1")
binary=$(realpath -e -- "$2")
output=$(realpath -m -- "$3")
key=${4^^}
[[ $key =~ ^[0-9A-F]{40}$ && ! -e $output && ! -L $output ]] || exit 2
work=$(mktemp -d -- "$output.tmp.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
export LC_ALL=C

# 核对准备时的清单、源码包名称和二进制版本，避免签入另一轮构建的文件。
cd "$source_dir"
source_rpm=$(rpm -qp --qf '%{SOURCERPM}' "$binary")
name=$(rpm -qp --qf '%{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}.rpm' "$binary")
[[ $name == ssmt4-linux-*.x86_64.rpm && $source_rpm == "${name%.x86_64.rpm}.src.rpm" ]]
shopt -s nullglob
archives=(*.tar.gz)
inputs=(*.spec "${archives[@]}" *.rpm)
[[ ${#archives[@]} -le 1 && ${#inputs[@]} == $((2 + ${#archives[@]})) ]]
for file in "${inputs[@]}"; do [[ -s $file && -f $file && ! -L $file ]]; done
sha256sum -- ssmt4-linux.spec "${archives[@]}" "$source_rpm" | cmp - SHA256SUMS

# 从 SRPM 取出归档的 SHA-256。独立构建有额外的本地归档时也要核对，发布目录无需带它。
digests='[%{FILEDIGESTS}  %{FILENAMES}\n]'
archive=$(rpm -qp --qf '%{NAME}-%{VERSION}.tar.gz' "$source_rpm")
embedded=$(rpm -qp --qf "$digests" "$source_rpm" | sort)
digest=$(awk -v file="$archive" '$2==file {print $1}' <<< "$embedded")
[[ $digest =~ ^[0-9a-f]{64}$ ]]
line="$digest  $archive"
if (( ${#archives[@]} )); then [[ $(sha256sum -- "${archives[0]}") == "$line" ]]; fi
expected=$({ sha256sum -- ssmt4-linux.spec; printf '%s\n' "$line"; } | sort)
[[ $embedded == "$expected" ]] || {
    echo '源码包与 SPEC 或归档不符' >&2; exit 1
}
# 与二进制包内的 SOURCE.sha256 精确匹配，禁止混签同一版本的其他构建。
record=$(printf '%s\n' "$line" | sha256sum | cut -d' ' -f1)
rpm -qp --qf "$digests" "$binary" | grep -Fx "$record  /opt/ssmt4-linux/SOURCE.sha256" >/dev/null || {
    echo '二进制 RPM 与源码归档不符' >&2; exit 1
}
cp -- ssmt4-linux.spec "$source_rpm" "$work/"
cp -- "$binary" "$work/$name"
cd "$work"
gpg --batch --armor --export "$key" > release-key.asc
rpmsign --define '_openpgp_sign gpg' --key-id "$key" --resign ./*.rpm
# RPM 内部签名改变文件内容。最后生成摘要及其分离签名，回验通过才交付。
sha256sum -- ssmt4-linux.spec *.src.rpm *.x86_64.rpm > SHA256SUMS
gpg --armor --local-user "$key" --detach-sign SHA256SUMS
bash "$native/verify-rpm.sh" "$work" "$key"
mv -T -- "$work" "$output"
