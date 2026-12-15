#!/bin/sh
# AC-015：先开启可重挂载的私有命名空间，窗口和原生助手再卸掉能力。
set -eu
if [ "$(id -u)" -eq 0 ]; then
  echo 'Run this probe as a non-root user.' >&2
  exit 1
fi
exec sh "$(dirname -- "$0")/../common/desktop-probe-headless.sh" \
  /usr/bin/unshare --user --map-current-user --keep-caps --mount --propagation private \
  /usr/bin/node tests/desktop/config/test-config-read-only.mjs --gamescope-display
