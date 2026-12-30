//! Handshake on stream 1, bootstrap/output on stream 2, ordered input from streams 2..4.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context;
use serde_json::json;
use tokio::sync::mpsc::{Receiver, Sender, channel};

use crate::Server;
use crate::admin;
use crate::backend::outfit_key;
use crate::build::Build;
use crate::console::Unreachable;
use crate::eventlog::EventLog;
use crate::game::connection::Connection;
use crate::game::world::{World, WorldKind};
use crate::game::{Choice, ClientEvent, Input, Member, instance};
use crate::keel::{self, KeepOpen, handshake::GameStream};
use crate::netcode;
use crate::tickets::Admission;
use crate::wire::{FrameReader, IdTable, Message, hex, lz4};

/// A named event for one client (the name only labels the log).
pub type Reply = (&'static str, Vec<u8>);

/// A named event queued for a client, with what the packets (`netcode`) need to know about it.
pub type Outgoing = (&'static str, Frames);

/// The frames of an event for stream 2.
#[derive(Debug, Clone, Default)]
pub struct Frames {
    pub bytes: Vec<u8>,
    /// The movement the frames hold after the first `announced` bytes. It goes in a packet instead where the client
    /// takes those.
    pub movement: Option<Box<netcode::Movement>>,
    pub announced: usize,
    pub note: Option<netcode::Note>,
}

impl From<Vec<u8>> for Frames {
    fn from(bytes: Vec<u8>) -> Self { Self { bytes, ..Self::default() } }
}

impl std::ops::Deref for Frames {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> { &self.bytes }
}

mod packets;
mod recent;
use packets::Packets;

const RUNTIME_STREAMS: [u16; 3] = [2, 3, 4];
const QUEUE_CAPACITY: usize = 32;
/// Room for several seconds of frames while the stream is blocked by a client hitch or packet loss: a full
/// 6v6 sends ~20 frames per 33 ms tick, so the former 256 slots overflowed (DELTA-24) after a 0.5 s stall.
const OUTGOING_CAPACITY: usize = 8192;
/// Queued frames written to the stream in one call once it unblocks.
const WRITE_BATCH: usize = 256;
const SESSION_CHECK_INTERVAL: Duration = Duration::from_secs(30);
const LATENCY_SAMPLE_INTERVAL: Duration = Duration::from_millis(100);
/// How often a player's transport and stream counters are logged.
const NETWORK_REPORT_INTERVAL: Duration = Duration::from_secs(5);
/// Runtime streams 3 and 4 are announced with this byte (live-verified; meaning unknown).
const RUNTIME_STREAM_ANNOUNCEMENT: [u8; 1] = [0x80];

/// A client that is still here this long after it was told to leave gets its assignment anyway.
const DEPARTURE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a menu world may stay without ClientPlayerReady before assuming a 0% streaming deadlock.
const DEFAULT_MENU_LOAD_TIMEOUT: Duration = Duration::from_secs(28);
/// Native `Finished`: the client leaves because the match is over.
const EXIT_FINISHED: i32 = 2;

fn menu_load_timeout() -> Option<Duration> {
    match std::env::var("XD_MENU_LOAD_TIMEOUT_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
        Some(0) => None,
        Some(ms) => Some(Duration::from_millis(ms.clamp(1000, 300_000))),
        None => Some(DEFAULT_MENU_LOAD_TIMEOUT),
    }
}

/// A player's place in a match, released when the session ends.
struct Lease {
    game_session: String,
    id: String,
    profile: String,
    /// The client was told to leave and gets its menu once its connection is gone.
    departing: tokio::sync::watch::Sender<bool>,
}

fn stream_lz4_enabled() -> bool {
    !matches!(std::env::var("XD_STREAM_LZ4").ok().as_deref(), Some("0" | "false" | "FALSE"))
}

pub async fn run(connection: quinn::Connection, datagrams: Receiver<Vec<u8>>, build: &'static Build, server: Arc<Server>) {
    let conn = connection.stable_id();
    let mut lease = None;
    let mut menu_recovery = None;
    if let Err(error) = serve(&connection, datagrams, build, &server, &mut lease, &mut menu_recovery).await {
        server.log.event("session-ended", json!({"conn": conn, "reason": format!("{error:#}")}));
    }
    server.sessions.unregister(conn);
    server.log.event("net-path-total", path_report(conn, &quinn::ConnectionStats::default(), &connection.stats()));
    connection.close(0u32.into(), b"session ended");
    if let Some((profile, recover)) = menu_recovery && *recover.borrow()
        && let Err(error) = server.proxy.recover_menu(&profile).await {
        server.log.event("menu-load-recovery-failed", json!({"conn": conn, "reason": format!("{error:#}")}));
    }
    let Some(Lease { game_session, id, profile, departing }) = lease else { return };
    if *departing.borrow() && let Err(error) = server.proxy.return_departed(&profile).await {
        server.log.event("match-menu-return-failed", json!({"conn": conn, "reason": format!("{error:#}")}));
    }
    if let Err(error) = server.proxy.report_match(&game_session, &id, "left").await {
        server.log.event("match-release-ended", json!({"conn": conn, "reason": error.to_string()}));
    }
}

/// What the transport did between two readings. Losses are packets this server sent: QUIC sends their data
/// again, and the ordered stream waits for it. Packets lost on the way in are only known to the client.
fn path_report(conn: usize, before: &quinn::ConnectionStats, now: &quinn::ConnectionStats) -> serde_json::Value {
    let (old, path) = (&before.path, &now.path);
    let sent = path.sent_packets.saturating_sub(old.sent_packets);
    let lost = path.lost_packets.saturating_sub(old.lost_packets);
    json!({"conn": conn, "sentPackets": sent, "lostPackets": lost,
        "lossPercent": if sent == 0 { 0. } else { (lost as f64 * 10_000. / sent as f64).round() / 100. },
        "lostBytes": path.lost_bytes.saturating_sub(old.lost_bytes),
        "congestionEvents": path.congestion_events.saturating_sub(old.congestion_events),
        "blackHoles": path.black_holes_detected.saturating_sub(old.black_holes_detected),
        "sentBytes": now.udp_tx.bytes.saturating_sub(before.udp_tx.bytes),
        "receivedPackets": now.udp_rx.datagrams.saturating_sub(before.udp_rx.datagrams),
        "receivedBytes": now.udp_rx.bytes.saturating_sub(before.udp_rx.bytes),
        "rttMs": path.rtt.as_millis() as u64, "minRttMs": path.min_rtt.as_millis() as u64,
        "cwnd": path.cwnd, "mtu": path.current_mtu})
}

/// Whether a player's connection was bad between two readings: heavy loss, or packets queueing far beyond the
/// normal round trip. On a healthy server this never applies to many players at once.
fn strained(before: &quinn::ConnectionStats, now: &quinn::ConnectionStats) -> Option<bool> {
    let sent = now.path.sent_packets.saturating_sub(before.path.sent_packets);
    let lost = now.path.lost_packets.saturating_sub(before.path.lost_packets);
    (sent >= 100).then(|| lost * 20 > sent || now.path.rtt.saturating_sub(now.path.min_rtt) > Duration::from_millis(100))
}

async fn serve(connection: &quinn::Connection, datagrams: Receiver<Vec<u8>>, build: &'static Build, server: &Arc<Server>,
    lease: &mut Option<Lease>, menu_recovery: &mut Option<(String, tokio::sync::watch::Sender<bool>)>) -> anyhow::Result<()> {
    let (config, log) = (&server.config, &server.log);
    let conn = connection.stable_id();
    let mut game_stream = GameStream::open(connection, log.clone()).await?;
    let (join, support) = game_stream.accept_join(build).await?;
    let (admission, verified) = match &server.matchmaking_key {
        Some(key) => {
            let admission = Admission::verify(build, &join, key)?;
            let verified = server.proxy.admit(admission.authentication(), &admission.player, &build.app_build_id).await?;
            (admission, verified)
        }
        None => server.proxy.admit_linked(build, &join).await?,
    };
    let issued_token = admission.issued_token();
    let session = verified.session_id;
    let game_session = verified.game_session_id;
    let profile = admission.player.profile.clone();
    let player_name = admission.player.name.clone();
    server.backend.check_session(&session, &profile, &build.app_build_id).await?;
    let progression = server.backend.progression(&profile, &build.app_build_id).await?;
    let mut player = server.backend.player(&profile, &build.app_build_id).await?;
    player.progression = progression;
    let plan = match admission.match_id {
        Some(id) => Some(crate::game::match_world::Plan::admit(build, id, verified.r#match.context("missing match placement")?)?),
        None => None,
    };
    let world = plan.map_or_else(|| World::for_join(admission.practice, config), |p|
        World { kind: WorldKind::Match, map: p.map.world });
    let playlists = if world.kind == WorldKind::Menu { server.proxy.playlists(build).await? } else { Vec::new() };
    log.event("world-selected", json!({"conn": conn, "practice": admission.practice,
        "player": &admission.player.name}));
    game_stream.complete_join().await?;

    if !config.runtime_delay.is_zero() {
        log.event("runtime-stream-delay", json!({"conn": conn, "milliseconds": config.runtime_delay.as_millis() as u64}));
        tokio::time::sleep(config.runtime_delay).await;
    }

    // The world's member holds the only strong sender: when the world drops the member, the
    // session ends.
    let (outgoing, outgoing_queue) = channel::<Outgoing>(OUTGOING_CAPACITY);
    let (events, event_queue) = channel::<Input>(QUEUE_CAPACITY);
    let admin_session = admin::Session { build, player: admission.player.clone(), address: connection.remote_address(),
        world: world.kind, instance: 0, since: Instant::now(), connection: connection.clone(), outgoing: outgoing.downgrade(),
        game: events.downgrade(), strained: None };
    let player_connection = Connection::new(build, profile.clone(), world.kind != WorldKind::Menu, player.loadouts.clone(),
        log.clone(), conn);
    let member = Member::new(build, world, IdTable::default(), admission, log.clone(), conn, config.practice, player, playlists);
    let latency = Arc::new(crate::game::plausibility::Latency::default());
    let no_receipts = Arc::new(AtomicBool::new(false));
    let use_lz4 = stream_lz4_enabled() && support.bcz4;
    let features = if use_lz4 && support.packets && build.codec == crate::build::Codec::Season3 && connection.max_datagram_size().is_some() {
        netcode::Features::enabled()
    } else { netcode::Features::default() };
    let member = member.with_latency(latency.clone()).with_no_receipts(no_receipts.clone()).with_packets(features.movement);
    let member = match plan { Some(plan) => member.with_match(plan), None => member };
    let capacity = plan.map_or_else(|| if world.kind == WorldKind::Practice { config.practice.players_per_world } else { 1 }, |p| p.capacity);
    let (instance, instance_inputs, bootstrap) = server.instances.join(world.kind, capacity, member, outgoing, log.clone()).await?;
    if let Some(plan) = plan {
        let id = plan.instance();
        server.proxy.report_match(&game_session, &id, "loading").await?;
        *lease = Some(Lease { game_session: game_session.clone(), id, profile: profile.clone(), departing: tokio::sync::watch::Sender::new(false) });
    }
    server.sessions.register(conn, admin::Session { instance, ..admin_session });
    let mut tasks = tokio::task::JoinSet::new();
    let (progress, phases) = tokio::sync::watch::channel("loading");
    let mut progress = Some(progress);
    if world.kind != WorldKind::Menu {
        // Hits are rewound by the connection's round trip.
        let (connection, log, server) = (connection.clone(), log.clone(), server.clone());
        tasks.spawn(async move {
            let mut samples = tokio::time::interval(LATENCY_SAMPLE_INTERVAL);
            let (mut reported, mut before) = (Instant::now(), connection.stats());
            loop {
                samples.tick().await;
                latency.sample(connection.rtt());
                if reported.elapsed() >= NETWORK_REPORT_INTERVAL {
                    let now = connection.stats();
                    log.event("net-path-stats", path_report(conn, &before, &now));
                    server.sessions.measured(conn, strained(&before, &now));
                    (reported, before) = (Instant::now(), now);
                }
            }
        });
    }
    if world.kind == WorldKind::Practice {
        // A Practice session whose time is up returns to the menu, as a leave request would.
        let (proxy, profile, log, mut phases) = (server.proxy.clone(), profile.clone(), log.clone(), phases.clone());
        tasks.spawn(async move {
            if phases.wait_for(|phase| *phase == "ended").await.is_err() { return; }
            tokio::time::sleep(crate::game::FIELD_CLEANUP).await;
            if let Err(error) = proxy.return_to_menu(&profile).await {
                log.event("practice-menu-return-failed", json!({"conn": conn, "reason": format!("{error:#}")}));
            }
        });
    }
    let departing = lease.as_ref().filter(|_| build.events.change_server.is_some()).map(|lease| lease.departing.clone());
    if let Some(departing) = departing.clone() {
        let (proxy, profile, log) = (server.proxy.clone(), profile.clone(), log.clone());
        tasks.spawn(async move {
            let _ = departing.subscribe().wait_for(|departing| *departing).await;
            tokio::time::sleep(DEPARTURE_TIMEOUT).await;
            departing.send_replace(false);
            log.event("match-departure-overdue", json!({"conn": conn}));
            if let Err(error) = proxy.return_to_menu(&profile).await {
                log.event("match-menu-return-failed", json!({"conn": conn, "reason": format!("{error:#}")}));
            }
            std::future::pending::<()>().await;
        });
    }
    if let Some(Lease { game_session, id, .. }) = &*lease {
        let (game_session, id) = (game_session.clone(), id.clone());
        let proxy = server.proxy.clone();
        let log = log.clone();
        let mut phases = phases.clone();
        tasks.spawn(async move {
            let mut checks = tokio::time::interval(Duration::from_secs(20));
            loop {
                let phase = *phases.borrow();
                if let Err(error) = proxy.report_match(&game_session, &id, phase).await
                    && !error.is::<Unreachable>() {
                    log.event("match-report-ended", json!({"conn": conn, "reason": error.to_string()}));
                    return;
                }
                tokio::select! {
                    _ = checks.tick() => {}
                    changed = phases.changed() => { if changed.is_err() { return; } }
                }
            }
        });
    }
    if world.kind == WorldKind::Menu {
        if build.events.change_server.is_some() && let Some(timeout) = menu_load_timeout() {
            let recover = tokio::sync::watch::Sender::new(false);
            *menu_recovery = Some((profile.clone(), recover.clone()));
            let (mut phases, instance_inputs, connection, log) = (phases.clone(), instance_inputs.clone(), connection.clone(), log.clone());
            let player_name = player_name.clone();
            tasks.spawn(async move {
                let loaded = tokio::time::timeout(timeout, async {
                    phases.wait_for(|phase| *phase != "loading").await.is_ok()
                }).await;
                if loaded.is_err() && *phases.borrow() == "loading" {
                    log.event("menu-load-stuck-recovering", json!({"conn": conn, "player": player_name, "waitedMs": timeout.as_millis() as u64}));
                    recover.send_replace(true);
                    let _ = instance_inputs.send(instance::Input::RecoverMenu { conn }).await;
                    tokio::time::sleep(DEPARTURE_TIMEOUT).await;
                    if *phases.borrow() == "loading" {
                        connection.close(2u32.into(), b"menu load recovery");
                    }
                }
                std::future::pending::<()>().await;
            });
        }
        let (server, game_session, instance_inputs) = (server.clone(), game_session.clone(), instance_inputs.clone());
        tasks.spawn(async move {
            while let Err(error) = server.proxy.watch_lobby(&game_session, build, conn, instance_inputs.clone()).await {
                if error.is::<Unreachable>() { continue; }
                server.log.event("lobby-watch-ended", json!({"conn": conn, "reason": format!("{error:#}")}));
                return;
            }
        });
    }
    tasks.spawn(run_connection(player_connection, event_queue, instance_inputs, server.clone(), game_session.clone(), world.kind, departing));
    if let Some(token) = issued_token { tasks.spawn(refresh_token(server.proxy.clone(), game_session, token)); }

    let mut outgoing_queue = Some(outgoing_queue);
    let (mut packets, mut incoming) = if features.any() {
        let (packets, incoming) = packets::open(connection, datagrams, features, build);
        (Some(packets), Some(incoming))
    } else { (None, None) };
    for stream_type in RUNTIME_STREAMS {
        let mut stream = keel::open_typed_bi(connection, stream_type).await?;
        let stream_id = u64::from(stream.send.id());
        log.event("runtime-stream-opened", json!({"conn": conn, "streamId": stream_id, "type": stream_type}));
        let mut s2c_encoder = None;
        let encoded_bootstrap;
        let announcement: &[u8] = if stream_type == 2 {
            if use_lz4 {
                let mut enc = lz4::StreamEncoder::default();
                let mut buf = Vec::with_capacity(lz4::MAGIC.len() + bootstrap.len());
                buf.extend_from_slice(&lz4::MAGIC);
                if features.any() { lz4::control(&features.hello(), &mut buf); }
                enc.encode(&bootstrap, &mut buf);
                s2c_encoder = Some(enc);
                encoded_bootstrap = buf;
                &encoded_bootstrap
            } else {
                &bootstrap
            }
        } else {
            &RUNTIME_STREAM_ANNOUNCEMENT
        };
        stream.send.write_all(announcement).await
            .with_context(|| format!("announce runtime stream type {stream_type}"))?;
        log.event("runtime-stream-announced", json!({"conn": conn, "streamId": stream_id, "type": stream_type,
            "lz4": s2c_encoder.is_some(), "wireBytes": announcement.len(),
            "hex": hex::encode(if stream_type == 2 { &bootstrap } else { &RUNTIME_STREAM_ANNOUNCEMENT })}));
        let (send, recv, keep_open) = stream.into_parts();
        // Stream 2 carries the server events; the other send halves only stay open.
        let unused_send = match outgoing_queue.take() {
            Some(queue) => {
                tasks.spawn(write_events(recent::Recent::new(conn, connection.clone(), log.clone()), send, queue, log.clone(), progress.take(), s2c_encoder, packets.take().filter(|_| features.any())));
                None
            }
            None => Some(send),
        };
        let reader = RuntimeStream { conn, stream_type, connection: connection.clone(), recv, no_receipts: no_receipts.clone(),
            packets: if stream_type == 4 { incoming.take() } else { None }, _keep_open: keep_open, _unused_send: unused_send };
        tasks.spawn(read_events(reader, events.clone(), log.clone()));
        if stream_type == 2 && !config.secondary_stream_delay.is_zero() {
            log.event("secondary-runtime-stream-delay", json!({"conn": conn,
                "milliseconds": config.secondary_stream_delay.as_millis() as u64}));
            tokio::time::sleep(config.secondary_stream_delay).await;
        }
    }
    // The client takes packets once this stream exists; its own stream carries nothing else.
    let _packet_stream = if features.any() {
        let mut stream = keel::open_unreliable(connection, netcode::STREAM_TYPE).await?;
        stream.send.write_all(&RUNTIME_STREAM_ANNOUNCEMENT).await.context("announce the packet stream")?;
        log.event("packet-stream-opened", json!({"conn": conn, "streamId": u64::from(stream.send.id()), "movement": features.movement,
            "input": features.input, "compact": features.compact, "rounded": features.rounded, "maxDatagram": connection.max_datagram_size()}));
        Some(stream)
    } else { None };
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
        match backend.check_session(session, profile, build).await {
            // The server is asked again when it is back.
            Err(error) if error.is::<Unreachable>() => {}
            checked => checked.context("game session is no longer authorized")?,
        }
    }
}

/// Keeps the matchmaking token the server issued for this player from expiring.
async fn refresh_token(proxy: crate::proxy::Proxy, game_session: String, token: Arc<std::sync::Mutex<String>>) {
    loop {
        tokio::time::sleep(SESSION_CHECK_INTERVAL).await;
        if let Ok(fresh) = proxy.matchmaking_token(&game_session).await { *token.lock().expect("matchmaking token") = fresh; }
    }
}

/// Handles requests that need the backend or proxy, in arrival order, and forwards everything
/// else to the player's world.
async fn run_connection(mut connection: Connection, mut inputs: Receiver<Input>, instance: Sender<instance::Input>,
    server: Arc<Server>, game_session: String, world: WorldKind, departing: Option<tokio::sync::watch::Sender<bool>>) {
    let conn = connection.conn();
    // A leave request waits until the player's client is done with what must not go along; its input still counts.
    let mut leaving: Option<(ClientEvent, i32, tokio::sync::oneshot::Receiver<()>)> = None;
    loop {
        let input = tokio::select! {
            input = inputs.recv() => input,
            _ = async { (&mut leaving.as_mut().expect("a waiting leave request").2).await }, if leaving.is_some() => {
                let (event, reason, _) = leaving.take().expect("a waiting leave request");
                match leave_match(&connection, reason, &server.proxy, &game_session, world).await {
                    Ok(reason) => connection.menu_return_requested(reason),
                    Err(error) => connection.refused(&event, error),
                }
                continue;
            }
        };
        let Some(input) = input else {
            if let Some((_, reason, _)) = leaving { let _ = leave_match(&connection, reason, &server.proxy, &game_session, world).await; }
            return;
        };
        let forward = match input {
            Input::Client(event) => {
                if let Some(request) = connection.leave_match_request(&event) {
                    if let (Some(departing), Ok(EXIT_FINISHED)) = (&departing, &request) {
                        // The menu keeps the player's playlist when the client leaves before its menu is assigned.
                        connection.menu_return_requested(EXIT_FINISHED);
                        departing.send_replace(true);
                        if instance.send(instance::Input::Depart { conn }).await.is_err() { return; }
                        continue;
                    }
                    match request {
                        Ok(reason) => {
                            let (cleaned, wait) = tokio::sync::oneshot::channel();
                            if instance.send(instance::Input::Leave { conn, cleaned }).await.is_err() { return; }
                            leaving = Some((event, reason, wait));
                        }
                        Err(error) => connection.refused(&event, error),
                    }
                    None
                } else if event.message.opcode == connection.build().events.map_vote {
                    let result = async {
                        anyhow::ensure!(world == WorldKind::Menu, "map votes belong to the menu lobby");
                        let vote = crate::game::lobby::vote(connection.build(), &event.message.body)?;
                        server.proxy.vote(&game_session, &vote).await
                    }.await;
                    if let Err(error) = result { connection.refused(&event, error); }
                    None
                } else if Some(event.message.opcode) == connection.build().events.booster_activate {
                    let result = async {
                        anyhow::ensure!(world == WorldKind::Menu, "XP boosters can only be activated while queueing");
                        let mut reader = crate::wire::Reader::new(&event.message.body);
                        let store = reader.raw_id()?;
                        reader.finish()?;
                        server.proxy.check_booster_queue(&game_session, connection.profile()).await?;
                        let activation = server.backend.activate_booster(connection.profile(), &connection.build().app_build_id, store).await?;
                        anyhow::Ok(Choice::Booster { store, activation })
                    }.await;
                    match result {
                        Ok(choice) => Some(instance::Input::Choice { conn, choice }),
                        Err(error) => {
                            connection.refused(&event, error);
                            None
                        }
                    }
                } else if let Some(playlists) = connection.custom_playlists(&event) {
                    let result = async {
                        let Some(playlists) = playlists? else { return Ok(()) };
                        server.backend.select_playlists(connection.profile(), &connection.build().app_build_id, &playlists).await
                    }.await;
                    if let Err(error) = result { connection.refused(&event, error); }
                    None
                } else if let Some(request) = connection.choice_request(&event) {
                    match save(&connection, request, &server).await {
                        Ok(choice) => {
                            connection.saved(&choice);
                            Some(instance::Input::Choice { conn, choice })
                        }
                        Err(error) => {
                            connection.refused(&event, error);
                            None
                        }
                    }
                } else {
                    if let Some(selected) = connection.loadout_selection(&event) {
                        let backend = server.backend.clone();
                        let (profile, build) = (connection.profile().to_owned(), connection.build().app_build_id.clone());
                        let log = server.log.clone();
                        tokio::spawn(async move {
                            if let Err(error) = backend.select_loadout(&profile, &build, selected).await {
                                log.event("selected-loadout-not-saved", json!({"conn": conn, "error": format!("{error:#}")}));
                            }
                        });
                    }
                    Some(instance::Input::Client { conn, event })
                }
            }
            Input::Admin(command, answer) => Some(instance::Input::Admin { conn, command, answer }),
        };
        if let Some(input) = forward && instance.send(input).await.is_err() {
            return;
        }
    }
}

async fn leave_match(connection: &Connection, reason: i32, proxy: &crate::proxy::Proxy,
    game_session: &str, world: WorldKind) -> anyhow::Result<i32> {
    if world == WorldKind::Match && reason == 3 {
        proxy.return_with_party(game_session, connection.profile()).await?;
    } else {
        proxy.return_to_menu(connection.profile()).await?;
    }
    Ok(reason)
}

/// Saves a requested cosmetic, outfit or custom loadout; the backend refuses store items the
/// player does not own.
async fn save(connection: &Connection, request: anyhow::Result<Choice>, server: &Server) -> anyhow::Result<Choice> {
    let mut choice = request?;
    let profile = connection.profile();
    let build = &connection.build().app_build_id;
    match &mut choice {
        Choice::Booster { .. } => unreachable!("boosters are validated against the queue before saving"),
        Choice::Cosmetic(slot, item) => server.backend.equip(profile, build, slot.name(), *item).await?,
        Choice::Outfit { character, outfit, .. } => server.backend.equip(profile, build, &outfit_key(*character), *outfit).await?,
        Choice::Loadout(saved) => {
            saved.1 = server.backend.save_loadout(profile, build, saved.0.index, saved.0.save_mode(), &saved.1).await?;
        }
        Choice::LegacyOptIn { started, .. } => server.backend.legacy_opt_in(profile, *started).await?,
        Choice::PrestigeStart(state) => {
            let updated = server.backend.prestige_start(profile, build).await?;
            *state = Some(updated.prestige);
        }
        Choice::PrestigeUnlock { item, result } => {
            *result = Some(server.backend.prestige_unlock(profile, *item).await?);
        }
    }
    Ok(choice)
}

/// Short coalescing window for high-frequency movement/ack frames so 6v6 traffic packs into fewer
/// QUIC writes (and compresses better) without delaying combat or lifecycle events.
const COALESCE_WINDOW: Duration = Duration::from_millis(6);
const COALESCE_FLUSH_BYTES: usize = 1000;
/// How long the last movement may stay unconfirmed when nothing follows it.
const PROBE_AFTER: Duration = Duration::from_millis(200);

fn is_coalesceable(name: &str) -> bool {
    matches!(name, "remote-input" | "practice-input-checkpoint")
}

async fn write_events(mut recent: recent::Recent, mut send: quinn::SendStream, mut queue: Receiver<Outgoing>, log: EventLog,
    progress: Option<tokio::sync::watch::Sender<&'static str>>, mut encoder: Option<lz4::StreamEncoder>, mut packets: Option<Packets>) {
    let conn = recent.conn();
    let mut batch = Vec::with_capacity(WRITE_BATCH);
    let mut pending = Vec::with_capacity(WRITE_BATCH);
    let mut bytes = Vec::new();
    let mut wire = Vec::new();
    let (mut total_raw, mut total_wire, mut writes) = (0u64, 0u64, 0u64);
    // The longest a write waited for the transport, and the most events left waiting behind one.
    let (mut slowest_write, mut backlog) = (Duration::ZERO, 0usize);
    let mut last_report = Instant::now();
    loop {
        let mut probe = false;
        // News from the client can call for a packet by itself: actions that were lost go again at once.
        let received = match &packets {
            Some(link) => tokio::select! {
                received = queue.recv_many(&mut batch, WRITE_BATCH) => Some(received),
                () = link.news() => None,
                // Nothing followed the last movement, so nothing told yet whether it arrived.
                () = tokio::time::sleep(PROBE_AFTER), if link.waits() => { probe = true; None }
            },
            None => Some(queue.recv_many(&mut batch, WRITE_BATCH).await),
        };
        if received == Some(0) { break; }
        if let Some(link) = &mut packets && received.is_none() {
            link.take_news();
            if probe { link.probe(); }
            if link.is_empty() { continue; }
        }
        bytes.clear();
        let mut flush_now = received.is_none();
        for (name, frames) in batch.drain(..) {
            if !is_coalesceable(name) { flush_now = true; }
            bytes.extend_from_slice(&frames);
            pending.push((name, frames));
        }
        if !flush_now && bytes.len() < COALESCE_FLUSH_BYTES {
            let deadline = tokio::time::Instant::now() + COALESCE_WINDOW;
            while bytes.len() < COALESCE_FLUSH_BYTES && pending.len() < WRITE_BATCH {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() { break; }
                match tokio::time::timeout(remaining, queue.recv_many(&mut batch, WRITE_BATCH - pending.len())).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        for (name, frames) in batch.drain(..) {
                            if !is_coalesceable(name) { flush_now = true; }
                            bytes.extend_from_slice(&frames);
                            pending.push((name, frames));
                        }
                        if flush_now { break; }
                    }
                }
            }
        }
        let payload: &[u8] = if let (Some(link), Some(enc)) = (&mut packets, &mut encoder) {
            wire.clear();
            link.write(&pending, enc, &mut wire, &log);
            &wire
        } else if let Some(enc) = &mut encoder {
            wire.clear();
            enc.encode(&bytes, &mut wire);
            &wire
        } else {
            &bytes
        };
        let started = Instant::now();
        if !payload.is_empty() && let Err(error) = send.write_all(payload).await {
            log.event("runtime-stream-error", json!({"conn": conn, "type": 2, "error": error.to_string()}));
            return;
        }
        slowest_write = slowest_write.max(started.elapsed());
        backlog = backlog.max(queue.len());
        total_raw += bytes.len() as u64;
        total_wire += payload.len() as u64;
        writes += 1;
        if last_report.elapsed() >= NETWORK_REPORT_INTERVAL {
            log.event("s2c-wire-stats", json!({"conn": conn, "rawBytes": total_raw, "wireBytes": total_wire,
                "writes": writes, "lz4": encoder.is_some(), "maxWriteMs": slowest_write.as_millis() as u64,
                "maxBacklog": backlog, "packets": packets.as_mut().map(Packets::statistics)}));
            (total_raw, total_wire, writes) = (0, 0, 0);
            (slowest_write, backlog) = (Duration::ZERO, 0);
            last_report = Instant::now();
        }
        for (name, frames) in pending.drain(..) {
            if packet_logging_enabled() {
                log.event("sent-event", json!({"conn": conn, "name": name, "hex": hex::encode(&frames)}));
            }
            let phase = match name {
                "enter-world" | "match-enter-world" => Some("ready"),
                "match-in-game" => Some("playing"),
                "practice-session-ended" => Some("ended"),
                _ => None,
            };
            if let (Some(progress), Some(next)) = (&progress, phase) {
                progress.send_if_modified(|current| {
                    if *current == next { return false; }
                    *current = next;
                    true
                });
            }
            recent.add((name, frames));
        }
    }
}

struct RuntimeStream {
    conn: usize,
    connection: quinn::Connection,
    stream_type: u16,
    recv: quinn::RecvStream,
    no_receipts: Arc<AtomicBool>,
    packets: Option<packets::Incoming>,
    _keep_open: KeepOpen,
    _unused_send: Option<quinn::SendStream>,
}

async fn read_events(mut stream: RuntimeStream, events: Sender<Input>, log: EventLog) {
    let (conn, stream_type) = (stream.conn, stream.stream_type);
    let stream_id = u64::from(stream.recv.id());
    let mut frames = FrameReader::default();
    let mut magic_probe: Vec<u8> = Vec::with_capacity(4);
    let mut probe_done = false;
    let mut decoder: Option<lz4::StreamDecoder> = None;
    let mut decoded = Vec::new();
    let (mut total_wire, mut total_raw) = (0u64, 0u64);
    let mut last_report = Instant::now();
    loop {
        let read = match &mut stream.packets {
            // The stream first: a datagram in the same UDP packet was sent after it.
            Some(packets) => tokio::select! {
                biased;
                chunk = stream.recv.read_chunk(64 * 1024, true) => chunk,
                Some(datagram) = packets.datagrams.recv() => {
                    if let Some(frame) = packets.datagram(conn, &datagram, &log) && !deliver(conn, netcode::PACKET_INPUT, frame, &stream.connection, &events, &log).await { return; }
                    continue;
                }
            },
            None => stream.recv.read_chunk(64 * 1024, true).await,
        };
        let chunk = match read {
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
        total_wire += chunk.bytes.len() as u64;
        let mut incoming: &[u8] = &chunk.bytes;
        if !probe_done {
            while !incoming.is_empty() && magic_probe.len() < lz4::MAGIC.len() {
                magic_probe.push(incoming[0]);
                incoming = &incoming[1..];
                if magic_probe[magic_probe.len() - 1] != lz4::MAGIC[magic_probe.len() - 1] {
                    probe_done = true;
                    frames.push(&magic_probe);
                    magic_probe.clear();
                    break;
                }
            }
            if !probe_done && magic_probe.len() == lz4::MAGIC.len() {
                probe_done = true;
                magic_probe.clear();
                decoder = Some(lz4::StreamDecoder::with_controls(stream.packets.is_some()));
                stream.no_receipts.store(true, Ordering::Relaxed);
                log.event("c2s-lz4-enabled", json!({"conn": conn, "type": stream_type}));
            }
        }
        if let Some(dec) = &mut decoder {
            dec.push(incoming);
            decoded.clear();
            if let Err(error) = dec.decode_into(&mut decoded) {
                log.event("client-event-error", json!({"conn": conn, "type": stream_type, "error": format!("BCZ4 decode: {error:#}")}));
                stream.connection.close(0u32.into(), b"invalid compressed runtime stream");
                return;
            }
            total_raw += decoded.len() as u64;
            let mut at = 0;
            for (place, packet) in std::mem::take(&mut dec.controls) {
                frames.push(&decoded[at..place]);
                at = place;
                if !deliver_all(conn, stream_type, &mut frames, &stream.connection, &events, &log).await { return; }
                match stream.packets.as_mut().expect("controls need packets").ordered(&packet) {
                    Ok(None) => {}
                    Ok(Some(frame)) => if !deliver(conn, netcode::PACKET_INPUT, frame, &stream.connection, &events, &log).await { return; },
                    Err(error) => {
                        log.event("client-event-error", json!({"conn": conn, "type": stream_type, "error": format!("packet: {error:#}")}));
                        stream.connection.close(0u32.into(), b"invalid movement packet");
                        return;
                    }
                }
            }
            frames.push(&decoded[at..]);
        } else if probe_done {
            total_raw += incoming.len() as u64;
            frames.push(incoming);
        }
        if last_report.elapsed() >= Duration::from_secs(5) && total_wire > 0 {
            log.event("c2s-wire-stats", json!({"conn": conn, "type": stream_type, "wireBytes": total_wire,
                "rawBytes": total_raw, "lz4": decoder.is_some()}));
            (total_wire, total_raw) = (0, 0);
            last_report = Instant::now();
        }
        if !deliver_all(conn, stream_type, &mut frames, &stream.connection, &events, &log).await { return; }
    }
}

/// Passes on every complete frame; false when the session is over.
async fn deliver_all(conn: usize, stream_type: u16, frames: &mut FrameReader, connection: &quinn::Connection, events: &Sender<Input>, log: &EventLog) -> bool {
    loop {
        match frames.next_frame() {
            Ok(Some(frame)) => if !deliver(conn, stream_type, frame, connection, events, log).await { return false; },
            Ok(None) => return true,
            Err(error) => {
                log.event("client-event-error", json!({"conn": conn, "type": stream_type, "error": format!("{error:#}")}));
                connection.close(0u32.into(), b"invalid runtime frame");
                return false;
            }
        }
    }
}

fn packet_logging_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("XD_GAMESERVER_PACKET_LOG").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")))
}

async fn deliver(conn: usize, stream_type: u16, frame: Vec<u8>, connection: &quinn::Connection, events: &Sender<Input>, log: &EventLog) -> bool {
    let message = Message::parse(&frame);
    if packet_logging_enabled() {
        log.event("client-event", json!({"conn": conn, "type": stream_type, "hex": hex::encode(&frame),
            "delimiter": message.as_ref().ok().map(|m| m.opcode)}));
    }
    let Ok(message) = message else {
        connection.close(0u32.into(), b"invalid runtime message");
        return false;
    };
    events.send(Input::Client(ClientEvent { stream_type, frame, message })).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_reports_cover_only_what_happened_since_the_previous_reading() {
        let mut before = quinn::ConnectionStats::default();
        (before.path.sent_packets, before.path.lost_packets, before.path.lost_bytes) = (1000, 40, 9000);
        let mut now = before;
        (now.path.sent_packets, now.path.lost_packets, now.path.lost_bytes) = (1400, 43, 9600);
        let report = path_report(1, &before, &now);
        assert_eq!((&report["sentPackets"], &report["lostPackets"], &report["lostBytes"]), (&json!(400), &json!(3), &json!(600)));
        assert_eq!(report["lossPercent"], json!(0.75));
        assert_eq!(path_report(1, &now, &now)["lossPercent"], json!(0.));
        assert_eq!(strained(&before, &now), Some(false));
        assert_eq!(strained(&now, &now), None);
        now.path.lost_packets += 20;
        assert_eq!(strained(&before, &now), Some(true));
    }
    use crate::wire::message;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    const PROFILE: &str = "12345678-1234-5678-9012-345678901234";

    fn connection(build: &'static Build, kind: WorldKind) -> Connection {
        let folder = std::env::temp_dir().join(format!("battlecat-leave-test-{}-{}", std::process::id(), build.name));
        let log = EventLog::open(&folder).unwrap();
        Connection::new(build, PROFILE.to_owned(), kind != WorldKind::Menu, Default::default(), log, 1)
    }

    fn exit(build: &Build, body: &[u8]) -> ClientEvent {
        let frame = message(build.events.leave_match, body);
        ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame }
    }

    #[tokio::test]
    async fn leaving_gameplay_uses_the_verified_player_once_for_each_build() {
        for (build, world) in crate::build::all().iter().flat_map(|build| [WorldKind::Practice, WorldKind::Match]
            .into_iter().map(move |world| (build, world))) {
            let mut connection = connection(build, world);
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
            let reason = leave_match(&connection, connection.leave_match_request(&event).unwrap().unwrap(),
                &proxy, PROFILE, world).await.unwrap();
            assert_eq!(reason, 3);
            let expected = if world == WorldKind::Match { format!("menu-party {PROFILE} {PROFILE}\n") }
                else { format!("menu {PROFILE}\n") };
            assert_eq!(command.await.unwrap(), expected);
            connection.menu_return_requested(reason);
            assert!(connection.leave_match_request(&event).is_none(), "duplicate requests cannot move the next world");
        }
    }

    #[tokio::test]
    async fn malformed_and_menu_exit_requests_cannot_send_a_menu_command() {
        for build in crate::build::all() {
            let connection = connection(build, WorldKind::Practice);
            for body in [vec![], vec![0x80], vec![1], vec![12], vec![6, 0]] {
                assert!(connection.leave_match_request(&exit(build, &body)).unwrap().is_err());
            }
            let mut other = exit(build, &[6]);
            other.message.opcode = build.events.client_player_ready;
            assert!(connection.leave_match_request(&other).is_none());
            let menu = self::connection(build, WorldKind::Menu);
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
