---
name: farsite-game
description: Inspect, drive, audit, and verify live dev/PIE game runtimes (Godot 4.0+, Unreal Engine 5, Unity 2022.3+/6, GameMaker, RPG Maker MV/MZ, GDevelop 5, 12 code-only frameworks, and custom games via 14 language SDKs) purely through the `farsite-game` CLI with zero injection and zero MCP overhead.
---

# `farsite-game` — Agent-First Game Runtime CLI Skill

`farsite-game` is a standalone Rust CLI + local daemon for coding agents building games. It connects to **dev / debug / PIE builds** with **strictly zero injection** using each engine's built-in dev protocols, native accessibility trees, OS input, and `wgpu` compute filmstrip diffing.

## Core Agent Loop (Minimal Tokens)

1. **Check host permissions / engine setup or attach to a dev target** -> receives a compact dual-tree `WorldMap` (UI summary + spatial entity clusters + wiring health):
   ```bash
   farsite-game doctor --project ./my-game
   farsite-game setup --open
   farsite-game targets
   farsite-game launch ./my-game --engine godot
   farsite-game attach mock-1 --session playtest
   ```
2. **Drill & locate fail-closed refs** (`@s<scene>:t<tick>:e<id>`):
   ```bash
   farsite-game zoom ui
   farsite-game zoom frustum
   farsite-game zoom radius:10m
   farsite-game find "Play" --ui --strict
   farsite-game find "Goblin" --world --near @s1:t10:e10 --within 15
   ```
3. **Inspect, mutate state, load scenes, run console commands, or drive input & read causal diff**:
   ```bash
   farsite-game inspect @s1:t10:e10
   farsite-game set @s1:t10:e10 hp=1
   farsite-game scene load Level2
   farsite-game console "stat fps"
   farsite-game ui click @s1:t10:e1
   farsite-game input --filmstrip --watch @s1:t10:e10:pos key W --for-ms 300
   farsite-game input hold W --for-ms 500
   farsite-game input down Shift
   farsite-game input up Shift
   farsite-game input type "HeroName"
   farsite-game input move 320 180
   farsite-game input drag 100 100 300 200 --for-ms 150
   farsite-game input scroll 0 -3 --x 320 --y 180
   farsite-game input gamepad-state --axis left_x=0.8 --button a --for-ms 150
   farsite-game input record start
   farsite-game input record stop run-inputs.json
   farsite-game input replay run-inputs.json
   farsite-game clock pause
   farsite-game clock step 5
   ```
4. **Verify deterministically (zero-VLM audits + racing waits + assertions + perf + audio)**:
   ```bash
   farsite-game audit ui
   farsite-game audit wiring
   farsite-game wait --scene GameOver --ui-text "Retry" --prop @s1:t10:e10.hp<=0 --audio --error --any --timeout 5000
   farsite-game assert prop @s1:t15:e10 hp lt 100
   farsite-game assert diff-shot baseline.png --mask 0,0,120,40 --threshold 0.02
   farsite-game assert ui
   farsite-game assert wiring
   farsite-game assert fps 30
   farsite-game assert frame-time-p95 20.0
   farsite-game assert hitch-rate 5.0 --threshold-ms 33.3
   farsite-game assert mem-growth 25.0 --max-mb-per-min 10.0
   farsite-game assert pixel 100 100 "#385f61" --tolerance 8
   farsite-game audio
   farsite-game audio mute
   farsite-game audio unmute
   farsite-game audio capture --duration-ms 500 --out clip.wav
   farsite-game assert audio playing
   farsite-game assert audio silent
   farsite-game assert audio no-clipping
   farsite-game assert audio source BGM
   farsite-game assert audio band 400 500 --min-db -20
   farsite-game trace start
   farsite-game trace stop run-trace.json
   farsite-game trace inspect run-trace.json --failures
   ```
5. **Visual verification (engine buffers + `wgpu` filmstrip diffs + annotated shots + pixel/entity probes)**:
   ```bash
   farsite-game filmstrip --duration-ms 500 --frames 8 --roi 0,0,640,360 --strip-out strip.png
   farsite-game diff-shot baseline.png --mask 0,0,120,40 --out diff.png
   farsite-game diff-shot ui-baseline.png --crisp-ui --out ui-diff.png
   farsite-game shot --annotate --ref @s1:t15:e1 --out frame.png
   farsite-game probe --at 320,180
   farsite-game probe --pixel 320,180
   farsite-game probe @s1:t15:e1 @s1:t15:e2 --out strip.png
   farsite-game buffers list
   farsite-game buffers depth normals
   farsite-game debug-draw wireframe
   ```

## Batch Pipelines (`$last_ref`)

```text
find "Play" --ui --strict
ui click $last_ref
audit wiring
```

Run with `farsite-game batch --file steps.txt`. Steps fail closed on the first error.

## Agent Best Practices

- **Pass `--session <name>`** for parallel agent tasks.
- **Use `--json --fields ...`** to trim response payloads.
- **Never ignore `StaleRef`:** after any tick step, scene load, or input action, refresh refs from the causal diff or `map`/`find`.
- **Gamepad input:** works natively on Linux (`/dev/uinput`), Windows (built-in WinRT `InputInjector` when elevated, or `ViGEmClient.dll` fallback), Unreal (`Input.+key`), Unity (`InputSystem` over stock Mono SDB), SDKs, and macOS (`IOHIDUserDevice` when entitled, or `FARSITE_MACOS_GAMEPAD_SOCKET` broker).
- **Unreal Engine 5.6+ Remote Control:** enable `RemoteControl` in `.uproject` and set `bAllowAnyRemoteFunctionCall=True`, `bRestrictServerAccess=True`, `bAllowConsoleCommandRemoteExecution=True` (localhost `AllowlistedClients`) in `Config/DefaultRemoteControl.ini` (`[/Script/RemoteControlCommon.RemoteControlSettings]`).
- **Clean up sessions** with `farsite-game session close <name>` or `farsite-game daemon stop`.

## Frameworks, UI Modes & Language SDKs

- **Engines (`--engine godot|unity|unreal|gamemaker|rpgmaker|gdevelop|sdk|external|auto`)** cannot be combined with `--framework`, `--ui`, or `--language`.
- **Frameworks (`--framework sdl3|raylib|monogame|libgdx|love|bevy|phaser|sfml|fna|pygame|cocos2dx|renpy --ui <ui> --language <lang>`)** require all three flags together and run out-of-process with zero injection and zero user-file edits across all third-party bindings. Omitting `--ui` prints the default UI module for the selected framework.
- **Build first, then `launch` or `attach`:** Farsite is not a build tool. Pass an exact built binary/artifact (`./my_game`, `MyGame.app`, `./MyGame.dll`, `./game.jar`, `./game.py`, or explicit `launch <runtime> -- <args>`) or `attach pid:<pid>` / `attach window:<title>`.
- **Automatic runtime inspection:** `.NET Diagnostics IPC` activates whenever `--language csharp`, HotSpot JVM `hsperfdata` whenever `--language java`, and Go `.go.buildinfo` whenever `--language go`.
- **Language SDKs (`sdks/<lang>/`)** are independent of engines and frameworks—add the SDK matching the game's language when exposing custom game state (`entities` / vectors, `camera`, `register_ui`, deterministic `clock`, `invoke`). When the launched/attached game PID also listens on the Language SDK port (`127.0.0.1:9911` or `FARSITE_GAME_PORT`), the session automatically composes it in-session.

When a command returns `UNSUPPORTED`, read its `Fallback:` (what works immediately externally) and exact SDK install command (`farsite-game sdk install --language <lang>`).
