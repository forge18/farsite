//! Per-session runtime state composing an `EngineAdapter` with Core Providers.

use crate::providers::CoreProviders;
use farsite_game_adapter::{AdapterDispatch, EngineAdapter};
use farsite_game_proto::{
    GameDiagnostic, LogEntry, LogLevel, TargetInfo, TraceBundle, TraceStep, WorldDiff,
    WorldSnapshot,
};

pub struct GameSession {
    pub adapter: Box<dyn EngineAdapter>,
    pub target: Option<TargetInfo>,
    pub snapshot: WorldSnapshot,
    pub last_diff: Option<WorldDiff>,
    pub last_log_seq: u64,
    pub had_input: bool,
    pub active_trace: Option<TraceBundle>,
    a11y_warned: bool,
}

impl GameSession {
    pub fn new(adapter: Box<dyn EngineAdapter>) -> Self {
        Self {
            adapter,
            target: None,
            snapshot: WorldSnapshot::empty("unattached", 0, 0),
            last_diff: None,
            last_log_seq: 0,
            had_input: false,
            active_trace: None,
            a11y_warned: false,
        }
    }

    pub fn record_trace_step(
        &mut self,
        command: &str,
        passed: bool,
        summary: String,
        diff: Option<WorldDiff>,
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
        if let AdapterDispatch::Handled(clock) = self.adapter.clock_state().await? {
            self.snapshot.clock = clock;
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
        if let AdapterDispatch::Handled(logs) = self.adapter.drain_logs(self.last_log_seq).await? {
            if let Some(max_seq) = logs.iter().map(|l| l.seq).max() {
                self.last_log_seq = self.last_log_seq.max(max_seq);
            }
            self.snapshot.telemetry.logs.extend(logs);
        }
        if let AdapterDispatch::Handled(perf) = self.adapter.perf_metrics().await? {
            self.snapshot.telemetry.perf = perf;
        }
        Ok(())
    }
}
