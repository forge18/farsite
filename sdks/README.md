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
| **Haxe** | [haxe/FarsiteGameSdk.hx](haxe/FarsiteGameSdk.hx) | Haxe 4 `sys.net.Socket` + `haxe.Json`; gated with `#if (sys && debug)` |

## Optional UI Middleware Modules
- **Dear ImGui:** [c/farsite_game_imgui.h](c/farsite_game_imgui.h) (`IMGUI_ENABLE_TEST_ENGINE` hooks — zero per-widget code)
- **RmlUi:** [c/farsite_game_rmlui.h](c/farsite_game_rmlui.h) (`Rml::Context` DOM traversal + `DispatchEvent`)

## Optional Audio Telemetry
Every binding supports attaching an optional `audio` JSON payload (`AudioSnapshot` schema: `active_sources`, `rms_db`, `peak_db`, `silent`, `clipping`, `muted`, `latency_ms`, `source`) via `set_audio` / `SetAudio` / `fg_set_audio`. If omitted, `farsite-game audio` and `audio capture` automatically fall back to zero-injection OS per-process audio loopback.
