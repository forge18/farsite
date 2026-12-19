//! Cross-OS path normalization and standard cache/home directory resolution.

use std::path::{Component, MAIN_SEPARATOR, Path, PathBuf};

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

/// Return the OS-appropriate cache root for farsite:
/// - Windows: `%LOCALAPPDATA%\farsite` (fallback `%USERPROFILE%\.cache\farsite`)
/// - Unix/macOS: `$XDG_CACHE_HOME/farsite` or `$HOME/.cache/farsite`
/// - Final fallback: `<temp_dir>/farsite-cache`
pub fn farsite_cache_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            return PathBuf::from(local).join("farsite");
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
            && !xdg.trim().is_empty()
        {
            return PathBuf::from(xdg).join("farsite");
        }
    }
    if let Some(home) = user_home_dir() {
        return home.join(".cache").join("farsite");
    }
    std::env::temp_dir().join("farsite-cache")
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
            format!("{}{sep}{rest}", h.to_string_lossy().trim_end_matches(['/', '\\']))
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

    // Collapse `.` and safe `..` lexically
    if sep == MAIN_SEPARATOR {
        let mut out = PathBuf::new();
        for comp in Path::new(&converted).components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                        out.pop();
                    } else if !matches!(
                        out.components().next_back(),
                        Some(Component::RootDir | Component::Prefix(_))
                    ) {
                        out.push(comp.as_os_str());
                    }
                }
                other => out.push(other.as_os_str()),
            }
        }
        if out.as_os_str().is_empty() {
            PathBuf::from(converted)
        } else {
            out
        }
    } else {
        PathBuf::from(converted)
    }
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
}
