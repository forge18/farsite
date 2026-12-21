//! Ordered `UnityDialect` version capability table (Unity 2022.3 LTS through Unity 6.x+).
//!
//! Normalizes Unity's `6000.x` numbering (Unity 6) and applies chronological deltas in
//! [`UnityDialect::for_version`].

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnityVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl UnityVersion {
    pub const V2022_3: Self = Self { major: 2022, minor: 3, patch: 0 };
    pub const V6000_0: Self = Self { major: 6000, minor: 0, patch: 0 };
    pub const V6000_1: Self = Self { major: 6000, minor: 1, patch: 0 };

    /// Parse Unity version strings like `"2022.3.45f1"`, `"6000.0.23f1"`, `"6000.1.0b4"`,
    /// `"Unity 6000.0.85f2"`, or `"6.0"`. Rejects non-Unity Mono runtime banners such as
    /// `"Mono 6.13.0"` so they are not misread as Unity 6000.13.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("mono") && !lower.contains("unity") {
            return None;
        }
        let after_prefix = if let Some(rest) = trimmed
            .strip_prefix("Unity ")
            .or_else(|| trimmed.strip_prefix("unity "))
        {
            rest.trim_start()
        } else {
            trimmed
        };
        let first = after_prefix.split_whitespace().next()?;
        let mut parts = first.split('.');
        let mut major: u32 = parts.next()?.parse().ok()?;
        let minor: u32 = parts.next()?.parse().ok()?;
        let patch_raw = parts.next().unwrap_or("0");
        let patch: u32 = patch_raw
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap_or(0);
        // Normalize shorthand `"6.0"` → `"6000.0"` to match Unity 6's official version numbering.
        if (6..=9).contains(&major) {
            major *= 1000;
        }
        if major < 2019 {
            return None;
        }
        Some(Self { major, minor, patch })
    }
}

/// Session-scoped Unity protocol dialect for Mono/IL2CPP SDB and PlayerConnection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnityDialect {
    pub version: UnityVersion,
    pub default_sdb_port: u16,
    pub default_player_conn_port: u16,
    pub sdb_protocol_major: u32,
    pub sdb_protocol_minor: u32,
    pub supports_ui_toolkit_query: bool,
    pub supports_frame_debugger: bool,
    pub supports_accessibility_module: bool,
    pub uses_render_graph_buffers: bool,
}

impl Default for UnityDialect {
    fn default() -> Self {
        Self::for_version(UnityVersion::V6000_0)
    }
}

impl UnityDialect {
    /// Resolve Unity wire dialect via ordered chronological deltas (2022.3 LTS → Unity 6.x+).
    pub fn for_version(version: UnityVersion) -> Self {
        // Baseline: Unity 2022.3 LTS
        let mut d = Self {
            version,
            default_sdb_port: 56000,
            default_player_conn_port: 54997,
            sdb_protocol_major: 2,
            sdb_protocol_minor: 60,
            supports_ui_toolkit_query: true,
            supports_frame_debugger: true,
            supports_accessibility_module: false,
            uses_render_graph_buffers: false,
        };

        // Unity 6 (6000.0+): `UnityEngine.Accessibility` module and SDB 2.61.
        if version >= UnityVersion::V6000_0 {
            d.sdb_protocol_minor = 61;
            d.supports_accessibility_module = true;
        }
        // Unity 6.1 (6000.1+): RenderGraph frame debugger render target layout.
        if version >= UnityVersion::V6000_1 {
            d.uses_render_graph_buffers = true;
        }

        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_unity_dialect_handles_2022_lts_and_unity_6_numbering() {
        let d22 = UnityDialect::for_version(UnityVersion::parse("2022.3.45f1").unwrap());
        let d60 = UnityDialect::for_version(UnityVersion::parse("6000.0.23f1").unwrap());
        let d60_short = UnityDialect::for_version(UnityVersion::parse("6.0").unwrap());
        let d61 = UnityDialect::for_version(UnityVersion::parse("6000.1.0b4").unwrap());

        assert!(!d22.supports_accessibility_module);
        assert!(d60.supports_accessibility_module);
        assert_eq!(d60.version.major, d60_short.version.major);
        assert_eq!(d60.version.minor, d60_short.version.minor);
        assert_eq!(d60.version.patch, 23);
        assert!(!d60.uses_render_graph_buffers);
        assert!(d61.uses_render_graph_buffers);
    }

    #[test]
    fn unity_version_parse_rejects_mono_runtime_banner() {
        assert!(UnityVersion::parse("Mono 6.13.0").is_none());
        assert!(UnityVersion::parse("Mono Soft Debugger 6.12").is_none());
        let v = UnityVersion::parse("Unity 6000.0.85f2").unwrap();
        assert_eq!((v.major, v.minor, v.patch), (6000, 0, 85));
        let v2 = UnityVersion::parse("2022.3.50f1").unwrap();
        assert_eq!((v2.major, v2.minor, v2.patch), (2022, 3, 50));
    }
}
