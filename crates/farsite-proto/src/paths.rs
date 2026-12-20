//! Cross-OS path normalization and standard cache/home directory resolution (re-exported from `farsite-core`).

pub use farsite_core::paths::{
    app_cache_dir, farsite_cache_dir, format_display_path, normalize_os_path,
    normalize_path_with_sep, user_home_dir,
};
