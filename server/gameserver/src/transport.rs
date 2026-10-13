//! Keel requires QUIC v1, TLS 1.3, X448 and 16-byte connection IDs.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use quinn::crypto::rustls::QuicServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

pub const KEEL_ALPN_STR: &str = "ubisoft.harbour.keel/1.0";
pub const KEEL_CID_LEN: usize = 16;

pub fn server_endpoint(bind: std::net::SocketAddr) -> anyhow::Result<quinn::Endpoint> {
    // The client skips server-certificate verification in local mode; generate an ephemeral cert.
    let certified = rcgen::generate_simple_self_signed(vec!["xdefiant-revival-gameserver".to_string()])
        .context("generate game-server certificate")?;
    let cert = CertificateDer::from(certified.cert.der().to_vec());
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der()));

    let mut provider = rustls::crypto::ring::default_provider();
    provider.kx_groups.push(crate::kx_x448::X448);
    let provider = Arc::new(provider);
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    tls.alpn_protocols = vec![KEEL_ALPN_STR.as_bytes().to_vec()];

    let mut transport = quinn::TransportConfig::default();
    // Keep-alives prevent the client's five-second idle timeout.
    transport.max_idle_timeout(Some(Duration::from_secs(5).try_into()?));
    transport.keep_alive_interval(Some(Duration::from_secs(1)));
    transport.datagram_receive_buffer_size(Some(1 << 20));

    let mut config = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    config.transport_config(Arc::new(transport));

    let mut endpoint = quinn::EndpointConfig::default();
    endpoint.cid_generator(|| Box::new(quinn_proto::RandomConnectionIdGenerator::new(KEEL_CID_LEN)));
    let socket = std::net::UdpSocket::bind(bind).with_context(|| format!("bind {bind}"))?;
    let runtime = quinn::default_runtime().context("no async runtime")?;
    Ok(quinn::Endpoint::new(endpoint, Some(config), socket, runtime)?)
}
