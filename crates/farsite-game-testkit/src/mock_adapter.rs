//! In-memory `MockEngineAdapter` for deterministic tests across `farsite-game-*`.

use farsite_game_adapter::{
    AdapterDispatch, AdapterFuture, AdapterResult, EngineAdapter, FrameCapture, RaycastHit,
};
use farsite_game_proto::{
    CameraState, CapabilitySet, CapabilitySource, ClockOp, ClockState, DiagnosticCode,
    GameDiagnostic, GameEngineKind, InputEvent, LaunchConfig, LogEntry, PerfMetrics, TargetInfo,
    UiActionOp, UiNode, WorldEntity, WorldSnapshot,
};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};

/// Configurable mock engine adapter supporting both native handling and `UseCoreDefault` fallback.
#[derive(Debug, Clone)]
pub struct MockEngineAdapter {
    pub engine: GameEngineKind,
    pub snapshot: WorldSnapshot,
    pub attached: bool,
    pub use_core_ui: bool,
    pub use_core_input: bool,
    pub use_core_renderer: bool,
    pub inputs_received: Vec<InputEvent>,
    pub console_commands: Vec<String>,
    pub frame: Option<FrameCapture>,
    pub frame_queue: VecDeque<FrameCapture>,
}

impl MockEngineAdapter {
    pub fn new(scene: impl Into<String>) -> Self {
        Self {
            engine: GameEngineKind::Godot,
            snapshot: WorldSnapshot::empty(scene, 1, 1),
            attached: false,
            use_core_ui: false,
            use_core_input: false,
            use_core_renderer: false,
            inputs_received: Vec::new(),
            console_commands: Vec::new(),
            frame: None,
            frame_queue: VecDeque::new(),
        }
    }
}

impl EngineAdapter for MockEngineAdapter {
    fn engine_kind(&self) -> GameEngineKind {
        self.engine
    }

    fn capabilities(&self) -> CapabilitySet {
        CapabilitySet {
            lifecycle: CapabilitySource::EngineNative,
            scene: CapabilitySource::EngineNative,
            ui: if self.use_core_ui {
                CapabilitySource::CoreDefault
            } else {
                CapabilitySource::EngineNative
            },
            input: if self.use_core_input {
                CapabilitySource::CoreDefault
            } else {
                CapabilitySource::EngineNative
            },
            renderer: if self.use_core_renderer {
                CapabilitySource::CoreDefault
            } else {
                CapabilitySource::EngineNative
            },
            clock: CapabilitySource::EngineNative,
            telemetry: CapabilitySource::EngineNative,
            deep_buffers: false,
            invoke: false,
            single_step: true,
        }
    }

    fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
        let engine = self.engine;
        let scene = self.snapshot.scene.clone();
        Box::pin(async move {
            Ok(vec![TargetInfo {
                id: "mock-1".into(),
                engine,
                title: scene,
                pid: Some(4242),
                endpoint: Some("tcp://127.0.0.1:6007".into()),
            }])
        })
    }

    fn launch(
        &mut self,
        config: LaunchConfig,
    ) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        self.attached = true;
        let engine = config.engine;
        Box::pin(async move {
            Ok(TargetInfo {
                id: "mock-launched".into(),
                engine,
                title: config.target_path,
                pid: Some(4242),
                endpoint: Some("tcp://127.0.0.1:6007".into()),
            })
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        self.attached = true;
        let id = target.to_string();
        let engine = self.engine;
        let scene = self.snapshot.scene.clone();
        Box::pin(async move {
            Ok(TargetInfo {
                id,
                engine,
                title: scene,
                pid: Some(4242),
                endpoint: None,
            })
        })
    }

    fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
        self.attached = false;
        Box::pin(async { Ok(()) })
    }

    fn scene_name(&mut self) -> AdapterFuture<'_, AdapterResult<(String, u64)>> {
        let out = (self.snapshot.scene.clone(), self.snapshot.scene_epoch);
        Box::pin(async move { Ok(AdapterDispatch::Handled(out)) })
    }

    fn scene_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<WorldEntity>>> {
        let entities = self.snapshot.entities.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(entities)) })
    }

    fn camera(&mut self) -> AdapterFuture<'_, AdapterResult<Option<CameraState>>> {
        let cam = self.snapshot.camera.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(cam)) })
    }

    fn raycast(&mut self, x: f32, y: f32) -> AdapterFuture<'_, AdapterResult<Vec<RaycastHit>>> {
        let hits = self
            .snapshot
            .entities
            .iter()
            .filter(|e| {
                e.screen_rect.is_some_and(|r| {
                    x >= r.x && x <= r.x + r.width && y >= r.y && y <= r.y + r.height
                })
            })
            .map(|e| RaycastHit {
                entity_id: e.id,
                name: e.name.clone(),
                distance: e.distance_to_camera,
            })
            .collect();
        Box::pin(async move { Ok(AdapterDispatch::Handled(hits)) })
    }

    fn get_props(
        &mut self,
        entity_id: u64,
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<String, Value>>> {
        let props = self
            .snapshot
            .entities
            .iter()
            .find(|e| e.id == entity_id)
            .map(|e| e.properties.clone());
        Box::pin(async move {
            match props {
                Some(p) => Ok(AdapterDispatch::Handled(p)),
                None => Err(GameDiagnostic {
                    code: DiagnosticCode::Detached,
                    message: format!("entity {entity_id} not found"),
                    target: None,
                }),
            }
        })
    }

    fn set_prop(
        &mut self,
        entity_id: u64,
        key: &str,
        value: Value,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        let res = match self
            .snapshot
            .entities
            .iter_mut()
            .find(|e| e.id == entity_id)
        {
            Some(e) => {
                e.properties.insert(key.to_string(), value);
                Ok(AdapterDispatch::Handled(()))
            }
            None => Err(GameDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("entity {entity_id} not found"),
                target: None,
            }),
        };
        Box::pin(async move { res })
    }

    fn ui_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<UiNode>>> {
        if self.use_core_ui {
            return Box::pin(async { Ok(AdapterDispatch::UseCoreDefault) });
        }
        let nodes = self.snapshot.ui.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(nodes)) })
    }

    fn ui_action(
        &mut self,
        ui_id: u64,
        op: &UiActionOp,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        if self.use_core_ui {
            return Box::pin(async { Ok(AdapterDispatch::UseCoreDefault) });
        }
        let found = self.snapshot.ui.iter_mut().find(|u| u.id == ui_id);
        let res = match found {
            Some(node) => {
                if let UiActionOp::SetValue { value } = op {
                    node.value = Some(value.clone());
                }
                Ok(AdapterDispatch::Handled(()))
            }
            None => Err(GameDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("ui node {ui_id} not found"),
                target: None,
            }),
        };
        Box::pin(async move { res })
    }

    fn send_input(&mut self, event: &InputEvent) -> AdapterFuture<'_, AdapterResult<()>> {
        if self.use_core_input {
            return Box::pin(async { Ok(AdapterDispatch::UseCoreDefault) });
        }
        self.inputs_received.push(event.clone());
        Box::pin(async { Ok(AdapterDispatch::Handled(())) })
    }

    fn capture_frame(&mut self) -> AdapterFuture<'_, AdapterResult<FrameCapture>> {
        if self.use_core_renderer {
            return Box::pin(async { Ok(AdapterDispatch::UseCoreDefault) });
        }
        let frame = self.frame_queue.pop_front().or_else(|| self.frame.clone());
        Box::pin(async move {
            Ok(match frame {
                Some(f) => AdapterDispatch::Handled(f),
                None => AdapterDispatch::UseCoreDefault,
            })
        })
    }

    fn clock_state(&mut self) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let state = self.snapshot.clock.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(state)) })
    }

    fn clock_op(&mut self, op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        match op {
            ClockOp::Pause => self.snapshot.clock.paused = true,
            ClockOp::Resume => self.snapshot.clock.paused = false,
            ClockOp::Step { frames } => {
                self.snapshot.clock.tick += u64::from(*frames);
                self.snapshot.clock.sim_time_secs += f64::from(*frames) / 60.0;
            }
            ClockOp::TimeScale { scale } => self.snapshot.clock.time_scale = *scale,
            ClockOp::Status => {}
        }
        let state = self.snapshot.clock.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(state)) })
    }

    fn drain_logs(&mut self, since_seq: u64) -> AdapterFuture<'_, AdapterResult<Vec<LogEntry>>> {
        let logs = self
            .snapshot
            .telemetry
            .logs
            .iter()
            .filter(|l| l.seq > since_seq)
            .cloned()
            .collect();
        Box::pin(async move { Ok(AdapterDispatch::Handled(logs)) })
    }

    fn perf_metrics(&mut self) -> AdapterFuture<'_, AdapterResult<PerfMetrics>> {
        let perf = self.snapshot.telemetry.perf.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(perf)) })
    }

    fn scene_load(&mut self, path: &str) -> AdapterFuture<'_, AdapterResult<()>> {
        self.snapshot.scene = path.to_string();
        self.snapshot.scene_epoch += 1;
        Box::pin(async move { Ok(AdapterDispatch::Handled(())) })
    }

    fn console_command(&mut self, command: &str) -> AdapterFuture<'_, AdapterResult<Value>> {
        self.console_commands.push(command.to_string());
        let out = serde_json::json!({ "echo": command });
        Box::pin(async move { Ok(AdapterDispatch::Handled(out)) })
    }
}
