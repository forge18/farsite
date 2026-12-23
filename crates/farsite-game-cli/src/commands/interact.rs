//! Interaction subcommands (UI, input, audio, clock, scene).

use clap::Subcommand;

#[derive(Debug, Subcommand)]
pub enum UiSubcommand {
    Click { target: String },
    Focus { target: String },
    Set { target: String, value: String },
}

#[derive(Debug, Subcommand)]
pub enum InputSubcommand {
    Key {
        key: String,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    Hold {
        key: String,
        #[arg(long, default_value_t = 500)]
        for_ms: u64,
    },
    Down {
        key: String,
    },
    Up {
        key: String,
    },
    Type {
        text: String,
    },
    Chord {
        keys: Vec<String>,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    Click {
        x: f32,
        y: f32,
        #[arg(long, default_value = "left")]
        button: String,
    },
    Move {
        x: f32,
        y: f32,
    },
    Drag {
        from_x: f32,
        from_y: f32,
        to_x: f32,
        to_y: f32,
        #[arg(long, default_value = "left")]
        button: String,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    Scroll {
        #[arg(allow_hyphen_values = true)]
        dx: f32,
        #[arg(allow_hyphen_values = true)]
        dy: f32,
        #[arg(long)]
        x: Option<f32>,
        #[arg(long)]
        y: Option<f32>,
    },
    Delta {
        #[arg(allow_hyphen_values = true)]
        dx: f32,
        #[arg(allow_hyphen_values = true)]
        dy: f32,
    },
    GamepadAxis {
        axis: String,
        #[arg(allow_hyphen_values = true)]
        value: f32,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    GamepadButton {
        button: String,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    /// Read OS gamepad state while the attached game is focused; sends no input.
    GamepadRead,
    /// Send composite gamepad state (axes + buttons held simultaneously).
    GamepadState {
        /// Axis assignments in `axis=value` form (repeatable, e.g. `--axis left_x=0.8`).
        #[arg(long = "axis")]
        axes: Vec<String>,
        /// Gamepad buttons to hold simultaneously (repeatable, e.g. `--button a`).
        #[arg(long = "button")]
        buttons: Vec<String>,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    Record {
        #[command(subcommand)]
        op: InputRecordSubcommand,
    },
    Replay {
        file: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum InputRecordSubcommand {
    Start,
    Stop { out: String },
}

#[derive(Debug, Subcommand)]
pub enum AudioSubcommand {
    /// Inspect active audio sources, mute state, RMS/peak levels, and clipping.
    Status,
    /// Mute game audio output (when supported natively by the engine).
    Mute,
    /// Unmute game audio output (when supported natively by the engine).
    Unmute,
    /// Capture a short audio clip (WAV + signal metering) from the engine or OS per-process loopback.
    Capture {
        #[arg(long, default_value_t = 500)]
        duration_ms: u64,
        #[arg(long)]
        out: Option<String>,
        #[arg(long)]
        base64: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ClockSubcommand {
    Pause,
    Resume,
    Step {
        #[arg(default_value_t = 1)]
        frames: u32,
    },
    Timescale {
        scale: f32,
    },
    Status,
}

#[derive(Debug, Subcommand)]
pub enum SceneSubcommand {
    /// Load a scene/level natively in the attached game engine.
    Load { path: String },
}
