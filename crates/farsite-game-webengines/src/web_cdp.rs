//! Shared zero-injection CDP engine adapter backing **RPG Maker (MV/MZ)**, **GDevelop**,
//! and **Phaser** over [`farsite_game_runtime::cdp::CdpSession`].

use crate::browser::{
    ManagedBrowser, resolve_local_html_file_url, validate_launch_http_url,
};
use crate::snapshot::{CachedWebSnapshot, parse_web_snapshot};
use base64::Engine as _;
use farsite_game_adapter::{
    AdapterDispatch, AdapterFuture, AdapterResult, BufferCapture, EngineAdapter, FrameCapture,
    RaycastHit,
};
use farsite_game_frameworks::{FrameworkAdapter, HostInspector};
use farsite_game_proto::{
    AudioSnapshot, BufferKind, CameraState, CapabilitySet, CapabilitySource, ClockOp, ClockState,
    DebugDrawMode, DiagnosticCode, FrameworkSpec, GameDiagnostic, GameEngineKind,
    GameFrameworkKind, GameLanguageKind, GameUiKind, InputEvent, LaunchConfig, LogEntry,
    PerfMetrics, TargetInfo, UiActionOp, UiNode, WorldEntity,
};
use farsite_game_runtime::cdp::{
    CdpSession, build_dom_action_js, dispatch_cdp_input, parse_loopback_cdp_target,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Engine- or framework-specific JavaScript inspection profile plugged into [`WebCdpEngineAdapter`].
#[derive(Debug, Clone, Copy)]
pub struct WebEngineProfile {
    pub engine: GameEngineKind,
    pub id_slug: &'static str,
    pub display_name: &'static str,
    pub snapshot_js: &'static str,
    pub allowed_props: &'static [&'static str],
    pub set_prop_fn: fn(entity_id: u64, key: &str, value_json: &str) -> String,
    pub clock_pause_js: &'static str,
    pub clock_resume_js: &'static str,
    pub clock_scale_fn: Option<fn(scale: f32) -> String>,
    pub clock_step_fn: Option<fn(frames: u32) -> String>,
    pub ui_action_fn: Option<fn(ui_id: u64, op: &UiActionOp) -> Option<String>>,
    pub scene_load_fn: Option<fn(scene: &str) -> String>,
    pub audio_mute_fn: Option<fn(muted: bool) -> String>,
    pub headed_env_vars: &'static [&'static str],
    pub sdk_hint: &'static str,
}

/// Shared CDP + OS-fallback [`EngineAdapter`] parameterized by a [`WebEngineProfile`].
pub struct WebCdpEngineAdapter {
    profile: WebEngineProfile,
    framework_spec: Option<FrameworkSpec>,
    fallback: FrameworkAdapter,
    cdp: Option<CdpSession>,
    browser: Option<ManagedBrowser>,
    target: Option<TargetInfo>,
    snap: CachedWebSnapshot,
}

impl WebCdpEngineAdapter {
    pub fn new(profile: WebEngineProfile) -> Self {
        let fb_spec = FrameworkSpec {
            framework: GameFrameworkKind::Phaser,
            ui: GameUiKind::Dom,
            language: GameLanguageKind::Js,
        };
        Self::build(profile, None, FrameworkAdapter::new(fb_spec))
    }

    pub fn with_host(profile: WebEngineProfile, host: Arc<dyn HostInspector>) -> Self {
        let fb_spec = FrameworkSpec {
            framework: GameFrameworkKind::Phaser,
            ui: GameUiKind::Dom,
            language: GameLanguageKind::Js,
        };
        Self::build(profile, None, FrameworkAdapter::with_host(fb_spec, host))
    }

    pub fn for_framework(profile: WebEngineProfile, spec: FrameworkSpec) -> Self {
        Self::build(profile, Some(spec), FrameworkAdapter::new(spec))
    }

    pub fn for_framework_with_host(
        profile: WebEngineProfile,
        spec: FrameworkSpec,
        host: Arc<dyn HostInspector>,
    ) -> Self {
        Self::build(profile, Some(spec), FrameworkAdapter::with_host(spec, host))
    }

    fn build(
        profile: WebEngineProfile,
        framework_spec: Option<FrameworkSpec>,
        fallback: FrameworkAdapter,
    ) -> Self {
        Self {
            profile,
            framework_spec,
            fallback,
            cdp: None,
            browser: None,
            target: None,
            snap: CachedWebSnapshot {
                scene: profile.display_name.into(),
                time_scale: 1.0,
                ..Default::default()
            },
        }
    }

    async fn refresh_cdp(&mut self) -> Result<(), String> {
        let Some(ref cdp) = self.cdp else {
            return Ok(());
        };
        let val = cdp.evaluate_json(self.profile.snapshot_js).await?;
        let next_tick = self.snap.tick + 1;
        let prev_scale = self.snap.time_scale;
        self.snap = parse_web_snapshot(self.profile.display_name, &val, next_tick, prev_scale);
        Ok(())
    }

    async fn cleanup_browser(&mut self) {
        if let Some(cdp) = self.cdp.take() {
            cdp.close();
        }
        if let Some(mut browser) = self.browser.take() {
            browser.shutdown().await;
        }
        self.target = None;
    }

    async fn launch_browser_url(&mut self, url: &str) -> Result<TargetInfo, GameDiagnostic> {
        let (browser, cdp) = ManagedBrowser::launch(
            self.profile.id_slug,
            self.profile.display_name,
            self.profile.headed_env_vars,
            url,
        )
        .await?;
        let pid = browser.pid();
        let ep = cdp.endpoint().to_string();
        self.browser = Some(browser);
        self.cdp = Some(cdp);
        let _ = self.refresh_cdp().await;
        let info = TargetInfo {
            id: format!("{}-{}", self.profile.id_slug, pid.unwrap_or(0)),
            engine: self.profile.engine,
            title: self.snap.scene.clone(),
            pid,
            endpoint: Some(ep),
        };
        self.target = Some(info.clone());
        Ok(info)
    }
}

impl EngineAdapter for WebCdpEngineAdapter {
    fn engine_kind(&self) -> GameEngineKind {
        self.profile.engine
    }

    fn framework_spec(&self) -> Option<FrameworkSpec> {
        self.framework_spec
    }

    fn active_pid(&self) -> Option<u32> {
        self.target
            .as_ref()
            .and_then(|t| t.pid)
            .or_else(|| self.fallback.active_pid())
    }

    fn observed_viewport(&self) -> Option<(u32, u32)> {
        self.snap
            .viewport
            .or_else(|| self.fallback.observed_viewport())
    }

    fn runtime_metadata(&self) -> Option<Value> {
        if let Some(ref cdp) = self.cdp {
            let mut obj = serde_json::Map::new();
            if self.framework_spec.is_some() {
                obj.insert("framework".into(), json!(self.profile.id_slug));
                if let Some(ref v) = self.snap.version {
                    obj.insert("framework_version".into(), json!(v));
                }
            } else {
                obj.insert("engine".into(), json!(self.profile.id_slug));
                if let Some(ref v) = self.snap.version {
                    obj.insert("engine_version".into(), json!(v));
                }
            }
            if let Some(ref r) = self.snap.renderer {
                obj.insert("renderer".into(), json!(r));
            }
            obj.insert("cdp_endpoint".into(), json!(cdp.endpoint()));
            for (k, v) in &self.snap.extras {
                obj.insert(k.clone(), v.clone());
            }
            return Some(Value::Object(obj));
        }
        self.fallback.runtime_metadata()
    }

    fn capabilities(&self) -> CapabilitySet {
        if self.cdp.is_some() {
            return CapabilitySet {
                lifecycle: CapabilitySource::EngineNative,
                scene: CapabilitySource::EngineNative,
                ui: CapabilitySource::EngineNative,
                input: CapabilitySource::EngineNative,
                renderer: CapabilitySource::EngineNative,
                clock: CapabilitySource::EngineNative,
                telemetry: CapabilitySource::EngineNative,
                deep_buffers: false,
                invoke: false,
                single_step: self.profile.clock_step_fn.is_some(),
            };
        }
        self.fallback.capabilities()
    }

    fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
        Box::pin(async move {
            let mut out = Vec::new();
            if let Some(ref t) = self.target {
                out.push(t.clone());
            }
            for mut t in self.fallback.targets().await? {
                t.engine = self.profile.engine;
                if !out.iter().any(|x| x.id == t.id) {
                    out.push(t);
                }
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
            let raw = config.target_path.trim().to_string();
            if raw.starts_with("http://") || raw.starts_with("https://") {
                let valid = validate_launch_http_url(&raw)
                    .map_err(|m| diag(DiagnosticCode::InvalidQuery, m))?;
                return self.launch_browser_url(&valid).await;
            }
            if let Some(file_url) = resolve_local_html_file_url(&raw)
                .map_err(|m| diag(DiagnosticCode::InvalidQuery, m))?
            {
                return self.launch_browser_url(&file_url).await;
            }
            let mut info = self.fallback.launch(config).await?;
            info.engine = self.profile.engine;
            Ok(info)
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        let raw = target.trim().to_string();
        Box::pin(async move {
            let _ = self.detach().await;
            let stripped = raw
                .strip_prefix(&format!("{}://", self.profile.id_slug))
                .filter(|r| r.starts_with("http://") || r.starts_with("ws://") || r.starts_with("127.0.0.1") || r.starts_with("localhost"))
                .map(|r| {
                    if r.starts_with("http://") || r.starts_with("ws://") {
                        r.to_string()
                    } else {
                        format!("http://{r}")
                    }
                })
                .unwrap_or_else(|| raw.clone());

            if stripped.starts_with("http://")
                || stripped.starts_with("ws://")
                || stripped.starts_with("cdp://")
            {
                let _ = parse_loopback_cdp_target(&stripped)
                    .map_err(|m| diag(DiagnosticCode::InvalidQuery, m))?;
                let cdp = CdpSession::connect(&stripped)
                    .await
                    .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
                let ep = cdp.endpoint().to_string();
                self.cdp = Some(cdp);
                let _ = self.refresh_cdp().await;
                let info = TargetInfo {
                    id: format!("{}-cdp:{ep}", self.profile.id_slug),
                    engine: self.profile.engine,
                    title: self.snap.scene.clone(),
                    pid: None,
                    endpoint: Some(ep),
                };
                self.target = Some(info.clone());
                return Ok(info);
            }

            let pid_target = raw
                .strip_prefix(&format!("{}://", self.profile.id_slug))
                .map(|p| format!("pid:{p}"))
                .unwrap_or(raw);
            let mut info = self.fallback.attach(&pid_target).await?;
            info.engine = self.profile.engine;
            Ok(info)
        })
    }

    fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
        Box::pin(async move {
            self.cleanup_browser().await;
            self.fallback.detach().await
        })
    }

    fn sync_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            if self.cdp.is_some() {
                self.refresh_cdp()
                    .await
                    .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
                return Ok(AdapterDispatch::Handled(()));
            }
            self.fallback.sync_snapshot().await
        })
    }

    fn scene_name(&mut self) -> AdapterFuture<'_, AdapterResult<(String, u64)>> {
        if self.cdp.is_some() {
            let s = self.snap.scene.clone();
            return Box::pin(async move { Ok(AdapterDispatch::Handled((s, 1))) });
        }
        self.fallback.scene_name()
    }

    fn scene_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<WorldEntity>>> {
        if self.cdp.is_some() {
            let ents = self.snap.entities.clone();
            return Box::pin(async move { Ok(AdapterDispatch::Handled(ents)) });
        }
        let msg = format!(
            "scene_tree requires a CDP endpoint (`attach http://127.0.0.1:9222`) for {} or {}",
            self.profile.display_name, self.profile.sdk_hint
        );
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn camera(&mut self) -> AdapterFuture<'_, AdapterResult<Option<CameraState>>> {
        if self.cdp.is_some() {
            let cam = self.snap.camera.clone();
            return Box::pin(async move { Ok(AdapterDispatch::Handled(cam)) });
        }
        self.fallback.camera()
    }

    fn ui_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<UiNode>>> {
        if self.cdp.is_some() {
            let nodes = self.snap.ui.clone();
            return Box::pin(async move { Ok(AdapterDispatch::Handled(nodes)) });
        }
        Box::pin(async { Ok(AdapterDispatch::UseCoreDefault) })
    }

    fn ui_action(&mut self, ui_id: u64, op: &UiActionOp) -> AdapterFuture<'_, AdapterResult<()>> {
        let op_clone = op.clone();
        Box::pin(async move {
            let Some(ref cdp) = self.cdp else {
                return Ok(AdapterDispatch::UseCoreDefault);
            };
            let expr = if let Some(custom_fn) = self.profile.ui_action_fn
                && let Some(js) = custom_fn(ui_id, &op_clone)
            {
                js
            } else {
                let idx = ui_id.checked_sub(10_001).ok_or_else(|| {
                    diag(DiagnosticCode::InvalidQuery, format!("unknown UI node {ui_id}"))
                })?;
                build_dom_action_js(idx, &op_clone)
            };
            let ok = cdp
                .evaluate_json(&expr)
                .await
                .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
            if ok.as_bool() != Some(true) {
                return Err(diag(
                    DiagnosticCode::Detached,
                    format!("UI node {ui_id} is no longer visible or enabled"),
                ));
            }
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn get_props(
        &mut self,
        entity_id: u64,
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<String, Value>>> {
        if self.cdp.is_some() {
            let props = self
                .snap
                .entities
                .iter()
                .find(|e| e.id == entity_id)
                .map(|e| e.properties.clone())
                .unwrap_or_default();
            return Box::pin(async move { Ok(AdapterDispatch::Handled(props)) });
        }
        self.fallback.get_props(entity_id)
    }

    fn set_prop(
        &mut self,
        entity_id: u64,
        key: &str,
        value: Value,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        let key_owned = key.to_string();
        Box::pin(async move {
            let Some(ref cdp) = self.cdp else {
                return self.fallback.set_prop(entity_id, &key_owned, value).await;
            };
            let allowed = self.profile.allowed_props.contains(&key_owned.as_str())
                || (self.profile.engine == GameEngineKind::RpgMaker
                    && (key_owned.starts_with("var:") || key_owned.starts_with("switch:")));
            if !allowed {
                return Err(diag(
                    DiagnosticCode::InvalidQuery,
                    format!(
                        "unsupported {} property '{key_owned}'; allowed: {}",
                        self.profile.display_name,
                        self.profile.allowed_props.join(", ")
                    ),
                ));
            }
            let val_json = serde_json::to_string(&value)
                .map_err(|e| diag(DiagnosticCode::InvalidQuery, e.to_string()))?;
            let expr = (self.profile.set_prop_fn)(entity_id, &key_owned, &val_json);
            let ok = cdp
                .evaluate_json(&expr)
                .await
                .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
            if ok.as_bool() != Some(true) {
                return Err(diag(
                    DiagnosticCode::Detached,
                    format!("{} entity {entity_id} not found", self.profile.display_name),
                ));
            }
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn watch_props(
        &mut self,
        entity_ids: &[u64],
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<u64, BTreeMap<String, Value>>>> {
        if self.cdp.is_some() {
            let mut out = BTreeMap::new();
            for &id in entity_ids {
                if let Some(ent) = self.snap.entities.iter().find(|e| e.id == id) {
                    out.insert(id, ent.properties.clone());
                }
            }
            return Box::pin(async move { Ok(AdapterDispatch::Handled(out)) });
        }
        self.fallback.watch_props(entity_ids)
    }

    fn capture_frame(&mut self) -> AdapterFuture<'_, AdapterResult<FrameCapture>> {
        Box::pin(async move {
            let Some(ref cdp) = self.cdp else {
                return Ok(AdapterDispatch::UseCoreDefault);
            };
            let res = cdp
                .send("Page.captureScreenshot", json!({ "format": "png" }))
                .await
                .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
            let b64 = res
                .get("data")
                .and_then(Value::as_str)
                .ok_or_else(|| diag(DiagnosticCode::EngineError, "missing screenshot data"))?;
            let png = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| diag(DiagnosticCode::EngineError, format!("decode base64 PNG: {e}")))?;
            let img = image::load_from_memory(&png)
                .map_err(|e| diag(DiagnosticCode::EngineError, format!("decode PNG: {e}")))?
                .to_rgba8();
            let (width, height) = img.dimensions();
            Ok(AdapterDispatch::Handled(FrameCapture::Rgba {
                width,
                height,
                bytes: img.into_raw(),
            }))
        })
    }

    fn send_input(&mut self, event: &InputEvent) -> AdapterFuture<'_, AdapterResult<()>> {
        let ev = event.clone();
        Box::pin(async move {
            let Some(ref cdp) = self.cdp else {
                return Ok(AdapterDispatch::UseCoreDefault);
            };
            dispatch_cdp_input(cdp, &ev)
                .await
                .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn clock_state(&mut self) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        if self.cdp.is_some() {
            let st = ClockState {
                tick: self.snap.tick,
                sim_time_secs: self.snap.tick as f64 / 60.0,
                paused: self.snap.paused,
                time_scale: self.snap.time_scale,
            };
            return Box::pin(async move { Ok(AdapterDispatch::Handled(st)) });
        }
        Box::pin(async { Ok(AdapterDispatch::UseCoreDefault) })
    }

    fn clock_op(&mut self, op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let op_clone = op.clone();
        Box::pin(async move {
            let Some(ref cdp) = self.cdp else {
                return self.fallback.clock_op(&op_clone).await;
            };
            match op_clone {
                ClockOp::Status => {}
                ClockOp::Pause => {
                    let _ = cdp.evaluate_json(self.profile.clock_pause_js).await;
                    self.snap.paused = true;
                }
                ClockOp::Resume => {
                    let _ = cdp.evaluate_json(self.profile.clock_resume_js).await;
                    self.snap.paused = false;
                }
                ClockOp::TimeScale { scale } => {
                    if !scale.is_finite() || scale < 0.0 {
                        return Err(diag(
                            DiagnosticCode::InvalidQuery,
                            format!("time_scale must be finite and >= 0.0 (got {scale})"),
                        ));
                    }
                    if let Some(scale_fn) = self.profile.clock_scale_fn {
                        let expr = scale_fn(scale);
                        let _ = cdp.evaluate_json(&expr).await;
                        self.snap.time_scale = scale;
                    } else {
                        return Ok(AdapterDispatch::Unsupported(format!(
                            "{} does not expose timeScale externally; use `clock pause|resume` or {}",
                            self.profile.display_name, self.profile.sdk_hint
                        )));
                    }
                }
                ClockOp::Step { frames } => {
                    if let Some(step_fn) = self.profile.clock_step_fn {
                        let n = frames.min(600);
                        let expr = step_fn(n);
                        let _ = cdp.evaluate_json(&expr).await;
                        self.snap.tick = self.snap.tick.saturating_add(u64::from(n));
                    } else {
                        return Ok(AdapterDispatch::Unsupported(format!(
                            "{} single-step is not exposed over CDP; use `clock pause|resume` or {}",
                            self.profile.display_name, self.profile.sdk_hint
                        )));
                    }
                }
            }
            Ok(AdapterDispatch::Handled(ClockState {
                tick: self.snap.tick,
                sim_time_secs: self.snap.tick as f64 / 60.0,
                paused: self.snap.paused,
                time_scale: self.snap.time_scale,
            }))
        })
    }

    fn perf_metrics(&mut self) -> AdapterFuture<'_, AdapterResult<PerfMetrics>> {
        if self.cdp.is_some() {
            let fps = self.snap.fps;
            let frame_time_ms = fps.filter(|&f| f > 0.0).map(|f| 1000.0 / f);
            return Box::pin(async move {
                Ok(AdapterDispatch::Handled(PerfMetrics {
                    fps,
                    frame_time_ms,
                    ..Default::default()
                }))
            });
        }
        Box::pin(async { Ok(AdapterDispatch::UseCoreDefault) })
    }

    fn drain_logs(&mut self, since_seq: u64) -> AdapterFuture<'_, AdapterResult<Vec<LogEntry>>> {
        if let Some(ref cdp) = self.cdp {
            let entries = cdp.drain_logs(since_seq);
            return Box::pin(async move { Ok(AdapterDispatch::Handled(entries)) });
        }
        self.fallback.drain_logs(since_seq)
    }

    fn raycast(&mut self, x: f32, y: f32) -> AdapterFuture<'_, AdapterResult<Vec<RaycastHit>>> {
        if self.cdp.is_some() {
            let mut hits: Vec<RaycastHit> = self
                .snap
                .entities
                .iter()
                .filter(|e| e.active && e.in_frustum)
                .filter_map(|e| {
                    let (rx, ry, rw, rh) = match e.screen_rect {
                        Some(r) if r.width > 0.0 && r.height > 0.0 => (r.x, r.y, r.width, r.height),
                        _ => (e.transform.position.x, e.transform.position.y, 32.0, 32.0),
                    };
                    (x >= rx && x <= rx + rw && y >= ry && y <= ry + rh).then(|| {
                        let cx = rx + rw * 0.5;
                        let cy = ry + rh * 0.5;
                        let dist = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
                        RaycastHit {
                            entity_id: e.id,
                            name: e.name.clone(),
                            distance: Some(dist),
                        }
                    })
                })
                .collect();
            hits.sort_by(|a, b| {
                a.distance
                    .unwrap_or(f32::INFINITY)
                    .total_cmp(&b.distance.unwrap_or(f32::INFINITY))
            });
            return Box::pin(async move { Ok(AdapterDispatch::Handled(hits)) });
        }
        self.fallback.raycast(x, y)
    }

    fn invoke(
        &mut self,
        target: &str,
        method: &str,
        args: &[Value],
    ) -> AdapterFuture<'_, AdapterResult<Value>> {
        self.fallback.invoke(target, method, args)
    }

    fn capture_buffers(
        &mut self,
        kinds: &[BufferKind],
    ) -> AdapterFuture<'_, AdapterResult<Vec<BufferCapture>>> {
        self.fallback.capture_buffers(kinds)
    }

    fn set_debug_draw(&mut self, mode: DebugDrawMode) -> AdapterFuture<'_, AdapterResult<()>> {
        self.fallback.set_debug_draw(mode)
    }

    fn audio_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<AudioSnapshot>> {
        if self.cdp.is_some()
            && let Some(audio) = self.snap.audio.clone()
        {
            return Box::pin(async move { Ok(AdapterDispatch::Handled(audio)) });
        }
        Box::pin(async { Ok(AdapterDispatch::UseCoreDefault) })
    }

    fn audio_set_muted(&mut self, muted: bool) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            let Some(ref cdp) = self.cdp else {
                return self.fallback.audio_set_muted(muted).await;
            };
            let Some(mute_fn) = self.profile.audio_mute_fn else {
                return self.fallback.audio_set_muted(muted).await;
            };
            let expr = mute_fn(muted);
            let ok = cdp
                .evaluate_json(&expr)
                .await
                .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
            if ok.as_bool() != Some(true) {
                return Err(diag(
                    DiagnosticCode::EngineError,
                    format!("{} audio manager not available to toggle mute", self.profile.display_name),
                ));
            }
            if let Some(ref mut audio) = self.snap.audio {
                audio.muted = muted;
                if muted {
                    audio.silent = true;
                }
            }
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn scene_load(&mut self, path: &str) -> AdapterFuture<'_, AdapterResult<()>> {
        let scene = path.trim().to_string();
        Box::pin(async move {
            let Some(ref cdp) = self.cdp else {
                return self.fallback.scene_load(&scene).await;
            };
            let Some(load_fn) = self.profile.scene_load_fn else {
                return self.fallback.scene_load(&scene).await;
            };
            if scene.is_empty() {
                return Err(diag(DiagnosticCode::InvalidQuery, "scene name cannot be empty"));
            }
            let expr = load_fn(&scene);
            let ok = cdp
                .evaluate_json(&expr)
                .await
                .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
            if ok.as_bool() != Some(true) {
                return Err(diag(
                    DiagnosticCode::InvalidQuery,
                    format!("{} scene '{scene}' could not be loaded", self.profile.display_name),
                ));
            }
            self.snap.scene = scene;
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn console_command(&mut self, command: &str) -> AdapterFuture<'_, AdapterResult<Value>> {
        self.fallback.console_command(command)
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

    #[tokio::test]
    async fn launch_rejects_remote_and_metadata_urls_by_default() {
        let mut adapter = crate::GDevelopAdapter::new();
        for bad in [
            "http://169.254.169.254/latest/meta-data/",
            "https://evil.example/index.html",
            "http://user:pass@127.0.0.1:8080/",
        ] {
            let err = adapter
                .launch(LaunchConfig {
                    engine: GameEngineKind::GDevelop,
                    target_path: bad.into(),
                    args: vec![],
                    enable_accessibility: false,
                })
                .await
                .unwrap_err();
            assert_eq!(err.code, DiagnosticCode::InvalidQuery, "url={bad}");
        }
    }

    #[tokio::test]
    async fn clock_op_rejects_non_finite_and_negative_time_scales() {
        let mut adapter = crate::GDevelopAdapter::new();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            use futures_util::{SinkExt, StreamExt};
            let (mut tx, mut rx) = ws.split();
            while let Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt))) = rx.next().await {
                let id = serde_json::from_str::<Value>(&txt).unwrap()["id"].as_u64().unwrap_or(0);
                let _ = tx.send(tokio_tungstenite::tungstenite::Message::Text(json!({ "id": id, "result": { "result": { "value": {} } } }).to_string().into())).await;
            }
        });
        adapter.attach(&format!("ws://{addr}/devtools/page/1")).await.unwrap();
        for bad in [f32::NAN, f32::INFINITY, -0.5] {
            let err = adapter.clock_op(&ClockOp::TimeScale { scale: bad }).await.unwrap_err();
            assert_eq!(err.code, DiagnosticCode::InvalidQuery);
        }
        adapter.detach().await.unwrap();
        srv.abort();
    }
}
