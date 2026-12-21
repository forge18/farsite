//! Read-only project identification, independent of adapter startup and SDK installation.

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
    if let Some(unreal) = find_unreal_manifest(root).and_then(|p| check_unreal_manifest(&p)) {
        matches.push(unreal);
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

fn find_unreal_manifest(root: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("uproject"))
        .collect();
    candidates.sort();
    candidates.into_iter().next()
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
    fn identifies_defold_by_manifest_from_file_root_or_subdirectory() -> std::io::Result<()> {
        let sandbox = farsite_game_testkit::GameSandbox::new("detect-defold");
        let manifest = sandbox.file("game.project");
        let nested = sandbox.file("main/world");
        std::fs::create_dir_all(&nested)?;
        std::fs::write(&manifest, "\u{feff}[project]\r\ntitle = Example\r\n")?;
        let manifest = manifest.canonicalize()?;
        let root = manifest
            .parent()
            .ok_or_else(|| std::io::Error::other("missing fixture parent"))?;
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
    fn does_not_accept_the_filename_alone_or_cross_a_git_boundary() -> std::io::Result<()> {
        let sandbox = farsite_game_testkit::GameSandbox::new("ignore-fake-defold");
        let parent = sandbox.file("game.project");
        std::fs::write(
            &parent,
            "[bootstrap]\nmain_collection = /main.collectionc\n",
        )?;
        assert_eq!(detect_project(&parent).len(), 1);
        let worktree = sandbox.file("nested");
        std::fs::create_dir(&worktree)?;
        std::fs::write(worktree.join(".git"), "gitdir: elsewhere\n")?;
        let invalid = worktree.join("game.project");
        std::fs::write(&invalid, "[other]\ntitle = Unrelated\n")?;
        assert!(detect_project(&invalid).is_empty());
        assert!(detect_project(&worktree).is_empty());
        Ok(())
    }

    #[test]
    fn identifies_godot_unity_and_unreal_projects() -> std::io::Result<()> {
        let sandbox = farsite_game_testkit::GameSandbox::new("detect-multi-engine");

        let godot = sandbox.dir("godot_gd");
        std::fs::create_dir_all(&godot)?;
        std::fs::write(godot.join("project.godot"), "config_version=5\n")?;
        let det = detect_project(&godot);
        assert_eq!(det.len(), 1);
        assert_eq!(det[0].engine, "godot");
        assert_eq!(det[0].recommended_sdk, "gdscript");

        let godot_cs = sandbox.dir("godot_cs");
        std::fs::create_dir_all(&godot_cs)?;
        std::fs::write(godot_cs.join("project.godot"), "config_version=5\n")?;
        std::fs::write(godot_cs.join("Game.csproj"), "<Project />")?;
        assert_eq!(detect_project(&godot_cs)[0].recommended_sdk, "csharp");

        let unity = sandbox.dir("unity_proj");
        std::fs::create_dir_all(unity.join("ProjectSettings"))?;
        std::fs::write(
            unity.join("ProjectSettings/ProjectVersion.txt"),
            "m_EditorVersion: 6000.0.1f1\n",
        )?;
        assert_eq!(detect_project(&unity)[0].engine, "unity");
        assert_eq!(detect_project(&unity)[0].recommended_sdk, "csharp");

        let unreal = sandbox.dir("unreal_proj");
        std::fs::create_dir_all(&unreal)?;
        std::fs::write(unreal.join("Demo.uproject"), r#"{"FileVersion":3}"#)?;
        assert_eq!(detect_project(&unreal)[0].engine, "unreal");
        assert_eq!(detect_project(&unreal)[0].recommended_sdk, "cpp");
        Ok(())
    }
}
