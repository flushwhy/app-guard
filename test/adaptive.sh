#!/usr/bin/env bash
# Adaptive engine integration test for Linux/macOS.
set -uo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
engine="${1:-$root/_build/default/bin/app_guard_events.exe}"
[ -f "$engine" ] || engine="$root/_build/default/bin/app_guard.exe"
work="$root/test/tmp"
name="ag-test-leaky"
failed=0

mkdir -p "$work"
rustc -O -o "$work/$name" "$root/test/leaky.rs" || exit 1

cleanup() {
  pkill -x "$name" 2>/dev/null || true
  for f in "$work"/app-guard-test-stop-*.txt; do
    [ -e "$f" ] && pkill -f "$(basename "$f")" 2>/dev/null || true
  done
}
trap cleanup EXIT

wait_event() {
  local file="$1" pattern="$2" deadline=$((SECONDS + $3))
  while [ "$SECONDS" -lt "$deadline" ]; do
    [ -f "$file" ] && grep -Eq "$pattern" "$file" && return 0
    sleep 0.2
  done
  return 1
}

run_test() {
  local restart="$1"
  local mode="trim"
  [ "$restart" = "yes" ] && mode="restart"
  echo "== adaptive $mode =="

  cleanup
  local stop="$work/app-guard-test-stop-$$.txt"
  local out="$work/adaptive-$mode-out.txt"
  local err="$work/adaptive-$mode-err.txt"
  rm -f "$stop" "$out" "$err"

  "$work/$name" 5 400 >/dev/null 2>&1 &
  local victim=$!
  sleep 1

  local args=(--events --every 1 --for 2 --adaptive --attach-name "$name"
              --attach-pid "$victim" --baseline 10 --growth-mb 10 --trend-mb 5
              --warmup 2 --cooldown 5 --stop-file "$stop")
  if [ "$restart" = "yes" ]; then
    args+=(--auto-restart --restart-command "$work/$name")
  fi

  "$engine" "${args[@]}" >"$out" 2>"$err" &
  local engine_pid=$!

  local action='AG\|trim\|.*leak-shaped growth'
  if [ "$restart" = "yes" ]; then
    action='AG\|restart\|.*leak-shaped growth'
  else
    case "$(uname -s)" in
      Linux|Darwin) action='AG\|warn\|.*leak-shaped growth' ;;
    esac
  fi

  if ! wait_event "$out" 'AG\|start\|attached' 10 ||
     ! wait_event "$out" 'AG\|baseline\|learned baseline' 10 ||
     ! wait_event "$out" 'AG\|status\|ram=[0-9]+ baseline=[0-9]+ trend=(flat|rising|spike)' 10 ||
     ! wait_event "$out" 'AG\|status\|.*trend=rising' 25 ||
     ! wait_event "$out" "$action" 25; then
    echo "FAIL: expected events were not emitted"
    failed=1
  fi

  if [ "$restart" = "yes" ] && [ "$failed" -eq 0 ]; then
    if ! wait_event "$out" 'AG\|start\|restarted .*saved command' 15; then
      echo "FAIL: no restart-from-saved-command event"
      failed=1
    else
      sleep 1
      local new_pid
      new_pid="$(pgrep -x "$name" | head -n 1)"
      if [ "$new_pid" = "$victim" ]; then
        echo "FAIL: victim was not replaced (pid $victim)"
        failed=1
      else
        echo "PASS: victim restarted, pid $victim -> $new_pid"
      fi
    fi
  fi

  echo stop >"$stop"
  wait "$engine_pid" 2>/dev/null || true
  if kill -0 "$engine_pid" 2>/dev/null; then
    echo "FAIL: engine did not exit on stop file"
    kill -9 "$engine_pid" 2>/dev/null || true
    failed=1
  fi
  sleep 1
  if pgrep -x "$name" >/dev/null; then
    echo "FAIL: victim was left running after engine shutdown"
    failed=1
  fi

  echo '-- engine events --'
  grep '^AG|' "$out" || true
  head -n 10 "$err" || true
}

run_test no
run_test yes

if [ "$failed" -ne 0 ]; then
  echo 'ADAPTIVE TESTS FAILED'
  exit 1
fi
echo 'ADAPTIVE TESTS PASSED'