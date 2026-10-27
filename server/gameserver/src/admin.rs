//! Loopback admin console for the control panel (server/panel) and tools/gs-admin.py.
//! One command per line (`help` lists them); each answer is one line, `ok <json>` or
//! `error <message>`. After `watch`, the connection streams every event-log record as NDJSON.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::{UnboundedSender, WeakUnboundedSender};
use tokio::sync::oneshot;

use crate::Server;
use crate::build::Build;
use crate::game::Input;
use crate::game::admin::Command;
use crate::game::world::WorldKind;
use crate::session::Outgoing;
use crate::tickets::Player;
use crate::wire::{hex, message};

/// Hex payloads of the largest events fit; longer lines close the connection.
const MAX_LINE: u64 = 1 << 20;

const HELP: &[&str] = &[
    "help | status | sessions",
    "watch: streams every event-log record as NDJSON until the connection closes",
    "state <session>: world and player state",
    "send <session|all> <delimiter> [hex body]",
    "raw <session|all> <hex frames>",
    "ev <session|all> <event name|delimiter> [field ...]: fields id:<table index> guid:<32 hex> u: i: u16: u64: i64: \
     f: v:x,y,z b:0|1 s:<text> hex:<bytes>; GUIDs are announced first",
    "health <session|all> <0-100000>",
    "kill <session|all>: set the player's health to zero",
    "heal <session|all>: restore the faction's full health",
    "refill <session|all>: magazines (unless reloading), reserve ammunition and gadget",
    "spawn <session|all> [x y z [heading]]: respawn with full health and fresh equipment, at the Practice entry by default",
    "timeleft <session|all> <seconds>: the match's time left",
    "kick <session|all> [reason]",
    "close <session|all> <code>: close the connection with this QUIC application error code",
];

/// A connected session as the admin console reaches it.
#[derive(Clone)]
pub struct Session {
    pub build: &'static Build,
    /// The player the proxy's join ticket named.
    pub player: Option<Player>,
    pub address: SocketAddr,
    pub world: WorldKind,
    pub since: Instant,
    pub connection: quinn::Connection,
    /// Server event frames for runtime stream 2.
    pub outgoing: UnboundedSender<Outgoing>,
    /// The game task, which ends with the connection.
    pub game: WeakUnboundedSender<Input>,
}

impl Session {
    fn describe(&self, id: usize) -> Value {
        json!({"id": id, "build": self.build.name, "appBuildId": self.build.app_build_id, "address": self.address.to_string(),
            "player": self.player.as_ref().map(|player| json!({"profile": player.profile, "name": player.name})),
            "world": format!("{:?}", self.world).to_lowercase(), "connectedSeconds": self.since.elapsed().as_secs()})
    }

    async fn run(&self, command: Command) -> anyhow::Result<Value> {
        let game = self.game.upgrade().context("session closed")?;
        let (answer, reply) = oneshot::channel();
        game.send(Input::Admin(command, answer)).ok().context("session closed")?;
        drop(game);
        reply.await.context("session closed")?
    }
}

/// Live sessions by connection ID.
#[derive(Default)]
pub struct Sessions(Mutex<HashMap<usize, Session>>);

impl Sessions {
    pub fn register(&self, conn: usize, session: Session) {
        self.0.lock().expect("admin sessions").insert(conn, session);
    }

    pub fn unregister(&self, conn: usize) {
        self.0.lock().expect("admin sessions").remove(&conn);
    }

    fn list(&self) -> Value {
        let sessions = self.0.lock().expect("admin sessions");
        let mut ids: Vec<_> = sessions.keys().copied().collect();
        ids.sort_unstable();
        ids.iter().map(|id| sessions[id].describe(*id)).collect()
    }

    /// The session with this ID, or every session for `all`.
    fn targets(&self, target: &str) -> anyhow::Result<Vec<(usize, Session)>> {
        let sessions = self.0.lock().expect("admin sessions");
        if target == "all" {
            ensure!(!sessions.is_empty(), "no connected session");
            let mut all: Vec<_> = sessions.iter().map(|(id, session)| (*id, session.clone())).collect();
            all.sort_unstable_by_key(|(id, _)| *id);
            return Ok(all);
        }
        let id = target.parse::<usize>().ok().with_context(|| format!("{target:?} is neither a session ID nor all"))?;
        Ok(vec![(id, sessions.get(&id).cloned().with_context(|| format!("session {id} is not connected"))?)])
    }
}

pub async fn serve(bind: String, server: Arc<Server>) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(&bind).await.with_context(|| format!("admin bind {bind}"))?;
    anyhow::ensure!(listener.local_addr()?.ip().is_loopback(), "the admin console only listens on loopback");
    server.log.event("admin-listening", json!({"addr": bind}));
    loop {
        let (socket, _) = listener.accept().await?;
        let server = server.clone();
        tokio::spawn(async move {
            if let Err(error) = client(socket, &server).await {
                server.log.event("admin-client-closed", json!({"error": format!("{error:#}")}));
            }
        });
    }
}

async fn client(socket: tokio::net::TcpStream, server: &Server) -> anyhow::Result<()> {
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    loop {
        let mut line = String::new();
        if (&mut reader).take(MAX_LINE).read_line(&mut line).await? == 0 {
            return Ok(());
        }
        ensure!(line.ends_with('\n'), "admin command exceeds {MAX_LINE} bytes");
        if line.trim() == "watch" {
            write.write_all(b"ok {\"watching\":true}\n").await?;
            return watch(write, server).await;
        }
        let answer = match command(line.trim(), server).await {
            Ok(value) => format!("ok {value}\n"),
            Err(error) => format!("error {error:#}\n"),
        };
        write.write_all(answer.as_bytes()).await?;
    }
}

async fn watch(mut write: OwnedWriteHalf, server: &Server) -> anyhow::Result<()> {
    let mut records = server.log.watch();
    loop {
        let record = match records.recv().await {
            Ok(record) => record,
            Err(RecvError::Lagged(skipped)) => json!({"event": "admin-watch-skipped", "records": skipped}).to_string().into(),
            Err(RecvError::Closed) => return Ok(()),
        };
        write.write_all(format!("{record}\n").as_bytes()).await?;
    }
}

fn status(server: &Server) -> Value {
    let practice = &server.config.practice;
    json!({
        "uptimeSeconds": server.started.elapsed().as_secs(),
        "sessions": server.sessions.0.lock().expect("admin sessions").len(),
        "listeners": server.listeners.iter().map(|(build, address)| json!({"build": build.name,
            "appBuildId": build.app_build_id, "address": address.to_string()})).collect::<Vec<_>>(),
        "practice": {"sessionMinutes": practice.session.as_secs() / 60, "loadoutChange": format!("{:?}", practice.loadout_change)},
    })
}

/// What a session command does, validated before its targets are looked up.
#[derive(Debug)]
enum Action {
    Frames(Vec<u8>),
    Kick(String),
    Close(u32),
    Game(Command),
}

/// The frames of `send` and `raw`.
fn frames(verb: &str, args: &[&str]) -> anyhow::Result<Vec<u8>> {
    Ok(match (verb, args) {
        ("send", [delimiter, body @ ..]) if body.len() <= 1 => {
            message(delimiter.parse().context("delimiter")?, &hex::decode(body.first().unwrap_or(&""))?)
        }
        ("raw", [frames]) => hex::decode(frames)?,
        _ => bail!("wrong arguments for {verb}; see help"),
    })
}

async fn command(line: &str, server: &Server) -> anyhow::Result<Value> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let Some((&verb, args)) = words.split_first() else { bail!("empty command; see help") };
    match (verb, args) {
        ("help", []) => return Ok(json!(HELP)),
        ("status", []) => return Ok(status(server)),
        ("sessions", []) => return Ok(server.sessions.list()),
        _ => {}
    }
    let (target, action) = session_command(verb, args)?;
    let targets = server.sessions.targets(target)?;
    let ids: Vec<usize> = targets.iter().map(|(id, _)| *id).collect();
    if verb != "state" {
        server.log.event("admin-command", json!({"command": line, "sessions": ids}));
    }
    match action {
        Action::Frames(frames) => {
            for (id, session) in &targets {
                session.outgoing.send(("admin", frames.clone())).ok().with_context(|| format!("session {id} closed"))?;
            }
            Ok(json!({"bytes": frames.len(), "sessions": ids}))
        }
        Action::Kick(reason) => {
            for (_, session) in &targets {
                session.connection.close(0u32.into(), reason.as_bytes());
            }
            Ok(json!({"sessions": ids}))
        }
        Action::Close(code) => {
            for (_, session) in &targets {
                session.connection.close(code.into(), &[]);
            }
            Ok(json!({"sessions": ids, "code": code}))
        }
        Action::Game(command) => {
            if target != "all" {
                return targets[0].1.run(command).await;
            }
            let mut answers = serde_json::Map::new();
            for (id, session) in &targets {
                let answer = session.run(command.clone()).await.unwrap_or_else(|error| json!({"error": format!("{error:#}")}));
                answers.insert(id.to_string(), answer);
            }
            Ok(Value::Object(answers))
        }
    }
}

/// Game commands are recognized by the same parser that validates their arguments.
fn session_command<'a>(verb: &str, words: &[&'a str]) -> anyhow::Result<(&'a str, Action)> {
    let (target, args) = match words.split_first() {
        Some((target, args)) => (Some(*target), args),
        None => (None, &[][..]),
    };
    let action = match verb {
        "send" | "raw" => Action::Frames(frames(verb, args)?),
        "kick" => Action::Kick(args.join(" ")),
        "close" => match args {
            [code] => Action::Close(code.parse().with_context(|| format!("invalid close code {code:?}"))?),
            _ => bail!("close needs one code; see help"),
        },
        _ => Action::Game(Command::parse(verb, args)?.with_context(|| format!("unknown command {verb:?}; see help"))?),
    };
    Ok((target.with_context(|| format!("{verb} needs a session ID or all; see help"))?, action))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_and_raw_frame_their_payloads() {
        assert_eq!(frames("send", &["17", "0102"]).unwrap(), message(17, &[1, 2]));
        assert_eq!(frames("send", &["17"]).unwrap(), message(17, &[]));
        assert_eq!(frames("raw", &["0a0b"]).unwrap(), [0x0a, 0x0b]);
        for (verb, args) in [("send", &[][..]), ("send", &["x", "00"]), ("send", &["70000", "00"]), ("send", &["1", "0", "1"]),
            ("raw", &["zz"]), ("raw", &[])] {
            assert!(frames(verb, args).is_err(), "{verb} {args:?}");
        }
    }

    #[test]
    fn unknown_targets_are_rejected() {
        let sessions = Sessions::default();
        assert!(sessions.targets("all").is_err(), "no connected session");
        assert!(sessions.targets("7").is_err());
        assert!(sessions.targets("seven").is_err());
    }

    #[test]
    fn console_routes_kill_and_heal_to_the_game_task() {
        assert!(matches!(session_command("kill", &["7"]).unwrap(), ("7", Action::Game(Command::Kill))));
        assert!(matches!(session_command("heal", &["all"]).unwrap(), ("all", Action::Game(Command::Heal))));
        assert!(matches!(session_command("health", &["7", "0"]).unwrap(), ("7", Action::Game(Command::Health(0)))));
        for (verb, args) in [("kill", &[][..]), ("heal", &[]), ("kill", &["7", "now"]), ("heal", &["7", "100"])] {
            assert!(session_command(verb, args).is_err(), "{verb} {args:?}");
        }
        assert_eq!(session_command("noSuchCommand", &["7"]).unwrap_err().to_string(), "unknown command \"noSuchCommand\"; see help");
    }
}
