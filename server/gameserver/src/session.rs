//! Stream 1 handshake: PoW challenge/solution/verdict, protocol version, then join.

use anyhow::{Context, ensure};
use serde_json::json;
use std::time::{Duration, Instant};

use crate::build::Build;
use crate::eventlog::{EventLog, hex};
use crate::events;
use crate::playlists;
use crate::keel;
use crate::matchmaking;
use crate::protocol::{self, Message, opcode};
use crate::serializer::IdTable;

pub const GAME_STREAM_TYPE: u16 = 1;
const POW_DIFFICULTY: u32 = 1;

pub async fn run(connection: quinn::Connection, build: &'static Build, log: EventLog) {
    let id = connection.stable_id();
    if let Err(error) = serve(&connection, build, &log).await {
        log.event("session-ended", json!({"conn": id, "reason": format!("{error:#}")}));
    }
    crate::admin::unregister(id);
}

async fn serve(connection: &quinn::Connection, build: &'static Build, log: &EventLog) -> anyhow::Result<()> {
    let id = connection.stable_id();
    let mut stream = keel::open_typed_bi(connection, GAME_STREAM_TYPE).await?;
    let mut messages = protocol::MessageReader::default();
    log.event("game-stream-opened", json!({"conn": id, "streamId": u64::from(stream.send.id()),
        "type": GAME_STREAM_TYPE}));

    let mut challenge = [0u8; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut challenge)
        .map_err(|_| anyhow::anyhow!("no secure random source"))?;
    send(&mut stream.send, &protocol::proof_of_work_challenge(POW_DIFFICULTY, &challenge), log, id, "pow-challenge").await?;

    let reply = receive(&mut stream.recv, &mut messages, log, id).await?;
    ensure!(reply.opcode == opcode::PROOF_OF_WORK, "expected the PoW solution, got opcode {}", reply.opcode);
    let (tag, solution) = protocol::parse_proof_of_work_solution(&reply.body)?;
    let valid = protocol::verify_proof_of_work(POW_DIFFICULTY, &challenge, &solution);
    log.event("pow-solution", json!({"conn": id, "tag": tag, "solution": hex(&solution), "valid": valid}));
    send(&mut stream.send, &protocol::proof_of_work_result(valid), log, id, "pow-result").await?;
    ensure!(valid, "client PoW solution rejected");

    send(&mut stream.send, &protocol::server_protocol(build.protocol_version), log, id, "server-protocol").await?;

    let join = receive(&mut stream.recv, &mut messages, log, id).await?;
    ensure!(join.opcode == opcode::CONNECT_GAME_SERVER,
        "expected the game-server join request, got opcode {}", join.opcode);
    log.event("join-request", json!({"conn": id, "bytes": join.body.len(),
        "body": hex(&join.body)}));
    let (match_context, practice) = matchmaking::Context::for_join(build, &join.body)?;
    let match_context = std::sync::Arc::new(match_context);
    let map = if practice { events::configured_practice_map()? } else { events::configured_map()? };
    log.event("world-selected", json!({"conn": id, "practice": practice}));
    send(&mut stream.send, &protocol::connect_game_server_result(false), log, id,
        "join-result").await?;

    let runtime_delay = std::env::var("XD_GAMESERVER_RUNTIME_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if runtime_delay != 0 {
        log.event("runtime-stream-delay", json!({"conn": id, "milliseconds": runtime_delay}));
        tokio::time::sleep(Duration::from_millis(runtime_delay)).await;
    }

    let secondary_stream_delay = std::env::var("XD_GAMESERVER_SECONDARY_STREAM_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);

    // Announce world-info IDs before sending any event that uses their table indices.
    let mut ids = IdTable::default();
    let player = if practice {
        events::LocalPlayer::TRAINING
    } else {
        events::LocalPlayer::DEFAULT
    };
    let matchmaking_token = match_context.issue()?;
    let menu = !practice && events::configured_menu_world();
    let playlists = if menu && build.events.playlists.is_some() {
        playlists::local(build)
    } else {
        Vec::new()
    };
    let mut wanted = events::world_info_ids(build, map, &player);
    wanted.extend(playlists::ids(&playlists));
    if practice {
        wanted.extend(crate::match_info::practice_ids());
    }
    let added = ids.add(&wanted);
    let (events_out, events_queue) = tokio::sync::mpsc::unbounded_channel::<(&'static str, Vec<u8>)>();

    crate::admin::register(id, events_out.clone());
    let mut events_queue = Some(events_queue);
    let practice_session = practice
        .then(|| std::sync::Arc::new(std::sync::Mutex::new(crate::practice::InputClock::default())));
    let server_clock = Instant::now();
    for stream_type in [2u16, 3, 4] {
        let mut runtime_stream = keel::open_typed_bi(connection, stream_type).await?;
        log.event("runtime-stream-opened", json!({
            "conn": id,
            "streamId": u64::from(runtime_stream.send.id()),
            "type": stream_type,
        }));
        let announcement = if stream_type == 2 {
            let mut announcement = [events::id_table(build, &added),
                events::world_info(build, map, &player, menu, &ids)].concat();
            if let Some(event) = playlists::event(build, &playlists, &ids).filter(|_| !playlists.is_empty()) {
                announcement.extend(event);
            }
            announcement.extend(matchmaking_token.response(build, &[], &ids)?);
            announcement
        } else {
            vec![0x80]
        };
        runtime_stream.send.write_all(&announcement).await
            .with_context(|| format!("announce runtime stream type {stream_type}"))?;
        log.event("runtime-stream-announced", json!({
            "conn": id,
            "streamId": u64::from(runtime_stream.send.id()),
            "type": stream_type,
            "hex": hex(&announcement),
        }));
        let (send, recv, keep_open) = runtime_stream.into_parts();
        let unused_send = match events_queue.take() {
            Some(queue) => {
                tokio::spawn(send_events(id, send, queue, log.clone()));
                None
            }
            None => Some(send),
        };
        tokio::spawn(serve_client_events(ClientStream { conn: id, stream_type, recv, keep_open, unused_send },
            build, events_out.clone(), ids.clone(), match_context.clone(), practice_session.clone(), server_clock, log.clone()));
        if stream_type == 2 && secondary_stream_delay != 0 {
            log.event("secondary-runtime-stream-delay", json!({
                "conn": id,
                "milliseconds": secondary_stream_delay,
            }));
            tokio::time::sleep(Duration::from_millis(secondary_stream_delay)).await;
        }
    }

    loop {
        receive(&mut stream.recv, &mut messages, log, id).await?;
    }
}

async fn send_events(id: usize, mut send: quinn::SendStream,
    mut queue: tokio::sync::mpsc::UnboundedReceiver<(&'static str, Vec<u8>)>, log: EventLog) {
    while let Some((name, message)) = queue.recv().await {
        if let Err(error) = send.write_all(&message).await {
            log.event("runtime-stream-error", json!({"conn": id, "type": 2, "error": error.to_string()}));
            return;
        }
        log.event("sent-event", json!({"conn": id, "name": name, "hex": hex(&message)}));
    }
}

struct ClientStream {
    conn: usize,
    stream_type: u16,
    recv: quinn::RecvStream,
    keep_open: keel::KeepOpen,
    unused_send: Option<quinn::SendStream>,
}

async fn serve_client_events(mut stream: ClientStream, build: &'static Build,
    events_out: tokio::sync::mpsc::UnboundedSender<(&'static str, Vec<u8>)>, ids: IdTable,
    match_context: std::sync::Arc<matchmaking::Context>,
    practice_session: Option<std::sync::Arc<std::sync::Mutex<crate::practice::InputClock>>>, server_clock: Instant, log: EventLog) {
    let (id, stream_type) = (stream.conn, stream.stream_type);
    let stream_id = u64::from(stream.recv.id());
    let mut messages = protocol::MessageReader::default();
    loop {
        let chunk = match stream.recv.read_chunk(64 * 1024, true).await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => {
                log.event("runtime-stream-finished", json!({"conn": id, "streamId": stream_id, "type": stream_type}));
                break;
            }
            Err(error) => {
                log.event("runtime-stream-error", json!({"conn": id, "streamId": stream_id, "type": stream_type,
                    "error": error.to_string()}));
                break;
            }
        };
        messages.push(&chunk.bytes);
        loop {
            let raw = match messages.next_raw() {
                Ok(Some(raw)) => raw,
                Ok(None) => break,
                Err(error) => {
                    log.event("client-event-error", json!({"conn": id, "type": stream_type, "error": format!("{error:#}")}));
                    return;
                }
            };
            let message = protocol::parse_message(&raw);
            log.event("client-event", json!({"conn": id, "type": stream_type, "hex": hex(&raw),
                "delimiter": message.as_ref().ok().map(|m| m.opcode)}));
            let Ok(message) = message else { continue };
            let reply = match message.opcode {
                2 if practice_session.is_some() => {
                    let result = {
                        let mut state = practice_session.as_ref().unwrap().lock().unwrap();
                        let before = state.selected_character();
                        let result = state.checkpoint(build, &message.body, events::LocalPlayer::DEFAULT.entity, &ids,
                            server_clock.elapsed().as_millis().min(u64::MAX as u128) as u64);
                        if result.is_ok() && state.selected_character() != before {
                            if let Some(character) = state.selected_character() {
                                log.event("practice-character-request", json!({"conn": id, "type": stream_type,
                                    "character": format!("{:016X}{:016X}", character.low, character.high),
                                    "applied": false}));
                            }
                        }
                        result
                    };
                    match result {
                        Ok(reply) => reply.map(|bytes| ("practice-input-checkpoint", bytes)),
                        Err(error) => {
                            log.event("practice-input-unsupported", json!({"conn": id, "type": stream_type,
                                "hex": hex(&raw), "error": format!("{error:#}")}));
                            None
                        }
                    }
                },
                delimiter if delimiter == build.events.client_player_ready => {
                    if let Some(state) = &practice_session {
                        state.lock().unwrap().enter_world(build, events::LocalPlayer::DEFAULT.entity, &ids,
                            server_clock.elapsed().as_millis().min(u64::MAX as u128) as u64)
                            .map(|reply| ("practice-enter-world", reply))
                    } else {
                        Some(("enter-world", events::enter_world(build)))
                    }
                },
                delimiter if delimiter == build.events.request_matchmaking_token => {
                    let response = match_context.issue().and_then(|token| token.response(build, &message.body, &ids));
                    match response {
                        Ok(bytes) => Some(("matchmaking-token", bytes)),
                        Err(error) => {
                            log.event("client-event-error", json!({"conn": id, "type": stream_type,
                                "delimiter": message.opcode, "error": format!("{error:#}")}));
                            None
                        }
                    }
                },
                delimiter if delimiter == build.events.profile_operation && practice_session.is_some() => {
                    match crate::loadout::selected(&message.body) {
                        Ok(Some(selection)) => {
                            log.event("practice-loadout-selected", json!({"conn": id,
                                "loadoutLow": selection.low, "loadoutHigh": selection.high}));
                            practice_session.as_ref().unwrap().lock().unwrap()
                                .select_loadout(build, selection, &ids)
                                .map(|bytes| ("practice-match-start", bytes))
                        }
                        Ok(None) => None,
                        Err(error) => {
                            log.event("client-event-error", json!({"conn": id, "type": stream_type,
                                "delimiter": message.opcode, "error": format!("{error:#}")}));
                            None
                        }
                    }
                },
                delimiter if delimiter == build.events.exit_afterlife => match events::ExitAfterlife::parse(&message.body) {
                    Ok(request) if ids.index(request.agent).is_some() && ids.index(request.other).is_some() =>
                        Some(("exit-afterlife", request.message(build, &ids))),
                    Ok(request) => {
                        log.event("exit-afterlife-unknown-ids", json!({"conn": id, "request": format!("{request:?}")}));
                        None
                    }
                    Err(error) => {
                        log.event("client-event-error", json!({"conn": id, "type": stream_type,
                            "delimiter": message.opcode, "error": format!("{error:#}")}));
                        None
                    }
                },
                _ => None,
            };
            if let Some(reply) = reply {
                if events_out.send(reply).is_err() {
                    return;
                }
            }
        }
    }
    drop((stream.keep_open, stream.unused_send));
}

/// The game stream carries plain Snowdrop messages without Keel framing.
async fn send(stream: &mut quinn::SendStream, message: &[u8], log: &EventLog, id: usize, what: &str) -> anyhow::Result<()> {
    stream.write_all(message).await.with_context(|| format!("send {what}"))?;
    log.event("sent", json!({"conn": id, "message": what, "hex": hex(message)}));
    Ok(())
}

async fn receive(stream: &mut quinn::RecvStream, messages: &mut protocol::MessageReader, log: &EventLog, id: usize) -> anyhow::Result<Message> {
    loop {
        if let Some(raw) = messages.next_raw()? {
            let message = protocol::parse_message(&raw);
            log.event("received", json!({"conn": id, "bytes": raw.len(), "hex": hex(&raw),
                "opcode": message.as_ref().ok().map(|m| m.opcode),
                "control": message.as_ref().ok().map(|m| m.control)}));
            return message;
        }
        let chunk = stream.read_chunk(64 * 1024, true).await?.context("game stream finished by the client")?;
        messages.push(&chunk.bytes);
    }
}
