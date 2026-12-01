# 显式返回外部命令的状态，让 Bash 在 errexit 退出前仍把耗时写到 stderr。
time_stage() {
    local TIMEFORMAT="[耗时] $1：%3R 秒"
    shift
    time "$@" || return $?
}
