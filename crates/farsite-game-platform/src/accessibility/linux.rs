//! Linux Accessibility UI provider via AT-SPI2 over Unix-socket D-Bus wire protocol
//! (`AT_SPI_BUS_ADDRESS` / `DBUS_SESSION_BUS_ADDRESS`).

use crate::keymap::{normalize_a11y_role, stable_ui_node_id};
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, Rect, UiActionOp, UiNode, UiState};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

const MAX_DEPTH: usize = 12;
const MAX_NODES: usize = 256;

fn a11y_err(code: DiagnosticCode, msg: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: msg.into(),
        target: None,
    }
}

enum UnixBusTarget {
    Path(String),
    Abstract(String),
}

fn parse_unix_bus_path(addr: &str) -> Option<UnixBusTarget> {
    for candidate in addr.split(';') {
        let Some(rest) = candidate.trim().strip_prefix("unix:") else {
            continue;
        };
        for part in rest.split(',') {
            if let Some(p) = part.strip_prefix("path=")
                && !p.is_empty()
            {
                return Some(UnixBusTarget::Path(p.to_string()));
            }
            if let Some(a) = part.strip_prefix("abstract=")
                && !a.is_empty()
            {
                return Some(UnixBusTarget::Abstract(a.to_string()));
            }
        }
    }
    None
}

struct DbusConn {
    stream: UnixStream,
    serial: u32,
}

impl DbusConn {
    fn connect(target: &UnixBusTarget) -> Result<Self, GameDiagnostic> {
        let mut stream = match target {
            UnixBusTarget::Path(sock_path) => UnixStream::connect(sock_path).map_err(|e| {
                a11y_err(
                    DiagnosticCode::TransportError,
                    format!("connect AT-SPI2 D-Bus {sock_path}: {e}"),
                )
            })?,
            UnixBusTarget::Abstract(name) => {
                use std::os::linux::net::SocketAddrExt;
                use std::os::unix::net::SocketAddr;
                let addr = SocketAddr::from_abstract_name(name.as_bytes()).map_err(|e| {
                    a11y_err(
                        DiagnosticCode::InvalidQuery,
                        format!("invalid abstract D-Bus socket '{name}': {e}"),
                    )
                })?;
                UnixStream::connect_addr(&addr).map_err(|e| {
                    a11y_err(
                        DiagnosticCode::TransportError,
                        format!("connect abstract AT-SPI2 D-Bus @{name}: {e}"),
                    )
                })?
            }
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

        // D-Bus SASL EXTERNAL handshake: NUL byte + AUTH EXTERNAL <hex-uid>\r\n + BEGIN\r\n
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata("/proc/self")
            .map(|m| m.uid())
            .unwrap_or(1000);
        let uid_str = uid.to_string();
        let uid_hex: String = uid_str.bytes().map(|b| format!("{b:02x}")).collect();
        stream
            .write_all(format!("\0AUTH EXTERNAL {uid_hex}\r\n").as_bytes())
            .map_err(|e| a11y_err(DiagnosticCode::TransportError, e.to_string()))?;
        let mut reader = BufReader::new(stream.try_clone().map_err(|e| a11y_err(DiagnosticCode::TransportError, e.to_string()))?);
        let mut reply = String::new();
        reader
            .read_line(&mut reply)
            .map_err(|e| a11y_err(DiagnosticCode::TransportError, e.to_string()))?;
        if !reply.starts_with("OK ") {
            return Err(a11y_err(
                DiagnosticCode::TransportError,
                format!("D-Bus auth rejected: {}", reply.trim()),
            ));
        }
        stream
            .write_all(b"BEGIN\r\n")
            .map_err(|e| a11y_err(DiagnosticCode::TransportError, e.to_string()))?;
        stream
            .flush()
            .map_err(|e| a11y_err(DiagnosticCode::TransportError, e.to_string()))?;

        let mut conn = Self { stream, serial: 1 };
        let _ = conn.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
        )?;
        Ok(conn)
    }

    fn call(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        sig: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, GameDiagnostic> {
        let serial = self.serial;
        self.serial = self.serial.wrapping_add(1).max(1);
        let msg = build_dbus_call(serial, dest, path, iface, member, sig, body);
        self.stream
            .write_all(&msg)
            .map_err(|e| a11y_err(DiagnosticCode::TransportError, e.to_string()))?;
        self.stream
            .flush()
            .map_err(|e| a11y_err(DiagnosticCode::TransportError, e.to_string()))?;

        for _ in 0..32 {
            let (msg_type, reply_serial, payload) = read_dbus_message(&mut self.stream)?;
            if reply_serial == Some(serial) {
                if msg_type == 3 {
                    return Err(a11y_err(
                        DiagnosticCode::EngineError,
                        format!("D-Bus error calling {iface}.{member}"),
                    ));
                }
                return Ok(payload);
            }
        }
        Err(a11y_err(
            DiagnosticCode::Timeout,
            format!("no D-Bus reply for {iface}.{member}"),
        ))
    }
}

fn pad_to(buf: &mut Vec<u8>, align: usize) {
    let rem = buf.len() % align;
    if rem != 0 {
        buf.extend(std::iter::repeat_n(0u8, align - rem));
    }
}

fn push_dbus_str(buf: &mut Vec<u8>, s: &str) {
    pad_to(buf, 4);
    buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

fn push_header_field(fields: &mut Vec<u8>, code: u8, sig: &str, val: &str) {
    pad_to(fields, 8);
    fields.push(code);
    fields.push(sig.len() as u8);
    fields.extend_from_slice(sig.as_bytes());
    fields.push(0);
    if sig == "g" {
        fields.push(val.len() as u8);
        fields.extend_from_slice(val.as_bytes());
        fields.push(0);
    } else {
        push_dbus_str(fields, val);
    }
}

fn build_dbus_call(
    serial: u32,
    dest: &str,
    path: &str,
    iface: &str,
    member: &str,
    sig: &str,
    body: &[u8],
) -> Vec<u8> {
    let mut fields = Vec::new();
    push_header_field(&mut fields, 1, "o", path);
    push_header_field(&mut fields, 2, "s", iface);
    push_header_field(&mut fields, 3, "s", member);
    push_header_field(&mut fields, 6, "s", dest);
    if !sig.is_empty() {
        push_header_field(&mut fields, 8, "g", sig);
    }

    let mut out = Vec::with_capacity(64 + fields.len() + body.len());
    out.extend_from_slice(&[b'l', 1, 0, 1]); // little-endian, METHOD_CALL, flags=0, v1
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    out.extend_from_slice(&fields);
    pad_to(&mut out, 8);
    out.extend_from_slice(body);
    out
}

fn read_dbus_message(stream: &mut UnixStream) -> Result<(u8, Option<u32>, Vec<u8>), GameDiagnostic> {
    let mut fixed = [0u8; 16];
    stream
        .read_exact(&mut fixed)
        .map_err(|e| a11y_err(DiagnosticCode::TransportError, format!("read D-Bus hdr: {e}")))?;
    let msg_type = fixed[1];
    let body_len = u32::from_le_bytes(fixed[4..8].try_into().unwrap()) as usize;
    let fields_len = u32::from_le_bytes(fixed[12..16].try_into().unwrap()) as usize;
    let padded_fields = (fields_len + 7) & !7;
    let mut fields = vec![0u8; padded_fields];
    if padded_fields > 0 {
        stream
            .read_exact(&mut fields)
            .map_err(|e| a11y_err(DiagnosticCode::TransportError, e.to_string()))?;
    }
    let reply_serial = extract_reply_serial(&fields[..fields_len]);
    let mut body = vec![0u8; body_len];
    if body_len > 0 {
        stream
            .read_exact(&mut body)
            .map_err(|e| a11y_err(DiagnosticCode::TransportError, e.to_string()))?;
    }
    Ok((msg_type, reply_serial, body))
}

fn extract_reply_serial(fields: &[u8]) -> Option<u32> {
    let mut pos = 0usize;
    while pos + 4 <= fields.len() {
        pos = (pos + 7) & !7;
        if pos + 3 > fields.len() {
            break;
        }
        let code = fields[pos];
        let sig_len = fields[pos + 1] as usize;
        let sig_start = pos + 2;
        if sig_start + sig_len >= fields.len() {
            break;
        }
        let sig = &fields[sig_start..sig_start + sig_len];
        pos = sig_start + sig_len + 1;
        if code == 5 && sig == b"u" {
            pos = (pos + 3) & !3;
            if pos + 4 <= fields.len() {
                return Some(u32::from_le_bytes(fields[pos..pos + 4].try_into().unwrap()));
            }
            break;
        }
        match sig {
            b"g" => {
                let len = *fields.get(pos)? as usize;
                pos += 1 + len + 1;
            }
            b"u" | b"h" | b"i" | b"b" => {
                pos = (pos + 3) & !3;
                pos += 4;
            }
            b"s" | b"o" => {
                pos = (pos + 3) & !3;
                if pos + 4 > fields.len() {
                    break;
                }
                let len = u32::from_le_bytes(fields[pos..pos + 4].try_into().unwrap()) as usize;
                pos += 4 + len + 1;
            }
            _ => break,
        }
    }
    None
}

fn read_dbus_str(buf: &[u8], pos: &mut usize) -> Option<String> {
    *pos = (*pos + 3) & !3;
    if *pos + 4 > buf.len() {
        return None;
    }
    let len = u32::from_le_bytes(buf[*pos..*pos + 4].try_into().ok()?) as usize;
    *pos += 4;
    if *pos + len > buf.len() {
        return None;
    }
    let s = String::from_utf8(buf[*pos..*pos + len].to_vec()).ok()?;
    *pos += len + 1;
    Some(s)
}

fn connect_atspi_bus() -> Result<DbusConn, GameDiagnostic> {
    if let Ok(addr) = std::env::var("AT_SPI_BUS_ADDRESS")
        && let Some(path) = parse_unix_bus_path(&addr)
    {
        return DbusConn::connect(&path);
    }
    let sess_addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").map_err(|_| {
        a11y_err(
            DiagnosticCode::Unsupported,
            "Linux AT-SPI2 bus unavailable (neither AT_SPI_BUS_ADDRESS nor DBUS_SESSION_BUS_ADDRESS is set)",
        )
    })?;
    let sess_path = parse_unix_bus_path(&sess_addr).ok_or_else(|| {
        a11y_err(
            DiagnosticCode::Unsupported,
            format!("unsupported DBUS_SESSION_BUS_ADDRESS format: {sess_addr}"),
        )
    })?;
    let mut sess = DbusConn::connect(&sess_path)?;
    let body = sess.call(
        "org.a11y.Bus",
        "/org/a11y/bus",
        "org.a11y.Bus",
        "GetAddress",
        "",
        &[],
    )?;
    let mut pos = 0;
    let a11y_addr = read_dbus_str(&body, &mut pos)
        .ok_or_else(|| a11y_err(DiagnosticCode::EngineError, "malformed org.a11y.Bus.GetAddress reply"))?;
    let a11y_path = parse_unix_bus_path(&a11y_addr)
        .ok_or_else(|| a11y_err(DiagnosticCode::Unsupported, format!("unsupported AT-SPI2 bus: {a11y_addr}")))?;
    DbusConn::connect(&a11y_path)
}

fn get_dbus_children(conn: &mut DbusConn, dest: &str, path: &str) -> Vec<(String, String)> {
    let Ok(body) = conn.call(
        dest,
        path,
        "org.a11y.atspi.Accessible",
        "GetChildren",
        "",
        &[],
    ) else {
        return Vec::new();
    };
    if body.len() < 8 {
        return Vec::new();
    }
    let arr_len = u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize;
    // D-Bus array of structs `(so)` pads from byte 4 to byte 8 before element 0; `arr_len` starts at byte 8.
    let end = 8usize.saturating_add(arr_len).min(body.len());
    let mut pos = 8;
    let mut out = Vec::new();
    while pos < end {
        pos = (pos + 7) & !7;
        if pos >= end {
            break;
        }
        let Some(bus_name) = read_dbus_str(&body, &mut pos) else {
            break;
        };
        let Some(obj_path) = read_dbus_str(&body, &mut pos) else {
            break;
        };
        out.push((bus_name, obj_path));
    }
    out
}

fn get_bus_pid(conn: &mut DbusConn, bus_name: &str) -> Option<u32> {
    let mut arg = Vec::new();
    push_dbus_str(&mut arg, bus_name);
    let body = conn
        .call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            "s",
            &arg,
        )
        .ok()?;
    (body.len() >= 4).then(|| u32::from_le_bytes(body[0..4].try_into().unwrap()))
}

#[allow(clippy::too_many_arguments)]
fn walk_atspi(
    conn: &mut DbusConn,
    dest: &str,
    path: &str,
    parent_id: Option<u64>,
    sibling_idx: usize,
    depth: usize,
    out: &mut Vec<UiNode>,
    match_action: Option<(u64, &UiActionOp)>,
) -> Option<Result<(), GameDiagnostic>> {
    if depth > MAX_DEPTH || out.len() >= MAX_NODES {
        return None;
    }
    let role_raw = conn
        .call(dest, path, "org.a11y.atspi.Accessible", "GetRoleName", "", &[])
        .ok()
        .and_then(|b| {
            let mut p = 0;
            read_dbus_str(&b, &mut p)
        })
        .unwrap_or_else(|| "unknown".into());
    let role = normalize_a11y_role(&role_raw);

    let mut prop_arg = Vec::new();
    push_dbus_str(&mut prop_arg, "org.a11y.atspi.Accessible");
    push_dbus_str(&mut prop_arg, "Name");
    let name = conn
        .call(
            dest,
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            "ss",
            &prop_arg,
        )
        .ok()
        .and_then(|b| {
            // Skip variant signature ("\x01s\0")
            if b.len() < 4 {
                return None;
            }
            let sig_len = b[0] as usize;
            let mut p = 1 + sig_len + 1;
            read_dbus_str(&b, &mut p)
        })
        .filter(|s| !s.is_empty());

    let id = stable_ui_node_id(parent_id.unwrap_or(0), &role, name.as_deref(), sibling_idx);

    if let Some((target_id, op)) = match_action
        && id == target_id
    {
        return Some(perform_atspi_action(conn, dest, path, op));
    }

    let rect = conn
        .call(
            dest,
            path,
            "org.a11y.atspi.Component",
            "GetExtents",
            "u",
            &0u32.to_le_bytes(),
        )
        .ok()
        .and_then(|b| {
            if b.len() >= 16 {
                let x = i32::from_le_bytes(b[0..4].try_into().ok()?) as f32;
                let y = i32::from_le_bytes(b[4..8].try_into().ok()?) as f32;
                let w = i32::from_le_bytes(b[8..12].try_into().ok()?).max(0) as f32;
                let h = i32::from_le_bytes(b[12..16].try_into().ok()?).max(0) as f32;
                Some(Rect { x, y, width: w, height: h })
            } else {
                None
            }
        });

    out.push(UiNode {
        id,
        parent_id,
        role: role.clone(),
        name,
        value: None,
        rect,
        states: vec![UiState::Visible, UiState::Enabled],
        actions: match role.as_str() {
            "button" | "checkbox" | "menuitem" => vec!["click".into(), "focus".into()],
            "textbox" => vec!["focus".into(), "set_value".into()],
            _ => vec!["focus".into()],
        },
    });

    for (idx, (c_dest, c_path)) in get_dbus_children(conn, dest, path).into_iter().enumerate() {
        if let Some(res) = walk_atspi(
            conn,
            &c_dest,
            &c_path,
            Some(id),
            idx,
            depth + 1,
            out,
            match_action,
        ) {
            return Some(res);
        }
    }
    None
}

fn perform_atspi_action(
    conn: &mut DbusConn,
    dest: &str,
    path: &str,
    op: &UiActionOp,
) -> Result<(), GameDiagnostic> {
    match op {
        UiActionOp::Click => {
            let _ = conn.call(dest, path, "org.a11y.atspi.Action", "DoAction", "i", &0i32.to_le_bytes())?;
            Ok(())
        }
        UiActionOp::Focus => {
            let _ = conn.call(dest, path, "org.a11y.atspi.Component", "GrabFocus", "", &[])?;
            Ok(())
        }
        UiActionOp::SetValue { value } => {
            let mut arg = Vec::new();
            push_dbus_str(&mut arg, value);
            let _ = conn.call(dest, path, "org.a11y.atspi.EditableText", "SetTextContents", "s", &arg)?;
            Ok(())
        }
    }
}

pub fn read_ui_tree(pid: u32) -> Result<Vec<UiNode>, GameDiagnostic> {
    let mut conn = connect_atspi_bus()?;
    let apps = get_dbus_children(&mut conn, "org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root");
    let mut nodes = Vec::new();
    for (idx, (dest, path)) in apps.into_iter().enumerate() {
        if get_bus_pid(&mut conn, &dest) == Some(pid) {
            let _ = walk_atspi(&mut conn, &dest, &path, None, idx, 0, &mut nodes, None);
            break;
        }
    }
    Ok(nodes)
}

pub fn invoke_ui_action(pid: u32, ui_id: u64, op: &UiActionOp) -> Result<(), GameDiagnostic> {
    let mut conn = connect_atspi_bus()?;
    let apps = get_dbus_children(&mut conn, "org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root");
    let mut scratch = Vec::new();
    for (idx, (dest, path)) in apps.into_iter().enumerate() {
        if get_bus_pid(&mut conn, &dest) == Some(pid) {
            if let Some(res) = walk_atspi(&mut conn, &dest, &path, None, idx, 0, &mut scratch, Some((ui_id, op))) {
                return res;
            }
            break;
        }
    }
    Err(a11y_err(
        DiagnosticCode::Detached,
        format!("UI node {ui_id} not found in AT-SPI2 tree for pid {pid}"),
    ))
}
