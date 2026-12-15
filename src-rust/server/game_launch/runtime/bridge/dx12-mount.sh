#!/usr/bin/bash
set -eu
body=$1 runtime=$2 view=$3 target=$4 entry=$5 body_identity=$6 entry_identity=$7
mergerfs=$8 mount=$9 stat=${10} unshare=${11} setpriv=${12} user=${13} group=${14}
kind=${15} addon_ini=${16} engine_ini=${17} client_identity=${18}
plugin=${19} folder=${20} config=${21} log=${22} marker=${23}
# 已校验的叶名称不含换行。逐字比较，避免把名称当作 shell 通配符。
mapfile -t slots <<< "${24}"
mapfile -t files <<< "${25}"
mapfile -t directories <<< "${26}"
host_library=${27} host_config=${28} state=${29} cache=${30} engine_state=${31}
shift 31

subdir=
if [[ "$kind" == addon* ]]; then
    # 重新核对已绑定的游戏配置根，防止本体被移到另一份同路径替代目录中。
    [[ "$("$stat" -c '%d:%i' -- "$body")" == "$client_identity" && -n "$engine_ini" ]] || exit 23
    [[ "$(/usr/bin/realpath -m -- "$body/$engine_ini")" == "$body/$engine_ini" ]] || exit 23
    if [[ "$entry" == */* ]]; then
        subdir=/${entry%/*}
    fi
fi
source_body=$body$subdir game=$target$subdir

# 暂存结束后核对已绑定的真实来源及入口，不让外部安装的替换路径获得本次授权。
[ "$("$stat" -c '%d:%i' -- "$source_body")" = "$body_identity" ] || exit 23
[ "$("$stat" -c '%d:%i' -- "$body/$entry")" = "$entry_identity" ] || exit 23
[[ ! -L "$target" && "$body" -ef "$target" ]] || exit 23

# 挂载前再次检查原目录，含悬空、异大小写的链接。
shopt -s nullglob dotglob
conflicts=()
check_name() {
    local file=$1 name
    shift
    for name in "$@"; do
        if [[ "${file##*/}" == "$name" ]]; then
            conflicts+=("$file")
            break
        fi
    done
}
check_names() {
    local directory=$1 file
    shift
    shopt -s nocasematch
    for file in "$directory"/*; do
        check_name "$file" "$@"
    done
    shopt -u nocasematch
}
branches=$body=RW:$runtime=RO
case "$kind" in
    proxy) ;;
    native|native-compiler)
        branches=$runtime=RO:$body=RW
        ;;
    addon|addon-managed)
        # 不让游戏分支中的同名文件抢占 Engine.ini 和日志槽，保留其他正常游戏写入。
        branches=$runtime=RO:$body=RW
        if [[ "$kind" == addon-managed ]]; then
            slots+=("$host_library" "$host_config")
        fi
        ;;
    *) exit 1 ;;
esac
check_names "$source_body" "${slots[@]}"
if (( ${#conflicts[@]} )); then
    printf 'SSMT4_GAME_FAILURE: DX12 挂载遇到游戏文件冲突：%q\n' "${conflicts[@]}" >&2
    if [[ "$kind" == addon-managed ]]; then exit 25; fi
    exit 1
fi

# FUSE 进程不加入游戏组。正常或停止后的组清空都由无特权执行器确认。
"$setpriv" --pdeathsig KILL -- "$mergerfs" -f -o category.create=ff,category.search=ff,minfreespace=0,cache.files=off,threads=2 \
    "$branches" "$view" </dev/null >&2 &
merge=$!
addon_merge=
trap 'kill "$merge" ${addon_merge:+"$addon_merge"} 2>/dev/null || true; wait "$merge" ${addon_merge:+"$addon_merge"} 2>/dev/null || true' EXIT
for ((retry = 0; retry < 80; retry++)); do
    kill -0 "$merge"
    [[ -f "$view$subdir/$marker" ]] && break
    /usr/bin/sleep 0.025
done
[[ -f "$view$subdir/$marker" ]]
bind_view() {
    local detail
    if ! detail=$("$mount" --no-mtab --bind "$1" "$2" 2>&1); then
        printf 'SSMT4_GAME_FAILURE: DX12 无法绑定 %q：%q\n' "$2" "$detail" >&2
        exit 26
    fi
}
# mergerfs 不允许以与分支相同的 inode 为挂载点；先挂在独占目录，再绑定到原路径。
bind_view "$view" "$target"
[[ "$view" -ef "$target" ]] || exit 23

root=${runtime%/*}
if [[ "$kind" == addon* ]]; then
    # 只有原版专用的缓存可写，既不改变已校验的编译器/着色器，也不把缓存写进玩家的正文。
    bind_view "$root/plugin-cache" "$game/$folder/$cache"
    # 旧版手动 ReShade 也运行同一插件，不允许插件写回游戏原件。
    bind_view "$root/$state/$engine_state" "$target/$engine_ini"
    bind_view "$root/$state/$log" "$game/$log"
    [[ "$root/$state/$engine_state" -ef "$target/$engine_ini" ]] || exit 23
fi
if [[ "$kind" == addon-managed ]]; then
    [[ -s "$game/$host_library" && -s "$game/$host_config" && -s "$root/$state/$host_config" &&
        -s "$root/$state/$plugin" && -n "$engine_ini" ]] || exit 24
fi
if [[ -n "$addon_ini" ]]; then
    # 保留 ReShade 原有的插件目录，额外视图只含已验证的一个 .addon64，不挂载到外部插件目录上。
    [[ "$kind" == addon && "${addon_ini##*/}" == "$host_config" && -f "$addon_ini" && ! -L "$addon_ini" ]] || exit 23
    /usr/bin/cmp -s -- "$root/reshade-input.ini" "$addon_ini" || exit 23
    check_names "$root/addon-base" "$plugin"
    (( ${#conflicts[@]} == 0 )) || exit 23
    "$setpriv" --pdeathsig KILL -- "$mergerfs" -f -o category.search=ff,cache.files=off,threads=2 \
        "$root/addon-base=RO:$root/addon-added=RO" "$root/addon-view" </dev/null >&2 &
    addon_merge=$!
    for ((retry = 0; retry < 80; retry++)); do
        kill -0 "$addon_merge"
        [[ -f "$root/addon-view/$plugin" ]] && break
        /usr/bin/sleep 0.025
    done
    [[ -f "$root/addon-view/$plugin" && -s "$root/addon-view/$plugin" ]] || exit 24
    bind_view "$root/reshade-session.ini" "$addon_ini"
fi

# 检查游戏实际看到的非空文件，而不是把暂存成功当作挂载成功；失败不能交给 Proton。
if [[ "$kind" == addon* ]]; then
    [[ -s "$game/$config" && -d "$game/$folder/$cache" ]] || exit 24
    [[ "$kind" == addon-managed || -n "$addon_ini" || ( -f "$game/$plugin" && -s "$game/$plugin" ) ]] || exit 24
else
    for member in "${files[@]}"; do
        [[ -f "$target/$member" && -s "$target/$member" ]] || exit 24
    done
    for member in "${directories[@]}"; do
        [[ -z "$member" || -d "$target/$member" ]] || exit 24
    done
fi

# 映射回桌面用户的非零 UID/GID 后才读取启动请求，不向游戏传递挂载能力。
"$unshare" --user --map-user="$user" --map-group="$group" -- "$setpriv" --no-new-privs -- "$@"
