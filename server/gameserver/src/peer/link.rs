//! The control link to the server (server/proxy/src/p2p/hub.cjs): TLS with one JSON object per line. It comes
//! back by itself when the connection breaks; requests wait a moment for that.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};

use super::frames::{PathId, Role};
use super::network::{Command, Connectivity};
use crate::console::Unreachable;
use crate::eventlog::EventLog;
use crate::wire::hex;

const PROTOCOL: u32 = 1;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// The server keeps this PC's place for a minute after the link broke; requests wait nearly as long.
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(45);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_LINE: u64 = 4 << 20;
const PING: Duration = Duration::from_secs(1);
const SILENT: Duration = Duration::from_secs(8);
const RETRY: [Duration; 4] = [Duration::from_millis(250), Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(5)];

/// What this PC tells the server about itself.
pub struct Identity {
    pub token: String,
    pub build: String,
    pub game_port: u16,
    pub tunnel_port: u16,
    pub allow_hosting: bool,
    pub maps: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Welcome {
    resume: String,
    #[serde(default)]
    resumed: bool,
    /// The settings every world follows, named like a game server's environment.
    pub rules: HashMap<String, String>,
    #[serde(default)]
    stun_servers: Vec<String>,
    #[serde(default)]
    paths: Vec<String>,
}

type Answer = Result<String, String>;

pub struct Link {
    outbox: mpsc::UnboundedSender<String>,
    connected: watch::Sender<bool>,
    waiting: Mutex<HashMap<u64, oneshot::Sender<Answer>>>,
    watchers: Mutex<HashMap<u64, mpsc::UnboundedSender<anyhow::Result<String>>>>,
    ids: AtomicU64,
    closing: AtomicBool,
    connectivity: Mutex<Connectivity>,
}

/// The server refused this game for good: its session, version or build.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}

impl std::error::Error for Refused {}

impl Link {
    /// Connects and introduces this PC. `pin` is the server's key as the launcher knows it.
    pub async fn connect(server: SocketAddr, pin: &str, identity: Identity, connectivity: Connectivity,
        network: mpsc::UnboundedSender<Command>, log: EventLog) -> anyhow::Result<(Arc<Self>, Welcome)> {
        let (outbox, messages) = mpsc::unbounded_channel();
        let link = Arc::new(Self { outbox, connected: watch::Sender::new(false), waiting: Default::default(), watchers: Default::default(),
            ids: AtomicU64::new(1), closing: AtomicBool::new(false), connectivity: Mutex::new(connectivity) });
        let tls = tls(pin)?;
        let mut connection = Connection { link: link.clone(), server, tls, identity, network, log, messages, resume: None };
        let (stream, welcome) = connection.open().await?;
        tokio::spawn(connection.keep(stream));
        Ok((link, welcome))
    }

    /// Connects an Official Extension VPS worker to Main's Extension Hub over pinned TLS.
    pub async fn connect_worker(
        server: SocketAddr,
        pin: &str,
        hello: Value,
        stats: Arc<dyn Fn(bool) -> WorkerStats + Send + Sync>,
        wanted_version: PathBuf,
        log: EventLog,
    ) -> anyhow::Result<(Arc<Self>, Welcome)> {
        let (outbox, messages) = mpsc::unbounded_channel();
        let link = Arc::new(Self {
            outbox,
            connected: watch::Sender::new(false),
            waiting: Default::default(),
            watchers: Default::default(),
            ids: AtomicU64::new(1),
            closing: AtomicBool::new(false),
            connectivity: Mutex::new(Connectivity { nat: super::stun::Nat::Open, addresses: Vec::new(), local: Vec::new() }),
        });
        let tls = tls(pin)?;
        let mut connection = WorkerConnection { link: link.clone(), server, tls, hello, stats, wanted_version, log, messages };
        let (stream, welcome) = connection.open().await?;
        tokio::spawn(connection.keep(stream));
        Ok((link, welcome))
    }

    pub fn is_connected(&self) -> bool { *self.connected.borrow() }

    pub async fn until_connected(&self) {
        let _ = self.connected.subscribe().wait_for(|connected| *connected).await;
    }

    pub fn send(&self, message: Value) { let _ = self.outbox.send(message.to_string()); }

    /// Runs a console line of the backend or proxy for a player of this PC's worlds; the answer is JSON.
    pub async fn ask(&self, to: &str, line: &str) -> anyhow::Result<String> {
        tokio::time::timeout(RECONNECT_TIMEOUT, self.until_connected()).await.map_err(|_| Unreachable)?;
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        let (sender, answer) = oneshot::channel();
        self.waiting.lock().expect("requests").insert(id, sender);
        self.send(json!({"t": "ask", "id": id, "to": to, "line": line}));
        let answer = tokio::time::timeout(ANSWER_TIMEOUT, answer).await;
        self.waiting.lock().expect("requests").remove(&id);
        match answer {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(message))) => bail!("{message}"),
            // Too slow, or the link broke meanwhile.
            _ => Err(Unreachable.into()),
        }
    }

    /// The lobby of the player behind `handle`, every time it changes. Ends when the link breaks.
    pub async fn watch_lobby(&self, handle: &str) -> mpsc::UnboundedReceiver<anyhow::Result<String>> {
        self.until_connected().await;
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        let (sender, updates) = mpsc::unbounded_channel();
        let mut watchers = self.watchers.lock().expect("watchers");
        for id in watchers.extract_if(|_, watcher| watcher.is_closed()).map(|(id, _)| id).collect::<Vec<_>>() {
            self.send(json!({"t": "unwatch", "id": id}));
        }
        watchers.insert(id, sender);
        self.send(json!({"t": "watch", "id": id, "handle": handle}));
        updates
    }

    pub fn connectivity_changed(&self, connectivity: Connectivity) {
        let mut message = describe(&connectivity);
        message["t"] = "net".into();
        self.send(message);
        *self.connectivity.lock().expect("connectivity") = connectivity;
    }

    /// Tells the server the game is closed, which ends a match hosted here.
    pub async fn quit(&self) {
        self.closing.store(true, Ordering::Relaxed);
        if !self.is_connected() { return; }
        self.send(json!({"t": "quit"}));
        let mut connected = self.connected.subscribe();
        let _ = tokio::time::timeout(Duration::from_secs(1), connected.wait_for(|connected| !connected)).await;
    }

    fn broke(&self) {
        self.connected.send_replace(false);
        self.waiting.lock().expect("requests").clear();
        self.watchers.lock().expect("watchers").clear();
    }
}

fn describe(connectivity: &Connectivity) -> Value {
    let list = |addresses: &[SocketAddr]| addresses.iter().map(SocketAddr::to_string).collect::<Vec<_>>();
    json!({"nat": connectivity.nat.name(), "addresses": list(&connectivity.addresses), "local": list(&connectivity.local)})
}

type Stream = tokio_rustls::client::TlsStream<TcpStream>;

struct Connection {
    link: Arc<Link>,
    server: SocketAddr,
    tls: tokio_rustls::TlsConnector,
    identity: Identity,
    network: mpsc::UnboundedSender<Command>,
    log: EventLog,
    messages: mpsc::UnboundedReceiver<String>,
    resume: Option<String>,
}

impl Connection {
    async fn open(&mut self) -> anyhow::Result<(BufReader<Stream>, Welcome)> {
        let opening = async {
            let stream = TcpStream::connect(self.server).await.context("the server's match service cannot be reached")?;
            stream.set_nodelay(true)?;
            let mut stream = self.tls.connect(ServerName::from(self.server.ip()), stream).await.context("the server's match service is not trusted")?;
            let Identity { token, build, game_port, tunnel_port, allow_hosting, maps } = &self.identity;
            let net = describe(&self.link.connectivity.lock().expect("connectivity"));
            let hello = json!({"t": "hello", "protocol": PROTOCOL, "token": token, "build": build, "gamePort": game_port, "tunnelPort": tunnel_port,
                "allowHosting": allow_hosting, "maps": maps, "net": net, "resume": self.resume});
            stream.write_all(format!("{hello}\n").as_bytes()).await?;
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            (&mut stream).take(MAX_LINE).read_line(&mut line).await?;
            let answer: Value = serde_json::from_str(&line).context("the match service closed the connection")?;
            match answer["t"].as_str() {
                Some("welcome") => Ok((stream, serde_json::from_value::<Welcome>(answer)?)),
                Some("refused") => Err(anyhow::Error::new(Refused(answer["reason"].as_str().unwrap_or("The server refused this game").to_owned()))),
                _ => bail!("unexpected answer from the match service"),
            }
        };
        let (stream, welcome) = tokio::time::timeout(CONNECT_TIMEOUT, opening).await.context("the match service did not answer")??;
        self.resume = Some(welcome.resume.clone());
        // Messages meant for the broken link would name requests nobody waits for.
        while self.messages.try_recv().is_ok() {}
        self.link.connected.send_replace(true);
        let mut servers = Vec::new();
        for server in &welcome.stun_servers {
            if let Ok(found) = tokio::net::lookup_host(server).await { servers.extend(found.filter(SocketAddr::is_ipv4).take(1)); }
        }
        let _ = self.network.send(Command::StunServers(servers));
        Ok((stream, welcome))
    }

    /// Serves the link until the program ends, reconnecting when it breaks.
    async fn keep(mut self, stream: BufReader<Stream>) {
        let mut open = Some(stream);
        let mut failures = 0;
        let mut paths: Vec<PathId> = Vec::new();
        loop {
            if let Some(stream) = open.take() {
                let error = self.serve(stream, &mut paths).await.err();
                self.link.broke();
                if self.link.closing.load(Ordering::Relaxed) { return; }
                self.log.event("link-lost", json!({"error": error.map(|error| format!("{error:#}"))}));
            }
            tokio::time::sleep(RETRY[failures.min(RETRY.len() - 1)]).await;
            match self.open().await {
                Ok((stream, welcome)) => {
                    self.log.event("link-restored", json!({"resumed": welcome.resumed}));
                    // Paths the server closed meanwhile.
                    for path in paths.extract_if(.., |path| !welcome.paths.contains(&hex::encode(path))) {
                        let _ = self.network.send(Command::Close(path));
                    }
                    (open, failures) = (Some(stream), 0);
                }
                Err(error) => {
                    if failures == 0 || error.is::<Refused>() { self.log.event("link-failed", json!({"error": format!("{error:#}")})); }
                    failures += 1;
                }
            }
        }
    }

    async fn serve(&mut self, stream: BufReader<Stream>, paths: &mut Vec<PathId>) -> anyhow::Result<()> {
        let (read, mut write) = tokio::io::split(stream);
        let mut lines = BufReader::new(read);
        let mut pings = tokio::time::interval(PING);
        let (started, mut heard, mut trip) = (Instant::now(), Instant::now(), 0.0);
        let mut line = Vec::new();
        loop {
            tokio::select! {
                // Partial reads stay in `line`, so another branch winning loses nothing.
                read = lines.read_until(b'\n', &mut line) => {
                    ensure!(read? != 0 && line.ends_with(b"\n"), "the server closed the connection");
                    ensure!(line.len() as u64 <= MAX_LINE, "oversized message from the server");
                    heard = Instant::now();
                    let message: Value = serde_json::from_slice(&line).context("invalid message from the server")?;
                    line.clear();
                    if message["t"] == "pong" {
                        if let Some(at) = message["at"].as_f64() { trip = started.elapsed().as_secs_f64() * 1000.0 - at; }
                    } else if let Err(error) = self.receive(message, paths) {
                        self.log.event("link-message-ignored", json!({"error": format!("{error:#}")}));
                    }
                }
                Some(message) = self.messages.recv() => {
                    tokio::time::timeout(SILENT, write.write_all(format!("{message}\n").as_bytes())).await
                        .context("sending to the server timed out")??;
                }
                _ = pings.tick() => {
                    ensure!(heard.elapsed() < SILENT, "the server went silent");
                    let ping = json!({"t": "ping", "at": started.elapsed().as_secs_f64() * 1000.0, "rtt": trip});
                    tokio::time::timeout(SILENT, write.write_all(format!("{ping}\n").as_bytes())).await
                        .context("sending ping to the server timed out")??;
                }
            }
        }
    }

    fn receive(&self, mut message: Value, paths: &mut Vec<PathId>) -> anyhow::Result<()> {
        let path = |message: &Value| -> anyhow::Result<PathId> {
            hex::decode(message["path"].as_str().context("no path")?)?.try_into().map_err(|_| anyhow::anyhow!("invalid path"))
        };
        let answer = |message: &mut Value, value: &str| match message["error"].as_str() {
            Some(error) => Err(error.to_owned()),
            None => Ok(message[value].take().to_string()),
        };
        let id = message["id"].as_u64().unwrap_or(0);
        match message["t"].as_str().unwrap_or("") {
            "answer" => if let Some(waiting) = self.link.waiting.lock().expect("requests").remove(&id) {
                let _ = waiting.send(answer(&mut message, "ok"));
            },
            "event" => if let Some(watcher) = self.link.watchers.lock().expect("watchers").get(&id) {
                let _ = watcher.send(answer(&mut message, "value").map_err(anyhow::Error::msg));
            },
            "open" => {
                let id = path(&message)?;
                let key = hex::decode(message["key"].as_str().context("no key")?)?.try_into().map_err(|_| anyhow::anyhow!("invalid key"))?;
                let role = match message["role"].as_str() { Some("host") => Role::Host, Some("member") => Role::Member, _ => bail!("invalid role") };
                let addresses = message["remote"].as_array().into_iter().flatten().filter_map(|address| address.as_str()?.parse().ok()).collect();
                paths.push(id);
                let _ = self.network.send(Command::Open { path: id, key, role, addresses });
            }
            "use" => { let _ = self.network.send(Command::Use(path(&message)?)); }
            "relay" => { let _ = self.network.send(Command::Relay(path(&message)?)); }
            "close" => {
                let id = path(&message)?;
                paths.retain(|path| *path != id);
                let _ = self.network.send(Command::Close(id));
            }
            other => bail!("unknown message {other:?}"),
        }
        Ok(())
    }
}

/// What an extension worker reports about itself with every ping.
#[derive(Default, serde::Serialize)]
pub struct WorkerStats {
    pub worlds: usize,
    pub players: usize,
    /// Players whose connection could be judged, and those of them with a bad one.
    pub measured: usize,
    pub strained: usize,
    /// These only while the panel looks at them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scoreboards: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Value>,
}

struct WorkerConnection {
    link: Arc<Link>,
    server: SocketAddr,
    tls: tokio_rustls::TlsConnector,
    hello: Value,
    stats: Arc<dyn Fn(bool) -> WorkerStats + Send + Sync>,
    /// Where to leave the version the hub asks for; tools/extension/update.sh installs it.
    wanted_version: PathBuf,
    log: EventLog,
    messages: mpsc::UnboundedReceiver<String>,
}

impl WorkerConnection {
    async fn open(&mut self) -> anyhow::Result<(BufReader<Stream>, Welcome)> {
        let opening = async {
            let stream = TcpStream::connect(self.server).await.context("the extension hub cannot be reached")?;
            stream.set_nodelay(true)?;
            let mut stream = self.tls.connect(ServerName::from(self.server.ip()), stream).await.context("the extension hub is not trusted")?;
            stream.write_all(format!("{}\n", self.hello).as_bytes()).await?;
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            (&mut stream).take(MAX_LINE).read_line(&mut line).await?;
            let answer: Value = serde_json::from_str(&line).context("the extension hub closed the connection")?;
            match answer["t"].as_str() {
                Some("welcome") => {
                    // An update asked for earlier is no longer wanted.
                    let _ = std::fs::remove_file(&self.wanted_version);
                    Ok((stream, serde_json::from_value::<Welcome>(answer)?))
                }
                Some("refused") => {
                    if let Some(version) = answer["wantedVersion"].as_str() {
                        std::fs::write(&self.wanted_version, version).context("cannot store the wanted version")?;
                    }
                    Err(anyhow::Error::new(Refused(answer["reason"].as_str().unwrap_or("The extension hub refused this worker").to_owned())))
                }
                _ => bail!("unexpected answer from the extension hub"),
            }
        };
        let (stream, welcome) = tokio::time::timeout(CONNECT_TIMEOUT, opening).await.context("the extension hub did not answer")??;
        while self.messages.try_recv().is_ok() {}
        self.link.connected.send_replace(true);
        Ok((stream, welcome))
    }

    async fn keep(mut self, stream: BufReader<Stream>) {
        let mut open = Some(stream);
        let mut failures = 0;
        loop {
            if let Some(stream) = open.take() {
                let error = self.serve(stream).await.err();
                self.link.broke();
                if self.link.closing.load(Ordering::Relaxed) { return; }
                self.log.event("extension-link-lost", json!({"error": error.map(|error| format!("{error:#}"))}));
            }
            tokio::time::sleep(RETRY[failures.min(RETRY.len() - 1)]).await;
            match self.open().await {
                Ok((stream, welcome)) => {
                    self.log.event("extension-link-restored", json!({"resumed": welcome.resumed}));
                    (open, failures) = (Some(stream), 0);
                }
                Err(error) => {
                    if failures == 0 || error.is::<Refused>() {
                        self.log.event("extension-link-failed", json!({"error": format!("{error:#}")}));
                    }
                    failures += 1;
                }
            }
        }
    }

    async fn serve(&mut self, stream: BufReader<Stream>) -> anyhow::Result<()> {
        let (read, mut write) = tokio::io::split(stream);
        let mut lines = BufReader::new(read);
        let mut pings = tokio::time::interval(PING);
        let (started, mut heard) = (Instant::now(), Instant::now());
        let mut watched = false;
        let mut line = Vec::new();
        loop {
            tokio::select! {
                read = lines.read_until(b'\n', &mut line) => {
                    ensure!(read? != 0 && line.ends_with(b"\n"), "the extension hub closed the connection");
                    ensure!(line.len() as u64 <= MAX_LINE, "oversized message from the extension hub");
                    heard = Instant::now();
                    let mut message: Value = serde_json::from_slice(&line).context("invalid message from the extension hub")?;
                    line.clear();
                    let id = message["id"].as_u64().unwrap_or(0);
                    match message["t"].as_str().unwrap_or("") {
                        "pong" => watched = message["watched"] == true,
                        "answer" => if let Some(waiting) = self.link.waiting.lock().expect("requests").remove(&id) {
                            let reply = match message["error"].as_str() {
                                Some(error) => Err(error.to_owned()),
                                None => Ok(message["ok"].take().to_string()),
                            };
                            let _ = waiting.send(reply);
                        },
                        "event" => if let Some(watcher) = self.link.watchers.lock().expect("watchers").get(&id) {
                            let reply = match message["error"].as_str() {
                                Some(error) => Err(anyhow::Error::msg(error.to_owned())),
                                None => Ok(message["value"].take().to_string()),
                            };
                            let _ = watcher.send(reply);
                        },
                        other => self.log.event("extension-link-message-ignored", json!({"type": other})),
                    }
                }
                Some(message) = self.messages.recv() => {
                    tokio::time::timeout(SILENT, write.write_all(format!("{message}\n").as_bytes())).await
                        .context("sending to the extension hub timed out")??;
                }
                _ = pings.tick() => {
                    ensure!(heard.elapsed() < SILENT, "the extension hub went silent");
                    let mut ping = serde_json::to_value((self.stats)(watched))?;
                    (ping["t"], ping["at"]) = ("ping".into(), (started.elapsed().as_secs_f64() * 1000.0).into());
                    tokio::time::timeout(SILENT, write.write_all(format!("{ping}\n").as_bytes())).await
                        .context("sending ping to the extension hub timed out")??;
                }
            }
        }
    }
}

/// Accepts exactly the server key the launcher trusts; the certificate around it is self-signed.
#[derive(Debug)]
struct Pinned {
    pin: Vec<u8>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(&self, end_entity: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime)
        -> Result<ServerCertVerified, rustls::Error> {
        let certificate = webpki::EndEntityCert::try_from(end_entity).map_err(|_| rustls::Error::General("invalid server certificate".into()))?;
        let key = ring::digest::digest(&ring::digest::SHA256, certificate.subject_public_key_info().as_ref());
        if key.as_ref() == self.pin { Ok(ServerCertVerified::assertion()) } else { Err(rustls::Error::General("the server's key changed".into())) }
    }

    fn verify_tls12_signature(&self, message: &[u8], certificate: &CertificateDer<'_>, signature: &rustls::DigitallySignedStruct)
        -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, certificate, signature, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], certificate: &CertificateDer<'_>, signature: &rustls::DigitallySignedStruct)
        -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, certificate, signature, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> { self.provider.signature_verification_algorithms.supported_schemes() }
}

/// `pin` is the SHA-256 of the server's public key in hex.
fn tls(pin: &str) -> anyhow::Result<tokio_rustls::TlsConnector> {
    let pin = hex::decode(pin).context("invalid server key")?;
    ensure!(pin.len() == 32, "invalid server key");
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned { pin, provider }))
        .with_no_client_auth();
    Ok(tokio_rustls::TlsConnector::from(Arc::new(config)))
}
