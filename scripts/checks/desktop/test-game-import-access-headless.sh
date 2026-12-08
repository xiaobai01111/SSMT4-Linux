#!/bin/sh
set -eu

launcher="$(dirname -- "$0")/desktop-probe-headless.sh"
exec sh "$launcher" \
  /usr/bin/node scripts/checks/desktop/test-game-import-access.mjs --gamescope-display
