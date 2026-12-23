//! Engine adapter registry and `--engine auto` target/path inference.

use farsite_game_adapter::EngineAdapter;
use farsite_game_proto::{FrameworkSpec, GameEngineKind};
use std::collections::BTreeMap;
use std::sync::Arc;

pub type AdapterFactory =
    Arc<dyn Fn(GameEngineKind) -> Option<Box<dyn EngineAdapter>> + Send + Sync>;

pub type EngineFactory = Arc<dyn Fn() -> Box<dyn EngineAdapter> + Send + Sync>;

pub type FrameworkFactory = Arc<dyn Fn(FrameworkSpec) -> Box<dyn EngineAdapter> + Send + Sync>;

/// Registry of concrete engine and framework adapters supporting multi-engine target
/// discovery and `--engine auto` URI/path inference.
#[derive(Clone, Default)]
pub struct AdapterRegistry {
    factories: BTreeMap<u8, (GameEngineKind, EngineFactory)>,
    framework_factory: Option<FrameworkFactory>,
    fallback: Option<AdapterFactory>,
}

impl AdapterRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wrap a legacy closure-based [`AdapterFactory`] for tests.
    pub fn from_factory(factory: AdapterFactory) -> Self {
        Self {
            factories: BTreeMap::new(),
            framework_factory: None,
            fallback: Some(factory),
        }
    }

    pub fn with_framework_factory<F>(mut self, factory: F) -> Self
    where
        F: Fn(FrameworkSpec) -> Box<dyn EngineAdapter> + Send + Sync + 'static,
    {
        self.framework_factory = Some(Arc::new(factory));
        self
    }

    pub fn create_framework(&self, spec: FrameworkSpec) -> Option<Box<dyn EngineAdapter>> {
        self.framework_factory.as_ref().map(|f| f(spec))
    }

    pub fn register<F>(mut self, kind: GameEngineKind, factory: F) -> Self
    where
        F: Fn() -> Box<dyn EngineAdapter> + Send + Sync + 'static,
    {
        self.factories
            .insert(engine_sort_key(kind), (kind, Arc::new(factory)));
        self
    }

    pub fn create(&self, kind: GameEngineKind) -> Option<Box<dyn EngineAdapter>> {
        if let Some((_, f)) = self.factories.get(&engine_sort_key(kind)) {
            return Some(f());
        }
        if kind == GameEngineKind::Auto
            && let Some((_, f)) = self.factories.values().next()
        {
            return Some(f());
        }
        self.fallback.as_ref().and_then(|f| f(kind))
    }

    /// Instantiate one adapter for every registered engine (used by `targets --engine auto`).
    pub fn create_all(&self) -> Vec<Box<dyn EngineAdapter>> {
        if !self.factories.is_empty() {
            return self.factories.values().map(|(_, f)| f()).collect();
        }
        self.fallback
            .as_ref()
            .and_then(|f| f(GameEngineKind::Auto))
            .into_iter()
            .collect()
    }
}

fn engine_sort_key(kind: GameEngineKind) -> u8 {
    match kind {
        GameEngineKind::Godot => 1,
        GameEngineKind::Unreal => 2,
        GameEngineKind::Unity => 3,
        GameEngineKind::GameMaker => 4,
        GameEngineKind::RpgMaker => 5,
        GameEngineKind::GDevelop => 6,
        GameEngineKind::Sdk => 7,
        GameEngineKind::External => 8,
        GameEngineKind::Auto => 0,
    }
}

/// Infer the target engine from an `attach` endpoint URI or address.
pub fn infer_engine_for_target(target: &str) -> GameEngineKind {
    let lower = target.trim().to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("ws://")
        || lower.starts_with("unreal://")
        || lower.ends_with(":30010")
        || lower.contains(":30010/")
    {
        return GameEngineKind::Unreal;
    }
    if lower.starts_with("sdb://")
        || lower.starts_with("unity://")
        || lower.ends_with(":56000")
    {
        return GameEngineKind::Unity;
    }
    if lower.starts_with("sdk://") {
        return GameEngineKind::Sdk;
    }
    if lower.starts_with("plugin://") {
        return GameEngineKind::External;
    }
    if lower.starts_with("gamemaker://") {
        return GameEngineKind::GameMaker;
    }
    if lower.starts_with("rpgmaker://") {
        return GameEngineKind::RpgMaker;
    }
    if lower.starts_with("gdevelop://") {
        return GameEngineKind::GDevelop;
    }
    if lower.starts_with("listen://")
        || lower.starts_with("tcp://")
        || lower.starts_with("godot://")
    {
        return GameEngineKind::Godot;
    }
    GameEngineKind::Auto
}

/// Infer the target engine from a `launch` project or executable path via the shared
/// hardened manifest detector in [`farsite_game_runtime::project_detection`].
pub fn infer_engine_for_path(path: &str) -> GameEngineKind {
    farsite_game_runtime::infer_engine_for_path(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_engine_kinds_from_endpoints_and_project_paths() {
        assert_eq!(infer_engine_for_target("http://127.0.0.1:30010"), GameEngineKind::Unreal);
        assert_eq!(infer_engine_for_target("127.0.0.1:30010"), GameEngineKind::Unreal);
        assert_eq!(infer_engine_for_target("sdb://127.0.0.1:56000"), GameEngineKind::Unity);
        assert_eq!(infer_engine_for_target("tcp://127.0.0.1:6007"), GameEngineKind::Godot);
        assert_eq!(infer_engine_for_target("sdk://127.0.0.1:9911"), GameEngineKind::Sdk);
        assert_eq!(infer_engine_for_path("/games/Demo.uproject"), GameEngineKind::Unreal);
        assert_eq!(infer_engine_for_path("/games/project.godot"), GameEngineKind::Godot);
    }
}
