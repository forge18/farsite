//! Per-session runtime state composing an `EngineAdapter` with Core Providers.

use crate::providers::CoreProviders;
use farsite_game_adapter::{AdapterDispatch, EngineAdapter};
use farsite_game_proto::{
    ClockState, FilmstripReport, GameDiagnostic, InputEvent, LogEntry, LogLevel, TargetInfo,
    TraceBundle, TraceStep, WorldDiff, WorldSnapshot,
};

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
                }
            }
            AdapterDispatch::Unsupported(_) => {}
        }
        Ok(())
    }
}
