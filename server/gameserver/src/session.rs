//! One game-server connection: the Keel handshake on stream 1, the world bootstrap on
//! runtime stream 2, then client events from runtime streams 2..4. A single game task
//! handles them in arrival order; every server event goes out on stream 2.

use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::Server;
use crate::admin;
use crate::backend::{PlayerData, outfit_key};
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
/// Runtime streams 3 and 4 are announced with this byte (live-verified; meaning unknown).
const RUNTIME_STREAM_ANNOUNCEMENT: [u8; 1] = [0x80];

pub async fn run(connection: quinn::Connection, build: &'static Build, server: Arc<Server>) {
    let conn = connection.stable_id();
    if let Err(error) = serve(&connection, build, &server).await {
        server.log.event("session-ended", json!({"conn": conn, "reason": format!("{error:#}")}));
    }
    server.sessions.unregister(conn);
}

async fn serve(connection: &quinn::Connection, build: &'static Build, server: &Arc<Server>) -> anyhow::Result<()> {
    let (config, log) = (&server.config, &server.log);
    let conn = connection.stable_id();
    let mut game_stream = GameStream::open(connection, log.clone()).await?;
    let join = game_stream.accept_join(build).await?;
    let admission = Admission::verify(build, &join, &config.matchmaking_key)?;
    let world = World::for_join(admission.practice, config);
    log.event("world-selected", json!({"conn": conn, "practice": admission.practice,
        "player": admission.player.as_ref().map(|player| &player.name)}));
    game_stream.complete_join().await?;

    if !config.runtime_delay.is_zero() {
        log.event("runtime-stream-delay", json!({"conn": conn, "milliseconds": config.runtime_delay.as_millis() as u64}));
        tokio::time::sleep(config.runtime_delay).await;
    }

    let (outgoing, outgoing_queue) = unbounded_channel::<Outgoing>();
    let (events, event_queue) = unbounded_channel::<Input>();
    server.sessions.register(conn, admin::Session { build, player: admission.player.clone(), address: connection.remote_address(),
        world: world.kind, since: Instant::now(), connection: connection.clone(), outgoing: outgoing.clone(), game: events.downgrade() });
    let player = match &admission.player {
        Some(player) => server.backend.player(&player.profile, &build.app_build_id).await.unwrap_or_else(|error| {
            log.event("backend-player-failed", json!({"conn": conn, "error": format!("{error:#}")}));
            PlayerData::default()
        }),
        None => PlayerData::default(),
    };
    // The full player loadouts, including their UIDs, must be in WorldInfo at construction.
    let (ids, bootstrap) = world.bootstrap(build, &admission.issue_matchmaking_token()?, &player)?;
    let game = Game::new(build, world, ids, admission, log.clone(), conn, config.practice, player);
    tokio::spawn(run_game(game, event_queue, outgoing, server.clone()));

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
                tokio::spawn(write_events(conn, send, queue, log.clone()));
                None
            }
            None => Some(send),
        };
        let reader = RuntimeStream { conn, stream_type, recv, _keep_open: keep_open, _unused_send: unused_send };
        tokio::spawn(read_events(reader, events.clone(), log.clone()));
        if stream_type == 2 && !config.secondary_stream_delay.is_zero() {
            log.event("secondary-runtime-stream-delay", json!({"conn": conn,
                "milliseconds": config.secondary_stream_delay.as_millis() as u64}));
            tokio::time::sleep(config.secondary_stream_delay).await;
        }
    }
    drop(events);
    game_stream.drain().await
}

async fn run_game(mut game: Game, mut inputs: UnboundedReceiver<Input>, outgoing: UnboundedSender<Outgoing>, server: Arc<Server>) {
    let started = Instant::now();
    while let Some(input) = inputs.recv().await {
        let server_clock = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let reply = match input {
            Input::Client(event) => match game.choice_request(&event) {
                Some(request) => match save(&game, request, &server).await {
                    Ok(choice) => Some(game.confirm(choice)),
                    Err(error) => game.choice_refused(&event, error),
                },
                None => game.handle(&event, server_clock),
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
            && outgoing.send(reply).is_err()
        {
            return;
        }
    }
}

/// Saves a requested cosmetic, outfit or custom loadout; the backend refuses store items the
/// player does not own.
async fn save(game: &Game, request: anyhow::Result<Choice>, server: &Server) -> anyhow::Result<Choice> {
    let mut choice = request?;
    let profile = game.profile().context("an anonymous player cannot save choices")?;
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

async fn write_events(conn: usize, mut send: quinn::SendStream, mut queue: UnboundedReceiver<Outgoing>, log: EventLog) {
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
    stream_type: u16,
    recv: quinn::RecvStream,
    _keep_open: KeepOpen,
    _unused_send: Option<quinn::SendStream>,
}

async fn read_events(mut stream: RuntimeStream, events: UnboundedSender<Input>, log: EventLog) {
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
                    return;
                }
            };
            let message = Message::parse(&frame);
            log.event("client-event", json!({"conn": conn, "type": stream_type, "hex": hex::encode(&frame),
                "delimiter": message.as_ref().ok().map(|m| m.opcode)}));
            let Ok(message) = message else { continue };
            if events.send(Input::Client(ClientEvent { stream_type, frame, message })).is_err() {
                return;
            }
        }
    }
}
