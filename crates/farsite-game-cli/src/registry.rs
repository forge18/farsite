//! Single production composition module for [`AdapterRegistry`] + [`SdkOverlayAdapter`].
//!
//! Shared by `farsite-game` daemon startup (`main.rs`) and E2E integration suites so tests
//! exercise the exact production engine/framework registry wiring.

use farsite_game_adapter::{EngineAdapter, ExternalPluginAdapter, SdkAdapter, SdkOverlayAdapter};
use farsite_game_bevy::BevyAdapter;
use farsite_game_daemon::AdapterRegistry;
use farsite_game_frameworks::{FrameworkAdapter, HostInspector};
use farsite_game_godot::GodotAdapter;
use farsite_game_proto::{GameEngineKind, GameFrameworkKind};
use farsite_game_unity::UnityAdapter;
use farsite_game_unreal::UnrealAdapter;
use farsite_game_webengines::{GDevelopAdapter, PhaserAdapter, RpgMakerAdapter};
use std::sync::Arc;

/// Build the production [`AdapterRegistry`] backed by native OS host inspection and BRP auto-probe.
pub fn default_adapter_registry() -> AdapterRegistry {
    build_registry(None)
}

/// Build the production [`AdapterRegistry`] with a custom [`HostInspector`] at the host seam
/// (used by E2E tests for deterministic, zero-sleep window/process inspection).
pub fn adapter_registry_with_host(host: Arc<dyn HostInspector>) -> AdapterRegistry {
    build_registry(Some(host))
}

fn build_registry(host: Option<Arc<dyn HostInspector>>) -> AdapterRegistry {
    let gm_host = host.clone();
    let rm_host = host.clone();
    let gd_host = host.clone();

    AdapterRegistry::new()
        .register(GameEngineKind::Godot, || Box::new(GodotAdapter::new()))
        .register(GameEngineKind::Unreal, || Box::new(UnrealAdapter::new()))
        .register(GameEngineKind::Unity, || Box::new(UnityAdapter::new()))
        .register(GameEngineKind::GameMaker, move || {
            let gm = match gm_host {
                Some(ref h) => FrameworkAdapter::gamemaker_with_host(Arc::clone(h)),
                None => FrameworkAdapter::gamemaker(),
            };
            Box::new(SdkOverlayAdapter::new(Box::new(gm)))
        })
        .register(GameEngineKind::RpgMaker, move || {
            let rm = match rm_host {
                Some(ref h) => RpgMakerAdapter::with_host(Arc::clone(h)),
                None => RpgMakerAdapter::new(),
            };
            Box::new(SdkOverlayAdapter::new(Box::new(rm)))
        })
        .register(GameEngineKind::GDevelop, move || {
            let gd = match gd_host {
                Some(ref h) => GDevelopAdapter::with_host(Arc::clone(h)),
                None => GDevelopAdapter::new(),
            };
            Box::new(SdkOverlayAdapter::new(Box::new(gd)))
        })
        .register(GameEngineKind::Sdk, || Box::new(SdkAdapter::new_sdk()))
        .register(GameEngineKind::External, || {
            Box::new(ExternalPluginAdapter::new_external())
        })
        .with_framework_factory(move |spec| {
            let inner: Box<dyn EngineAdapter> = match (spec.framework, host.as_ref()) {
                (GameFrameworkKind::Bevy, Some(h)) => {
                    Box::new(BevyAdapter::with_host(spec, Arc::clone(h)))
                }
                (GameFrameworkKind::Bevy, None) => Box::new(BevyAdapter::new(spec)),
                (GameFrameworkKind::Phaser, Some(h)) => {
                    Box::new(PhaserAdapter::with_host(spec, Arc::clone(h)))
                }
                (GameFrameworkKind::Phaser, None) => Box::new(PhaserAdapter::new(spec)),
                (_, Some(h)) => Box::new(FrameworkAdapter::with_host(spec, Arc::clone(h))),
                (_, None) => Box::new(FrameworkAdapter::new(spec)),
            };
            Box::new(SdkOverlayAdapter::new(inner))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_game_proto::{FrameworkSpec, GameLanguageKind};

    #[test]
    fn default_registry_instantiates_every_engine_and_framework() {
        let reg = default_adapter_registry();
        let engines = [
            GameEngineKind::Godot, GameEngineKind::Unreal, GameEngineKind::Unity,
            GameEngineKind::GameMaker, GameEngineKind::RpgMaker,
            GameEngineKind::GDevelop, GameEngineKind::Sdk, GameEngineKind::External,
        ];
        for kind in engines {
            assert_eq!(reg.create(kind).expect("engine").engine_kind(), kind);
        }
        let frameworks = [
            GameFrameworkKind::Sdl3, GameFrameworkKind::Raylib, GameFrameworkKind::MonoGame,
            GameFrameworkKind::LibGdx, GameFrameworkKind::Love, GameFrameworkKind::Bevy,
            GameFrameworkKind::Phaser, GameFrameworkKind::Sfml, GameFrameworkKind::Fna,
            GameFrameworkKind::Pygame, GameFrameworkKind::Cocos2dx, GameFrameworkKind::RenPy,
        ];
        for fw in frameworks {
            let spec = FrameworkSpec { framework: fw, ui: fw.default_ui(), language: GameLanguageKind::Rust };
            assert_eq!(reg.create_framework(spec).expect("fw").framework_spec(), Some(spec));
        }
    }
}
