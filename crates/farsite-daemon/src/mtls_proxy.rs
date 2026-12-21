//! Local loopback proxy that routes HTTP requests through origin-pinned client identities.

use base64::Engine as _;
use farsite_net::{NetClient, NetTransportConfig};
use farsite_proto::{ActionDiagnostic, ClientCertificate, DiagnosticCode, HttpPolicy};
use std::net::IpAddr;
use std::sync::Arc;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, copy_bidirectional,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use url::{Host, Url};

const MAX_REQUEST_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADERS: usize = 128;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_TRAILER_BYTES: usize = 32 * 1024;

pub struct MtlsProxyGuard {
    proxy_url: String,
    certs: Vec<ClientCertificate>,
    net: NetClient,
    stop: Option<oneshot::Sender<()>>,
}

impl MtlsProxyGuard {
    pub async fn start(
        certs: &[ClientCertificate],
        ignore_https_errors: bool,
        policy: &HttpPolicy,
    ) -> Result<Self, String> {
        let net = NetClient::new().map_err(|error| format!("create mTLS proxy client: {error}"))?;
        net.reconfigure(NetTransportConfig {
            client_certificates: certs.to_vec(),
            ignore_https_errors,
            ..NetTransportConfig::default()
        })
        .map_err(|error| format!("validate client certificate: {error}"))?;
        net.set_policy(policy.clone());

        let token_bytes = crate::crypto::random_bytes::<16>()?;
        let token = crate::crypto::hex_encode(&token_bytes);
        let expected_auth = Arc::new(format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("farsite:{token}"))
        ));

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| format!("bind mTLS proxy: {error}"))?;
        let addr = listener
            .local_addr()
            .map_err(|error| format!("read mTLS proxy address: {error}"))?;
        let guard_certs = certs.to_vec();
        let certs = Arc::new(guard_certs.clone());
        let task_net = net.clone();
        let (stop, mut stopped) = oneshot::channel();
        tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            let net = task_net.clone();
                            let certs = Arc::clone(&certs);
                            let auth = Arc::clone(&expected_auth);
                            connections.spawn(async move {
                                let _ = handle_connection(stream, net, certs, auth).await;
                            });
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
            proxy_url: format!("http://farsite:{token}@{addr}"),
            certs: guard_certs,
            net,
            stop: Some(stop),
        })
    }

    pub fn proxy_url(&self) -> &str {
        &self.proxy_url
    }

    pub fn certs(&self) -> &[ClientCertificate] {
        &self.certs
    }

    pub fn set_policy(&self, policy: HttpPolicy) {
        self.net.set_policy(policy);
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
    policy: &HttpPolicy,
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
    MtlsProxyGuard::start(certs, ignore_https_errors, policy)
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

fn canonical_host(host: &str) -> &str {
    host.trim_end_matches('.')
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
        && origin.host_str().zip(cert_origin.host_str()).is_some_and(|(a, b)| {
            canonical_host(a).eq_ignore_ascii_case(canonical_host(b))
        })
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
            canonical_host(target).eq_ignore_ascii_case(canonical_host(origin))
                && target_url.port_or_known_default() == cert_origin.port_or_known_default()
        })
}

fn is_restricted_connect_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(name) => {
            let clean = canonical_host(name).to_ascii_lowercase();
            clean == "localhost" || clean.ends_with(".localhost")
        }
        Host::Ipv4(ip) => ip.is_loopback() || ip.is_link_local() || ip.is_unspecified(),
        Host::Ipv6(ip) => {
            let ip = ip.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(*ip));
            match ip {
                IpAddr::V4(v4) => v4.is_loopback() || v4.is_link_local() || v4.is_unspecified(),
                IpAddr::V6(v6) => {
                    v6.is_loopback()
                        || v6.is_unspecified()
                        || (v6.segments()[0] & 0xffc0) == 0xfe80
                }
            }
        }
    }
}

fn connect_target_allowed(target: &str, policy: &HttpPolicy) -> Result<(), &'static str> {
    let url = Url::parse(&format!("https://{target}")).map_err(|_| "invalid CONNECT target")?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("invalid CONNECT target");
    }
    let host = url.host().ok_or("missing CONNECT host")?;
    if policy.check("GET", url.as_str()).is_err() {
        return Err("CONNECT target blocked by HTTP policy");
    }
    if is_restricted_connect_host(&host) {
        let origin = url.origin().ascii_serialization();
        let explicitly_allowed = policy.allow_origins.iter().any(|allowed| {
            Url::parse(allowed)
                .ok()
                .is_some_and(|parsed| parsed.origin().ascii_serialization().eq_ignore_ascii_case(&origin))
        });
        if !explicitly_allowed {
            return Err("CONNECT to loopback or link-local address blocked");
        }
    }
    Ok(())
}

async fn read_bounded_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    max_bytes: usize,
) -> Result<Vec<u8>, &'static str> {
    let mut buf = Vec::new();
    let read = reader
        .take((max_bytes + 1) as u64)
        .read_until(b'\n', &mut buf)
        .await
        .map_err(|_| "read failed")?;
    if read > max_bytes {
        return Err("header or line exceeds limit");
    }
    Ok(buf)
}

async fn write_simple_response(
    client: &mut TcpStream,
    status: &str,
    extra_header: Option<&str>,
    body: &str,
) -> Result<(), String> {
    let extra = extra_header.unwrap_or("");
    let resp = format!(
        "HTTP/1.1 {status}\r\n{extra}Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    client.write_all(resp.as_bytes()).await.map_err(|e| e.to_string())
}

fn proxy_auth_matches(provided: Option<&str>, expected: &str) -> bool {
    provided.is_some_and(|value| crate::crypto::constant_time_eq(value.as_bytes(), expected.as_bytes()))
}

fn has_crlf_or_nul(value: &str) -> bool {
    value.bytes().any(|b| matches!(b, b'\r' | b'\n' | 0))
}

async fn handle_connection(
    stream: TcpStream,
    net: NetClient,
    certs: Arc<Vec<ClientCertificate>>,
    expected_auth: Arc<String>,
) -> Result<(), String> {
    let mut reader = BufReader::new(stream);
    let Ok(request_line_bytes) = read_bounded_line(&mut reader, MAX_REQUEST_LINE_BYTES).await else {
        let _ = write_simple_response(reader.get_mut(), "414 URI Too Long", None, "request line too large").await;
        return Ok(());
    };
    if request_line_bytes.is_empty() {
        return Ok(());
    }
    let Ok(request_line) = std::str::from_utf8(&request_line_bytes) else {
        let _ = write_simple_response(reader.get_mut(), "400 Bad Request", None, "invalid UTF-8 request line").await;
        return Ok(());
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(_version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        let _ = write_simple_response(reader.get_mut(), "400 Bad Request", None, "malformed request line").await;
        return Ok(());
    };
    let method = method.to_string();
    let target = target.to_string();

    let mut headers = Vec::new();
    let mut header_bytes = 0usize;
    let mut header_count = 0usize;
    let mut proxy_auth: Option<String> = None;
    let mut content_length: Option<usize> = None;
    let mut has_transfer_encoding = false;
    loop {
        let Ok(line_bytes) = read_bounded_line(&mut reader, MAX_HEADER_BYTES).await else {
            let _ = write_simple_response(reader.get_mut(), "431 Request Header Fields Too Large", None, "header too large").await;
            return Ok(());
        };
        if line_bytes.is_empty() || line_bytes == b"\r\n" || line_bytes == b"\n" {
            break;
        }
        header_count += 1;
        header_bytes = header_bytes.saturating_add(line_bytes.len());
        if header_count > MAX_HEADERS || header_bytes > MAX_HEADER_BYTES {
            let _ = write_simple_response(reader.get_mut(), "431 Request Header Fields Too Large", None, "headers exceed limit").await;
            return Ok(());
        }
        let Ok(line) = std::str::from_utf8(&line_bytes) else {
            let _ = write_simple_response(reader.get_mut(), "400 Bad Request", None, "non-UTF-8 header").await;
            return Ok(());
        };
        let Some((raw_name, raw_value)) = line.trim_end_matches(['\r', '\n']).split_once(':') else {
            let _ = write_simple_response(reader.get_mut(), "400 Bad Request", None, "malformed header").await;
            return Ok(());
        };
        let name = raw_name.trim();
        let value = raw_value.trim();
        if name.eq_ignore_ascii_case("proxy-authorization") {
            proxy_auth = Some(value.to_string());
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            has_transfer_encoding = true;
        } else if name.eq_ignore_ascii_case("content-length") {
            let Ok(parsed) = value.parse::<usize>() else {
                let _ = write_simple_response(reader.get_mut(), "400 Bad Request", None, "invalid Content-Length").await;
                return Ok(());
            };
            if content_length.replace(parsed).is_some() {
                let _ = write_simple_response(reader.get_mut(), "400 Bad Request", None, "duplicate Content-Length").await;
                return Ok(());
            }
        }
        if !is_hop_header(name) {
            headers.push((name.to_string(), value.to_string()));
        }
    }

    if has_transfer_encoding && content_length.is_some() {
        let _ = write_simple_response(reader.get_mut(), "400 Bad Request", None, "conflicting framing headers").await;
        return Ok(());
    }

    if !proxy_auth_matches(proxy_auth.as_deref(), expected_auth.as_str()) {
        let _ = write_simple_response(
            reader.get_mut(),
            "407 Proxy Authentication Required",
            Some("Proxy-Authenticate: Basic realm=\"farsite\"\r\n"),
            "proxy authentication required",
        )
        .await;
        return Ok(());
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        if certs.iter().any(|cert| connect_target_matches_cert(&target, cert)) {
            write_simple_response(
                reader.get_mut(),
                "501 Not Implemented",
                None,
                "client certificate injection over browser HTTPS CONNECT tunnels requires native browser TLS integration; use farsite req for direct mTLS requests",
            )
            .await?;
            return Ok(());
        }
        if let Err(reason) = connect_target_allowed(&target, &net.policy()) {
            write_simple_response(reader.get_mut(), "403 Forbidden", None, reason).await?;
            return Ok(());
        }
        // CONNECT tunnels pass through raw TCP; direct origin requests and NetClient use the pinned PEM client identity.
        let mut upstream = TcpStream::connect(&target)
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

    let body = if has_transfer_encoding {
        match read_chunked_body(&mut reader).await {
            Ok(body) => body,
            Err(err) => {
                let status = if err.contains("too large") { "413 Payload Too Large" } else { "400 Bad Request" };
                let _ = write_simple_response(reader.get_mut(), status, None, &err).await;
                return Ok(());
            }
        }
    } else {
        let length = content_length.unwrap_or(0);
        if length > MAX_BODY_BYTES {
            let _ = write_simple_response(reader.get_mut(), "413 Payload Too Large", None, "request body too large").await;
            return Ok(());
        }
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
    let response = match net.fetch_single_hop(&method, &target, &headers, Some(&body)).await {
        Ok(resp) => resp,
        Err(error) => {
            let msg = error.to_string();
            let status = if msg.contains("blocked by HTTP policy") { "403 Forbidden" } else { "502 Bad Gateway" };
            let _ = write_simple_response(reader.get_mut(), status, None, &msg).await;
            return Ok(());
        }
    };
    let mut output = format!("HTTP/1.1 {} \r\n", response.status);
    for (name, value) in response.headers {
        if !is_hop_header(&name)
            && !name.eq_ignore_ascii_case("content-length")
            && !has_crlf_or_nul(&name)
            && !has_crlf_or_nul(&value)
        {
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
        let line = read_bounded_line(reader, MAX_REQUEST_LINE_BYTES)
            .await
            .map_err(|e| e.to_string())?;
        if line.is_empty() {
            return Err("unexpected EOF in chunked body".into());
        }
        let size = String::from_utf8_lossy(&line)
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        let size = usize::from_str_radix(&size, 16).map_err(|e| e.to_string())?;
        if size == 0 {
            let mut trailer_bytes = 0usize;
            loop {
                let trailer = read_bounded_line(reader, MAX_TRAILER_BYTES)
                    .await
                    .map_err(|e| e.to_string())?;
                if trailer == b"\r\n" || trailer == b"\n" || trailer.is_empty() {
                    return Ok(body);
                }
                trailer_bytes = trailer_bytes.saturating_add(trailer.len());
                if trailer_bytes > MAX_TRAILER_BYTES {
                    return Err("chunked trailers too large".into());
                }
            }
        }
        let next_len = body
            .len()
            .checked_add(size)
            .filter(|len| *len <= MAX_BODY_BYTES)
            .ok_or_else(|| "chunked request body too large".to_string())?;
        let start = body.len();
        body.resize(next_len, 0);
        reader
            .read_exact(&mut body[start..])
            .await
            .map_err(|e| e.to_string())?;
        let mut terminator = [0; 2];
        reader
            .read_exact(&mut terminator)
            .await
            .map_err(|e| e.to_string())?;
        if terminator != *b"\r\n" {
            return Err("invalid chunk terminator".into());
        }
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
    use base64::Engine as _;
    use farsite_net::NetClient;
    use farsite_proto::{ClientCertificate, DiagnosticCode, HttpPolicy};
    use farsite_testkit::{RouteResponse, TestSandbox, start_route_server};
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    const TEST_AUTH: &str = "Basic ZmFyc2l0ZTp0ZXN0";

    async fn serve_one(listener: TcpListener, certs: Arc<Vec<ClientCertificate>>, policy: HttpPolicy) {
        let (stream, _) = listener.accept().await.unwrap();
        let net = NetClient::new().unwrap();
        net.set_policy(policy);
        super::handle_connection(stream, net, certs, Arc::new(TEST_AUTH.into()))
            .await
            .unwrap();
    }

    fn auth_header_for_url(proxy_url: &str) -> String {
        let parsed = url::Url::parse(proxy_url).unwrap();
        let creds = format!("{}:{}", parsed.username(), parsed.password().unwrap_or(""));
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(creds))
    }

    #[test]
    fn origin_matches_only_the_same_https_origin() {
        let cert = ClientCertificate {
            origin: "https://example.com".into(),
            ..Default::default()
        };
        assert!(origin_matches_cert("https://example.com:443/path", &cert));
        assert!(origin_matches_cert("https://example.com.:443/path", &cert));
        assert!(!origin_matches_cert("http://example.com", &cert));
        assert!(!origin_matches_cert("https://other.example", &cert));
        assert!(!origin_matches_cert("https://example.com:444", &cert));
    }

    #[test]
    fn connect_target_matches_certificate_host_and_port_case_insensitively() {
        let cert = ClientCertificate { origin: "https://Example.COM".into(), ..Default::default() };
        assert!(connect_target_matches_cert("example.com:443", &cert));
        assert!(connect_target_matches_cert("example.com.:443", &cert));
        assert!(!connect_target_matches_cert("example.com:444", &cert));
        assert!(!connect_target_matches_cert("other.example:443", &cert));
    }

    #[tokio::test]
    async fn browser_proxy_rejects_explicit_proxy_with_client_certificates() {
        let cert = ClientCertificate { origin: "https://example.test".into(), ..Default::default() };
        let error = match start_browser_mtls_proxy(Some("http://proxy.test:8080"), &[cert], false, &HttpPolicy::default()).await {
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
        let server = tokio::spawn(serve_one(listener, certs, HttpPolicy::default()));
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(format!("CONNECT EXAMPLE.TEST.:443 HTTP/1.1\r\nHost: EXAMPLE.TEST.:443\r\nProxy-Authorization: {TEST_AUTH}\r\n\r\n").as_bytes()).await.unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await.unwrap();
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 501 Not Implemented"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn unauthenticated_and_loopback_connect_requests_are_rejected() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_one(listener, Arc::new(vec![]), HttpPolicy::default()));
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(b"CONNECT 127.0.0.1:80 HTTP/1.1\r\nHost: 127.0.0.1:80\r\n\r\n").await.unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 407"));
        server.await.unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_one(listener, Arc::new(vec![]), HttpPolicy::default()));
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(format!("CONNECT 127.0.0.1:80 HTTP/1.1\r\nHost: 127.0.0.1:80\r\nProxy-Authorization: {TEST_AUTH}\r\n\r\n").as_bytes()).await.unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 403"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn explicitly_allowed_connect_still_tunnels() {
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
        let policy = HttpPolicy { allow_origins: vec![format!("https://{target}")], ..HttpPolicy::default() };
        let server = tokio::spawn(serve_one(listener, certs, policy));
        let mut client = BufReader::new(TcpStream::connect(addr).await.unwrap());
        client.get_mut().write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Authorization: {TEST_AUTH}\r\n\r\n").as_bytes()).await.unwrap();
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
        let error = match MtlsProxyGuard::start(&[cert], false, &HttpPolicy::default()).await {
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
        let guard = MtlsProxyGuard::start(&[], false, &HttpPolicy::default()).await.unwrap();
        let parsed = url::Url::parse(guard.proxy_url()).unwrap();
        let addr = format!("{}:{}", parsed.host_str().unwrap(), parsed.port().unwrap());
        let auth = auth_header_for_url(guard.proxy_url());
        let mut stream = TcpStream::connect(&addr).await.unwrap();
        stream.write_all(format!("GET {origin}/path HTTP/1.1\r\nHost: example.test\r\nProxy-Authorization: {auth}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.starts_with("HTTP/1.1 201"));
        assert!(response.to_ascii_lowercase().contains("x-route: ok"));
        assert!(response.ends_with("proxied"));
        drop(guard);
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while matches!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(150),
                    TcpStream::connect(&addr),
                )
                .await,
                Ok(Ok(_))
            ) {
                tokio::task::yield_now().await;
            }
        }).await;
        assert!(stopped.is_ok());
    }
}
