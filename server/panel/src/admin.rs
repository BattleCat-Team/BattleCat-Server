//! Reconnecting command and event-log clients for the loopback consoles.

use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use eframe::egui;
use serde_json::Value;

/// The consoles' addresses; XD_GAMESERVER_ADMIN and XD_BACKEND_CONSOLE override them as in
/// server/config.cjs.
const ADDRESS: &str = "127.0.0.1:20099";
const BACKEND_ADDRESS: &str = "127.0.0.1:20098";
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    Status,
    Sessions,
    State(u64),
    Console,
    /// A button's command, described for the activity list.
    Action(String),
    /// Backend console: the player list, one player's categories, and a change to them.
    Players,
    Summary(String),
    /// The matches the anti-cheat flagged of one player.
    Flags(String),
    /// One player's recent chat messages, from the proxy.
    Chat(String),
    Inventory(String),
    Matches,
    Scoreboards,
    WorkerScoreboards,
    MatchAction,
    PlaylistAction,
    PlaylistSync,
    RewardsTrack,
    RewardsItems,
    RewardsSave,
    RemoteMaxPlayers,
    RemoteBypassRoles,
    RemoteHostingModes,
    RemoteXpEvents,
    RemoteUnlocks,
    RemoteMatchmaking,
    Extensions,
    WorkerSessions,
    /// The recorded matches that this command finds.
    Recordings(String),
}

pub struct Answer {
    pub purpose: Purpose,
    pub result: Result<Value, String>,
}

pub struct Admin {
    requests: Sender<(Purpose, String)>,
    backend: Sender<(Purpose, String)>,
    proxy: Sender<(Purpose, String)>,
    answers: Receiver<Answer>,
    records: Receiver<Value>,
}

impl Admin {
    pub fn start(ctx: &egui::Context) -> Result<Self, String> {
        let address = |name: &str, default: &str| -> Result<SocketAddr, String> {
            let text = std::env::var(name).unwrap_or_else(|_| default.to_owned());
            text.parse().map_err(|_| format!("{name}={text} is not an IP address and port"))
        };
        let proxy_address = address("XD_PROXY_CONSOLE", "127.0.0.1:20097")?;
        let (address, backend_address) = (address("XD_GAMESERVER_ADMIN", ADDRESS)?, address("XD_BACKEND_CONSOLE", BACKEND_ADDRESS)?);
        let (requests, queue) = mpsc::channel();
        let (backend, backend_queue) = mpsc::channel();
        let (proxy, proxy_queue) = mpsc::channel();
        let (answer_sender, answers) = mpsc::channel();
        let (record_sender, records) = mpsc::channel();
        let (repaint, sender) = (ctx.clone(), answer_sender.clone());
        thread::Builder::new().name("admin-commands".into())
            .spawn(move || commands(address, "game server", queue, sender, repaint)).expect("admin thread");
        let repaint = ctx.clone();
        let sender = answer_sender.clone();
        thread::Builder::new().name("match-commands".into())
            .spawn(move || commands(proxy_address, "proxy", proxy_queue, sender, repaint)).expect("proxy thread");
        let repaint = ctx.clone();
        thread::Builder::new().name("backend-commands".into())
            .spawn(move || commands(backend_address, "backend", backend_queue, answer_sender, repaint)).expect("backend thread");
        let repaint = ctx.clone();
        thread::Builder::new().name("admin-watch".into())
            .spawn(move || watch(address, record_sender, repaint)).expect("watch thread");
        Ok(Self { requests, backend, proxy, answers, records })
    }

    /// Queues a command; a line break would end it early, so it becomes a space.
    pub fn send(&self, purpose: Purpose, command: &str) {
        let _ = self.requests.send((purpose, command.replace(['\r', '\n'], " ")));
    }

    pub fn send_backend(&self, purpose: Purpose, command: &str) {
        let _ = self.backend.send((purpose, command.replace(['\r', '\n'], " ")));
    }

    pub fn send_proxy(&self, purpose: Purpose, command: &str) {
        let _ = self.proxy.send((purpose, command.replace(['\r', '\n'], " ")));
    }

    pub fn answers(&self) -> impl Iterator<Item = Answer> + '_ {
        self.answers.try_iter()
    }

    pub fn records(&self) -> impl Iterator<Item = Value> + '_ {
        self.records.try_iter()
    }
}

type Connection = (TcpStream, BufReader<TcpStream>);

fn connect(address: SocketAddr) -> io::Result<Connection> {
    let stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)?;
    stream.set_nodelay(true)?;
    let reader = BufReader::new(stream.try_clone()?);
    Ok((stream, reader))
}

fn commands(address: SocketAddr, label: &str, queue: Receiver<(Purpose, String)>, answers: Sender<Answer>, ctx: egui::Context) {
    let mut connection = None;
    for (purpose, command) in queue {
        let result = match exchange(&mut connection, address, &command) {
            Ok(line) => parse(&line),
            Err(error) => {
                connection = None;
                Err(format!("{label} not reachable: {error}"))
            }
        };
        if answers.send(Answer { purpose, result }).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

fn exchange(connection: &mut Option<Connection>, address: SocketAddr, command: &str) -> io::Result<String> {
    let (stream, reader) = match connection {
        Some(connection) => connection,
        None => {
            let opened = connect(address)?;
            opened.0.set_read_timeout(Some(ANSWER_TIMEOUT))?;
            connection.insert(opened)
        }
    };
    stream.write_all(format!("{command}\n").as_bytes())?;
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(line)
}

/// `ok <json>` or `error <message>`.
fn parse(line: &str) -> Result<Value, String> {
    let line = line.trim_end();
    if let Some(error) = line.strip_prefix("error ") {
        return Err(error.to_owned());
    }
    let json = line.strip_prefix("ok ").ok_or_else(|| format!("unexpected answer {line:?}"))?;
    serde_json::from_str(json).map_err(|error| format!("unreadable answer: {error}"))
}

fn watch(address: SocketAddr, records: Sender<Value>, ctx: egui::Context) {
    loop {
        if let Ok((mut stream, mut reader)) = connect(address)
            && stream.write_all(b"watch\n").is_ok()
        {
            let mut line = String::new();
            let watching = reader.read_line(&mut line).is_ok() && parse(&line).is_ok();
            line.clear();
            while watching && reader.read_line(&mut line).is_ok_and(|read| read > 0) {
                if let Ok(record) = serde_json::from_str::<Value>(&line) {
                    if records.send(record).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
                line.clear();
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_json_or_errors() {
        assert_eq!(parse("ok {\"bytes\":3}\n").unwrap()["bytes"], 3);
        assert_eq!(parse("error session 7 is not connected\n").unwrap_err(), "session 7 is not connected");
        assert!(parse("hello").is_err());
        assert!(parse("ok {").is_err());
    }
}
