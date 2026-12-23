//! Target selection, lifecycle, session, daemon, trace, and SDK CLI definitions.

use clap::{Subcommand, ValueEnum};
use farsite_game_proto::{GameEngineKind, GameFrameworkKind, GameLanguageKind, GameUiKind};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliEngine {
    Auto,
    Godot,
    Unreal,
    Unity,
    Gamemaker,
    #[value(alias = "rpg-maker")]
    Rpgmaker,
    Gdevelop,
    Sdk,
    #[value(alias = "plugin")]
    External,
}

impl From<CliEngine> for GameEngineKind {
    fn from(value: CliEngine) -> Self {
        match value {
            CliEngine::Auto => Self::Auto,
            CliEngine::Godot => Self::Godot,
            CliEngine::Unreal => Self::Unreal,
            CliEngine::Unity => Self::Unity,
            CliEngine::Gamemaker => Self::GameMaker,
            CliEngine::Rpgmaker => Self::RpgMaker,
            CliEngine::Gdevelop => Self::GDevelop,
            CliEngine::Sdk => Self::Sdk,
            CliEngine::External => Self::External,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliFramework {
    Sdl3,
    Raylib,
    Monogame,
    Libgdx,
    #[value(alias = "love2d")]
    Love,
    Bevy,
    Phaser,
    Sfml,
    Fna,
    Pygame,
    #[value(alias = "cocos-2dx")]
    Cocos2dx,
    #[value(alias = "ren-py")]
    Renpy,
}

impl From<CliFramework> for GameFrameworkKind {
    fn from(value: CliFramework) -> Self {
        match value {
            CliFramework::Sdl3 => Self::Sdl3,
            CliFramework::Raylib => Self::Raylib,
            CliFramework::Monogame => Self::MonoGame,
            CliFramework::Libgdx => Self::LibGdx,
            CliFramework::Love => Self::Love,
            CliFramework::Bevy => Self::Bevy,
            CliFramework::Phaser => Self::Phaser,
            CliFramework::Sfml => Self::Sfml,
            CliFramework::Fna => Self::Fna,
            CliFramework::Pygame => Self::Pygame,
            CliFramework::Cocos2dx => Self::Cocos2dx,
            CliFramework::Renpy => Self::RenPy,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliUi {
    Imgui,
    Rmlui,
    Raygui,
    Myra,
    #[value(name = "pygame_gui", alias = "pygame-gui")]
    PygameGui,
    #[value(name = "bevy-ui")]
    BevyUi,
    Egui,
    Scene2d,
    Dom,
    #[value(name = "cocos-ui")]
    CocosUi,
    #[value(name = "renpy-screens")]
    RenpyScreens,
    Custom,
}

impl From<CliUi> for GameUiKind {
    fn from(value: CliUi) -> Self {
        match value {
            CliUi::Imgui => Self::ImGui,
            CliUi::Rmlui => Self::RmlUi,
            CliUi::Raygui => Self::Raygui,
            CliUi::Myra => Self::Myra,
            CliUi::PygameGui => Self::PygameGui,
            CliUi::BevyUi => Self::BevyUi,
            CliUi::Egui => Self::Egui,
            CliUi::Scene2d => Self::Scene2d,
            CliUi::Dom => Self::Dom,
            CliUi::CocosUi => Self::CocosUi,
            CliUi::RenpyScreens => Self::RenPyScreens,
            CliUi::Custom => Self::Custom,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliLanguage {
    C,
    #[value(alias = "c++")]
    Cpp,
    #[value(alias = "cs")]
    Csharp,
    Gdscript,
    Go,
    Haxe,
    Java,
    #[value(alias = "javascript")]
    Js,
    Lua,
    Odin,
    #[value(alias = "py")]
    Python,
    Ruby,
    Rust,
    #[value(alias = "typescript")]
    Ts,
    Zig,
    Other,
}

impl From<CliLanguage> for GameLanguageKind {
    fn from(value: CliLanguage) -> Self {
        match value {
            CliLanguage::C => Self::C,
            CliLanguage::Cpp => Self::Cpp,
            CliLanguage::Csharp => Self::Csharp,
            CliLanguage::Gdscript => Self::Gdscript,
            CliLanguage::Go => Self::Go,
            CliLanguage::Haxe => Self::Haxe,
            CliLanguage::Java => Self::Java,
            CliLanguage::Js => Self::Js,
            CliLanguage::Lua => Self::Lua,
            CliLanguage::Odin => Self::Odin,
            CliLanguage::Python => Self::Python,
            CliLanguage::Ruby => Self::Ruby,
            CliLanguage::Rust => Self::Rust,
            CliLanguage::Ts => Self::Ts,
            CliLanguage::Zig => Self::Zig,
            CliLanguage::Other => Self::Other,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum SdkSubcommand {
    /// Detect a project, preview its SDK, and ask before changing files.
    Install {
        /// Project directory or manifest; defaults to the current directory.
        path: Option<PathBuf>,
        /// Choose a language explicitly instead of using the detected recommendation.
        #[arg(long)]
        language: Option<String>,
        /// Override the Defold SDK ZIP URL (by default, the GitHub release matching this CLI).
        #[arg(long)]
        library_url: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum TraceSubcommand {
    Start,
    Stop {
        out: String,
    },
    Inspect {
        file: String,
        #[arg(long)]
        failures: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SessionSubcommand {
    List,
    Close { name: Option<String> },
}

#[derive(Debug, Subcommand)]
pub enum DaemonSubcommand {
    Status,
    Stop,
}

#[derive(Debug, Subcommand)]
pub enum SkillSubcommand {
    Print,
}
