#!/usr/bin/env bash
# Tier 2 SDK verification: compile/syntax check all 13 farsite-game SDK bindings
# and run a shared live TCP JSON-RPC conformance suite against installed runtimes.
#
# Usage:
#   scripts/test-game-sdks.sh           # verify all installed toolchains
#   scripts/test-game-sdks.sh --strict  # fail if any of the 13 toolchains is missing
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
STRICT=0
if [[ "${1:-}" == "--strict" ]]; then
  STRICT=1
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

PASS=0
SKIP=0
FAIL=0

ok()   { echo "  [PASS] $*"; PASS=$((PASS + 1)); }
skip() {
  if [[ "$STRICT" -eq 1 ]]; then
    echo "  [FAIL] $* (missing toolchain under --strict)"
    FAIL=$((FAIL + 1))
  else
    echo "  [SKIP] $*"
    SKIP=$((SKIP + 1))
  fi
}
fail() { echo "  [FAIL] $*"; FAIL=$((FAIL + 1)); }

# Shared Python JSON-RPC conformance client invoked against each live SDK server.
cat > "$TMP/rpc_conformance.py" << 'PYEOF'
import json, socket, sys, time

port = int(sys.argv[1])
label = sys.argv[2]
expect_pid = sys.argv[3] == "1"

# Retry brief startup race using monotonic deadline (zero fixed sleep)
sock = None
deadline = time.monotonic() + 5.0
while time.monotonic() < deadline:
    try:
        sock = socket.create_connection(("127.0.0.1", port), timeout=3)
        break
    except OSError:
        continue
if sock is None:
    raise SystemExit(f"{label}: failed to connect on 127.0.0.1:{port}")

with sock:
    f = sock.makefile("r", encoding="utf-8")
    def rpc(rid, method, params=None):
        line = json.dumps({"id": rid, "method": method, "params": params or {}}) + "\n"
        sock.sendall(line.encode("utf-8"))
        resp = f.readline()
        if not resp:
            raise AssertionError(f"{label}: EOF on {method}")
        return json.loads(resp)

    h = rpc(1, "handshake")["result"]
    if expect_pid:
        assert isinstance(h.get("pid"), int) and h["pid"] > 0, f"{label}: missing pid in handshake: {h}"
    caps = h["capabilities"]
    assert caps["input"] == "sdk", f"{label}: expected input=sdk, got {caps}"
    assert caps.get("deep_buffers") is True, f"{label}: expected deep_buffers=true, got {caps}"

    snap = rpc(2, "snapshot")["result"]
    assert snap["scene"] == "ConfArena", f"{label}: unexpected scene {snap}"
    assert "camera" in snap and snap["camera"] is not None, f"{label}: missing camera in snapshot"
    assert "audio" in snap and snap["audio"] is not None, f"{label}: missing audio in snapshot"

    m = rpc(3, "audio_set_muted", {"muted": True})["result"]
    assert m["muted"] is True, f"{label}: audio_set_muted failed: {m}"

    inp = rpc(4, "send_input", {"event": {"kind": "gamepad_state", "axes": [["left_x", 0.5]], "buttons": ["a"]}})["result"]
    assert inp["ok"] is True, f"{label}: send_input failed: {inp}"

    dd = rpc(5, "set_debug_draw", {"mode": "wireframe"})["result"]
    assert dd["ok"] is True, f"{label}: set_debug_draw failed: {dd}"

    ac = rpc(6, "audio_capture", {"duration_ms": 200})["result"]
    assert ac["sample_rate"] == 48000, f"{label}: audio_capture failed: {ac}"

    buf = rpc(7, "capture_buffers", {"kinds": ["depth"]})["result"]
    assert buf["buffers"][0]["kind"] == "depth", f"{label}: capture_buffers failed: {buf}"

    unk = rpc(8, "nonexistent_method_xyz")
    assert unk["error"]["code"] == -32601, f"{label}: expected -32601, got {unk}"

print(f"conformance ok: {label}")
PYEOF

pick_port() {
  python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'
}

echo "=== Part A: Compile & syntax checks across all 14 SDKs ==="

# 1. C (DEV=1 & DEV=0)
if command -v cc >/dev/null 2>&1; then
  cat > "$TMP/c_dev.c" << 'EOF'
#define FARSITE_GAME_DEV 1
#define FARSITE_GAME_SDK_IMPLEMENTATION 1
#include "farsite_game_sdk.h"
int main(void) { return 0; }
EOF
  cat > "$TMP/c_nodev.c" << 'EOF'
#include "farsite_game_sdk.h"
int main(void) { fg_set_media_callbacks(0, 0, 0, 0); return 0; }
EOF
  if cc -Wall -Wextra -Werror -Wno-unused-function -I "$ROOT/sdks/c" "$TMP/c_dev.c" -o "$TMP/c_dev" \
    && cc -Wall -Wextra -Werror -Wno-unused-function -I "$ROOT/sdks/c" "$TMP/c_nodev.c" -o "$TMP/c_nodev"; then
    ok "C (DEV=1 and DEV=0 no-op)"
  else fail "C compile"; fi
else skip "C (cc not installed)"; fi

# 2. C++17
if command -v c++ >/dev/null 2>&1; then
  cat > "$TMP/cpp_dev.cpp" << 'EOF'
#define FARSITE_GAME_DEV 1
#define FARSITE_GAME_SDK_IMPLEMENTATION 1
#include "farsite_game_sdk.hpp"
int main() { return 0; }
EOF
  if c++ -std=c++17 -Wall -Wextra -Werror -Wno-unused-function -I "$ROOT/sdks/cpp" -I "$ROOT/sdks/c" "$TMP/cpp_dev.cpp" -o "$TMP/cpp_dev"; then
    ok "C++17 (DEV=1)"
  else fail "C++17 compile"; fi
else skip "C++17 (c++ not installed)"; fi

# 3. Rust SDK (unit/E2E conformance)
if command -v cargo >/dev/null 2>&1; then
  if cargo test --manifest-path "$ROOT/Cargo.toml" -p farsite-game-cli --test sdk_trace_parity_e2e --quiet; then
    ok "Rust SDK (compile + E2E conformance)"
  else fail "Rust SDK"; fi
else skip "Rust (cargo not installed)"; fi

# 4. Python
if command -v python3 >/dev/null 2>&1; then
  if python3 -m py_compile "$ROOT/sdks/python/farsite_game_sdk.py"; then ok "Python syntax"; else fail "Python syntax"; fi
else skip "Python"; fi

# 5. Ruby
if command -v ruby >/dev/null 2>&1; then
  if ruby -c "$ROOT/sdks/ruby/farsite_game_sdk.rb" >/dev/null; then ok "Ruby syntax"; else fail "Ruby syntax"; fi
else skip "Ruby"; fi

# 6. Go
if command -v go >/dev/null 2>&1; then
  if (cd "$ROOT/sdks/go" && go vet ./...); then ok "Go vet"; else fail "Go vet"; fi
else skip "Go"; fi

# 7. Java
if command -v javac >/dev/null 2>&1; then
  if javac -d "$TMP" "$ROOT/sdks/java/FarsiteGameSdk.java"; then ok "Java compile"; else fail "Java compile"; fi
else skip "Java"; fi

# 8. TypeScript / Node
if command -v node >/dev/null 2>&1; then
  if node --check "$ROOT/sdks/ts/farsite_game_sdk.ts" >/dev/null 2>&1; then ok "TypeScript/Node syntax"; else fail "TypeScript/Node syntax"; fi
else skip "TypeScript/Node"; fi

# 9. Lua & LuaJIT
if command -v luac >/dev/null 2>&1; then
  if luac -p "$ROOT/sdks/lua/farsite_game_sdk.lua"; then ok "Lua syntax"; else fail "Lua syntax"; fi
else skip "Lua (luac)"; fi
if command -v luajit >/dev/null 2>&1; then
  if luajit -bl "$ROOT/sdks/lua/farsite_game_luajit.lua" >/dev/null; then ok "LuaJIT FFI syntax"; else fail "LuaJIT FFI syntax"; fi
else skip "LuaJIT"; fi

# 10. C# (.NET)
if command -v dotnet >/dev/null 2>&1; then
  mkdir -p "$TMP/cs"
  cp "$ROOT/sdks/csharp/FarsiteGameSdk.cs" "$TMP/cs/"
  cat > "$TMP/cs/Verify.csproj" << 'EOF'
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Library</OutputType>
    <TargetFramework>net8.0</TargetFramework>
    <DefineConstants>FARSITE_GAME_DEV</DefineConstants>
    <Nullable>enable</Nullable>
  </PropertyGroup>
</Project>
EOF
  if dotnet build "$TMP/cs/Verify.csproj" -nologo -v q >/dev/null; then ok "C# compile (nullable-enabled)"; else fail "C# compile"; fi
else skip "C# (dotnet)"; fi

# 11. Zig
if command -v zig >/dev/null 2>&1; then
  if zig ast-check "$ROOT/sdks/zig/farsite_game_sdk.zig"; then ok "Zig ast-check"; else fail "Zig ast-check"; fi
else skip "Zig"; fi

# 12. Odin
if command -v odin >/dev/null 2>&1; then
  if odin check "$ROOT/sdks/odin" -no-entry-point >/dev/null; then ok "Odin check"; else fail "Odin check"; fi
else skip "Odin"; fi

# 13. Haxe
if command -v haxe >/dev/null 2>&1; then
  if haxe -cp "$ROOT/sdks/haxe" --no-output -D FARSITE_GAME_DEV FarsiteGameSdk; then ok "Haxe compile"; else fail "Haxe compile"; fi
else skip "Haxe"; fi

# 14. GDScript (Godot 4)
GODOT_CLI=""
if [[ -n "${GODOT_BIN:-}" && -x "${GODOT_BIN:-}" ]]; then
  GODOT_CLI="$GODOT_BIN"
elif command -v godot >/dev/null 2>&1; then
  GODOT_CLI="$(command -v godot)"
elif [[ -x "/Applications/Godot_mono.app/Contents/MacOS/Godot" ]]; then
  GODOT_CLI="/Applications/Godot_mono.app/Contents/MacOS/Godot"
elif [[ -x "/Applications/Godot.app/Contents/MacOS/Godot" ]]; then
  GODOT_CLI="/Applications/Godot.app/Contents/MacOS/Godot"
fi
if [[ -n "$GODOT_CLI" ]]; then
  if "$GODOT_CLI" --headless --check-only --script "$ROOT/sdks/gdscript/farsite_game_sdk.gd" >/dev/null 2>&1; then
    ok "GDScript syntax (Godot headless)"
  else fail "GDScript syntax"; fi
else skip "GDScript (Godot)"; fi

# 15. Defold Lua library ZIP packaging
if command -v zip >/dev/null 2>&1 && command -v unzip >/dev/null 2>&1; then
  if sh "$ROOT/sdks/lua/defold/package.sh" "$TMP/farsite-defold-test.zip" \
    && ZIP_LIST="$(unzip -l "$TMP/farsite-defold-test.zip")" \
    && grep -Fq "farsite-defold/game.project" <<<"$ZIP_LIST" \
    && grep -Fq "farsite-defold/farsite_lua/farsite_game_sdk.lua" <<<"$ZIP_LIST" \
    && grep -Fq "farsite-defold/farsite_lua/example.script" <<<"$ZIP_LIST"; then
    ok "Defold Lua library ZIP packaging"
  else fail "Defold Lua library ZIP packaging"; fi
else skip "Defold ZIP packaging (zip/unzip)"; fi

echo ""
echo "=== Part B: Live TCP JSON-RPC runtime conformance across installed runtimes ==="

# Python live conformance
if command -v python3 >/dev/null 2>&1; then
  P="$(pick_port)"
  python3 - "$ROOT/sdks/python" "$P" << 'PYEOF' &
import signal, sys
sys.path.insert(0, sys.argv[1])
from farsite_game_sdk import FarsiteGameSdk
sdk = FarsiteGameSdk(title="ConfPy", port=int(sys.argv[2]))
sdk.begin_frame("ConfArena", 1, 0.016)
sdk.set_camera({"name":"Cam","transform":{"position":{"x":0,"y":0,"z":0},"rotation":{"x":0,"y":0,"z":0,"w":1},"scale":{"x":1,"y":1,"z":1}},"fov_deg":60,"orthographic":False,"viewport":[1280,720]})
sdk.set_audio({"active_sources":[],"silent":True,"clipping":False,"muted":False,"source":"sdk"})
sdk.on_send_input = lambda ev: None
sdk.on_set_debug_draw = lambda mode: None
sdk.on_audio_capture = lambda dur: {"sample_rate":48000,"channels":1,"samples":[],"wav_bytes":[],"snapshot":{"active_sources":[],"silent":True,"clipping":False,"muted":False,"source":"sdk"}}
sdk.on_capture_buffers = lambda kinds: {"buffers":[{"kind":kinds[0],"frame":{"transport":"file_path","path":"depth.png","width":8,"height":8}}]}
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
try:
    signal.pause()
finally:
    sdk.close()
PYEOF
  SRV=$!
  if python3 "$TMP/rpc_conformance.py" "$P" "Python" 1 >/dev/null; then ok "Python live RPC conformance"; else fail "Python live RPC conformance"; fi
  kill "$SRV" 2>/dev/null || true; wait "$SRV" 2>/dev/null || true
fi

# Ruby live conformance
if command -v ruby >/dev/null 2>&1 && command -v python3 >/dev/null 2>&1; then
  P="$(pick_port)"
  ruby -I "$ROOT/sdks/ruby" -rfarsite_game_sdk -e '
sdk = FarsiteGame::Sdk.new(title: "ConfRb", port: ARGV[0].to_i)
sdk.begin_frame("ConfArena", 1, 0.016)
sdk.set_camera({ name: "Cam", transform: { position: { x: 0, y: 0, z: 0 }, rotation: { x: 0, y: 0, z: 0, w: 1 }, scale: { x: 1, y: 1, z: 1 } }, fov_deg: 60, orthographic: false, viewport: [1280, 720] })
sdk.set_audio({ active_sources: [], silent: true, clipping: false, muted: false, source: "sdk" })
sdk.on_send_input = ->(_ev) {}
sdk.on_set_debug_draw = ->(_m) {}
sdk.on_audio_capture = ->(_d) { { sample_rate: 48000, channels: 1, samples: [], wav_bytes: [], snapshot: { active_sources: [], silent: true, clipping: false, muted: false, source: "sdk" } } }
sdk.on_capture_buffers = ->(k) { { buffers: [{ kind: k[0], frame: { transport: "file_path", path: "depth.png", width: 8, height: 8 } }] } }
r, w = IO.pipe
Signal.trap("TERM") { w.close rescue nil }
r.read rescue nil
sdk.close
' "$P" &
  SRV=$!
  if python3 "$TMP/rpc_conformance.py" "$P" "Ruby" 1 >/dev/null; then ok "Ruby live RPC conformance"; else fail "Ruby live RPC conformance"; fi
  kill "$SRV" 2>/dev/null || true; wait "$SRV" 2>/dev/null || true
fi

# C live conformance
if command -v cc >/dev/null 2>&1 && command -v python3 >/dev/null 2>&1; then
  cat > "$TMP/c_srv.c" << 'EOF'
#define FARSITE_GAME_DEV 1
#define FARSITE_GAME_SDK_IMPLEMENTATION 1
#include "farsite_game_sdk.h"
#include <stdlib.h>
#include <unistd.h>
static void on_in(const char* ev, void* ud) { (void)ev; (void)ud; }
static bool on_ac(uint64_t dur, char* out, size_t cap, void* ud) {
    (void)dur; (void)ud;
    snprintf(out, cap, "{\"sample_rate\":48000,\"channels\":1,\"samples\":[],\"wav_bytes\":[],\"snapshot\":{\"active_sources\":[],\"silent\":true,\"clipping\":false,\"muted\":false,\"source\":\"sdk\"}}");
    return true;
}
static void on_dd(const char* mode, void* ud) { (void)mode; (void)ud; }
static bool on_buf(const char* kinds, char* out, size_t cap, void* ud) {
    (void)kinds; (void)ud;
    snprintf(out, cap, "{\"buffers\":[{\"kind\":\"depth\",\"frame\":{\"transport\":\"file_path\",\"path\":\"depth.png\",\"width\":8,\"height\":8}}]}");
    return true;
}
#include <sched.h>
#include <signal.h>
static volatile sig_atomic_t fg_stop = 0;
static void on_term(int sig) { (void)sig; fg_stop = 1; }
int main(int argc, char** argv) {
    uint16_t port = (uint16_t)atoi(argv[1]);
    signal(SIGTERM, on_term);
    if (!fg_init(port, "ConfC")) return 1;
    fg_set_scene("ConfArena");
    fg_set_camera("{\"name\":\"Cam\",\"transform\":{\"position\":{\"x\":0,\"y\":0,\"z\":0},\"rotation\":{\"x\":0,\"y\":0,\"z\":0,\"w\":1},\"scale\":{\"x\":1,\"y\":1,\"z\":1}},\"fov_deg\":60,\"orthographic\":false,\"viewport\":[1280,720]}");
    fg_set_audio("{\"active_sources\":[],\"silent\":true,\"clipping\":false,\"muted\":false,\"source\":\"sdk\"}");
    fg_set_input_callback(on_in, NULL);
    fg_set_media_callbacks(on_ac, on_dd, on_buf, NULL);
    while (!fg_stop) { fg_poll(); sched_yield(); }
    fg_shutdown();
    return 0;
}
EOF
  cc -O2 -I "$ROOT/sdks/c" "$TMP/c_srv.c" -o "$TMP/c_srv"
  P="$(pick_port)"
  "$TMP/c_srv" "$P" &
  SRV=$!
  if python3 "$TMP/rpc_conformance.py" "$P" "C" 1 >/dev/null; then ok "C live RPC conformance"; else fail "C live RPC conformance"; fi
  kill "$SRV" 2>/dev/null || true; wait "$SRV" 2>/dev/null || true
fi

# Go live conformance
if command -v go >/dev/null 2>&1 && command -v python3 >/dev/null 2>&1; then
  mkdir -p "$TMP/gosrv"
  cp "$ROOT/sdks/go/farsite_game_sdk.go" "$TMP/gosrv/"
  cat > "$TMP/gosrv/go.mod" << 'EOF'
module confgo
go 1.21
EOF
  cat > "$TMP/gosrv/main.go" << 'EOF'
package main
import (
	"os"
	"os/signal"
	"strconv"
	"syscall"
	fg "confgo/sdk"
)
func main() {
	p, _ := strconv.Atoi(os.Args[1])
	s, err := fg.Start("ConfGo", p)
	if err != nil { panic(err) }
	defer s.Close()
	s.BeginFrame("ConfArena", 1, 0.016)
	s.SetCamera(map[string]any{"name":"Cam","transform":map[string]any{"position":map[string]any{"x":0,"y":0,"z":0},"rotation":map[string]any{"x":0,"y":0,"z":0,"w":1},"scale":map[string]any{"x":1,"y":1,"z":1}},"fov_deg":60,"orthographic":false,"viewport":[]int{1280,720}})
	s.SetAudio(map[string]any{"active_sources":[]any{},"silent":true,"clipping":false,"muted":false,"source":"sdk"})
	s.OnSendInput(func(ev map[string]any) {})
	s.OnSetDebugDraw(func(mode string) {})
	s.OnAudioCapture(func(dur uint64) map[string]any {
		return map[string]any{"sample_rate":48000,"channels":1,"samples":[]float32{},"wav_bytes":[]byte{},"snapshot":map[string]any{"active_sources":[]any{},"silent":true,"clipping":false,"muted":false,"source":"sdk"}}
	})
	s.OnCaptureBuffers(func(kinds []string) map[string]any {
		return map[string]any{"buffers":[]map[string]any{{"kind":kinds[0],"frame":map[string]any{"transport":"file_path","path":"depth.png","width":8,"height":8}}}}
	})
	ch := make(chan os.Signal, 1)
	signal.Notify(ch, syscall.SIGTERM, syscall.SIGINT)
	<-ch
}
EOF
  mkdir -p "$TMP/gosrv/sdk"
  mv "$TMP/gosrv/farsite_game_sdk.go" "$TMP/gosrv/sdk/"
  (cd "$TMP/gosrv" && go build -o "$TMP/go_srv" .)
  P="$(pick_port)"
  "$TMP/go_srv" "$P" &
  SRV=$!
  if python3 "$TMP/rpc_conformance.py" "$P" "Go" 1 >/dev/null; then ok "Go live RPC conformance"; else fail "Go live RPC conformance"; fi
  kill "$SRV" 2>/dev/null || true; wait "$SRV" 2>/dev/null || true
fi

# Java live conformance
if command -v javac >/dev/null 2>&1 && command -v java >/dev/null 2>&1 && command -v python3 >/dev/null 2>&1; then
  cat > "$TMP/ConfJava.java" << 'EOF'
public class ConfJava {
    public static void main(String[] args) throws Exception {
        int port = Integer.parseInt(args[0]);
        try (FarsiteGameSdk sdk = new FarsiteGameSdk("ConfJava", port)) {
            sdk.beginFrame("ConfArena", 1, 0.016);
            sdk.setCamera("{\"name\":\"Cam\",\"transform\":{\"position\":{\"x\":0,\"y\":0,\"z\":0},\"rotation\":{\"x\":0,\"y\":0,\"z\":0,\"w\":1},\"scale\":{\"x\":1,\"y\":1,\"z\":1}},\"fov_deg\":60,\"orthographic\":false,\"viewport\":[1280,720]}");
            sdk.setAudio("{\"active_sources\":[],\"silent\":true,\"clipping\":false,\"muted\":false,\"source\":\"sdk\"}");
            sdk.setSendInputListener(ev -> {});
            sdk.setSetDebugDrawListener(mode -> {});
            sdk.setAudioCaptureListener(dur -> "{\"sample_rate\":48000,\"channels\":1,\"samples\":[],\"wav_bytes\":[],\"snapshot\":{\"active_sources\":[],\"silent\":true,\"clipping\":false,\"muted\":false,\"source\":\"sdk\"}}");
            sdk.setCaptureBuffersListener(kinds -> "{\"buffers\":[{\"kind\":\"depth\",\"frame\":{\"transport\":\"file_path\",\"path\":\"depth.png\",\"width\":8,\"height\":8}}]}");
            new java.util.concurrent.CountDownLatch(1).await();
        }
    }
}
EOF
  javac -cp "$TMP" -d "$TMP" "$TMP/ConfJava.java"
  P="$(pick_port)"
  java -cp "$TMP" ConfJava "$P" &
  SRV=$!
  if python3 "$TMP/rpc_conformance.py" "$P" "Java" 1 >/dev/null; then ok "Java live RPC conformance"; else fail "Java live RPC conformance"; fi
  kill "$SRV" 2>/dev/null || true; wait "$SRV" 2>/dev/null || true
fi

# Node/TS live conformance (Node 22+ native strip-types)
if command -v node >/dev/null 2>&1 && command -v python3 >/dev/null 2>&1; then
  P="$(pick_port)"
  cat > "$TMP/conf_ts.mts" << EOF
import { FarsiteGameSdk } from "${ROOT}/sdks/ts/farsite_game_sdk.ts";
const sdk = new FarsiteGameSdk("ConfTs", Number(process.argv[2]));
await sdk.ready();
sdk.beginFrame("ConfArena", 1, 0.016);
sdk.setCamera({ name: "Cam", transform: { position: { x: 0, y: 0, z: 0 }, rotation: { x: 0, y: 0, z: 0, w: 1 }, scale: { x: 1, y: 1, z: 1 } }, fov_deg: 60, orthographic: false, viewport: [1280, 720] });
sdk.setAudio({ active_sources: [], silent: true, clipping: false, muted: false, source: "sdk" });
sdk.onSendInput(() => {});
sdk.onSetDebugDraw(() => {});
sdk.onAudioCapture(() => ({ sample_rate: 48000, channels: 1, samples: [], wav_bytes: [], snapshot: { active_sources: [], silent: true, clipping: false, muted: false, source: "sdk" } }));
sdk.onCaptureBuffers((kinds) => ({ buffers: [{ kind: kinds[0], frame: { transport: "file_path", path: "/tmp/x.png", width: 8, height: 8 } }] }));
setTimeout(() => sdk.close(), 5000);
EOF
  node "$TMP/conf_ts.mts" "$P" &
  SRV=$!
  if python3 "$TMP/rpc_conformance.py" "$P" "TypeScript/Node" 1 >/dev/null; then ok "TypeScript/Node live RPC conformance"; else fail "TypeScript/Node live RPC conformance"; fi
  kill "$SRV" 2>/dev/null || true; wait "$SRV" 2>/dev/null || true
fi

echo ""
echo "Summary: passed=$PASS skipped=$SKIP failed=$FAIL"
[[ "$FAIL" -eq 0 ]]
