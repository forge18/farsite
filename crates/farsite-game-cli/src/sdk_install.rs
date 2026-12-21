//! Local, opt-in SDK installation. Does not contact the daemon or fetch dependencies.

use crate::project_detection::detect_project;
use crate::{CliError, CliOutcome};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

const DEFOLD_RELEASE_URL: &str = concat!(
    "https://github.com/forge18/farsite/releases/download/v",
    env!("CARGO_PKG_VERSION"),
    "/farsite-defold-",
    env!("CARGO_PKG_VERSION"),
    ".zip",
);

const LANGUAGES: &[(&str, &str)] = &[
    ("c", "c"),
    ("cpp", "cpp"),
    ("csharp", "csharp"),
    ("rust", "rust"),
    ("go", "go"),
    ("zig", "zig"),
    ("odin", "odin"),
    ("java", "java"),
    ("typescript", "ts"),
    ("python", "python"),
    ("ruby", "ruby"),
    ("lua", "lua"),
    ("gdscript", "gdscript"),
    ("haxe", "haxe"),
];

pub(super) fn run(
    path: Option<&Path>,
    language: Option<&str>,
    library_url: Option<&str>,
    json_output: bool,
) -> Result<CliOutcome, CliError> {
    let path = path
        .map_or_else(std::env::current_dir, |path| {
            Ok(farsite_core::normalize_os_path(&path.to_string_lossy()))
        })?
        .canonicalize()?;
    let detection = detect_project(&path);
    if detection.len() > 1 {
        return report(
            json_output,
            json!({"status":"ambiguous", "candidates":detection}),
            "Multiple engines match this path. Pass the intended project's manifest.\n".into(),
            1,
        );
    }
    let detection = detection.first();
    let tty = !json_output && io::stdin().is_terminal() && io::stdout().is_terminal();
    let language = language.or_else(|| detection.map(|d| d.recommended_sdk.as_str()));
    let fallback;
    let language = if let Some(language) = language {
        language
    } else {
        let options = LANGUAGES.iter().map(|(name, _)| *name).collect::<Vec<_>>();
        let message = format!(
            "No engine detected. Choose an SDK language: {}.\n",
            options.join(", ")
        );
        if !tty {
            return report(
                json_output,
                json!({"status":"choose_language", "languages":options}),
                format!("{message}Re-run with --language <LANGUAGE>.\n"),
                1,
            );
        }
        fallback = prompt(&format!("{message}Language (blank to cancel): "))?;
        if fallback.is_empty() {
            return report(
                false,
                Value::Null,
                "Cancelled. No files changed.\n".into(),
                0,
            );
        }
        &fallback
    };
    let (_, binding) = LANGUAGES
        .iter()
        .find(|(name, _)| *name == language)
        .ok_or_else(|| {
            CliError::Usage(format!(
                "unknown SDK language {language:?}; available: {}",
                LANGUAGES
                    .iter()
                    .map(|(name, _)| *name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
    match detection {
        Some(d) if d.engine == "defold" && language == "lua" => {
            install_defold(d, library_url, tty, json_output)
        }
        _ if library_url.is_some() => Err(CliError::Usage(
            "--library-url is only supported for a detected Defold project with the Lua SDK".into(),
        )),
        _ => {
            let guide = format!("https://github.com/forge18/farsite/tree/main/sdks/{binding}");
            report(
                json_output,
                json!({"status":"manual", "detection":detection, "language":language, "source":guide}),
                format!(
                    "{language} SDK: {guide}\nNo automatic install recipe for this project. No files changed.\n"
                ),
                0,
            )
        }
    }
}

fn install_defold(
    detection: &crate::project_detection::ProjectDetection,
    library_url: Option<&str>,
    tty: bool,
    json_output: bool,
) -> Result<CliOutcome, CliError> {
    let path = &detection.evidence;
    let display = farsite_core::format_display_path(path);
    let url = validate_url(library_url.unwrap_or(DEFOLD_RELEASE_URL))?;
    if !path.symlink_metadata()?.is_file() {
        return Err(CliError::Usage(
            "game.project must be a regular file, not a symlink".into(),
        ));
    }
    let original = fs::read_to_string(path)?;
    let Some(updated) = add_dependency(&original, &url)? else {
        return report(
            json_output,
            json!({"status":"already_installed", "detection":detection, "library_url":url}),
            format!("The Lua SDK dependency is already present in {display}. No files changed.\n"),
            0,
        );
    };
    let preview = format!(
        "Defold Lua SDK\n  File: {display}\n  Add project dependency: {url}\n  No script will be attached or activated.\n"
    );
    if !tty {
        return report(
            json_output,
            json!({"status":"preview", "detection":detection, "library_url":url, "activates_script":false}),
            format!("{preview}No files changed. Run in an interactive terminal to approve.\n"),
            0,
        );
    }
    print!("{preview}");
    if !approved(&mut io::stdin().lock(), &mut io::stdout().lock())? {
        return report(
            false,
            Value::Null,
            "Declined. No files changed.\n".into(),
            0,
        );
    }
    replace_manifest(path, &original, &updated)?;
    report(
        false,
        Value::Null,
        format!(
            "Added the Lua SDK dependency to {display}. Fetch Libraries in Defold. Attach and configure the example script separately if you want to enable it.\n"
        ),
        0,
    )
}

fn validate_url(raw: &str) -> Result<String, CliError> {
    let invalid = || {
        CliError::Usage("use an HTTPS library URL (or HTTP on loopback), without credentials, query, or fragment".into())
    };
    if raw
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == ',')
    {
        return Err(invalid());
    }
    let url = url::Url::parse(raw).map_err(|_| invalid())?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(domain)) => domain == "localhost",
        None => false,
    };
    if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url.into())
}

fn add_dependency(original: &str, url: &str) -> Result<Option<String>, CliError> {
    let mut in_project = false;
    let mut insert = None;
    let mut indexed = None;
    let mut plain = None;
    let mut offset = 0;
    let mut present = false;
    let invalid =
        || CliError::Usage("cannot safely extend ambiguous dependencies in game.project".into());
    for raw in original.split_inclusive('\n') {
        let line = raw.trim_start_matches('\u{feff}').trim();
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            in_project = section.trim() == "project";
            if in_project && insert.is_some() {
                return Err(invalid());
            }
        } else if in_project && let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            if key == "dependencies" {
                if plain.is_some() {
                    return Err(invalid());
                }
                plain = Some((offset + raw.trim_end().len(), value.trim().is_empty()));
                present |= value.split(',').any(|value| value.trim() == url);
            } else if let Some(index) = key.strip_prefix("dependencies#") {
                let index = index
                    .parse::<u32>()
                    .ok()
                    .and_then(|i| i.checked_add(1))
                    .ok_or_else(invalid)?;
                indexed = Some(indexed.unwrap_or(0).max(index));
                present |= value.trim() == url;
            }
        }
        offset += raw.len();
        if in_project {
            insert = Some(offset);
        }
    }
    if plain.is_some() && indexed.is_some() {
        return Err(invalid());
    }
    if present {
        return Ok(None);
    }
    let mut updated = original.to_owned();
    if let Some((offset, empty)) = plain {
        updated.insert_str(offset, &format!("{}{url}", if empty { " " } else { "," }));
    } else {
        let newline = if original.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let offset = insert.unwrap_or(original.len());
        let mut addition = String::new();
        if offset > 0 && !original[..offset].ends_with('\n') {
            addition.push_str(newline);
        }
        if insert.is_none() {
            addition.push_str(&format!("[project]{newline}"));
        }
        addition.push_str(&format!(
            "dependencies#{} = {url}{newline}",
            indexed.unwrap_or(0)
        ));
        updated.insert_str(offset, &addition);
    }
    Ok(Some(updated))
}

fn replace_manifest(path: &Path, original: &str, updated: &str) -> Result<(), CliError> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || fs::read_to_string(path)? != original {
        return Err(CliError::Usage(
            "game.project changed after the preview; run the command again".into(),
        ));
    }
    let temp: PathBuf = path.with_file_name(".game.project.farsite-install.tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| {
        file.write_all(updated.as_bytes())?;
        file.set_permissions(meta.permissions())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(CliError::Io)
}

fn approved(input: &mut impl BufRead, output: &mut impl io::Write) -> io::Result<bool> {
    Ok(read_answer(input, output, "Add this dependency? [y/N] ")?.eq_ignore_ascii_case("y"))
}

fn prompt(message: &str) -> io::Result<String> {
    read_answer(&mut io::stdin().lock(), &mut io::stdout().lock(), message)
}

fn read_answer(
    input: &mut impl BufRead,
    output: &mut impl io::Write,
    message: &str,
) -> io::Result<String> {
    write!(output, "{message}")?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}

fn report(
    json_output: bool,
    value: Value,
    text: String,
    exit_code: i32,
) -> Result<CliOutcome, CliError> {
    Ok(CliOutcome {
        output: if json_output {
            format!("{value}\n")
        } else {
            text
        },
        exit_code,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://example.com/releases/farsite-defold-1.0.0.zip";

    #[test]
    fn json_only_previews_a_detected_defold_install() -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = farsite_game_testkit::GameSandbox::new("sdk-preview");
        let manifest = sandbox.file("game.project");
        let text = "[project]\ntitle = Example\n";
        fs::write(&manifest, text)?;
        let version = env!("CARGO_PKG_VERSION");
        let expected = format!(
            "https://github.com/forge18/farsite/releases/download/v{version}/farsite-defold-{version}.zip"
        );
        for (override_url, expected_url) in [(None, expected.as_str()), (Some(URL), URL)] {
            let outcome = run(Some(&manifest), None, override_url, true)?;
            let report: Value = serde_json::from_str(&outcome.output)?;
            assert_eq!(report["status"], "preview");
            assert_eq!(report["detection"]["recommended_sdk"], "lua");
            assert_eq!(report["library_url"], expected_url);
        }
        assert_eq!(fs::read_to_string(manifest)?, text);
        let unknown = sandbox.file("other");
        fs::create_dir(&unknown)?;
        fs::write(unknown.join(".git"), "gitdir: elsewhere")?;
        let outcome = run(Some(&unknown), None, None, true)?;
        let report: Value = serde_json::from_str(&outcome.output)?;
        assert_eq!(report["status"], "choose_language");
        assert!(
            report["languages"]
                .as_array()
                .is_some_and(|list| list.contains(&json!("lua")))
        );
        let outcome = run(Some(&unknown), Some("lua"), None, true)?;
        assert_eq!(
            serde_json::from_str::<Value>(&outcome.output)?["status"],
            "manual"
        );
        Ok(())
    }

    #[test]
    fn dependency_edits_preserve_other_sections_and_existing_dependencies() -> Result<(), CliError>
    {
        let indexed = "[project]\r\ntitle = Game\r\ndependencies#4 = https://example.com/existing.zip\r\n[display]\r\nwidth = 900\r\n";
        let updated = add_dependency(indexed, URL)?
            .ok_or_else(|| CliError::Usage("expected an edit".into()))?;
        assert_eq!(
            updated,
            indexed.replace("[display]", &format!("dependencies#5 = {URL}\r\n[display]"))
        );
        assert!(add_dependency(&updated, URL)?.is_none());
        let plain = "[project]\ndependencies = https://example.com/existing.zip\n";
        assert_eq!(
            add_dependency(plain, URL)?,
            Some(format!("{},{}\n", plain.trim_end(), URL))
        );
        assert!(add_dependency("[project]\ndependencies=a\ndependencies#0=b\n", URL).is_err());
        Ok(())
    }

    #[test]
    fn permission_is_explicit_and_urls_cannot_inject_config() -> io::Result<()> {
        assert!(!approved(&mut &b"\n"[..], &mut Vec::new())?);
        assert!(!approved(&mut &b""[..], &mut Vec::new())?);
        assert!(approved(&mut &b"y\n"[..], &mut Vec::new())?);
        assert!(validate_url("https://example.com/a.zip\n[project]").is_err());
        assert!(validate_url("https://user:password@example.com/a.zip").is_err());
        assert!(validate_url("http://example.com/a.zip").is_err());
        assert!(validate_url("http://127.0.0.1:8000/a.zip").is_ok());
        Ok(())
    }
}
