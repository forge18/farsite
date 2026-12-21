//! Async newline-delimited IPC line framing and liveness helpers (feature `ipc-async`).

use crate::ipc_wire::MAX_IPC_LINE_BYTES;
use std::path::Path;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

pub enum WireLine {
    Eof,
    Line(Vec<u8>),
    TooLarge,
}

/// Read one newline-delimited IPC message capped at [`MAX_IPC_LINE_BYTES`] bytes.
/// Oversized lines are drained to the next newline so later messages on the connection recover.
pub async fn read_wire_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<WireLine> {
    let mut line = Vec::new();
    let mut too_large = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if too_large {
                WireLine::TooLarge
            } else if line.is_empty() {
                WireLine::Eof
            } else {
                WireLine::Line(line)
            });
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(available.len(), |index| index + 1);
        let payload_len = consumed - usize::from(newline.is_some());
        if !too_large {
            if line.len().saturating_add(payload_len) > MAX_IPC_LINE_BYTES {
                too_large = true;
                line.clear();
            } else {
                line.extend_from_slice(&available[..consumed]);
            }
        }
        reader.consume(consumed);
        if newline.is_some() {
            return Ok(if too_large {
                WireLine::TooLarge
            } else {
                WireLine::Line(line)
            });
        }
    }
}

/// Async probe checking whether a daemon socket endpoint is currently listening.
#[cfg(unix)]
pub async fn endpoint_is_live(socket: &Path) -> bool {
    tokio::net::UnixStream::connect(socket).await.is_ok()
}

/// Async probe checking whether a daemon socket endpoint is currently listening.
#[cfg(not(unix))]
pub async fn endpoint_is_live(socket: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(socket) else {
        return false;
    };
    let Some(addr) = raw.split_whitespace().next() else {
        return false;
    };
    matches!(
        tokio::time::timeout(
            std::time::Duration::from_millis(150),
            tokio::net::TcpStream::connect(addr),
        )
        .await,
        Ok(Ok(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn reads_line_eof_malformed_json_and_oversize() {
        let (mut tx, rx) = tokio::io::duplex(64);
        tx.write_all(b"{bad}\n").await.unwrap();
        drop(tx);
        let mut reader = tokio::io::BufReader::new(rx);
        let WireLine::Line(line) = read_wire_line(&mut reader).await.unwrap() else { panic!() };
        assert!(serde_json::from_slice::<serde_json::Value>(&line).is_err());
        assert!(matches!(read_wire_line(&mut reader).await.unwrap(), WireLine::Eof));
    }

    #[tokio::test]
    async fn drains_oversized_line_and_recovers() {
        let (mut tx, rx) = tokio::io::duplex(1024);
        let mut payload = vec![b'x'; MAX_IPC_LINE_BYTES + 1];
        payload.extend_from_slice(b"\nnext\n");
        tokio::spawn(async move { tx.write_all(&payload).await.unwrap(); });
        let mut reader = tokio::io::BufReader::new(rx);
        assert!(matches!(read_wire_line(&mut reader).await.unwrap(), WireLine::TooLarge));
        assert!(matches!(read_wire_line(&mut reader).await.unwrap(), WireLine::Line(v) if v == b"next\n"));
    }
}
