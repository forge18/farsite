//! Shared lifecycle, `HttpPolicy` pre-check, storage-state loading, profile/viewport
//! resolution, and `Tabs` formatting helpers across `chrome_bridge`, `firefox_bridge`,
//! and `webkit_bridge`.

use crate::har::transport_config_from_options;
use crate::profiles::ResolvedProfile;
use crate::session_state::Session;
use farsite_proto::{ActionDiagnostic, DiagnosticCode, RequestOptions};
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

/// Merge request restrictions and synchronize all tabs before any dispatch.
pub async fn apply_session_policy_and_transport(
    session: &mut Session,
    req: &farsite_proto::IpcRequest,
) -> Result<(), ActionDiagnostic> {
    let opts = &req.options;
    let mut policy = session.net.policy();
    for origin in &opts.http_policy.allow_origins {
        if !policy.allow_origins.contains(origin) {
            policy.allow_origins.push(origin.clone());
        }
    }
    for origin in &opts.http_policy.block_origins {
        if !policy.block_origins.contains(origin) {
            policy.block_origins.push(origin.clone());
        }
    }
    policy.read_only_http |= opts.http_policy.read_only_http;
    policy.gate_mutations |= opts.http_policy.gate_mutations || opts.confirm_writes;
    session.net.set_policy(policy.clone());
    if !policy.is_empty() {
        for tab in session.chrome_tabs.values() {
            tab.set_http_policy(policy.clone())
                .await
                .map_err(policy_install_error)?;
        }
        for tab in session.firefox_tabs.values() {
            tab.set_http_policy(policy.clone())
                .await
                .map_err(policy_install_error)?;
        }
        for tab in session.webkit_tabs.values_mut() {
            let _ = tab.set_http_policy(policy.clone()).await;
            // The current WebKit setter discards installation errors. Verify the shim directly.
            let expression = format!(
                "globalThis.__farsiteSetHttpPolicy({})",
                serde_json::to_string(&policy).expect("serializable HTTP policy")
            );
            let installed = tab.eval(&expression).await.map_err(policy_install_error)?;
            if installed != "true" {
                return Err(policy_install_error("WebKit policy shim unavailable"));
            }
        }
    }
    if let Some(tcfg) = transport_config_from_options(&session.net, req)
        && let Err(e) = session.net.reconfigure(tcfg)
    {
        return Err(bridge_diag(
            DiagnosticCode::Detached,
            format!("failed to apply enterprise network config: {e}"),
        ));
    }
    Ok(())
}

fn policy_install_error(error: impl std::fmt::Display) -> ActionDiagnostic {
    bridge_diag(
        DiagnosticCode::BlockedByGuardrail,
        format!("failed to install HTTP policy: {error}"),
    )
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
