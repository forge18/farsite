//! Repository-scoped `.farsite.toml` configuration loader.

use crate::{Cli, CliEngineKind, CliError};
use std::path::{Path, PathBuf};

#[derive(Default)]
struct ProjectConfig {
    engine: Option<CliEngineKind>,
    session: Option<String>,
    owner: Option<String>,
    proxy: Option<String>,
    proxy_bypass: Vec<String>,
    allow_origins: Vec<String>,
    block_origins: Vec<String>,
    timeout: Option<u64>,
    ignore_https_errors: Option<bool>,
    max_bytes: Option<usize>,
    profile_dir: Option<String>,
    mask_untrusted: Option<bool>,
}

pub fn apply_project_config(cli: &mut Cli) -> Result<(), CliError> {
    if let Some(path) = std::env::var_os("FARSITE_CONFIG") {
        return apply_config_file(cli, Path::new(&path)).map_err(CliError::InvalidArgument);
    }
    let dir = std::env::current_dir()
        .map_err(|err| CliError::InvalidArgument(format!("resolve current directory: {err}")))?;
    apply_project_config_from_dir(cli, dir).map_err(CliError::InvalidArgument)
}

pub fn apply_project_config_from_dir(
    cli: &mut Cli,
    start_dir: impl AsRef<Path>,
) -> Result<(), String> {
    let Some(path) = discover_config(start_dir.as_ref()) else {
        return Ok(());
    };
    apply_config_file(cli, &path)
}

fn apply_config_file(cli: &mut Cli, path: &Path) -> Result<(), String> {
    let source = std::fs::read_to_string(path)
        .map_err(|err| format!("read config '{}': {err}", path.display()))?;
    let config = parse_config(&source).map_err(|err| format!("{}: {err}", path.display()))?;
    if cli.engine.is_none() {
        cli.engine = config.engine;
    }
    if cli.session.is_none() {
        cli.session.clone_from(&config.session);
    }
    if cli.owner.is_none() {
        cli.owner.clone_from(&config.owner);
    }
    if cli.proxy.is_none() {
        cli.proxy.clone_from(&config.proxy);
    }
    if cli.proxy_bypass.is_empty() {
        cli.proxy_bypass.clone_from(&config.proxy_bypass);
    }
    if cli.allow_origins.is_empty() {
        cli.allow_origins.clone_from(&config.allow_origins);
    }
    if cli.block_origins.is_empty() {
        cli.block_origins.clone_from(&config.block_origins);
    }
    if cli.timeout.is_none() {
        cli.timeout = config.timeout;
    }
    if cli.ignore_https_errors.is_none() {
        cli.ignore_https_errors = config.ignore_https_errors;
    }
    if cli.max_bytes.is_none() {
        cli.max_bytes = config.max_bytes;
    }
    if cli.profile_dir.is_none() {
        cli.profile_dir.clone_from(&config.profile_dir);
    }
    if cli.mask_untrusted.is_none() {
        cli.mask_untrusted = config.mask_untrusted;
    }
    Ok(())
}

fn discover_config(start_dir: &Path) -> Option<PathBuf> {
    let mut dir = start_dir;
    loop {
        for name in [".farsite.toml", "farsite.toml"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        dir = dir.parent()?;
    }
}

fn parse_config(source: &str) -> Result<ProjectConfig, String> {
    let mut config = ProjectConfig::default();
    let mut active = true;
    for (index, raw) in source.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            active = line == "[farsite]";
            continue;
        }
        if !active {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("line {}: expected key = value", index + 1));
        };
        let key = key.trim();
        let value = value.trim();
        let invalid = |message: &str| format!("line {}: {message}", index + 1);
        match key {
            "engine" => {
                config.engine = Some(
                    match parse_string(value).map_err(|e| invalid(&e))?.as_str() {
                        "chrome" => CliEngineKind::Chrome,
                        "firefox" => CliEngineKind::Firefox,
                        "webkit" => CliEngineKind::Webkit,
                        other => return Err(invalid(&format!("invalid engine '{other}'"))),
                    },
                )
            }
            "session" => config.session = Some(parse_string(value).map_err(|e| invalid(&e))?),
            "owner" => config.owner = Some(parse_string(value).map_err(|e| invalid(&e))?),
            "proxy" => config.proxy = Some(parse_string(value).map_err(|e| invalid(&e))?),
            "proxy_bypass" => {
                config.proxy_bypass = parse_strings(value).map_err(|e| invalid(&e))?
            }
            "allow_origin" => {
                config.allow_origins = parse_strings(value).map_err(|e| invalid(&e))?
            }
            "block_origin" => {
                config.block_origins = parse_strings(value).map_err(|e| invalid(&e))?
            }
            "timeout" => {
                config.timeout = Some(
                    value
                        .parse()
                        .map_err(|_| invalid("timeout must be an integer"))?,
                )
            }
            "ignore_https_errors" => {
                config.ignore_https_errors = Some(parse_bool(value).map_err(|e| invalid(&e))?)
            }
            "max_bytes" => {
                config.max_bytes = Some(
                    value
                        .parse()
                        .map_err(|_| invalid("max_bytes must be an integer"))?,
                )
            }
            "profile_dir" => {
                config.profile_dir = Some(parse_string(value).map_err(|e| invalid(&e))?)
            }
            "mask_untrusted" => {
                config.mask_untrusted = Some(parse_bool(value).map_err(|e| invalid(&e))?)
            }
            _ => return Err(invalid(&format!("unknown config key '{key}'"))),
        }
    }
    Ok(config)
}

fn strip_comment(line: &str) -> &str {
    let (mut quoted, mut escaped) = (false, false);
    for (index, ch) in line.char_indices() {
        if ch == '"' && !escaped {
            quoted = !quoted;
        }
        if ch == '#' && !quoted {
            return &line[..index];
        }
        escaped = ch == '\\' && !escaped;
        if ch != '\\' {
            escaped = false;
        }
    }
    line
}

fn parse_string(value: &str) -> Result<String, String> {
    serde_json::from_str(value).map_err(|_| "expected a quoted string".to_owned())
}

fn parse_strings(value: &str) -> Result<Vec<String>, String> {
    if value.starts_with('[') {
        serde_json::from_str(value).map_err(|_| "expected an array of quoted strings".to_owned())
    } else {
        Ok(vec![parse_string(value)?])
    }
}

fn parse_bool(value: &str) -> Result<bool, String> {
    value
        .parse()
        .map_err(|_| "expected true or false".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use farsite_testkit::TestSandbox;

    #[test]
    fn project_config_fills_defaults_and_preserves_cli_values() {
        let sandbox = TestSandbox::new("cli-config");
        let nested = sandbox.dir("a/b");
        std::fs::write(sandbox.file(".farsite.toml"), "[farsite]\nengine = \"firefox\"\nsession = \"from-file\"\nallow_origin = [\"https://a.test\"]\ntimeout = 123\nmask_untrusted = true\n").unwrap();
        let mut cli = Cli::parse_from(["farsite", "--session", "from-cli", "map"]);
        apply_project_config_from_dir(&mut cli, nested).unwrap();
        assert!(matches!(cli.engine, Some(CliEngineKind::Firefox)));
        assert_eq!(cli.session.as_deref(), Some("from-cli"));
        assert_eq!(cli.allow_origins, ["https://a.test"]);
        assert_eq!(cli.timeout, Some(123));
        assert_eq!(cli.mask_untrusted, Some(true));
    }

    #[test]
    fn alternate_config_name_fills_supported_options() {
        let sandbox = TestSandbox::new("cli-config-options");
        let nested = sandbox.dir("work");
        std::fs::write(sandbox.file("farsite.toml"), "engine = \"webkit\"\nowner = \"file-owner\"\nproxy = \"http://proxy\"\nproxy_bypass = [\"localhost\"]\nallow_origin = [\"https://file.test\"]\nblock_origin = \"https://blocked.test\"\ntimeout = 70\nignore_https_errors = true\nmax_bytes = 500\nprofile_dir = \"profile\"\nmask_untrusted = true\n").unwrap();
        let mut cli = Cli::parse_from(["farsite", "--owner", "cli-owner", "--proxy-bypass", "cli.local", "--allow-origin", "https://cli.test", "map"]);
        apply_project_config_from_dir(&mut cli, nested).unwrap();
        assert!(matches!(cli.engine, Some(CliEngineKind::Webkit)));
        assert_eq!(cli.owner.as_deref(), Some("cli-owner"));
        assert_eq!(cli.proxy.as_deref(), Some("http://proxy"));
        assert_eq!(cli.proxy_bypass, ["cli.local"]);
        assert_eq!(cli.allow_origins, ["https://cli.test"]);
        assert_eq!(cli.block_origins, ["https://blocked.test"]);
        assert_eq!(cli.timeout, Some(70));
        assert_eq!(cli.ignore_https_errors, Some(true));
        assert_eq!(cli.mask_untrusted, Some(true));
        assert_eq!(cli.max_bytes, Some(500));
        assert_eq!(cli.profile_dir.as_deref(), Some("profile"));
    }

    #[test]
    fn strict_config_errors_report_line_and_unknown_key() {
        let unknown = parse_config("[farsite]\nengine = \"chrome\"\nengne = \"firefox\"")
            .err()
            .unwrap();
        assert_eq!(unknown, "line 3: unknown config key 'engne'");
        let invalid = parse_config("[farsite]\nengine = \"chrome\"\ntimeout = nope")
            .err()
            .unwrap();
        assert_eq!(invalid, "line 3: timeout must be an integer");
        let shared =
            parse_config("[other_section]\nengne = true\n[farsite]\nengine = \"webkit\"").unwrap();
        assert!(matches!(shared.engine, Some(CliEngineKind::Webkit)));
    }

    #[test]
    fn missing_config_file_error_is_returned() {
        let sandbox = TestSandbox::new("cli-config-missing");
        let path = sandbox.file("missing.toml");
        let mut cli = Cli::parse_from(["farsite", "map"]);
        let error = apply_config_file(&mut cli, &path).unwrap_err();
        assert!(error.starts_with("read config '"));
    }
}
