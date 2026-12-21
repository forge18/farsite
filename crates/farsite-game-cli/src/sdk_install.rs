//! Local, opt-in SDK installation. Does not contact the daemon or fetch dependencies.

use crate::project_detection::{detect_project, resolve_input_path};
use crate::{CliError, CliOutcome};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
    ("luajit", "lua"),
    ("gdscript", "gdscript"),
    ("haxe", "haxe"),
];

fn normalize_language(raw: &str) -> Option<(&'static str, &'static str)> {
    let lower = raw.trim().to_ascii_lowercase();
    let canonical = match lower.as_str() {
        "c++" => "cpp",
        "c#" | "cs" => "csharp",
        "rs" => "rust",
        "golang" => "go",
        "ts" | "js" | "javascript" => "typescript",
        "py" => "python",
        "rb" => "ruby",
        "gd" => "gdscript",
        "hx" => "haxe",
        other => other,
    };
    LANGUAGES.iter().copied().find(|(name, _)| *name == canonical)
}

pub(super) fn run(
    path: Option<&Path>,
    language: Option<&str>,
    library_url: Option<&str>,
    json_output: bool,
) -> Result<CliOutcome, CliError> {
    let raw_path = path.map_or_else(std::env::current_dir, |path| {
        Ok(farsite_core::normalize_os_path(&path.to_string_lossy()))
    })?;
    let path = resolve_input_path(&raw_path)?;

    if path
        .symlink_metadata()?
        .file_type()
        .is_symlink()
        && path.file_name().and_then(|n| n.to_str()) == Some("game.project")
    {
        return Err(CliError::Usage(
            "game.project must be a regular file, not a symlink".into(),
        ));
    }
    if path.is_dir()
        && path
            .join("game.project")
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
    {
        return Err(CliError::Usage(
            "game.project must be a regular file, not a symlink".into(),
        ));
    }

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
    let (canonical_language, binding) = normalize_language(language).ok_or_else(|| {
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
        Some(d) if d.engine == "defold" && canonical_language == "lua" => {
            install_defold(d, library_url, tty, json_output)
        }
        _ if library_url.is_some() => Err(CliError::Usage(
            "--library-url is only supported for a detected Defold project with the Lua SDK".into(),
        )),
        _ => {
            let guide = format!("https://github.com/forge18/farsite/tree/main/sdks/{binding}");
            let native_note = match detection.map(|d| d.engine.as_str()) {
                Some("godot" | "unity" | "unreal") => {
                    "Note: this engine also works with zero-injection native inspection without an SDK.\n"
                }
                _ => "",
            };
            report(
                json_output,
                json!({"status":"manual", "detection":detection, "language":canonical_language, "source":guide}),
                format!(
                    "{canonical_language} SDK: {guide}\n{native_note}No automatic install recipe for this project. No files changed.\n"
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
    let (updated, replaced) = match add_dependency(&original, &url)? {
        DependencyEdit::AlreadyPresent => {
            return report(
                json_output,
                json!({"status":"already_installed", "detection":detection, "library_url":url}),
                format!(
                    "The Lua SDK dependency is already present in {display}. No files changed.\n"
                ),
                0,
            );
        }
        DependencyEdit::Added(updated) => (updated, None),
        DependencyEdit::Updated { updated, replaced } => (updated, Some(replaced)),
    };
    let action_line = match &replaced {
        Some(prev) => format!("Replace project dependency: {prev} -> {url}"),
        None => format!("Add project dependency: {url}"),
    };
    let preview = format!(
        "Defold Lua SDK\n  File: {display}\n  {action_line}\n  No script will be attached or activated.\n"
    );
    if !tty {
        let mut payload = json!({
            "status": "preview",
            "action": if replaced.is_some() { "update" } else { "add" },
            "detection": detection,
            "library_url": url,
            "activates_script": false,
        });
        if let Some(prev) = replaced {
            payload["previous_library_url"] = json!(prev);
        }
        return report(
            json_output,
            payload,
            format!("{preview}No files changed. Run in an interactive terminal to approve.\n"),
            0,
        );
    }
    print!("{preview}");
    let prompt_label = if replaced.is_some() {
        "Replace this dependency? [y/N] "
    } else {
        "Add this dependency? [y/N] "
    };
    if !approved_with(&mut io::stdin().lock(), &mut io::stdout().lock(), prompt_label)? {
        return report(
            false,
            Value::Null,
            "Declined. No files changed.\n".into(),
            0,
        );
    }
    replace_manifest(path, &original, &updated)?;
    let verb = if replaced.is_some() {
        "Updated"
    } else {
        "Added"
    };
    report(
        false,
        Value::Null,
        format!(
            "{verb} the Lua SDK dependency in {display}. Fetch Libraries in Defold. Attach and configure the example script separately if you want to enable it.\n"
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

#[derive(Debug, PartialEq, Eq)]
enum DependencyEdit {
    AlreadyPresent,
    Added(String),
    Updated { updated: String, replaced: String },
}

fn is_farsite_defold_dependency(entry: &str) -> bool {
    let Ok(parsed) = url::Url::parse(entry.trim()) else {
        return false;
    };
    parsed
        .path_segments()
        .and_then(|mut segs| segs.next_back())
        .is_some_and(|file| file.starts_with("farsite-defold-") && file.ends_with(".zip"))
}

fn split_line_ending(raw: &str) -> (&str, &str) {
    if let Some(body) = raw.strip_suffix("\r\n") {
        (body, "\r\n")
    } else if let Some(body) = raw.strip_suffix('\n') {
        (body, "\n")
    } else {
        (raw, "")
    }
}

fn add_dependency(original: &str, url: &str) -> Result<DependencyEdit, CliError> {
    let mut in_project = false;
    let mut insert = None;
    let mut indexed = None;
    let mut plain: Option<(usize, usize, String, Vec<String>)> = None;
    let mut existing_farsite_indexed: Option<(usize, usize, String, String, String)> = None;
    let mut farsite_matches = 0usize;
    let mut offset = 0;
    let mut present = false;
    let invalid =
        || CliError::Usage("cannot safely extend ambiguous dependencies in game.project".into());
    for raw in original.split_inclusive('\n') {
        let (body, ending) = split_line_ending(raw);
        let line = body.trim_start_matches('\u{feff}').trim();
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
                let items: Vec<String> = value
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(ToOwned::to_owned)
                    .collect();
                present |= items.iter().any(|item| item == url);
                farsite_matches += items
                    .iter()
                    .filter(|item| is_farsite_defold_dependency(item))
                    .count();
                plain = Some((offset, offset + raw.len(), ending.to_owned(), items));
            } else if let Some(index) = key.strip_prefix("dependencies#") {
                let index = index
                    .parse::<u32>()
                    .ok()
                    .and_then(|i| i.checked_add(1))
                    .ok_or_else(invalid)?;
                indexed = Some(indexed.unwrap_or(0).max(index));
                let trimmed = value.trim();
                present |= trimmed == url;
                if is_farsite_defold_dependency(trimmed) {
                    farsite_matches += 1;
                    existing_farsite_indexed = Some((
                        offset,
                        offset + raw.len(),
                        key.to_owned(),
                        trimmed.to_owned(),
                        ending.to_owned(),
                    ));
                }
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
        return Ok(DependencyEdit::AlreadyPresent);
    }
    if farsite_matches > 1 {
        return Err(invalid());
    }
    let mut updated = original.to_owned();
    if let Some((start, end, ending, mut items)) = plain {
        if let Some(slot) = items
            .iter_mut()
            .find(|item| is_farsite_defold_dependency(item))
        {
            let replaced = std::mem::replace(slot, url.to_owned());
            let line = format!("dependencies = {}{ending}", items.join(","));
            updated.replace_range(start..end, &line);
            return Ok(DependencyEdit::Updated { updated, replaced });
        }
        items.push(url.to_owned());
        let line = format!("dependencies = {}{ending}", items.join(","));
        updated.replace_range(start..end, &line);
        return Ok(DependencyEdit::Added(updated));
    }
    if let Some((start, end, key, replaced, ending)) = existing_farsite_indexed {
        let line = format!("{key} = {url}{ending}");
        updated.replace_range(start..end, &line);
        return Ok(DependencyEdit::Updated { updated, replaced });
    }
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
    Ok(DependencyEdit::Added(updated))
}

fn open_unique_temp(path: &Path) -> io::Result<(PathBuf, fs::File)> {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for attempt in 0..16u32 {
        let temp = path.with_file_name(format!(
            ".game.project.farsite-install.{pid}.{nanos}.{attempt}.tmp"
        ));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique temp file for game.project",
    ))
}

fn replace_manifest(path: &Path, original: &str, updated: &str) -> Result<(), CliError> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || fs::read_to_string(path)? != original {
        return Err(CliError::Usage(
            "game.project changed after the preview; run the command again".into(),
        ));
    }
    let (temp, mut file) = open_unique_temp(path)?;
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

fn approved_with(
    input: &mut impl BufRead,
    output: &mut impl io::Write,
    message: &str,
) -> io::Result<bool> {
    Ok(read_answer(input, output, message)?.eq_ignore_ascii_case("y"))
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
    const OLD_URL: &str = "https://example.com/releases/farsite-defold-0.9.0.zip";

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
                .is_some_and(|list| list.contains(&json!("lua")) && list.contains(&json!("luajit")))
        );
        let outcome = run(Some(&unknown), Some("Lua"), None, true)?;
        assert_eq!(
            serde_json::from_str::<Value>(&outcome.output)?["status"],
            "manual"
        );
        let outcome = run(Some(&unknown), Some("TS"), None, true)?;
        assert_eq!(
            serde_json::from_str::<Value>(&outcome.output)?["language"],
            "typescript"
        );
        Ok(())
    }

    #[test]
    fn dependency_edits_preserve_other_sections_and_upgrade_in_place() -> Result<(), CliError> {
        let indexed = "[project]\r\ntitle = Game\r\ndependencies#4 = https://example.com/existing.zip\r\n[display]\r\nwidth = 900\r\n";
        let DependencyEdit::Added(updated) = add_dependency(indexed, URL)? else {
            return Err(CliError::Usage("expected an add edit".into()));
        };
        assert_eq!(
            updated,
            indexed.replace("[display]", &format!("dependencies#5 = {URL}\r\n[display]"))
        );
        assert_eq!(add_dependency(&updated, URL)?, DependencyEdit::AlreadyPresent);

        // Upgrading an existing farsite-defold entry replaces in place rather than duplicating.
        let old_indexed = format!("[project]\ndependencies#0 = {OLD_URL}\n[display]\nwidth = 900\n");
        let DependencyEdit::Updated {
            updated: upgraded,
            replaced,
        } = add_dependency(&old_indexed, URL)?
        else {
            return Err(CliError::Usage("expected an in-place upgrade".into()));
        };
        assert_eq!(replaced, OLD_URL);
        assert_eq!(
            upgraded,
            format!("[project]\ndependencies#0 = {URL}\n[display]\nwidth = 900\n")
        );

        // Legacy `dependencies = ...` handles trailing commas and trailing spaces cleanly.
        let plain_comma = "[project]\ndependencies = https://example.com/existing.zip,\n";
        assert_eq!(
            add_dependency(plain_comma, URL)?,
            DependencyEdit::Added(format!(
                "[project]\ndependencies = https://example.com/existing.zip,{URL}\n"
            ))
        );
        let plain_empty = "[project]\ndependencies = \n";
        assert_eq!(
            add_dependency(plain_empty, URL)?,
            DependencyEdit::Added(format!("[project]\ndependencies = {URL}\n"))
        );
        assert!(add_dependency("[project]\ndependencies=a\ndependencies#0=b\n", URL).is_err());
        Ok(())
    }

    #[test]
    fn permission_is_explicit_and_urls_cannot_inject_config() -> io::Result<()> {
        assert!(!approved_with(&mut &b"\n"[..], &mut Vec::new(), "Add? ")?);
        assert!(!approved_with(&mut &b""[..], &mut Vec::new(), "Add? ")?);
        assert!(approved_with(&mut &b"y\n"[..], &mut Vec::new(), "Add? ")?);
        assert!(validate_url("https://example.com/a.zip\n[project]").is_err());
        assert!(validate_url("https://user:password@example.com/a.zip").is_err());
        assert!(validate_url("http://example.com/a.zip").is_err());
        assert!(validate_url("http://127.0.0.1:8000/a.zip").is_ok());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_manifest_when_passed_directly_or_via_directory()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = farsite_game_testkit::GameSandbox::new("sdk-symlink");
        let outside = sandbox.dir("outside");
        let project = sandbox.dir("project");
        fs::create_dir_all(&outside)?;
        fs::create_dir_all(&project)?;
        let real_manifest = outside.join("game.project");
        fs::write(&real_manifest, "[project]\ntitle = Outside\n")?;
        let linked = project.join("game.project");
        std::os::unix::fs::symlink(&real_manifest, &linked)?;

        assert!(run(Some(&linked), None, Some(URL), true).is_err());
        assert!(run(Some(&project), None, Some(URL), true).is_err());
        Ok(())
    }

    #[test]
    fn replace_manifest_succeeds_even_if_legacy_temp_file_exists()
    -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = farsite_game_testkit::GameSandbox::new("sdk-temp");
        let manifest = sandbox.file("game.project");
        let stale = sandbox.file(".game.project.farsite-install.tmp");
        fs::write(&manifest, "[project]\ntitle = Before\n")?;
        fs::write(&stale, "stale")?;

        replace_manifest(
            &manifest,
            "[project]\ntitle = Before\n",
            "[project]\ntitle = After\n",
        )?;
        assert_eq!(fs::read_to_string(&manifest)?, "[project]\ntitle = After\n");
        Ok(())
    }
}
