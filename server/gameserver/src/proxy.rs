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
pub struct Admission {
    pub session_id: String,
    pub game_session_id: String,
    name: String,
    pub r#match: Option<crate::game::match_world::Placement>,
}

#[derive(Clone)]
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

    pub async fn return_with_party(&self, game_session: &str, profile: &str) -> anyhow::Result<()> {
        self.ask(&format!("menu-party {game_session} {profile}")).await.map(drop)
    }

    pub async fn admit(&self, authentication: &str, player: &crate::tickets::Player, build: &str) -> anyhow::Result<Admission> {
        let admitted: Admission = serde_json::from_str(&self.ask(&format!("admit {authentication} {} {build}", player.profile)).await?)
            .context("invalid admission answer from the proxy")?;
        ensure!(admitted.name == player.name, "the proxy player does not match the join ticket");
        ensure!(crate::tickets::profile_id(&admitted.session_id) && !admitted.session_id.is_empty(), "invalid proxy session ID");
        ensure!(crate::tickets::profile_id(&admitted.game_session_id) && !admitted.game_session_id.is_empty(), "invalid proxy game session ID");
        Ok(admitted)
    }

    pub async fn check_booster_queue(&self, game_session: &str, profile: &str) -> anyhow::Result<()> {
        self.ask(&format!("booster-queue {game_session} {profile}")).await.map(drop)
    }

    pub async fn vote(&self, game_session: &str, vote: &crate::game::lobby::Vote) -> anyhow::Result<()> {
        self.ask(&format!("lobby-vote {game_session} {} {} {}", vote.map.to_guid(), vote.mode.to_guid(), vote.item_index)).await.map(drop)
    }

    pub async fn report_match(&self, game_session: &str, id: &str, state: &str) -> anyhow::Result<()> {
        self.ask(&format!("match-report {game_session} {id} {state}")).await.map(drop)
    }

    pub async fn report_match_joinable(&self, id: &str, joinable: bool) -> anyhow::Result<()> {
        self.ask(&format!("match-joinable {id} {}", if joinable { "1" } else { "0" })).await.map(drop)
    }

    pub async fn watch_lobby(&self, game_session: &str, build: &'static crate::build::Build, conn: usize,
        inputs: tokio::sync::mpsc::Sender<crate::game::instance::Input>) -> anyhow::Result<()> {
        let mut stream = tokio::time::timeout(TIMEOUT, TcpStream::connect(self.address)).await??;
        stream.write_all(format!("lobby-watch {game_session}\n").as_bytes()).await?;
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            (&mut reader).take(262_145).read_line(&mut line).await?;
            ensure!(line.len() <= 262_144 && line.ends_with('\n'), "incomplete or oversized lobby update");
            let value = line.strip_prefix("ok ").context("proxy refused the lobby watcher")?;
            let snapshot: Option<crate::game::lobby::Snapshot> = serde_json::from_str(value)?;
            if let Some(snapshot) = &snapshot { snapshot.validate(build)?; }
            if inputs.send(crate::game::instance::Input::Lobby { conn, snapshot }).await.is_err() { return Ok(()); }
        }
    }

    pub async fn playlists(&self, build: &crate::build::Build) -> anyhow::Result<Vec<crate::game::playlists::Definition>> {
        let definitions: Vec<crate::game::playlists::Definition> = serde_json::from_str(
            &self.exchange(&format!("playlist-menu {}", build.app_build_id), 262_144).await?)?;
        ensure!(definitions.len() <= 64, "too many playlists");
        for p in &definitions { p.validate(build)?; }
        Ok(definitions)
    }

    async fn ask(&self, command: &str) -> anyhow::Result<String> {
        self.exchange(command, MAX_ANSWER).await
    }

    async fn exchange(&self, command: &str, maximum: u64) -> anyhow::Result<String> {
        let exchange = async {
            let mut stream = TcpStream::connect(self.address).await?;
            stream.write_all(format!("{command}\n").as_bytes()).await?;
            let mut line = String::new();
            BufReader::new(stream.take(maximum + 1)).read_line(&mut line).await?;
            ensure!(line.len() as u64 <= maximum && line.ends_with('\n'), "incomplete or oversized proxy answer");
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
            (format!("ok {{\"sessionId\":\"{PROFILE}\",\"gameSessionId\":\"{PROFILE}\",\"name\":\"Player\"}}\n"), true),
            (format!("ok {{\"sessionId\":\"{PROFILE}\",\"gameSessionId\":\"{PROFILE}\",\"name\":\"Other\"}}\n"), false),
            ("ok {\"sessionId\":\"bad\",\"name\":\"Player\"}\n".into(), false),
            ("ok {}\n".into(), false), ("error Invalid game-server session\n".into(), false),
            (format!("ok {{\"sessionId\":\"{PROFILE}\",\"gameSessionId\":\"{PROFILE}\",\"name\":\"Player\"}}"), false),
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
