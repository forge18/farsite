//! Shared lifecycle, `HttpPolicy` pre-check, storage-state loading, profile/viewport
//! resolution, and `Tabs` formatting helpers across `chrome_bridge`, `firefox_bridge`,
//! and `webkit_bridge`.

use crate::har::transport_config_from_options;
use crate::profiles::ResolvedProfile;
use crate::session_state::Session;
use farsite_bidi::FirefoxTab;
use farsite_cdp::ChromeTab;
use farsite_proto::{ActionDiagnostic, DiagnosticCode, EngineKind, RequestOptions};
use farsite_runtime::BrowserStorageState;
use farsite_webkit::WebKitTab;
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
    let has_existing_tabs = match opts.engine {
        farsite_proto::EngineKind::Chrome => !session.chrome_tabs.is_empty(),
        farsite_proto::EngineKind::Firefox => !session.firefox_tabs.is_empty(),
        farsite_proto::EngineKind::Webkit => !session.webkit_tabs.is_empty(),
    };
    if has_existing_tabs
        && (opts.proxy.is_some() || !opts.proxy_bypass.is_empty() || opts.ignore_https_errors)
        && (!matches!(req.command, farsite_proto::IpcCommand::Open { .. }
            | farsite_proto::IpcCommand::Tab { op: farsite_proto::TabOp::New { .. } })
            || opts.engine == farsite_proto::EngineKind::Webkit)
    {
        return Err(bridge_diag(DiagnosticCode::BlockedByGuardrail,
            "proxy and TLS settings require opening a tab on a new browser host"));
    }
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
    check_tab_capacity(session, max_tabs)
}

pub(crate) fn check_tab_capacity(session: &Session, max_tabs: usize) -> Result<(), ActionDiagnostic> {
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

pub(crate) fn register_chrome_tab(
    session: &mut Session,
    tab_id: u64,
    tab: ChromeTab,
    borrowed: bool,
) {
    session.chrome_tabs.insert(tab_id, tab);
    if borrowed {
        session.borrowed_chrome_tabs.insert(tab_id);
    }
    let activated = session.activate_tab(EngineKind::Chrome, tab_id);
    debug_assert!(activated);
}

pub(crate) fn register_firefox_tab(
    session: &mut Session,
    tab_id: u64,
    tab: FirefoxTab,
) {
    session.firefox_tabs.insert(tab_id, tab);
    let activated = session.activate_tab(EngineKind::Firefox, tab_id);
    debug_assert!(activated);
}

pub(crate) fn register_webkit_tab(
    session: &mut Session,
    tab_id: u64,
    tab: WebKitTab,
) {
    session.webkit_tabs.insert(tab_id, tab);
    let activated = session.activate_tab(EngineKind::Webkit, tab_id);
    debug_assert!(activated);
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

/// Construct a local, intercepted document on the destination origin. Only use
/// it in a fresh browser context with native request interception.
pub(crate) fn origin_bootstrap(
    url: &str,
) -> Result<(String, farsite_net::MockRule), ActionDiagnostic> {
    let parsed = url::Url::parse(url)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| bridge_diag(DiagnosticCode::InvalidQuery,
            "origin-bound emulation requires an HTTP(S) destination"))?;
    let nonce = crate::crypto::random_bytes::<16>()
        .map_err(|e| bridge_diag(DiagnosticCode::Detached, e))?;
    let url = format!("{}/.farsite-bootstrap-{}", parsed.origin().ascii_serialization(),
        crate::crypto::hex_encode(&nonce));
    let mut rule = farsite_net::MockRule::new(
        &url, 200, "text/html", br#"<!doctype html><title>Farsite bootstrap</title><link rel="icon" href="data:,">"#.to_vec(),
    ).with_method("GET").with_extra_headers(vec![
        ("Cache-Control".into(), "no-store".into()),
        ("Content-Security-Policy".into(), "default-src 'none'; img-src data:".into()),
        ("Referrer-Policy".into(), "no-referrer".into()),
    ]);
    // Abort incidental requests, including browser favicon retrieval. Session
    // routes are installed only after this bootstrap has been removed.
    rule.strict_unmatched_abort = true;
    Ok((url, rule))
}

pub(crate) async fn finish_origin_bootstrap(
    mut tab: crate::engine_tab::EngineTab<'_>,
    bootstrap_url: &str,
    net: &farsite_net::NetClient,
) -> Result<(), ActionDiagnostic> {
    let hits = tab.route_hits(Some(bootstrap_url)).await;
    if hits.get(bootstrap_url).copied().unwrap_or(0) == 0
        || tab.url() != bootstrap_url
        || tab.unroute(Some(bootstrap_url)).await != 1
    {
        return Err(bridge_diag(DiagnosticCode::Detached,
            "failed to verify and remove the intercepted bootstrap document"));
    }
    for rule in net.mocks() {
        tab.add_mock(rule).await?;
    }
    Ok(())
}

/// An explicitly requested storage state must be readable and valid.
pub(crate) fn load_optional_storage_state_checked(
    state_path: Option<&str>,
) -> Result<Option<BrowserStorageState>, ActionDiagnostic> {
    state_path.map(|path| {
        let norm = farsite_proto::normalize_os_path(path);
        let raw = std::fs::read_to_string(&norm)
            .map_err(|e| bridge_diag(DiagnosticCode::Detached, format!("read storage state '{path}': {e}")))?;
        let plain = crate::vault::decrypt_storage_state_if_encrypted(&raw)
            .map_err(|e| bridge_diag(DiagnosticCode::Detached, format!("decrypt storage state '{path}': {e}")))?;
        serde_json::from_str(&plain)
            .map_err(|e| bridge_diag(DiagnosticCode::Detached, format!("parse storage state '{path}': {e}")))
    }).transpose()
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

#[cfg(test)]
mod capacity_tests {
    use super::*;

    #[test]
    fn capacity_gate_rejects_a_full_session_before_tab_allocation() {
        let session = Session::new("capacity-test".into()).unwrap();
        assert!(check_tab_capacity(&session, 0).is_err());
    }
}
