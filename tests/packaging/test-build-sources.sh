#!/usr/bin/env bash
set -euo pipefail
tests=$(dirname -- "$(realpath -- "$0")")
build=$(realpath -- "$tests/../../scripts/build")
linux=$build/linux
work=$(realpath -- "$(mktemp -d)")
trap 'rm -rf -- "$work"' EXIT
cd "$work"
reject() {
    if "$@" >/dev/null 2>&1; then
        printf '本应拒绝的构建来源已通过：%s\n' "$*" >&2
        return 1
    fi
}

mkdir -p bin payload output pack/{resources,common}
# 从另一个目录调用打包器，确认清单按脚本位置而非当前目录查找。
cp -a "$linux/appimage" pack/
cp "$linux/resources/build-sources.sh" pack/resources/
cp "$linux/common/docker-mount.sh" pack/common/
# 用隔离清单和附件夹具验证两种来源，不读取当前正式发行。
asset=verified.AppImage
runtime=runtime-x86_64
origin=https://packages.example.org/current
cat > pack/resources/build-sources.toml <<TOML
[images]
debian = "registry.example.org/build/debian:12"

[appimage.tool]
asset = "$asset"
asset_url = "$origin/{asset}"
metadata_url = "$origin/metadata"

[appimage.runtime]
asset = "$runtime"
asset_url = "$origin/{asset}"
metadata_url = "$origin/runtime-metadata"
TOML
printf 'appimagetool fixture\n' > "$asset"
printf 'Type 2 runtime fixture\n' > "$runtime"
release() {
    local name=$1 digest
    digest=$(sha256sum -- "$name" | cut -d ' ' -f 1)
    jq -n --arg name "$name" --arg url "$origin/$name" --arg digest "sha256:$digest" \
        '{assets: [{name: "other.AppImage"}, {name: $name, browser_download_url: $url, digest: $digest}]}'
}
release "$asset" > tool-metadata
release "$runtime" > runtime-metadata
# 使用单独的缓存，避免真实附件命中缓存后绕过错误分支。
export PATH="$work/bin:$PATH" XDG_CACHE_HOME="$work/cache"
cat > bin/curl <<'BASH'
#!/usr/bin/env bash
set -eu
case "${*: -1}" in
    https://packages.example.org/current/metadata) cat tool-metadata; exit ;;
    https://packages.example.org/current/runtime-metadata) cat runtime-metadata; exit ;;
    https://packages.example.org/current/verified.AppImage)
        [[ ${FETCH_FAULT:-} != refetch-tool ]] || exit 99
        file=verified.AppImage ;;
    https://packages.example.org/current/runtime-x86_64)
        [[ ${FETCH_FAULT:-} != reset-runtime ]] || exit 35
        file=runtime-x86_64 ;;
    *) exit 1 ;;
esac
while [[ $1 != -o ]]; do shift; done
if [[ $file = runtime-x86_64 && ${FETCH_FAULT:-} = corrupt-runtime ]]; then
    printf '错误内容\n' > "$2"
else
    cp -- "$file" "$2"
fi
BASH
# 即使宿主安装了 Docker，也只核对送往构建器的文件和离线运行命令。
# 先登记构建调用；即使夹具拒绝不完整的上下文，失败用例也能发现误调用。
# COPY 保留文件模式，切换到普通打包用户后仍须能读取运行时。
cat > bin/docker <<'BASH'
#!/usr/bin/env bash
set -eu
if [[ $1 = build ]]; then
    context=${*: -1}
    printf '%s\n' "$context" > build-context
    [[ " $* " = *' --build-arg BASE_IMAGE=registry.example.org/build/debian:12 '* ]]
    cmp -- verified.AppImage "$context/appimagetool"
    cmp -- runtime-x86_64 "$context/appimage-runtime-x86_64"
    [[ -x $context/appimagetool && $(stat -c %a "$context/appimage-runtime-x86_64") = 644 ]]
    printf 'fixture-image\n'
else
    [[ $1 = run && " $* " = *' --network none '* && ${*: -4} = 'fixture-image bash /pack/appimage/build.sh 1.2.3' ]]
fi
BASH
chmod +x bin/curl bin/docker
# 第二个附件下载中断或校验失败时，不能让 Docker 接收部分文件。
status=0
FETCH_FAULT=reset-runtime bash pack/appimage/package.sh payload output 1.2.3 || status=$?
[[ $status = 35 && ! -e build-context ]]
reject env FETCH_FAULT=corrupt-runtime bash pack/appimage/package.sh payload output 1.2.3
[[ ! -e build-context ]]
# 重试复用第一次已核验的工具，无需再次下载它。
FETCH_FAULT=refetch-tool bash pack/appimage/package.sh payload output 1.2.3
[[ ! -e $(< build-context) ]]
# 唯一附件才可提供摘要；同名异址及重复附件都不能授权下载。
metadata=$(< tool-metadata)
digest=$(jq -r '.assets[1].digest' <<< "$metadata")
extract=(jq -er --arg asset "$asset" --arg url "$origin/$asset" -f pack/appimage/release-digest.jq)
[[ $("${extract[@]}" <<< "$metadata") = "$digest" ]]
for mutation in '.assets[1].browser_download_url += ".wrong"' '.assets += [.assets[1]]'; do
    invalid=$(jq "$mutation" <<< "$metadata")
    reject "${extract[@]}" <<< "$invalid"
done

# 未知占位符和不安全的下载地址不能进入 Docker。
source pack/resources/build-sources.sh
reject build_source '"https://packages.example.org/{wrong}/{asset}" | asset_url("file")'
reject build_source '"http://packages.example.org/{asset}" | asset_url("file")'

# 缺失、重复键或非法值必须报错，即使查询表达式自身不依赖该字段。
manifest=pack/resources/build-sources.toml
mv "$manifest" fixture.toml
reject build_source '"ok"'
printf 'key = "a"\nkey = "b"\n' > "$manifest"
reject build_source '"ok"'
printf 'key = nan\n' > "$manifest"
reject build_source '"ok"'
mv fixture.toml "$manifest"

# 固定 SHA 从真实本地 Git 对象读取，不借助远程仓库或工作树版本。
source "$build/release/release-resource.sh"
# 正式清单也必须能被发布与 CI 的读取入口解析。只验证字段，不连接任何来源。
build_source '.release_resource | https_url' >/dev/null
build_source '.images | [.debian, .rust, .rpm, .arch, .snap] | map(container_image)' >/dev/null
build_source '.flatpak | (.remote_url | https_url), ([.branch, .platform, .base, .sdk] | map(ref_part))' >/dev/null
build_source '.rustup | (.dist_server | https_url), (.installer_url | https_url), (.sha256 | sha256)' >/dev/null
build_source '(.electron, .node) | (.version | ref_part) as $v
    | (.url | gsub("\\{version\\}"; $v) | asset_url("test.zip")), (.sha256 | sha256)' >/dev/null
build_source '.appimage | .tool, .runtime | (.asset | ref_part) as $asset
    | (.metadata_url | https_url), (.asset_url | asset_url($asset))' >/dev/null
git init --quiet --bare --object-format=sha1 upstream.git
tree=$(git -C upstream.git hash-object -t tree -w --stdin </dev/null)
revision=$(git -C upstream.git -c user.name=Test -c user.email=test@example.org \
    -c commit.gpgSign=false commit-tree "$tree" -m fixture)
printf '%s\n' "$revision" > release-resource.rev
[[ $(release_resource_revision) = "$revision" ]]
git init --quiet --bare --object-format=sha1 staged.git
fetch_release_resource "$work/staged.git" "$revision" "$work/upstream.git"
printf '%s\0\n' "$revision" > release-resource.rev
reject release_resource_revision

bash "$tests/test-local-resource-snapshot.sh"
