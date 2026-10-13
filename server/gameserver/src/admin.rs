//! Loopback admin console (tools/gs-admin.py), one command per line:
//! `sessions`, `send <delimiter> <hex body>`, `send-to <session> <delimiter> <hex body>`,
//! `raw <hex frames>`. Answers start with `ok` or `error`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, bail};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::UnboundedSender;

use crate::Server;
use crate::session::Outgoing;
use crate::wire::{hex, message};

type Sender = UnboundedSender<Outgoing>;

/// Live sessions by connection ID, for injecting server events.
#[derive(Default)]
pub struct Sessions(Mutex<HashMap<usize, Sender>>);

impl Sessions {
    pub fn register(&self, conn: usize, events: Sender) {
        self.0.lock().expect("admin sessions").insert(conn, events);
    }

    pub fn unregister(&self, conn: usize) {
        self.0.lock().expect("admin sessions").remove(&conn);
    }

    fn ids(&self) -> Vec<usize> {
        let mut ids: Vec<usize> = self.0.lock().expect("admin sessions").keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// One session, or all sessions when no target is given.
    fn targets(&self, target: Option<usize>) -> anyhow::Result<Vec<(usize, Sender)>> {
        let sessions = self.0.lock().expect("admin sessions");
        match target {
            Some(conn) => Ok(vec![(conn, sessions.get(&conn).cloned().context("session is not connected")?)]),
            None => Ok(sessions.iter().map(|(conn, sender)| (*conn, sender.clone())).collect()),
        }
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
            let (read, mut write) = socket.into_split();
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let answer = match command(line.trim(), &server) {
                    Ok(text) => format!("ok {text}\n"),
                    Err(error) => format!("error {error:#}\n"),
                };
                if write.write_all(answer.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
    }
}

fn command(line: &str, server: &Server) -> anyhow::Result<String> {
    let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
    let (target, verb, rest) = if verb == "send-to" {
        let (session, rest) = rest.split_once(' ').context("send-to needs a session and delimiter")?;
        (Some(session.parse::<usize>().context("session")?), "send", rest)
    } else {
        (None, verb, rest)
    };
    let frames = match verb {
        "sessions" => return Ok(format!("{:?}", server.sessions.ids())),
        "send" => {
            let (delimiter, body) = rest.split_once(' ').unwrap_or((rest, ""));
            message(delimiter.parse().context("delimiter")?, &hex::decode(body)?)
        }
        "raw" => hex::decode(rest)?,
        _ => bail!("unknown command {verb:?}"),
    };
    let targets = server.sessions.targets(target)?;
    anyhow::ensure!(!targets.is_empty(), "no connected session");
    for (conn, events) in &targets {
        events.send(("admin", frames.clone())).ok().with_context(|| format!("session {conn} closed"))?;
    }
    server.log.event("admin-sent", json!({"sessions": targets.len(),
        "sessionIds": targets.iter().map(|(conn, _)| conn).collect::<Vec<_>>(), "hex": hex::encode(&frames)}));
    Ok(format!("{} bytes to {} session(s)", frames.len(), targets.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targeted_events_reach_only_their_session() {
        let sessions = Sessions::default();
        let (menu, mut menu_events) = tokio::sync::mpsc::unbounded_channel();
        let (practice, mut practice_events) = tokio::sync::mpsc::unbounded_channel();
        sessions.register(20, practice);
        sessions.register(10, menu);
        assert_eq!(sessions.ids(), [10, 20]);
        for (_, sender) in sessions.targets(Some(20)).unwrap() {
            sender.send(("admin", vec![1, 2, 3])).unwrap();
        }
        assert_eq!(practice_events.try_recv().unwrap(), ("admin", vec![1, 2, 3]));
        assert!(menu_events.try_recv().is_err());
        assert!(sessions.targets(Some(30)).is_err());
        assert_eq!(sessions.targets(None).unwrap().len(), 2);
        sessions.unregister(10);
        assert_eq!(sessions.ids(), [20]);
    }
}
