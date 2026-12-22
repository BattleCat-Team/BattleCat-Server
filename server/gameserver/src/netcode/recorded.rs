//! Runs recorded matches through the packets: makes the coding table, checks that the game gets the same bytes, and
//! measures the traffic. The recordings hold players' data and are not part of the repository, so these tests are
//! ignored; `XD_RECORDINGS` names their folder.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use super::viewer::{Viewer, batch};
use super::*;
use crate::build::season3;
use crate::game::input::{self, RelayOrigin};
use crate::game::world::LOCAL_PLAYER;
use crate::wire::compact::coder::counted;
use crate::wire::compact::movement::{Action, TABLE};
use crate::wire::{FrameReader, IdTable, Message as Frame, Reader, hex, lz4};

/// What each UDP packet costs besides its content: IP, UDP and QUIC headers, and its share of acknowledgements.
const PACKET_COST: usize = 96;
/// That includes the header of a stream frame. A datagram's is about this much longer, and both together cost both.
const DATAGRAM_COST: usize = 1;
const STREAM_COST: usize = 8;

#[derive(Clone)]
enum Item { Movement(Movement), Ack(u32, i32), Other(Vec<Note>) }

#[derive(Clone)]
struct Event { at: f64, item: Item, bytes: Vec<u8> }

/// One player's view of a match: what the server sent, and the player's input batches.
#[derive(Clone, Default)]
struct Recording { sent: Vec<Event>, input: Vec<(f64, Vec<u8>)> }

fn frames(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut frames = FrameReader::default();
    frames.push(bytes);
    std::iter::from_fn(|| frames.next_frame().unwrap()).collect()
}

fn text<'a>(line: &'a str, name: &str) -> &'a str {
    let key = format!("\"{name}\":");
    let rest = &line[line.find(&key).unwrap() + key.len()..];
    rest.strip_prefix('"').map_or_else(|| rest.split([',', '}']).next().unwrap(), |rest| rest.split('"').next().unwrap())
}

fn milliseconds(line: &str) -> f64 {
    let utc = text(line, "utc");
    let parts: Vec<f64> = utc[11..utc.len() - 1].split(':').map(|part| part.parse().unwrap()).collect();
    (((utc[8..10].parse::<f64>().unwrap() * 24. + parts[0]) * 60. + parts[1]) * 60. + parts[2]) * 1000.
}

fn read(path: &std::path::Path) -> Recording {
    let text_of = std::fs::read_to_string(path).unwrap();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut most: HashMap<&str, usize> = HashMap::new();
    for line in text_of.lines() {
        if line.contains("\"remote-input\"") { *counts.entry(text(line, "conn")).or_default() += 1; }
        if line.contains("\"client-event\"") && line.contains("\"delimiter\":2,") { *most.entry(text(line, "conn")).or_default() += 1; }
    }
    let me = counts.iter().chain(most.iter()).filter(|(conn, _)| counts.is_empty() || counts.contains_key(*conn)).max_by_key(|(_, count)| **count).unwrap().0;
    let mut recording = Recording::default();
    let mut soldiers: HashMap<u32, ()> = HashMap::new();
    for line in text_of.lines().filter(|line| line.contains("\"sent-event\"") || line.contains("\"client-event\"")) {
        if text(line, "conn") != *me { continue; }
        let (at, bytes) = (milliseconds(line), hex::decode(text(line, "hex")).unwrap());
        if line.contains("\"client-event\"") {
            if text(line, "delimiter") == "2" { recording.input.push((at, bytes)); }
            continue;
        }
        let name = text(line, "name");
        let mut events = Vec::new();
        for bytes in frames(&bytes) {
            let message = Frame::parse(&bytes).unwrap();
            let events_of = &season3().events;
            let item = if name == "remote-input" && Some(message.opcode) == events_of.relayed_input {
                let (entity, recorded, tail) = input::recorded(&message.body).unwrap();
                soldiers.insert(entity, ());
                let seed = recorded.records[0].state.sequence - i32::from(tail[0] & 0x7f);
                Item::Movement(Movement { entity, seed, message: recorded })
            } else if name == "practice-input-checkpoint" && message.opcode == events_of.input_ack && message.body.ends_with(&[0, 0, 0]) {
                let mut r = Reader::new(&message.body);
                Item::Ack(r.uint().unwrap(), r.int().unwrap())
            } else {
                let mut notes = Vec::new();
                let soldier = Reader::new(&message.body).uint().ok().filter(|soldier| soldiers.contains_key(soldier));
                let noted = |event: &Event| matches!(&event.item, Item::Other(notes) if notes.iter().any(|note| !matches!(note, Note::Announces | Note::Acknowledges)));
                if let Some(soldier) = soldier && !events.iter().any(noted) {
                    match name { "remote-player" => notes.push(Note::Creates(soldier, 0)), "remote-respawn" => notes.push(Note::Resets(soldier)), "remote-use" => notes.push(Note::About(soldier)), _ => {} }
                }
                if message.opcode == events_of.id_table { notes.push(Note::Announces); }
                if message.opcode == events_of.input_ack { notes.push(Note::Acknowledges); }
                Item::Other(notes)
            };
            events.push(Event { at, item, bytes });
        }
        recording.sent.extend(events);
    }
    // The game counts a new soldier's records from just before the first one.
    let mut seeds = HashMap::new();
    for event in recording.sent.iter_mut().rev() {
        match &mut event.item {
            Item::Movement(movement) => { seeds.insert(movement.entity, movement.seed); }
            Item::Other(notes) => for note in notes { if let Note::Creates(soldier, seed) = note { *seed = seeds.get(soldier).copied().unwrap_or(-1); } },
            Item::Ack(..) => {}
        }
    }
    recording
}

/// A lobby of real players: recorded input from the given times on, relayed by the server's own code, as other soldiers with shifted times.
fn lobby(base: &Recording, pool: &[(f64, &[(f64, Vec<u8>)])], seconds: f64) -> Recording {
    let build = season3();
    let start = base.sent.iter().find(|event| matches!(event.item, Item::Ack(..))).unwrap().at + 5000.;
    let within = |at: f64| at >= start && at < start + seconds * 1000.;
    let mut out = Recording { sent: base.sent.iter().filter(|event| within(event.at) && !matches!(event.item, Item::Movement(_))).cloned().collect(),
        input: base.input.iter().filter(|(at, _)| within(*at)).cloned().collect() };
    for soldier in 0..11 {
        let (first, source) = pool[soldier % pool.len()];
        let from = first + (soldier / pool.len()) as f64 * 23000. + 3000.;
        let origin = [[-1695.038_9f32, -5.458_080_3, 279.632_87], [-1709.7655, -5.285_481_5, 196.585_53], [112.3411, 14.02257, -63.90151]][soldier % 3];
        let entity = 5000 + soldier as u32;
        let (mut latest, mut sent, mut history, mut playback, mut ids) = (None, None, input::History::default(), None, IdTable::default());
        for (at, bytes) in source.iter().filter(|(at, _)| *at < from + seconds * 1000.) {
            let body = Frame::parse(bytes).unwrap().body;
            if batch(&body).is_some_and(|batch| batch.records[0].state.delta == 0) { (latest, sent, history, playback) = (None, None, Default::default(), None); }
            let decoded = input::decode(build, &body, LOCAL_PLAYER, latest).unwrap();
            history.observe(&decoded);
            let relayed = input::relay(build, &body, LOCAL_PLAYER, latest, 100, &mut sent, RelayOrigin::sender(origin)).unwrap();
            latest = decoded.newest(latest).or(latest);
            let Some(mut relayed) = relayed.filter(|_| *at >= from) else { continue };
            relayed.complete_from(&history, 100, origin);
            let playback = playback.get_or_insert_with(|| input::Playback::after(latest.unwrap().sequence - 1));
            let Some(played) = relayed.play(playback) else { continue };
            ids.add(&played.ids());
            let movement = played.movement(entity, &ids).unwrap();
            let mut w = crate::wire::Writer::with_ids(&ids);
            w.uint(entity);
            played.write(&mut w);
            out.sent.push(Event { at: start + at - from + (soldier as f64 * 3.1) % 17., item: Item::Movement(movement), bytes: w.into_message(3) });
        }
    }
    out.sent.sort_by(|a, b| a.at.total_cmp(&b.at));
    out
}

/// The server's writes: as logged, or with its 6 ms window.
fn writes(sent: &[Event], logged: bool) -> Vec<&[Event]> {
    let (mut out, mut start, mut size, mut flush) = (Vec::new(), 0, 0, false);
    for at in 1..=sent.len() {
        size += sent[at - 1].bytes.len();
        flush |= matches!(sent[at - 1].item, Item::Other(_));
        let ends = at == sent.len() || if logged { sent[at].at - sent[at - 1].at > 1. } else { sent[at].at - sent[start].at > 6. || size >= 1000 || flush };
        if ends { out.push(&sent[start..at]); (start, size, flush) = (at, 0, false); }
    }
    out
}

#[derive(Debug, Default, Clone)]
struct Traffic { seconds: f64, down: usize, down_packets: usize, up: usize, up_packets: usize, movement: usize, stream: usize, lost: u64, again: u64, trace: Vec<u8>, parts: usize, costs: Vec<(&'static str, f64)>, output: HashMap<u32, Vec<u8>>, own: Vec<Vec<u8>>, spent: std::time::Duration }

impl Traffic {
    fn down(&self) -> f64 { (self.down + self.down_packets * PACKET_COST) as f64 / self.seconds }
    fn up(&self) -> f64 { (self.up + self.up_packets * PACKET_COST) as f64 / self.seconds }
}

/// Messages by soldier; acknowledgements under 0.
fn sorted(bytes: &[u8], into: &mut HashMap<u32, Vec<u8>>) {
    for frame in frames(bytes) {
        let message = Frame::parse(&frame).unwrap();
        let soldier = if message.opcode == 3 { Reader::new(&message.body).uint().unwrap() } else { 0 };
        into.entry(soldier).or_default().extend(frame);
    }
}

fn seconds(recording: &Recording) -> f64 {
    // Pauses between matches do not count.
    recording.sent.windows(2).map(|pair| pair[1].at - pair[0].at).filter(|pause| *pause < 500.).sum::<f64>() / 1000.
}

/// Today's traffic: everything on compressed streams.
fn today(recording: &Recording, logged: bool) -> Traffic {
    let mut traffic = Traffic { seconds: seconds(recording), ..Traffic::default() };
    let mut encoder = lz4::StreamEncoder::default();
    for write in writes(&recording.sent, logged) {
        let raw: Vec<u8> = write.iter().flat_map(|event| event.bytes.clone()).collect();
        for event in write { if !matches!(event.item, Item::Other(_)) { sorted(&event.bytes, &mut traffic.output); } }
        let mut wire = Vec::new();
        encoder.encode(&raw, &mut wire);
        traffic.down += wire.len();
        traffic.down_packets += wire.len().div_ceil(1200);
    }
    let mut encoder = lz4::StreamEncoder::default();
    for (_, bytes) in &recording.input {
        let mut wire = Vec::new();
        encoder.encode(bytes, &mut wire);
        traffic.up += wire.len();
        traffic.up_packets += wire.len().div_ceil(1200);
    }
    traffic
}

/// The same through the packets, both ways, with the network's delay and loss.
fn packets(recording: &Recording, logged: bool, features: Features, table: &'static [u16], delay: f64, loss: f64) -> Traffic {
    enum What<'a> { Write(&'a [Event]), Input(&'a [u8]), Down(Vec<u8>), Stream(Vec<(u8, Vec<u8>)>), Up(Vec<u8>, bool) }
    let mut traffic = Traffic { seconds: seconds(recording), ..Traffic::default() };
    let mut queue = BinaryHeap::new();
    let mut things: Vec<Option<What>> = Vec::new();
    macro_rules! put { ($at:expr, $what:expr) => { { queue.push(Reverse((($at * 1000.) as i64, things.len()))); things.push(Some($what)); } } }
    for write in writes(&recording.sent, logged) { put!(write.last().unwrap().at, What::Write(write)); }
    // A batch arrived half a round trip after it was sent; the recorded time is that of its arrival.
    for (at, bytes) in &recording.input { put!(at - delay - 0.2, What::Input(bytes)); }
    let (mut server, mut client, mut uplink) = (Downlink::new(features, table), Viewer::new(features, table), Uplink::new(features, table, 2));
    let (mut encoder, mut up_encoder) = (lz4::StreamEncoder::default(), lz4::StreamEncoder::default());
    let mut random = 0x9e37_79b9_7f4a_7c15u64;
    let mut lost = move || { random ^= random << 13; random ^= random >> 7; random ^= random << 17; ((random >> 11) as f64) / ((1u64 << 53) as f64) < loss };
    let mut costs = HashMap::<&'static str, f64>::new();
    let (mut stream_free, mut up_free, mut starts) = (0f64, 0f64, 0);
    while let Some(Reverse((at, index))) = queue.pop() {
        let (now, at) = ((at / 1000) as u64, at as f64 / 1000.);
        let mut out = Vec::new();
        match things[index].take().unwrap() {
            What::Write(events) => {
                let (mut raw, mut wire, mut controls) = (Vec::new(), Vec::new(), Vec::new());
                for event in events {
                    match &event.item {
                        Item::Movement(movement) => { traffic.parts += 1; server.movement(movement); }
                        Item::Ack(player, sequence) => server.acknowledge(*player, *sequence),
                        Item::Other(notes) => {
                            raw.extend(&event.bytes);
                            if let Some(control) = server.stream(notes) {
                                encoder.encode(&std::mem::take(&mut raw), &mut wire);
                                lz4::control(&[&[0], control.as_slice()].concat(), &mut wire);
                                controls.push((0, control));
                            }
                        }
                    }
                }
                if !raw.is_empty() { encoder.encode(&raw, &mut wire); }
                server.report(uplink.window());
                counted::costs();
                let start = std::time::Instant::now();
                let (packets, oversized) = server.packets(1155);
                traffic.spent += start.elapsed();
                for (field, bits) in counted::costs() { *costs.entry(field).or_default() += bits / 8.; }
                for group in oversized { lz4::control(&[&[1], group.as_slice()].concat(), &mut wire); controls.push((1, group)); }
                let content = packets.iter().map(|packet| packet.len() + DATAGRAM_COST).sum::<usize>() + wire.len() + if packets.is_empty() || wire.is_empty() { 0 } else { STREAM_COST };
                traffic.movement += content - wire.len();
                traffic.stream += wire.len();
                traffic.down += content;
                traffic.down_packets += content.div_ceil(1200);
                if !controls.is_empty() {
                    // QUIC puts datagrams ahead of what the stream carries from the same moment.
                    stream_free = stream_free.max(at + delay + 0.1 + if lost() { 2. * delay + 10. } else { 0. });
                    put!(stream_free, What::Stream(controls));
                }
                for packet in packets { if !lost() { put!(at + delay, What::Down(packet)); } }
            }
            What::Input(bytes) => {
                let mut message = batch(&Frame::parse(bytes).unwrap().body).expect("an input batch");
                let (packet, ordered) = client.input(message.clone(), now).unwrap_or_else(|| {
                    // The recording starts here, or a new match.
                    starts += 1;
                    crate::wire::compact::native::complete(&mut message.records[0].state);
                    client.input(message, now).unwrap()
                });
                let size = if ordered {
                    let mut wire = Vec::new();
                    lz4::control(&packet, &mut wire);
                    wire.len()
                } else { packet.len() + DATAGRAM_COST };
                let _ = &mut up_encoder;
                traffic.up += size;
                traffic.up_packets += size.div_ceil(1200);
                if ordered {
                    up_free = up_free.max(at + delay + if lost() { 2. * delay + 10. } else { 0. });
                    put!(up_free, What::Up(packet, true));
                } else if !lost() { put!(at + delay, What::Up(packet, false)); }
            }
            What::Down(packet) => { client.datagram(&packet, now, &mut out); }
            What::Stream(controls) => for (kind, control) in controls { if kind == 0 { client.control(&control, now, &mut out); } else { client.oversized(&control, now); } },
            What::Up(packet, ordered) => {
                let read = if ordered { Some(uplink.stream(&packet).unwrap()) } else { uplink.datagram(&packet).unwrap() };
                if let Some(read) = read {
                    if let Some(report) = read.report { server.received(&report); }
                    traffic.own.extend(read.batch);
                }
            }
        }
        client.flush(now, &mut out);
        sorted(&out, &mut traffic.output);
    }
    assert!(starts < 10, "{starts} inputs without a base");
    traffic.trace = client.trace;
    (traffic.lost, traffic.again) = (server.counts.lost, server.counts.again);
    traffic.costs = costs.into_iter().collect();
    traffic.costs.sort_by(|a, b| b.1.total_cmp(&a.1));
    traffic
}

fn folder() -> std::path::PathBuf { std::env::var_os("XD_RECORDINGS").expect("XD_RECORDINGS").into() }

const BOTH: Features = Features { movement: true, input: true, compact: true, rounded: false };

/// Makes `table.bin` from the recordings in `training`, and the first half of `production-match-15ms.ndjson`.
#[test]
#[ignore]
fn train() {
    let folder = folder();
    let mut recordings: Vec<Recording> = std::thread::scope(|scope| std::fs::read_dir(folder.join("training")).unwrap()
        .map(|entry| scope.spawn(move || read(&entry.unwrap().path()))).collect::<Vec<_>>().into_iter().map(|thread| thread.join().unwrap()).collect());
    let production = read(&folder.join("production-match-15ms.ndjson")).input;
    let logged = recordings.len();
    let mut pool: Vec<_> = recordings.iter().map(|recording| (recording.input[0].0, &recording.input[..])).collect();
    pool.push((production[0].0, &production[..production.len() / 2]));
    let full = lobby(&recordings[0], &pool, 200.);
    recordings.push(full);
    let neutral: &'static [u16] = vec![1 << 15; TABLE].leak();
    let mut counts = vec![[0u32; 2]; TABLE];
    std::thread::scope(|scope| {
        let mut threads = Vec::new();
        for (at, recording) in recordings.iter().enumerate() {
            for delay in [4., 15., 40., 80., 125.] {
                for rounded in [false, true] {
                    threads.push(scope.spawn(move || {
                        counted::start(TABLE);
                        packets(recording, at < logged, Features { rounded, ..BOTH }, neutral, delay, 0.01);
                        counted::take()
                    }));
                }
            }
            for thread in threads.drain(..) { for (sum, add) in counts.iter_mut().zip(thread.join().unwrap()) { sum[0] += add[0]; sum[1] += add[1]; } }
        }
    });
    let bytes: Vec<u8> = counted::table(&counts).into_iter().flat_map(u16::to_le_bytes).collect();
    std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/wire/compact/table.bin"), bytes).unwrap();
}

/// Without loss the game gets exactly what it gets today, and the savings are as measured before.
#[test]
#[ignore]
fn compare() {
    let folder = folder();
    let (local, production) = (read(&folder.join("local-match-160ms.ndjson")), read(&folder.join("production-match-15ms.ndjson")));
    // The first half made the table.
    let full = lobby(&local, &[(local.input[0].0, &local.input), (production.input[production.input.len() / 2].0, &production.input)], 240.);
    std::thread::scope(|scope| for (name, recording, logged) in [("12 players", &full, false), ("1 player + 11 bots", &local, true)] {
        let before = std::sync::Arc::new(today(recording, logged));
        for (compact, rounded, delay, loss) in [(true, false, 7.5, 0.), (true, false, 40., 0.), (true, false, 80., 0.), (true, true, 80., 0.), (false, false, 80., 0.), (true, false, 80., 0.01), (true, false, 80., 0.03)] {
            let before = before.clone();
            scope.spawn(move || {
                let after = packets(recording, logged, Features { compact, rounded, ..BOTH }, table(), delay, loss);
                if let Some(folder) = std::env::var_os("XD_TRACES") && logged && (rounded || !compact || loss == 0.03) {
                    let name = format!("recorded-{compact}-{rounded}.trace");
                    std::fs::write(std::path::PathBuf::from(folder).join(name), [&[u8::from(compact) | u8::from(rounded) << 1], &after.trace[..]].concat()).unwrap();
                }
                let percent = |after: f64, before: f64| 100. * (after / before - 1.);
                let seconds = before.seconds;
                println!("{name}: {:>3} ms {:>2}% {} {}: down {:.1} -> {:.1} KB/s ({:+.1}%; packets' content {:.1}, stream {:.1}), up {:.1} -> {:.1} ({:+.1}%), lost {}, again {}", 2. * delay, loss * 100.,
                    if compact { "compact" } else { "plain  " }, if rounded { "2 mm " } else { "exact" }, before.down() / 1000., after.down() / 1000., percent(after.down(), before.down()),
                    after.movement as f64 / seconds / 1000., after.stream as f64 / seconds / 1000.,
                    before.up() / 1000., after.up() / 1000., percent(after.up(), before.up()), after.lost, after.again);
                if compact && loss == 0. { println!("  {name} {:>3} ms: bytes per message: {}; {:.0} packets/s, {:.0} messages/s, writing them takes {:.2} ms per second", 2. * delay, after.costs.iter().map(|(field, bytes)| format!("{field} {:.2}", bytes / after.parts as f64)).collect::<Vec<_>>().join(", "),
                    after.down_packets as f64 / seconds, after.parts as f64 / seconds, after.spent.as_secs_f64() * 1000. / seconds); }
                if loss == 0. && !rounded {
                    for (soldier, bytes) in &before.output {
                        let empty = Vec::new();
                        let got = after.output.get(soldier).unwrap_or(&empty);
                        if *soldier == 0 || !logged { continue; }
                        // Messages may be split; the records are the same.
                        let (got, expected) = (records(got), records(bytes));
                        let at = got.iter().zip(&expected).position(|(got, expected)| got != expected);
                        assert!(at.is_none() && got.len() == expected.len(), "{name} {delay}: record {at:?} of soldier {soldier}: {:?} instead of {:?}", at.map(|at| &got[at]), at.map(|at| &expected[at]));
                    }
                }
            });
        }
    });
}

fn records(bytes: &[u8]) -> Vec<(i64, crate::wire::compact::movement::Record, u8)> {
    frames(bytes).iter().flat_map(|frame| {
        let (_, message, tails) = input::recorded(&Frame::parse(frame).unwrap().body).unwrap();
        message.records.into_iter().zip(tails).map(move |(record, tail)| (message.base, record, tail))
    }).collect()
}

/// Compares what a real client's game got and sent, as a test build of the client patch wrote down, with the server's
/// log of the same match: `XD_LIVE` is the path of both files without `.trace` and `.ndjson`.
#[test]
#[ignore]
fn live() {
    let Some(path) = std::env::var_os("XD_LIVE").map(std::path::PathBuf::from) else { return };
    let recording = read(&path.with_extension("ndjson"));
    let trace = std::fs::read_to_string(path.with_extension("trace")).unwrap();
    let (mut got, mut own) = (HashMap::<u32, Vec<Action>>::new(), Vec::new());
    let mut records = HashMap::<u32, usize>::new();
    let mut played = HashMap::<u32, i32>::new();
    for line in trace.lines() {
        let parts: Vec<&str> = line.split(' ').collect();
        let [kind, _, content] = parts[..] else { continue };
        let Ok(message) = hex::decode(content) else { continue };
        match (kind, message[0]) {
            ("r", 3) => {
                let (entity, message, tails) = input::recorded(&message[1..]).unwrap();
                // The game plays a record once it played the one its last byte points at; others pile up.
                for (record, tail) in message.records.iter().zip(&tails) {
                    let (sequence, back) = (record.state.sequence, i32::from(tail & 0x7f));
                    let last = played.entry(entity).or_insert(sequence - back);
                    // The next match creates its soldiers anew.
                    if record.state.delta == 0 && sequence < *last - 256 { *last = sequence - back; }
                    if sequence - back > *last || sequence <= *last || (record.state.delta != 0 && record.state.delta as i32 > back) {
                        println!("stuck {entity} at {}: sequence {sequence}, {back} back, delta {}, played up to {last}", parts[1], record.state.delta);
                    }
                    *last = sequence.max(*last);
                }
                *records.entry(entity).or_default() += message.records.len();
                got.entry(entity).or_default().extend(message.records.into_iter().flat_map(|record| record.actions));
            }
            ("s", 2) => own.push(message[1..].to_vec()),
            _ => {}
        }
    }
    let (mut sent, mut times, mut resets) = (HashMap::<u32, Vec<Action>>::new(), HashMap::<u32, Vec<f64>>::new(), HashMap::<u32, Vec<f64>>::new());
    for event in &recording.sent {
        match &event.item {
            Item::Movement(movement) => for action in movement.message.records.iter().flat_map(|record| &record.actions) {
                sent.entry(movement.entity).or_default().push(action.clone());
                times.entry(movement.entity).or_default().push(event.at);
            },
            Item::Other(notes) => for note in notes { if let Note::Resets(soldier) | Note::Creates(soldier, _) = note { resets.entry(*soldier).or_default().push(event.at); } },
            Item::Ack(..) => {}
        }
    }
    let (mut all, mut missing, mut extra) = (0, 0, 0);
    for (entity, sent) in &sent {
        let got = got.remove(entity).unwrap_or_default();
        all += sent.len();
        // Both in order: walk through them, and look a little ahead after a difference.
        let (mut a, mut b) = (0, 0);
        while a < sent.len() && b < got.len() {
            if sent[a] == got[b] { a += 1; b += 1; continue; }
            let skip = (1..200).find_map(|skip| (0..=skip).find(|x| sent.get(a + x).is_some_and(|one| got.get(b + skip - x) == Some(one))).map(|x| (x, skip - x)));
            let (x, y) = skip.unwrap_or((1, 1));
            let before = |at: usize| resets.get(entity).and_then(|resets| resets.iter().find(|reset| **reset >= times[entity][at])).map_or(-1., |reset| reset - times[entity][at]);
            println!("soldier {entity}: {x} missing at {a} of {}, {y} not sent, sent at {:.0?}, this many ms before a respawn: {:.0?}", sent.len(), (a..a + x).map(|at| times[entity][at]).collect::<Vec<_>>(), (a..a + x).map(before).collect::<Vec<_>>());
            (a, b, missing, extra) = (a + x, b + y, missing + x, extra + y);
        }
        if a < sent.len() { println!("soldier {entity}: the last {} of {} missing", sent.len() - a, sent.len()); }
        (missing, extra) = (missing + sent.len() - a, extra + got.len() - b);
    }
    let server: std::collections::HashSet<Vec<u8>> = recording.input.iter().filter_map(|(_, bytes)| batch(&Frame::parse(bytes).unwrap().body))
        .map(|message| [&message.records[0].state.sequence.to_le_bytes()[..], message.records[0].actions.first().map_or(&[][..], |action| &action.bytes)].concat()).collect();
    let mine: Vec<Vec<u8>> = own.iter().filter_map(|body| batch(body)).filter(|message| message.records[0].actions.first().is_some_and(|list| list.bytes != [0]))
        .map(|message| [&message.records[0].state.sequence.to_le_bytes()[..], &message.records[0].actions[0].bytes].concat()).collect();
    println!("{}: {} records, {all} actions sent, {missing} never arrived, {extra} not sent; own batches with actions {}, {} not at the server",
        path.display(), records.values().sum::<usize>(), mine.len(), mine.iter().filter(|one| !server.contains(*one)).count());
}
