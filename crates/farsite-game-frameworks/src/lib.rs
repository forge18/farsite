//! Out-of-process, zero-injection, binding-agnostic framework adapters for `farsite-game`:
//! - **SDL3** (all bindings: C, C++, Rust, Odin, Zig, C#, Python, Go, ...)
//! - **Raylib** (all bindings: C, C++, C#, Rust, Odin, Go, Python, Zig, Lua, ...)
//! - **MonoGame** (C# / .NET CoreCLR + DesktopGL SDL logs)
//!
//! Never injects code into the target process and never modifies user files.
//! Language-runtime inspection (`.NET Diagnostics IPC`, JVM `hsperfdata`, Go `.go.buildinfo`,
//! launch env defaults) is delegated to the shared [`farsite_game_runtime`] service crate.

pub mod adapter;
pub mod host;
pub mod parsers;

pub use adapter::{FrameworkAdapter, NativeRunnerProfile};
pub use farsite_game_platform::WindowInfo;
pub use farsite_game_runtime::{
    DotnetProcessInfo, RuntimeInspectorRegistry, RuntimeProcessInfo, discover_dotnet_processes,
    query_dotnet_process,
};
pub use host::{HostInspector, OsHostInspector};
pub use parsers::{FrameworkMetadata, parse_framework_line, parse_gamemaker_line};
