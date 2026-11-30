# Docker 按 CSV 解析 --mount，源字段须整体加引号、路径内引号须双写；第三个参数可传 readonly。
mount_bind() {
  local source=$1
  printf 'type=bind,"source=%s",target=%s%s' "${source//\"/\"\"}" "$2" "${3:+,$3}"
}
