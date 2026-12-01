#!/bin/sh
set -eu

# Nuxt DevTools 3 优先使用 XDG_CONFIG_HOME，未设置时直接使用用户主目录。
auth_file="${XDG_CONFIG_HOME:-$HOME}/.nuxt/devtools/dev-auth-token.txt"
if [ ! -s "$auth_file" ]; then
  echo '请先在 Nuxt DevTools 中打开需要授权的面板，出现 Permissions required 后再运行此命令。' >&2
  exit 1
fi

cat -- "$auth_file"
printf '\n'
