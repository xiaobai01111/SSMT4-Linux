#!/usr/bin/env bash
source "${BASH_SOURCE[0]%/*}/../linux/resources/build-sources.sh"

release_resource_revision() {
    local revision=
    # read 遇到 NUL 才返回成功；正常文件的提交号至多有一个末尾换行。
    if IFS= read -r -d '' revision < release-resource.rev ||
       [[ ! ${revision%$'\n'} =~ ^[0-9a-f]{40}$ ]]; then
        echo 'release-resource.rev 必须只包含 40 位小写 Git 提交 SHA' >&2
        return 1
    fi
    printf '%s\n' "${revision%$'\n'}"
}

fetch_release_resource() {
    local gitdir=$1 revision=$2 origin=${3-}
    local -a options=(-c fetch.writeCommitGraph=false)
    if [[ -z $origin ]]; then
        origin=$(build_source '.release_resource | https_url') || return
        # 公开仓库不需要 CI 令牌，也不从凭据助手取认证或跟随重定向。
        options+=(-c protocol.allow=never -c protocol.https.allow=always
                  -c credential.helper= -c http.extraHeader= -c http.followRedirects=false)
    fi
    GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=false git --no-replace-objects --git-dir="$gitdir" "${options[@]}" \
        fetch --quiet --no-tags --depth=1 -- "$origin" "$revision" || return
    [ "$(git --no-replace-objects --git-dir="$gitdir" rev-parse --verify 'FETCH_HEAD^{commit}')" = "$revision" ] || {
        echo '获取的资源提交与 release-resource.rev 不符' >&2
        return 1
    }
}
