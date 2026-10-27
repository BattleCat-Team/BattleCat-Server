//! The proxy's loopback console returns a verified player from Practice to the menu.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ANSWER: u64 = 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Admission {
    session_id: String,
    name: String,
}

pub struct Proxy {
    address: SocketAddr,
}

impl Proxy {
    pub fn new(address: SocketAddr) -> Self {
        Self { address }
    }

    /// `profile` comes from the signed join ticket, never from the exit event.
    pub async fn return_to_menu(&self, profile: &str) -> anyhow::Result<()> {
        self.ask(&format!("menu {profile}")).await.map(drop)
    }

    pub async fn admit(&self, authentication: &str, player: &crate::tickets::Player, build: &str) -> anyhow::Result<String> {
        let admitted: Admission = serde_json::from_str(&self.ask(&format!("admit {authentication} {} {build}", player.profile)).await?)
            .context("invalid admission answer from the proxy")?;
        ensure!(admitted.name == player.name, "the proxy player does not match the join ticket");
        ensure!(crate::tickets::profile_id(&admitted.session_id) && !admitted.session_id.is_empty(), "invalid proxy session ID");
        Ok(admitted.session_id)
    }

    async fn ask(&self, command: &str) -> anyhow::Result<String> {
        let exchange = async {
            let mut stream = TcpStream::connect(self.address).await?;
            stream.write_all(format!("{command}\n").as_bytes()).await?;
            let mut line = String::new();
            BufReader::new(stream.take(MAX_ANSWER + 1)).read_line(&mut line).await?;
            ensure!(line.len() as u64 <= MAX_ANSWER && line.ends_with('\n'), "incomplete or oversized proxy answer");
            anyhow::Ok(line)
        };
        let line = tokio::time::timeout(TIMEOUT, exchange).await
            .with_context(|| format!("the proxy console at {} did not answer", self.address))?
            .with_context(|| format!("proxy console at {}", self.address))?;
        match line.trim_end().split_once(' ') {
            Some(("ok", value)) => Ok(value.to_owned()),
            Some(("error", message)) => bail!("{message}"),
            _ => bail!("invalid answer from the proxy console: {:?}", line.trim_end()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn admission_requires_a_current_matching_profile_and_a_complete_answer() {
        const PROFILE: &str = "12345678-1234-5678-9012-345678901234";
        let player = crate::tickets::Player { profile: PROFILE.into(), name: "Player".into() };
        for (answer, succeeds) in [
            (format!("ok {{\"sessionId\":\"{PROFILE}\",\"name\":\"Player\"}}\n"), true),
            (format!("ok {{\"sessionId\":\"{PROFILE}\",\"name\":\"Other\"}}\n"), false),
            ("ok {\"sessionId\":\"bad\",\"name\":\"Player\"}\n".into(), false),
            ("ok {}\n".into(), false), ("error Invalid game-server session\n".into(), false),
            (format!("ok {{\"sessionId\":\"{PROFILE}\",\"name\":\"Player\"}}"), false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy = Proxy::new(listener.local_addr().unwrap());
            let task = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut command = String::new();
                BufReader::new(read).read_line(&mut command).await.unwrap();
                write.write_all(answer.as_bytes()).await.unwrap();
                command
            });
            assert_eq!(proxy.admit("authentication", &player, "main_1963").await.is_ok(), succeeds);
            assert_eq!(task.await.unwrap(), format!("admit authentication {PROFILE} main_1963\n"));
        }
    }

    #[tokio::test]
    async fn menu_commands_use_the_verified_profile_and_propagate_proxy_errors() {
        for (answer, succeeds) in [("ok {\"games\":1,\"channel\":11}\n", true),
            ("error No Practice assignment for this player\n", false), ("unexpected\n", false), ("ok {}", false)] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy = Proxy::new(listener.local_addr().unwrap());
            let task = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut command = String::new();
                BufReader::new(read).read_line(&mut command).await.unwrap();
                write.write_all(answer.as_bytes()).await.unwrap();
                command
            });
            let result = proxy.return_to_menu("12345678-1234-5678-9012-345678901234").await;
            assert_eq!(result.is_ok(), succeeds, "{answer:?}: {result:?}");
            if answer.starts_with("error ") {
                assert_eq!(result.unwrap_err().to_string(), "No Practice assignment for this player");
            }
            assert_eq!(task.await.unwrap(), "menu 12345678-1234-5678-9012-345678901234\n");
        }
    }
}
