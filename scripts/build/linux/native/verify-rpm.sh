#!/usr/bin/env bash
set -euo pipefail
# 信任根必须是从独立渠道确认的完整主密钥指纹。附件自带的公钥只用于验签。
cd -- "${1:?请指定已签名的目录}"
fingerprint=${2:?请指定可信的 GPG 主密钥指纹}
[[ $# == 2 || ( $# == 3 && ( $3 == --binary || $3 == --source ) ) ]] || exit 2
[[ $fingerprint =~ ^[0-9A-Fa-f]{40}$ ]] || exit 2
for file in release-key.asc SHA256SUMS SHA256SUMS.asc; do
    [[ -s $file && -f $file && ! -L $file ]] || exit 1
done
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
export GNUPGHOME=$work
gpg --batch --dearmor --output "$work/public.gpg" release-key.asc
actual=$(gpg --batch --with-colons --show-keys "$work/public.gpg" |
    awk -F: '$1=="pub" {primary=1} $1=="fpr" && primary {print $10; primary=0}')
[[ $actual == "${fingerprint^^}" ]] || { echo '签名公钥指纹不符' >&2; exit 1; }
gpgv --keyring "$work/public.gpg" SHA256SUMS.asc SHA256SUMS

# 重新枚举包，拒绝缺少、替换或额外塞入的安装包，禁止读取清单指定的外部路径。
export LC_ALL=C
shopt -s nullglob
case ${3-} in
    --binary) packages=(*.x86_64.rpm) ;;
    --source) packages=(*.src.rpm) ;;
    *) packages=(*.src.rpm *.x86_64.rpm) ;;
esac
for file in "${packages[@]}"; do [[ -s $file && -f $file && ! -L $file ]]; done
if [[ $# == 3 ]]; then
    # 安装和重建分别只需一个包，文件名和摘要都必须匹配签名清单中的完整行。
    [[ ${#packages[@]} == 1 ]]
    sum=$(sha256sum -- "${packages[0]}")
    grep -Fxq -- "$sum" SHA256SUMS
else
    # 完整交付恰好一份 SPEC 和两种 RPM，禁止误将归档或其他包带入附件目录。
    files=(*.spec *.tar.gz *.rpm)
    [[ ${#files[@]} == 3 && ${#packages[@]} == 2 && ${packages[0]} == *.src.rpm && ${packages[1]} == *.x86_64.rpm ]]
    [[ -s ssmt4-linux.spec && -f ssmt4-linux.spec && ! -L ssmt4-linux.spec ]]
    sha256sum -- ssmt4-linux.spec "${packages[@]}" | cmp - SHA256SUMS
fi

# 临时 RPM 数据库只信任这一把密钥，不改变使用者的系统信任设置。
mkdir "$work/rpmdb"
keys=(rpmkeys --dbpath "$work/rpmdb" --define '_keyring rpmdb' --define '_pkgverify_level all')
"${keys[@]}" --import release-key.asc
"${keys[@]}" --checksig -- "${packages[@]}"
