//! Local loopback proxy that routes HTTP requests through origin-pinned client identities.

use farsite_net::{NetClient, NetTransportConfig};
use farsite_proto::{ActionDiagnostic, ClientCertificate, DiagnosticCode};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, copy_bidirectional,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use url::Url;

pub struct MtlsProxyGuard {
    proxy_url: String,
    certs: Vec<ClientCertificate>,
    stop: Option<oneshot::Sender<()>>,
}

impl MtlsProxyGuard {
    pub async fn start(
        certs: &[ClientCertificate],
        ignore_https_errors: bool,
    ) -> Result<Self, String> {
        let net = NetClient::new().map_err(|error| format!("create mTLS proxy client: {error}"))?;
        net.reconfigure(NetTransportConfig {
            client_certificates: certs.to_vec(),
            ignore_https_errors,
            ..NetTransportConfig::default()
        })
        .map_err(|error| format!("validate client certificate: {error}"))?;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| format!("bind mTLS proxy: {error}"))?;
        let addr = listener
            .local_addr()
            .map_err(|error| format!("read mTLS proxy address: {error}"))?;
        let guard_certs = certs.to_vec();
        let certs = Arc::new(guard_certs.clone());
        let (stop, mut stopped) = oneshot::channel();
        tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            let net = net.clone();
                            let certs = Arc::clone(&certs);
                            connections.spawn(async move { let _ = handle_connection(stream, net, certs).await; });
                        }
                        Err(_) => break,
                    },
                    Some(_) = connections.join_next(), if !connections.is_empty() => {}
                }
            }
            connections.abort_all();
            while connections.join_next().await.is_some() {}
        });
        Ok(Self {
            proxy_url: format!("http://{addr}"),
            certs: guard_certs,
            stop: Some(stop),
        })
    }

    pub fn proxy_url(&self) -> &str {
        &self.proxy_url
    }

    pub fn certs(&self) -> &[ClientCertificate] {
        &self.certs
    }
}

impl Drop for MtlsProxyGuard {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

pub async fn start_browser_mtls_proxy(
    explicit_proxy: Option<&str>,
    certs: &[ClientCertificate],
    ignore_https_errors: bool,
) -> Result<Option<MtlsProxyGuard>, ActionDiagnostic> {
    if certs.is_empty() {
        return Ok(None);
    }
    if explicit_proxy.is_some() {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::InvalidQuery,
            message: "browser sessions cannot currently combine --proxy and --client-cert; use farsite req or omit --proxy".into(),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        });
    }
    MtlsProxyGuard::start(certs, ignore_https_errors)
        .await
        .map(Some)
        .map_err(|error| ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: error,
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        })
}

pub fn origin_matches_cert(origin: &str, cert: &ClientCertificate) -> bool {
    let Ok(origin) = Url::parse(origin) else {
        return false;
    };
    let Ok(cert_origin) = Url::parse(&cert.origin) else {
        return false;
    };
    origin.scheme() == "https"
        && cert_origin.scheme() == "https"
        && origin.host_str() == cert_origin.host_str()
        && origin.port_or_known_default() == cert_origin.port_or_known_default()
}

pub fn connect_target_matches_cert(target: &str, cert: &ClientCertificate) -> bool {
    let Ok(target_url) = Url::parse(&format!("https://{target}")) else {
        return false;
    };
    if !target_url.username().is_empty()
        || target_url.password().is_some()
        || target_url.path() != "/"
        || target_url.query().is_some()
        || target_url.fragment().is_some()
    {
        return false;
    }
    let Ok(cert_origin) = Url::parse(&cert.origin) else {
        return false;
    };
    cert_origin.scheme() == "https"
        && target_url.host_str().zip(cert_origin.host_str()).is_some_and(|(target, origin)| {
            target.eq_ignore_ascii_case(origin)
                && target_url.port_or_known_default() == cert_origin.port_or_known_default()
        })
}

async fn handle_connection(
    stream: TcpStream,
    net: NetClient,
    certs: Arc<Vec<ClientCertificate>>,
) -> Result<(), String> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader
        .read_line(&mut request_line)
        .await
        .map_err(|e| e.to_string())?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or("missing proxy method")?;
    let target = parts.next().ok_or("missing proxy target")?;
    let mut headers = Vec::new();
    let mut header_names = HashSet::new();
    loop {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .await
            .map_err(|e| e.to_string())?;
        if line == "\r\n" || line.is_empty() {
            break;
        }
        let Some((name, value)) = line.trim_end_matches(['\r', '\n']).split_once(':') else {
            continue;
        };
        header_names.insert(name.to_ascii_lowercase());
        if !is_hop_header(name) {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        if certs.iter().any(|cert| connect_target_matches_cert(target, cert)) {
            reader.get_mut().write_all(b"HTTP/1.1 501 Not Implemented\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nclient certificate injection over browser HTTPS CONNECT tunnels requires native browser TLS integration; use farsite req for direct mTLS requests\r\n").await.map_err(|e| e.to_string())?;
            return Ok(());
        }
        // CONNECT tunnels pass through raw TCP; direct origin requests and NetClient use the pinned PEM client identity.
        let mut upstream = TcpStream::connect(target)
            .await
            .map_err(|e| e.to_string())?;
        let buffered = reader.buffer().to_vec();
        reader.consume(buffered.len());
        let client = reader.get_mut();
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .map_err(|e| e.to_string())?;
        upstream
            .write_all(&buffered)
            .await
            .map_err(|e| e.to_string())?;
        copy_bidirectional(client, &mut upstream)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(());
    }

    let body = if header_names.contains("transfer-encoding") {
        read_chunked_body(&mut reader).await?
    } else {
        let length = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.parse::<usize>().ok())
            .unwrap_or(0);
        let buffered = reader.buffer().to_vec();
        let mut body = buffered[..buffered.len().min(length)].to_vec();
        reader.consume(body.len());
        if body.len() < length {
            let old_len = body.len();
            body.resize(length, 0);
            reader
                .read_exact(&mut body[old_len..])
                .await
                .map_err(|e| e.to_string())?;
        }
        body
    };
    let response = net
        .fetch_single_hop(method, target, &headers, Some(&body))
        .await
        .map_err(|e| e.to_string())?;
    let mut output = format!("HTTP/1.1 {} \r\n", response.status);
    for (name, value) in response.headers {
        if !is_hop_header(&name) && !name.eq_ignore_ascii_case("content-length") {
            output.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    output.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        response.body.len()
    ));
    let client = reader.get_mut();
    client
        .write_all(output.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    client
        .write_all(&response.body)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

async fn read_chunked_body(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        let mut line = Vec::new();
        reader
            .read_until(b'\n', &mut line)
            .await
            .map_err(|e| e.to_string())?;
        let size = String::from_utf8_lossy(&line)
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        let size = usize::from_str_radix(&size, 16).map_err(|e| e.to_string())?;
        if size == 0 {
            loop {
                line.clear();
                reader
                    .read_until(b'\n', &mut line)
                    .await
                    .map_err(|e| e.to_string())?;
                if line == b"\r\n" || line == b"\n" || line.is_empty() {
                    return Ok(body);
                }
            }
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader
            .read_exact(&mut body[start..])
            .await
            .map_err(|e| e.to_string())?;
        let mut terminator = [0; 2];
        reader
            .read_exact(&mut terminator)
            .await
            .map_err(|e| e.to_string())?;
    }
}

fn is_hop_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-connection"
            | "proxy-authorization"
            | "proxy-authenticate"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

#[cfg(test)]
mod tests {
    use super::{MtlsProxyGuard, connect_target_matches_cert, origin_matches_cert, start_browser_mtls_proxy};
    use farsite_net::NetClient;
    use farsite_proto::{ClientCertificate, DiagnosticCode};
    use farsite_testkit::{RouteResponse, TestSandbox, start_route_server};
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    async fn serve_one(listener: TcpListener, certs: Arc<Vec<ClientCertificate>>) {
        let (stream, _) = listener.accept().await.unwrap();
        super::handle_connection(stream, NetClient::new().unwrap(), certs).await.unwrap();
    }

    #[test]
    fn origin_matches_only_the_same_https_origin() {
        let cert = ClientCertificate {
            origin: "https://example.com".into(),
            ..Default::default()
        };
        assert!(origin_matches_cert("https://example.com:443/path", &cert));
        assert!(!origin_matches_cert("http://example.com", &cert));
        assert!(!origin_matches_cert("https://other.example", &cert));
        assert!(!origin_matches_cert("https://example.com:444", &cert));
    }

    #[test]
    fn connect_target_matches_certificate_host_and_port_case_insensitively() {
        let cert = ClientCertificate { origin: "https://Example.COM".into(), ..Default::default() };
        assert!(connect_target_matches_cert("example.com:443", &cert));
        assert!(!connect_target_matches_cert("example.com:444", &cert));
        assert!(!connect_target_matches_cert("other.example:443", &cert));
    }

    #[tokio::test]
    async fn browser_proxy_rejects_explicit_proxy_with_client_certificates() {
        let cert = ClientCertificate { origin: "https://example.test".into(), ..Default::default() };
        let error = match start_browser_mtls_proxy(Some("http://proxy.test:8080"), &[cert], false).await {
            Err(error) => error,
            Ok(_) => panic!("proxy and client certificate were accepted together"),
        };
        assert_eq!(error.code, DiagnosticCode::InvalidQuery);
        assert!(error.message.contains("--proxy") && error.message.contains("--client-cert"));
    }

    #[tokio::test]
    async fn cert_pinned_connect_returns_not_implemented() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let certs = Arc::new(vec![ClientCertificate { origin: "https://example.test".into(), ..Default::default() }]);
        let server = tokio::spawn(serve_one(listener, certs));
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(b"CONNECT EXAMPLE.TEST:443 HTTP/1.1\r\nHost: EXAMPLE.TEST:443\r\n\r\n").await.unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 501 Not Implemented"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn unrelated_connect_still_tunnels() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = upstream.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let (mut socket, _) = upstream.accept().await.unwrap();
            let mut input = [0; 4];
            socket.read_exact(&mut input).await.unwrap();
            socket.write_all(b"pong").await.unwrap();
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let certs = Arc::new(vec![ClientCertificate { origin: "https://pinned.example".into(), ..Default::default() }]);
        let server = tokio::spawn(serve_one(listener, certs));
        let mut client = BufReader::new(TcpStream::connect(addr).await.unwrap());
        client.get_mut().write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes()).await.unwrap();
        let mut line = String::new();
        client.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("HTTP/1.1 200"));
        while !line.trim().is_empty() { line.clear(); client.read_line(&mut line).await.unwrap(); }
        client.get_mut().write_all(b"ping").await.unwrap();
        let mut response = [0; 4];
        client.read_exact(&mut response).await.unwrap();
        assert_eq!(&response, b"pong");
        client.get_mut().shutdown().await.unwrap();
        upstream_task.await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn missing_pem_fails_before_proxy_binding() {
        let sandbox = TestSandbox::new("mtls-proxy");
        let cert = ClientCertificate {
            origin: "https://example.com".into(),
            cert_path: Some(sandbox.file("missing.pem").display().to_string()),
            ..Default::default()
        };
        let error = match MtlsProxyGuard::start(&[cert], false).await {
            Err(error) => error,
            Ok(_) => panic!("missing identity unexpectedly validated"),
        };
        assert!(error.contains("cannot read identity file"));
    }

    #[tokio::test]
    async fn loopback_proxy_forwards_http_and_stops_on_drop() {
        let origin = start_route_server(|_, _| {
            RouteResponse::text("201 Created", "proxied").with_header("X-Route", "ok")
        })
        .await;
        let guard = MtlsProxyGuard::start(&[], false).await.unwrap();
        let addr = guard.proxy_url().trim_start_matches("http://").to_string();
        let mut stream = TcpStream::connect(&addr).await.unwrap();
        stream
            .write_all(
                format!(
                    "GET {origin}/path HTTP/1.1\r\nHost: example.test\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 201"));
        assert!(response.to_ascii_lowercase().contains("x-route: ok"));
        assert!(response.ends_with("proxied"));
        drop(guard);
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if TcpStream::connect(&addr).await.is_err() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(stopped.is_ok());
    }
}
