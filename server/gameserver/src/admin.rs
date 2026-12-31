//! Loopback admin console: `ok <json>` or `error <message>`; `watch` streams NDJSON events.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, bail, ensure};
use base64::Engine;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::WeakSender;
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
    "playlist-sync: refresh the playlists of every connected menu session",
    "help | status | sessions",
    "scoreboards: the live scoreboard of every match",
    "recordings [text]: the newest recorded matches, or those with this player name, profile ID, map, mode or match",
    "recordings-live: those of the running matches",
    "recording <name> <offset>: a part of a recording from this byte on, in Base64, with the recording's size and whether its match still runs",
    "watch: streams every event-log record as NDJSON until the connection closes",
    "state <session>: world and player state",
    "team <session|all> <alpha|bravo|none>: assign a team and synchronize the world",
    "teamsync <session>: resend the world's teams and teammate lists to every ready player",
    "send <session|all> <delimiter> [hex body]",
    "raw <session|all> <hex frames>",
    "ev <session|all> <event name|delimiter> [field ...]: fields id:<table index> guid:<32 hex> u: i: u16: u64: i64: \
     f: v:x,y,z b:0|1 s:<text> hex:<bytes>; GUIDs are announced first",
    "health <session|all> <0-100000>",
    "godmode <session|all> <on|off>: ignore gameplay damage",
    "ammo <session|all> <on|off>: reserve ammunition refills after every shot and reload",
    "botammo <session> <on|off>: the same for every bot in the session's match",
    "addbots <session> <count>: add bots to the session's match, or remove them with a negative count; at most 12 players a team",
    "bots <session> <kit|unlimited|charge|refill|heal|health|spawn> [arguments]: run that player command on every bot in the session's match",
    "botctl <session> list | <all|alpha|bravo|conn|name> <mode|move|use|kit|unlimited|charge|refill|heal|health|spawn|godmode|kill> [args]: inspect or control bots in the session's match",
    "fastmatch <session>: shorten pregame phases and set a 60-minute debug match",
    "kill <session|all>: set the player's health to zero",
    "heal <session|all>: restore the faction's full health",
    "charge <session|all> [0-2000]: set the ultimate meter, full by default",
    "unlimited <session|all> on|off: in a match, abilities and ultimates are ready again right after each use",
    "refill <session|all>: magazines (unless reloading), reserve ammunition and gadget",
    "spawn <session|all> [x y z [heading]]: respawn with full health and fresh equipment; by default at the Practice entry or the match team placement farthest from enemies",
    "timeleft <session|all> <seconds>: the time left; in a running match for every player in it",
    "score <session> <alpha> <bravo>: the running match's team scores",
    "bot <session|all> <agent kind> [x y z [heading]]: show a stand-in for another player (Season 3), beside the Practice entry by default",
    "mirror <session|all> [x y z]: show a stand-in that replays the player's own input this far from them, 3 0 0 by default (Season 3)",
    "redress <session|all>: give the other players' soldiers in this player's view their loadout again",
    "kick <session|all> [reason]",
    "close <session|all> <code>: close the connection with this QUIC application error code",
];

#[derive(Clone)]
pub struct Session {
    pub build: &'static Build,
    pub player: Player,
    pub address: SocketAddr,
    pub world: WorldKind,
    pub instance: u64,
    pub since: Instant,
    pub connection: quinn::Connection,
    /// Server event frames for runtime stream 2.
    pub outgoing: WeakSender<Outgoing>,
    pub game: WeakSender<Input>,
    /// Whether the connection was bad in its last measurement; none while there is too little to judge.
    pub strained: Option<bool>,
}

impl Session {
    fn describe(&self, id: usize) -> Value {
        json!({"id": id, "build": self.build.name, "appBuildId": self.build.app_build_id, "address": self.address.to_string(),
            "player": {"profile": self.player.profile, "name": self.player.name},
            "world": format!("{:?}", self.world).to_lowercase(), "instance": self.instance, "connectedSeconds": self.since.elapsed().as_secs()})
    }

    async fn run(&self, command: Command) -> anyhow::Result<Value> {
        let game = self.game.upgrade().context("session closed")?;
        let (answer, reply) = oneshot::channel();
        game.try_send(Input::Admin(command, answer)).map_err(|error| anyhow::anyhow!("session unavailable: {error}"))?;
        drop(game);
        reply.await.context("session closed")?
    }
}

#[derive(Default)]
pub struct Sessions(Mutex<HashMap<usize, Session>>);

impl Sessions {
    pub fn register(&self, conn: usize, session: Session) {
        self.0.lock().expect("admin sessions").insert(conn, session);
    }

    pub fn unregister(&self, conn: usize) {
        self.0.lock().expect("admin sessions").remove(&conn);
    }

    pub fn len(&self) -> usize { self.0.lock().expect("admin sessions").len() }

    pub fn measured(&self, conn: usize, strained: Option<bool>) {
        if let Some(session) = self.0.lock().expect("admin sessions").get_mut(&conn) { session.strained = strained; }
    }

    /// How many players' connections were measured and how many of those are bad.
    pub fn strain(&self) -> (usize, usize) {
        let sessions = self.0.lock().expect("admin sessions");
        let measured = sessions.values().filter_map(|session| session.strained);
        measured.fold((0, 0), |(count, bad), strained| (count + 1, bad + usize::from(strained)))
    }

    pub fn list(&self) -> Value {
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
        // A web page can reach loopback ports; its HTTP request must not run the body's lines as commands.
        ensure!(!http_request(&line), "HTTP request on the admin console");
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

/// `<METHOD> <target> HTTP/<version>`, the first line of every HTTP/1 request.
fn http_request(line: &str) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    matches!(words.as_slice(), [method, _, version]
        if method.bytes().all(|byte| byte.is_ascii_uppercase()) && version.starts_with("HTTP/"))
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
        "worlds": server.instances.status(),
        "practice": {"sessionMinutes": practice.session.as_secs() / 60, "loadoutChange": format!("{:?}", practice.loadout_change),
            "playersPerWorld": practice.players_per_world},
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
        ("scoreboards", []) => return Ok(server.instances.scoreboards()),
        ("recordings", words) => return Ok(recordings(server)?.find(&words.join(" "))),
        ("recordings-live", []) => return Ok(recordings(server)?.live()),
        ("recording", [name, offset]) => {
            let (recordings, name, offset) = (recordings(server)?, (*name).to_owned(), offset.parse().context("offset")?);
            let part = tokio::task::spawn_blocking(move || recordings.read(&name, offset)).await??;
            return Ok(json!({"size": part.size, "running": part.running, "data": base64::prelude::BASE64_STANDARD.encode(part.bytes)}));
        }
        ("playlist-sync", []) => {
            let sessions: Vec<_> = server.sessions.0.lock().expect("admin sessions").iter()
                .filter(|(_, s)| s.world == WorldKind::Menu).map(|(id, s)| (*id, s.clone())).collect();
            let mut answers = serde_json::Map::new();
            for (id, session) in sessions {
                let definitions = server.proxy.playlists(session.build).await?;
                answers.insert(id.to_string(), session.run(Command::Playlists(definitions)).await?);
            }
            return Ok(Value::Object(answers));
        }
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
                session.outgoing.upgrade().with_context(|| format!("session {id} closed"))?.try_send(("admin", frames.clone().into())).map_err(|error| anyhow::anyhow!("session {id} unavailable: {error}"))?;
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

fn recordings(server: &Server) -> anyhow::Result<Arc<crate::game::recording::Recordings>> {
    server.instances.recordings().context("this server records no matches; set MatchRecordingsMB in server.ini")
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
    fn http_request_lines_are_recognized() {
        assert!(http_request("POST / HTTP/1.1\r\n"));
        assert!(http_request("GET /status HTTP/1.0\n"));
        for line in ["status\n", "raw all 0a0b\n", "send all 17 0102\n", "kick 7\n"] {
            assert!(!http_request(line), "{line}");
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
