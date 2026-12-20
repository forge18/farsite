//! Shared cross-OS infrastructure for `farsite` (web) and `farsite-game`:
//! path normalization, geometry/format primitives, owner-only filesystem helpers,
//! `--fields` JSON projection, local daemon IPC framing, and optional CPU image utilities.

pub mod format;
pub mod fs_private;
pub mod geom;
#[cfg(feature = "image-ops")]
pub mod image_ops;
#[cfg(feature = "ipc-async")]
pub mod ipc_async;
pub mod ipc_wire;
pub mod paths;
pub mod sha256;

pub use format::project_json_fields_with;
pub use fs_private::{
    constant_time_eq, create_owner_only_dir, hex_encode, open_socket_lock, random_bytes,
    reject_symlink_path, write_owner_only_file,
};
pub use geom::{Rect, ShotFormat};
pub use ipc_wire::{
    LocalSocketStream, MAX_IPC_LINE_BYTES, WireEnvelope, WirePayload, can_connect_endpoint,
    connect_endpoint_stream, quote_windows_arg, spawn_detached_daemon,
};
pub use paths::{
    app_cache_dir, farsite_cache_dir, format_display_path, normalize_os_path,
    normalize_path_with_sep, user_home_dir,
};
pub use sha256::{sha256_bytes, sha256_hex};
