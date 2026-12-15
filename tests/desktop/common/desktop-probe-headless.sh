#!/bin/sh
set -eu

repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../../.." && pwd -P)
temporary=$(mktemp -d /tmp/ssmt4-desktop-headless.XXXXXXXX)
trap 'rm -rf -- "$temporary"' EXIT
mkdir -m 700 "$temporary/home" "$temporary/runtime"

# 不共享调用者的 HOME、X11 套接字、D-Bus 或网络。保留 DRM 渲染设备给 headless gamescope。
bwrap --unshare-pid --unshare-net --new-session --die-with-parent --clearenv \
  --ro-bind /usr /usr --ro-bind /etc /etc --ro-bind /sys /sys \
  --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
  --proc /proc --dev /dev --dev-bind /dev/dri /dev/dri \
  --bind "$temporary" /tmp --ro-bind "$repo" "$repo" --chdir "$repo" \
  --setenv HOME /tmp/home --setenv XDG_RUNTIME_DIR /tmp/runtime --setenv PATH /usr/bin \
  --setenv SSMT4_TEST_ELECTRON "${SSMT4_TEST_ELECTRON:-electron44}" \
  /usr/bin/gamescope --backend headless --expose-wayland -w 1280 -h 800 -- \
  /usr/bin/sh -ec 'export SSMT4_TEST_GAMESCOPE_DISPLAY="$DISPLAY"; "$@"; : > /tmp/probe-passed' desktop-probe "$@"

# gamescope 自己退出不代表被托管的检查通过。
test -f "$temporary/probe-passed"
