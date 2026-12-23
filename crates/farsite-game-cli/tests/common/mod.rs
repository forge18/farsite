//! Shared in-process CLI/daemon test fixtures for `farsite-game-cli` E2E suites.

#![allow(dead_code)]

use base64::Engine as _;
use clap::Parser;
use farsite_game_cli::{
    GameCli, GameDaemonTransport, adapter_registry_with_host, run_with_transport,
};
use farsite_game_daemon::{AdapterRegistry, CoreProviders, GameDaemonState};
use farsite_game_frameworks::{HostInspector, OsHostInspector, RuntimeProcessInfo, WindowInfo};
use farsite_game_platform::CompositorCaptureProvider;
use farsite_game_proto::{GameIpcRequest, GameIpcResponse, GameLanguageKind, Rect};
use std::sync::Arc;

/// Zero-sleep [`HostInspector`] that immediately resolves spawned PIDs and forwards official
/// language launch env defaults without probing host windows or live runtimes.
pub struct FastHost;

impl HostInspector for FastHost {
    fn list_windows(&self) -> Vec<WindowInfo> {
        Vec::new()
    }
    fn find_descendant_window(&self, root_pid: u32) -> Option<WindowInfo> {
        Some(WindowInfo {
            pid: root_pid,
            title: String::new(),
            bounds: Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 },
        })
    }
    fn is_descendant_pid(&self, _root: u32, _cand: u32) -> bool {
        false
    }
    fn is_process_alive(&self, pid: u32) -> bool {
        pid > 0
    }
    fn launch_env(&self, lang: GameLanguageKind) -> &'static [(&'static str, &'static str)] {
        OsHostInspector::new().launch_env(lang)
    }
    fn inspect_runtime(&self, _pid: u32, _lang: GameLanguageKind) -> Option<RuntimeProcessInfo> {
        None
    }
    fn discover_runtimes(&self, _lang: GameLanguageKind) -> Vec<RuntimeProcessInfo> {
        Vec::new()
    }
}

/// Deterministic solid-color compositor frame stub.
pub struct StubComp {
    pub width: u32,
    pub height: u32,
    pub rgba: [u8; 4],
}

impl Default for StubComp {
    fn default() -> Self {
        Self { width: 128, height: 96, rgba: [40, 120, 200, 255] }
    }
}

impl CompositorCaptureProvider for StubComp {
    fn capture_window_rgba(
        &self,
        _pid: u32,
    ) -> Result<farsite_core::image_ops::RenderedFrame, farsite_game_proto::GameDiagnostic> {
        Ok(farsite_game_testkit::solid_frame(self.width, self.height, self.rgba))
    }
}

/// In-process [`GameDaemonTransport`] driving [`GameDaemonState`] on a dedicated Tokio runtime.
pub struct InProcessTransport {
    pub state: Arc<GameDaemonState>,
    pub rt: tokio::runtime::Runtime,
}

impl InProcessTransport {
    pub fn new(
        providers: CoreProviders,
        registry: AdapterRegistry,
        rt: tokio::runtime::Runtime,
    ) -> Self {
        Self {
            state: Arc::new(GameDaemonState::with_registry(providers, registry)),
            rt,
        }
    }

    pub fn with_providers(providers: CoreProviders) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("rt");
        Self::new(providers, adapter_registry_with_host(Arc::new(FastHost)), rt)
    }

    pub fn from_state(state: Arc<GameDaemonState>) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("rt");
        Self { state, rt }
    }
}

impl GameDaemonTransport for InProcessTransport {
    fn send(&self, req: &GameIpcRequest) -> Result<GameIpcResponse, farsite_game_cli::CliError> {
        Ok(self.rt.block_on(self.state.dispatch(req.clone())))
    }
}

pub fn run_cli(tx: &InProcessTransport, args: &[&str]) -> (i32, String) {
    let cli = GameCli::try_parse_from(args).expect("parse cli");
    let out = run_with_transport(&cli, tx).expect("run cli");
    (out.exit_code, out.output)
}

pub fn encode_solid_png_b64(rgba: [u8; 4]) -> String {
    let mut buf = Vec::new();
    let mut enc = png::Encoder::new(&mut buf, 4, 4);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().unwrap();
    w.write_image_data(&rgba.repeat(16)).unwrap();
    drop(w);
    base64::engine::general_purpose::STANDARD.encode(buf)
}
