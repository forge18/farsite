//! Local loopback proxy that routes HTTP requests through origin-pinned client identities.

use farsite_net::{NetClient, NetTransportConfig};
use farsite_proto::ClientCertificate;
use std::collections::HashSet;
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
        let (stop, mut stopped) = oneshot::channel();
        tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            let net = net.clone();
                            connections.spawn(async move { let _ = handle_connection(stream, net).await; });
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
            certs: certs.to_vec(),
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

async fn handle_connection(stream: TcpStream, net: NetClient) -> Result<(), String> {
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
    use super::{MtlsProxyGuard, origin_matches_cert};
    use farsite_proto::ClientCertificate;
    use farsite_testkit::{RouteResponse, TestSandbox, start_route_server};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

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
