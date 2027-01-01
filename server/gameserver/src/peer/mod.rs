//! Runs the game server on a player's PC: its own menu and Practice, and matches it hosts for others. The
//! launcher starts it before the game:
//!
//! `battlecat-gameserver peer --server <host:port> --key <sha-256 hex> --build <client build> --data <folder>
//! --log <folder> [--no-hosting]` with the launcher's session in BATTLECAT_ACCESS_TOKEN.
//!
//! It prints `ready <json>` once the game can start, or `failed <reason>`. The launcher then writes
//! `game <process id>`, and the program ends with that process.

mod frames;
mod link;
mod network;
mod path;
mod process;
mod stun;

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use serde_json::json;

use crate::backend::Backend;
use crate::config::Config;
use crate::eventlog::EventLog;
use crate::proxy::Proxy;
pub use link::{Link, WorkerStats};
use network::{Event, Network};

/// Players in a match hosted here move on to their menus before the world goes away.
const FAREWELL: Duration = Duration::from_secs(6);
const CONNECTIVITY_WAIT: Duration = Duration::from_secs(4);
const KEPT_LOGS: usize = 5;
/// The player's menu and Practice, and the matches hosted here, of which an old one may still be ending.
const MAX_WORLDS: usize = 8;
/// Records of every game message, which a busy match would fill the player's disk with.
const VERBOSE: &[&str] = &["sent-event", "client-event", "stream-data", "datagram", "client-message", "sent-raw"];

struct Options {
    server: String,
    key: String,
    build: String,
    data: PathBuf,
    log: PathBuf,
    allow_hosting: bool,
}

impl Options {
    fn parse(arguments: impl Iterator<Item = String>) -> anyhow::Result<Self> {
        let (mut values, mut allow_hosting) = (HashMap::new(), true);
        let mut arguments = arguments;
        while let Some(name) = arguments.next() {
            if name == "--no-hosting" { allow_hosting = false; continue; }
            let known = name.strip_prefix("--").filter(|name| matches!(*name, "server" | "key" | "build" | "data" | "log"))
                .with_context(|| format!("unknown option {name}"))?.to_owned();
            values.insert(known, arguments.next().with_context(|| format!("{name} needs a value"))?);
        }
        let mut take = |name: &str| values.remove(name).with_context(|| format!("--{name} is missing"));
        Ok(Self { server: take("server")?, key: take("key")?, build: take("build")?, data: take("data")?.into(), log: take("log")?.into(), allow_hosting })
    }
}

pub async fn run(arguments: impl Iterator<Item = String>) -> anyhow::Result<()> {
    match Box::pin(serve(arguments)).await {
        Ok(()) => Ok(()),
        Err(error) => {
            // The launcher shows this to the player.
            println!("failed {}", format!("{error:#}").replace(['\r', '\n'], " "));
            Err(error)
        }
    }
}

async fn serve(arguments: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let options = Options::parse(arguments)?;
    let token = std::env::var("BATTLECAT_ACCESS_TOKEN").ok().filter(|token| !token.is_empty()).context("BATTLECAT_ACCESS_TOKEN is not set")?;
    let test_nat = std::env::var("BATTLECAT_P2P_TEST_NAT").ok().map(|nat| nat.parse().context("BATTLECAT_P2P_TEST_NAT")).transpose()?;
    let commands = process::stdin_lines();

    let missing = crate::load_data(&options.data)?;
    let build = crate::build::all().iter().find(|build| build.app_build_id == options.build).with_context(|| format!("unknown game version {}", options.build))?;
    let maps = build.matchmaking.maps.iter().filter(|map| map.loading.is_some() && !missing.contains(&format!("{}/{}", build.name, map.key)))
        .map(|map| map.key.clone()).collect::<Vec<_>>();
    discard_old_logs(&options.log);
    let log = EventLog::open(&session_folder(&options.log))?.without(VERBOSE);

    let server = tokio::net::lookup_host(&options.server).await.ok().and_then(|mut found| found.find(SocketAddr::is_ipv4))
        .with_context(|| format!("the server {} cannot be found", options.server))?;
    let endpoint = crate::keel::server_endpoint((Ipv4Addr::LOCALHOST, 0).into())?;
    let game_server = endpoint.local_addr()?;
    let mut network = Network::start(server, game_server, test_nat, log.clone()).await?;
    let connectivity = tokio::time::timeout(CONNECTIVITY_WAIT, async {
        loop { if let Some(Event::Connectivity(found)) = network.events.recv().await { return found; } }
    }).await.context("cannot find out how this PC is connected")?;

    let identity = link::Identity { token, build: options.build.clone(), game_port: game_server.port(), tunnel_port: network.tunnel_port,
        allow_hosting: options.allow_hosting, maps: maps.clone() };
    let nat = connectivity.nat.name();
    let (link, welcome) = Link::connect(server, &options.key, identity, connectivity, network.commands.clone(), log.clone()).await?;
    let mut config = Config::read(&|name| welcome.rules.get(name).filter(|value| !value.is_empty()).cloned())?;
    // Developers can reach this PC's own admin console.
    config.admin = std::env::var("BATTLECAT_P2P_ADMIN").ok();
    let world = crate::Server::new(config, None, MAX_WORLDS, Backend::linked(link.clone()), Proxy::linked(link.clone()), log.clone(),
        None, vec![(build, game_server)]);
    // Only this PC reaches this endpoint.
    world.accept(endpoint.clone(), build, crate::keel::address_check::Mode::Off);
    world.serve_admin();

    let events = link.clone();
    tokio::spawn(async move {
        while let Some(event) = network.events.recv().await {
            match event {
                Event::Path { path, state, trip } => events.send(json!({"t": "path", "path": crate::wire::hex::encode(&path), "state": state.name(),
                    "rtt": trip.map(|trip| trip.as_secs_f64() * 1000.0)})),
                Event::Connectivity(connectivity) => events.connectivity_changed(connectivity),
            }
        }
    });
    log.event("peer-ready", json!({"build": build.name, "gamePort": game_server.port(), "nat": nat, "maps": maps.len(), "allowHosting": options.allow_hosting}));
    println!("ready {}", json!({"gamePort": game_server.port(), "nat": nat, "maps": maps.len()}));

    let reason = game_ended(commands).await;
    log.event("peer-stopping", json!({"reason": reason}));
    let hosting = world.sessions.len();
    link.quit().await;
    if hosting != 0 {
        let gone = async { while world.sessions.len() != 0 { tokio::time::sleep(Duration::from_millis(100)).await; } };
        let _ = tokio::time::timeout(FAREWELL, gone).await;
    }
    endpoint.close(0u32.into(), b"shutdown");
    let _ = tokio::time::timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
    log.event("stopped", json!({}));
    Ok(())
}

/// Waits until the game the launcher names has ended, or the launcher left without naming one.
async fn game_ended(mut commands: tokio::sync::mpsc::UnboundedReceiver<String>) -> String {
    while let Some(command) = commands.recv().await {
        let Some(id) = command.strip_prefix("game ").and_then(|id| id.trim().parse().ok()) else { continue };
        return match process::ended(id).await {
            Ok(()) => "the game closed".to_owned(),
            Err(error) => format!("the game cannot be watched: {error:#}"),
        };
    }
    "the launcher closed before the game started".to_owned()
}

fn session_folder(logs: &Path) -> PathBuf {
    let time = humantime::format_rfc3339_seconds(std::time::SystemTime::now()).to_string().replace(':', "-");
    logs.join(format!("session-{time}-{}", std::process::id()))
}

/// Keeps the last few sessions. Failing to tidy up never stops the game.
fn discard_old_logs(logs: &Path) {
    let Ok(entries) = std::fs::read_dir(logs) else { return };
    let mut sessions: Vec<PathBuf> = entries.flatten().map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("session-"))).collect();
    sessions.sort();
    let old = sessions.len().saturating_sub(KEPT_LOGS - 1);
    for session in &sessions[..old] { let _ = std::fs::remove_dir_all(session); }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_name_everything_the_launcher_must_give() {
        let parse = |text: &str| Options::parse(text.split(' ').map(str::to_owned));
        let options = parse("--server play.example:11007 --key ab --build main_1963 --data d --log l --no-hosting").unwrap();
        assert_eq!((options.server.as_str(), options.build.as_str(), options.allow_hosting), ("play.example:11007", "main_1963", false));
        assert!(parse("--server a:1 --key ab --build b --data d --log l").unwrap().allow_hosting);
        for text in ["--server a:1 --key ab --build b --data d", "--server", "--other x", "server"] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn only_the_last_sessions_logs_stay() {
        let logs = std::env::temp_dir().join(format!("battlecat-peer-logs-{}", std::process::id()));
        for index in 0..8 { std::fs::create_dir_all(logs.join(format!("session-2026-01-0{index}"))).unwrap(); }
        std::fs::create_dir_all(logs.join("other")).unwrap();
        discard_old_logs(&logs);
        let mut left: Vec<_> = std::fs::read_dir(&logs).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["other", "session-2026-01-04", "session-2026-01-05", "session-2026-01-06", "session-2026-01-07"]);
        std::fs::remove_dir_all(&logs).unwrap();
    }
}
