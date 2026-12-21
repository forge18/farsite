#!/usr/bin/env bash
# Tier 3 repeatable live-engine smoke suite for farsite-game (Godot 4.x, Unity 6, Unreal 5.x).
#
# Usage:
#   scripts/test-game-live.sh --godot /path/to/godot_project
#   scripts/test-game-live.sh --unity /path/to/MyPlayer.app
#   scripts/test-game-live.sh --unreal /path/to/MyProject.uproject
#   GODOT_TEST_PROJECT=... UNITY_TEST_APP=... UNREAL_TEST_UPROJECT=... scripts/test-game-live.sh --all
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${FARSITE_GAME_BIN:-$ROOT/target/release/farsite-game}"

GODOT_PROJ="${GODOT_TEST_PROJECT:-}"
UNITY_APP="${UNITY_TEST_APP:-}"
UNREAL_PROJ="${UNREAL_TEST_UPROJECT:-}"
RUN_GODOT=0
RUN_UNITY=0
RUN_UNREAL=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --godot)  RUN_GODOT=1;  GODOT_PROJ="$2"; shift 2 ;;
    --unity)  RUN_UNITY=1;  UNITY_APP="$2"; shift 2 ;;
    --unreal) RUN_UNREAL=1; UNREAL_PROJ="$2"; shift 2 ;;
    --all)    RUN_GODOT=1; RUN_UNITY=1; RUN_UNREAL=1; shift ;;
    -h|--help)
      sed -n '2,9p' "$0"
      exit 0
      ;;
    *) echo "Unknown arg: $1" >&2; exit 2 ;;
  esac
done

if [[ "$RUN_GODOT" -eq 0 && "$RUN_UNITY" -eq 0 && "$RUN_UNREAL" -eq 0 ]]; then
  echo "Specify at least one of --godot <dir>, --unity <app>, --unreal <uproject>, or --all" >&2
  exit 2
fi

if [[ ! -x "$BIN" ]]; then
  echo "Building release farsite-game binary..."
  cargo build --release --manifest-path "$ROOT/Cargo.toml" -p farsite-game-cli
fi

OUT="$(mktemp -d)"
cleanup() {
  "$BIN" detach >/dev/null 2>&1 || true
  "$BIN" daemon stop >/dev/null 2>&1 || true
  rm -rf "$OUT"
}
trap cleanup EXIT

"$BIN" daemon stop >/dev/null 2>&1 || true

run_step() {
  local out
  if ! out="$("$@" 2>&1)"; then
    echo "[FAIL] command failed: $*" >&2
    printf '%s\n' "$out" >&2
    exit 1
  fi
}

run_optional_gamepad() {
  local out rc=0
  out="$("$@" 2>&1)" || rc=$?
  if [[ "$rc" -eq 0 ]]; then
    return 0
  fi
  if printf '%s\n' "$out" | grep -q "IOHIDUserDeviceCreate"; then
    echo "  [INFO] OS virtual gamepad unavailable (unsigned macOS binary + no Unity InputSystem); verified clean Unsupported error"
    return 0
  fi
  echo "[FAIL] command failed (rc=$rc): $*" >&2
  printf '%s\n' "$out" >&2
  exit 1
}

assert_no_stray() {
  local pattern="$1"
  local label="$2"
  sleep 0.5
  local matches
  matches="$(pgrep -fl "$pattern" 2>/dev/null | grep -v "test-game-live.sh" | grep -vE "^($$|${PPID:-0}) " || true)"
  if [[ -n "$matches" ]]; then
    echo "[FAIL] stray $label process detected after detach:" >&2
    printf '%s\n' "$matches" >&2
    exit 1
  fi
  echo "  [OK] zero stray $label processes"
}

if [[ "$RUN_GODOT" -eq 1 ]]; then
  [[ -n "$GODOT_PROJ" ]] || { echo "GODOT_TEST_PROJECT not set" >&2; exit 2; }
  echo "=== Tier 3 Live Smoke: Godot ($GODOT_PROJ) ==="
  "$BIN" doctor --project "$GODOT_PROJ" --json >/dev/null || true
  "$BIN" --engine godot launch "$GODOT_PROJ"
  sleep 1.2
  run_step "$BIN" --json diag
  run_step "$BIN" map
  run_step "$BIN" clock pause
  run_step "$BIN" clock step 2
  run_step "$BIN" clock resume
  run_step "$BIN" input down w
  run_step "$BIN" input up w
  run_step "$BIN" input type "abc"
  run_step "$BIN" input move 120 140
  run_step "$BIN" input drag 100 100 180 140 --for-ms 60
  run_step "$BIN" input scroll 0 -2
  run_step "$BIN" input gamepad-state --axis left_x=0.5 --button a --for-ms 40
  run_step "$BIN" shot --out "$OUT/godot.png"
  run_step "$BIN" --json probe --pixel 64,64
  run_step "$BIN" diff-shot "$OUT/godot.png" --mask 0,0,40,40
  run_step "$BIN" --json audio status
  run_step "$BIN" detach
  assert_no_stray "Godot" "Godot"
  echo "  [PASS] Godot live smoke"
fi

if [[ "$RUN_UNITY" -eq 1 ]]; then
  [[ -n "$UNITY_APP" ]] || { echo "UNITY_TEST_APP not set" >&2; exit 2; }
  echo "=== Tier 3 Live Smoke: Unity ($UNITY_APP) ==="
  "$BIN" --engine unity launch "$UNITY_APP"
  sleep 0.8
  run_step "$BIN" map
  run_step "$BIN" --json diag
  run_step "$BIN" input down w
  run_step "$BIN" input up w
  run_step "$BIN" input type "hi"
  run_step "$BIN" input move 100 100
  run_step "$BIN" input drag 100 100 160 140 --for-ms 60
  run_step "$BIN" input scroll 0 -1
  run_optional_gamepad "$BIN" input gamepad-state --axis left_x=0.5 --button a --for-ms 40
  run_step "$BIN" --json audio status
  run_step "$BIN" detach
  APP_NAME="$(basename "$UNITY_APP" .app)"
  STRAY_PAT="$APP_NAME"
  if [[ -d "$UNITY_APP/Contents/MacOS" ]]; then
    for bin in "$UNITY_APP/Contents/MacOS"/*; do
      [[ -x "$bin" ]] && STRAY_PAT="$STRAY_PAT|$(basename "$bin")"
    done
  fi
  assert_no_stray "$STRAY_PAT" "Unity ($APP_NAME)"
  echo "  [PASS] Unity live smoke"
fi

if [[ "$RUN_UNREAL" -eq 1 ]]; then
  [[ -n "$UNREAL_PROJ" ]] || { echo "UNREAL_TEST_UPROJECT not set" >&2; exit 2; }
  echo "=== Tier 3 Live Smoke: Unreal ($UNREAL_PROJ) ==="
  "$BIN" doctor --project "$UNREAL_PROJ" --json >/dev/null || true
  "$BIN" --engine unreal --timeout-ms 120000 launch "$UNREAL_PROJ" -- -Windowed -ResX=1280 -ResY=720
  sleep 1.5
  run_step "$BIN" map
  run_step "$BIN" --json diag
  run_step "$BIN" --json console "stat fps"
  run_step "$BIN" input down w
  run_step "$BIN" input up w
  run_step "$BIN" input move 200 200
  run_step "$BIN" input scroll 0 -1
  run_step "$BIN" input gamepad-state --axis left_x=0.5 --button a --for-ms 60
  run_step "$BIN" --json audio status
  run_step "$BIN" shot --out "$OUT/unreal.png"
  run_step "$BIN" --json probe --pixel 64,64
  run_step "$BIN" detach
  assert_no_stray "UnrealEditor|CrashReportClient" "Unreal"
  echo "  [PASS] Unreal live smoke"
fi

echo "All requested Tier 3 live smoke checks passed."
