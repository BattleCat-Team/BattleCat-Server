//! Handshake on stream 1, bootstrap/output on stream 2, ordered input from streams 2..4.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use serde_json::json;
use tokio::sync::mpsc::{Receiver, Sender, channel};

use crate::Server;
use crate::admin;
use crate::backend::outfit_key;
use crate::build::Build;
use crate::eventlog::EventLog;
use crate::game::world::World;
use crate::game::{Choice, ClientEvent, Game, Input};
use crate::keel::{self, KeepOpen, handshake::GameStream};
use crate::tickets::Admission;
use crate::wire::{FrameReader, Message, hex};

/// A named server event frame queued for stream 2 (the name only labels the log).
pub type Outgoing = (&'static str, Vec<u8>);

const RUNTIME_STREAMS: [u16; 3] = [2, 3, 4];
const QUEUE_CAPACITY: usize = 32;
const SESSION_CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// Runtime streams 3 and 4 are announced with this byte (live-verified; meaning unknown).
const RUNTIME_STREAM_ANNOUNCEMENT: [u8; 1] = [0x80];

pub async fn run(connection: quinn::Connection, build: &'static Build, server: Arc<Server>) {
    let conn = connection.stable_id();
    if let Err(error) = serve(&connection, build, &server).await {
        server.log.event("session-ended", json!({"conn": conn, "reason": format!("{error:#}")}));
    }
    server.sessions.unregister(conn);
    connection.close(0u32.into(), b"session ended");
}

async fn serve(connection: &quinn::Connection, build: &'static Build, server: &Arc<Server>) -> anyhow::Result<()> {
    let (config, log) = (&server.config, &server.log);
    let conn = connection.stable_id();
    let mut game_stream = GameStream::open(connection, log.clone()).await?;
    let join = game_stream.accept_join(build).await?;
    let admission = Admission::verify(build, &join, &config.matchmaking_key)?;
    let session = server.proxy.admit(admission.authentication(), &admission.player, &build.app_build_id).await?;
    let profile = admission.player.profile.clone();
    server.backend.check_session(&session, &profile, &build.app_build_id).await?;
    let player = server.backend.player(&profile, &build.app_build_id).await?;
    let world = World::for_join(admission.practice, config);
    log.event("world-selected", json!({"conn": conn, "practice": admission.practice,
        "player": &admission.player.name}));
    game_stream.complete_join().await?;

    if !config.runtime_delay.is_zero() {
        log.event("runtime-stream-delay", json!({"conn": conn, "milliseconds": config.runtime_delay.as_millis() as u64}));
        tokio::time::sleep(config.runtime_delay).await;
    }

    let (outgoing, outgoing_queue) = channel::<Outgoing>(QUEUE_CAPACITY);
    let (events, event_queue) = channel::<Input>(QUEUE_CAPACITY);
    server.sessions.register(conn, admin::Session { build, player: admission.player.clone(), address: connection.remote_address(),
        world: world.kind, since: Instant::now(), connection: connection.clone(), outgoing: outgoing.clone(), game: events.downgrade() });
    // The full player loadouts, including their UIDs, must be in WorldInfo at construction.
    let (ids, bootstrap) = world.bootstrap(build, &admission.issue_matchmaking_token()?, &player)?;
    let game = Game::new(build, world, ids, admission, log.clone(), conn, config.practice, player);
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(run_game(game, event_queue, outgoing, server.clone()));

    let mut outgoing_queue = Some(outgoing_queue);
    for stream_type in RUNTIME_STREAMS {
        let mut stream = keel::open_typed_bi(connection, stream_type).await?;
        let stream_id = u64::from(stream.send.id());
        log.event("runtime-stream-opened", json!({"conn": conn, "streamId": stream_id, "type": stream_type}));
        let announcement: &[u8] = if stream_type == 2 { &bootstrap } else { &RUNTIME_STREAM_ANNOUNCEMENT };
        stream.send.write_all(announcement).await
            .with_context(|| format!("announce runtime stream type {stream_type}"))?;
        log.event("runtime-stream-announced", json!({"conn": conn, "streamId": stream_id, "type": stream_type,
            "hex": hex::encode(announcement)}));
        let (send, recv, keep_open) = stream.into_parts();
        // Stream 2 carries the server events; the other send halves only stay open.
        let unused_send = match outgoing_queue.take() {
            Some(queue) => {
                tasks.spawn(write_events(conn, send, queue, log.clone()));
                None
            }
            None => Some(send),
        };
        let reader = RuntimeStream { conn, stream_type, connection: connection.clone(), recv, _keep_open: keep_open, _unused_send: unused_send };
        tasks.spawn(read_events(reader, events.clone(), log.clone()));
        if stream_type == 2 && !config.secondary_stream_delay.is_zero() {
            log.event("secondary-runtime-stream-delay", json!({"conn": conn,
                "milliseconds": config.secondary_stream_delay.as_millis() as u64}));
            tokio::time::sleep(config.secondary_stream_delay).await;
        }
    }
    drop(events);
    tokio::select! {
        result = game_stream.drain() => result,
        result = watch_session(&server.backend, &session, &profile, &build.app_build_id, SESSION_CHECK_INTERVAL) => result,
        task = tasks.join_next() => anyhow::bail!("runtime task ended: {task:?}"),
    }
}

async fn watch_session(backend: &crate::backend::Backend, session: &str, profile: &str, build: &str, period: Duration) -> anyhow::Result<()> {
    let mut checks = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    checks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        checks.tick().await;
        backend.check_session(session, profile, build).await.context("game session is no longer authorized")?;
    }
}

async fn run_game(mut game: Game, mut inputs: Receiver<Input>, outgoing: Sender<Outgoing>, server: Arc<Server>) {
    let started = Instant::now();
    while let Some(input) = inputs.recv().await {
        let server_clock = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let reply = match input {
            Input::Client(event) => {
                if let Some(request) = game.leave_match_request(&event) {
                    match leave_match(&game, request, &server.proxy).await {
                        Ok(reason) => { game.menu_return_requested(reason); None },
                        Err(error) => game.request_refused(&event, error),
                    }
                } else {
                    match game.choice_request(&event) {
                        Some(request) => match save(&game, request, &server).await {
                            Ok(choice) => Some(game.confirm(choice)),
                            Err(error) => game.request_refused(&event, error),
                        },
                        None => game.handle(&event, server_clock),
                    }
                }
            },
            Input::Admin(command, answer) => {
                let (result, frames) = match game.admin(&command, server_clock) {
                    Ok((value, frames)) => (Ok(value), frames),
                    Err(error) => (Err(error), Vec::new()),
                };
                let _ = answer.send(result);
                (!frames.is_empty()).then_some(("admin", frames))
            }
        };
        if let Some(reply) = reply
            && outgoing.send(reply).await.is_err()
        {
            return;
        }
    }
}

async fn leave_match(game: &Game, request: anyhow::Result<i32>, proxy: &crate::proxy::Proxy) -> anyhow::Result<i32> {
    let reason = request?;
    let profile = game.profile();
    proxy.return_to_menu(profile).await?;
    Ok(reason)
}

/// Saves a requested cosmetic, outfit or custom loadout; the backend refuses store items the
/// player does not own.
async fn save(game: &Game, request: anyhow::Result<Choice>, server: &Server) -> anyhow::Result<Choice> {
    let mut choice = request?;
    let profile = game.profile();
    let build = &game.build().app_build_id;
    match &mut choice {
        Choice::Cosmetic(slot, item) => server.backend.equip(profile, build, slot.name(), *item).await?,
        Choice::Outfit { character, outfit, .. } => server.backend.equip(profile, build, &outfit_key(*character), *outfit).await?,
        Choice::Loadout(saved) => {
            saved.1 = server.backend.save_loadout(profile, build, saved.0.index, saved.0.save_mode(), &saved.1).await?;
        }
    }
    Ok(choice)
}

async fn write_events(conn: usize, mut send: quinn::SendStream, mut queue: Receiver<Outgoing>, log: EventLog) {
    while let Some((name, frames)) = queue.recv().await {
        if let Err(error) = send.write_all(&frames).await {
            log.event("runtime-stream-error", json!({"conn": conn, "type": 2, "error": error.to_string()}));
            return;
        }
        log.event("sent-event", json!({"conn": conn, "name": name, "hex": hex::encode(&frames)}));
    }
}

struct RuntimeStream {
    conn: usize,
    connection: quinn::Connection,
    stream_type: u16,
    recv: quinn::RecvStream,
    _keep_open: KeepOpen,
    _unused_send: Option<quinn::SendStream>,
}

async fn read_events(mut stream: RuntimeStream, events: Sender<Input>, log: EventLog) {
    let (conn, stream_type) = (stream.conn, stream.stream_type);
    let stream_id = u64::from(stream.recv.id());
    let mut frames = FrameReader::default();
    loop {
        let chunk = match stream.recv.read_chunk(64 * 1024, true).await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => {
                log.event("runtime-stream-finished", json!({"conn": conn, "streamId": stream_id, "type": stream_type}));
                return;
            }
            Err(error) => {
                log.event("runtime-stream-error", json!({"conn": conn, "streamId": stream_id, "type": stream_type,
                    "error": error.to_string()}));
                return;
            }
        };
        frames.push(&chunk.bytes);
        loop {
            let frame = match frames.next_frame() {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(error) => {
                    log.event("client-event-error", json!({"conn": conn, "type": stream_type, "error": format!("{error:#}")}));
                    stream.connection.close(0u32.into(), b"invalid runtime frame");
                    return;
                }
            };
            let message = Message::parse(&frame);
            log.event("client-event", json!({"conn": conn, "type": stream_type, "hex": hex::encode(&frame),
                "delimiter": message.as_ref().ok().map(|m| m.opcode)}));
            let Ok(message) = message else {
                stream.connection.close(0u32.into(), b"invalid runtime message");
                return;
            };
            if events.send(Input::Client(ClientEvent { stream_type, frame, message })).await.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::PlayerData;
    use crate::game::{practice, world::WorldKind};
    use crate::wire::{IdTable, message};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    const PROFILE: &str = "12345678-1234-5678-9012-345678901234";

    fn game(build: &'static Build, kind: WorldKind) -> Game {
        let mut admission = Admission::new(&[0; 32], &build.app_build_id, "test-auth");
        admission.practice = kind == WorldKind::Practice;
        let folder = std::env::temp_dir().join(format!("battlecat-leave-test-{}-{}", std::process::id(), build.name));
        let log = EventLog::open(&folder).unwrap();
        let world = World { kind, map: crate::content::get().practice_zone.map };
        Game::new(build, world, IdTable::default(), admission, log, 1, practice::Settings::default(), PlayerData::default())
    }

    fn exit(build: &Build, body: &[u8]) -> ClientEvent {
        let frame = message(build.events.leave_match, body);
        ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame }
    }

    #[tokio::test]
    async fn leaving_practice_uses_the_verified_player_once_for_each_build() {
        for build in crate::build::all() {
            let mut game = game(build, WorldKind::Practice);
            let frame = match build.codec {
                crate::build::Codec::Season2 => fixture!("season2-leave-match"),
                crate::build::Codec::Season3 => fixture!("season3-leave-match"),
            };
            let event = ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame };
            assert_eq!(event.message.opcode, build.events.leave_match);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy = crate::proxy::Proxy::new(listener.local_addr().unwrap());
            let command = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                write.write_all(b"ok {\"games\":1,\"channel\":11}\n").await.unwrap();
                line
            });
            let reason = leave_match(&game, game.leave_match_request(&event).unwrap(), &proxy).await.unwrap();
            assert_eq!(reason, 3);
            assert_eq!(command.await.unwrap(), format!("menu {PROFILE}\n"));
            game.menu_return_requested(reason);
            assert!(game.leave_match_request(&event).is_none(), "duplicate requests cannot move the next world");
        }
    }

    #[tokio::test]
    async fn malformed_and_menu_exit_requests_cannot_send_a_menu_command() {
        for build in crate::build::all() {
            let game = game(build, WorldKind::Practice);
            for body in [vec![], vec![0x80], vec![1], vec![12], vec![6, 0]] {
                assert!(game.leave_match_request(&exit(build, &body)).unwrap().is_err());
            }
            let mut other = exit(build, &[6]);
            other.message.opcode = build.events.client_player_ready;
            assert!(game.leave_match_request(&other).is_none());
            let menu = self::game(build, WorldKind::Menu);
            assert!(menu.leave_match_request(&exit(build, &[6])).unwrap().is_err());

        }
    }

    #[tokio::test]
    async fn running_sessions_stop_when_the_backend_revokes_their_stable_session() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend = crate::backend::Backend::new(listener.local_addr().unwrap().to_string());
        let commands = tokio::spawn(async move {
            let mut commands = Vec::new();
            for answer in ["ok {}\n", "error Your session has ended\n"] {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                commands.push(line);
                write.write_all(answer.as_bytes()).await.unwrap();
            }
            commands
        });
        let result = tokio::time::timeout(Duration::from_secs(2),
            watch_session(&backend, PROFILE, PROFILE, "main_1963", Duration::from_millis(1))).await.unwrap();
        assert!(format!("{:#}", result.unwrap_err()).contains("Your session has ended"));
        assert_eq!(commands.await.unwrap(), vec![format!("session {PROFILE} {PROFILE} main_1963\n"); 2]);
    }
}
