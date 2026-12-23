//! Reusable [`SdkOverlayAdapter`] composing an optional same-PID Language SDK ([`SdkAdapter`])
//! on top of any [`EngineAdapter`] at the `EngineAdapter` seam.
//!
//! Probes localhost SDK ownership off the async executor (`spawn_blocking`) with bounded retry
//! cooldowns so `wait` polling loops never trigger `lsof` fork storms or stall Tokio workers.

use crate::{
    AdapterDispatch, AdapterFuture, AdapterResult, AudioCapture, BufferCapture, EngineAdapter,
    FrameCapture, RaycastHit, SdkAdapter, resolve_localhost_peer_pid,
};
use farsite_game_proto::{
    AudioSnapshot, BufferKind, CameraState, CapabilitySet, CapabilitySource, ClockOp, ClockState,
    DebugDrawMode, FindGameQuery, FrameworkSpec, GameDiagnostic, GameEngineKind, InputEvent,
    LaunchConfig, LogEntry, LogLevel, PerfMetrics, TargetInfo, UiActionOp, UiNode, WorldEntity,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DEFAULT_SDK_PROBE_COOLDOWN: Duration = Duration::from_millis(500);

type PortPidResolver = Arc<dyn Fn(u16) -> Option<u32> + Send + Sync>;

/// Composes an optional same-PID [`SdkAdapter`] above any [`EngineAdapter`].
///
/// The inner adapter always retains lifecycle ownership (`launch`/`attach`/`detach`/`targets`),
/// live PID tracking, framework logs, and runtime metadata; when the exact attached PID also
/// listens on the Language SDK port (`127.0.0.1:9911` or `FARSITE_GAME_PORT`), game-internal
/// capabilities (entities, vectors, camera, semantic UI, deterministic clock, `invoke`) route
/// seamlessly through the composed SDK in the same session.
pub struct SdkOverlayAdapter {
    inner: Box<dyn EngineAdapter>,
    sdk: Option<SdkAdapter>,
    attached_pid: Option<u32>,
    sdk_last_log_seq: u64,
    merged_logs: Vec<LogEntry>,
    next_merged_seq: u64,
    inner_last_log_seq: u64,
    last_probe: Option<Instant>,
    probe_cooldown: Duration,
    port_override: Option<u16>,
    port_pid_resolver: PortPidResolver,
}

impl SdkOverlayAdapter {
    pub fn new(inner: Box<dyn EngineAdapter>) -> Self {
        Self {
            inner,
            sdk: None,
            attached_pid: None,
            sdk_last_log_seq: 0,
            merged_logs: Vec::new(),
            next_merged_seq: 1,
            inner_last_log_seq: 0,
            last_probe: None,
            probe_cooldown: DEFAULT_SDK_PROBE_COOLDOWN,
            port_override: None,
            port_pid_resolver: Arc::new(resolve_localhost_peer_pid),
        }
    }

    /// Override port, probe cooldown, and port-to-PID resolver (for deterministic tests).
    pub fn with_probe_config<F>(
        mut self,
        port: Option<u16>,
        cooldown: Duration,
        resolver: F,
    ) -> Self
    where
        F: Fn(u16) -> Option<u32> + Send + Sync + 'static,
    {
        self.port_override = port;
        self.probe_cooldown = cooldown;
        self.port_pid_resolver = Arc::new(resolver);
        self
    }

    fn effective_pid(&self) -> Option<u32> {
        self.inner.active_pid().or(self.attached_pid)
    }

    fn resolved_port(&self) -> u16 {
        self.port_override
            .or_else(|| {
                std::env::var("FARSITE_GAME_PORT")
                    .ok()
                    .and_then(|s| s.parse::<u16>().ok())
                    .filter(|&p| p > 0)
            })
            .unwrap_or(9911)
    }

    fn push_merged_log(&mut self, mut entry: LogEntry) {
        entry.seq = self.next_merged_seq;
        self.next_merged_seq += 1;
        if self.merged_logs.len() >= 1024 {
            self.merged_logs.remove(0);
        }
        self.merged_logs.push(entry);
    }

    fn reset_overlay_state(&mut self) {
        self.sdk = None;
        self.attached_pid = None;
        self.sdk_last_log_seq = 0;
        self.inner_last_log_seq = 0;
        self.merged_logs.clear();
        self.next_merged_seq = 1;
        self.last_probe = None;
    }

    async fn maybe_attach_same_pid_sdk(&mut self, force: bool) {
        if self.sdk.is_some() {
            return;
        }
        let Some(pid) = self.effective_pid().filter(|&p| p > 0) else {
            return;
        };
        if !force
            && let Some(prev) = self.last_probe
            && prev.elapsed() < self.probe_cooldown
        {
            return;
        }
        self.last_probe = Some(Instant::now());

        let port = self.resolved_port();
        let resolver = Arc::clone(&self.port_pid_resolver);
        let owner_pid = tokio::task::spawn_blocking(move || resolver(port))
            .await
            .ok()
            .flatten();
        if owner_pid != Some(pid) {
            return;
        }

        let endpoint = format!("sdk://127.0.0.1:{port}");
        let mut candidate = SdkAdapter::new_sdk();
        if candidate.attach(&endpoint).await.is_ok() {
            self.push_merged_log(LogEntry {
                seq: 0,
                timestamp_ms: 0,
                level: LogLevel::Info,
                source: "framework.sdk".into(),
                message: format!("Composed same-PID Language SDK at {endpoint} (pid={pid})"),
                stack: None,
            });
            self.sdk = Some(candidate);
            self.sdk_last_log_seq = 0;
        }
    }
}

fn cap_rank(src: CapabilitySource) -> u8 {
    match src {
        CapabilitySource::EngineNative => 3,
        CapabilitySource::Sdk => 2,
        CapabilitySource::CoreDefault => 1,
        CapabilitySource::Unsupported => 0,
    }
}

fn merge_cap_source(base: CapabilitySource, sdk: CapabilitySource) -> CapabilitySource {
    if cap_rank(sdk) >= cap_rank(base) { sdk } else { base }
}

/// Dispatch through the composed same-PID SDK first; if the SDK returns `Fallthrough`,
/// fall back to the inner adapter so native/OS capabilities remain reachable.
macro_rules! sdk_then_inner {
    ($self:expr, $method:ident ( $($arg:expr),* )) => {{
        if let Some(ref mut sdk) = $self.sdk {
            let res = sdk.$method($($arg),*).await?;
            if matches!(res, AdapterDispatch::Handled(_)) {
                return Ok(res);
            }
            if let Ok(inner @ AdapterDispatch::Handled(_)) = $self.inner.$method($($arg),*).await {
                return Ok(inner);
            }
            return Ok(res);
        }
        $self.inner.$method($($arg),*).await
    }};
}

impl EngineAdapter for SdkOverlayAdapter {
    fn engine_kind(&self) -> GameEngineKind {
        self.inner.engine_kind()
    }

    fn framework_spec(&self) -> Option<FrameworkSpec> {
        self.inner.framework_spec()
    }

    fn active_pid(&self) -> Option<u32> {
        self.effective_pid()
    }

    fn observed_viewport(&self) -> Option<(u32, u32)> {
        self.inner.observed_viewport()
    }

    fn runtime_metadata(&self) -> Option<Value> {
        self.inner.runtime_metadata()
    }

    fn capabilities(&self) -> CapabilitySet {
        let base = self.inner.capabilities();
        let Some(ref sdk) = self.sdk else {
            return base;
        };
        let sc = sdk.capabilities();
        CapabilitySet {
            lifecycle: base.lifecycle,
            scene: merge_cap_source(base.scene, sc.scene),
            ui: merge_cap_source(base.ui, sc.ui),
            input: merge_cap_source(base.input, sc.input),
            renderer: merge_cap_source(base.renderer, sc.renderer),
            clock: merge_cap_source(base.clock, sc.clock),
            telemetry: merge_cap_source(base.telemetry, sc.telemetry),
            deep_buffers: base.deep_buffers || sc.deep_buffers,
            invoke: base.invoke || sc.invoke,
            single_step: base.single_step || sc.single_step,
        }
    }

    fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
        self.inner.targets()
    }

    fn launch(
        &mut self,
        config: LaunchConfig,
    ) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        Box::pin(async move {
            if let Some(mut sdk) = self.sdk.take() {
                let _ = sdk.detach().await;
            }
            self.reset_overlay_state();
            let info = self.inner.launch(config).await?;
            self.attached_pid = info.pid;
            self.maybe_attach_same_pid_sdk(true).await;
            Ok(info)
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        let target_owned = target.to_string();
        Box::pin(async move {
            if let Some(mut sdk) = self.sdk.take() {
                let _ = sdk.detach().await;
            }
            self.reset_overlay_state();
            let info = self.inner.attach(&target_owned).await?;
            self.attached_pid = info.pid;
            self.maybe_attach_same_pid_sdk(true).await;
            Ok(info)
        })
    }

    fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
        Box::pin(async move {
            if let Some(mut sdk) = self.sdk.take() {
                let _ = sdk.detach().await;
            }
            let res = self.inner.detach().await;
            self.reset_overlay_state();
            res
        })
    }

    fn sync_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            let inner_res = self.inner.sync_snapshot().await?;
            if let Some(pid) = self.inner.active_pid() {
                self.attached_pid = Some(pid);
            }
            if let Ok(AdapterDispatch::Handled(entries)) =
                self.inner.drain_logs(self.inner_last_log_seq).await
            {
                for entry in entries {
                    self.inner_last_log_seq = self.inner_last_log_seq.max(entry.seq);
                    self.push_merged_log(entry);
                }
            }
            self.maybe_attach_same_pid_sdk(false).await;
            if let Some(ref mut sdk) = self.sdk {
                if sdk.sync_snapshot().await.is_err() {
                    self.sdk = None;
                } else if let Ok(AdapterDispatch::Handled(entries)) =
                    sdk.drain_logs(self.sdk_last_log_seq).await
                {
                    for entry in entries {
                        self.sdk_last_log_seq = self.sdk_last_log_seq.max(entry.seq);
                        self.push_merged_log(entry);
                    }
                }
            }
            Ok(inner_res)
        })
    }

    fn scene_name(&mut self) -> AdapterFuture<'_, AdapterResult<(String, u64)>> {
        Box::pin(async move {
            if let Some(ref mut sdk) = self.sdk {
                return sdk.scene_name().await;
            }
            self.inner.scene_name().await
        })
    }

    fn scene_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<WorldEntity>>> {
        Box::pin(async move {
            if let Some(ref mut sdk) = self.sdk {
                return sdk.scene_tree().await;
            }
            self.inner.scene_tree().await
        })
    }

    fn find_entities(
        &mut self,
        query: &FindGameQuery,
    ) -> AdapterFuture<'_, AdapterResult<Vec<WorldEntity>>> {
        let q = query.clone();
        Box::pin(async move {
            if let Some(ref mut sdk) = self.sdk {
                return sdk.find_entities(&q).await;
            }
            self.inner.find_entities(&q).await
        })
    }

    fn camera(&mut self) -> AdapterFuture<'_, AdapterResult<Option<CameraState>>> {
        Box::pin(async move {
            if let Some(ref mut sdk) = self.sdk {
                return sdk.camera().await;
            }
            self.inner.camera().await
        })
    }

    fn raycast(&mut self, x: f32, y: f32) -> AdapterFuture<'_, AdapterResult<Vec<RaycastHit>>> {
        Box::pin(async move { sdk_then_inner!(self, raycast(x, y)) })
    }

    fn get_props(
        &mut self,
        entity_id: u64,
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<String, Value>>> {
        Box::pin(async move {
            if let Some(ref mut sdk) = self.sdk {
                return sdk.get_props(entity_id).await;
            }
            self.inner.get_props(entity_id).await
        })
    }

    fn set_prop(
        &mut self,
        entity_id: u64,
        key: &str,
        value: Value,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        let k = key.to_string();
        Box::pin(async move {
            if let Some(ref mut sdk) = self.sdk {
                return sdk.set_prop(entity_id, &k, value).await;
            }
            self.inner.set_prop(entity_id, &k, value).await
        })
    }

    fn watch_props(
        &mut self,
        entity_ids: &[u64],
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<u64, BTreeMap<String, Value>>>> {
        let ids = entity_ids.to_vec();
        Box::pin(async move {
            if let Some(ref mut sdk) = self.sdk {
                return sdk.watch_props(&ids).await;
            }
            self.inner.watch_props(&ids).await
        })
    }

    fn invoke(
        &mut self,
        target: &str,
        method: &str,
        args: &[Value],
    ) -> AdapterFuture<'_, AdapterResult<Value>> {
        let t = target.to_string();
        let m = method.to_string();
        let a = args.to_vec();
        Box::pin(async move { sdk_then_inner!(self, invoke(&t, &m, &a)) })
    }

    fn ui_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<UiNode>>> {
        Box::pin(async move {
            if let Some(ref mut sdk) = self.sdk {
                let res = sdk.ui_tree().await?;
                if let AdapterDispatch::Handled(ref nodes) = res
                    && !nodes.is_empty()
                {
                    return Ok(res);
                }
                if let Ok(inner @ AdapterDispatch::Handled(_)) = self.inner.ui_tree().await {
                    return Ok(inner);
                }
                return Ok(res);
            }
            self.inner.ui_tree().await
        })
    }

    fn ui_action(
        &mut self,
        ui_id: u64,
        op: &UiActionOp,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        let o = op.clone();
        Box::pin(async move { sdk_then_inner!(self, ui_action(ui_id, &o)) })
    }

    fn send_input(&mut self, event: &InputEvent) -> AdapterFuture<'_, AdapterResult<()>> {
        let ev = event.clone();
        Box::pin(async move { sdk_then_inner!(self, send_input(&ev)) })
    }

    fn capture_frame(&mut self) -> AdapterFuture<'_, AdapterResult<FrameCapture>> {
        Box::pin(async move { sdk_then_inner!(self, capture_frame()) })
    }

    fn capture_buffers(
        &mut self,
        kinds: &[BufferKind],
    ) -> AdapterFuture<'_, AdapterResult<Vec<BufferCapture>>> {
        let ks = kinds.to_vec();
        Box::pin(async move { sdk_then_inner!(self, capture_buffers(&ks)) })
    }

    fn set_debug_draw(&mut self, mode: DebugDrawMode) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move { sdk_then_inner!(self, set_debug_draw(mode)) })
    }

    fn clock_state(&mut self) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        Box::pin(async move {
            if let Some(ref mut sdk) = self.sdk {
                return sdk.clock_state().await;
            }
            self.inner.clock_state().await
        })
    }

    fn clock_op(&mut self, op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let o = op.clone();
        Box::pin(async move { sdk_then_inner!(self, clock_op(&o)) })
    }

    fn drain_logs(&mut self, since_seq: u64) -> AdapterFuture<'_, AdapterResult<Vec<LogEntry>>> {
        Box::pin(async move {
            if let Ok(AdapterDispatch::Handled(entries)) =
                self.inner.drain_logs(self.inner_last_log_seq).await
            {
                for entry in entries {
                    self.inner_last_log_seq = self.inner_last_log_seq.max(entry.seq);
                    self.push_merged_log(entry);
                }
            }
            let drained: Vec<LogEntry> = self
                .merged_logs
                .iter()
                .filter(|e| e.seq > since_seq)
                .cloned()
                .collect();
            Ok(AdapterDispatch::Handled(drained))
        })
    }

    fn perf_metrics(&mut self) -> AdapterFuture<'_, AdapterResult<PerfMetrics>> {
        Box::pin(async move {
            if let Some(ref mut sdk) = self.sdk {
                return sdk.perf_metrics().await;
            }
            self.inner.perf_metrics().await
        })
    }

    fn audio_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<AudioSnapshot>> {
        Box::pin(async move { sdk_then_inner!(self, audio_snapshot()) })
    }

    fn audio_capture(&mut self, duration_ms: u64) -> AdapterFuture<'_, AdapterResult<AudioCapture>> {
        Box::pin(async move { sdk_then_inner!(self, audio_capture(duration_ms)) })
    }

    fn audio_set_muted(&mut self, muted: bool) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move { sdk_then_inner!(self, audio_set_muted(muted)) })
    }

    fn scene_load(&mut self, path: &str) -> AdapterFuture<'_, AdapterResult<()>> {
        let p = path.to_string();
        Box::pin(async move { sdk_then_inner!(self, scene_load(&p)) })
    }

    fn console_command(&mut self, command: &str) -> AdapterFuture<'_, AdapterResult<Value>> {
        let c = command.to_string();
        Box::pin(async move { sdk_then_inner!(self, console_command(&c)) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StubInner {
        pid: u32,
    }

    impl EngineAdapter for StubInner {
        fn engine_kind(&self) -> GameEngineKind {
            GameEngineKind::External
        }
        fn active_pid(&self) -> Option<u32> {
            Some(self.pid)
        }
        fn capabilities(&self) -> CapabilitySet {
            CapabilitySet::default()
        }
        fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn launch(
            &mut self,
            _config: LaunchConfig,
        ) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
            let pid = self.pid;
            Box::pin(async move {
                Ok(TargetInfo {
                    id: "stub".into(),
                    engine: GameEngineKind::External,
                    title: "stub".into(),
                    pid: Some(pid),
                    endpoint: None,
                })
            })
        }
        fn attach(&mut self, _target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
            let pid = self.pid;
            Box::pin(async move {
                Ok(TargetInfo {
                    id: "stub".into(),
                    engine: GameEngineKind::External,
                    title: "stub".into(),
                    pid: Some(pid),
                    endpoint: None,
                })
            })
        }
        fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn sdk_probe_respects_cooldown_and_ignores_other_pids() {
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_c = Arc::clone(&probes);
        let mut overlay = SdkOverlayAdapter::new(Box::new(StubInner { pid: 7777 }))
            .with_probe_config(Some(19911), Duration::from_secs(60), move |_| {
                probes_c.fetch_add(1, Ordering::SeqCst);
                Some(8888) // different PID -> must not attach
            });
        overlay.attach("pid:7777").await.unwrap();
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        // Subsequent snapshots within cooldown must not re-invoke the OS port probe.
        overlay.sync_snapshot().await.unwrap();
        overlay.sync_snapshot().await.unwrap();
        assert_eq!(probes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn merge_cap_source_preserves_stronger_engine_native_capabilities() {
        assert_eq!(merge_cap_source(CapabilitySource::EngineNative, CapabilitySource::CoreDefault), CapabilitySource::EngineNative);
        assert_eq!(merge_cap_source(CapabilitySource::CoreDefault, CapabilitySource::Sdk), CapabilitySource::Sdk);
        assert_eq!(merge_cap_source(CapabilitySource::Unsupported, CapabilitySource::CoreDefault), CapabilitySource::CoreDefault);
    }
}
