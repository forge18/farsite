//! Entity ref, zoom scope, and scalar/JSON value parsers for CLI conversion.

use crate::CliError;
use farsite_game_proto::{EntityRef, ZoomScope};
use serde_json::Value;

pub(super) fn parse_ref(raw: &str) -> Result<EntityRef, CliError> {
    raw.parse().map_err(|e| CliError::Usage(format!("{e}")))
}

pub(super) fn parse_zoom_scope(raw: &str) -> Result<ZoomScope, CliError> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "ui" {
        return Ok(ZoomScope::Ui);
    }
    if lower == "frustum" {
        return Ok(ZoomScope::Frustum);
    }
    if let Some(rest) = lower.strip_prefix("radius:") {
        let meters = rest
            .trim_end_matches('m')
            .parse::<f32>()
            .map_err(|_| CliError::Usage(format!("invalid radius scope '{raw}'")))?;
        return Ok(ZoomScope::Radius { meters });
    }
    Ok(ZoomScope::Entity {
        target: parse_ref(raw)?,
    })
}

pub fn parse_scalar_or_json(raw: &str) -> Value {
    let trimmed = raw.trim();
    serde_json::from_str(trimmed).unwrap_or_else(|_| Value::String(trimmed.to_string()))
}
