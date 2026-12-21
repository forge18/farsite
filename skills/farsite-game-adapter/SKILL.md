---
name: farsite-game-adapter
description: >-
  Build a new zero-injection game engine adapter for `farsite-game`, either
  as an out-of-process JSON-RPC plugin under `sdks/plugins/` or as an in-process Rust
  crate under `crates/farsite-game-<engine>/` implementing `EngineAdapter`.
---

# Creating a `farsite-game` Engine Adapter

## Hard Invariants (Non-Negotiable)

1. **Strictly zero injection.** Never inject autoloads, helper scripts, DLLs/dylibs,
   shader overrides, or modified scene files into the user's game project. Only speak the
   engine's built-in dev/debug/remote protocol (e.g., BRP, remote debugger, HTTP/WebSocket
   dev server, SDB) or delegate to Core OS providers.
2. **No MCP servers.** All control runs over the `farsite-game` daemon/CLI and
   engine-native sockets/stdio.
3. **Honest capabilities.** Never advertise `engine_native` in `CapabilitySet` for an
   operation you stub or fake. Return `AdapterDispatch::UseCoreDefault` to delegate to Core
   (OS input, OS Accessibility UI, OS compositor capture, OS per-process audio loopback,
   wall-clock, process telemetry) or `AdapterDispatch::Unsupported(reason)` when neither
   engine nor Core can perform it.
4. **Clean process & state lifecycle.**
   - Resolve and return the target game's OS `pid` in `TargetInfo` (use
     `farsite_game_platform::resolve_localhost_peer_pid(port)` when the protocol does not
     report PID). Core's OS capture, audio loopback, and OS input depend on `pid`.
   - On `launch()` timeout/error and on `detach()`, always kill **and** `wait()` any
     spawned child process, and clear cached scene/camera/perf/clock state.
5. **Cross-OS Rust hygiene.** In-process crates must pass `cargo test` and `cargo clippy
   --all-targets -- -D warnings` on macOS, Linux, and Windows (Rust 1.100+: use
   `.as_chunks::<N>().0`, never `.chunks_exact(N)` with a const).
6. **Monorepo isolation.** Never modify `farsite-core` or web crates.

### Input & Audio Parity (Required Evaluation)

Every adapter must explicitly evaluate input and audio. Identify which operations the
unmodified engine exposes through its native development protocols, then verify the
chosen path on a real debug build.

1. **Input:** Check keyboard, mouse, and gamepad before choosing a provider. If native
   input is available, advertise `engine_native` and implement `send_input` for the
   `InputEvent` variants the engine can deliver faithfully. Evaluate every variant below,
   including down/up and mouse movement without a button. Do not substitute an
   approximate gesture or return success for an unsupported event. Use `core_default`
   for the input area only when no zero-injection native input channel is available.
2. **Audio:** Look for source and bus inspection, meters, mute, and PCM independently.
   Report real engine data in `snapshot.audio` (`active_sources`, `rms_db`, `peak_db`,
   `silent`, `clipping`, `muted`, `latency_ms`, and `source`) when available.
   Implement native `audio_set_muted` and `audio_capture` where the protocol supports
   them. Native meters do not establish PCM capture support. If no native audio snapshot
   is available, omit `snapshot.audio` so Core can try per-process loopback. Return
   JSON-RPC `-32601` for unimplemented audio methods: the bridge delegates missing
   `audio_capture` to Core, but reports missing `audio_set_muted` as unsupported.
3. **Game identity and missing telemetry:** Return an explicit game OS `pid` in
   `handshake` when known. Otherwise use a separate localhost `game_endpoint` in
   the handshake or manifest on bridges that support PID lookup. Never supply the
   plugin process PID or its JSON-RPC address as the game target. OS input and
   per-process audio loopback need a resolved game PID. On macOS those fallbacks also
   require Accessibility and Screen & System Audio Recording permission, respectively.
   Omit or send `null` for unavailable `clock` and `perf` samples. Zero is a real
   measurement, not a missing-value marker.

---

## Choose Your Adapter Track

| Track | Where it lives | Best for | Wiring needed |
| --- | --- | --- | --- |
| **A. Out-of-process JSON-RPC Plugin** | `sdks/plugins/<engine>_plugin.{py,rs,go,ts,...}` + optional `<engine>.manifest.json` | Fastest path; zero Rust workspace conflicts; any language | **None** — works immediately via `farsite-game --engine external attach plugin://stdio://...` or `plugin://<manifest.json>` |
| **B. In-process Rust Crate** | `crates/farsite-game-<engine>/` | First-class built-in adapter with binary protocols or zero-copy Rust codecs | Wire into `Cargo.toml`, `farsite-game-proto` (`GameEngineKind`), `farsite-game-daemon/src/registry.rs`, `farsite-game-cli/src/commands.rs`, and `setup.rs` |

Reference implementations:

- Plugin example: `sdks/plugins/bevy_brp_plugin.py`
- JSON-RPC bridge host: `crates/farsite-game-adapter/src/json_rpc_adapter.rs`
- Rust trait contract: `crates/farsite-game-adapter/src/lib.rs`
- Built-in Rust adapters: `crates/farsite-game-{godot,unity,unreal}/`

---

## Track A: Out-of-Process JSON-RPC 2.0 Plugin

`ExternalPluginAdapter` speaks newline-delimited JSON-RPC 2.0 over **stdin/stdout**
(`stdio://...` or manifest) or **TCP** (`127.0.0.1:<port>`).

- Never print logs to `stdout` — write diagnostics to `stderr` only (inherited by the
  daemon).
- Return JSON-RPC error code `-32601` (`"method not found"`) for unimplemented methods.
  Check `JsonRpcEngineAdapter` for each method's dispatch behavior; `-32601` does not
  universally mean Core fallback.

### Optional Manifest (`<engine>.manifest.json`)

```json
{
  "name": "my-engine-plugin",
  "engine": "my_engine",
  "command": "python3",
  "args": ["sdks/plugins/my_engine_plugin.py", "--url", "http://127.0.0.1:15702"],
  "game_endpoint": "http://127.0.0.1:15702",
  "capabilities": {
    "lifecycle": "engine_native",
    "scene": "engine_native",
    "ui": "core_default",
    "input": "engine_native",
    "renderer": "core_default",
    "clock": "core_default",
    "telemetry": "core_default",
    "deep_buffers": false,
    "invoke": false,
    "single_step": false
  }
}
```

### Wire Methods

**Required:**

- `handshake` (`params: {}`) ->

  ```json
  {
    "title": "My Engine Game",
    "pid": 12345,
    "capabilities": {
      "lifecycle": "engine_native",
      "scene": "engine_native",
      "ui": "core_default",
      "input": "engine_native",
      "renderer": "core_default",
      "clock": "engine_native",
      "telemetry": "engine_native",
      "deep_buffers": false,
      "invoke": false,
      "single_step": false
    }
  }
  ```

- `snapshot` (`params: {}`) ->

  ```json
  {
    "scene": "MainLevel",
    "clock": { "tick": 42, "sim_time_secs": 0.7, "paused": false, "time_scale": 1.0 },
    "camera": {
      "name": "MainCamera",
      "transform": {
        "position": { "x": 0, "y": 2, "z": -5 },
        "rotation": { "x": 0, "y": 0, "z": 0, "w": 1 },
        "scale": { "x": 1, "y": 1, "z": 1 }
      },
      "fov_deg": 60.0,
      "orthographic": false,
      "viewport": [1280, 720]
    },
    "entities": [
      {
        "id": 101,
        "parent_id": null,
        "name": "Player",
        "kind": "Character",
        "path": "/World/Player",
        "tags": ["player"],
        "components": ["Transform", "Health"],
        "active": true,
        "transform": {
          "position": { "x": 1, "y": 0, "z": 2 },
          "rotation": { "x": 0, "y": 0, "z": 0, "w": 1 },
          "scale": { "x": 1, "y": 1, "z": 1 }
        },
        "screen_rect": null,
        "in_frustum": true,
        "distance_to_camera": 7.2,
        "properties": { "hp": 100 }
      }
    ],
    "ui": [],
    "perf": { "fps": 60.0, "frame_time_ms": 16.6, "draw_calls": 40, "memory_mb": 128.0, "vram_mb": 64.0 },
    "audio": { "active_sources": [], "silent": true, "clipping": false, "muted": false, "source": "my_engine" },
    "logs": [{ "level": "info", "message": "booted" }]
  }
  ```

  *(Omit optional keys you don't provide; set `"id": 0` if you want
  `JsonRpcEngineAdapter` to hash `"path"` via `EntityIdTable`.)*

**Capability-dependent methods (input and audio require the evaluation above):**

- `get_props` (`{ "id": u64 }`) -> `{ "<key>": <json>, ... }`
- `set_prop` (`{ "id": u64, "key": string, "value": any }`) -> `{}`
- `invoke` (`{ "target": string, "method": string, "args": [...] }`) -> `<json>`
- `raycast` (`{ "x": f32, "y": f32 }`) -> `[{ "entity_id": u64, "name": string, "distance": f32 | null }]`
- `ui_action` (`{ "id": u64, "op": "click" | "focus" | { "set_value": { "value": string } } }`) -> `{}`
  *(only called when `capabilities.ui != "core_default"`)*
- `send_input` (`{ "event": InputEvent }`) -> `{}` *(only called when
  `capabilities.input != "core_default"`)*
  - `InputEvent` variants (internally tagged `"kind"` in `snake_case`): `key_press`,
    `key_down`, `key_up`, `text_type`, `key_chord`, `mouse_click`, `mouse_move`,
    `mouse_drag`, `mouse_scroll`, `mouse_delta`, `gamepad_axis`, `gamepad_button` (see
    `crates/farsite-game-proto/src/ops.rs`).
- `capture_frame` (`{}`) -> `PluginFramePayload` *(only called when
  `capabilities.renderer != "core_default"`)*:
  - `{ "transport": "file_path", "path": "/tmp/shot.png", "width": 1280, "height": 720 }`
  - `{ "transport": "shared_memory", "name": "/path/to/raw.rgba", "width": 1280, "height": 720, "byte_len": 3686400 }`
- `capture_buffers` (`{ "kinds": ["color", "depth", ...] }`) -> `{ "buffers": [{ "kind": "depth", "frame": <PluginFramePayload> }] }`
  *(requires `capabilities.deep_buffers: true`)*
- `set_debug_draw` (`{ "mode": "normal" | "wireframe" | "overdraw" | "lighting" | "unshaded" }`) -> `{}`
- `clock_op` (`{ "op": ... }`) -> `ClockState`
- `audio_set_muted` (`{ "muted": bool }`) -> `{}`
- `audio_capture` (`{ "duration_ms": u64 }`) -> `AudioCapture`
- `scene_load` (`{ "path": string }`) -> `{}`
- `console` (`{ "command": string }`) -> `<json>`

---

## Track B: In-Process Rust Crate (`crates/farsite-game-<engine>/`)

### Crate Structure

```text
crates/farsite-game-<engine>/
  Cargo.toml        # deps: farsite-game-adapter, farsite-game-proto,
                    # farsite-game-platform, tokio, serde_json
  src/
    lib.rs          # re-exports <Engine>Adapter, dialect, version
    dialect.rs      # ordered version deltas (<Engine>Version + <Engine>Dialect::for_version)
    client.rs       # wire transport with timeouts, cancel-safe buffered reads, and framing tests
    adapter.rs      # impl EngineAdapter for <Engine>Adapter
```

### The 7-Area `EngineAdapter` Contract (`crates/farsite-game-adapter/src/lib.rs`)

Own the connection client, child process handle, resolved dialect, `EntityIdTable`,
`LogRingBuffer`, and cached snapshot state on the adapter struct.

1. **Lifecycle (required):** `engine_kind`, `capabilities`, `targets`, `launch`,
   `attach`, `detach`, and `sync_snapshot` (called once per command to batch-refresh scene,
   camera, clock, perf, logs).
2. **Scene & State:** `scene_name` (increment `scene_epoch` on scene change),
   `scene_tree`, `find_entities` (default delegates to Core semantic search), `camera`,
   `raycast`, `get_props`, `set_prop`, `watch_props`, `invoke`, `scene_load`,
   `console_command`.
3. **UI (defaults to Core Accessibility):** `ui_tree`, `ui_action`.
4. **Input (defaults to Core OS Input):** `send_input` — handle all `InputEvent`
   variants natively or return `AdapterDispatch::UseCoreDefault` for unsupported ones.
5. **Renderer (defaults to Core Compositor):** `capture_frame`, `capture_buffers`,
   `set_debug_draw`.
6. **Clock (defaults to wall-clock):** `clock_state`, `clock_op`.
7. **Telemetry (defaults to Core process stats/loopback):** `drain_logs`,
   `perf_metrics`, `audio_snapshot`, `audio_capture`, `audio_set_muted`.

### Shared Helpers You Should Reuse

- `EntityIdTable` (`farsite-game-adapter`): deterministic FNV-1a `String <-> u64` ID
  mapping when the engine addresses objects by path/UUID.
- `LogRingBuffer` (`farsite-game-adapter`): bounded monotonic log buffer
  (`drain_since`).
- `farsite_game_platform::resolve_localhost_peer_pid(port)`: cross-OS PID lookup for
  local TCP endpoints.
- `farsite_core::image_ops::decode_image_to_frame`: PNG/JPEG/WebP -> RGBA frame
  decoding.
- `farsite_game_proto::encode_wav_pcm16` & `AudioSnapshot::from_pcm_f32`: WAV encoding
  and dBFS/clipping metering.

### Wiring Checklist (Only When Ready to Register a Built-In Rust Adapter)

1. Add crate to workspace `Cargo.toml` (`members` + `[workspace.dependencies]`).
2. Add variant to `GameEngineKind` in `crates/farsite-game-proto/src/snapshot.rs` (and
   `CliEngine` in `crates/farsite-game-cli/src/commands.rs`).
3. Register factory + path/target inference in
   `crates/farsite-game-daemon/src/registry.rs` and `crates/farsite-game-cli/src/lib.rs`.
4. Add project/binary detection in `crates/farsite-game-cli/src/setup.rs` (`doctor` /
   `setup`).

---

## Verification Checklist Before Finishing

1. **Unit tests:** Wire codec roundtrips, version dialect deltas, error/timeout cleanup,
   keymap/input encoding, and honest `capabilities()`.
2. **Mock E2E test:** Spin up a local mock protocol peer (see
   `crates/farsite-game-cli/tests/{godot,unity,unreal}_e2e.rs`) and run `attach -> map ->
   find -> inspect -> set -> input -> assert -> detach` through `GameDaemonServer` +
   `farsite-game` CLI.
3. **Live engine smoke test:** Test against a real dev build of the target engine;
   verify screenshots, input, telemetry, and `detach`.
4. **Process & lint checks:**
   - Verify zero stray engine processes remain after `detach`.
   - `cargo test -p farsite-game-<engine>` (or plugin test suite)
   - `cargo clippy -p farsite-game-<engine> --all-targets -- -D warnings`
