//! Exercise the real HTTP client against an isolated loopback peer. A malformed
//! or unbounded development-service response must not become a valid snapshot.

use super::*;
use std::{
    io::{BufReader, ErrorKind},
    net::{Ipv4Addr, TcpListener, TcpStream},
    thread,
    time::Instant,
};

fn with_peer<T>(
    respond: impl FnOnce(&mut TcpStream) -> io::Result<()> + Send,
    check: impl FnOnce(NonZeroU16) -> T,
) -> Result<T> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = NonZeroU16::new(listener.local_addr()?.port()).ok_or("missing bound port")?;
    listener.set_nonblocking(true)?;
    thread::scope(|scope| {
        let peer = scope.spawn(move || -> io::Result<()> {
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err)
                        if err.kind() == ErrorKind::WouldBlock && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => return Err(err),
                }
            };
            stream.set_nonblocking(false)?;
            stream.set_read_timeout(Some(Duration::from_secs(4)))?;
            stream.set_write_timeout(Some(Duration::from_secs(4)))?;
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line)?;
            assert_eq!(line.trim_end(), "GET /scene_graph HTTP/1.1");
            loop {
                line.clear();
                if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                    break;
                }
            }
            respond(&mut stream)
        });
        let result = check(port);
        peer.join().map_err(|_| "loopback peer panic")??;
        Ok(result)
    })
}

fn respond(stream: &mut TcpStream, status: &str, body: &[u8]) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)
}

#[test]
fn http_fetch_uses_the_engine_route_and_reads_json() -> Result<()> {
    let client = engine_client()?;
    let value = with_peer(
        |stream| respond(stream, "200 OK", br#"{"id":"test","children":[]}"#),
        |port| fetch(&client, port, "/scene_graph"),
    )??;
    assert_eq!(value, json!({"id":"test", "children":[]}));
    Ok(())
}

#[test]
fn http_fetch_rejects_error_status_redirect_and_invalid_json() -> Result<()> {
    let client = engine_client()?;
    let status = with_peer(
        |stream| respond(stream, "500 Internal Server Error", b"{}"),
        |port| fetch(&client, port, "/scene_graph"),
    )?;
    assert!(status.unwrap_err().to_string().contains("HTTP 500"));
    let redirect = with_peer(
        |stream| {
            stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /different-route\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        },
        |port| fetch(&client, port, "/scene_graph"),
    )?;
    assert!(redirect.unwrap_err().to_string().contains("HTTP 302"));
    let malformed = with_peer(
        |stream| respond(stream, "200 OK", b"invalid-json"),
        |port| fetch(&client, port, "/scene_graph"),
    )?;
    assert!(malformed.unwrap_err().is::<serde_json::Error>());
    Ok(())
}

#[test]
fn http_body_limit_accepts_the_boundary_and_rejects_an_extra_byte() -> Result<()> {
    let client = engine_client()?;
    let length = usize::try_from(MAX_RESPONSE)?;
    let mut body = vec![b' '; length];
    body[..2].copy_from_slice(b"{}");
    let at_limit = with_peer(
        |stream| respond(stream, "200 OK", &body),
        |port| fetch(&client, port, "/scene_graph"),
    )??;
    assert_eq!(at_limit, json!({}));
    body.push(b' ');
    let over_limit = with_peer(
        |stream| respond(stream, "200 OK", &body),
        |port| fetch(&client, port, "/scene_graph"),
    )?;
    assert!(
        over_limit
            .unwrap_err()
            .to_string()
            .contains("response is too large")
    );
    Ok(())
}

#[test]
fn http_fetch_times_out_when_the_service_stops_responding() -> Result<()> {
    let client = engine_client()?;
    let (finished, finished_rx) = std::sync::mpsc::channel();
    let result = with_peer(
        move |_| {
            finished_rx
                .recv_timeout(Duration::from_secs(4))
                .map_err(io::Error::other)
        },
        |port| {
            let result = fetch(&client, port, "/scene_graph");
            let _ = finished.send(());
            result
        },
    )?;
    assert!(
        result
            .unwrap_err()
            .downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_timeout)
    );
    Ok(())
}
