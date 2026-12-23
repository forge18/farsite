//! Official zero-injection launch environment defaults per [`GameLanguageKind`].
//!
//! Callers only apply these variables when the user has not already set them in the environment.

use farsite_game_proto::GameLanguageKind;

const DOTNET_LAUNCH_ENV: &[(&str, &str)] = &[("DOTNET_EnableDiagnostics", "1")];
const PYTHON_LAUNCH_ENV: &[(&str, &str)] = &[
    ("PYTHONUNBUFFERED", "1"),
    ("PYTHONFAULTHANDLER", "1"),
];
const RUST_LAUNCH_ENV: &[(&str, &str)] = &[("RUST_BACKTRACE", "1")];
const GO_LAUNCH_ENV: &[(&str, &str)] = &[("GOTRACEBACK", "all")];

/// Return official zero-injection diagnostic environment defaults for `language`.
pub fn launch_env_for_language(language: GameLanguageKind) -> &'static [(&'static str, &'static str)] {
    match language {
        GameLanguageKind::Csharp => DOTNET_LAUNCH_ENV,
        GameLanguageKind::Python => PYTHON_LAUNCH_ENV,
        GameLanguageKind::Rust => RUST_LAUNCH_ENV,
        GameLanguageKind::Go => GO_LAUNCH_ENV,
        GameLanguageKind::C
        | GameLanguageKind::Cpp
        | GameLanguageKind::Gdscript
        | GameLanguageKind::Haxe
        | GameLanguageKind::Java
        | GameLanguageKind::Js
        | GameLanguageKind::Lua
        | GameLanguageKind::Odin
        | GameLanguageKind::Ruby
        | GameLanguageKind::Ts
        | GameLanguageKind::Zig
        | GameLanguageKind::Other => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provides_official_zero_injection_env_defaults_per_language() {
        assert_eq!(
            launch_env_for_language(GameLanguageKind::Csharp),
            &[("DOTNET_EnableDiagnostics", "1")]
        );
        assert_eq!(
            launch_env_for_language(GameLanguageKind::Python),
            &[("PYTHONUNBUFFERED", "1"), ("PYTHONFAULTHANDLER", "1")]
        );
        assert_eq!(
            launch_env_for_language(GameLanguageKind::Rust),
            &[("RUST_BACKTRACE", "1")]
        );
        assert_eq!(
            launch_env_for_language(GameLanguageKind::Go),
            &[("GOTRACEBACK", "all")]
        );
        for lang in [
            GameLanguageKind::C,
            GameLanguageKind::Cpp,
            GameLanguageKind::Gdscript,
            GameLanguageKind::Haxe,
            GameLanguageKind::Java,
            GameLanguageKind::Js,
            GameLanguageKind::Lua,
            GameLanguageKind::Odin,
            GameLanguageKind::Ruby,
            GameLanguageKind::Ts,
            GameLanguageKind::Zig,
            GameLanguageKind::Other,
        ] {
            assert!(
                launch_env_for_language(lang).is_empty(),
                "unexpected launch env for {lang:?}"
            );
        }
    }
}
