//! Shell completion generator and `farsite-web skill install` helper.

use crate::commands::{Cli, CliShell, CliSkillTarget};
use clap::CommandFactory;
use std::collections::BTreeSet;
use std::path::PathBuf;

pub fn generate_completions(shell: CliShell) -> String {
    let (commands, flags) = completion_values();
    let commands = commands.join(" ");
    let flags = flags.join(" ");
    match shell {
        CliShell::Bash => format!(
            "_farsite_web() {{\n  local cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n  COMPREPLY=( $(compgen -W '{commands} {flags}' -- \"$cur\") )\n}}\ncomplete -F _farsite_web farsite-web\n"
        ),
        CliShell::Zsh => format!("#compdef farsite-web\n_arguments '*:command:({commands} {flags})'\n"),
        CliShell::Fish => {
            let mut script = String::from("complete -c farsite-web -f\n");
            for value in commands.split_whitespace().chain(flags.split_whitespace()) {
                script.push_str(&format!("complete -c farsite-web -a '{value}'\n"));
            }
            script
        }
        CliShell::Powershell => format!(
            "Register-ArgumentCompleter -CommandName farsite-web -ScriptBlock {{\n  param($wordToComplete)\n  @('{commands} {flags}'.Split(' ')) | Where-Object {{ $_.StartsWith($wordToComplete) }} | ForEach-Object {{ [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_) }}\n}}\n"
        ),
    }
}

fn completion_values() -> (Vec<String>, Vec<String>) {
    let command = Cli::command();
    let commands = command
        .get_subcommands()
        .filter(|subcommand| !subcommand.is_hide_set())
        .map(|subcommand| subcommand.get_name().to_owned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut flags = BTreeSet::new();
    collect_flags(&command, &mut flags);
    (commands, flags.into_iter().collect())
}

fn collect_flags(command: &clap::Command, flags: &mut BTreeSet<String>) {
    for arg in command.get_arguments().filter(|arg| !arg.is_hide_set()) {
        if let Some(long) = arg.get_long() {
            flags.insert(format!("--{long}"));
        }
    }
    for subcommand in command
        .get_subcommands()
        .filter(|subcommand| !subcommand.is_hide_set())
    {
        collect_flags(subcommand, flags);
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
            let path = root.join("farsite-web").join("SKILL.md");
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
    fn shell_scripts_follow_cli_and_skill_installs_to_override() {
        for shell in [
            CliShell::Bash,
            CliShell::Zsh,
            CliShell::Fish,
            CliShell::Powershell,
        ] {
            let script = generate_completions(shell);
            assert!(script.contains("har-replay"));
            assert!(script.contains("extension"));
            assert!(script.contains("--device"));
            assert!(script.contains("--fake-video"));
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
