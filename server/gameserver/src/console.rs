//! How this program asks the backend and the proxy: over their loopback consoles next to them, or over a
//! player's link to the server. Either way a request is one line and the answer is JSON or an error.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::peer::Link;

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_LOBBY: u64 = 262_144;

#[derive(Clone)]
pub enum Console {
    Loopback { service: &'static str, address: String },
    Link { service: &'static str, link: Arc<Link> },
}

/// The server could not be asked; this says nothing about the request itself.
#[derive(Debug)]
pub struct Unreachable;

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("the server cannot be reached") }
}

impl std::error::Error for Unreachable {}

impl Console {
    pub async fn ask(&self, command: &str, maximum: usize) -> anyhow::Result<String> {
        let (service, address) = match self {
            Self::Link { service, link } => return link.ask(service, command).await,
            Self::Loopback { service, address } => (service, address),
        };
        let exchange = async {
            let mut stream = TcpStream::connect(address).await?;
            stream.write_all(format!("{command}\n").as_bytes()).await?;
            let mut line = String::new();
            BufReader::new(stream.take(maximum as u64 + 1)).read_line(&mut line).await?;
            ensure!(line.len() <= maximum && line.ends_with('\n'), "incomplete or oversized {service} answer");
            anyhow::Ok(line)
        };
        let line = tokio::time::timeout(TIMEOUT, exchange).await
            .with_context(|| format!("the {service} console at {address} did not answer"))?
            .with_context(|| format!("{service} console at {address}"))?;
        match line.trim_end().split_once(' ') {
            Some(("ok", value)) => Ok(value.to_owned()),
            Some(("error", message)) => bail!("{message}"),
            _ => bail!("invalid answer from the {service} console: {:?}", line.trim_end()),
        }
    }

    /// The player's lobby as JSON, now and after every change, until an error ends it.
    pub async fn watch_lobby(&self, game_session: &str) -> anyhow::Result<UnboundedReceiver<anyhow::Result<String>>> {
        let address = match self {
            Self::Link { link, .. } => return Ok(link.watch_lobby(game_session).await),
            Self::Loopback { address, .. } => address,
        };
        let mut stream = tokio::time::timeout(TIMEOUT, TcpStream::connect(address)).await??;
        stream.write_all(format!("lobby-watch {game_session}\n").as_bytes()).await?;
        let (updates, receiver) = unbounded_channel();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stream);
            loop {
                let next = async {
                    let mut line = String::new();
                    (&mut reader).take(MAX_LOBBY + 1).read_line(&mut line).await?;
                    ensure!(line.len() as u64 <= MAX_LOBBY && line.ends_with('\n'), "incomplete or oversized lobby update");
                    Ok(line.strip_prefix("ok ").context("proxy refused the lobby watcher")?.to_owned())
                };
                let update = tokio::select! { update = next => update, () = updates.closed() => return };
                let ended = update.is_err();
                if updates.send(update).is_err() || ended { return; }
            }
        });
        Ok(receiver)
    }
}
