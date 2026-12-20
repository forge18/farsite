//! Local loopback TLS forward proxy injecting client certificates for pinned HTTPS origins.

use farsite_proto::ClientCertificate;

pub struct MtlsProxyGuard {
    pub proxy_url: String,
}

impl MtlsProxyGuard {
    pub async fn start(_certs: &[ClientCertificate], _ignore_https_errors: bool) -> Result<Self, String> {
        Err("browser mTLS proxy not yet initialized".into())
    }
}
