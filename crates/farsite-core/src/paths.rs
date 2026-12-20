//! Cross-OS path normalization and standard cache/home directory resolution.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

/// Return the current user's home directory across Unix (`HOME`) and Windows (`USERPROFILE`, `HOMEDRIVE`+`HOMEPATH`).
pub fn user_home_dir() -> Option<PathBuf> {
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return Some(PathBuf::from(home));
    }
    if let Ok(profile) = std::env::var("USERPROFILE")
        && !profile.trim().is_empty()
    {
        return Some(PathBuf::from(profile));
    }
    if let (Ok(drive), Ok(path)) = (std::env::var("HOMEDRIVE"), std::env::var("HOMEPATH"))
        && !drive.trim().is_empty()
    {
        return Some(PathBuf::from(format!("{drive}{path}")));
    }
    None
}

/// Return the OS-appropriate cache root for a named application:
/// - Windows: `%LOCALAPPDATA%\<app_name>` (fallback `%USERPROFILE%\.cache\<app_name>`)
/// - Unix/macOS: `$XDG_CACHE_HOME/<app_name>` or `$HOME/.cache/<app_name>`
/// - Final fallback: `<temp_dir>/<app_name>-cache`
pub fn app_cache_dir(app_name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            return PathBuf::from(local).join(app_name);
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
            && !xdg.trim().is_empty()
        {
            return PathBuf::from(xdg).join(app_name);
        }
    }
    if let Some(home) = user_home_dir() {
        return home.join(".cache").join(app_name);
    }
    std::env::temp_dir().join(format!("{app_name}-cache"))
}

/// Return the OS-appropriate cache root for `farsite`.
pub fn farsite_cache_dir() -> PathBuf {
    app_cache_dir("farsite")
}

/// Normalize a user-supplied path string for the current OS:
/// - Expands leading `~` / `~/` / `~\` to the user's home directory.
/// - Converts `/` and `\` separators to the host OS `MAIN_SEPARATOR` while preserving Windows
///   UNC prefixes (`\\server\share`) and drive letters (`C:\...`).
/// - Lexically collapses redundant `.` and `..` components without requiring the path to exist.
pub fn normalize_os_path(raw: &str) -> PathBuf {
    normalize_path_with_sep(raw, MAIN_SEPARATOR, user_home_dir().as_deref())
}

/// Pure testable normalization core parameterized by separator and optional home dir.
pub fn normalize_path_with_sep(raw: &str, sep: char, home: Option<&Path>) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PathBuf::new();
    }

    // Strip Windows verbatim prefix `\\?\` when normalizing
    let stripped = trimmed
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| trimmed.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or_else(|| trimmed.to_string());

    // Expand leading `~`, `~/...`, or `~\...`
    let expanded = if stripped == "~" {
        home.map(|h| h.to_string_lossy().into_owned())
            .unwrap_or(stripped)
    } else if let Some(rest) = stripped
        .strip_prefix("~/")
        .or_else(|| stripped.strip_prefix(r"~\"))
    {
        if let Some(h) = home {
            format!(
                "{}{sep}{rest}",
                h.to_string_lossy().trim_end_matches(['/', '\\'])
            )
        } else {
            stripped
        }
    } else {
        stripped
    };

    // Preserve UNC double-leading backslash on Windows
    let is_unc = sep == '\\' && (expanded.starts_with(r"\\") || expanded.starts_with("//"));
    let body = if is_unc {
        expanded.trim_start_matches(['/', '\\'])
    } else {
        expanded.as_str()
    };

    let mut converted = String::with_capacity(expanded.len());
    if is_unc {
        converted.push_str(r"\\");
    }
    let mut prev_was_sep = false;
    for ch in body.chars() {
        if ch == '/' || ch == '\\' {
            if !prev_was_sep {
                converted.push(sep);
                prev_was_sep = true;
            }
        } else {
            converted.push(ch);
            prev_was_sep = false;
        }
    }

    // Collapse `.` and safe `..` lexically for any target separator (not just host MAIN_SEPARATOR)
    let (prefix, rooted, remaining) = split_normalized_prefix(&converted, sep, is_unc);
    let mut parts: Vec<&str> = Vec::new();
    for seg in remaining.split(sep) {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(&last) = parts.last() {
                    if last != ".." {
                        parts.pop();
                    } else if !rooted {
                        parts.push("..");
                    }
                } else if !rooted {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }

    let mut out = prefix;
    if !parts.is_empty() {
        if !out.is_empty() && !out.ends_with(sep) && !(out.len() == 2 && out.ends_with(':')) {
            out.push(sep);
        }
        out.push_str(&parts.join(&sep.to_string()));
    }
    if out.is_empty() {
        PathBuf::from(converted)
    } else {
        PathBuf::from(out)
    }
}

fn split_normalized_prefix(converted: &str, sep: char, is_unc: bool) -> (String, bool, &str) {
    if is_unc {
        let after_slashes = &converted[2..];
        let mut iter = after_slashes.splitn(3, sep);
        let server = iter.next().unwrap_or("");
        let share = iter.next();
        let rest = iter.next().unwrap_or("");
        let prefix = match share {
            Some(sh) if !sh.is_empty() => format!(r"\\{server}\{sh}"),
            _ => format!(r"\\{server}"),
        };
        return (prefix, true, rest);
    }
    let bytes = converted.as_bytes();
    if sep == '\\' && bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        if bytes.get(2) == Some(&b'\\') {
            return (converted[..3].to_string(), true, &converted[3..]);
        }
        return (converted[..2].to_string(), false, &converted[2..]);
    }
    if let Some(rest) = converted.strip_prefix(sep) {
        return (sep.to_string(), true, rest);
    }
    (String::new(), false, converted)
}

/// Format a path cleanly for CLI/JSON output (stripping Windows `\\?\` verbatim prefix if present).
pub fn format_display_path(path: &Path) -> String {
    let s = path.display().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_separators_home_and_dots_for_unix_and_windows() {
        let unix_home = Path::new("/Users/tester");
        let p_unix = normalize_path_with_sep("~/out\\shots//a/../b.png", '/', Some(unix_home));
        assert_eq!(p_unix.to_string_lossy(), "/Users/tester/out/shots/b.png");

        let win_home = Path::new(r"C:\Users\tester");
        let p_win = normalize_path_with_sep("~/out/shots/a.png", '\\', Some(win_home));
        assert_eq!(p_win.to_string_lossy(), r"C:\Users\tester\out\shots\a.png");

        let unc = normalize_path_with_sep(r"\\server/share\dir/file.wav", '\\', None);
        assert_eq!(unc.to_string_lossy(), r"\\server\share\dir\file.wav");

        let verbatim = format_display_path(Path::new(r"\\?\C:\Users\tester\shot.png"));
        assert_eq!(verbatim, r"C:\Users\tester\shot.png");
    }

    #[test]
    fn collapses_parent_dirs_across_drive_unc_and_cross_os_separators() {
        let win_home = Path::new(r"C:\Users\tester");
        let p_drive = normalize_path_with_sep("~/a/b/.././c.png", '\\', Some(win_home));
        assert_eq!(p_drive.to_string_lossy(), r"C:\Users\tester\a\c.png");

        let p_root_clamp = normalize_path_with_sep(r"C:\..\..\escape.txt", '\\', None);
        assert_eq!(p_root_clamp.to_string_lossy(), r"C:\escape.txt");

        let p_unc = normalize_path_with_sep(r"\\srv/share\dir\..\file.wav", '\\', None);
        assert_eq!(p_unc.to_string_lossy(), r"\\srv\share\file.wav");

        let p_rel = normalize_path_with_sep("../a/../b.txt", '/', None);
        assert_eq!(p_rel.to_string_lossy(), "../b.txt");
    }
}
