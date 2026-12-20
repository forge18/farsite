//! Shell completion generator and `farsite skill install` helper.

use crate::commands::{CliShell, CliSkillTarget};
use std::path::PathBuf;

pub fn generate_completions(shell: CliShell) -> String {
    format!("# farsite completions ({shell:?})\n")
}

pub fn install_skill(_target: CliSkillTarget, _dir: Option<&str>) -> Result<Vec<PathBuf>, String> {
    Ok(Vec::new())
}
