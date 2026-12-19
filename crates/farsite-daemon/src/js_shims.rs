//! Engine-agnostic JavaScript snippet builders for Virtual Clock, WebSocket, ServiceWorker,
//! WebAuthn virtual authenticators, and `<style>`/`<script>` tag injection.

use farsite_proto::{ClockOp, SwOp, WebAuthnOp, WsOp};

pub fn clock_js_expression(op: &ClockOp) -> String {
    match op {
        ClockOp::Freeze { timestamp_ms } => match timestamp_ms {
            Some(ts) => format!("globalThis.__farsiteClock.freeze({ts})"),
            None => "globalThis.__farsiteClock.freeze(null)".to_string(),
        },
        ClockOp::Set { timestamp_ms } => {
            format!("globalThis.__farsiteClock.set({timestamp_ms})")
        }
        ClockOp::FastForward { ms } => {
            format!("globalThis.__farsiteClock.fastForward({ms})")
        }
        ClockOp::Step { frames, fps } => {
            format!("globalThis.__farsiteClock.step({frames}, {fps})")
        }
        ClockOp::Pending => "globalThis.__farsiteClock.pending()".to_string(),
        ClockOp::Next => "globalThis.__farsiteClock.next()".to_string(),
        ClockOp::Resume => "globalThis.__farsiteClock.resume()".to_string(),
    }
}

/// Build the `globalThis.__farsiteWs.*` expression for non-wait WS/SSE operations.
pub fn ws_js_expression(op: &WsOp) -> Option<String> {
    match op {
        WsOp::List => Some("globalThis.__farsiteWs.list()".to_string()),
        WsOp::Messages {
            id,
            include_heartbeats,
            limit,
        } => {
            let id_arg = id.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
            Some(format!(
                "globalThis.__farsiteWs.messages({id_arg}, {include_heartbeats}, {limit})"
            ))
        }
        WsOp::Mock {
            url_pattern,
            message,
        } => {
            let pat = serde_json::to_string(url_pattern).unwrap_or_else(|_| "\"\"".into());
            let msg = serde_json::to_string(message).unwrap_or_else(|_| "\"\"".into());
            Some(format!("globalThis.__farsiteWs.mock({pat}, {msg})"))
        }
        WsOp::Send { id, message } => {
            let id_arg = id.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
            let msg = serde_json::to_string(message).unwrap_or_else(|_| "\"\"".into());
            Some(format!("globalThis.__farsiteWs.send({id_arg}, {msg})"))
        }
        WsOp::Wait { .. } => None,
    }
}

/// Build the `globalThis.__farsiteSw.*` expression for any engine.
pub fn sw_js_expression(op: &SwOp) -> String {
    match op {
        SwOp::List => "globalThis.__farsiteSw.list()".to_string(),
        SwOp::Clear => "globalThis.__farsiteSw.clear()".to_string(),
        SwOp::Block { enabled } => format!("globalThis.__farsiteSw.block({enabled})"),
    }
}

/// Build a JS snippet that injects an inline `<script>` or `<style>` tag into the document.
pub fn build_tag_inject_js(tag: &str, content: &str) -> String {
    let enc = serde_json::to_string(content).unwrap_or_else(|_| "\"\"".into());
    let parent = if tag == "style" {
        "document.head || document.documentElement"
    } else {
        "document.body || document.documentElement"
    };
    format!(
        "(() => {{ const el = document.createElement('{tag}'); el.textContent = {enc}; ({parent}).appendChild(el); return true; }})()"
    )
}

pub fn webauthn_js_expression(op: &WebAuthnOp) -> String {
    match op {
        WebAuthnOp::Enable {
            protocol,
            transport,
            user_verified,
        } => {
            let p = serde_json::to_string(protocol).unwrap_or_else(|_| "\"ctap2\"".into());
            let t = serde_json::to_string(transport).unwrap_or_else(|_| "\"internal\"".into());
            format!("globalThis.__farsiteWebAuthn.enable({p}, {t}, {user_verified})")
        }
        WebAuthnOp::AddCredential {
            rp_id,
            user_handle,
            sign_count,
            ..
        } => {
            let rp = serde_json::to_string(rp_id).unwrap_or_else(|_| "\"localhost\"".into());
            let uh = serde_json::to_string(user_handle).unwrap_or_else(|_| "\"user\"".into());
            format!("globalThis.__farsiteWebAuthn.addCredential({rp}, {uh}, {sign_count})")
        }
        WebAuthnOp::List => "globalThis.__farsiteWebAuthn.list()".to_string(),
        WebAuthnOp::Clear => "globalThis.__farsiteWebAuthn.clear()".to_string(),
    }
}

