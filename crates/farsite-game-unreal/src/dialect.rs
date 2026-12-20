//! Ordered `UnrealDialect` version capability table (Unreal Engine 5.0 through current).
//!
//! Additions, replacements, and removals across UE 5.x releases live in one chronological
//! builder [`UnrealDialect::for_version`].

use farsite_game_proto::{BufferKind, DebugDrawMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnrealVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl UnrealVersion {
    pub const V5_0: Self = Self { major: 5, minor: 0, patch: 0 };
    pub const V5_1: Self = Self { major: 5, minor: 1, patch: 0 };
    pub const V5_3: Self = Self { major: 5, minor: 3, patch: 0 };
    pub const V5_5: Self = Self { major: 5, minor: 5, patch: 0 };

    /// Parse version strings like `"5.4.2"`, `"UE_5.5"`, or `"5.3.0-29314046+++UE5+Release-5.3"`.
    pub fn parse(raw: &str) -> Option<Self> {
        let cleaned = raw
            .trim()
            .trim_start_matches("UE_")
            .trim_start_matches("ue_")
            .split(['-', ' ', '+'])
            .next()?;
        let mut parts = cleaned.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        Some(Self { major, minor, patch })
    }
}

/// Session-scoped Unreal Engine 5 protocol dialect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnrealDialect {
    pub version: UnrealVersion,
    pub default_rc_port: u16,
    pub info_path: &'static str,
    pub property_path: &'static str,
    pub call_path: &'static str,
    pub batch_path: Option<&'static str>,
    pub slate_a11y_cmd: &'static str,
    pub enhanced_input_console: bool,
    pub supports_buffer_vis: bool,
}

impl Default for UnrealDialect {
    fn default() -> Self {
        Self::for_version(UnrealVersion::V5_5)
    }
}

impl UnrealDialect {
    /// Resolve UE5 wire dialect via ordered chronological deltas (5.0 → current).
    pub fn for_version(version: UnrealVersion) -> Self {
        // Baseline: Unreal Engine 5.0
        let mut d = Self {
            version,
            default_rc_port: 30010,
            info_path: "/remote/info",
            property_path: "/remote/object/property",
            call_path: "/remote/object/call",
            batch_path: None,
            slate_a11y_cmd: "Accessibility.Enable 1",
            enhanced_input_console: false,
            supports_buffer_vis: true,
        };

        // UE 5.1+: RemoteControl `/remote/batch` endpoint added.
        if version >= UnrealVersion::V5_1 {
            d.batch_path = Some("/remote/batch");
        }
        // UE 5.3+: Enhanced Input console key simulation (`Input.Key` / `Input.-Key`).
        if version >= UnrealVersion::V5_3 {
            d.enhanced_input_console = true;
        }

        d
    }
}

/// Map `BufferKind` to Unreal Engine's `r.BufferVisualizationTarget` buffer name.
pub const fn buffer_kind_to_ue_target(kind: BufferKind) -> &'static str {
    match kind {
        BufferKind::Color => "FinalImage",
        BufferKind::Depth => "SceneDepth",
        BufferKind::Normals => "WorldNormal",
        BufferKind::BaseColor => "BaseColor",
        BufferKind::Roughness => "Roughness",
        BufferKind::CustomDepth => "CustomDepth",
        BufferKind::GBuffer => "Overview",
    }
}

/// Map `DebugDrawMode` to Unreal Engine's `viewmode` console command argument.
pub const fn debug_draw_to_ue_viewmode(mode: DebugDrawMode) -> &'static str {
    match mode {
        DebugDrawMode::Normal => "lit",
        DebugDrawMode::Wireframe => "wireframe",
        DebugDrawMode::Overdraw => "shadercomplexity",
        DebugDrawMode::Lighting => "lightingonly",
        DebugDrawMode::Unshaded => "unlit",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_unreal_dialect_applies_ue_5_0_through_5_5_deltas() {
        let d50 = UnrealDialect::for_version(UnrealVersion::parse("UE_5.0").unwrap());
        let d51 = UnrealDialect::for_version(UnrealVersion::parse("5.1.1").unwrap());
        let d54 = UnrealDialect::for_version(UnrealVersion::parse("5.4.2-33123+UE5").unwrap());

        assert_eq!(d50.batch_path, None);
        assert!(!d50.enhanced_input_console);
        assert_eq!(d51.batch_path, Some("/remote/batch"));
        assert!(!d51.enhanced_input_console);
        assert!(d54.enhanced_input_console);
        assert_eq!(buffer_kind_to_ue_target(BufferKind::Depth), "SceneDepth");
        assert_eq!(debug_draw_to_ue_viewmode(DebugDrawMode::Wireframe), "wireframe");
    }
}
