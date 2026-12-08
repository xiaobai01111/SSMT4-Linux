#!/usr/bin/bash
set -eu
body=$1 runtime=$2 view=$3 target=$4 entry=$5 body_identity=$6 entry_identity=$7
mergerfs=$8 mount=$9 stat=${10} unshare=${11} setpriv=${12} user=${13} group=${14}
kind=${15} addon_ini=${16} engine_ini=${17}
shift 17

subdir=
if [[ "$kind" == wwmi-dx12-managed ]]; then subdir=/${entry%/*}; fi
source_body=$body$subdir game=$target$subdir

# 暂存结束后核对已绑定的真实来源及入口，不让外部安装的替换路径获得本次授权。
[ "$("$stat" -c '%d:%i' -- "$source_body")" = "$body_identity" ] || exit 23
[ "$("$stat" -c '%d:%i' -- "$body/$entry")" = "$entry_identity" ] || exit 23
[[ ! -L "$target" && "$body" -ef "$target" ]] || exit 23

# 挂载前再次检查原目录，含悬空、异大小写的链接。
shopt -s nullglob nocaseglob
branches=$body=RW:$runtime=RO
case "$kind" in
    projectbunny) marker=d3d12.dll; conflicts=("$body"/[d]3d12.dll "$body"/[d]3dx.ini "$body"/[m]ods) ;;
    wwmi-dx12|wwmi-dx12-managed)
        marker=wwmi_dx12.ini
        conflicts=("$source_body"/[w]wmi_dx12 "$source_body"/[w]wmi_dx12.ini "$source_body"/[w]wmi_dx12.addon64)
        if [[ "$kind" == wwmi-dx12-managed ]]; then
            conflicts+=("$source_body"/[d]xgi.dll "$source_body"/[r]eShade.ini "$source_body"/[w]wmi_dx12_addon.log)
            # 即便外部文件在检查后才出现，也不能抢占托管 DLL、配置及日志的会话槽位。
            branches=$runtime=RO:$body=RW
        fi
        ;;
    *) exit 1 ;;
esac
if (( ${#conflicts[@]} )); then
    printf 'SSMT4_GAME_FAILURE: DX12 挂载遇到游戏文件冲突：%q\n' "${conflicts[@]}" >&2
    if [[ "$kind" == wwmi-dx12-managed ]]; then exit 25; fi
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
if [[ "$kind" == wwmi-dx12* ]]; then
    # 只有原版专用的缓存可写，既不改变已校验的编译器/着色器，也不把缓存写进玩家的正文。
    bind_view "$root/plugin-cache" "$game/wwmi_dx12/cache"
fi
if [[ "$kind" == wwmi-dx12-managed ]]; then
    [[ -s "$game/dxgi.dll" && -s "$game/ReShade.ini" && -s "$root/reshade/ReShade.ini" &&
        -s "$root/reshade/wwmi_dx12.addon64" && -n "$engine_ini" ]] || exit 24
    # 插件有两个硬编码写入点；同名游戏文件不可被临时设置和日志改写。
    bind_view "$root/reshade/Engine.ini" "$target/$engine_ini"
    bind_view "$root/reshade/wwmi_dx12_addon.log" "$game/wwmi_dx12_addon.log"
fi
if [[ -n "$addon_ini" ]]; then
    # 保留 ReShade 原有的插件目录，额外视图只含已验证的一个 .addon64，不挂载到外部插件目录上。
    [[ "$kind" == wwmi-dx12 && "${addon_ini##*/}" == ReShade.ini && -f "$addon_ini" && ! -L "$addon_ini" ]] || exit 23
    /usr/bin/cmp -s -- "$root/reshade-input.ini" "$addon_ini" || exit 23
    existing=("$root/addon-base"/[w]wmi_dx12.addon64)
    (( ${#existing[@]} == 0 )) || exit 23
    "$setpriv" --pdeathsig KILL -- "$mergerfs" -f -o category.search=ff,cache.files=off,threads=2 \
        "$root/addon-base=RO:$root/addon-added=RO" "$root/addon-view" </dev/null >&2 &
    addon_merge=$!
    for ((retry = 0; retry < 80; retry++)); do
        kill -0 "$addon_merge"
        [[ -f "$root/addon-view/wwmi_dx12.addon64" ]] && break
        /usr/bin/sleep 0.025
    done
    [[ -f "$root/addon-view/wwmi_dx12.addon64" && -s "$root/addon-view/wwmi_dx12.addon64" ]] || exit 24
    bind_view "$root/reshade-session.ini" "$addon_ini"
fi

# 检查游戏实际看到的非空文件，而不是把暂存成功当作挂载成功；失败不能交给 Proton。
if [[ "$kind" == wwmi-dx12* ]]; then
    [[ -s "$game/wwmi_dx12.ini" && -d "$game/wwmi_dx12/cache" ]] || exit 24
    [[ "$kind" == wwmi-dx12-managed || -n "$addon_ini" || ( -f "$game/wwmi_dx12.addon64" && -s "$game/wwmi_dx12.addon64" ) ]] || exit 24
else
    [[ -s "$target/d3d12.dll" && -f "$target/d3dx.ini" && -s "$target/d3dx.ini" && -d "$target/Mods" ]] || exit 24
fi

# 映射回桌面用户的非零 UID/GID 后才读取启动请求，不向游戏传递挂载能力。
"$unshare" --user --map-user="$user" --map-group="$group" -- "$setpriv" --no-new-privs -- "$@"
