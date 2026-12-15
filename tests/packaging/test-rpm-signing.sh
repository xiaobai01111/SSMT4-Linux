#!/usr/bin/env bash
set -euo pipefail
native=$(realpath -- "$(dirname -- "$0")/../../scripts/build/linux/native")
# 测试身份只存在于本轮临时目录，不能访问维护者的密钥环。
work=$(mktemp -d)
export GNUPGHOME=$work/keys
mkdir -m700 "$GNUPGHOME"
trap 'gpgconf --kill gpg-agent; rm -rf -- "$work"' EXIT
gpg --batch --pinentry-mode loopback --passphrase '' --quick-generate-key \
    'RPM integration test <rpm-test@example.invalid>' rsa3072 sign 1d
key=$(gpg --batch --with-colons --list-keys | awk -F: '$1=="fpr" {print $10}')
bash "$native/sign-rpm.sh" "${1:?源码包目录}" "${2:?二进制RPM}" "$work/release" "$key"

# 先验证签名，再分别破坏签名者标识和已签名的构建材料。
verify() { bash "$native/verify-rpm.sh" "$work/release" "$1"; }
verify "$key"
[[ $(wc -l < "$work/release/SHA256SUMS") == 3 ]]
[[ $(find "$work/release" -maxdepth 1 -type f | wc -l) == 6 ]]
touch "$work/release/unexpected.tar.gz"
if verify "$key"; then echo '重复源码归档未被拒绝' >&2; exit 1; fi
rm -- "$work/release/unexpected.tar.gz"
# 打包者可以单独验签 SRPM。移走它后，完整验证仍必须拒绝缺包。
mkdir "$work/packager"
ln "$work/release/"{release-key.asc,SHA256SUMS,SHA256SUMS.asc} "$work/packager/"
mv "$work/release/"*.src.rpm "$work/packager/"
bash "$native/verify-rpm.sh" "$work/packager" "$key" --source
if verify "$key"; then exit 1; fi
mv "$work/packager/"*.src.rpm "$work/release/"
# 普通用户仅下载一个二进制包和三份验签材料，仍需同时通过清单和 RPM 签名检查。
mkdir "$work/client"
ln "$work/release/"{release-key.asc,SHA256SUMS,SHA256SUMS.asc,*.x86_64.rpm} "$work/client/"
bash "$native/verify-rpm.sh" "$work/client" "$key" --binary
if bash "$native/verify-rpm.sh" "$work/client" "$key"; then exit 1; fi
mv "$work/client/"*.x86_64.rpm "$work/client/renamed.x86_64.rpm"
if bash "$native/verify-rpm.sh" "$work/client" "$key" --binary; then exit 1; fi
# 仅向同一轮的 DNF 测试提供公钥和已验签的二进制包。私钥不离开临时目录。
if [[ -n ${3-} ]]; then
    cp -- "$work/release/release-key.asc" "$work/release/"*.x86_64.rpm "$3/"
fi
if verify 0000000000000000000000000000000000000000; then exit 1; fi
echo '# modified' >> "$work/release/ssmt4-linux.spec"
if verify "$key"; then echo '改写 SPEC 未被拒绝' >&2; exit 1; fi
# 重算普通摘要也不能让替换过的 SPEC 通过签名前的源码包核对。
mkdir "$work/sources"
cp "$work/release/"{ssmt4-linux.spec,*.src.rpm} "$work/sources/"
(cd "$work/sources" && sha256sum -- ssmt4-linux.spec *.src.rpm > SHA256SUMS)
if bash "$native/sign-rpm.sh" "$work/sources" "$2" "$work/mismatch" "$key" 2>"$work/error"; then exit 1; fi
grep -Fq '源码包与 SPEC 或归档不符' "$work/error"
echo '临时密钥签名、验签和篡改拒绝检查通过'
