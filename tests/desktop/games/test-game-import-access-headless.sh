#!/bin/sh
set -eu

launcher="$(dirname -- "$0")/../common/desktop-probe-headless.sh"
exec sh "$launcher" \
  /usr/bin/node tests/desktop/games/test-game-import-access.mjs --gamescope-display
