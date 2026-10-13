//! XDefiant Revival game server: one Keel/QUIC listener per supported client build.
//!
//! Layers: `wire` (Snowdrop codec) -> `keel` (QUIC transport and handshake) -> `session`
//! (per-connection streams and tasks) -> `game` (worlds, events and game rules).

/// Decodes `test/fixtures/<name>.hex`.
#[cfg(test)]
macro_rules! fixture {
    ($name:literal) => {
        $crate::wire::hex::decode(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/test/fixtures/", $name, ".hex")))
            .expect("fixture hex")
    };
}

mod admin;
mod build;
mod config;
mod eventlog;
mod game;
#[cfg(test)]
mod golden_tests;
mod keel;
mod session;
mod tickets;
mod wire;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use serde_json::json;

use crate::config::Config;
use crate::eventlog::{BackgroundLog, EventLog};

/// State shared by every listener and connection.
pub struct Server {
    pub config: Config,
    pub log: EventLog,
    pub sessions: admin::Sessions,
}

const USAGE: &str = "usage: xdefiant-gameserver <log-dir> [<build>=<address> ...]";
const DEFAULT_LISTENERS: &[&str] = &["season3=127.0.0.1:20002", "season2=127.0.0.1:20003"];

fn listener(arg: &str) -> anyhow::Result<(&'static build::Build, SocketAddr)> {
    let (name, address) = arg.split_once('=').with_context(|| format!("{arg}: {USAGE}"))?;
    let build = build::find(name).with_context(|| format!("unknown client build {name}"))?;
    Ok((build, address.parse().with_context(|| format!("invalid bind address {address}"))?))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = Config::from_env()?;
    let mut args = std::env::args().skip(1);
    let log_dir = PathBuf::from(args.next().context(USAGE)?);
    let mut listeners = args.map(|arg| listener(&arg)).collect::<anyhow::Result<Vec<_>>>()?;
    if listeners.is_empty() {
        listeners = DEFAULT_LISTENERS.iter().map(|arg| listener(arg)).collect::<anyhow::Result<_>>()?;
    }

    if let Some(filter) = &config.trace {
        let trace_log = BackgroundLog::new(std::io::stderr(), "game-transport-log")?;
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_writer(move || trace_log.record())
            .with_ansi(false)
            .init();
    }
    let server = Arc::new(Server { config, log: EventLog::open(&log_dir)?, sessions: Default::default() });

    let mut endpoints = Vec::new();
    for (build, bind) in listeners {
        let endpoint = keel::server_endpoint(bind)?;
        server.log.event("listening", json!({"addr": bind.to_string(), "alpn": keel::ALPN, "build": build.name,
            "appBuildId": build.app_build_id, "protocolVersion": build.protocol_version}));
        let (accepting, server) = (endpoint.clone(), server.clone());
        tokio::spawn(async move {
            while let Some(incoming) = accepting.accept().await {
                tokio::spawn(keel::serve_connection(incoming, build, server.clone()));
            }
        });
        endpoints.push(endpoint);
    }
    if let Some(bind) = server.config.admin.clone() {
        let server = server.clone();
        tokio::spawn(async move {
            if let Err(error) = admin::serve(bind, server.clone()).await {
                server.log.event("admin-failed", json!({"error": format!("{error:#}")}));
            }
        });
    }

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
