//! Shared, read-only project manifest detection for `farsite-game-cli` (`doctor`, `sdk install`)
//! and `farsite-game-daemon` (`--engine auto`).

use farsite_game_proto::GameEngineKind;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ProjectDetection {
    pub engine: String,
    pub project_root: PathBuf,
    pub evidence: PathBuf,
    pub recommended_sdk: String,
}

impl ProjectDetection {
    /// Map the detected engine string to a daemon [`GameEngineKind`], if supported natively.
    pub fn engine_kind(&self) -> Option<GameEngineKind> {
        match self.engine.as_str() {
            "godot" => Some(GameEngineKind::Godot),
            "unity" => Some(GameEngineKind::Unity),
            "unreal" => Some(GameEngineKind::Unreal),
            "gamemaker" => Some(GameEngineKind::GameMaker),
            "rpgmaker" => Some(GameEngineKind::RpgMaker),
            "gdevelop" => Some(GameEngineKind::GDevelop),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct Detector {
    version: u32,
    engine: String,
    manifest: String,
    any_ini_key: Vec<IniKey>,
    recommended_sdk: String,
}

#[derive(Deserialize)]
struct IniKey {
    section: String,
    key: String,
}

const BUILTIN_DETECTORS: &[&str] = &[include_str!("detectors/defold.json")];
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Canonicalize `path` while preserving a symlink leaf for non-directory symlinks so callers
/// can reject symlinked manifests instead of silently following them to an external file.
pub fn resolve_input_path(path: &Path) -> io::Result<PathBuf> {
    let meta = path.symlink_metadata()?;
    if meta.file_type().is_symlink()
        && !path.is_dir()
        && let Some(name) = path.file_name()
    {
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.canonicalize()?,
            _ => std::env::current_dir()?.canonicalize()?,
        };
        return Ok(parent.join(name));
    }
    path.canonicalize()
}

/// Return the matches at the nearest project root, without crossing a Git worktree boundary.
pub fn detect_project(path: &Path) -> Vec<ProjectDetection> {
    let Ok(path) = resolve_input_path(path) else {
        return Vec::new();
    };
    let detectors: Vec<Detector> = BUILTIN_DETECTORS
        .iter()
        .filter_map(|manifest| serde_json::from_str(manifest).ok())
        .filter(|detector: &Detector| detector.version == 1)
        .collect();

    let Ok(meta) = path.symlink_metadata() else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() && !path.is_dir() {
        return Vec::new();
    }

    if meta.is_file()
        && let Some(direct) = detect_manifest_file(&path, &detectors)
    {
        return direct;
    }

    let start = if path.is_dir() {
        Some(path.as_path())
    } else {
        path.parent()
    };
    for root in start.into_iter().flat_map(Path::ancestors) {
        let matches = detect_in_root(root, &detectors);
        if !matches.is_empty() || root.join(".git").exists() {
            return matches;
        }
    }
    Vec::new()
}

/// Infer the target [`GameEngineKind`] from a `launch` project directory, manifest, or executable.
///
/// Validates on-disk manifests through [`detect_project`] (rejecting symlinks, oversized files,
/// and forged filenames), then falls back to filename/extension heuristics for non-existent paths
/// or compiled engine executables.
pub fn infer_engine_for_path(path: &str) -> GameEngineKind {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return GameEngineKind::Auto;
    }
    let p = Path::new(trimmed);
    if p.exists() {
        let matches = detect_project(p);
        if let Some(kind) = matches.iter().find_map(ProjectDetection::engine_kind) {
            return kind;
        }
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".uproject") || lower.contains("unrealeditor") {
        return GameEngineKind::Unreal;
    }
    if lower.ends_with("project.godot") || lower.contains("godot") {
        return GameEngineKind::Godot;
    }
    if lower.ends_with(".yyp") {
        return GameEngineKind::GameMaker;
    }
    if lower.ends_with(".rmmzproject") || lower.ends_with(".rpgproject") {
        return GameEngineKind::RpgMaker;
    }
    if lower.contains("unity") {
        return GameEngineKind::Unity;
    }
    GameEngineKind::Auto
}

fn detect_manifest_file(path: &Path, detectors: &[Detector]) -> Option<Vec<ProjectDetection>> {
    let file_name = path.file_name().and_then(|n| n.to_str())?;
    let matching: Vec<_> = detectors
        .iter()
        .filter(|detector| file_name == detector.manifest.as_str())
        .collect();
    if !matching.is_empty() {
        return Some(
            matching
                .into_iter()
                .filter_map(|detector| detector.check(path))
                .collect(),
        );
    }
    if file_name == "project.godot" {
        return Some(check_godot_manifest(path).into_iter().collect());
    }
    if path.extension().and_then(|ext| ext.to_str()) == Some("uproject") {
        return Some(check_unreal_manifest(path).into_iter().collect());
    }
    if path.extension().and_then(|ext| ext.to_str()) == Some("yyp") {
        return Some(check_gamemaker_manifest(path).into_iter().collect());
    }
    if matches!(
        file_name.to_ascii_lowercase().as_str(),
        "game.rmmzproject" | "game.rpgproject"
    ) {
        return Some(check_rpgmaker_manifest(path).into_iter().collect());
    }
    if file_name == "game.json" {
        return check_gdevelop_manifest(path).map(|det| vec![det]);
    }
    if file_name == "ProjectVersion.txt"
        && path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some("ProjectSettings")
    {
        return Some(check_unity_manifest(path).into_iter().collect());
    }
    None
}

fn detect_in_root(root: &Path, detectors: &[Detector]) -> Vec<ProjectDetection> {
    let mut matches: Vec<ProjectDetection> = detectors
        .iter()
        .filter_map(|detector| detector.check(&root.join(&detector.manifest)))
        .collect();
    if let Some(godot) = check_godot_manifest(&root.join("project.godot")) {
        matches.push(godot);
    }
    if let Some(unity) = check_unity_manifest(&root.join("ProjectSettings/ProjectVersion.txt")) {
        matches.push(unity);
    }
    if let Some(unreal) =
        find_manifest_with_ext(root, "uproject").and_then(|p| check_unreal_manifest(&p))
    {
        matches.push(unreal);
    }
    if let Some(gm) =
        find_manifest_with_ext(root, "yyp").and_then(|p| check_gamemaker_manifest(&p))
    {
        matches.push(gm);
    }
    if let Some(rm) = find_rpgmaker_manifest(root).and_then(|p| check_rpgmaker_manifest(&p)) {
        matches.push(rm);
    }
    if let Some(gd) = check_gdevelop_manifest(&root.join("game.json")) {
        matches.push(gd);
    }
    matches
}

fn read_regular_manifest(manifest: &Path) -> Option<String> {
    let metadata = manifest.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    std::fs::read_to_string(manifest).ok()
}

fn check_godot_manifest(manifest: &Path) -> Option<ProjectDetection> {
    let text = read_regular_manifest(manifest)?;
    let mut section = "";
    let mut valid = false;
    for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            section = header.trim();
        } else if let Some((key, value)) = line.split_once('=')
            && !value.trim().is_empty()
        {
            let key = key.trim();
            if (section.is_empty() && key == "config_version")
                || (section == "application" && key == "config/name")
            {
                valid = true;
                break;
            }
        }
    }
    if !valid {
        return None;
    }
    let root = manifest.parent()?;
    let has_csproj = std::fs::read_dir(root)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("csproj"));
    let is_csharp = text.contains("\"C#\"") || text.contains("[dotnet]") || has_csproj;
    Some(ProjectDetection {
        engine: "godot".into(),
        project_root: root.to_path_buf(),
        evidence: manifest.to_path_buf(),
        recommended_sdk: if is_csharp { "csharp" } else { "gdscript" }.into(),
    })
}

fn check_unity_manifest(manifest: &Path) -> Option<ProjectDetection> {
    let text = read_regular_manifest(manifest)?;
    if !text
        .trim_start_matches('\u{feff}')
        .lines()
        .any(|line| line.trim_start().starts_with("m_EditorVersion:"))
    {
        return None;
    }
    let root = manifest.parent()?.parent()?;
    Some(ProjectDetection {
        engine: "unity".into(),
        project_root: root.to_path_buf(),
        evidence: manifest.to_path_buf(),
        recommended_sdk: "csharp".into(),
    })
}

fn find_manifest_with_ext(root: &Path, ext: &str) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some(ext))
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

fn find_rpgmaker_manifest(root: &Path) -> Option<PathBuf> {
    for name in ["game.rmmzproject", "Game.rpgproject"] {
        let p = root.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn check_unreal_manifest(manifest: &Path) -> Option<ProjectDetection> {
    let text = read_regular_manifest(manifest)?;
    let parsed: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    parsed.get("FileVersion")?;
    Some(ProjectDetection {
        engine: "unreal".into(),
        project_root: manifest.parent()?.to_path_buf(),
        evidence: manifest.to_path_buf(),
        recommended_sdk: "cpp".into(),
    })
}

fn check_gamemaker_manifest(manifest: &Path) -> Option<ProjectDetection> {
    let text = read_regular_manifest(manifest)?;
    if !text.contains("GMProject") && !text.contains("\"resources\"") {
        return None;
    }
    Some(ProjectDetection {
        engine: "gamemaker".into(),
        project_root: manifest.parent()?.to_path_buf(),
        evidence: manifest.to_path_buf(),
        recommended_sdk: "c".into(),
    })
}

fn check_rpgmaker_manifest(manifest: &Path) -> Option<ProjectDetection> {
    let text = read_regular_manifest(manifest)?;
    let body = text.trim_start_matches('\u{feff}');
    if !body.contains("RPGMZ") && !body.contains("RPGMV") {
        return None;
    }
    Some(ProjectDetection {
        engine: "rpgmaker".into(),
        project_root: manifest.parent()?.to_path_buf(),
        evidence: manifest.to_path_buf(),
        recommended_sdk: "typescript".into(),
    })
}

fn check_gdevelop_manifest(manifest: &Path) -> Option<ProjectDetection> {
    let text = read_regular_manifest(manifest)?;
    let parsed: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    parsed.get("gdVersion")?;
    Some(ProjectDetection {
        engine: "gdevelop".into(),
        project_root: manifest.parent()?.to_path_buf(),
        evidence: manifest.to_path_buf(),
        recommended_sdk: "typescript".into(),
    })
}

impl Detector {
    fn check(&self, manifest: &Path) -> Option<ProjectDetection> {
        let text = read_regular_manifest(manifest)?;
        let mut section = "";
        for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
            if let Some(header) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                section = header.trim();
            } else if let Some((key, value)) = line.split_once('=')
                && !value.trim().is_empty()
                && self
                    .any_ini_key
                    .iter()
                    .any(|rule| rule.section == section && rule.key == key.trim())
            {
                return Some(ProjectDetection {
                    engine: self.engine.clone(),
                    project_root: manifest.parent()?.to_path_buf(),
                    evidence: manifest.to_path_buf(),
                    recommended_sdk: self.recommended_sdk.clone(),
                });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_defold_by_manifest_from_file_root_or_subdirectory() -> io::Result<()> {
        let sb = farsite_game_testkit::GameSandbox::new("detect-defold");
        let manifest = sb.file("game.project");
        let nested = sb.file("main/world");
        std::fs::create_dir_all(&nested)?;
        std::fs::write(&manifest, "\u{feff}[project]\r\ntitle = Example\r\n")?;
        let manifest = manifest.canonicalize()?;
        let root = manifest
            .parent()
            .ok_or_else(|| io::Error::other("missing fixture parent"))?;
        for start in [&manifest, root, nested.as_path()] {
            assert_eq!(
                detect_project(start),
                [ProjectDetection {
                    engine: "defold".into(),
                    project_root: root.to_path_buf(),
                    evidence: manifest.clone(),
                    recommended_sdk: "lua".into(),
                }]
            );
        }
        Ok(())
    }

    #[test]
    fn rejects_invalid_manifest_and_git_boundary() -> io::Result<()> {
        let sb = farsite_game_testkit::GameSandbox::new("ignore-fake-defold");
        let parent = sb.file("game.project");
        std::fs::write(&parent, "[bootstrap]\nmain_collection = /main.collectionc\n")?;
        assert_eq!(detect_project(&parent).len(), 1);
        let wt = sb.dir("nested");
        std::fs::write(wt.join(".git"), "gitdir: elsewhere\n")?;
        let invalid = wt.join("game.project");
        std::fs::write(&invalid, "[other]\ntitle = Unrelated\n")?;
        assert!(detect_project(&invalid).is_empty());
        assert!(detect_project(&wt).is_empty());
        Ok(())
    }

    #[test]
    fn identifies_all_supported_engines_and_infers_engine_kind() -> io::Result<()> {
        let sb = farsite_game_testkit::GameSandbox::new("detect-all-engines");
        let cases = [
            ("gd", "project.godot", "config_version=5\n", "godot", "gdscript", GameEngineKind::Godot),
            ("un", "ProjectSettings/ProjectVersion.txt", "m_EditorVersion: 6000.0.1f1\n", "unity", "csharp", GameEngineKind::Unity),
            ("ue", "Demo.uproject", r#"{"FileVersion":3}"#, "unreal", "cpp", GameEngineKind::Unreal),
            ("gm", "Demo.yyp", r#"{"$GMProject":"","resources":[]}"#, "gamemaker", "c", GameEngineKind::GameMaker),
            ("rm", "game.rmmzproject", "RPGMZ 1.8.0\n", "rpgmaker", "typescript", GameEngineKind::RpgMaker),
            ("gdev", "game.json", r#"{"gdVersion":{"major":5}}"#, "gdevelop", "typescript", GameEngineKind::GDevelop),
        ];
        for (dir, rel, body, eng, sdk, kind) in cases {
            let root = sb.dir(dir);
            let file = root.join(rel);
            std::fs::create_dir_all(file.parent().unwrap())?;
            std::fs::write(&file, body)?;
            let det = detect_project(&root);
            assert_eq!((det.len(), det[0].engine.as_str(), det[0].recommended_sdk.as_str()), (1, eng, sdk));
            assert_eq!(infer_engine_for_path(root.to_str().unwrap()), kind);
        }
        assert_eq!(infer_engine_for_path("/nonexistent/Demo.uproject"), GameEngineKind::Unreal);
        Ok(())
    }
}
