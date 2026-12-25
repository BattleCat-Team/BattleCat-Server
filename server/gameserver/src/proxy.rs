//! The proxy's console admits players, follows lobbies and matches, and sends players back to the menu.

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, ensure};
use serde::Deserialize;

use crate::console::Console;
use crate::peer::Link;

const MAX_ANSWER: usize = 1024;
const MAX_PLAYLISTS: usize = 262_144;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Admission {
    pub session_id: String,
    pub game_session_id: String,
    name: String,
    pub r#match: Option<crate::game::match_world::Placement>,
}

/// The server's answer to a join it verified for a player's PC, which does not have the ticket key.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkedAdmission {
    #[serde(flatten)]
    admission: Admission,
    profile: String,
    purpose: String,
    matchmaking_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssuedToken {
    matchmaking_token: String,
}

/// What a lobby watch carries instead of a lobby once the player's match is allocated.
#[derive(Deserialize)]
struct Departure { depart: bool }

#[derive(Clone)]
pub struct Proxy {
    console: Console,
}

impl Proxy {
    pub fn new(address: SocketAddr) -> Self {
        Self { console: Console::Loopback { service: "proxy", address: address.to_string() } }
    }

    /// The proxy behind a player's link to the server.
    pub fn linked(link: Arc<Link>) -> Self {
        Self { console: Console::Link { service: "proxy", link } }
    }

    /// `profile` comes from the signed join ticket, never from the exit event.
    pub async fn return_to_menu(&self, profile: &str) -> anyhow::Result<()> {
        self.ask(&format!("menu {profile}")).await.map(drop)
    }

    /// Returns a player whose client has already left its match and waits for the next server.
    pub async fn return_departed(&self, profile: &str) -> anyhow::Result<()> {
        self.ask(&format!("menu-departed {profile}")).await.map(drop)
    }

    /// Re-issues a menu play token after a client left a stalled 0% menu load via changeServer.
    pub async fn recover_menu(&self, profile: &str) -> anyhow::Result<()> {
        self.ask(&format!("menu-recover {profile}")).await.map(drop)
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

    /// Admits a join whose leases only the server can verify.
    pub async fn admit_linked(&self, build: &'static crate::build::Build, join: &[u8]) -> anyhow::Result<(crate::tickets::Admission, Admission)> {
        let leases = crate::tickets::Leases::read(join)?;
        let LinkedAdmission { admission, profile, purpose, matchmaking_token } = serde_json::from_str(
            &self.console.ask(&format!("admit {} {} {}", leases.authentication, leases.ticket, build.app_build_id), MAX_ANSWER).await?)
            .context("invalid admission answer from the server")?;
        let player = crate::tickets::Player { profile, name: admission.name.clone() };
        Ok((crate::tickets::Admission::issued(build, leases.authentication, &purpose, player, matchmaking_token)?, admission))
    }

    /// A fresh matchmaking token for a player whose join the server verified.
    pub async fn matchmaking_token(&self, game_session: &str) -> anyhow::Result<String> {
        let issued: IssuedToken = serde_json::from_str(&self.ask(&format!("matchmaking-token {game_session}")).await?)?;
        Ok(issued.matchmaking_token)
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

    /// Experience earned so far in a match a player hosts, which the server pays out if their PC disappears.
    pub fn report_progress(&self, id: &str, players: serde_json::Value) {
        if let Console::Link { link, .. } = &self.console && link.is_connected() {
            link.send(serde_json::json!({"t": "progress", "match": id, "players": players}));
        }
    }

    pub async fn watch_lobby(&self, game_session: &str, build: &'static crate::build::Build, conn: usize,
        inputs: tokio::sync::mpsc::Sender<crate::game::instance::Input>) -> anyhow::Result<()> {
        let mut updates = self.console.watch_lobby(game_session).await?;
        while let Some(update) = updates.recv().await {
            let update = update?;
            if serde_json::from_str::<Departure>(&update).is_ok_and(|departure| departure.depart) {
                // The proxy sends the match once this watch ends, which is with the session.
                if build.events.change_server.is_none() || inputs.send(crate::game::instance::Input::Depart { conn }).await.is_err() {
                    return Ok(());
                }
                continue;
            }
            let snapshot: Option<crate::game::lobby::Snapshot> = serde_json::from_str(&update)?;
            if let Some(snapshot) = &snapshot { snapshot.validate(build)?; }
            if inputs.send(crate::game::instance::Input::Lobby { conn, snapshot }).await.is_err() { return Ok(()); }
        }
        Err(crate::console::Unreachable.into())
    }

    pub async fn playlists(&self, build: &crate::build::Build) -> anyhow::Result<Vec<crate::game::playlists::Definition>> {
        let definitions: Vec<crate::game::playlists::Definition> = serde_json::from_str(
            &self.console.ask(&format!("playlist-menu {}", build.app_build_id), MAX_PLAYLISTS).await?)?;
        ensure!(definitions.len() <= 64, "too many playlists");
        for p in &definitions { p.validate(build)?; }
        Ok(definitions)
    }

    async fn ask(&self, command: &str) -> anyhow::Result<String> {
        self.console.ask(command, MAX_ANSWER).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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

    /// A console that answers every connection with these lines and records what it was asked.
    async fn console(lines: &'static str) -> (Proxy, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = Proxy::new(listener.local_addr().unwrap());
        (proxy, tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut command = String::new();
            BufReader::new(read).read_line(&mut command).await.unwrap();
            write.write_all(lines.as_bytes()).await.unwrap();
            command
        }))
    }

    #[tokio::test]
    async fn a_lobby_watch_tells_the_player_to_leave_the_menu_in_builds_that_can() {
        for build in crate::build::all() {
            let (proxy, command) = console("ok null\nok {\"depart\":true}\n").await;
            let (inputs, mut received) = tokio::sync::mpsc::channel(4);
            let ended = proxy.watch_lobby("session", build, 7, inputs).await;
            assert!(command.await.unwrap().starts_with("lobby-watch session"));
            assert!(matches!(received.recv().await, Some(crate::game::instance::Input::Lobby { conn: 7, snapshot: None })));
            if build.events.change_server.is_some() {
                assert!(matches!(received.recv().await, Some(crate::game::instance::Input::Depart { conn: 7 })));
                assert!(ended.is_err(), "the watch stays until the proxy or the session ends it");
            } else {
                assert!(received.recv().await.is_none());
                assert!(ended.is_ok(), "the ended watch lets the proxy send the match");
            }
        }
    }

    #[tokio::test]
    async fn a_departed_player_is_returned_with_time_to_settle() {
        let (proxy, command) = console("ok {\"games\":1,\"channel\":11}\n").await;
        proxy.return_departed("12345678-1234-5678-9012-345678901234").await.unwrap();
        assert_eq!(command.await.unwrap(), "menu-departed 12345678-1234-5678-9012-345678901234\n");
    }

    #[tokio::test]
    async fn a_stalled_menu_load_requests_recovery_for_the_verified_profile() {
        let (proxy, command) = console("ok {\"channel\":11}\n").await;
        proxy.recover_menu("12345678-1234-5678-9012-345678901234").await.unwrap();
        assert_eq!(command.await.unwrap(), "menu-recover 12345678-1234-5678-9012-345678901234\n");
    }
}
