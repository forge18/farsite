//! End-to-end test proving same-PID Language SDK auto-composition over FrameworkAdapter.

mod common;

use common::{InProcessTransport, StubComp, run_cli};
use farsite_game_adapter::SdkOverlayAdapter;
use farsite_game_daemon::{AdapterRegistry, CoreProviders};
use farsite_game_frameworks::{FrameworkAdapter, HostInspector};
use farsite_game_platform::WindowInfo;
use farsite_game_proto::{GameLanguageKind, Transform3D, Vec3, WorldEntity};
use farsite_game_sdk::{SdkServer, SdkWorldState};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

struct StubHost;
impl HostInspector for StubHost {
    fn list_windows(&self) -> Vec<WindowInfo> { Vec::new() }
    fn find_descendant_window(&self, _root_pid: u32) -> Option<WindowInfo> { None }
    fn is_descendant_pid(&self, _root: u32, _cand: u32) -> bool { false }
    fn is_process_alive(&self, pid: u32) -> bool { pid > 0 }
    fn launch_env(&self, _lang: GameLanguageKind) -> &'static [(&'static str, &'static str)] { &[] }
    fn inspect_runtime(&self, _pid: u32, _lang: GameLanguageKind) -> Option<farsite_game_frameworks::RuntimeProcessInfo> { None }
    fn discover_runtimes(&self, _lang: GameLanguageKind) -> Vec<farsite_game_frameworks::RuntimeProcessInfo> { Vec::new() }
}

fn build_hero_world() -> SdkWorldState {
    let mut world = SdkWorldState::new("Raylib Rust Demo", "Arena");
    let mut props = BTreeMap::new();
    props.insert("velocity".into(), serde_json::json!([12.5, 4.0, -3.0]));
    world.entities.push(WorldEntity {
        id: 42,
        parent_id: None,
        name: "Hero".into(),
        kind: "Player".into(),
        path: "/Hero".into(),
        tags: vec!["player".into()],
        components: vec!["Transform".into()],
        active: true,
        transform: Transform3D {
            position: Vec3 { x: 12.5, y: 4.0, z: -3.0 },
            ..Default::default()
        },
        screen_rect: None,
        in_frustum: true,
        distance_to_camera: Some(8.0),
        properties: props,
    });
    world
}

#[test]
fn framework_adapter_auto_composes_same_pid_language_sdk_e2e() {
    let sdk_server = SdkServer::start("127.0.0.1:0", build_hero_world()).expect("start sdk");
    let sdk_port: u16 = sdk_server.endpoint().rsplit(':').next().unwrap().parse().unwrap();
    let my_pid = std::process::id();

    let providers = CoreProviders {
        compositor: Some(Arc::new(StubComp::default())),
        telemetry: Some(farsite_game_platform::native_process_telemetry_provider()),
        ..CoreProviders::default()
    };
    let registry = AdapterRegistry::new().with_framework_factory(move |spec| {
        Box::new(
            SdkOverlayAdapter::new(Box::new(FrameworkAdapter::with_host(spec, Arc::new(StubHost))))
                .with_probe_config(Some(sdk_port), Duration::ZERO, move |_| Some(my_pid)),
        )
    });
    let tx = InProcessTransport::new(
        providers,
        registry,
        tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("rt"),
    );

    let pid_arg = format!("pid:{my_pid}");
    assert_eq!(
        run_cli(&tx, &["farsite-game", "--session", "fw-sdk", "--framework", "raylib", "--ui", "custom", "--language", "rust", "--json", "attach", &pid_arg]).0,
        0
    );

    let (mc, mout) = run_cli(&tx, &["farsite-game", "--session", "fw-sdk", "--json", "map"]);
    assert_eq!(mc, 0);
    assert!(mout.contains("Arena") && mout.contains("@s1:t1:e42"));

    let (fc, fout) = run_cli(&tx, &["farsite-game", "--session", "fw-sdk", "--json", "find", "Hero"]);
    assert_eq!(fc, 0);
    assert!(fout.contains("Hero") && fout.contains("@s1:t1:e42"));

    let (ic, iout) = run_cli(&tx, &["farsite-game", "--session", "fw-sdk", "--json", "inspect", "@s1:t1:e42"]);
    assert_eq!(ic, 0);
    assert!(iout.contains("12.5"));

    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "fw-sdk", "--json", "clock", "step", "2"]).0, 0);

    let (dc, dout) = run_cli(&tx, &["farsite-game", "--session", "fw-sdk", "--json", "diag"]);
    assert_eq!(dc, 0);
    let val = &serde_json::from_str::<serde_json::Value>(&dout).unwrap()["value"];
    assert_eq!((val["framework"].as_str(), val["language"].as_str()), (Some("raylib"), Some("rust")));
    assert!(val["logs"].as_array().unwrap().iter().any(|l| {
        l["message"].as_str().unwrap_or("").contains("Composed same-PID Language SDK")
    }));

    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "fw-sdk", "detach"]).0, 0);
    drop(sdk_server);
}
