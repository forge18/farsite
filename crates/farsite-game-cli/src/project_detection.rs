//! Read-only project identification, independent of adapter startup and SDK installation.

use serde::{Deserialize, Serialize};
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

/// Return the matches at the nearest project root, without crossing a Git worktree boundary.
pub fn detect_project(path: &Path) -> Vec<ProjectDetection> {
    let Ok(path) = path.canonicalize() else {
        return Vec::new();
    };
    let detectors: Vec<Detector> = BUILTIN_DETECTORS
        .iter()
        .filter_map(|manifest| serde_json::from_str(manifest).ok())
        .filter(|detector: &Detector| detector.version == 1)
        .collect();

    if path.is_file() {
        let matching: Vec<_> = detectors
            .iter()
            .filter(|detector| {
                path.file_name()
                    .is_some_and(|name| name == detector.manifest.as_str())
            })
            .collect();
        if !matching.is_empty() {
            return matching
                .into_iter()
                .filter_map(|detector| detector.check(&path))
                .collect();
        }
    }

    let start = if path.is_dir() {
        Some(path.as_path())
    } else {
        path.parent()
    };
    for root in start.into_iter().flat_map(Path::ancestors) {
        let matches: Vec<_> = detectors
            .iter()
            .filter_map(|detector| detector.check(&root.join(&detector.manifest)))
            .collect();
        if !matches.is_empty() || root.join(".git").exists() {
            return matches;
        }
    }
    Vec::new()
}

impl Detector {
    fn check(&self, manifest: &Path) -> Option<ProjectDetection> {
        let metadata = manifest.metadata().ok()?;
        if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
            return None;
        }
        let text = std::fs::read_to_string(manifest).ok()?;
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
}
