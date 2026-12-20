//! Shell completion generator and `farsite skill install` helper.

use crate::commands::{CliShell, CliSkillTarget};
use std::path::PathBuf;

const COMMANDS: &str = "open back forward reload tabs tab attach detach map zoom find frames frame get is mouse touch file-chooser tree scroll scroll-into-view type set-content add-style-tag add-script-tag highlight coverage vault init-script batch query act press keydown keyup wait download clipboard fill pick set-date extract collect net route scan-js api req env dom eval cdp bidi workers worker-eval storage storage-state emulate dialog speech listen perf vitals read links audit-security audit-ui handoff cassette memory crawl window diag tail targets attach-target scene shot video media diff-shot probe pdf har clock ws sw a11y webauthn assert trace install doctor completions skill checkpoint fork rewind export replay session daemon";
const FLAGS: &str = "--json --session --engine --owner --max-bytes --cursor --timeout --fields";

pub fn generate_completions(shell: CliShell) -> String {
    match shell {
        CliShell::Bash => format!(
            "_farsite() {{\n  local cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n  COMPREPLY=( $(compgen -W '{COMMANDS} {FLAGS}' -- \"$cur\") )\n}}\ncomplete -F _farsite farsite\n"
        ),
        CliShell::Zsh => format!("#compdef farsite\n_arguments '*:command:({COMMANDS} {FLAGS})'\n"),
        CliShell::Fish => {
            let mut script = String::from("complete -c farsite -f\n");
            for value in COMMANDS.split_whitespace().chain(FLAGS.split_whitespace()) {
                script.push_str(&format!("complete -c farsite -a '{value}'\n"));
            }
            script
        }
        CliShell::Powershell => format!(
            "Register-ArgumentCompleter -CommandName farsite -ScriptBlock {{\n  param($wordToComplete)\n  @('{COMMANDS} {FLAGS}'.Split(' ')) | Where-Object {{ $_.StartsWith($wordToComplete) }} | ForEach-Object {{ [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_) }}\n}}\n"
        ),
    }
}

pub fn install_skill(target: CliSkillTarget, dir: Option<&str>) -> Result<Vec<PathBuf>, String> {
    let roots = if let Some(dir) = dir {
        vec![farsite_proto::normalize_os_path(dir)]
    } else {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .ok_or_else(|| "home directory is unavailable; pass --dir".to_owned())?;
        let home = PathBuf::from(home);
        match target {
            CliSkillTarget::Claude => vec![home.join(".claude/skills")],
            CliSkillTarget::Codex => vec![home.join(".codex/skills")],
            CliSkillTarget::Agents => vec![home.join(".agents/skills")],
            CliSkillTarget::All => vec![
                home.join(".claude/skills"),
                home.join(".codex/skills"),
                home.join(".agents/skills"),
            ],
        }
    };
    roots
        .into_iter()
        .map(|root| {
            let path = root.join("farsite").join("SKILL.md");
            let parent = path
                .parent()
                .ok_or_else(|| "invalid skill install path".to_owned())?;
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("create '{}': {err}", parent.display()))?;
            std::fs::write(&path, crate::AGENT_SKILL_MD)
                .map_err(|err| format!("write '{}': {err}", path.display()))?;
            Ok(path)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_testkit::TestSandbox;

    #[test]
    fn shell_scripts_cover_commands_and_skill_installs_to_override() {
        for shell in [
            CliShell::Bash,
            CliShell::Zsh,
            CliShell::Fish,
            CliShell::Powershell,
        ] {
            let script = generate_completions(shell);
            assert!(script.contains("audit-ui") && script.contains("--max-bytes"));
        }
        let sandbox = TestSandbox::new("cli-skill");
        let paths =
            install_skill(CliSkillTarget::All, Some(sandbox.path().to_str().unwrap())).unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(
            std::fs::read_to_string(&paths[0]).unwrap(),
            crate::AGENT_SKILL_MD
        );
    }
}
