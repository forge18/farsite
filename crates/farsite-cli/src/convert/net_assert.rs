//! Network, storage, clock, WebSocket, WebAuthn, and assertion CLI-to-IPC translators.

use crate::CliError;
use crate::batch::{norm_path, parse_timestamp_ms};
use crate::commands::*;
use farsite_proto::{
    AssertOp, ClockOp, IpcCommand, NetOp, StorageOp, WebAuthnOp, WsOp,
};

fn parse_headers(headers: &[String]) -> Result<Vec<(String, String)>, CliError> {
    let mut parsed = Vec::with_capacity(headers.len());
    for h in headers {
        let (k, v) = h.split_once(':').ok_or_else(|| {
            CliError::InvalidArgument(format!("header '{h}': expected 'Name: Value'"))
        })?;
        parsed.push((k.trim().to_string(), v.trim().to_string()));
    }
    Ok(parsed)
}

pub(super) fn convert_net(op: &NetSubcommand) -> Result<IpcCommand, CliError> {
    let op = match op {
        NetSubcommand::List => NetOp::List,
        NetSubcommand::Inspect { request_id } => NetOp::Inspect { request_id: *request_id },
        NetSubcommand::Body { request_id } => NetOp::Body { request_id: *request_id },
        NetSubcommand::Mock { url_pattern, status, body } => NetOp::Mock {
            url_pattern: url_pattern.clone(), status: *status, body: body.clone(),
        },
        NetSubcommand::RouteList => NetOp::RouteList,
        NetSubcommand::Unroute { url_pattern } => NetOp::Unroute { url_pattern: url_pattern.clone() },
        NetSubcommand::Curl { request_id, include_auth } => NetOp::Curl {
            request_id: *request_id, include_auth: *include_auth,
        },
        NetSubcommand::ReplayHar { path, ignore_params, scrub_pii, strict } => NetOp::ReplayHar {
            path: norm_path(path),
            ignore_params: ignore_params.clone(),
            scrub_pii: *scrub_pii,
            strict: *strict,
        },
        NetSubcommand::Headers { op } => match op {
            NetHeadersSubcommand::List => NetOp::HeadersList,
            NetHeadersSubcommand::Clear => NetOp::HeadersClear,
            NetHeadersSubcommand::Set { headers } => NetOp::HeadersSet { headers: parse_headers(headers)? },
        },
        NetSubcommand::Intercept {
            url_pattern, action, stage, status, body, patch_json, replace_body, set_headers, delay_ms,
        } => NetOp::Intercept {
            url_pattern: url_pattern.clone(),
            action: (*action).into(),
            stage: (*stage).into(),
            status: *status,
            body: body.clone(),
            patch_json: patch_json.clone(),
            replace_body: replace_body.clone(),
            set_headers: parse_headers(set_headers)?,
            delay_ms: *delay_ms,
        },
        NetSubcommand::RouteHits { url_pattern } => NetOp::RouteHits { url_pattern: url_pattern.clone() },
    };
    Ok(IpcCommand::Net { op })
}

pub(super) fn convert_storage(scope: CliStorageScope, op: &Option<StorageSubcommand>) -> IpcCommand {
    let op = match op {
        None | Some(StorageSubcommand::List) => StorageOp::List,
        Some(StorageSubcommand::Get { key }) => StorageOp::Get { key: key.clone() },
        Some(StorageSubcommand::Set { key, value, partition_key }) => match partition_key {
            Some(pk) => StorageOp::SetPartitioned {
                key: key.clone(), value: value.clone(), partition_key: pk.clone(),
            },
            None => StorageOp::Set { key: key.clone(), value: value.clone() },
        },
        Some(StorageSubcommand::Delete { key }) => StorageOp::Delete { key: key.clone() },
        Some(StorageSubcommand::Clear) => StorageOp::Clear,
    };
    IpcCommand::Storage { scope: scope.into(), op }
}

pub(super) fn convert_clock(op: &ClockSubcommand) -> Result<IpcCommand, CliError> {
    Ok(IpcCommand::Clock {
        op: match op {
            ClockSubcommand::Freeze { at } => ClockOp::Freeze {
                timestamp_ms: match at {
                    Some(raw) => Some(parse_timestamp_ms(raw)?),
                    None => None,
                },
            },
            ClockSubcommand::Set { at } => ClockOp::Set { timestamp_ms: parse_timestamp_ms(at)? },
            ClockSubcommand::FastForward { ms } => ClockOp::FastForward { ms: *ms },
            ClockSubcommand::Step { frames, fps } => ClockOp::Step {
                frames: *frames,
                fps: *fps,
            },
            ClockSubcommand::Pending => ClockOp::Pending,
            ClockSubcommand::Next => ClockOp::Next,
            ClockSubcommand::Resume => ClockOp::Resume,
        },
    })
}

pub(super) fn convert_ws(op: &WsSubcommand) -> IpcCommand {
    IpcCommand::Ws {
        op: match op {
            WsSubcommand::List => WsOp::List,
            WsSubcommand::Messages { id, include_heartbeats, limit } => WsOp::Messages {
                id: *id, include_heartbeats: *include_heartbeats, limit: *limit,
            },
            WsSubcommand::Mock { url_pattern, message } => WsOp::Mock {
                url_pattern: url_pattern.clone(), message: message.clone(),
            },
            WsSubcommand::Send { id, message } => WsOp::Send { id: *id, message: message.clone() },
            WsSubcommand::Wait { pattern, timeout } => WsOp::Wait {
                pattern: pattern.clone(), timeout_ms: *timeout,
            },
        },
    }
}

pub(super) fn convert_webauthn(op: &WebAuthnSubcommand) -> IpcCommand {
    IpcCommand::WebAuthn {
        op: match op {
            WebAuthnSubcommand::Enable { protocol, transport, user_verified } => WebAuthnOp::Enable {
                protocol: protocol.clone(), transport: transport.clone(), user_verified: *user_verified,
            },
            WebAuthnSubcommand::AddCredential { rp_id, user_handle, private_key_b64, sign_count } => WebAuthnOp::AddCredential {
                rp_id: rp_id.clone(),
                user_handle: user_handle.clone(),
                private_key_b64: private_key_b64.clone(),
                sign_count: *sign_count,
            },
            WebAuthnSubcommand::List => WebAuthnOp::List,
            WebAuthnSubcommand::Clear => WebAuthnOp::Clear,
        },
    }
}

pub(super) fn convert_assert(negate: bool, op: &AssertSubcommand) -> IpcCommand {
    let inner = match op {
        AssertSubcommand::Text { needle } => AssertOp::Text { needle: needle.clone() },
        AssertSubcommand::Url { pattern } => AssertOp::Url { pattern: pattern.clone() },
        AssertSubcommand::Visible { target } => AssertOp::Visible { target: *target },
        AssertSubcommand::Count { query, expected } => AssertOp::Count {
            query: query.clone(), expected: *expected,
        },
        AssertSubcommand::A11y { max_violations, wcag } => AssertOp::A11y {
            max_violations: *max_violations, wcag: (*wcag).into(),
        },
        AssertSubcommand::Snapshot { region, baseline, update } => AssertOp::Snapshot {
            region: *region, baseline: norm_path(baseline), update: *update,
        },
        AssertSubcommand::Value { target, expected } => AssertOp::Value {
            target: *target, expected: expected.clone(),
        },
        AssertSubcommand::Attr { target, name, expected } => AssertOp::Attr {
            target: *target, name: name.clone(), expected: expected.clone(),
        },
        AssertSubcommand::Css { target, property, expected } => AssertOp::Css {
            target: *target, property: property.clone(), expected: expected.clone(),
        },
        AssertSubcommand::Checked { target } => AssertOp::Checked { target: *target },
        AssertSubcommand::Enabled { target } => AssertOp::Enabled { target: *target },
        AssertSubcommand::Title { pattern } => AssertOp::Title { pattern: pattern.clone() },
        AssertSubcommand::Vitals { lcp_ms, cls, inp_ms, fcp_ms, ttfb_ms } => AssertOp::Vitals {
            lcp_ms: *lcp_ms, cls: *cls, inp_ms: *inp_ms, fcp_ms: *fcp_ms, ttfb_ms: *ttfb_ms,
        },
        AssertSubcommand::RouteHits { url_pattern, expected } => AssertOp::RouteHits {
            url_pattern: url_pattern.clone(), expected: *expected,
        },
    };
    IpcCommand::Assert {
        op: if negate { AssertOp::Not { inner: Box::new(inner) } } else { inner },
    }
}
