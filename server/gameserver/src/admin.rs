//! Loopback commands: sessions, send <delimiter> <hex>, send-to <session> <delimiter> <hex>, raw <hex>.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, bail};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::eventlog::{EventLog, hex};
use crate::protocol;

pub type EventSender = tokio::sync::mpsc::UnboundedSender<(&'static str, Vec<u8>)>;

fn sessions() -> &'static Mutex<HashMap<usize, EventSender>> {
    static SESSIONS: OnceLock<Mutex<HashMap<usize, EventSender>>> = OnceLock::new();
    SESSIONS.get_or_init(Default::default)
}

pub fn register(id: usize, events: EventSender) {
    sessions().lock().expect("admin sessions").insert(id, events);
}

pub fn unregister(id: usize) {
    sessions().lock().expect("admin sessions").remove(&id);
}

pub async fn serve(bind: String, log: EventLog) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(&bind).await.with_context(|| format!("admin bind {bind}"))?;
    anyhow::ensure!(listener.local_addr()?.ip().is_loopback(), "the admin console only listens on loopback");
    log.event("admin-listening", json!({"addr": bind}));
    loop {
        let (socket, _) = listener.accept().await?;
        let log = log.clone();
        tokio::spawn(async move {
            let (read, mut write) = socket.into_split();
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let answer = match command(line.trim(), &log) {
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

fn parse_hex(text: &str) -> anyhow::Result<Vec<u8>> {
    let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    anyhow::ensure!(digits.len() % 2 == 0, "odd number of hex digits");
    (0..digits.len()).step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).context("invalid hex"))
        .collect()
}

fn command(line: &str, log: &EventLog) -> anyhow::Result<String> {
    let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
    let (target, verb, rest) = if verb == "send-to" {
        let (session, rest) = rest.split_once(' ').context("send-to needs a session and delimiter")?;
        (Some(session.parse::<usize>().context("session")?), "send", rest)
    } else {
        (None, verb, rest)
    };
    let bytes = match verb {
        "sessions" => {
            let ids: Vec<usize> = sessions().lock().expect("admin sessions").keys().copied().collect();
            return Ok(format!("{ids:?}"));
        }
        "send" => {
            let (delimiter, body) = rest.split_once(' ').unwrap_or((rest, ""));
            let delimiter: u16 = delimiter.parse().context("delimiter")?;
            protocol::message(delimiter, &parse_hex(body)?)
        }
        "raw" => parse_hex(rest)?,
        _ => bail!("unknown command {verb:?}"),
    };
    let targets: Vec<(usize, EventSender)> = {
        let sessions = sessions().lock().expect("admin sessions");
        select_targets(&sessions, target)?
    };
    anyhow::ensure!(!targets.is_empty(), "no connected session");
    for (id, events) in &targets {
        events.send(("admin", bytes.clone())).ok().with_context(|| format!("session {id} closed"))?;
    }
    log.event("admin-sent", json!({"sessions": targets.len(),
        "sessionIds": targets.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        "hex": hex(&bytes)}));
    Ok(format!("{} bytes to {} session(s)", bytes.len(), targets.len()))
}

fn select_targets(sessions: &HashMap<usize, EventSender>, target: Option<usize>) -> anyhow::Result<Vec<(usize, EventSender)>> {
    match target {
        Some(id) => Ok(vec![(id, sessions.get(&id).cloned().context("session is not connected")?)]),
        None => Ok(sessions.iter().map(|(id, tx)| (*id, tx.clone())).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targeted_event_does_not_reach_the_menu_connection() {
        let (menu, mut menu_events) = tokio::sync::mpsc::unbounded_channel();
        let (practice, mut practice_events) = tokio::sync::mpsc::unbounded_channel();
        let sessions = HashMap::from([(10, menu), (20, practice)]);
        for (_, sender) in select_targets(&sessions, Some(20)).unwrap() {
            sender.send(("admin", vec![1, 2, 3])).unwrap();
        }
        assert_eq!(practice_events.try_recv().unwrap(), ("admin", vec![1, 2, 3]));
        assert!(menu_events.try_recv().is_err());
        assert!(select_targets(&sessions, Some(30)).is_err());
        assert_eq!(select_targets(&sessions, None).unwrap().len(), 2);
    }
}
