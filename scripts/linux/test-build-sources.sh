#!/usr/bin/env bash
set -euo pipefail
scripts=$(dirname -- "$(realpath -- "$0")")
work=$(realpath -- "$(mktemp -d)")
trap 'rm -rf -- "$work"' EXIT
cd "$work"
reject() {
    if "$@" >/dev/null 2>&1; then
        printf '本应拒绝的构建来源已通过：%s\n' "$*" >&2
        return 1
    fi
}

mkdir bin payload output pack
# 从另一个目录调用打包器，确认清单按脚本位置而非当前目录查找。
cp -a "$scripts"/{appimage,appimage.sh,build-sources.sh,docker-mount.sh} pack/
# 用隔离清单验证上下文与模板参数，不依赖或拉取当前正式发行。
jq '.images.debian = "registry.example.org/build/debian:12"
    | .appimage.tool.asset = "verified.AppImage"
    | .appimage.tool.asset_url = "https://packages.example.org/current/{asset}"
    | .appimage.tool.metadata_url = "https://packages.example.org/current/metadata"' \
    "$scripts/build-sources.json" > pack/build-sources.json
# 即使宿主安装了 Docker，离线检查也只捕获参数，不启动容器。
export PATH="$work/bin:$PATH"
cat > bin/docker <<'BASH'
#!/usr/bin/env bash
set -eu
if [[ $1 = build ]]; then
    printf '%s\0' "$@" > build-args
    printf 'fixture-image\n'
else
    [[ $1 = run && ${*: -4} = 'fixture-image bash /pack/appimage/build.sh 1.2.3' ]]
fi
BASH
chmod +x bin/docker
bash pack/appimage.sh payload output 1.2.3
mapfile -d '' -t args < build-args
# Docker 只看到 AppImage 原有上下文，镜像和解析后的远端参数经 build args 传入。
[[ ${args[-1]} = "$work/pack/appimage" ]]
releases=
base=
for ((i = 0; i < ${#args[@]} - 1; i++)); do
    [[ ${args[i]} = --build-arg ]] || continue
    arg=${args[i+1]}
    if [[ $arg = APPIMAGE_RELEASES=* ]]; then
        releases=${arg#*=}
    elif [[ $arg = BASE_IMAGE=* ]]; then
        base=${arg#*=}
    fi
done
[[ $base = registry.example.org/build/debian:12 ]]
asset=verified.AppImage
url=https://packages.example.org/current/$asset
jq -e --arg asset "$asset" --arg url "$url" '.tool == {
    asset: $asset, download_url: $url, metadata_url: "https://packages.example.org/current/metadata"
}' <<< "$releases" >/dev/null

# 唯一附件才可提供摘要；同名异址及重复附件都不能授权下载。
digest=sha256:$(printf 'fixture data' | sha256sum | cut -d ' ' -f 1)
metadata=$(jq -n --arg name "$asset" --arg url "$url" --arg digest "$digest" \
    '{assets: [{name: "other.AppImage"}, {name: $name, browser_download_url: $url, digest: $digest}]}')
extract=(jq -er --arg asset "$asset" --arg url "$url" -f pack/appimage/release-digest.jq)
[[ $("${extract[@]}" <<< "$metadata") = "$digest" ]]
for mutation in '.assets[1].browser_download_url += ".wrong"' '.assets += [.assets[1]]'; do
    invalid=$(jq "$mutation" <<< "$metadata")
    reject "${extract[@]}" <<< "$invalid"
done

# 未知占位符和不安全的下载地址不能进入 Docker。
source pack/build-sources.sh
reject build_source '"https://packages.example.org/{wrong}/{asset}" | asset_url("file")'
reject build_source '"http://packages.example.org/{asset}" | asset_url("file")'

# 固定 SHA 从真实本地 Git 对象读取，不借助远程仓库或工作树版本。
source "$scripts/release-resource.sh"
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

bash "$scripts/test-local-resource-snapshot.sh"
