#!/bin/zsh
# Self-test on this Mac alone (no second computer): FastRemote's own host and viewer against each other
# over 127.0.0.1 — `FastRemote --selftest`, host/Sources/UulanMac/SelfTest.swift. Runs dist/FastRemote.app's
# binary, which uses the app's Screen Recording permission; the running app, its host (port 47800)
# and host.log are left alone. Report on stdout, details in ~/Library/Logs/FastRemote/selftest.log.
#   tools/selftest-mac.sh [SECONDS]     SECONDS of streaming in the middle (default 5)
# Exit code: 0 passed, 1 a check failed, 2 couldn't run.
set -u
DIR=${0:A:h:h}
app=${UULAN_APP:-$DIR/dist/FastRemote.app}
[[ -x $app/Contents/MacOS/FastRemote ]] || { echo "no $app - run tools/package-mac.sh first"; exit 2; }
exec "$app/Contents/MacOS/FastRemote" --selftest "${1:-5}"
