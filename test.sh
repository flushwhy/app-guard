#!/bin/sh
# Self-check: a process holding ~200 MB must get restarted (pid changes) once it stays over 100 MB.
set -e
out=$(timeout 15 dune exec ./bin/app_guard.exe -- --restart 100 --for 2 --every 1 -- \
  python3 -c "x = bytearray(200*1024*1024); x[::4096] = b'1' * len(x[::4096]); import time; time.sleep(60)" 2>&1 || true)
echo "$out"
echo "$out" | grep -q "restarting" && echo PASS || { echo FAIL; exit 1; }

# Crash loop: the app dies with code 3 right away; with --respawn 2 it is started 3 times, then app-guard gives up with code 3.
set +e
out=$(timeout 30 ./_build/default/bin/app_guard.exe --respawn 2 --every 1 -- sh -c 'exit 3' 2>&1); code=$?
set -e
[ "$(echo "$out" | grep -c started)" = 3 ] && [ "$code" = 3 ] && echo "PASS respawn" || { echo "$out"; echo "FAIL respawn"; exit 1; }

# Shutdown: SIGTERM to app-guard must take the app down with it.
./_build/default/bin/app_guard.exe --restart 100000 --every 1 -- sleep 300 2>/dev/null & g=$!
sleep 2; kill -TERM $g; wait $g 2>/dev/null || true; sleep 1
pgrep -fx 'sleep 300' >/dev/null && { pkill -fx 'sleep 300'; echo "FAIL shutdown"; exit 1; } || echo "PASS shutdown"
