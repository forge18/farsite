//! Out-of-process, zero-injection, binding-agnostic [`FrameworkAdapter`] implementing
//! [`EngineAdapter`] for SDL3, Raylib, and MonoGame (`FrameworkSpec`).
//!
//! Owns process lifecycle (`launch` / `attach` / `detach` / `targets`), framework stdout/stderr
//! log parsing, shared language-runtime inspection ([`farsite_game_runtime`]), and live
//! window-PID tracking. Optional same-PID Language SDK composition sits cleanly above this adapter
//! via [`farsite_game_adapter::SdkOverlayAdapter`].

use crate::host::{HostInspector, OsHostInspector};
use crate::parsers::{FrameworkMetadata, parse_framework_line, parse_gamemaker_line};
use farsite_game_adapter::{
    AdapterDispatch, AdapterFuture, AdapterResult, BufferCapture, EngineAdapter, LogRingBuffer,
    RaycastHit,
};
use farsite_game_platform::WindowInfo;
use farsite_game_proto::{
    BufferKind, CameraState, CapabilitySet, CapabilitySource, ClockOp, ClockState, DebugDrawMode,
    DiagnosticCode, FrameworkSpec, GameDiagnostic, GameEngineKind, GameFrameworkKind,
    GameLanguageKind, LaunchConfig, LogEntry, LogLevel, TargetInfo, WorldEntity,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

const BOOT_PROBE_WINDOW: Duration = Duration::from_millis(600);
const BOOT_POLL_INTERVAL: Duration = Duration::from_millis(40);
const DEFAULT_HOST_PROBE_COOLDOWN: Duration = Duration::from_secs(1);
const MAX_RUNTIME_PROBE_ATTEMPTS: u8 = 3;

#[derive(Default)]
struct RuntimeState {
    logs: LogRingBuffer,
    meta: FrameworkMetadata,
    recent_stderr: Vec<String>,
}

#[derive(Clone, Copy)]
enum LineParser {
    Framework(GameFrameworkKind),
    Custom(fn(bool, &str, &mut FrameworkMetadata) -> (LogLevel, &'static str, String)),
}

impl LineParser {
    fn parse(
        self,
        is_stderr: bool,
        raw: &str,
        meta: &mut FrameworkMetadata,
    ) -> (LogLevel, &'static str, String) {
        match self {
            Self::Framework(fw) => parse_framework_line(fw, is_stderr, raw, meta),
            Self::Custom(f) => f(is_stderr, raw, meta),
        }
    }
}

/// Configuration profile driving [`FrameworkAdapter`] for any zero-injection native runner
/// (non-engine frameworks and native GUI-editor engines such as GameMaker).
#[derive(Clone, Copy)]
pub struct NativeRunnerProfile {
    pub engine_kind: GameEngineKind,
    pub framework_spec: Option<FrameworkSpec>,
    pub id_slug: &'static str,
    pub display_name: &'static str,
    pub language: GameLanguageKind,
    pub sdl_logging: bool,
    line_parser: LineParser,
}

impl NativeRunnerProfile {
    /// Build a profile for a non-engine [`FrameworkSpec`].
    pub const fn for_framework(spec: FrameworkSpec) -> Self {
        let sdl_logging = matches!(
            spec.framework,
            GameFrameworkKind::Sdl3
                | GameFrameworkKind::MonoGame
                | GameFrameworkKind::Love
                | GameFrameworkKind::Fna
                | GameFrameworkKind::Pygame
                | GameFrameworkKind::RenPy
        );
        Self {
            engine_kind: GameEngineKind::External,
            framework_spec: Some(spec),
            id_slug: spec.framework.as_str(),
            display_name: spec.framework.display_name(),
            language: spec.language,
            sdl_logging,
            line_parser: LineParser::Framework(spec.framework),
        }
    }

    /// Build a profile for the native GameMaker runner (`--engine gamemaker`).
    pub const fn gamemaker() -> Self {
        Self {
            engine_kind: GameEngineKind::GameMaker,
            framework_spec: None,
            id_slug: "gamemaker",
            display_name: "GameMaker",
            language: GameLanguageKind::Cpp,
            sdl_logging: false,
            line_parser: LineParser::Custom(parse_gamemaker_line),
        }
    }
}

/// Out-of-process, zero-injection runtime adapter for non-engine frameworks and native runners.
pub struct FrameworkAdapter {
    profile: NativeRunnerProfile,
    host: Arc<dyn HostInspector>,
    probe_cooldown: Duration,
    child: Option<Child>,
    spawned_pid: Option<u32>,
    active_pid: Option<u32>,
    window_bound: bool,
    last_window_probe: Option<Instant>,
    runtime_probed: bool,
    runtime_probe_attempts: u8,
    last_runtime_probe: Option<Instant>,
    stdout_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
    state: Arc<Mutex<RuntimeState>>,
    target: Option<TargetInfo>,
    scene_name: String,
    scene_epoch: u64,
}

impl FrameworkAdapter {
    pub fn new(spec: FrameworkSpec) -> Self {
        Self::from_profile(NativeRunnerProfile::for_framework(spec))
    }

    pub fn with_host(spec: FrameworkSpec, host: Arc<dyn HostInspector>) -> Self {
        Self::from_profile_with_host(NativeRunnerProfile::for_framework(spec), host)
    }

    pub fn gamemaker() -> Self {
        Self::from_profile(NativeRunnerProfile::gamemaker())
    }

    pub fn gamemaker_with_host(host: Arc<dyn HostInspector>) -> Self {
        Self::from_profile_with_host(NativeRunnerProfile::gamemaker(), host)
    }

    pub fn from_profile(profile: NativeRunnerProfile) -> Self {
        Self::from_profile_with_host(profile, Arc::new(OsHostInspector::new()))
    }

    pub fn from_profile_with_host(
        profile: NativeRunnerProfile,
        host: Arc<dyn HostInspector>,
    ) -> Self {
        Self {
            profile,
            host,
            probe_cooldown: DEFAULT_HOST_PROBE_COOLDOWN,
            child: None,
            spawned_pid: None,
            active_pid: None,
            window_bound: false,
            last_window_probe: None,
            runtime_probed: false,
            runtime_probe_attempts: 0,
            last_runtime_probe: None,
            stdout_task: None,
            stderr_task: None,
            state: Arc::new(Mutex::new(RuntimeState::default())),
            target: None,
            scene_name: profile.display_name.to_string(),
            scene_epoch: 1,
        }
    }

    pub fn with_probe_cooldown(mut self, cooldown: Duration) -> Self {
        self.probe_cooldown = cooldown;
        self
    }

    pub fn metadata(&self) -> FrameworkMetadata {
        self.state
            .lock()
            .map(|s| s.meta.clone())
            .unwrap_or_default()
    }

    fn unsupported_msg(&self, op: &str, fallback: &str) -> String {
        let sdk_cmd = match self.profile.language.sdk_install_language() {
            Some(lang) => format!("farsite-game sdk install --language {lang}"),
            None => "farsite-game sdk install".to_string(),
        };
        if let Some(spec) = self.profile.framework_spec {
            return format!(
                "{op} is not exposed externally by the {} framework adapter (ui={}, language={}; zero-injection, binding-agnostic). Fallback: {fallback} To expose custom game-internal state independently of the framework, add the Language SDK (`{sdk_cmd}`).",
                spec.framework.display_name(),
                spec.ui.as_str(),
                spec.language.as_str(),
            );
        }
        format!(
            "{op} is not exposed externally by the native {} runner (zero-injection). Fallback: {fallback} To expose live internal state, attach an extension using `{sdk_cmd}`.",
            self.profile.display_name,
        )
    }

    fn clear_session_state(&mut self) {
        if let Some(h) = self.stdout_task.take() {
            h.abort();
        }
        if let Some(h) = self.stderr_task.take() {
            h.abort();
        }
        self.spawned_pid = None;
        self.active_pid = None;
        self.window_bound = false;
        self.last_window_probe = None;
        self.runtime_probed = false;
        self.runtime_probe_attempts = 0;
        self.last_runtime_probe = None;
        self.target = None;
        self.scene_name = self.profile.display_name.to_string();
        if let Ok(mut st) = self.state.lock() {
            st.logs = LogRingBuffer::default();
            st.meta = FrameworkMetadata::default();
            st.recent_stderr.clear();
        }
    }

    fn apply_window_info(&mut self, win: WindowInfo) {
        self.window_bound = true;
        if self.active_pid != Some(win.pid) {
            self.active_pid = Some(win.pid);
            if let Some(ref mut t) = self.target {
                t.pid = Some(win.pid);
            }
        }
        if !win.title.trim().is_empty() && !win.title.starts_with("pid-") {
            self.scene_name = win.title.clone();
            if let Some(ref mut t) = self.target {
                t.title = win.title;
            }
        }
        let w = win.bounds.width.round().max(0.0) as u32;
        let h = win.bounds.height.round().max(0.0) as u32;
        if w > 0
            && h > 0
            && let Ok(mut st) = self.state.lock()
            && st.meta.viewport.is_none()
        {
            st.meta.viewport = Some((w, h));
        }
    }

    async fn probe_runtime(&mut self, pid: u32, force: bool) {
        if self.runtime_probed
            || self.runtime_probe_attempts >= MAX_RUNTIME_PROBE_ATTEMPTS
            || pid == 0
        {
            return;
        }
        if !force
            && let Some(prev) = self.last_runtime_probe
            && prev.elapsed() < self.probe_cooldown
        {
            return;
        }
        self.last_runtime_probe = Some(Instant::now());
        self.runtime_probe_attempts = self.runtime_probe_attempts.saturating_add(1);

        let host = Arc::clone(&self.host);
        let language = self.profile.language;
        let info = tokio::task::spawn_blocking(move || host.inspect_runtime(pid, language))
            .await
            .ok()
            .flatten();

        if let Some(info) = info {
            self.runtime_probed = true;
            let entry = info.entrypoint.clone();
            if let Ok(mut st) = self.state.lock() {
                let rt = info.runtime.clone();
                let ver = info.runtime_version.as_deref().unwrap_or("unknown");
                let ep = info.entrypoint.as_deref().unwrap_or("unknown");
                st.logs.push(
                    LogLevel::Info,
                    format!("{}.runtime.{rt}", self.profile.id_slug),
                    format!(
                        "Detected {rt} runtime (pid={}, entrypoint={ep}, version={ver})",
                        info.pid
                    ),
                    None,
                );
                st.meta.runtime = Some(info);
            }
            if let Some(ep) = entry
                && let Some(ref mut t) = self.target
                && (t.title.is_empty() || t.title.starts_with("pid-"))
            {
                t.title = ep;
            }
        }
    }

    async fn check_early_exit(&mut self) -> Result<(), GameDiagnostic> {
        if let Some(ref mut ch) = self.child
            && let Ok(Some(status)) = ch.try_wait()
        {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let stderr_tail = self
                .state
                .lock()
                .map(|s| s.recent_stderr.join(" | "))
                .unwrap_or_default();
            let _ = self.detach().await;
            let detail = if stderr_tail.is_empty() {
                format!(
                    "{} process exited immediately ({status})",
                    self.profile.display_name
                )
            } else {
                format!(
                    "{} process exited immediately ({status}): {stderr_tail}",
                    self.profile.display_name
                )
            };
            return Err(diag(DiagnosticCode::EngineError, detail));
        }
        Ok(())
    }

    async fn refresh_window_binding(&mut self) {
        let root_pid = self.spawned_pid.or(self.active_pid);
        let Some(root) = root_pid else {
            return;
        };
        if !self.window_bound {
            let throttled = self
                .last_window_probe
                .is_some_and(|prev| prev.elapsed() < self.probe_cooldown);
            if !throttled {
                self.last_window_probe = Some(Instant::now());
                let host = Arc::clone(&self.host);
                let found = tokio::task::spawn_blocking(move || host.find_descendant_window(root))
                    .await
                    .ok()
                    .flatten();
                if let Some(win) = found {
                    self.apply_window_info(win);
                }
            }
        }
        if let Some(pid) = self.active_pid {
            self.probe_runtime(pid, false).await;
        }
    }
}

impl EngineAdapter for FrameworkAdapter {
    fn engine_kind(&self) -> GameEngineKind {
        self.profile.engine_kind
    }

    fn framework_spec(&self) -> Option<FrameworkSpec> {
        self.profile.framework_spec
    }

    fn active_pid(&self) -> Option<u32> {
        self.active_pid.or(self.spawned_pid)
    }

    fn observed_viewport(&self) -> Option<(u32, u32)> {
        self.state.lock().ok().and_then(|s| s.meta.viewport)
    }

    fn runtime_metadata(&self) -> Option<Value> {
        let meta = self.metadata();
        if meta.is_empty() {
            return None;
        }
        serde_json::to_value(meta).ok()
    }

    fn capabilities(&self) -> CapabilitySet {
        CapabilitySet {
            lifecycle: CapabilitySource::EngineNative,
            scene: CapabilitySource::Unsupported,
            ui: CapabilitySource::CoreDefault,
            input: CapabilitySource::CoreDefault,
            renderer: CapabilitySource::CoreDefault,
            clock: CapabilitySource::CoreDefault,
            telemetry: CapabilitySource::EngineNative,
            deep_buffers: false,
            invoke: false,
            single_step: false,
        }
    }

    fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
        let profile = self.profile;
        let active = self.target.clone();
        let host = Arc::clone(&self.host);
        Box::pin(async move {
            let (runtime_procs, windows) = tokio::task::spawn_blocking(move || {
                let rts = host.discover_runtimes(profile.language);
                let wins = host.list_windows();
                (rts, wins)
            })
            .await
            .unwrap_or_default();

            let mut out = Vec::new();
            if let Some(t) = active {
                out.push(t);
            }
            let prefix = profile.id_slug;
            for proc_info in runtime_procs {
                if out.iter().any(|t| t.pid == Some(proc_info.pid)) {
                    continue;
                }
                let ep = proc_info
                    .entrypoint
                    .as_deref()
                    .unwrap_or(proc_info.runtime.as_str());
                let ver = proc_info.runtime_version.as_deref().unwrap_or("");
                let title = if ver.is_empty() {
                    format!("{ep} ({}, pid {})", proc_info.runtime, proc_info.pid)
                } else {
                    format!("{ep} ({} {ver}, pid {})", proc_info.runtime, proc_info.pid)
                };
                out.push(TargetInfo {
                    id: format!("pid:{}", proc_info.pid),
                    engine: profile.engine_kind,
                    title,
                    pid: Some(proc_info.pid),
                    endpoint: Some(format!("{prefix}://{}", proc_info.pid)),
                });
            }
            for win in windows {
                if out.iter().any(|t| t.pid == Some(win.pid)) {
                    continue;
                }
                out.push(TargetInfo {
                    id: format!("pid:{}", win.pid),
                    engine: profile.engine_kind,
                    title: win.title,
                    pid: Some(win.pid),
                    endpoint: Some(format!("{prefix}://{}", win.pid)),
                });
            }
            Ok(out)
        })
    }

    fn launch(
        &mut self,
        config: LaunchConfig,
    ) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        Box::pin(async move {
            let _ = self.detach().await;
            let raw_target = config.target_path.trim();
            if raw_target.is_empty() {
                return Err(diag(
                    DiagnosticCode::InvalidQuery,
                    format!(
                        "{} launch requires a built executable, artifact, or explicit runtime command",
                        self.profile.display_name
                    ),
                ));
            }

            let (program, args, working_dir) = resolve_launch_command(raw_target, &config.args)?;

            let mut cmd = Command::new(&program);
            cmd.args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if let Some(ref dir) = working_dir {
                cmd.current_dir(dir);
            }

            if self.profile.sdl_logging && std::env::var_os("SDL_LOGGING").is_none() {
                cmd.env("SDL_LOGGING", "*=info");
            }
            for &(key, val) in self.host.launch_env(self.profile.language) {
                if std::env::var_os(key).is_none() {
                    cmd.env(key, val);
                }
            }

            let mut child = cmd.spawn().map_err(|e| {
                diag(
                    DiagnosticCode::EngineError,
                    format!(
                        "failed to launch {} target '{}': {e}",
                        self.profile.display_name,
                        program.display()
                    ),
                )
            })?;

            let child_pid = child.id().unwrap_or(0);
            let parser = self.profile.line_parser;

            if let Some(stdout) = child.stdout.take() {
                let st = Arc::clone(&self.state);
                self.stdout_task = Some(tokio::spawn(async move {
                    let mut reader = BufReader::with_capacity(MAX_LOG_LINE_BYTES, stdout);
                    while let Ok(Some(line)) =
                        read_bounded_line(&mut reader, MAX_LOG_LINE_BYTES).await
                    {
                        if let Ok(mut guard) = st.lock() {
                            let (lvl, src, msg) = parser.parse(false, &line, &mut guard.meta);
                            guard.logs.push(lvl, src, msg, None);
                        }
                    }
                }));
            }
            if let Some(stderr) = child.stderr.take() {
                let st = Arc::clone(&self.state);
                self.stderr_task = Some(tokio::spawn(async move {
                    let mut reader = BufReader::with_capacity(MAX_LOG_LINE_BYTES, stderr);
                    while let Ok(Some(line)) =
                        read_bounded_line(&mut reader, MAX_LOG_LINE_BYTES).await
                    {
                        if let Ok(mut guard) = st.lock() {
                            let (lvl, src, msg) = parser.parse(true, &line, &mut guard.meta);
                            guard.logs.push(lvl, src, msg, None);
                            if guard.recent_stderr.len() < 16 {
                                guard
                                    .recent_stderr
                                    .push(truncate_utf8(&line, MAX_STDERR_ENTRY_BYTES));
                            }
                        }
                    }
                }));
            }

            self.spawned_pid = (child_pid > 0).then_some(child_pid);
            self.active_pid = self.spawned_pid;
            self.child = Some(child);

            let deadline = tokio::time::Instant::now() + BOOT_PROBE_WINDOW;
            while tokio::time::Instant::now() < deadline {
                self.check_early_exit().await?;
                if child_pid > 0 {
                    let host = Arc::clone(&self.host);
                    let win =
                        tokio::task::spawn_blocking(move || host.find_descendant_window(child_pid))
                            .await
                            .ok()
                            .flatten();
                    if let Some(win) = win {
                        self.apply_window_info(win);
                        break;
                    }
                }
                tokio::time::sleep(BOOT_POLL_INTERVAL).await;
            }
            self.check_early_exit().await?;

            let resolved_pid = self.active_pid.or(self.spawned_pid);
            if let Some(pid) = resolved_pid {
                self.probe_runtime(pid, true).await;
            }

            let default_title = Path::new(raw_target)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(self.profile.display_name)
                .to_string();
            let title = if self.scene_name != self.profile.display_name {
                self.scene_name.clone()
            } else {
                default_title
            };
            let endpoint = resolved_pid.map(|p| format!("{}://{p}", self.profile.id_slug));
            let info = TargetInfo {
                id: format!("{}-{}", self.profile.id_slug, resolved_pid.unwrap_or(0)),
                engine: self.profile.engine_kind,
                title: title.clone(),
                pid: resolved_pid,
                endpoint,
            };
            self.scene_name = title;
            self.target = Some(info.clone());
            Ok(info)
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        let raw = target.trim().to_string();
        Box::pin(async move {
            let _ = self.detach().await;
            let host = Arc::clone(&self.host);
            let windows = tokio::task::spawn_blocking(move || host.list_windows())
                .await
                .unwrap_or_default();
            let (pid, title_hint) = resolve_attach_target(&raw, &windows)?;

            let host_alive = Arc::clone(&self.host);
            let alive = tokio::task::spawn_blocking(move || host_alive.is_process_alive(pid))
                .await
                .unwrap_or(false);
            if !alive {
                return Err(diag(
                    DiagnosticCode::Detached,
                    format!("process pid {pid} is not running"),
                ));
            }
            self.active_pid = Some(pid);
            let win = windows.into_iter().find(|w| w.pid == pid);
            let title = title_hint
                .or_else(|| win.as_ref().map(|w| w.title.clone()))
                .unwrap_or_else(|| format!("{} (pid {pid})", self.profile.display_name));
            if let Some(w) = win {
                self.apply_window_info(w);
            }
            let info = TargetInfo {
                id: format!("pid:{pid}"),
                engine: self.profile.engine_kind,
                title: title.clone(),
                pid: Some(pid),
                endpoint: Some(format!("{}://{pid}", self.profile.id_slug)),
            };
            self.scene_name = title;
            self.target = Some(info.clone());
            self.probe_runtime(pid, true).await;
            Ok(self.target.clone().unwrap_or(info))
        })
    }

    fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
        Box::pin(async move {
            let descendant = self.active_pid;
            let root = self.spawned_pid;
            let terminate_desc = if let (Some(desc), Some(r)) = (descendant, root)
                && desc != r
                && desc > 0
            {
                let host = Arc::clone(&self.host);
                tokio::task::spawn_blocking(move || host.is_descendant_pid(r, desc))
                    .await
                    .unwrap_or(false)
            } else {
                false
            };
            if terminate_desc && let Some(desc) = descendant {
                terminate_pid(desc);
            }
            if let Some(mut child) = self.child.take() {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
            self.clear_session_state();
            Ok(())
        })
    }

    fn sync_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            self.refresh_window_binding().await;
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn scene_name(&mut self) -> AdapterFuture<'_, AdapterResult<(String, u64)>> {
        let out = (self.scene_name.clone(), self.scene_epoch);
        Box::pin(async move { Ok(AdapterDispatch::Handled(out)) })
    }

    fn scene_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<WorldEntity>>> {
        let msg = self.unsupported_msg(
            "scene_tree",
            "Use `farsite-game shot`, `filmstrip`, or `probe --pixel` to inspect rendered output.",
        );
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn camera(&mut self) -> AdapterFuture<'_, AdapterResult<Option<CameraState>>> {
        let msg = self.unsupported_msg(
            "camera",
            "Use `farsite-game shot` or `probe --pixel` to verify rendered framing.",
        );
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn raycast(&mut self, _x: f32, _y: f32) -> AdapterFuture<'_, AdapterResult<Vec<RaycastHit>>> {
        let msg = self.unsupported_msg(
            "raycast",
            "Use `farsite-game probe --pixel <x>,<y>` or `input click <x> <y>`.",
        );
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn get_props(
        &mut self,
        _entity_id: u64,
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<String, Value>>> {
        let msg = self.unsupported_msg(
            "get_props",
            "Use `farsite-game diag` for logs/process telemetry or `shot` for visual state.",
        );
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn set_prop(
        &mut self,
        _entity_id: u64,
        _key: &str,
        _value: Value,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        let msg = self.unsupported_msg("set_prop", "Drive state changes via `farsite-game input`.");
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn watch_props(
        &mut self,
        _entity_ids: &[u64],
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<u64, BTreeMap<String, Value>>>> {
        let msg = self.unsupported_msg(
            "watch_props",
            "Use `farsite-game input --filmstrip` to verify visual response to input.",
        );
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn invoke(
        &mut self,
        _target: &str,
        _method: &str,
        _args: &[Value],
    ) -> AdapterFuture<'_, AdapterResult<Value>> {
        let msg = self.unsupported_msg("invoke", "Drive the game externally via `farsite-game input`.");
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn capture_buffers(
        &mut self,
        _kinds: &[BufferKind],
    ) -> AdapterFuture<'_, AdapterResult<Vec<BufferCapture>>> {
        let msg = self.unsupported_msg(
            "capture_buffers",
            "Use `farsite-game shot` or `filmstrip` for color framebuffer capture.",
        );
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn set_debug_draw(&mut self, _mode: DebugDrawMode) -> AdapterFuture<'_, AdapterResult<()>> {
        let msg = self.unsupported_msg(
            "debug_draw",
            "Use `farsite-game shot` or `diff-shot` without debug render modes.",
        );
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn clock_op(&mut self, op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        if matches!(op, ClockOp::Status) {
            return Box::pin(async { Ok(AdapterDispatch::UseCoreDefault) });
        }
        let msg = self.unsupported_msg(
            "clock control",
            "Use `farsite-game clock status` and real-time `farsite-game wait`.",
        );
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn drain_logs(&mut self, since_seq: u64) -> AdapterFuture<'_, AdapterResult<Vec<LogEntry>>> {
        let entries = self
            .state
            .lock()
            .map(|s| s.logs.drain_since(since_seq))
            .unwrap_or_default();
        Box::pin(async move { Ok(AdapterDispatch::Handled(entries)) })
    }

    fn audio_set_muted(&mut self, _muted: bool) -> AdapterFuture<'_, AdapterResult<()>> {
        let msg = self.unsupported_msg(
            "audio mute/unmute",
            "Use `farsite-game audio` or `audio capture` to inspect OS per-process audio loopback.",
        );
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn scene_load(&mut self, _path: &str) -> AdapterFuture<'_, AdapterResult<()>> {
        let msg = self.unsupported_msg(
            "scene_load",
            "Navigate scenes via `farsite-game input` or restart with `launch`.",
        );
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn console_command(&mut self, _command: &str) -> AdapterFuture<'_, AdapterResult<Value>> {
        let msg = self.unsupported_msg("console", "Inspect runtime output via `farsite-game diag`.");
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }
}

/// Resolve an already-built/runnable game target (native executable, macOS `.app` bundle,
/// `.dll`, `.jar`, `.py`, or explicit runtime command on `PATH`). Never invokes a build tool.
fn resolve_launch_command(
    raw_target: &str,
    extra_args: &[String],
) -> Result<(PathBuf, Vec<String>, Option<PathBuf>), GameDiagnostic> {
    let p = Path::new(raw_target);

    if p.is_dir() {
        if p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
            && let Some(exe) = resolve_macos_app_executable(p)
        {
            return Ok((
                exe.clone(),
                extra_args.to_vec(),
                exe.parent().map(Path::to_path_buf),
            ));
        }
        return Err(diag(
            DiagnosticCode::InvalidQuery,
            format!(
                "'{}' is a directory; build the game first and pass the built executable/artifact (or attach to a running game with `attach pid:<pid>` / `attach window:<title>`)",
                p.display()
            ),
        ));
    }

    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    if p.is_file() {
        let parent = p.parent().map(Path::to_path_buf);
        match ext.as_deref() {
            Some("dll") => {
                let mut args = vec![p.to_string_lossy().to_string()];
                args.extend(extra_args.iter().cloned());
                return Ok((PathBuf::from("dotnet"), args, parent));
            }
            Some("jar") => {
                let mut args = Vec::new();
                #[cfg(target_os = "macos")]
                args.push("-XstartOnFirstThread".into());
                args.push("-jar".into());
                args.push(p.to_string_lossy().to_string());
                args.extend(extra_args.iter().cloned());
                return Ok((PathBuf::from("java"), args, parent));
            }
            Some("py") => {
                let mut args = vec![p.to_string_lossy().to_string()];
                args.extend(extra_args.iter().cloned());
                return Ok((PathBuf::from("python3"), args, parent));
            }
            Some("love") => {
                let mut args = vec![p.to_string_lossy().to_string()];
                args.extend(extra_args.iter().cloned());
                return Ok((resolve_love_binary(), args, parent));
            }
            _ => {
                return Ok((p.to_path_buf(), extra_args.to_vec(), parent));
            }
        }
    }

    let is_bare_cmd = !raw_target.contains('/') && !raw_target.contains('\\');
    if is_bare_cmd && let Some(found) = find_in_path(raw_target) {
        return Ok((found, extra_args.to_vec(), None));
    }

    Err(diag(
        DiagnosticCode::InvalidQuery,
        format!("launch target '{raw_target}' not found; build the game first and pass its executable"),
    ))
}

fn resolve_macos_app_executable(app_bundle: &Path) -> Option<PathBuf> {
    let macos_dir = app_bundle.join("Contents").join("MacOS");
    let stem = app_bundle.file_stem()?.to_str()?;
    let direct = macos_dir.join(stem);
    if direct.is_file() {
        return Some(direct);
    }
    let mut exes: Vec<PathBuf> = std::fs::read_dir(&macos_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    exes.sort();
    exes.into_iter().next()
}

fn resolve_love_binary() -> PathBuf {
    if let Some(found) = find_in_path("love") {
        return found;
    }
    #[cfg(target_os = "macos")]
    {
        let mac_app = PathBuf::from("/Applications/love.app/Contents/MacOS/love");
        if mac_app.is_file() {
            return mac_app;
        }
    }
    PathBuf::from("love")
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

fn resolve_attach_target(
    raw: &str,
    windows: &[WindowInfo],
) -> Result<(u32, Option<String>), GameDiagnostic> {
    let stripped = raw
        .strip_prefix("pid://")
        .or_else(|| raw.strip_prefix("pid:"))
        .or_else(|| raw.strip_prefix("sdl3://"))
        .or_else(|| raw.strip_prefix("raylib://"))
        .or_else(|| raw.strip_prefix("monogame://"))
        .or_else(|| raw.strip_prefix("libgdx://"))
        .or_else(|| raw.strip_prefix("love://"))
        .or_else(|| raw.strip_prefix("bevy://"))
        .or_else(|| raw.strip_prefix("phaser://"))
        .or_else(|| raw.strip_prefix("sfml://"))
        .or_else(|| raw.strip_prefix("fna://"))
        .or_else(|| raw.strip_prefix("pygame://"))
        .or_else(|| raw.strip_prefix("cocos2dx://"))
        .or_else(|| raw.strip_prefix("renpy://"))
        .or_else(|| raw.strip_prefix("gamemaker://"));
    if let Some(pid_str) = stripped {
        let pid = pid_str.trim().parse::<u32>().map_err(|_| {
            diag(
                DiagnosticCode::InvalidQuery,
                format!("invalid PID in attach target '{raw}'"),
            )
        })?;
        if pid == 0 {
            return Err(diag(DiagnosticCode::InvalidQuery, "PID must be > 0"));
        }
        return Ok((pid, None));
    }
    if let Ok(pid) = raw.parse::<u32>()
        && pid > 0
    {
        return Ok((pid, None));
    }
    if let Some(needle) = raw
        .strip_prefix("window://")
        .or_else(|| raw.strip_prefix("window:"))
    {
        let needle_lc = needle.trim().to_ascii_lowercase();
        if needle_lc.is_empty() {
            return Err(diag(
                DiagnosticCode::InvalidQuery,
                "window: attach target requires a non-empty title substring",
            ));
        }
        let matches: Vec<&WindowInfo> = windows
            .iter()
            .filter(|w| w.title.to_ascii_lowercase().contains(&needle_lc))
            .collect();
        return match matches.as_slice() {
            [only] => Ok((only.pid, Some(only.title.clone()))),
            [] => Err(diag(
                DiagnosticCode::Detached,
                format!("no visible window matching '{needle}'"),
            )),
            many => {
                let names: Vec<String> = many
                    .iter()
                    .take(5)
                    .map(|w| format!("'{}' (pid:{})", w.title, w.pid))
                    .collect();
                Err(diag(
                    DiagnosticCode::InvalidQuery,
                    format!(
                        "multiple windows match '{needle}': {}; attach by pid:<pid> instead",
                        names.join(", ")
                    ),
                ))
            }
        };
    }
    Err(diag(
        DiagnosticCode::InvalidQuery,
        format!("unsupported attach target '{raw}'; expected pid:<pid>, <pid>, or window:<title>"),
    ))
}

const MAX_LOG_LINE_BYTES: usize = 8192;
const MAX_STDERR_ENTRY_BYTES: usize = 512;

/// Read a single `\n`-delimited line while bounding heap memory to `max_bytes` even if the child
/// emits gigabytes without a newline.
async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut out = Vec::new();
    let mut saw_any = false;
    let mut truncated = false;

    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            break;
        }
        saw_any = true;
        if let Some(nl_pos) = buf.iter().position(|&b| b == b'\n') {
            let remaining = max_bytes.saturating_sub(out.len());
            let take = nl_pos.min(remaining);
            out.extend_from_slice(&buf[..take]);
            if take < nl_pos {
                truncated = true;
            }
            reader.consume(nl_pos + 1);
            break;
        }
        let buf_len = buf.len();
        let remaining = max_bytes.saturating_sub(out.len());
        let take = buf_len.min(remaining);
        out.extend_from_slice(&buf[..take]);
        if take < buf_len {
            truncated = true;
        }
        reader.consume(buf_len);
    }

    if !saw_any {
        return Ok(None);
    }
    if out.last() == Some(&b'\r') {
        out.pop();
    }
    let mut line = String::from_utf8_lossy(&out).into_owned();
    if truncated {
        line.push_str(" [truncated]");
    }
    Ok(Some(line))
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    out.push_str("...");
    out
}

#[cfg(any(unix, test))]
fn validated_unix_pid(pid: u32) -> Option<i32> {
    i32::try_from(pid).ok().filter(|&p| p > 0)
}

#[allow(unsafe_code)]
fn terminate_pid(pid: u32) {
    #[cfg(unix)]
    {
        let Some(raw_pid) = validated_unix_pid(pid) else {
            return;
        };
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        // SAFETY: `raw_pid` is strictly positive (`1..=i32::MAX`) and verified as a live
        // descendant of our launched child before calling `terminate_pid`.
        unsafe {
            let _ = kill(raw_pid, 15);
        }
    }
    #[cfg(windows)]
    {
        if pid == 0 {
            return;
        }
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .status();
    }
}

fn diag(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_game_proto::{GameLanguageKind, GameUiKind, Rect};
    use farsite_game_runtime::{RuntimeProcessInfo, launch_env_for_language};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeHost {
        windows: Mutex<Vec<WindowInfo>>,
        descendant: Mutex<Option<WindowInfo>>,
        runtime_info: Mutex<Option<RuntimeProcessInfo>>,
        descendant_match: Mutex<bool>,
        window_probes: AtomicUsize,
        runtime_probes: AtomicUsize,
        descendant_checks: AtomicUsize,
    }

    impl FakeHost {
        fn new() -> Self {
            Self {
                windows: Mutex::new(Vec::new()),
                descendant: Mutex::new(None),
                runtime_info: Mutex::new(None),
                descendant_match: Mutex::new(false),
                window_probes: AtomicUsize::new(0),
                runtime_probes: AtomicUsize::new(0),
                descendant_checks: AtomicUsize::new(0),
            }
        }
    }

    impl HostInspector for FakeHost {
        fn list_windows(&self) -> Vec<WindowInfo> {
            self.windows.lock().unwrap().clone()
        }
        fn find_descendant_window(&self, _root_pid: u32) -> Option<WindowInfo> {
            self.window_probes.fetch_add(1, Ordering::SeqCst);
            self.descendant.lock().unwrap().clone()
        }
        fn is_descendant_pid(&self, _root_pid: u32, _candidate_pid: u32) -> bool {
            self.descendant_checks.fetch_add(1, Ordering::SeqCst);
            *self.descendant_match.lock().unwrap()
        }
        fn is_process_alive(&self, pid: u32) -> bool {
            pid > 0
        }
        fn launch_env(&self, language: GameLanguageKind) -> &'static [(&'static str, &'static str)] {
            launch_env_for_language(language)
        }
        fn inspect_runtime(
            &self,
            _pid: u32,
            _language: GameLanguageKind,
        ) -> Option<RuntimeProcessInfo> {
            self.runtime_probes.fetch_add(1, Ordering::SeqCst);
            self.runtime_info.lock().unwrap().clone()
        }
        fn discover_runtimes(&self, _language: GameLanguageKind) -> Vec<RuntimeProcessInfo> {
            self.runtime_info.lock().unwrap().clone().into_iter().collect()
        }
    }

    #[test]
    fn attach_target_parser_handles_pid_and_window_matches() {
        let wins = vec![WindowInfo {
            pid: 333,
            title: "Space Arena".into(),
            bounds: Rect {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
        }];
        assert_eq!(resolve_attach_target("pid:1234", &wins).unwrap(), (1234, None));
        assert_eq!(resolve_attach_target("1234", &wins).unwrap(), (1234, None));
        assert_eq!(
            resolve_attach_target("window:space", &wins).unwrap(),
            (333, Some("Space Arena".into()))
        );
        assert!(resolve_attach_target("pid:0", &wins).is_err());
        assert!(resolve_attach_target("window:", &wins).is_err());
    }

    #[test]
    fn unsupported_messages_name_framework_ui_language_fallback_and_sdk() {
        let adapter = FrameworkAdapter::new(FrameworkSpec {
            framework: GameFrameworkKind::Raylib,
            ui: GameUiKind::ImGui,
            language: GameLanguageKind::Csharp,
        });
        let msg = adapter.unsupported_msg("camera", "Use `farsite-game shot`.");
        assert!(msg.contains("Raylib"));
        assert!(msg.contains("ui=imgui"));
        assert!(msg.contains("language=csharp"));
        assert!(msg.contains("Fallback: Use `farsite-game shot`."));
        assert!(msg.contains("farsite-game sdk install --language csharp"));
    }

    fn sample_window(pid: u32, title: &str, w: f32, h: f32) -> WindowInfo {
        WindowInfo {
            pid,
            title: title.into(),
            bounds: Rect { x: 0.0, y: 0.0, width: w, height: h },
        }
    }

    fn sample_runtime(runtime: &str, pid: u32, ver: &str, ep: &str) -> RuntimeProcessInfo {
        RuntimeProcessInfo {
            runtime: runtime.into(),
            pid,
            runtime_version: Some(ver.into()),
            entrypoint: Some(ep.into()),
            command_line: None,
            os: None,
            arch: None,
            details: BTreeMap::new(),
        }
    }

    fn blocking_shell_cmd(sb: &farsite_game_testkit::GameSandbox, prefix: &str) -> String {
        let fifo = sb.file("hold.fifo");
        format!("mkfifo '{}'; {prefix}; read _ < '{}'", fifo.display(), fifo.display())
    }

    async fn yield_until_log(adapter: &mut FrameworkAdapter, needle: &str) -> Vec<LogEntry> {
        for _ in 0..50_000 {
            if let Ok(AdapterDispatch::Handled(logs)) = adapter.drain_logs(0).await
                && logs.iter().any(|l| l.message.contains(needle))
            {
                return logs;
            }
            tokio::task::yield_now().await;
        }
        panic!("expected log containing '{needle}'");
    }

    #[tokio::test]
    async fn host_inspector_seam_throttles_probes_and_upgrades_descendant_pid() {
        let host = Arc::new(FakeHost::new());
        *host.runtime_info.lock().unwrap() = Some(sample_runtime("dotnet", 9002, "10.0.5", "SpaceGame"));
        let spec = FrameworkSpec {
            framework: GameFrameworkKind::Raylib,
            ui: GameUiKind::Custom,
            language: GameLanguageKind::Csharp,
        };
        let mut adapter = FrameworkAdapter::with_host(spec, Arc::clone(&host) as Arc<dyn HostInspector>)
            .with_probe_cooldown(Duration::from_secs(60));

        adapter.attach("pid:9001").await.unwrap();
        assert_eq!(adapter.active_pid(), Some(9001));

        *host.descendant.lock().unwrap() = Some(sample_window(9002, "SpaceGame", 1280.0, 720.0));
        adapter.sync_snapshot().await.unwrap();
        assert_eq!((adapter.active_pid(), adapter.observed_viewport()), (Some(9002), Some((1280, 720))));
        let meta = adapter.runtime_metadata().expect("runtime metadata");
        assert_eq!((meta["runtime"]["runtime"].as_str(), meta["runtime"]["entrypoint"].as_str()), (Some("dotnet"), Some("SpaceGame")));

        let (before_w, before_r) = (host.window_probes.load(Ordering::SeqCst), host.runtime_probes.load(Ordering::SeqCst));
        adapter.sync_snapshot().await.unwrap();
        adapter.sync_snapshot().await.unwrap();
        assert_eq!((host.window_probes.load(Ordering::SeqCst), host.runtime_probes.load(Ordering::SeqCst)), (before_w, before_r));
    }

    #[tokio::test]
    async fn launch_captures_raylib_tracelog_from_any_process_without_injection() {
        let sb = farsite_game_testkit::GameSandbox::new("rl");
        let host = Arc::new(FakeHost::new());
        let spec = FrameworkSpec {
            framework: GameFrameworkKind::Raylib,
            ui: GameUiKind::Custom,
            language: GameLanguageKind::Odin,
        };
        let mut adapter = FrameworkAdapter::with_host(spec, host);
        let script = blocking_shell_cmd(
            &sb,
            "echo 'INFO: Initializing raylib 5.5'; echo 'INFO:     > Screen size:  800 x 450'; echo 'WARNING: test warn'",
        );
        let target = adapter
            .launch(LaunchConfig {
                engine: GameEngineKind::External,
                target_path: "/bin/sh".into(),
                args: vec!["-c".into(), script],
                enable_accessibility: false,
            })
            .await
            .expect("launch shell");
        assert!(target.pid.is_some());
        let logs = yield_until_log(&mut adapter, "test warn").await;
        assert!(logs.iter().any(|l| l.message.contains("Initializing raylib 5.5")));
        assert!(logs.iter().any(|l| l.level == LogLevel::Warn && l.message.contains("test warn")));
        assert_eq!(adapter.observed_viewport(), Some((800, 450)));
        assert_eq!(adapter.runtime_metadata().unwrap()["framework_version"], "5.5");
        adapter.detach().await.unwrap();
    }

    #[test]
    fn validated_unix_pid_rejects_zero_and_signed_overflow() {
        assert_eq!(validated_unix_pid(0), None);
        assert_eq!(validated_unix_pid(42), Some(42));
        assert_eq!(validated_unix_pid(i32::MAX as u32), Some(i32::MAX));
        assert_eq!(validated_unix_pid((i32::MAX as u32) + 1), None);
        assert_eq!(validated_unix_pid(u32::MAX), None);
    }

    #[tokio::test]
    async fn read_bounded_line_caps_memory_and_discards_until_newline() {
        let mut payload = vec![b'X'; 65_536];
        payload.extend_from_slice(b"\nsecond line\r\n");
        let mut reader = BufReader::with_capacity(64, std::io::Cursor::new(payload));

        let first = read_bounded_line(&mut reader, 128).await.unwrap().expect("first");
        assert!(first.ends_with(" [truncated]") && first.len() <= 128 + " [truncated]".len());
        assert_eq!(read_bounded_line(&mut reader, 128).await.unwrap().as_deref(), Some("second line"));
        assert_eq!(read_bounded_line(&mut reader, 128).await.unwrap(), None);
    }

    #[tokio::test]
    async fn detach_verifies_descendant_before_signaling_and_skips_recycled_pid() {
        let sb = farsite_game_testkit::GameSandbox::new("det");
        let host = Arc::new(FakeHost::new());
        *host.descendant_match.lock().unwrap() = false;
        let spec = FrameworkSpec {
            framework: GameFrameworkKind::Raylib,
            ui: GameUiKind::Custom,
            language: GameLanguageKind::Rust,
        };
        let mut adapter = FrameworkAdapter::with_host(spec, Arc::clone(&host) as Arc<dyn HostInspector>);
        let script = blocking_shell_cmd(&sb, "true");
        adapter
            .launch(LaunchConfig {
                engine: GameEngineKind::External,
                target_path: "/bin/sh".into(),
                args: vec!["-c".into(), script],
                enable_accessibility: false,
            })
            .await
            .expect("launch shell");
        adapter.active_pid = Some(std::process::id());
        adapter.detach().await.unwrap();
        assert_eq!(host.descendant_checks.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn resolve_launch_command_dispatches_artifacts_and_app_bundles() {
        let sb = farsite_game_testkit::GameSandbox::new("lch");
        let (dll, jar, py, love, bin) = (
            sb.file("G.dll"),
            sb.file("G.jar"),
            sb.file("m.py"),
            sb.file("game.love"),
            sb.file("game"),
        );
        let app_exe = sb.dir("Space.app/Contents/MacOS").join("Space");
        for p in [&dll, &jar, &py, &love, &bin, &app_exe] {
            std::fs::write(p, b"").unwrap();
        }
        let extra = vec!["--windowed".to_string()];

        assert_eq!(resolve_launch_command(dll.to_str().unwrap(), &extra).unwrap().0, PathBuf::from("dotnet"));
        let (pj, aj, _) = resolve_launch_command(jar.to_str().unwrap(), &extra).unwrap();
        assert_eq!(pj, PathBuf::from("java"));
        assert!(aj.contains(&"-jar".into()) && aj.contains(&"--windowed".into()));
        assert_eq!(resolve_launch_command(py.to_str().unwrap(), &extra).unwrap().0, PathBuf::from("python3"));
        let (pl, al, _) = resolve_launch_command(love.to_str().unwrap(), &extra).unwrap();
        assert!(pl.to_string_lossy().ends_with("love"));
        assert_eq!(al, vec![love.to_string_lossy().to_string(), "--windowed".into()]);
        assert_eq!(resolve_launch_command(bin.to_str().unwrap(), &extra).unwrap().0, bin);
        assert_eq!(resolve_launch_command(sb.file("Space.app").to_str().unwrap(), &[]).unwrap().0, app_exe);
    }

    #[test]
    fn resolve_launch_command_rejects_directories_and_resolves_path_cmd() {
        let sb = farsite_game_testkit::GameSandbox::new("lchrej");
        let dir = sb.dir("project_dir");
        assert!(resolve_launch_command(dir.to_str().unwrap(), &[]).is_err());
        assert!(resolve_launch_command("/nonexistent/farsite-missing-bin", &[]).is_err());
        #[cfg(unix)]
        {
            let (p_sh, _, wd_sh) = resolve_launch_command("sh", &[]).unwrap();
            assert!(p_sh.ends_with("sh") && wd_sh.is_none());
        }
    }

    #[test]
    fn resolve_attach_target_covers_all_framework_prefixes_and_ambiguity() {
        let wins = vec![
            sample_window(101, "Dungeon Alpha", 800.0, 600.0),
            sample_window(202, "Dungeon Beta", 800.0, 600.0),
        ];
        for (raw, expected) in [
            ("sdl3://101", 101),
            ("raylib://101", 101),
            ("monogame://202", 202),
            ("libgdx://101", 101),
            ("love://202", 202),
            ("bevy://101", 101),
            ("phaser://202", 202),
            ("pid://202", 202),
        ] {
            assert_eq!(resolve_attach_target(raw, &wins).unwrap(), (expected, None));
        }
        assert_eq!(resolve_attach_target("window://beta", &wins).unwrap(), (202, Some("Dungeon Beta".into())));
        let amb = resolve_attach_target("window:dungeon", &wins).unwrap_err();
        assert_eq!(amb.code, DiagnosticCode::InvalidQuery);
        assert!(amb.message.contains("101") && amb.message.contains("202"));
        assert_eq!(resolve_attach_target("window:nowhere", &wins).unwrap_err().code, DiagnosticCode::Detached);
        assert_eq!(resolve_attach_target("foo:bar", &wins).unwrap_err().code, DiagnosticCode::InvalidQuery);
    }

    async fn assert_unsupported_contract(spec: FrameworkSpec, display: &str, sdk_cmd: &str) {
        let mut a = FrameworkAdapter::with_host(spec, Arc::new(FakeHost::new()));
        let c = a.capabilities();
        assert_eq!((c.lifecycle, c.telemetry, c.scene), (CapabilitySource::EngineNative, CapabilitySource::EngineNative, CapabilitySource::Unsupported));
        assert_eq!((c.ui, c.input, c.renderer, c.clock), (CapabilitySource::CoreDefault, CapabilitySource::CoreDefault, CapabilitySource::CoreDefault, CapabilitySource::CoreDefault));
        assert!(!c.deep_buffers && !c.invoke && !c.single_step);
        assert!(matches!(a.clock_op(&ClockOp::Status).await.unwrap(), AdapterDispatch::UseCoreDefault));

        let msgs = [
            a.scene_tree().await.unwrap().err_unsupported(),
            a.camera().await.unwrap().err_unsupported(),
            a.raycast(1.0, 2.0).await.unwrap().err_unsupported(),
            a.get_props(1).await.unwrap().err_unsupported(),
            a.set_prop(1, "k", Value::from(1)).await.unwrap().err_unsupported(),
            a.watch_props(&[1]).await.unwrap().err_unsupported(),
            a.invoke("p", "m", &[]).await.unwrap().err_unsupported(),
            a.capture_buffers(&[BufferKind::Depth]).await.unwrap().err_unsupported(),
            a.set_debug_draw(DebugDrawMode::Wireframe).await.unwrap().err_unsupported(),
            a.clock_op(&ClockOp::Pause).await.unwrap().err_unsupported(),
            a.audio_set_muted(true).await.unwrap().err_unsupported(),
            a.scene_load("lvl").await.unwrap().err_unsupported(),
            a.console_command("cmd").await.unwrap().err_unsupported(),
        ];
        for msg in msgs {
            assert!(msg.contains(display) && msg.contains(spec.ui.as_str()) && msg.contains(spec.language.as_str()) && msg.contains(sdk_cmd), "bad msg: {msg}");
        }
    }

    trait ExpectUnsupported {
        fn err_unsupported(self) -> String;
    }
    impl<T: std::fmt::Debug> ExpectUnsupported for AdapterDispatch<T> {
        fn err_unsupported(self) -> String {
            match self {
                AdapterDispatch::Unsupported(m) => m,
                other => panic!("expected Unsupported, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn all_three_frameworks_enforce_capability_matrix_and_unsupported_contract() {
        let cases = [
            (GameFrameworkKind::Sdl3, GameUiKind::RmlUi, GameLanguageKind::Python, "SDL3", "farsite-game sdk install --language python"),
            (GameFrameworkKind::Raylib, GameUiKind::Raygui, GameLanguageKind::Go, "Raylib", "farsite-game sdk install --language go"),
            (GameFrameworkKind::MonoGame, GameUiKind::Myra, GameLanguageKind::Csharp, "MonoGame", "farsite-game sdk install --language csharp"),
            (GameFrameworkKind::LibGdx, GameUiKind::Scene2d, GameLanguageKind::Java, "LibGDX", "farsite-game sdk install --language java"),
            (GameFrameworkKind::Love, GameUiKind::Custom, GameLanguageKind::Lua, "LÖVE", "farsite-game sdk install --language lua"),
            (GameFrameworkKind::Sfml, GameUiKind::ImGui, GameLanguageKind::Cpp, "SFML", "farsite-game sdk install --language cpp"),
            (GameFrameworkKind::Fna, GameUiKind::Myra, GameLanguageKind::Csharp, "FNA", "farsite-game sdk install --language csharp"),
            (GameFrameworkKind::Pygame, GameUiKind::PygameGui, GameLanguageKind::Python, "Pygame", "farsite-game sdk install --language python"),
            (GameFrameworkKind::Cocos2dx, GameUiKind::CocosUi, GameLanguageKind::Cpp, "Cocos2d-x", "farsite-game sdk install --language cpp"),
            (GameFrameworkKind::RenPy, GameUiKind::RenPyScreens, GameLanguageKind::Python, "Ren'Py", "farsite-game sdk install --language python"),
        ];
        for (framework, ui, language, display, sdk_cmd) in cases {
            assert_unsupported_contract(FrameworkSpec { framework, ui, language }, display, sdk_cmd).await;
        }
    }

    #[tokio::test]
    async fn targets_deduplicates_runtime_and_window_entries_and_caps_failed_probes() {
        let host = Arc::new(FakeHost::new());
        *host.runtime_info.lock().unwrap() = Some(sample_runtime("jvm", 4444, "21.0.5", "Sdl3JvmGame.jar"));
        *host.windows.lock().unwrap() = vec![
            sample_window(4444, "Dup", 640.0, 480.0),
            sample_window(5555, "Other", 800.0, 600.0),
        ];
        let spec = FrameworkSpec {
            framework: GameFrameworkKind::Sdl3,
            ui: GameUiKind::ImGui,
            language: GameLanguageKind::Java,
        };
        let mut adapter = FrameworkAdapter::with_host(spec, Arc::clone(&host) as Arc<dyn HostInspector>)
            .with_probe_cooldown(Duration::from_millis(0));

        let list = adapter.targets().await.unwrap();
        assert_eq!((list.len(), list[0].pid, list[1].pid), (2, Some(4444), Some(5555)));
        assert!(list[0].title.contains("Sdl3JvmGame.jar") && list[0].endpoint.as_deref() == Some("sdl3://4444"));

        *host.runtime_info.lock().unwrap() = None;
        adapter.attach("pid:5555").await.unwrap();
        for _ in 0..8 {
            adapter.sync_snapshot().await.unwrap();
        }
        assert_eq!(host.runtime_probes.load(Ordering::SeqCst), usize::from(MAX_RUNTIME_PROBE_ATTEMPTS));
    }

    #[tokio::test]
    async fn launch_reports_early_exit_stderr_and_rejects_empty_target() {
        let spec = FrameworkSpec {
            framework: GameFrameworkKind::MonoGame,
            ui: GameUiKind::Custom,
            language: GameLanguageKind::Csharp,
        };
        let mut adapter = FrameworkAdapter::with_host(spec, Arc::new(FakeHost::new()));
        let empty = adapter
            .launch(LaunchConfig {
                engine: GameEngineKind::External,
                target_path: "   ".into(),
                args: vec![],
                enable_accessibility: false,
            })
            .await
            .unwrap_err();
        assert_eq!(empty.code, DiagnosticCode::InvalidQuery);

        let crash = adapter
            .launch(LaunchConfig {
                engine: GameEngineKind::External,
                target_path: "/bin/sh".into(),
                args: vec!["-c".into(), "echo 'missing libSDL3' >&2; exit 2".into()],
                enable_accessibility: false,
            })
            .await
            .unwrap_err();
        assert_eq!(crash.code, DiagnosticCode::EngineError);
        assert!(crash.message.contains("missing libSDL3"));
    }

    #[tokio::test]
    async fn libgdx_attach_surfaces_jvm_runtime_metadata_and_counters() {
        let host = Arc::new(FakeHost::new());
        let mut details = BTreeMap::new();
        details.insert("threads_live".into(), Value::from(14));
        details.insert("gc_collections".into(), Value::from(6));
        *host.runtime_info.lock().unwrap() = Some(RuntimeProcessInfo {
            runtime: "jvm".into(),
            pid: 7070,
            runtime_version: Some("21.0.5".into()),
            entrypoint: Some("DesktopLauncher.jar".into()),
            command_line: Some("java -jar DesktopLauncher.jar".into()),
            os: None,
            arch: None,
            details,
        });
        let spec = FrameworkSpec {
            framework: GameFrameworkKind::LibGdx,
            ui: GameUiKind::Scene2d,
            language: GameLanguageKind::Java,
        };
        let mut adapter = FrameworkAdapter::with_host(spec, host);
        adapter.attach("libgdx://7070").await.unwrap();
        let meta = adapter.runtime_metadata().expect("jvm runtime metadata");
        assert_eq!(meta["runtime"]["runtime"], "jvm");
        assert_eq!(meta["runtime"]["runtime_version"], "21.0.5");
        assert_eq!(meta["runtime"]["details"]["threads_live"], 14);
        assert_eq!(meta["runtime"]["details"]["gc_collections"], 6);
    }

    #[tokio::test]
    async fn gamemaker_profile_has_native_identity_and_no_sdl_leak() {
        let mut gm = FrameworkAdapter::gamemaker_with_host(Arc::new(FakeHost::new()));
        assert_eq!(gm.engine_kind(), GameEngineKind::GameMaker);
        assert!(gm.framework_spec().is_none());
        let AdapterDispatch::Unsupported(msg) = gm.scene_tree().await.unwrap() else {
            panic!("expected Unsupported");
        };
        assert!(msg.contains("GameMaker") && msg.contains("farsite-game sdk install --language cpp"));
        let info = gm.attach("gamemaker://7070").await.unwrap();
        assert_eq!(info.engine, GameEngineKind::GameMaker);
        assert_eq!(info.endpoint.as_deref(), Some("gamemaker://7070"));
    }
}
