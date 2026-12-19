//! Shared lifecycle, `HttpPolicy` pre-check, storage-state loading, profile/viewport
//! resolution, and `Tabs` formatting helpers across `chrome_bridge`, `firefox_bridge`,
//! and `webkit_bridge`.

use crate::har::transport_config_from_options;
use crate::profiles::ResolvedProfile;
use crate::session_state::Session;
use farsite_proto::{ActionDiagnostic, DiagnosticCode, HttpPolicy, RequestOptions};
use farsite_runtime::BrowserStorageState;
use serde_json::{Value, json};

pub fn bridge_diag(code: DiagnosticCode, message: impl Into<String>) -> ActionDiagnostic {
    ActionDiagnostic {
        code,
        message: message.into(),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    }
}

/// Apply per-request `HttpPolicy` and enterprise transport config to `session.net`,
/// returning `Ok(Some(pol))` when the active external tab should also update its policy.
pub fn apply_session_policy_and_transport(
    session: &mut Session,
    opts: &RequestOptions,
) -> Result<Option<HttpPolicy>, ActionDiagnostic> {
    let applied_policy = if !opts.http_policy.is_empty() {
        let mut pol = opts.http_policy.clone();
        if opts.confirm_writes {
            pol.gate_mutations = true;
        }
        session.net.set_policy(pol.clone());
        Some(pol)
    } else {
        None
    };

    if let Some(tcfg) = transport_config_from_options(opts)
        && let Err(e) = session.net.reconfigure(tcfg)
    {
        return Err(bridge_diag(
            DiagnosticCode::Detached,
            format!("failed to apply enterprise network config: {e}"),
        ));
    }

    Ok(applied_policy)
}

/// Enforce `HttpPolicy` (blocking `file://` and disallowed origins before process launch)
/// and `max_tabs_per_session` before opening a new external tab.
pub fn check_open_preconditions(
    session: &Session,
    max_tabs: usize,
    url: &str,
) -> Result<(), ActionDiagnostic> {
    if let Err(reason) = session.net.policy().check("GET", url) {
        return Err(bridge_diag(DiagnosticCode::BlockedByGuardrail, reason));
    }
    if session.total_tab_count() >= max_tabs {
        return Err(bridge_diag(
            DiagnosticCode::BlockedByGuardrail,
            format!(
                "session '{}' reached max_tabs_per_session ({max_tabs})",
                session.id
            ),
        ));
    }
    Ok(())
}

/// Compute `(ResolvedProfile, viewport, has_device_override)` consistently for `Open`.
pub fn resolve_open_profile(
    opts: &RequestOptions,
    default_viewport: (u32, u32),
) -> (ResolvedProfile, (u32, u32), bool) {
    let has_override =
        opts.device.is_some() || opts.profile.is_some() || opts.landscape;
    let resolved =
        ResolvedProfile::from_options(opts.profile, opts.device.as_deref(), default_viewport)
            .with_landscape(opts.landscape);
    let viewport = if has_override {
        resolved.viewport
    } else {
        default_viewport
    };
    (resolved, viewport, has_override)
}

/// Best-effort load of `--state <auth.json>` for initial tab open.
pub fn load_optional_storage_state(state_path: Option<&str>) -> Option<BrowserStorageState> {
    state_path
        .and_then(|p| std::fs::read_to_string(farsite_proto::normalize_os_path(p)).ok())
        .and_then(|raw| serde_json::from_str(&raw).ok())
}

/// Build the unified tab-summary array across external engines.
pub fn tab_list_entries(
    engine: &'static str,
    active_id: Option<u64>,
    tabs: impl Iterator<Item = (u64, String, String, u64, bool)>,
) -> Vec<Value> {
    tabs.map(|(id, url, title, generation, attached)| {
        json!({
            "id": id,
            "engine": engine,
            "url": url,
            "title": title,
            "generation": generation,
            "attached": attached,
            "active": active_id == Some(id),
        })
    })
    .collect()
}
