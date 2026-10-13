mod admin;
mod background_log;
mod build;
mod eventlog;
mod events;
mod keel;
mod kx_x448;
mod loadout;
mod matchmaking;
mod match_info;
mod playlists;
mod practice;
mod protocol;
mod serializer;
mod session;
mod transport;
mod world_layers;
#[cfg(test)]
mod golden_tests;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use serde_json::json;

const DEFAULT_LISTENERS: &[&str] = &["season3=127.0.0.1:20002", "season2=127.0.0.1:20003"];

fn listener(arg: &str) -> anyhow::Result<(&'static build::Build, SocketAddr)> {
    let (build, address) = match arg.split_once('=') {
        Some((name, address)) => (build::find(name).with_context(|| format!("unknown client build {name}"))?, address),
        None => (&build::BETA, arg),
    };
    Ok((build, address.parse().with_context(|| format!("invalid bind address {address}"))?))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    matchmaking::configured_key()?;
    let mut args = std::env::args().skip(1);
    let log_dir = PathBuf::from(args.next().context("usage: xdefiant-gameserver <log-dir> [<build>=<address> ...]")?);
    let mut listeners = args.map(|arg| listener(&arg)).collect::<anyhow::Result<Vec<_>>>()?;
    if listeners.is_empty() {
        listeners = DEFAULT_LISTENERS.iter().map(|arg| listener(arg)).collect::<anyhow::Result<_>>()?;
    }

    if let Ok(filter) = std::env::var("XD_GAMESERVER_TRACE") {
        let trace_log = background_log::BackgroundLog::new(std::io::stderr(), "game-transport-log")?;
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
            .with_writer(move || trace_log.record())
            .with_ansi(false)
            .init();
    }
    let log = eventlog::EventLog::open(&log_dir)?;
    let mut endpoints = Vec::new();
    for (build, bind) in listeners {
        let endpoint = transport::server_endpoint(bind)?;
        log.event("listening", json!({"addr": bind.to_string(), "alpn": transport::KEEL_ALPN_STR,
            "build": build.name, "appBuildId": build.app_build_id, "protocolVersion": build.protocol_version}));
        let accept_log = log.clone();
        let accepting = endpoint.clone();
        tokio::spawn(async move {
            while let Some(incoming) = accepting.accept().await {
                tokio::spawn(keel::handle_incoming(incoming, build, accept_log.clone()));
            }
        });
        endpoints.push(endpoint);
    }
    if let Ok(admin_bind) = std::env::var("XD_GAMESERVER_ADMIN") {
        let admin_log = log.clone();
        tokio::spawn(async move {
            if let Err(error) = admin::serve(admin_bind, admin_log.clone()).await {
                admin_log.event("admin-failed", json!({"error": format!("{error:#}")}));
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
    log.event("stopped", json!({}));
    Ok(())
}
