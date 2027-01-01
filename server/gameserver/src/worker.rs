//! Official Extension VPS worker mode.
//!
//! Runs a dedicated regional game server on a community-provided VPS under BattleCat team SSH
//! control, connecting back to Main's Extension Hub over pinned TLS:
//!
//! `battlecat-gameserver worker --hub <host:port> --key <sha256-hex> --id <id> --region <region>
//!   --label <label> --public-address <ip-or-host> [--ping-port 20001] [--max-worlds 256]
//!   [--data <dir>] [--log <dir>] <build>=<bind-addr> ...`
//!
//! Secret is passed via `--secret <secret>` or `XD_EXTENSION_SECRET` (preferred).

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use serde_json::json;
use tokio::net::TcpListener;

use crate::backend::Backend;
use crate::build::Build;
use crate::config::Config;
use crate::eventlog::{BackgroundLog, EventLog};
use crate::peer::{Link, WorkerStats};
use crate::proxy::Proxy;

const DEFAULT_PING_PORT: u16 = 20001;
const DEFAULT_MAX_WORLDS: usize = 256;
const SHUTDOWN_WAIT: Duration = Duration::from_secs(6);

struct WorkerOptions {
    hub: String,
    key: String,
    secret: String,
    id: String,
    region: String,
    label: String,
    public_address: String,
    ping_port: u16,
    max_worlds: usize,
    log: PathBuf,
    listeners: Vec<(&'static Build, SocketAddr)>,
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

impl WorkerOptions {
    fn parse(mut args: impl Iterator<Item = String>) -> anyhow::Result<Self> {
        let mut flags: HashMap<String, String> = HashMap::new();
        let mut raw_listeners = Vec::new();
        while let Some(arg) = args.next() {
            if let Some(name) = arg.strip_prefix("--") {
                let value = args.next().with_context(|| format!("--{name} needs a value"))?;
                flags.insert(name.to_owned(), value);
            } else {
                raw_listeners.push(arg);
            }
        }
        let get = |flag: &str, env: &str| flags.get(flag).cloned().or_else(|| env_var(env));
        let require = |flag: &str, env: &str| get(flag, env).with_context(|| format!("--{flag} (or {env}) is required"));

        let data = PathBuf::from(require("data", "XD_DATA_DIR")?);
        let log = PathBuf::from(get("log", "XD_LOG_DIR").unwrap_or_else(|| "logs".into()));
        let hub = require("hub", "XD_EXTENSION_HUB")?;
        let key = require("key", "XD_EXTENSION_KEY")?;
        let secret = require("secret", "XD_EXTENSION_SECRET")?;
        let id = require("id", "XD_EXTENSION_ID")?;
        let region = require("region", "XD_EXTENSION_REGION")?;
        let label = get("label", "XD_EXTENSION_LABEL").unwrap_or_else(|| region.clone());
        let public_address = require("public-address", "XD_EXTENSION_PUBLIC_ADDRESS")?;
        let ping_port = match get("ping-port", "XD_EXTENSION_PING_PORT") {
            Some(v) => v.parse::<u16>().context("invalid ping port")?,
            None => DEFAULT_PING_PORT,
        };
        ensure!(ping_port != 0, "ping port must be 1..=65535");
        let max_worlds = match get("max-worlds", "XD_GAMESERVER_MAX_WORLDS") {
            Some(v) => v.parse::<usize>().context("invalid max-worlds")?,
            None => DEFAULT_MAX_WORLDS,
        };
        ensure!((1..=100_000).contains(&max_worlds), "max-worlds must be 1..=100000");

        if raw_listeners.is_empty() {
            if let Some(port) = env_var("XD_SEASON2_PORT") { raw_listeners.push(format!("season2=0.0.0.0:{port}")); }
            if let Some(port) = env_var("XD_SEASON3_PORT") { raw_listeners.push(format!("season3=0.0.0.0:{port}")); }
        }
        ensure!(!raw_listeners.is_empty(), "provide at least one <build>=<bind-addr> listener (e.g. season3=0.0.0.0:20003)");

        let missing = crate::load_data(&data)?;
        let mut listeners = Vec::with_capacity(raw_listeners.len());
        for raw in raw_listeners {
            let (name, addr) = raw.split_once('=').with_context(|| format!("invalid listener {raw}; expected <build>=<addr:port>"))?;
            let build = crate::build::find(name).with_context(|| format!("unknown client build {name}"))?;
            let bind: SocketAddr = addr.parse().with_context(|| format!("invalid bind address {addr}"))?;
            listeners.push((build, bind));
        }
        let _ = missing;

        Ok(Self { hub, key, secret, id, region, label, public_address, ping_port, max_worlds, log, listeners })
    }
}

pub async fn run(arguments: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let options = WorkerOptions::parse(arguments)?;
    // This machine's own setting, so that it can differ per node.
    let address_check = crate::keel::address_check::Mode::parse(env_var("XD_ADDRESS_CHECK").as_deref())?;
    std::fs::create_dir_all(&options.log).with_context(|| format!("cannot create log directory {}", options.log.display()))?;
    let log = EventLog::open(&options.log)?;

    let hub_addr = tokio::net::lookup_host(&options.hub).await
        .with_context(|| format!("cannot resolve extension hub {}", options.hub))?
        .find(SocketAddr::is_ipv4)
        .with_context(|| format!("no IPv4 address for extension hub {}", options.hub))?;

    // Bind TCP ping responder so launchers can measure exact 1-RTT latency to this extension VPS.
    let ping_bind: SocketAddr = (Ipv4Addr::UNSPECIFIED, options.ping_port).into();
    let ping_listener = TcpListener::bind(ping_bind).await
        .with_context(|| format!("cannot bind extension TCP ping port {ping_bind}"))?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = ping_listener.accept().await {
            drop(stream);
        }
    });
    log.event("extension-ping-listening", json!({"addr": ping_bind.to_string()}));

    let mut endpoints_map = serde_json::Map::new();
    for (build, bind) in &options.listeners {
        endpoints_map.insert(build.app_build_id.to_owned(), json!(bind.port()));
    }
    let version = env_var("BATTLECAT_VERSION").unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    // Tells the hub a broken link from a restart, which loses every world.
    let mut run = [0; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut run).expect("the system random source");
    let hello = json!({
        "run": crate::wire::hex::encode(&run),
        "t": "hello",
        "protocol": 1,
        "secret": options.secret,
        "id": options.id,
        "region": options.region,
        "label": options.label,
        "publicAddress": options.public_address,
        "pingPort": options.ping_port,
        "endpoints": endpoints_map,
        "maxWorlds": options.max_worlds,
        "version": version,
    });

    // Live world/player counters updated once `Server` is constructed.
    let server_slot: Arc<std::sync::Mutex<Option<Arc<crate::Server>>>> = Arc::new(std::sync::Mutex::new(None));
    let stats_slot = server_slot.clone();
    let stats = Arc::new(move |watched: bool| {
        let guard = stats_slot.lock().expect("server slot");
        guard.as_ref().map_or_else(WorkerStats::default, |server| {
            let (measured, strained) = server.sessions.strain();
            WorkerStats { worlds: server.instances.count(), players: server.sessions.len(), measured, strained,
                scoreboards: watched.then(|| server.instances.scoreboards()), sessions: watched.then(|| server.sessions.list()) }
        })
    });

    let (link, welcome) = Link::connect_worker(hub_addr, &options.key, hello, stats, options.log.join("wanted-version"), log.clone()).await
        .context("failed to connect to main extension hub")?;
    let mut config = Config::read(&|name| welcome.rules.get(name).filter(|v| !v.is_empty()).cloned())?;
    if let Some(admin) = env_var("XD_GAMESERVER_ADMIN") {
        config.admin = Some(admin);
    }
    if let Some(trace) = &config.trace {
        let trace_log = BackgroundLog::new(std::io::stderr(), "game-transport-log")?;
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(trace))
            .with_writer(move || trace_log.record())
            .with_ansi(false)
            .try_init();
    }

    let server = crate::Server::new(
        config,
        None,
        options.max_worlds,
        Backend::linked(link.clone()),
        Proxy::linked(link.clone()),
        log.clone(),
        crate::open_recordings(&options.log, &log)?,
        options.listeners.clone(),
    );
    *server_slot.lock().expect("server slot") = Some(server.clone());

    let mut quic_endpoints = Vec::new();
    for (build, bind) in &options.listeners {
        let endpoint = crate::keel::server_endpoint(*bind)?;
        log.event("extension-listening", json!({
            "id": options.id,
            "region": options.region,
            "addr": bind.to_string(),
            "build": build.name,
            "appBuildId": build.app_build_id,
        }));
        server.accept(endpoint.clone(), build, address_check);
        quic_endpoints.push(endpoint);
    }
    server.serve_admin();
    eprintln!(
        "BattleCat Extension Worker '{}' ({}) ready -> hub {} (ping :{}, builds: {})",
        options.id,
        options.region,
        options.hub,
        options.ping_port,
        options.listeners.iter().map(|(b, a)| format!("{}={}", b.name, a.port())).collect::<Vec<_>>().join(", "),
    );

    if let Err(error) = tokio::signal::ctrl_c().await {
        bail!("signal handler failed: {error}");
    }
    log.event("extension-stopping", json!({"id": options.id}));
    link.quit().await;
    let gone = async {
        while server.sessions.len() != 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let _ = tokio::time::timeout(SHUTDOWN_WAIT, gone).await;
    for endpoint in quic_endpoints {
        endpoint.close(0u32.into(), b"shutdown");
        let _ = tokio::time::timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
    }
    Ok(())
}
