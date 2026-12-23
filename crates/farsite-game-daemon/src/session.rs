//! Per-session runtime state composing an `EngineAdapter` with Core Providers.

use crate::providers::CoreProviders;
use farsite_game_adapter::{AdapterDispatch, EngineAdapter};
use farsite_game_proto::{
    ClockState, FilmstripReport, GameDiagnostic, InputEvent, LogEntry, LogLevel, TargetInfo,
    TraceBundle, TraceStep, WorldDiff, WorldSnapshot,
};
use std::collections::VecDeque;

const MAX_PERF_SAMPLES: usize = 256;
const DEFAULT_HITCH_THRESHOLD_MS: f32 = 33.3;

pub struct GameSession {
    pub adapter: Box<dyn EngineAdapter>,
    pub target: Option<TargetInfo>,
    pub snapshot: WorldSnapshot,
    pub last_diff: Option<WorldDiff>,
    pub last_input_diff: Option<WorldDiff>,
    pub last_log_seq: u64,
    pub had_input: bool,
    pub active_trace: Option<TraceBundle>,
    pub recorded_inputs: Option<Vec<(u64, InputEvent)>>,
    pub frame_times_ms: VecDeque<f32>,
    pub memory_samples_mb: VecDeque<(f64, f32)>,
    pub last_activity: tokio::time::Instant,
    created_at: tokio::time::Instant,
    wall_tick: u64,
    a11y_warned: bool,
}

impl GameSession {
    pub fn new(adapter: Box<dyn EngineAdapter>) -> Self {
        let now = tokio::time::Instant::now();
        Self {
            adapter,
            target: None,
            snapshot: WorldSnapshot::empty("unattached", 0, 0),
            last_diff: None,
            last_input_diff: None,
            last_log_seq: 0,
            had_input: false,
            active_trace: None,
            recorded_inputs: None,
            frame_times_ms: VecDeque::with_capacity(MAX_PERF_SAMPLES),
            memory_samples_mb: VecDeque::with_capacity(MAX_PERF_SAMPLES),
            last_activity: now,
            created_at: now,
            wall_tick: 0,
            a11y_warned: false,
        }
    }

    pub fn wall_clock_state(&self) -> ClockState {
        ClockState {
            tick: self.wall_tick,
            sim_time_secs: self.created_at.elapsed().as_secs_f64(),
            paused: false,
            time_scale: 1.0,
        }
    }

    pub fn touch(&mut self) {
        self.last_activity = tokio::time::Instant::now();
    }

    pub fn record_trace_step(
        &mut self,
        command: &str,
        passed: bool,
        summary: String,
        diff: Option<WorldDiff>,
        filmstrip: Option<FilmstripReport>,
        errors: Vec<String>,
    ) {
        if let Some(ref mut trace) = self.active_trace {
            let index = trace.steps.len();
            trace.steps.push(TraceStep {
                index,
                command: command.to_string(),
                scene: self.snapshot.scene.clone(),
                tick: self.snapshot.clock.tick,
                passed,
                summary,
                diff,
                filmstrip,
                errors,
            });
        }
    }

    pub fn target_pid(&self) -> Option<u32> {
        self.target.as_ref().and_then(|t| t.pid)
    }

    /// Refresh `WorldSnapshot` from the engine adapter in one batched `sync_snapshot` call,
    /// falling back gracefully to Core Providers whenever the adapter returns `UseCoreDefault`.
    pub async fn refresh_snapshot(&mut self, providers: &CoreProviders) -> Result<(), GameDiagnostic> {
        let _ = self.adapter.sync_snapshot().await?;
        if let (Some(live_pid), Some(target)) = (self.adapter.active_pid(), self.target.as_mut())
            && target.pid != Some(live_pid)
        {
            target.pid = Some(live_pid);
        }

        if let AdapterDispatch::Handled((scene, epoch)) = self.adapter.scene_name().await? {
            self.snapshot.scene = scene;
            self.snapshot.scene_epoch = epoch;
        }
        match self.adapter.clock_state().await? {
            AdapterDispatch::Handled(clock) => self.snapshot.clock = clock,
            AdapterDispatch::UseCoreDefault => {
                self.wall_tick += 1;
                self.snapshot.clock = self.wall_clock_state();
            }
            AdapterDispatch::Unsupported(_) => {}
        }
        if let AdapterDispatch::Handled(camera) = self.adapter.camera().await? {
            if let Some(ref cam) = camera {
                self.snapshot.viewport = cam.viewport;
            }
            self.snapshot.camera = camera;
        } else if let Some((w, h)) = self.adapter.observed_viewport()
            && w > 0
            && h > 0
        {
            self.snapshot.viewport = (w, h);
        } else if let (Some(compositor), Some(pid)) = (&providers.compositor, self.target_pid())
            && let Ok(Some(bounds)) = compositor.window_bounds(pid)
        {
            let w = bounds.width.round().max(0.0) as u32;
            let h = bounds.height.round().max(0.0) as u32;
            if w > 0 && h > 0 {
                self.snapshot.viewport = (w, h);
            }
        }
        if let AdapterDispatch::Handled(entities) = self.adapter.scene_tree().await? {
            self.snapshot.entities = entities;
        }
        match self.adapter.ui_tree().await? {
            AdapterDispatch::Handled(ui) => self.snapshot.ui = ui,
            AdapterDispatch::UseCoreDefault => {
                if let (Some(provider), Some(pid)) = (&providers.accessibility, self.target_pid()) {
                    match provider.read_ui_tree(pid) {
                        Ok(nodes) => self.snapshot.ui = nodes,
                        Err(diag) => {
                            // Non-fatal: keep world inspection working even if OS a11y is unavailable.
                            self.snapshot.ui.clear();
                            if !self.a11y_warned {
                                self.a11y_warned = true;
                                self.snapshot.telemetry.logs.push(LogEntry {
                                    seq: 0,
                                    timestamp_ms: 0,
                                    level: LogLevel::Warn,
                                    source: "platform.accessibility".into(),
                                    message: diag.message,
                                    stack: None,
                                });
                            }
                        }
                    }
                } else {
                    self.snapshot.ui.clear();
                }
            }
            AdapterDispatch::Unsupported(_) => self.snapshot.ui.clear(),
        }
        match self.adapter.drain_logs(self.last_log_seq).await? {
            AdapterDispatch::Handled(logs) => {
                if let Some(max_seq) = logs.iter().map(|l| l.seq).max() {
                    self.last_log_seq = self.last_log_seq.max(max_seq);
                }
                self.snapshot.telemetry.logs.extend(logs);
                if self.snapshot.telemetry.logs.len() > 2000 {
                    let drop_n = self.snapshot.telemetry.logs.len() - 2000;
                    self.snapshot.telemetry.logs.drain(..drop_n);
                }
            }
            AdapterDispatch::UseCoreDefault => {
                if let (Some(telemetry), Some(pid)) = (&providers.telemetry, self.target_pid()) {
                    let logs = telemetry.drain_process_logs(pid, self.last_log_seq);
                    if let Some(max_seq) = logs.iter().map(|l| l.seq).max() {
                        self.last_log_seq = self.last_log_seq.max(max_seq);
                    }
                    self.snapshot.telemetry.logs.extend(logs);
                    if self.snapshot.telemetry.logs.len() > 2000 {
                        let drop_n = self.snapshot.telemetry.logs.len() - 2000;
                        self.snapshot.telemetry.logs.drain(..drop_n);
                    }
                }
            }
            AdapterDispatch::Unsupported(_) => {}
        }
        match self.adapter.perf_metrics().await? {
            AdapterDispatch::Handled(perf) => {
                self.snapshot.telemetry.perf = perf;
            }
            AdapterDispatch::UseCoreDefault => {
                if let (Some(telemetry), Some(pid)) = (&providers.telemetry, self.target_pid())
                    && let Ok(perf) = telemetry.sample_process_metrics(pid)
                {
                    self.snapshot.telemetry.perf = perf;
                } else {
                    self.snapshot.telemetry.perf = farsite_game_proto::PerfMetrics::default();
                }
            }
            AdapterDispatch::Unsupported(_) => {
                self.snapshot.telemetry.perf = farsite_game_proto::PerfMetrics::default();
            }
        }
        self.record_perf_sample();
        Ok(())
    }

    /// Record the latest frame time (derived from `frame_time_ms` or `1000 / fps`) and
    /// populate windowed p50/p95/p99 and hitch counts on `snapshot.telemetry.perf`.
    pub fn record_perf_sample(&mut self) {
        let sample = self
            .snapshot
            .telemetry
            .perf
            .frame_time_ms
            .filter(|v| v.is_finite() && *v > 0.0)
            .or_else(|| {
                self.snapshot
                    .telemetry
                    .perf
                    .fps
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .map(|fps| 1000.0 / fps)
            });
        if let Some(ft) = sample {
            if self.frame_times_ms.len() >= MAX_PERF_SAMPLES {
                self.frame_times_ms.pop_front();
            }
            self.frame_times_ms.push_back(ft);
        }
        if !self.frame_times_ms.is_empty() {
            let mut sorted: Vec<f32> = self.frame_times_ms.iter().copied().collect();
            sorted.sort_by(|a, b| a.total_cmp(b));
            let pct = |p: f32| -> f32 {
                let idx = ((p * (sorted.len().saturating_sub(1)) as f32).round() as usize)
                    .min(sorted.len() - 1);
                sorted[idx]
            };
            let hitches = sorted
                .iter()
                .filter(|&&v| v > DEFAULT_HITCH_THRESHOLD_MS)
                .count() as u32;
            self.snapshot.telemetry.perf.frame_time_p50_ms = Some(pct(0.50));
            self.snapshot.telemetry.perf.frame_time_p95_ms = Some(pct(0.95));
            self.snapshot.telemetry.perf.frame_time_p99_ms = Some(pct(0.99));
            self.snapshot.telemetry.perf.hitch_count = Some(hitches);
        }
        if let Some(mem_mb) = self
            .snapshot
            .telemetry
            .perf
            .memory_mb
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            if self.memory_samples_mb.len() >= MAX_PERF_SAMPLES {
                self.memory_samples_mb.pop_front();
            }
            let elapsed_s = self.created_at.elapsed().as_secs_f64();
            self.memory_samples_mb.push_back((elapsed_s, mem_mb));
        }
    }
}
