# Defold adapter for `farsite-game`

This Rust stdio plugin launches or attaches to a native Defold debug build. The plugin connects to the built-in [engine service](https://defold.com/manuals/engine-service/) over IPv4 loopback. That does not restrict the engine's listener. Stock scene inspection requires no project changes, debugger hooks, or engine extensions.

From the repository root:

```sh
cargo build --locked -p farsite-game-cli
cargo build --locked --manifest-path sdks/plugins/defold/Cargo.toml
farsite-game --engine external --session defold attach "plugin://stdio://sdks/plugins/defold/target/debug/farsite-game-defold-plugin <port> <pid>"
farsite-game --session defold map
farsite-game --session defold find Player --world
farsite-game --session defold inspect '<ref-from-find>'
farsite-game --session defold detach
```

Replace `<port>` with the engine service port printed in the game console (not the editor port). Replace `<pid>` with the independently verified PID of that port's game process, not the editor or plugin PID. On Windows, append `.exe` to the plugin executable. For desktop Defold 1.14.2, the plugin checks the supplied PID against the engine-service instance token and rejects a mismatch. If it cannot verify an externally supplied PID, engine-native operations remain available but PID-dependent OS fallbacks and controller reads are disabled. Use only trusted local debug endpoints. Detaching an attached session stops the plugin, not the game.

## Launch a Bob build

**Launch prerequisites:** [Bob](https://defold.com/manuals/bob/) must build the project for the host platform. Pass the resulting `game.projectc` and a matching native debug `dmengine` to Farsite. Bob runs before `launch`, not during it. If the files have already been built, Bob does not need to be installed on the machine that runs Farsite. Attaching to an already-running game does not require Bob.

**Launch is refused by default.** Defold debug services can listen on all network interfaces without authentication. Isolate the engine host from untrusted networks or block incoming access with the host firewall before explicitly opting in. `--allow-network` acknowledges the exposure; it does not change listener addresses or firewall rules. Agents must obtain the user's approval before supplying the flag. Attach does not start an engine or change its listeners.

After securing the host, run this from the Farsite checkout:

```sh
target/debug/farsite-game --engine external --session defold launch \
  sdks/plugins/defold/target/debug/farsite-game-defold-plugin \
  -- --launch --allow-network /path/to/dmengine /path/to/project/build/default/game.projectc
```

Farsite starts the engine, waits for its dynamic service port to report ready, and opens the optional Lua debugger on loopback. Detach stops and reaps the game **only** if the plugin launched it. Use the CLI built from this checkout: its stdio shutdown sends EOF so the plugin can reap the owned process.

The plugin requires engine-service API revision 2 and a working `/scene_graph`. Its source contract was checked against Defold 1.14.2. The graph describes the hierarchy exposed by the engine's profiler, not necessarily all loaded collections. Scene inspection is read-only. Restarting the engine requires detaching and reattaching, even if the port stays the same.

## Prerequisites for native UI, input, and screenshots

- **Defold 1.14.1 or newer and a native debug build** with the official [Defold Automation Bridge 2.7.0](https://github.com/defold/extension-automation-bridge/releases/tag/2.7.0) already included by the project owner. Follow the extension's installation instructions and rebuild the debug game before attaching. Farsite does not install it or modify the project.
- **A rendering backend on the same machine as Farsite.** The debug game and plugin must share the OS temporary directory. The extension writes the PNG under `automation-bridge/` there. Headless builds are not suitable for renderer-native screenshots.

At attach time, the plugin checks `/automation-bridge/v2/health`. With the corresponding capabilities, `find --ui` and `inspect` read native elements and bounds, `ui click` targets the native element ID, and `shot --out screenshot.png` reads the framebuffer without OS Screen Recording permission. Native `input` supports key presses and timed holds, modifier chords, text entry, coordinate clicks, drags, and whole vertical wheel detents with explicit coordinates. Standalone key down/up, pointer-only movement, and horizontal scrolling are not exposed by this Bridge version. They fail explicitly rather than simulating another gesture. The Defold adapter rejects synthetic gamepad buttons and axes with or without Automation Bridge; it does not fall back to an OS gamepad.

Automation Bridge 2.7.0 exposes no generic element focus or value setter. `ui focus` and `ui set` on Bridge element IDs fail without emitting input. A game may implement focus through an explicit `ui click` or `input key` gesture; that gesture does not guarantee focus. For semantic focus or value changes, a project that has opted into an SDK can publish UI nodes and handle these actions in game code.

Without the extension, world `map`, `find`, and `inspect` still work without Screen Recording permission. With a verified PID, UI and input use Core OS providers, and `shot` uses the OS compositor. On macOS, run `farsite-game doctor` from the terminal or IDE that runs Farsite to identify the app that needs **Screen & System Audio Recording** permission. Restart the host app and Farsite daemon after granting it, then reattach.

## Read a connected gamepad on macOS

Attach normally, then run `farsite-game --session defold --json input gamepad-read`. This reads one snapshot of the controllers macOS reports, including button and axis values. It checks that the attached game's process is frontmost before and after reading. If focus is lost, it returns `"focused": false` and an empty controller list. A focused game with no detected controller returns `"focused": true` and an empty list.

To try it from a terminal, run `sleep 3; farsite-game --session defold --json input gamepad-read`, switch back to Defold, and press a button or move a stick as the read starts. The CLI briefly runs the macOS GameController event loop to receive changes; controls already held before the CLI started may not be reflected until they move. Neither Bob nor Automation Bridge is needed once the game is attached. The command does not send, record, or replay any input.

A physical controller is not required: this read was also verified with the notarized Controller+ 1.17.0 helper exposing a virtual DualShock 4. macOS must grant Controller+ Accessibility (or Device Control and Data Access) permission separately from Farsite. Controller+ is an optional external test fixture, not an adapter dependency.

## Native audio

`audio status`, `audio mute`, and `audio unmute` use Defold's master mixer through its loopback Lua debugger. The plugin briefly pauses Lua for each mixer operation and resumes it immediately after. Mute stores the previous gain so unmute can restore it. Launch configures the debugger automatically. To use native audio on a game started outside Farsite, start `dmengine` with `--config=debugger.enabled=1 --config=debugger.address=127.0.0.1 --config=debugger.port=0` and append the reported DAP port after `<pid>` in the stdio attach command. Do not share the debugger listener with another client during mixer operations.

Defold's public development protocols do not expose raw PCM from the mixer. `audio capture` falls back to Core per-process loopback where the host supports it; this is not native PCM capture. The adapter does not supply camera state or native property writes.

## Frame observation, profiler, and logs

`clock status` reports the completed engine frame from `/state` separately from session wall time. It does not imply simulation time, a physics-step count, or native clock control. Pause, resume, frame stepping, and time scale are unsupported.

`diag` reports the latest engine frame, FPS measured from successive frame observations, mean frame interval, and live Defold log lines from the TCP log port advertised by `/info`. Logs are collected after attach, not replayed from startup. When Remotery is available, `diag` also reports the main-thread `Frame` sample as `cpu_time_ms` and the `DrawCalls` counter. CPU sample duration is not the display frame interval. Unavailable samples are omitted.

Launch discovers the Remotery port from the engine startup log. For an already-running debug game, append `--profiler-port <port>` to the stdio attach command (after the optional DAP port). Use the port printed in that game's `Initialized Remotery` log line. Frame observation and engine logs do not require Remotery or Automation Bridge.

## Testing

Run these fixture-based regressions from the repository root; they do not require Defold:

```sh
cargo test --locked --manifest-path sdks/plugins/defold/Cargo.toml
cargo test --locked -p farsite-game-cli --test defold_contract_e2e
cargo test --locked -p farsite-game-platform gamepad_read
```

| Feature | Regression coverage |
| --- | --- |
| Attach and launch | Stdio framing, attach arguments, and explicit launch opt-in; Unix fixture process validates Bob output, waits for service readiness, and is reaped on drop. |
| Scene and UI inspection | Stable identity, hierarchy, property lookup, and rejection of stale or reused engine/element IDs. |
| Native input and UI click | Each Bridge gesture's request, capability checks, receipt validation, timeout cancellation, and no input on unsupported focus/value/gamepad operations. |
| Screenshots | Capability negotiation, receipt completion, PNG path and content checks; CLI fixture distinguishes stock OS capture from failed native capture. |
| Audio status and mute | Loopback DAP verifies RMS/peak, original gain restoration, and debugger resume/disconnect after success and error. |
| Frames, profiler, and logs | Frame cadence, Remotery name lookup and sample freshness, split log messages, and CLI clock status without simulation controls. |
| Controller reads and fallbacks | Platform tests cover focus gating; CLI fixture verifies keyboard routing and that gamepad rejections never reach the OS provider. |

These tests verify protocol and routing contracts. They do not prove that a particular game binding consumed an input or that a host OS granted capture permissions.

For a live check, run the unmodified [Defold Movement tutorial](https://github.com/defold/tutorial-movement) with a native debug engine. Attach as above, then run `find spaceship --world` and inspect the `goc` result. Expect `id: "/spaceship"` and an initial `world_position` of `[640, 360, 0]` before sending input. If testing OS capture too, try `shot --out spaceship.png`. Detach and confirm the game still runs.
