#!/usr/bin/env bash
# Tier 3 repeatable live-engine & framework smoke suite for farsite-game.
#
# Usage:
#   scripts/test-game-live.sh --all-installed     # Run all locally installed engines/frameworks
#   scripts/test-game-live.sh --godot <dir>       # Run against an explicit Godot project
#   scripts/test-game-live.sh --godot-auto        # Run self-contained Godot 4 movement smoke
#   scripts/test-game-live.sh --unity <App.app>   # Run against a Unity Player.app
#   scripts/test-game-live.sh --unreal <Proj.uproject>
#   scripts/test-game-live.sh --sdl3 --raylib --love --pygame --chrome-web --runtimes
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${FARSITE_GAME_BIN:-$ROOT/target/release/farsite-game}"

GODOT_PROJ="${GODOT_TEST_PROJECT:-}"
UNITY_APP="${UNITY_TEST_APP:-}"
UNREAL_PROJ="${UNREAL_TEST_UPROJECT:-}"
RUN_GODOT=0; RUN_GODOT_AUTO=0; RUN_UNITY=0; RUN_UNREAL=0
RUN_SDL3=0; RUN_RAYLIB=0; RUN_LOVE=0; RUN_PYGAME=0; RUN_CHROME_WEB=0; RUN_RUNTIMES=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --godot)         RUN_GODOT=1; GODOT_PROJ="$2"; shift 2 ;;
    --godot-auto)    RUN_GODOT_AUTO=1; shift ;;
    --unity)         RUN_UNITY=1; UNITY_APP="$2"; shift 2 ;;
    --unreal)        RUN_UNREAL=1; UNREAL_PROJ="$2"; shift 2 ;;
    --sdl3)          RUN_SDL3=1; shift ;;
    --raylib)        RUN_RAYLIB=1; shift ;;
    --love)          RUN_LOVE=1; shift ;;
    --pygame)        RUN_PYGAME=1; shift ;;
    --chrome-web)    RUN_CHROME_WEB=1; shift ;;
    --runtimes)      RUN_RUNTIMES=1; shift ;;
    --all)           RUN_GODOT=1; RUN_UNITY=1; RUN_UNREAL=1; shift ;;
    --all-installed) RUN_GODOT_AUTO=1; RUN_SDL3=1; RUN_RAYLIB=1; RUN_LOVE=1; RUN_PYGAME=1; RUN_CHROME_WEB=1; RUN_RUNTIMES=1; shift ;;
    -h|--help)       sed -n '2,12p' "$0"; exit 0 ;;
    *)               echo "Unknown arg: $1" >&2; exit 2 ;;
  esac
done

if [[ $((RUN_GODOT+RUN_GODOT_AUTO+RUN_UNITY+RUN_UNREAL+RUN_SDL3+RUN_RAYLIB+RUN_LOVE+RUN_PYGAME+RUN_CHROME_WEB+RUN_RUNTIMES)) -eq 0 ]]; then
  sed -n '2,12p' "$0" >&2
  exit 2
fi

if [[ ! -x "$BIN" ]]; then
  echo "Building release farsite-game binary..."
  cargo build --release --manifest-path "$ROOT/Cargo.toml" -p farsite-game-cli
fi

OUT="$(mktemp -d)"
HTTP_PID=""
cleanup() {
  [[ -n "$HTTP_PID" ]] && kill "$HTTP_PID" 2>/dev/null || true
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
  if [[ "$rc" -eq 0 ]] || printf '%s\n' "$out" | grep -q "IOHIDUserDeviceCreate"; then
    return 0
  fi
  echo "[FAIL] command failed (rc=$rc): $*" >&2
  printf '%s\n' "$out" >&2
  exit 1
}

wait_session_ready() {
  local sess="${1:-default}"
  local deadline=$((SECONDS + 15))
  while [[ $SECONDS -lt $deadline ]]; do
    if "$BIN" --session "$sess" --json diag >/dev/null 2>&1; then
      return 0
    fi
  done
  echo "[FAIL] session '$sess' did not become ready within 15s" >&2
  exit 1
}

assert_no_stray() {
  local pattern="$1" label="$2"
  local deadline=$((SECONDS + 5)) matches=""
  while :; do
    matches="$(pgrep -fl "$pattern" 2>/dev/null | grep -v "test-game-live.sh" | grep -vE "^($$|${PPID:-0}) " || true)"
    [[ -z "$matches" || $SECONDS -ge $deadline ]] && break
  done
  if [[ -n "$matches" ]]; then
    echo "[FAIL] stray $label process detected after detach:" >&2
    printf '%s\n' "$matches" >&2
    exit 1
  fi
  echo "  [OK] zero stray $label processes"
}

if [[ "$RUN_GODOT_AUTO" -eq 1 ]]; then
  echo "=== Tier 3 Live: Godot 4 (auto character movement) ==="
  mkdir -p "$OUT/godot_move"
  cat > "$OUT/godot_move/project.godot" <<'GEOF'
config_version=5
[application]
config/name="FarsiteGodotMove"
run/main_scene="res://main.tscn"
GEOF
  cat > "$OUT/godot_move/hero.gd" <<'GEOF'
extends Node2D
func _input(event: InputEvent) -> void:
	if event is InputEventKey and event.pressed and (event.keycode == KEY_D or event.keycode == KEY_RIGHT):
		position.x += 25.0
GEOF
  cat > "$OUT/godot_move/main.tscn" <<'GEOF'
[gd_scene load_steps=2 format=3]
[ext_resource type="Script" path="res://hero.gd" id="1"]
[node name="Root" type="Node2D"]
[node name="Hero" type="Node2D" parent="."]
position = Vector2(100, 80)
script = ExtResource("1")
GEOF
  run_step "$BIN" --session live-gd --engine godot --json launch "$OUT/godot_move"
  wait_session_ready live-gd
  run_step "$BIN" --session live-gd --json input key d
  run_step "$BIN" --session live-gd --json input key right
  HERO_REF="$("$BIN" --session live-gd --json find Hero | python3 -c 'import sys,json; print(json.load(sys.stdin)["value"]["hits"][0]["ref"])')"
  "$BIN" --session live-gd --json inspect "$HERO_REF" | python3 -c '
import sys, json
pos = json.load(sys.stdin)["value"]["properties"]["position"]
assert pos[0] > 100.0, f"Godot Hero did not move: {pos}"
print(f"  [PASS] Godot 4 Hero moved: x 100.0 -> {pos[0]}")
'
  run_step "$BIN" --session live-gd --json detach
  assert_no_stray "FarsiteGodotMove" "Godot"
fi

if [[ "$RUN_SDL3" -eq 1 ]] && pkg-config --exists sdl3 2>/dev/null; then
  echo "=== Tier 3 Live: SDL3 + C Language SDK (character movement) ==="
  cat > "$OUT/sdl3_sdk.c" <<'CEOF'
#define FARSITE_GAME_DEV 1
#define FARSITE_GAME_SDK_IMPLEMENTATION 1
#include <SDL3/SDL.h>
#include "farsite_game_sdk.h"
#include <string.h>
static float hero_x = 40.0f;
static void on_in(const char *ev, void *ud) { (void)ud; if (strstr(ev, "\"right\"") || strstr(ev, "\"d\"")) hero_x += 32.0f; }
int main(void) {
    if (!SDL_Init(SDL_INIT_VIDEO)) return 1;
    SDL_Window *w = SDL_CreateWindow("FarsiteSDL3Live", 320, 240, 0);
    SDL_Renderer *r = w ? SDL_CreateRenderer(w, NULL) : NULL;
    if (!fg_init(9911, "FarsiteSDL3Live")) return 2;
    fg_set_scene("SDL3Arena");
    fg_set_input_callback(on_in, NULL);
    SDL_Event ev;
    for (int f = 0; f < 6000; f++) {
        while (SDL_PollEvent(&ev)) { if (ev.type == SDL_EVENT_QUIT) goto done; }
        fg_begin_frame((uint64_t)(f + 1), (double)f / 60.0);
        fg_register_entity(1, "Hero", "Player", hero_x, 120.0f, 0.0f, NULL);
        fg_poll();
        if (r) { SDL_SetRenderDrawColor(r, 20, 30, 50, 255); SDL_RenderClear(r); SDL_RenderPresent(r); }
        SDL_Delay(16);
    }
done:
    fg_shutdown(); SDL_Quit(); return 0;
}
CEOF
  # shellcheck disable=SC2046
  cc "$OUT/sdl3_sdk.c" -I "$ROOT/sdks/c" $(pkg-config --cflags --libs sdl3) -o "$OUT/sdl3_sdk"
  run_step "$BIN" --session live-sdl3 --framework sdl3 --ui custom --language c --json launch "$OUT/sdl3_sdk"
  run_step "$BIN" --session live-sdl3 --json map
  D1="$("$BIN" --session live-sdl3 --json input key right)"
  D2="$("$BIN" --session live-sdl3 --json input key right)"
  python3 -c '
import json, sys
moved = json.loads(sys.argv[1])["diff"]["moved"] + json.loads(sys.argv[2])["diff"]["moved"]
assert len(moved) >= 1 and moved[-1]["to"]["x"] > 40.0, f"SDL3 Hero did not move: {moved}"
x0, x1 = moved[0]["from"]["x"], moved[-1]["to"]["x"]
print(f"  [PASS] SDL3 + C SDK Hero moved: x {x0} -> {x1}")
' "$D1" "$D2"
  run_step "$BIN" --session live-sdl3 --json detach
  assert_no_stray "$OUT/sdl3_sdk" "SDL3"
fi

if [[ "$RUN_RAYLIB" -eq 1 ]] && pkg-config --exists raylib 2>/dev/null; then
  echo "=== Tier 3 Live: Raylib ==="
  cat > "$OUT/raylib_app.c" <<'CEOF'
#include <raylib.h>
int main(void) {
    InitWindow(320, 240, "FarsiteRaylibLive"); SetTargetFPS(60);
    for (int i = 0; i < 6000 && !WindowShouldClose(); i++) { BeginDrawing(); ClearBackground(DARKBLUE); EndDrawing(); }
    CloseWindow(); return 0;
}
CEOF
  # shellcheck disable=SC2046
  cc "$OUT/raylib_app.c" $(pkg-config --cflags --libs raylib) -o "$OUT/raylib_app"
  run_step "$BIN" --session live-rl --framework raylib --ui raygui --language c --json launch "$OUT/raylib_app"
  "$BIN" --session live-rl --json diag | python3 -c '
import sys, json
meta = json.load(sys.stdin)["value"]["runtime_metadata"]
ver, vp = meta.get("framework_version"), meta.get("viewport")
assert ver and vp == [320, 240], f"bad raylib meta: {meta}"
print(f"  [PASS] Raylib {ver} live (viewport={vp})")
'
  run_step "$BIN" --session live-rl --json detach
  assert_no_stray "$OUT/raylib_app" "Raylib"
fi

if [[ "$RUN_LOVE" -eq 1 ]] && command -v love >/dev/null 2>&1; then
  echo "=== Tier 3 Live: LOVE ==="
  mkdir -p "$OUT/love_src"
  printf 'function love.conf(t) t.window.title="FarsiteLoveLive"; t.window.width=320; t.window.height=240 end\n' > "$OUT/love_src/conf.lua"
  printf 'function love.load() print("LOVE "..table.concat({love.getVersion()}, ".").." ready"); io.flush() end\n' > "$OUT/love_src/main.lua"
  (cd "$OUT/love_src" && zip -q -r "$OUT/demo.love" conf.lua main.lua)
  run_step "$BIN" --session live-love --framework love --ui custom --language lua --json launch "$OUT/demo.love"
  "$BIN" --session live-love --json diag | python3 -c '
import sys, json
meta = json.load(sys.stdin)["value"]["runtime_metadata"]
ver = meta.get("framework_version")
assert ver, f"bad love meta: {meta}"
print(f"  [PASS] LOVE {ver} live")
'
  run_step "$BIN" --session live-love --json detach
fi

if [[ "$RUN_PYGAME" -eq 1 ]] && command -v uv >/dev/null 2>&1; then
  echo "=== Tier 3 Live: Pygame-CE + pygame_gui ==="
  cat > "$OUT/pg_live.py" <<'PYEOF'
import os, sys
os.environ.setdefault("SDL_VIDEODRIVER", "dummy")
import pygame, pygame_gui
pygame.init()
surf = pygame.display.set_mode((320, 240))
mgr = pygame_gui.UIManager((320, 240))
pygame_gui.elements.UIButton(pygame.Rect(10, 10, 100, 32), "Play", mgr)
print("pygame_gui_live_ready", flush=True)
clock = pygame.time.Clock()
for _ in range(6000):
    dt = clock.tick(60) / 1000.0
    for ev in pygame.event.get():
        if ev.type == pygame.QUIT: sys.exit(0)
    mgr.update(dt); surf.fill((25, 45, 70)); mgr.draw_ui(surf); pygame.display.flip()
PYEOF
  uv run --with pygame-ce --with pygame_gui python -c "import pygame, pygame_gui" >/dev/null 2>&1
  run_step "$BIN" --session live-pg --framework pygame --ui pygame_gui --language python --json launch uv -- run --with pygame-ce --with pygame_gui python "$OUT/pg_live.py"
  python3 -c '
import subprocess, json, time, sys
bin_path = sys.argv[1]; dl = time.monotonic() + 8.0
while time.monotonic() < dl:
    v = json.loads(subprocess.check_output([bin_path, "--session", "live-pg", "--json", "diag"], text=True))["value"]
    ver = (v.get("runtime_metadata") or {}).get("framework_version")
    if ver:
        print(f"  [PASS] Pygame-CE {ver} + pygame_gui live")
        raise SystemExit(0)
raise SystemExit("pygame-ce version not detected")
' "$BIN"
  run_step "$BIN" --session live-pg --json detach
fi

if [[ "$RUN_RUNTIMES" -eq 1 ]]; then
  echo "=== Tier 3 Live: Runtime Inspectors (JVM hsperfdata, .NET Diagnostics IPC, Go buildinfo) ==="
  if command -v javac >/dev/null 2>&1 && command -v java >/dev/null 2>&1; then
    mkdir -p "$OUT/jvm"
    printf 'public class DemoJvm { public static void main(String[] a) throws Exception { System.out.println("[INFO] libGDX 1.13.0 ready"); System.out.flush(); new java.util.concurrent.CountDownLatch(1).await(); } }\n' > "$OUT/jvm/DemoJvm.java"
    javac "$OUT/jvm/DemoJvm.java"
    run_step "$BIN" --session live-jvm --framework libgdx --ui scene2d --language java --json launch java -- -cp "$OUT/jvm" DemoJvm
    "$BIN" --session live-jvm --json diag | python3 -c '
import sys, json
rt = (json.load(sys.stdin)["value"].get("runtime_metadata") or {}).get("runtime", {})
assert rt.get("runtime") == "jvm", f"missing jvm runtime: {rt}"
jv, ep = rt.get("runtime_version"), rt.get("entrypoint")
print(f"  [PASS] JVM hsperfdata live: java={jv} entrypoint={ep}")
'
    run_step "$BIN" --session live-jvm --json detach
  fi
  if command -v go >/dev/null 2>&1; then
    mkdir -p "$OUT/go"
    printf 'module example.com/farsite-go-live\ngo 1.22\n' > "$OUT/go/go.mod"
    printf 'package main\nimport ("fmt";"os";"os/signal";"syscall")\nfunc main(){ fmt.Println("INFO: Initializing raylib 5.5"); ch:=make(chan os.Signal,1); signal.Notify(ch,syscall.SIGTERM); <-ch }\n' > "$OUT/go/main.go"
    (cd "$OUT/go" && go build -o "$OUT/go/go_game" .)
    run_step "$BIN" --session live-go --framework raylib --ui raygui --language go --json launch "$OUT/go/go_game"
    "$BIN" --session live-go --json diag | python3 -c '
import sys, json
rt = (json.load(sys.stdin)["value"].get("runtime_metadata") or {}).get("runtime", {})
assert rt.get("runtime") == "go", f"missing go runtime: {rt}"
gv, ep = rt.get("runtime_version"), rt.get("entrypoint")
print(f"  [PASS] Go .go.buildinfo live: go={gv} entrypoint={ep}")
'
    run_step "$BIN" --session live-go --json detach
  fi
fi

if [[ "$RUN_CHROME_WEB" -eq 1 ]]; then
  echo "=== Tier 3 Live: Chrome CDP (Phaser, RPG Maker, GDevelop movement + PNG diff) ==="
  mkdir -p "$OUT/web"
  cat > "$OUT/web/phaser.html" <<'HEOF'
<!doctype html><html><body style="margin:0"><canvas id="c" width="320" height="240"></canvas><script>
const ctx=document.getElementById('c').getContext('2d');
const hero={name:'Hero',type:'Sprite',x:40,y:120,scaleX:1,scaleY:1,active:true,visible:true,getBounds(){return{x:this.x,y:this.y,width:32,height:32};}};
function draw(){ctx.fillStyle='#182438';ctx.fillRect(0,0,320,240);ctx.fillStyle='#22dd66';ctx.fillRect(hero.x,hero.y,32,32);}
window.addEventListener('keydown',ev=>{if(ev['key']==='ArrowRight'){hero.x+=30;draw();}});
const sc={scene:{key:'PlayScene'},cameras:{main:{name:'main',scrollX:0,scrollY:0,zoom:1,width:320,height:240}},children:{list:[hero]}};
globalThis.Phaser={VERSION:'3.87.0',GAMES:[{renderer:{type:2},canvas:document.getElementById('c'),loop:{actualFps:60,running:true},scene:{getScenes(){return[sc];},scenes:[sc]}}]};
draw();
</script></body></html>
HEOF
  cat > "$OUT/web/rpgmaker.html" <<'HEOF'
<!doctype html><html><body style="margin:0"><canvas id="c" width="320" height="240"></canvas><script>
const ctx=document.getElementById('c').getContext('2d');
const p={x:4,y:5,_realX:4,_realY:5,_direction:6};
function draw(){ctx.fillStyle='#102018';ctx.fillRect(0,0,320,240);ctx.fillStyle='#ffcc33';ctx.fillRect(p.x*24,p.y*24,24,24);}
window.addEventListener('keydown',ev=>{if(ev['key']==='ArrowRight'){p.x+=1;p._realX=p.x;draw();}});
globalThis.Utils={RPGMAKER_VERSION:'1.8.0'};globalThis.Graphics={width:320,height:240,isWebGL(){return true;}};
globalThis.SceneManager={_scene:{constructor:{name:'Scene_Map'}},_stopped:false};globalThis.$gamePlayer=p;globalThis.$gameMap={_mapId:1,events(){return[];}};
draw();
</script></body></html>
HEOF
  cat > "$OUT/web/gdevelop.html" <<'HEOF'
<!doctype html><html><body style="margin:0"><canvas id="c" width="320" height="240"></canvas><script>
const ctx=document.getElementById('c').getContext('2d');
let px=60,py=110;
const obj={id:9,getType(){return'Sprite';},getX(){return px;},getY(){return py;},setX(v){px=v;draw();},getAngle(){return 0;},isHidden(){return false;},getLayer(){return'Base';},getZOrder(){return 1;}};
function draw(){ctx.fillStyle='#10242c';ctx.fillRect(0,0,320,240);ctx.fillStyle='#ff5577';ctx.fillRect(px,py,28,28);}
window.addEventListener('keydown',ev=>{if(ev['key']==='ArrowRight'){px+=35;draw();}});
const sc={getName(){return'World1';},_instances:{items:{Hero:[obj]}},getTimeManager(){return{getTimeScale(){return 1;},setTimeScale(){}};}};
globalThis.__gdjsRuntimeGame={getGameResolutionWidth(){return 320;},getGameResolutionHeight(){return 240;},_sceneStack:{getCurrentScene(){return sc;}}};
draw();
</script></body></html>
HEOF
  PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
  python3 -m http.server "$PORT" --bind 127.0.0.1 --directory "$OUT/web" >/dev/null 2>&1 &
  HTTP_PID=$!
  python3 -c 'import socket,sys,time
p=int(sys.argv[1]); dl=time.monotonic()+5
while time.monotonic()<dl:
  try:
    with socket.create_connection(("127.0.0.1",p),timeout=1): break
  except OSError: pass' "$PORT"
  for spec in "phaser|--framework phaser --ui dom --language js|phaser.html" "rpgmaker|--engine rpgmaker|rpgmaker.html" "gdevelop|--engine gdevelop|gdevelop.html"; do
    IFS='|' read -r s flags pg <<< "$spec"
    # shellcheck disable=SC2086
    run_step "$BIN" --session "live-$s" $flags --json launch "http://127.0.0.1:${PORT}/${pg}"
    run_step "$BIN" --session "live-$s" --json shot --out "$OUT/${s}_b.png"
    D1="$("$BIN" --session "live-$s" --json input key ArrowRight)"
    D2="$("$BIN" --session "live-$s" --json input key ArrowRight)"
    run_step "$BIN" --session "live-$s" --json shot --out "$OUT/${s}_a.png"
    python3 -c '
import json, sys, pathlib
m = json.loads(sys.argv[1])["diff"]["moved"] + json.loads(sys.argv[2])["diff"]["moved"]
assert m and pathlib.Path(sys.argv[3]).read_bytes() != pathlib.Path(sys.argv[4]).read_bytes()
x0, x1 = m[0]["from"]["x"], m[-1]["to"]["x"]
print(f"  [PASS] {sys.argv[5]} Chrome CDP: x {x0} -> {x1} + PNG changed")
' "$D1" "$D2" "$OUT/${s}_b.png" "$OUT/${s}_a.png" "$s"
    run_step "$BIN" --session "live-$s" --json detach
  done
fi

if [[ "$RUN_GODOT" -eq 1 ]]; then
  [[ -n "$GODOT_PROJ" ]] || { echo "GODOT_TEST_PROJECT not set" >&2; exit 2; }
  echo "=== Tier 3 Live Smoke: Godot ($GODOT_PROJ) ==="
  "$BIN" doctor --project "$GODOT_PROJ" --json >/dev/null || true
  "$BIN" --engine godot launch "$GODOT_PROJ"
  wait_session_ready default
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
  wait_session_ready default
  run_step "$BIN" map
  run_step "$BIN" --json diag
  run_step "$BIN" input down w
  run_step "$BIN" input up w
  run_step "$BIN" input type "hi"
  run_optional_gamepad "$BIN" input gamepad-state --axis left_x=0.5 --button a --for-ms 40
  run_step "$BIN" --json audio status
  run_step "$BIN" detach
  APP_NAME="$(basename "$UNITY_APP" .app)"
  assert_no_stray "$APP_NAME" "Unity ($APP_NAME)"
  echo "  [PASS] Unity live smoke"
fi

if [[ "$RUN_UNREAL" -eq 1 ]]; then
  [[ -n "$UNREAL_PROJ" ]] || { echo "UNREAL_TEST_UPROJECT not set" >&2; exit 2; }
  echo "=== Tier 3 Live Smoke: Unreal ($UNREAL_PROJ) ==="
  "$BIN" doctor --project "$UNREAL_PROJ" --json >/dev/null || true
  "$BIN" --engine unreal --timeout-ms 120000 launch "$UNREAL_PROJ" -- -Windowed -ResX=1280 -ResY=720
  wait_session_ready default
  run_step "$BIN" map
  run_step "$BIN" --json diag
  run_step "$BIN" --json console "stat fps"
  run_step "$BIN" detach
  assert_no_stray "UnrealEditor|CrashReportClient" "Unreal"
  echo "  [PASS] Unreal live smoke"
fi

echo "All requested Tier 3 live checks passed."
