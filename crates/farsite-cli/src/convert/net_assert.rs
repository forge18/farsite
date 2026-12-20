//! Network, storage, clock, WebSocket, WebAuthn, and assertion CLI-to-IPC translators.

use crate::CliError;
use crate::batch::{norm_path, parse_timestamp_ms};
use crate::commands::*;
use farsite_proto::{
    AssertOp, CacheStorageOp, ClockOp, IndexedDbOp, IpcCommand, NetOp, StorageOp, WebAuthnOp, WsOp,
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
        NetSubcommand::Intercept(args) => return convert_route(args),
        NetSubcommand::RouteHits { url_pattern } => NetOp::RouteHits { url_pattern: url_pattern.clone() },
    };
    Ok(IpcCommand::Net { op })
}

pub(super) fn convert_route(args: &RouteArgs) -> Result<IpcCommand, CliError> {
    Ok(IpcCommand::Net {
        op: NetOp::Intercept {
            url_pattern: args.url_pattern.clone(),
            action: args.action.into(),
            stage: args.stage.into(),
            status: args.status,
            body: args.body.clone(),
            patch_json: args.patch_json.clone(),
            replace_body: args.replace_body.clone(),
            set_headers: parse_headers(&args.set_headers)?,
            delay_ms: args.delay_ms,
            status_override: args.status_override,
            times: args.times,
            method: args.method.clone(),
            body_contains: args.body_contains.clone(),
            body_file: args.body_file.as_deref().map(norm_path),
            rewrite_url: args.rewrite_url.clone(),
            rewrite_method: args.rewrite_method.clone(),
            rewrite_post_data: args.rewrite_post_data.clone(),
            fallback: args.fallback,
            strict_abort_unmatched: args.strict_abort_unmatched,
        },
    })
}

fn json_value(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap_or_else(|_| serde_json::Value::String(raw.to_owned()))
}

pub(super) fn convert_storage(
    scope: CliStorageScope,
    op: &Option<StorageSubcommand>,
) -> Result<IpcCommand, CliError> {
    let invalid = || {
        CliError::InvalidArgument(
            "storage operation does not match scope or is missing arguments".into(),
        )
    };
    let op = match op {
        None | Some(StorageSubcommand::List) => StorageOp::List,
        Some(StorageSubcommand::Get {
            key,
            store,
            record_key,
        }) => match scope {
            CliStorageScope::IndexedDb => StorageOp::IndexedDb {
                operation: IndexedDbOp::Get {
                    database: key.clone(),
                    store: store.clone().ok_or_else(invalid)?,
                    key: json_value(record_key.as_deref().ok_or_else(invalid)?),
                },
            },
            _ if store.is_none() && record_key.is_none() => StorageOp::Get { key: key.clone() },
            _ => return Err(invalid()),
        },
        Some(StorageSubcommand::Inspect { name, item }) => match scope {
            CliStorageScope::IndexedDb => StorageOp::IndexedDb {
                operation: IndexedDbOp::Inspect {
                    database: name.clone(),
                    store: item.clone().ok_or_else(invalid)?,
                },
            },
            CliStorageScope::CacheStorage => StorageOp::CacheStorage {
                operation: CacheStorageOp::Inspect {
                    cache: name.clone(),
                    url: item.clone().unwrap_or_default(),
                },
            },
            _ => return Err(invalid()),
        },
        Some(StorageSubcommand::Put {
            database,
            store,
            key_or_value,
            value,
            key,
        }) if matches!(scope, CliStorageScope::IndexedDb) => {
            let (key, value) = match value {
                Some(value) if key.is_none() => (Some(key_or_value.as_str()), value),
                Some(_) => return Err(invalid()),
                None => (key.as_deref(), key_or_value),
            };
            StorageOp::IndexedDb {
                operation: IndexedDbOp::Put {
                    database: database.clone(),
                    store: store.clone(),
                    key: key.map(json_value),
                    value: serde_json::from_str(value).map_err(|e| {
                        CliError::InvalidArgument(format!("invalid IndexedDB value JSON: {e}"))
                    })?,
                },
            }
        }
        Some(StorageSubcommand::DeleteKey {
            database,
            store,
            key,
        }) if matches!(scope, CliStorageScope::IndexedDb) => StorageOp::IndexedDb {
            operation: IndexedDbOp::DeleteKey {
                database: database.clone(),
                store: store.clone(),
                key: json_value(key),
            },
        },
        Some(StorageSubcommand::Set {
            key,
            value,
            partition_key,
        }) => match partition_key {
            Some(pk) => StorageOp::SetPartitioned {
                key: key.clone(), value: value.clone(), partition_key: pk.clone(),
            },
            None => StorageOp::Set { key: key.clone(), value: value.clone() },
        },
        Some(StorageSubcommand::Delete { key }) => StorageOp::Delete { key: key.clone() },
        Some(StorageSubcommand::Clear) => StorageOp::Clear,
        _ => return Err(invalid()),
    };
    Ok(IpcCommand::Storage {
        scope: scope.into(),
        op,
    })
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

pub(super) fn convert_ws(op: &WsSubcommand, timeout: Option<u64>) -> IpcCommand {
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
            WsSubcommand::Wait { pattern } => WsOp::Wait {
                pattern: pattern.clone(), timeout_ms: timeout.unwrap_or(5000),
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

pub(super) fn convert_assert(negate: bool, op: &AssertSubcommand, timeout_ms: Option<u64>) -> Result<IpcCommand, CliError> {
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
        AssertSubcommand::Class { target, class_name, exact } => AssertOp::Class {
            target: *target, class_name: class_name.clone(), exact: *exact,
        },
        AssertSubcommand::Focused { target } => AssertOp::Focused { target: *target },
        AssertSubcommand::Editable { target } => AssertOp::Editable { target: *target },
        AssertSubcommand::TextRegex { pattern } => AssertOp::TextRegex { pattern: pattern.clone() },
        AssertSubcommand::Checked { target } => AssertOp::Checked { target: *target },
        AssertSubcommand::Enabled { target } => AssertOp::Enabled { target: *target },
        AssertSubcommand::Title { pattern } => AssertOp::Title { pattern: pattern.clone() },
        AssertSubcommand::Vitals { lcp_ms, cls, inp_ms, fcp_ms, ttfb_ms } => AssertOp::Vitals {
            lcp_ms: *lcp_ms, cls: *cls, inp_ms: *inp_ms, fcp_ms: *fcp_ms, ttfb_ms: *ttfb_ms,
        },
        AssertSubcommand::RouteHits { url_pattern, expected } => AssertOp::RouteHits {
            url_pattern: url_pattern.clone(), expected: *expected,
        },
        AssertSubcommand::External(args) => {
            let kind = args.first().map(String::as_str).unwrap_or_default();
            let target = args.get(1).and_then(|word| word.parse().ok()).ok_or_else(|| {
                CliError::InvalidArgument(format!("assert {kind}: expected a snapshot target and expected text"))
            })?;
            let expected = args.get(2..).filter(|tail| !tail.is_empty()).map(|tail| tail.join(" "))
                .ok_or_else(|| CliError::InvalidArgument(format!("assert {kind}: expected text is required")))?;
            let op = match kind {
                "accessible-name" => AssertOp::AccessibleName { target, expected },
                "accessible-description" => AssertOp::AccessibleDescription { target, expected },
                _ => return Err(CliError::InvalidArgument(format!("unknown assertion '{kind}'"))),
            };
            return Ok(IpcCommand::Assert {
                op: if negate { AssertOp::Not { inner: Box::new(op) } } else { op },
                timeout_ms,
            });
        }
    };
    Ok(IpcCommand::Assert {
        op: if negate { AssertOp::Not { inner: Box::new(inner) } } else { inner },
        timeout_ms,
    })
}
