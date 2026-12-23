# `farsite-game` Engine-Agnostic Dev SDK & Language Bindings

Zero-injection, dev-only SDK for any custom engine or non-engine game loop. Every language binding implements the same tiny line-delimited JSON-RPC contract over localhost TCP (`sdk://127.0.0.1:<port>`) and compiles out (or stays disabled) in release builds.

## Language Bindings (Engine-Agnostic)

| Language | Binding | Notes |
| :--- | :--- | :--- |
| **C** | [c/farsite_game_sdk.h](c/farsite_game_sdk.h) | Single-header, zero deps; no-ops unless `-DFARSITE_GAME_DEV` |
| **C++** | [cpp/farsite_game_sdk.hpp](cpp/farsite_game_sdk.hpp) | C++17 RAII wrapper with `std::string_view` & `std::function` callbacks |
| **C#** | [csharp/FarsiteGameSdk.cs](csharp/FarsiteGameSdk.cs) | Single-file .NET 8+ (`TcpListener` + `System.Text.Json`), zero packages |
| **Rust** | [rust/farsite-game-sdk](rust/farsite-game-sdk/src/lib.rs) | `std::net` crate, zero async/graphics deps; gate with `#[cfg(debug_assertions)]` |
| **Go** | [go/farsite_game_sdk.go](go/farsite_game_sdk.go) | Go 1.21+ stdlib (`net` + `encoding/json`), zero external modules |
| **Zig** | [zig/farsite_game_sdk.zig](zig/farsite_game_sdk.zig) | Pure `std.net` + `std.json`; gated on `builtin.mode == .Debug` |
| **Odin** | [odin/farsite_game_sdk.odin](odin/farsite_game_sdk.odin) | Pure `core:net` + `core:encoding/json`; gated with `when ODIN_DEBUG` |
| **Java** | [java/FarsiteGameSdk.java](java/FarsiteGameSdk.java) | Single-file Java 17+, zero external jars |
| **TypeScript / JS** | [ts/farsite_game_sdk.ts](ts/farsite_game_sdk.ts) | Node/Bun/Deno (`node:net`), zero dependencies |
| **Python** | [python/farsite_game_sdk.py](python/farsite_game_sdk.py) | Pure stdlib (`socket` + `json`) |
| **Ruby** | [ruby/farsite_game_sdk.rb](ruby/farsite_game_sdk.rb) | Pure stdlib (`socket` + `json`) |
| **Lua / LuaJIT** | [lua/farsite_game_sdk.lua](lua/farsite_game_sdk.lua) · [lua/farsite_game_luajit.lua](lua/farsite_game_luajit.lua) | Lua 5.1–5.5 (LuaSocket) + standalone LuaJIT 2.1 `ffi` binding |
| **GDScript** | [gdscript/farsite_game_sdk.gd](gdscript/farsite_game_sdk.gd) | Godot 4; shared SDK protocol over debug-only loopback TCP |
| **Haxe** | [haxe/FarsiteGameSdk.hx](haxe/FarsiteGameSdk.hx) | Haxe 4 `sys.net.Socket` + `haxe.Json`; gated with `#if (sys && debug)` |

## Use the GDScript SDK in Godot

Run `farsite-game sdk install /path/to/project --language gdscript` for manual integration instructions. Copy the binding to the project only after the user approves. Instantiate it from a dev script, call `start()` to listen on `127.0.0.1:9911`, call `poll()` in `_process()` even while game simulation is paused, and call `close()` on teardown. `start()` rejects release builds.

Publish entities, UI, performance, logs, and audio with the shared SDK payload shapes. Set callbacks for game-defined calls, property changes, UI actions, audio mute, raycasts, and frame capture as applicable. If no UI handler is registered, drain the action queue with `take_ui_actions()`. The game must honor `clock.paused`, `clock.time_scale`, and `consume_step()` for clock commands to affect simulation. Use small positive IDs that remain exact as JSON numbers. The binding does not replace Godot's native debugger adapter or synthesize input.

## Install the Lua SDK in Defold

From an interactive terminal, run:

```sh
farsite-game sdk install /path/to/project
```

The default dependency is `https://github.com/forge18/farsite/releases/download/vVERSION/farsite-defold-VERSION.zip`, pinned to the CLI version. For each release, package it with `sh sdks/lua/defold/package.sh /path/to/farsite-defold-VERSION.zip` and attach that ZIP to the matching GitHub release before shipping the CLI. Use `--library-url` to test a different archive before publication.

The command detects the project, shows the proposed `game.project` dependency, and waits for an explicit `y`. JSON mode and non-interactive runs only preview; `doctor` does not offer SDK installation. If no engine matches, choose a language (`--language` in non-interactive usage) for manual integration instructions.

After approving, use **Project → Fetch Libraries** in Defold. The ZIP makes the SDK and `/farsite_lua/example.script` available, but attaches and runs nothing. To enable the example, explicitly attach it as a script component in a development project. It starts a loopback listener on port 9911 only in debug builds. An agent must ask the user before adding the dependency or wiring in the script. The example accepts only `example ping`; adapt its handler to expose the game commands you want. Those calls do not synthesize native input.

## Non-Engine Frameworks vs. Language SDKs

Code-only frameworks (**SDL3**, **Raylib**, **MonoGame**, **LibGDX**, **LÖVE**, **Bevy**, **Phaser**, **SFML**, **FNA**, **Pygame**, **Cocos2d-x**, **Ren'Py**) are driven out-of-process by `farsite-game` via `--framework <fw> --ui <ui> --language <lang>`—zero injection, zero user-file edits, and full parity across all third-party language bindings. Omitting `--ui` prints the default UI module for the selected framework.

The 14 Language SDKs above are **independent of the engine or framework**: opt into the SDK matching your game's language only when you want to expose custom game-internal state (`entities`/vectors, `camera`, `register_ui`/`on_ui_action`, deterministic `clock`, `invoke`, etc.). When the attached game PID also listens on the Language SDK port (`127.0.0.1:9911` or `FARSITE_GAME_PORT`), the session automatically composes it in-session.

## Optional Audio Telemetry

Every binding supports attaching an optional `audio` JSON payload (`AudioSnapshot` schema: `active_sources`, `rms_db`, `peak_db`, `silent`, `clipping`, `muted`, `latency_ms`, `source`) via `set_audio` / `SetAudio` / `fg_set_audio`. If omitted, `farsite-game audio` and `audio capture` automatically fall back to zero-injection OS per-process audio loopback.

## SDK Conformance & Capability Matrix

All 14 language bindings share the same JSON-RPC wire contract over localhost TCP (`sdk://127.0.0.1:<port>`). Unregistered optional callbacks return `-32601` (`method not found`) so `farsite-game` cleanly falls back to Core OS providers or reports `Unsupported`.

| Language | `handshake` `pid` | `snapshot` (`camera` & `audio`) | `audio_set_muted` | `audio_capture` | `send_input` | `set_debug_draw` | `capture_buffers` (`deep_buffers`) | `invoke` / `raycast` / `capture_frame` |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **Rust** | auto | yes | yes | callback | callback | callback | callback | callback |
| **C** | auto | yes | yes | callback | callback | callback | callback | callback |
| **C++17** | auto | yes | yes | callback | callback | callback | callback | callback |
| **C#** | auto | yes | yes | callback | callback | callback | callback | callback |
| **Go** | auto | yes | yes | callback | callback | callback | callback | callback |
| **Java** | auto | yes | yes | callback | callback | callback | callback | callback |
| **TypeScript / JS** | auto | yes | yes | callback | callback | callback | callback | callback |
| **Python** | auto | yes | yes | callback | callback | callback | callback | callback |
| **Ruby** | auto | yes | yes | callback | callback | callback | callback | callback |
| **Lua** | `M.pid` (opt) | yes | yes | callback | callback | callback | callback | callback |
| **LuaJIT FFI** | auto (via C) | yes | yes | callback | callback | callback | callback | callback |
| **GDScript** | auto | yes | yes | callback | callback | callback | callback | callback |
| **Haxe** | `pid` (opt) | yes | yes | callback | callback | callback | callback | callback |
| **Odin** | auto | yes | yes | callback | callback | callback | callback | callback |
| **Zig** | auto | yes | yes | callback | callback | callback | callback | callback |
