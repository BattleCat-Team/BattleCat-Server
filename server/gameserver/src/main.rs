//! BattleCat game server: one Keel/QUIC listener per supported client build.

#[cfg(test)]
macro_rules! fixture {
    ($name:literal) => {
        $crate::wire::hex::decode(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/test/fixtures/", $name, ".hex")))
            .expect("fixture hex")
    };
}

mod admin;
mod backend;
mod build;
mod config;
mod console;
mod content;
mod eventlog;
mod game;
#[cfg(test)]
mod golden_tests;
mod keel;
mod netcode;
mod peer;
mod proxy;
mod session;
mod tickets;
mod wire;
mod worker;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;
use serde_json::json;

use crate::config::{Config, Local};
use crate::eventlog::{BackgroundLog, DEDICATED_ROTATED_FILES, EventLog};
use crate::keel::address_check::{AddressCheck, Mode};

pub struct Server {
    pub config: Config,
    /// Verifies joins here; without it the server does.
    pub matchmaking_key: Option<[u8; 32]>,
    pub backend: backend::Backend,
    pub proxy: proxy::Proxy,
    pub log: EventLog,
    pub sessions: admin::Sessions,
    pub instances: Arc<game::instance::Instances>,
    pub started: Instant,
    pub listeners: Vec<(&'static build::Build, SocketAddr)>,
}

impl Server {
    fn new(config: Config, matchmaking_key: Option<[u8; 32]>, max_worlds: usize, backend: backend::Backend, proxy: proxy::Proxy, log: EventLog,
        recordings: Option<game::recording::Recordings>,
        listeners: Vec<(&'static build::Build, SocketAddr)>) -> Arc<Self> {
        let instances = Arc::new(game::instance::Instances::new(max_worlds, config.tick_rate, config.hit_checks)
            .with_noclip_lock(config.noclip_lock)
            .with_bots(config.bots)
            .with_bot_xp_multiplier(config.bot_xp_multiplier)
            .with_collision_improvements(config.collision_improvements)
            .with_lag_compensation(config.lag_compensation)
            .with_netcode_debug(config.netcode_debug)
            .with_recordings(recordings)
            .with_backend(backend.clone())
            .with_proxy(proxy.clone()));
        Arc::new(Self { instances, backend, proxy, config, matchmaking_key, log, sessions: Default::default(), started: Instant::now(), listeners })
    }

    fn accept(self: &Arc<Self>, endpoint: quinn::Endpoint, build: &'static build::Build, address_check: Mode) {
        let server = self.clone();
        let mut check = AddressCheck::new(address_check);
        tokio::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                let Some(incoming) = check.admit(incoming, &server.log) else { continue };
                tokio::spawn(keel::serve_connection(incoming, build, server.clone()));
            }
        });
    }

    fn serve_admin(self: &Arc<Self>) {
        let Some(bind) = self.config.admin.clone() else { return };
        let server = self.clone();
        tokio::spawn(async move {
            if let Err(error) = admin::serve(bind, server.clone()).await {
                server.log.event("admin-failed", json!({"error": format!("{error:#}")}));
            }
        });
    }
}

const USAGE: &str = "usage: battlecat-gameserver <log-dir> <build>=<address> ... | battlecat-gameserver peer <options> | battlecat-gameserver worker <options>";

fn listener(arg: &str) -> anyhow::Result<(&'static build::Build, SocketAddr)> {
    let (name, address) = arg.split_once('=').with_context(|| format!("{arg}: {USAGE}"))?;
    let build = build::find(name).with_context(|| format!("unknown client build {name}"))?;
    Ok((build, address.parse().with_context(|| format!("invalid bind address {address}"))?))
}

/// Reads the game's data once; returns the maps without collision.
fn load_data(data: &Path) -> anyhow::Result<Vec<String>> {
    build::load(data)?;
    content::load(data)?;
    for build in build::all() { content::check_build(build)?; }
    game::progression::load(data)?;
    let missing_collision = game::collision::load(data)?;
    game::navigation::load(data)?;
    Ok(missing_collision)
}

fn open_recordings(log_dir: &Path, log: &EventLog) -> anyhow::Result<Option<game::recording::Recordings>> {
    config::recordings(log_dir)?.map(|(directory, limit)| game::recording::Recordings::open(directory, limit, log.clone())).transpose()
        .context("cannot keep match recordings")
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("peer") { return peer::run(std::env::args().skip(2)).await; }
    if std::env::args().nth(1).as_deref() == Some("worker") { return worker::run(std::env::args().skip(2)).await; }
    // Map names in the settings refer to the game content, so it is read first.
    let missing_collision = load_data(&PathBuf::from(std::env::var_os("XD_DATA_DIR").context("XD_DATA_DIR is not set")?))?;
    if std::env::args().nth(1).as_deref() == Some("simulate") {
        return game::instance::sim::run_cli(std::env::args().skip(2));
    }
    if std::env::args().nth(1).as_deref() == Some("audit-navigation") {
        return game::instance::sim::audit_navigation(std::env::args().skip(2));
    }
    let (config, local) = (Config::read(&config::environment)?, Local::from_env()?);
    let address_check = Mode::parse(config::environment("XD_ADDRESS_CHECK").as_deref())?;
    let mut args = std::env::args().skip(1);
    let log_dir = PathBuf::from(args.next().context(USAGE)?);
    let listeners = args.map(|arg| listener(&arg)).collect::<anyhow::Result<Vec<_>>>()?;
    anyhow::ensure!(!listeners.is_empty(), USAGE);

    if let Some(filter) = &config.trace {
        let trace_log = BackgroundLog::new(std::io::stderr(), "game-transport-log")?;
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_writer(move || trace_log.record())
            .with_ansi(false)
            .init();
    }
    let log = EventLog::open_keeping(&log_dir, DEDICATED_ROTATED_FILES)?;
    let server = Server::new(config, local.matchmaking_key, local.max_worlds, backend::Backend::new(local.backend),
        proxy::Proxy::new(local.proxy), log.clone(), open_recordings(&log_dir, &log)?, listeners.clone());
    if !missing_collision.is_empty() {
        server.log.event("collision-missing", json!({"maps": missing_collision}));
    }
    let mut endpoints = Vec::new();
    for (build, bind) in listeners {
        let endpoint = keel::server_endpoint(bind)?;
        server.log.event("listening", json!({"addr": bind.to_string(), "alpn": keel::ALPN, "build": build.name,
            "appBuildId": build.app_build_id, "protocolVersion": build.protocol_version}));
        server.accept(endpoint.clone(), build, address_check);
        endpoints.push(endpoint);
    }
    server.serve_admin();

    tokio::signal::ctrl_c().await?;
    for endpoint in &endpoints {
        endpoint.close(0u32.into(), b"shutdown");
    }
    for endpoint in &endpoints {
        endpoint.wait_idle().await;
    }
    server.log.event("stopped", json!({}));
    Ok(())
}
