//! Makes new connections prove their address (QUIC Retry) before the server spends a handshake on them.
//! A flood of connection requests from made-up addresses then costs one small reply each and no memory.

use std::time::{Duration, Instant};

use anyhow::bail;
use serde_json::json;

use crate::eventlog::EventLog;

/// New connections from unproven addresses in one second that turn the check on. A full server whose
/// players all change worlds at once stays well below it.
const BUSY: u32 = 100;
const WINDOW: Duration = Duration::from_secs(1);
/// How long the check stays on after the last busy second.
const HOLD: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Off,
    /// Only while many new connections arrive.
    Auto,
    Always,
}

impl Mode {
    pub fn parse(text: Option<&str>) -> anyhow::Result<Self> {
        match text.map(str::to_ascii_lowercase).as_deref() {
            None | Some("auto") => Ok(Self::Auto),
            Some("off") => Ok(Self::Off),
            Some("always") => Ok(Self::Always),
            _ => bail!("XD_ADDRESS_CHECK must be Off, Auto or Always"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Started,
    Ended { checked: u64 },
}

pub struct AddressCheck {
    mode: Mode,
    window: Option<Instant>,
    arrivals: u32,
    until: Option<Instant>,
    checked: u64,
}

impl AddressCheck {
    pub fn new(mode: Mode) -> Self {
        Self { mode, window: None, arrivals: 0, until: None, checked: 0 }
    }

    /// The connection to serve, or None when the client was asked to come back with a token.
    pub fn admit(&mut self, incoming: quinn::Incoming, log: &EventLog) -> Option<quinn::Incoming> {
        if incoming.remote_address_validated() { return Some(incoming); }
        let (ask, change) = self.unproven(Instant::now());
        match change {
            Some(Change::Started) => log.event("address-check-started", json!({"perSecond": BUSY})),
            Some(Change::Ended { checked }) => log.event("address-check-ended", json!({"checked": checked})),
            None => {}
        }
        if !ask { return Some(incoming); }
        // A connection that cannot be asked is served as before.
        incoming.retry().err().map(quinn::RetryError::into_incoming)
    }

    /// Counts a connection from an unproven address: whether to ask it for proof, and whether that is new.
    fn unproven(&mut self, now: Instant) -> (bool, Option<Change>) {
        match self.mode {
            Mode::Off => return (false, None),
            Mode::Always => return (true, None),
            Mode::Auto => {}
        }
        if self.window.is_none_or(|start| now.duration_since(start) >= WINDOW) {
            self.window = Some(now);
            self.arrivals = 0;
        }
        self.arrivals += 1;
        let was_on = self.until.is_some();
        if self.arrivals > BUSY { self.until = Some(now + HOLD); }
        if self.until.is_some_and(|until| now < until) {
            self.checked += 1;
            return (true, (!was_on).then_some(Change::Started));
        }
        self.until = None;
        (false, was_on.then(|| Change::Ended { checked: std::mem::take(&mut self.checked) }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Arc;

    #[test]
    fn automatic_check_turns_on_for_a_flood_and_off_after_it() {
        let (start, mut check) = (Instant::now(), AddressCheck::new(Mode::Auto));
        for _ in 0..BUSY { assert_eq!(check.unproven(start), (false, None)); }
        assert_eq!(check.unproven(start), (true, Some(Change::Started)));
        assert_eq!(check.unproven(start + WINDOW), (true, None));
        // Another busy second keeps it on.
        let later = start + HOLD - WINDOW;
        for _ in 0..=BUSY { assert_eq!(check.unproven(later), (true, None)); }
        assert_eq!(check.unproven(start + HOLD + WINDOW), (true, None));
        assert_eq!(check.unproven(later + HOLD), (false, Some(Change::Ended { checked: 4 + u64::from(BUSY) })));
        assert_eq!(check.unproven(later + HOLD), (false, None));
    }

    #[test]
    fn busy_play_does_not_turn_it_on() {
        let (start, mut check) = (Instant::now(), AddressCheck::new(Mode::Auto));
        for second in 0..60 {
            for _ in 0..BUSY { assert_eq!(check.unproven(start + WINDOW * second), (false, None)); }
        }
    }

    #[test]
    fn fixed_modes_and_names() {
        let now = Instant::now();
        let (mut off, mut always) = (AddressCheck::new(Mode::Off), AddressCheck::new(Mode::Always));
        for _ in 0..=BUSY * 2 {
            assert_eq!(off.unproven(now), (false, None));
            assert_eq!(always.unproven(now), (true, None));
        }
        assert_eq!(Mode::parse(None).unwrap(), Mode::Auto);
        assert_eq!(Mode::parse(Some("Always")).unwrap(), Mode::Always);
        assert_eq!(Mode::parse(Some("OFF")).unwrap(), Mode::Off);
        assert!(Mode::parse(Some("true")).is_err());
    }

    /// Accepts the server's self-made certificate, as the game does.
    #[derive(Debug)]
    struct AnyServer(rustls::crypto::CryptoProvider);

    impl rustls::client::danger::ServerCertVerifier for AnyServer {
        fn verify_server_cert(&self, _: &rustls::pki_types::CertificateDer, _: &[rustls::pki_types::CertificateDer],
            _: &rustls::pki_types::ServerName, _: &[u8], _: rustls::pki_types::UnixTime) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(&self, _: &[u8], _: &rustls::pki_types::CertificateDer, _: &rustls::DigitallySignedStruct)
            -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(&self, _: &[u8], _: &rustls::pki_types::CertificateDer, _: &rustls::DigitallySignedStruct)
            -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> { self.0.signature_verification_algorithms.supported_schemes() }
    }

    fn client() -> quinn::Endpoint {
        let provider = rustls::crypto::ring::default_provider();
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider.clone())).with_protocol_versions(&[&rustls::version::TLS13]).unwrap()
            .dangerous().with_custom_certificate_verifier(Arc::new(AnyServer(provider))).with_no_client_auth();
        tls.alpn_protocols = vec![crate::keel::ALPN.as_bytes().to_vec()];
        let mut endpoint = quinn::Endpoint::client((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap())));
        endpoint
    }

    #[tokio::test]
    async fn a_checked_client_still_connects_and_talks() {
        for (mode, checked) in [(Mode::Off, false), (Mode::Auto, false), (Mode::Always, true)] {
            let server = crate::keel::server_endpoint((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
            let address: SocketAddr = server.local_addr().unwrap();
            let directory = std::env::temp_dir().join(format!("battlecat-address-check-{}-{mode:?}", std::process::id()));
            std::fs::create_dir_all(&directory).unwrap();
            let log = EventLog::open(&directory).unwrap();
            let serving = tokio::spawn(async move {
                let mut check = AddressCheck::new(mode);
                loop {
                    let Some(incoming) = check.admit(server.accept().await.unwrap(), &log) else { continue };
                    let proven = incoming.remote_address_validated();
                    let connection = incoming.await.unwrap();
                    let mut stream = connection.open_uni().await.unwrap();
                    stream.write_all(b"hello").await.unwrap();
                    stream.finish().unwrap();
                    connection.closed().await;
                    return proven;
                }
            });
            let connection = client().connect(address, "battlecat").unwrap().await.unwrap();
            let text = connection.accept_uni().await.unwrap().read_to_end(16).await.unwrap();
            assert_eq!(text, b"hello");
            connection.close(0u32.into(), b"");
            assert_eq!(serving.await.unwrap(), checked, "{mode:?}");
            let _ = std::fs::remove_dir_all(&directory);
        }
    }
}
