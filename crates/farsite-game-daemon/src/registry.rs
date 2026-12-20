//! Engine adapter registry and `--engine auto` target/path inference.

use farsite_game_adapter::EngineAdapter;
use farsite_game_proto::GameEngineKind;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

pub type AdapterFactory =
    Arc<dyn Fn(GameEngineKind) -> Option<Box<dyn EngineAdapter>> + Send + Sync>;

pub type EngineFactory = Arc<dyn Fn() -> Box<dyn EngineAdapter> + Send + Sync>;

/// Registry of concrete engine adapters supporting multi-engine target discovery and
/// `--engine auto` URI/path inference.
#[derive(Clone, Default)]
pub struct AdapterRegistry {
    factories: BTreeMap<u8, (GameEngineKind, EngineFactory)>,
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
            fallback: Some(factory),
        }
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
        GameEngineKind::Sdk => 4,
        GameEngineKind::External => 5,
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
    if lower.starts_with("listen://")
        || lower.starts_with("tcp://")
        || lower.starts_with("godot://")
    {
        return GameEngineKind::Godot;
    }
    GameEngineKind::Auto
}

/// Infer the target engine from a `launch` project or executable path.
pub fn infer_engine_for_path(path: &str) -> GameEngineKind {
    let lower = path.trim().to_ascii_lowercase();
    if lower.ends_with(".uproject") || lower.contains("unrealeditor") {
        return GameEngineKind::Unreal;
    }
    if lower.ends_with("project.godot") || lower.contains("godot") {
        return GameEngineKind::Godot;
    }
    let p = Path::new(path);
    if p.is_dir() {
        if p.join("project.godot").is_file() {
            return GameEngineKind::Godot;
        }
        if p.join("ProjectSettings").join("ProjectVersion.txt").is_file() {
            return GameEngineKind::Unity;
        }
        if std::fs::read_dir(p)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.path().extension().and_then(|x| x.to_str()) == Some("uproject"))
        {
            return GameEngineKind::Unreal;
        }
    }
    if lower.contains("unity") {
        return GameEngineKind::Unity;
    }
    GameEngineKind::Auto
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
