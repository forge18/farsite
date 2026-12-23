//! Structured stdout/stderr log parsers for SDL3, Raylib (all bindings), and MonoGame.

use farsite_game_proto::{GameFrameworkKind, LogLevel};
use farsite_game_runtime::RuntimeProcessInfo;
use serde::Serialize;

/// Framework and language-runtime metadata passively extracted from stdout/stderr and
/// [`farsite_game_runtime`] inspectors.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FrameworkMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport: Option<(u32, u32)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renderer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeProcessInfo>,
}

impl FrameworkMetadata {
    pub fn is_empty(&self) -> bool {
        self.framework_version.is_none()
            && self.viewport.is_none()
            && self.renderer.is_none()
            && self.audio_device.is_none()
            && self.runtime.is_none()
    }
}

/// Parse one stdout/stderr line for `framework`, returning `(LogLevel, source, cleaned_message)`
/// and opportunistically populating `meta`.
pub fn parse_framework_line(
    framework: GameFrameworkKind,
    is_stderr: bool,
    raw_line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let line = raw_line.trim_end_matches(&['\r', '\n'][..]);
    match framework {
        GameFrameworkKind::Raylib => parse_raylib_line(is_stderr, line, meta),
        GameFrameworkKind::Sdl3 => parse_sdl3_line(is_stderr, line, meta),
        GameFrameworkKind::MonoGame => parse_monogame_line(is_stderr, line, meta),
        GameFrameworkKind::LibGdx => parse_libgdx_line(is_stderr, line, meta),
        GameFrameworkKind::Love => parse_love_line(is_stderr, line, meta),
        GameFrameworkKind::Bevy => parse_bevy_line(is_stderr, line, meta),
        GameFrameworkKind::Phaser => parse_phaser_line(is_stderr, line, meta),
        GameFrameworkKind::Sfml => parse_sfml_line(is_stderr, line, meta),
        GameFrameworkKind::Fna => parse_fna_line(is_stderr, line, meta),
        GameFrameworkKind::Pygame => parse_pygame_line(is_stderr, line, meta),
        GameFrameworkKind::Cocos2dx => parse_cocos2dx_line(is_stderr, line, meta),
        GameFrameworkKind::RenPy => parse_renpy_line(is_stderr, line, meta),
    }
}

fn parse_raylib_line(
    is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    let (level, body) = if let Some(rest) = trimmed.strip_prefix("INFO:") {
        (LogLevel::Info, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("WARNING:") {
        (LogLevel::Warn, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("ERROR:") {
        (LogLevel::Error, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("FATAL:") {
        (LogLevel::Error, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("DEBUG:") {
        (LogLevel::Debug, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("TRACE:") {
        (LogLevel::Trace, rest.trim())
    } else {
        let lvl = if is_stderr {
            LogLevel::Warn
        } else {
            LogLevel::Info
        };
        (lvl, trimmed)
    };

    if let Some(ver) = body.strip_prefix("Initializing raylib ") {
        let v = ver.split_whitespace().next().unwrap_or(ver).trim();
        if !v.is_empty() {
            meta.framework_version = Some(v.to_string());
        }
    } else if let Some(dims) = body
        .strip_prefix("> Screen size:")
        .or_else(|| body.strip_prefix("> Render size:"))
        && let Some((w, h)) = parse_dims_wxh(dims)
    {
        meta.viewport = Some((w, h));
    } else if let Some(rend) = body.strip_prefix("> Renderer:") {
        let r = rend.trim();
        if !r.is_empty() {
            meta.renderer = Some(r.to_string());
        }
    } else if body.starts_with("AUDIO: Device initialized") {
        meta.audio_device = Some(body.to_string());
    }

    (level, "raylib", body.to_string())
}

fn parse_sdl3_line(
    _is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    let (level, body) = if let Some(rest) = trimmed.strip_prefix("CRITICAL:") {
        (LogLevel::Error, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("ERROR:") {
        (LogLevel::Error, rest.trim())
    } else if let Some(rest) = trimmed
        .strip_prefix("WARN:")
        .or_else(|| trimmed.strip_prefix("WARNING:"))
    {
        (LogLevel::Warn, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("INFO:") {
        (LogLevel::Info, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("DEBUG:") {
        (LogLevel::Debug, rest.trim())
    } else if let Some(rest) = trimmed
        .strip_prefix("VERBOSE:")
        .or_else(|| trimmed.strip_prefix("TRACE:"))
    {
        (LogLevel::Trace, rest.trim())
    } else {
        (LogLevel::Info, trimmed)
    };

    if let Some(idx) = body.find("Created renderer:") {
        let r = body[idx + "Created renderer:".len()..].trim();
        if !r.is_empty() {
            meta.renderer = Some(r.to_string());
        }
    } else if let Some(idx) = body.find("SDL-release-")
        && meta.framework_version.is_none()
    {
        let rest = &body[idx + "SDL-release-".len()..];
        let tok = rest.split(['-', ' ', ',']).next().unwrap_or("");
        if tok.starts_with("3.") {
            meta.framework_version = Some(tok.to_string());
        }
    } else if let Some(idx) = body.find("SDL ")
        && meta.framework_version.is_none()
    {
        let rest = &body[idx + 4..];
        let tok = rest.split_whitespace().next().unwrap_or("");
        if tok.starts_with("3.") {
            meta.framework_version = Some(tok.trim_end_matches(&[',', ')'][..]).to_string());
        }
    }

    (level, "sdl3", body.to_string())
}

fn parse_monogame_line(
    is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    if trimmed.starts_with("Unhandled exception")
        || trimmed.contains("Exception:")
        || trimmed.starts_with("Fatal error.")
    {
        return (LogLevel::Error, "monogame", trimmed.to_string());
    }
    if trimmed.starts_with("at ") && line.starts_with("   at ") {
        return (LogLevel::Error, "monogame", trimmed.to_string());
    }
    // MonoGame DesktopGL uses SDL under the hood; parse SDL log lines cleanly too.
    let (lvl, _, body) = parse_sdl3_line(is_stderr, line, meta);
    let level = if is_stderr && lvl == LogLevel::Info && trimmed.to_ascii_lowercase().contains("error")
    {
        LogLevel::Error
    } else {
        lvl
    };
    (level, "monogame", body)
}

fn parse_libgdx_line(
    is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    if trimmed.starts_with("Exception in thread ")
        || trimmed.contains("GdxRuntimeException")
        || trimmed.starts_with("Caused by:")
        || (trimmed.starts_with("at ") && (line.starts_with('\t') || line.starts_with("    at ")))
    {
        return (LogLevel::Error, "libgdx", trimmed.to_string());
    }
    let (level, body) = if let Some(rest) = trimmed.strip_prefix("[ERROR]") {
        (LogLevel::Error, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("[WARN]") {
        (LogLevel::Warn, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("[DEBUG]") {
        (LogLevel::Debug, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("[INFO]") {
        (LogLevel::Info, rest.trim())
    } else if is_stderr {
        (LogLevel::Warn, trimmed)
    } else {
        (LogLevel::Info, trimmed)
    };
    if let Some(idx) = body.find("GL_RENDERER:") {
        let r = body[idx + "GL_RENDERER:".len()..].trim();
        if !r.is_empty() {
            meta.renderer = Some(r.to_string());
        }
    } else if let Some(idx) = body.find("libGDX ")
        && meta.framework_version.is_none()
    {
        let tok = body[idx + "libGDX ".len()..]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches(&[',', ')'][..]);
        if !tok.is_empty() {
            meta.framework_version = Some(tok.to_string());
        }
    }
    (level, "libgdx", body.to_string())
}

fn parse_love_line(
    is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    if trimmed.starts_with("Error:")
        || trimmed.starts_with("stack traceback:")
        || trimmed.starts_with("[C]: in ")
        || trimmed.starts_with("[love ")
        || trimmed.contains(".lua:")
            && (is_stderr || trimmed.contains("attempt to ") || trimmed.contains("bad argument"))
    {
        return (LogLevel::Error, "love", trimmed.to_string());
    }
    if let Some(idx) = trimmed.find("LOVE ")
        && meta.framework_version.is_none()
    {
        let tok = trimmed[idx + 5..]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches(&[',', ')'][..]);
        if !tok.is_empty() {
            meta.framework_version = Some(tok.to_string());
        }
    }
    let (lvl, _, body) = parse_sdl3_line(is_stderr, line, meta);
    let level = if is_stderr && lvl == LogLevel::Info {
        LogLevel::Warn
    } else {
        lvl
    };
    (level, "love", body)
}

fn parse_bevy_line(
    is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    let level = if trimmed.contains(" ERROR ") || trimmed.starts_with("ERROR ") || trimmed.starts_with("thread '") {
        LogLevel::Error
    } else if trimmed.contains(" WARN ") || trimmed.starts_with("WARN ") {
        LogLevel::Warn
    } else if trimmed.contains(" DEBUG ") || trimmed.starts_with("DEBUG ") {
        LogLevel::Debug
    } else if trimmed.contains(" TRACE ") || trimmed.starts_with("TRACE ") {
        LogLevel::Trace
    } else if is_stderr {
        LogLevel::Warn
    } else {
        LogLevel::Info
    };
    if let Some(idx) = trimmed.find("AdapterInfo { name: \"") {
        let rest = &trimmed[idx + "AdapterInfo { name: \"".len()..];
        if let Some(end) = rest.find('"')
            && end > 0
        {
            meta.renderer = Some(rest[..end].to_string());
        }
    }
    (level, "bevy", trimmed.to_string())
}

fn parse_phaser_line(
    is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    if let Some(idx) = trimmed.find("Phaser v")
        && meta.framework_version.is_none()
    {
        let tok = trimmed[idx + "Phaser v".len()..]
            .split_whitespace()
            .next()
            .unwrap_or("");
        if !tok.is_empty() {
            meta.framework_version = Some(tok.to_string());
        }
    }
    let level = if is_stderr || trimmed.starts_with("Uncaught ") || trimmed.contains("Error:") {
        LogLevel::Error
    } else {
        LogLevel::Info
    };
    (level, "phaser", trimmed.to_string())
}

fn parse_sfml_line(
    is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    if let Some(idx) = trimmed.find("SFML ")
        && meta.framework_version.is_none()
    {
        let tok = trimmed[idx + 5..].split_whitespace().next().unwrap_or("");
        if tok.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            meta.framework_version = Some(tok.trim_end_matches(&[',', ')'][..]).to_string());
        }
    }
    if let Some(idx) = trimmed.find("OpenGL ")
        && meta.renderer.is_none()
    {
        meta.renderer = Some(trimmed[idx..].to_string());
    }
    let level = if trimmed.starts_with("Failed to ")
        || trimmed.starts_with("An internal OpenGL call failed")
        || trimmed.starts_with("An internal OpenAL call failed")
        || trimmed.contains("ERROR:")
    {
        LogLevel::Error
    } else if is_stderr {
        LogLevel::Warn
    } else {
        LogLevel::Info
    };
    (level, "sfml", trimmed.to_string())
}

fn parse_fna_line(
    is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    if let Some(idx) = trimmed.find("FNA3D Driver:") {
        let drv = trimmed[idx + "FNA3D Driver:".len()..].trim();
        if !drv.is_empty() {
            meta.renderer = Some(drv.to_string());
        }
    }
    if let Some(idx) = trimmed.find("FNA ")
        && meta.framework_version.is_none()
    {
        let tok = trimmed[idx + 4..].split_whitespace().next().unwrap_or("");
        if tok.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            meta.framework_version = Some(tok.trim_end_matches(&[',', ')'][..]).to_string());
        }
    }
    let (lvl, _, body) = parse_monogame_line(is_stderr, line, meta);
    (lvl, "fna", body)
}

fn parse_pygame_line(
    is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    if meta.framework_version.is_none()
        && let Some(rest) = trimmed
            .find("pygame-ce ")
            .map(|i| &trimmed[i + 10..])
            .or_else(|| trimmed.find("pygame ").map(|i| &trimmed[i + 7..]))
    {
        let tok = rest.split_whitespace().next().unwrap_or("");
        if tok.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            meta.framework_version = Some(tok.trim_end_matches(&[',', ')'][..]).to_string());
        }
    }
    let level = if trimmed.starts_with("Traceback (most recent call last):")
        || trimmed.starts_with("pygame.error:")
        || trimmed.starts_with("Fatal Python error:")
        || (is_stderr && (trimmed.contains("Error:") || trimmed.contains("Exception:")))
    {
        LogLevel::Error
    } else if is_stderr {
        LogLevel::Warn
    } else {
        LogLevel::Info
    };
    (level, "pygame", trimmed.to_string())
}

fn parse_cocos2dx_line(
    is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    if meta.framework_version.is_none()
        && let Some(rest) = trimmed
            .find("cocos2d-x-")
            .map(|i| &trimmed[i + "cocos2d-x-".len()..])
            .or_else(|| trimmed.find("axmol-").map(|i| &trimmed[i + "axmol-".len()..]))
    {
        let tok = rest.split_whitespace().next().unwrap_or("");
        if !tok.is_empty() {
            meta.framework_version = Some(tok.trim_end_matches(&[',', ')'][..]).to_string());
        }
    }
    if let Some(idx) = trimmed.find("gl.renderer:") {
        let r = trimmed[idx + "gl.renderer:".len()..].trim();
        if !r.is_empty() {
            meta.renderer = Some(r.to_string());
        }
    }
    let level = if trimmed.contains("Assert failed:")
        || trimmed.starts_with("ERROR:")
        || trimmed.contains("OpenGL error ")
    {
        LogLevel::Error
    } else if is_stderr || trimmed.starts_with("WARN:") {
        LogLevel::Warn
    } else {
        LogLevel::Info
    };
    (level, "cocos2dx", trimmed.to_string())
}

fn parse_renpy_line(
    is_stderr: bool,
    line: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = line.trim();
    if let Some(idx) = trimmed.find("Ren'Py ")
        && meta.framework_version.is_none()
    {
        let tok = trimmed[idx + "Ren'Py ".len()..].split_whitespace().next().unwrap_or("");
        if tok.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            meta.framework_version = Some(tok.trim_end_matches(&[',', ')'][..]).to_string());
        }
    }
    let level = if trimmed.starts_with("Traceback (most recent call last):")
        || trimmed.starts_with("An uncaught exception occurred")
        || trimmed.contains(".rpy\", line ")
        || (is_stderr && (trimmed.contains("Error:") || trimmed.contains("Exception:")))
    {
        LogLevel::Error
    } else if is_stderr {
        LogLevel::Warn
    } else {
        LogLevel::Info
    };
    (level, "renpy", trimmed.to_string())
}

fn parse_dims_wxh(s: &str) -> Option<(u32, u32)> {
    let (lhs, rhs) = s.split_once('x').or_else(|| s.split_once('X'))?;
    let w = lhs.trim().parse::<u32>().ok()?;
    let h = rhs.split_whitespace().next()?.parse::<u32>().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

/// Parse one GameMaker runner stdout/stderr line into `(LogLevel, source, message)`.
pub fn parse_gamemaker_line(
    is_stderr: bool,
    raw: &str,
    meta: &mut FrameworkMetadata,
) -> (LogLevel, &'static str, String) {
    let trimmed = raw.trim();
    if meta.framework_version.is_none()
        && let Some(idx) = trimmed.find("GameMaker v")
    {
        let tok = trimmed[idx + "GameMaker v".len()..]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_end_matches(&['*', ',', ')'][..]);
        if !tok.is_empty() {
            meta.framework_version = Some(tok.to_string());
        }
    }
    if meta.renderer.is_none()
        && let Some(idx) = trimmed.find("OpenGL: version string ")
    {
        let r = trimmed[idx + "OpenGL: version string ".len()..].trim();
        if !r.is_empty() {
            meta.renderer = Some(r.to_string());
        }
    }
    if meta.viewport.is_none()
        && let Some(wi) = trimmed.find("window width = ")
        && let Some(hi) = trimmed.find("window height = ")
    {
        let w = trimmed[wi + "window width = ".len()..]
            .split(&[',', ' '][..])
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .map(|v| v.round() as u32);
        let h = trimmed[hi + "window height = ".len()..]
            .split(&[',', ' '][..])
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .map(|v| v.round() as u32);
        if let (Some(w), Some(h)) = (w, h)
            && w > 0
            && h > 0
        {
            meta.viewport = Some((w, h));
        }
    }
    let level = if trimmed.starts_with("FATAL ERROR")
        || trimmed.starts_with("ERROR in")
        || trimmed.starts_with("at gml_")
        || trimmed.contains("Attempting to read from outside")
        || (trimmed.contains("Variable ") && trimmed.contains(" not set before reading"))
    {
        LogLevel::Error
    } else if is_stderr || trimmed.starts_with("WARN") || trimmed.starts_with("WARNING") {
        LogLevel::Warn
    } else {
        LogLevel::Info
    };
    (level, "gamemaker", trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_raylib_tracelog_metadata_and_levels() {
        let mut meta = FrameworkMetadata::default();
        let (l1, s1, m1) =
            parse_framework_line(GameFrameworkKind::Raylib, false, "INFO: Initializing raylib 5.5", &mut meta);
        assert_eq!((l1, s1, m1.as_str()), (LogLevel::Info, "raylib", "Initializing raylib 5.5"));
        assert_eq!(meta.framework_version.as_deref(), Some("5.5"));

        parse_framework_line(
            GameFrameworkKind::Raylib,
            false,
            "INFO:     > Screen size:  1280 x 720",
            &mut meta,
        );
        assert_eq!(meta.viewport, Some((1280, 720)));

        parse_framework_line(
            GameFrameworkKind::Raylib,
            false,
            "INFO:     > Renderer: Apple M3 Max",
            &mut meta,
        );
        assert_eq!(meta.renderer.as_deref(), Some("Apple M3 Max"));

        let (lw, _, mw) = parse_framework_line(
            GameFrameworkKind::Raylib,
            false,
            "WARNING: FILEIO: [missing.png] Failed to open file",
            &mut meta,
        );
        assert_eq!(lw, LogLevel::Warn);
        assert!(mw.contains("missing.png"));
    }

    #[test]
    fn parses_sdl3_and_monogame_logs() {
        let mut meta = FrameworkMetadata::default();
        let (lvl, src, msg) = parse_framework_line(
            GameFrameworkKind::Sdl3,
            true,
            "INFO: Created renderer: metal",
            &mut meta,
        );
        assert_eq!((lvl, src), (LogLevel::Info, "sdl3"));
        assert_eq!(msg, "Created renderer: metal");
        assert_eq!(meta.renderer.as_deref(), Some("metal"));

        let mut mg_meta = FrameworkMetadata::default();
        let (elvl, esrc, _) = parse_framework_line(
            GameFrameworkKind::MonoGame,
            true,
            "Unhandled exception. System.InvalidOperationException: No graphics device",
            &mut mg_meta,
        );
        assert_eq!((elvl, esrc), (LogLevel::Error, "monogame"));
    }

    #[test]
    fn covers_raylib_levels_render_size_and_audio_device() {
        let mut rl = FrameworkMetadata::default();
        assert!(rl.is_empty());
        for (stderr, line, expected) in [
            (false, "FATAL: crash", LogLevel::Error),
            (false, "ERROR: bad tex", LogLevel::Error),
            (false, "DEBUG: dbg", LogLevel::Debug),
            (false, "TRACE: trc", LogLevel::Trace),
            (true, "plain stderr", LogLevel::Warn),
        ] {
            assert_eq!(parse_framework_line(GameFrameworkKind::Raylib, stderr, line, &mut rl).0, expected);
        }
        parse_framework_line(GameFrameworkKind::Raylib, false, "INFO: > Render size: 1920 X 1080", &mut rl);
        parse_framework_line(GameFrameworkKind::Raylib, false, "INFO: AUDIO: Device initialized ok", &mut rl);
        assert_eq!(rl.viewport, Some((1920, 1080)));
        assert_eq!(rl.audio_device.as_deref(), Some("AUDIO: Device initialized ok"));
        assert!(!rl.is_empty());
    }

    #[test]
    fn covers_sdl3_levels_and_non_overwriting_version_extraction() {
        let mut sdl = FrameworkMetadata::default();
        for (line, expected) in [
            ("CRITICAL: gpu lost", LogLevel::Error),
            ("WARN: low mem", LogLevel::Warn),
            ("DEBUG: init", LogLevel::Debug),
            ("VERBOSE: details", LogLevel::Trace),
        ] {
            assert_eq!(parse_framework_line(GameFrameworkKind::Sdl3, false, line, &mut sdl).0, expected);
        }
        parse_framework_line(GameFrameworkKind::Sdl3, false, "INFO: Initialized SDL 3.2.4, driver=vulkan", &mut sdl);
        parse_framework_line(GameFrameworkKind::Sdl3, false, "INFO: SDL 3.9.9 ignored", &mut sdl);
        assert_eq!(sdl.framework_version.as_deref(), Some("3.2.4"));
    }

    #[test]
    fn covers_monogame_stack_traces_fatal_errors_and_sdl_renderer() {
        let mut mg = FrameworkMetadata::default();
        for line in [
            "   at MyGame.Game1.Initialize()",
            "Fatal error. Internal CLR error.",
            "shader compile error on line 4",
        ] {
            assert_eq!(parse_framework_line(GameFrameworkKind::MonoGame, true, line, &mut mg).0, LogLevel::Error);
        }
        parse_framework_line(GameFrameworkKind::MonoGame, false, "INFO: Created renderer: opengl", &mut mg);
        assert_eq!(mg.renderer.as_deref(), Some("opengl"));
    }

    #[test]
    fn covers_libgdx_and_love_log_and_traceback_parsing() {
        let mut gdx = FrameworkMetadata::default();
        parse_framework_line(GameFrameworkKind::LibGdx, false, "[INFO] libGDX 1.13.0 initialized", &mut gdx);
        parse_framework_line(GameFrameworkKind::LibGdx, false, "[INFO] GL_RENDERER: Apple M3 Max", &mut gdx);
        assert_eq!(gdx.framework_version.as_deref(), Some("1.13.0"));
        assert_eq!(gdx.renderer.as_deref(), Some("Apple M3 Max"));
        assert_eq!(
            parse_framework_line(GameFrameworkKind::LibGdx, true, "Exception in thread \"main\" com.badlogic.gdx.utils.GdxRuntimeException: boom", &mut gdx).0,
            LogLevel::Error
        );
        assert_eq!(
            parse_framework_line(GameFrameworkKind::LibGdx, true, "\tat com.game.Main.render(Main.java:42)", &mut gdx).0,
            LogLevel::Error
        );

        let mut love = FrameworkMetadata::default();
        parse_framework_line(GameFrameworkKind::Love, false, "LOVE 11.5 (Mysterious Mysteries)", &mut love);
        assert_eq!(love.framework_version.as_deref(), Some("11.5"));
        assert_eq!(
            parse_framework_line(GameFrameworkKind::Love, true, "Error: main.lua:12: attempt to index global 'player' (a nil value)", &mut love).0,
            LogLevel::Error
        );
        assert_eq!(
            parse_framework_line(GameFrameworkKind::Love, true, "stack traceback:", &mut love).0,
            LogLevel::Error
        );
    }

    #[test]
    fn covers_bevy_tracing_and_phaser_banner_parsing() {
        let mut bevy = FrameworkMetadata::default();
        parse_framework_line(
            GameFrameworkKind::Bevy,
            false,
            "2026-12-22T16:00:00Z  INFO bevy_render::renderer: AdapterInfo { name: \"Apple M3\", backend: Metal }",
            &mut bevy,
        );
        assert_eq!(bevy.renderer.as_deref(), Some("Apple M3"));
        assert_eq!(
            parse_framework_line(GameFrameworkKind::Bevy, false, "2026-12-22T16:00:00Z  WARN bevy_ecs: slow frame", &mut bevy).0,
            LogLevel::Warn
        );

        let mut ph = FrameworkMetadata::default();
        parse_framework_line(GameFrameworkKind::Phaser, false, "Phaser v3.87.0 (WebGL | Web Audio)", &mut ph);
        assert_eq!(ph.framework_version.as_deref(), Some("3.87.0"));
    }

    #[test]
    fn covers_sfml_fna_pygame_cocos2dx_and_renpy_parsers() {
        let mut sfml = FrameworkMetadata::default();
        parse_framework_line(GameFrameworkKind::Sfml, false, "SFML 3.0.0 OpenGL 4.1", &mut sfml);
        assert_eq!((sfml.framework_version.as_deref(), sfml.renderer.as_deref()), (Some("3.0.0"), Some("OpenGL 4.1")));
        assert_eq!(parse_framework_line(GameFrameworkKind::Sfml, true, "Failed to load texture", &mut sfml).0, LogLevel::Error);

        let mut fna = FrameworkMetadata::default();
        parse_framework_line(GameFrameworkKind::Fna, false, "FNA 25.02 FNA3D Driver: Metal", &mut fna);
        assert_eq!((fna.framework_version.as_deref(), fna.renderer.as_deref()), (Some("25.02"), Some("Metal")));

        let mut pg = FrameworkMetadata::default();
        parse_framework_line(GameFrameworkKind::Pygame, false, "pygame-ce 2.5.8 (SDL 2.32.10)", &mut pg);
        assert_eq!(pg.framework_version.as_deref(), Some("2.5.8"));
        assert_eq!(parse_framework_line(GameFrameworkKind::Pygame, true, "pygame.error: No video", &mut pg).0, LogLevel::Error);

        let mut sdl = FrameworkMetadata::default();
        parse_framework_line(GameFrameworkKind::Sdl3, false, "SDL revision: SDL-release-3.4.22-0-g4efb4a0d9", &mut sdl);
        assert_eq!(sdl.framework_version.as_deref(), Some("3.4.22"));

        let mut cc = FrameworkMetadata::default();
        parse_framework_line(GameFrameworkKind::Cocos2dx, false, "cocos2d: cocos2d-x-4.0 gl.renderer: Apple M3", &mut cc);
        assert_eq!((cc.framework_version.as_deref(), cc.renderer.as_deref()), (Some("4.0"), Some("Apple M3")));
        let mut ax = FrameworkMetadata::default();
        parse_framework_line(GameFrameworkKind::Cocos2dx, false, "axmol-2.11.8 gl.renderer: Apple Metal", &mut ax);
        assert_eq!((ax.framework_version.as_deref(), ax.renderer.as_deref()), (Some("2.11.8"), Some("Apple Metal")));

        let mut rp = FrameworkMetadata::default();
        parse_framework_line(GameFrameworkKind::RenPy, false, "Ren'Py 8.3.4 starting", &mut rp);
        assert_eq!(rp.framework_version.as_deref(), Some("8.3.4"));
        assert_eq!(parse_framework_line(GameFrameworkKind::RenPy, true, "File \"game/script.rpy\", line 14", &mut rp).0, LogLevel::Error);
    }

    #[test]
    fn parses_gamemaker_runner_logs_and_metadata() {
        let mut gm = FrameworkMetadata::default();
        assert_eq!(parse_gamemaker_line(false, "FATAL ERROR in action number 1", &mut gm).0, LogLevel::Error);
        assert_eq!(parse_gamemaker_line(false, "at gml_Object_obj_player_Step_0 (line 14)", &mut gm).0, LogLevel::Error);
        assert_eq!(parse_gamemaker_line(false, "*     GameMaker v2026.0.0.32908    *", &mut gm).0, LogLevel::Info);
        parse_gamemaker_line(false, "OpenGL: version string 2.1 Metal - 90.5", &mut gm);
        parse_gamemaker_line(false, "Mac_Runner[1] window width = 320.000000, window height = 240.000000", &mut gm);
        assert_eq!(gm.framework_version.as_deref(), Some("2026.0.0.32908"));
        assert_eq!(gm.renderer.as_deref(), Some("2.1 Metal - 90.5"));
        assert_eq!(gm.viewport, Some((320, 240)));
    }
}
