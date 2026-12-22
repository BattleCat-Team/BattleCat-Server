use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Range;

use super::viewer::Viewer;
use super::*;
use crate::wire::compact::movement::{Action, COMPLETE, Record, State, TABLE, WHOLE_LIST};
use crate::wire::compact::native::{self, ACTIONS, HEALTH};
use crate::wire::{FrameReader, Message as Frame, Reader, Writer, message as frame};

const RELAYED: u16 = 3;
const ACK: u16 = 36;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 }
    fn below(&mut self, limit: u64) -> u64 { (self.next() >> 11) % limit }
    fn chance(&mut self, of: f64) -> bool { (self.next() >> 11) as f64 / ((1u64 << 53) as f64) < of }
}

/// Made-up actions: how many bytes they have, and where their booleans are.
fn shape(index: u16) -> (usize, &'static [u16]) {
    match index { 0 => (6, &[2]), 1 => (4, &[]), 7 => (12, &[4, 4, 9]), 12 => (70, &[5, 20, 20, 20, 33, 70]), _ => (30, &[0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 29]) }
}

/// A soldier whose client sends records: walking, turning, shooting, dying.
struct Source { state: State, random: Random, action: u32, sent: BTreeMap<i32, State>, whole: bool }

impl Source {
    fn new(seed: u64) -> Self {
        let mut random = Random(seed * 7919 + 1);
        let state = State { flags: COMPLETE, sequence: random.below(5000) as i32 + 10, clock: random.below(1 << 30) as i64, turn: [100, 5, 1000],
            health: 100, buttons: 127, position: [12.5f32, 3.0, -7.25].map(f32::to_bits), ..State::default() };
        Self { state, random, action: 0, sent: BTreeMap::new(), whole: true }
    }

    fn record(&mut self) -> Record {
        let (random, before) = (&mut self.random, self.state.clone());
        let mut state = before.clone();
        state.sequence += 1;
        state.clock += 8 + random.below(8) as i64;
        state.flags = 0;
        if random.chance(0.3) {
            let way = [[0, 0], [0, 32767], [23170, 23170], [12000, 30000], [-32767, 0]][random.below(5) as usize];
            state.push = [way[0] * 3 / 4, way[1] * 3 / 4, way[0], way[1]];
            state.flags |= 1;
        }
        if random.chance(0.7) { state.turn = [(state.turn[0] + random.below(600) as i32) & 0xffff, random.below(4000) as i32 - 2000, 1000 + random.below(50) as i32]; state.flags |= 2; }
        if random.chance(0.8) { for axis in 0..3 { state.position[axis] = (f32::from_bits(state.position[axis]) + random.below(100) as f32 / 999.).to_bits(); } state.flags |= 4; }
        if random.chance(0.05) { state.stance = random.below(8) as u8; state.flags |= 8; }
        if random.chance(0.03) { state.health = random.below(101) as i32; state.flags |= HEALTH; }
        state.delta = 1 + random.below(3) as u32;
        if self.whole || !self.sent.contains_key(&(state.sequence - state.delta as i32)) || state.flags & HEALTH != 0 || random.chance(0.02) { native::complete(&mut state); }
        else {
            // A longer step back must still describe the same state.
            let base = &self.sent[&(state.sequence - state.delta as i32)];
            let mut filled = state.clone();
            native::fill(&mut filled, base);
            state = State { flags: state.flags, ..filled };
        }
        self.whole = false;
        let mut actions = Vec::new();
        if random.chance(0.25) {
            state.flags |= ACTIONS;
            for _ in 0..1 + random.below(3) {
                let index = [0, 1, 7, 12, 13][random.below(5) as usize];
                let (length, places) = shape(index);
                self.action += 1;
                let mut bytes: Vec<u8> = self.action.to_le_bytes().to_vec();
                bytes.resize(length, 0);
                for byte in bytes.iter_mut().skip(4) { if random.chance(0.5) { *byte = random.next() as u8; } }
                actions.push(Action { index, bytes, bits: places.iter().map(|place| (*place, random.chance(0.5))).collect() });
            }
        }
        self.sent.insert(state.sequence, state.clone());
        while self.sent.len() > 64 { self.sent.pop_first(); }
        self.state = state.clone();
        Record { state, actions }
    }

    /// One batch, as the relay passes it on: left-out fields are zero there.
    fn movement(&mut self, entity: u32, seed: i32) -> Movement {
        let count = [1, 1, 1, 2, 2, 11][self.random.below(6) as usize];
        let base = self.state.clock;
        let records = (0..count).map(|_| { let mut record = self.record(); blank(&mut record.state); record }).collect();
        Movement { entity, seed, message: Message { base, origin: [0; 3], records } }
    }
}

/// Clears the fields the flags leave out, as they are after reading a message.
fn blank(state: &mut State) {
    // `fill` copies what the flags leave out; with inverted flags that is what they name.
    let mut named = State { flags: !state.flags, ..State::default() };
    native::fill(&mut named, state);
    *state = State { flags: state.flags, sequence: state.sequence, delta: state.delta, clock: state.clock, ..named };
}

/// The server's plain message, as clients without packets get it.
fn plain(movement: &Movement, newest: &mut i32) -> Vec<u8> {
    let mut w = Writer::default();
    w.uint(movement.entity);
    w.i64(movement.message.base);
    w.byte(movement.message.records.len() as u8);
    for record in &movement.message.records {
        let distance = (record.state.sequence - *newest).clamp(1, 127) as u8;
        *newest = record.state.sequence;
        native::write(&mut w, movement.message.base, &record.state, &record.actions, 0x80 | distance);
    }
    frame(RELAYED, &w.into_bytes())
}

/// What a client's game makes of the messages: checks what its own checks and playback need.
#[derive(Default)]
struct Game { soldiers: HashMap<u32, Played>, acks: Vec<(i32, i64)>, sent: HashMap<(u32, i32), State>, rounded: bool, made_up: usize }

#[derive(Default)]
struct Played { states: BTreeMap<i32, State>, newest: i32, actions: Vec<Action>, health: Vec<i32>, records: usize, whole: usize }

impl Game {
    fn soldier(&mut self, entity: u32, seed: i32) { self.soldiers.insert(entity, Played { newest: seed, ..Played::default() }); }

    /// A respawn changes nothing about what the game played so far; only the test starts over.
    fn respawn(&mut self, entity: u32) {
        let soldier = self.soldiers.get_mut(&entity).expect("a respawn of a soldier that does not exist");
        soldier.actions.clear();
        soldier.health.clear();
    }

    fn take(&mut self, bytes: &[u8]) {
        let mut frames = FrameReader::default();
        frames.push(bytes);
        while let Some(frame) = frames.next_frame().unwrap() {
            let message = Frame::parse(&frame).unwrap();
            let mut r = Reader::new(&message.body);
            if message.opcode == ACK {
                assert_eq!(r.uint().unwrap(), 1);
                self.acks.push((r.int().unwrap(), r.i64().unwrap()));
                assert_eq!(r.rest(), [0, 0, 0]);
                continue;
            }
            assert_eq!(message.opcode, RELAYED);
            let (entity, base) = (r.uint().unwrap(), r.i64().unwrap());
            let soldier = self.soldiers.get_mut(&entity).expect("movement of a soldier that does not exist");
            for _ in 0..r.byte().unwrap() {
                let mut state = native::read_head(&mut r, base).unwrap();
                if state.delta == 0 { assert_eq!(state.flags, COMPLETE, "DELTA-08: a complete record names every field"); soldier.whole += 1; }
                else { let base = state.sequence - state.delta as i32; native::fill(&mut state, soldier.states.get(&base).expect("DELTA-42: a record whose base never came")); }
                if state.flags & ACTIONS != 0 {
                    for _ in 0..r.byte().unwrap() {
                        let index = r.u16().unwrap();
                        let (length, places) = shape(index);
                        let (mut bytes, mut bits) = (Vec::new(), Vec::new());
                        for place in places { bytes.extend_from_slice(r.bytes(usize::from(*place) - bytes.len()).unwrap()); bits.push((*place, r.boolean().unwrap())); }
                        bytes.extend_from_slice(r.bytes(length - bytes.len()).unwrap());
                        soldier.actions.push(Action { index, bytes, bits });
                    }
                }
                let last = r.byte().unwrap();
                assert!(state.sequence > soldier.newest, "records play in order");
                assert_eq!(i32::from(last & 0x7f), state.sequence - soldier.newest, "DELTA-42: only a record that points at the newest one lets the next ones play");
                assert_eq!(last & 0x80, 0x80);
                soldier.newest = state.sequence;
                // Records made up on the way have another time than the soldier's own of that number.
                if let Some(sent) = self.sent.get(&(entity, state.sequence)).filter(|sent| sent.clock == state.clock) {
                    assert_eq!((state.push, state.turn, state.stance, state.buttons), (sent.push, sent.turn, sent.stance, sent.buttons), "{entity} at {}", state.sequence);
                    let off = |axis: usize| (f32::from_bits(state.position[axis]) - f32::from_bits(sent.position[axis])).abs();
                    assert!(if self.rounded { (0..3).all(|axis| off(axis) <= 0.0021) } else { state.position == sent.position }, "{entity} at {}", state.sequence);
                } else { self.made_up += 1; }
                if soldier.health.last() != Some(&state.health) { soldier.health.push(state.health); }
                soldier.records += 1;
                soldier.states.insert(state.sequence, state);
            }
            r.finish().unwrap();
        }
    }
}

const NEUTRAL: [u16; TABLE] = [1 << 15; TABLE];

/// The table in use, or one without knowledge before it was made.
fn any_table() -> &'static [u16] { if TABLE_BYTES.len() == 2 * TABLE { table() } else { &NEUTRAL } }

/// Writes exchanges down for the test of the client patch's own code (`src/netcode/check.cpp` there), into `XD_TRACES`.
#[test]
#[ignore]
fn traces() {
    let folder = std::path::PathBuf::from(std::env::var_os("XD_TRACES").expect("XD_TRACES"));
    std::thread::scope(|scope| for (at, (delay, loss, late)) in [(5, 0., 0.), (15, 0.03, 0.), (80, 0.01, 0.02), (150, 0.2, 0.05)].into_iter().enumerate() {
        for (compact, rounded, input) in [(true, false, true), (true, true, true), (false, false, true), (true, false, false)] {
            let folder = &folder;
            scope.spawn(move || {
                let outcome = play(Features { movement: true, input, compact, rounded }, delay, loss, late, 70 + at as u64, 1500, at % 2 == 1, if at == 1 { 6000..9000 } else { 0..0 });
                let name = format!("{at}-{}{}{}.trace", if compact { "compact" } else { "plain" }, if rounded { "-rounded" } else { "" }, if input { "" } else { "-movement-only" });
                std::fs::write(folder.join(name), [&[u8::from(compact) | u8::from(rounded) << 1 | u8::from(!input) << 2], &outcome.trace[..]].concat()).unwrap();
            });
        }
    });
}

fn all_features() -> impl Iterator<Item = Features> {
    [(true, true), (true, false), (false, true)].into_iter().map(|(input, compact)| Features { movement: true, input, compact, rounded: false })
}

/// Packets on their way, by arrival time.
struct Wire<T> { delay: u64, loss: f64, late: f64, outage: Range<u64>, random: Random, queue: VecDeque<(u64, T)> }

impl<T> Wire<T> {
    fn new(delay: u64, loss: f64, late: f64, outage: &Range<u64>, seed: u64) -> Self { Self { delay, loss, late, outage: outage.clone(), random: Random(seed), queue: VecDeque::new() } }
    fn send(&mut self, now: u64, packet: T) {
        if self.random.chance(self.loss) || self.outage.contains(&now) { return; }
        let at = now + self.delay + if self.random.chance(self.late) { 25 } else { 0 };
        let place = self.queue.partition_point(|(other, _)| *other <= at);
        self.queue.insert(place, (at, packet));
    }
    /// An ordered stream: a lost message comes a round trip later and holds up the rest.
    fn send_ordered(&mut self, now: u64, packet: T) {
        let again = if self.random.chance(self.loss) { 2 * self.delay + 10 } else { 0 };
        let now = if self.outage.contains(&now) { self.outage.end } else { now };
        let at = (now + self.delay + again).max(self.queue.back().map_or(0, |(at, _)| *at));
        self.queue.push_back((at, packet));
    }
    fn take(&mut self, now: u64) -> Option<T> { if self.queue.front().is_some_and(|(at, _)| *at <= now) { self.queue.pop_front().map(|(_, packet)| packet) } else { None } }
}

/// Both sides in a match, over a connection with these properties, on which nothing arrives during `outage`. Returns the client's game, and what
/// each soldier did and the client's own batches as sent and received.
struct Outcome { game: Game, expected: HashMap<u32, (Vec<Action>, Vec<i32>, Vec<u8>)>, output: Vec<u8>, own: (Vec<Vec<u8>>, Vec<Vec<u8>>), counts: super::downlink::Counts, trace: Vec<u8> }

fn play(features: Features, delay: u64, loss: f64, late: f64, seed: u64, ticks: u64, respawns: bool, outage: Range<u64>) -> Outcome {
    let table = any_table();
    let (mut server, mut client) = (Downlink::new(features, table), Viewer::new(features, table));
    let mut uplink = Uplink::new(features, table, 2);
    let (mut down, mut stream) = (Wire::new(delay, loss, late, &outage, seed + 1), Wire::new(delay, loss, 0., &outage, seed + 2));
    let (mut up, mut up_stream) = (Wire::new(delay, loss, late, &outage, seed + 3), Wire::new(delay, loss, 0., &outage, seed + 4));
    // Nothing gets lost then, not even at a respawn.
    let perfect = loss == 0. && late == 0. && outage.is_empty();
    let mut soldiers: Vec<(u32, i32, Source, i32)> = (0..11).map(|n| { let source = Source::new(seed * 100 + n); (3000 + n as u32, source.state.sequence, source, 0) }).collect();
    for soldier in &mut soldiers { soldier.3 = soldier.1; }
    let mut own = Source::new(seed * 100 + 77);
    let mut random = Random(seed + 9);
    let mut game = Game { rounded: features.rounded, ..Game::default() };
    let mut expected: HashMap<u32, (Vec<Action>, Vec<i32>, Vec<u8>)> = HashMap::new();
    let (mut output, mut sent_own, mut got_own) = (Vec::new(), Vec::new(), Vec::new());
    let mut untouched = Vec::new();
    // Creation goes on the stream, and names every soldier.
    let created: Vec<Note> = soldiers.iter().map(|soldier| Note::Creates(soldier.0, soldier.1)).collect();
    stream.send_ordered(0, (server.stream(&created).unwrap(), soldiers.iter().map(|soldier| (soldier.0, Some(soldier.1))).collect::<Vec<_>>()));
    let end = ticks * 11 + 40 * delay + 1500;
    for now in 0..end {
        if now % 11 == 0 {
            // The last moments are quiet, so that everything can arrive.
            let busy = now < ticks * 11;
            if busy {
                for soldier in &mut soldiers {
                    // Respawns come before and after the movement of the same moment.
                    for step in 0..3 {
                        if step != 1 {
                            if !respawns || !random.chance(0.002) { continue; }
                            // As the session does: what came before the event still counts.
                            for packet in server.packets(1155).0 { down.send(now, packet); }
                            soldier.1 = soldier.2.state.sequence;
                            soldier.3 = soldier.1;
                            // Nothing after a respawn builds on a record from before it (`Playback::has_base`).
                            soldier.2.sent.clear();
                            if !perfect { expected.insert(soldier.0, Default::default()); }
                            let again = !perfect && random.chance(0.3);
                            let note = if again { Note::Creates(soldier.0, soldier.1) } else { Note::Resets(soldier.0) };
                            stream.send_ordered(now, (server.stream(&[note]).unwrap(), vec![(soldier.0, again.then_some(soldier.1))]));
                            continue;
                        }
                        if random.chance(0.02) { stream.send_ordered(now, (server.stream(&[if random.chance(0.5) { Note::Announces } else { Note::About(soldier.0) }]).unwrap(), vec![])); }
                        let movement = soldier.2.movement(soldier.0, soldier.1);
                        let (actions, health, bytes) = expected.entry(soldier.0).or_default();
                        for record in &movement.message.records {
                            actions.extend(record.actions.clone());
                            let full = &soldier.2.sent[&record.state.sequence];
                            if health.last() != Some(&full.health) { health.push(full.health); }
                            game.sent.insert((soldier.0, record.state.sequence), full.clone());
                        }
                        let message = plain(&movement, &mut soldier.3);
                        bytes.extend(&message);
                        output.extend(&message);
                        server.movement(&movement);
                    }
                }
            }
            if busy {
                let base = own.state.clock;
                let mut record = own.record();
                let full = record.state.clone();
                let full_sequence = full.sequence;
                blank(&mut record.state);
                // A client's batch: the hook knows its actions only as a whole list.
                let mut list = Writer::default();
                list.byte(record.actions.len() as u8);
                for action in &record.actions { let mut one = Writer::default(); one.u16(action.index); list.raw(&one.into_bytes()); list.raw(&action.bytes); }
                record.actions = if record.state.flags & ACTIONS != 0 { vec![Action { index: WHOLE_LIST, bytes: list.into_bytes(), bits: vec![] }] } else { vec![] };
                let input = Message { base, origin: [0; 3], records: vec![record] };
                let mut w = Writer::default();
                w.i64(base); w.byte(1);
                native::write(&mut w, base, &State { flags: input.records[0].state.flags, delta: input.records[0].state.delta, ..full }, &input.records[0].actions, 0x80);
                sent_own.push(frame(2, &w.into_bytes()));
                match client.input(input, now) {
                    Some((packet, false)) => up.send(now, packet),
                    Some((packet, true)) => up_stream.send_ordered(now, Ok(packet)),
                    None => { assert!(!features.input); up_stream.send_ordered(now, Err((sent_own.last().unwrap().clone(), full_sequence))); }
                }
            }
            server.report(uplink.window());
            if !busy && now % 220 == 0 && server.waits() { server.probe(); }
            let (packets, oversized) = server.packets(1155);
            assert!(oversized.is_empty());
            for packet in packets { assert!(packet.len() <= 1155); down.send(now, packet); }
        }
        let mut out = Vec::new();
        // QUIC puts datagrams ahead of what the stream carries from the same moment.
        while let Some(packet) = down.take(now) { client.datagram(&packet, now, &mut out); }
        game.take(&std::mem::take(&mut out));
        while let Some((control, created)) = stream.take(now) {
            for (entity, seed) in created { if let Some(seed) = seed { game.soldier(entity, seed); } else if !perfect { game.respawn(entity); } }
            client.control(&control, now, &mut out);
            game.take(&std::mem::take(&mut out));
        }
        client.flush(now, &mut out);
        if let Some(packet) = client.answer(now) { up.send(now, packet); }
        game.take(&out);
        let mut read = |read: Read, server: &mut Downlink| {
            if let Some(report) = read.report { server.received(&report); }
            if let Some(batch) = read.batch {
                let mut frames = FrameReader::default();
                frames.push(&batch);
                let message = Frame::parse(&frames.next_frame().unwrap().unwrap()).unwrap();
                let mut r = Reader::new(&message.body);
                let base = r.i64().unwrap();
                r.byte().unwrap();
                let state = native::read_head(&mut r, base).unwrap();
                got_own.push(batch);
                server.acknowledge(1, state.sequence);
            }
        };
        while let Some(packet) = up_stream.take(now) {
            match packet {
                Ok(packet) => read(uplink.stream(&packet).unwrap(), &mut server),
                Err(batch) => untouched.push(batch),
            }
        }
        while let Some(packet) = up.take(now) { if let Some(packet) = uplink.datagram(&packet).unwrap() { read(packet, &mut server); } }
        for (batch, sequence) in untouched.drain(..) { got_own.push(batch); server.acknowledge(1, sequence); }
    }
    Outcome { game, expected, output, own: (sent_own, got_own), counts: server.counts, trace: client.trace }
}

/// Compares messages one by one, for a readable failure.
fn same(got: &[u8], expected: &[u8]) {
    let split = |bytes: &[u8]| { let mut frames = FrameReader::default(); frames.push(bytes); std::iter::from_fn(move || frames.next_frame().unwrap()).collect::<Vec<_>>() };
    let (got, expected) = (split(got), split(expected));
    for (at, (got, expected)) in got.iter().zip(&expected).enumerate() { assert_eq!(crate::wire::hex::encode(got), crate::wire::hex::encode(expected), "message {at}"); }
    assert_eq!(got.len(), expected.len());
}

#[test]
fn without_loss_the_game_gets_the_same_bytes() {
    for features in all_features() {
        for delay in [0, 8, 80] {
            let table = any_table();
            let (mut server, mut client) = (Downlink::new(features, table), Viewer::new(features, table));
            let (mut soldier, mut out, mut expected) = (Source::new(3), Vec::new(), Vec::new());
            let seed = soldier.state.sequence;
            let mut newest = seed;
            client.control(&server.stream(&[Note::Creates(40, seed)]).unwrap(), 0, &mut out);
            for now in 0..delay * 4 + 2000 {
                let movement = soldier.movement(40, seed);
                // Long messages go in parts, so compare records with that split.
                for records in super::downlink::chunks(&movement.message.records) {
                    expected.extend(plain(&Movement { message: Message { records: records.to_vec(), ..movement.message }, ..movement }, &mut newest));
                }
                server.movement(&movement);
                for packet in server.packets(1155).0 { assert!(client.datagram(&packet, now, &mut out)); }
            }
            same(&out, &expected);
        }
    }
}

#[test]
fn a_lossy_match_plays_every_action_once_and_in_order() {
    std::thread::scope(|scope| for features in all_features() {
        for (delay, loss, late) in [(5, 0., 0.), (80, 0., 0.02), (15, 0.03, 0.), (80, 0.01, 0.), (80, 0.03, 0.02), (150, 0.2, 0.05)] {
            scope.spawn(move || {
                let outcome = play(features, delay, loss, late, 5 + delay, 900, false, 0..0);
                for (entity, (actions, health, _)) in &outcome.expected {
                    let played = &outcome.game.soldiers[entity];
                    assert_eq!(played.actions.len(), actions.len(), "{features:?} {delay} ms {loss}: actions of {entity}");
                    assert_eq!(&played.actions, actions, "{features:?} {delay} ms {loss}");
                    assert_eq!(played.health.last(), health.last());
                    // Several changes at once can only show the last one.
                    let mut order = health.iter();
                    assert!(played.health.iter().all(|shown| order.any(|sent| sent == shown)), "health changes in order: {:?} of {health:?}", played.health);
                    if loss == 0. && late == 0. { assert_eq!(&played.health, health); }
                }
                let (sent, got) = &outcome.own;
                if loss == 0. && late == 0. { assert!(sent == got, "the server gets the client's batches unchanged"); }
                let actions = |batch: &Vec<u8>| { let m = Frame::parse(batch).unwrap(); let mut r = Reader::new(&m.body); let base = r.i64().unwrap(); r.byte().unwrap();
                    let state = native::read_head(&mut r, base).unwrap(); (state.flags & ACTIONS != 0).then(|| { let rest = r.rest(); (state.sequence, rest[..rest.len() - 1].to_vec()) }).filter(|(_, list)| list != &[0]) };
                assert_eq!(sent.iter().filter_map(actions).collect::<Vec<_>>(), got.iter().filter_map(actions).collect::<Vec<_>>(), "every own action arrives, in order");
                let acks = &outcome.game.acks;
                // Held up on the stream, inputs arrive together and get one acknowledgement.
                let least = if features.input || loss < 0.1 { 200 } else { 100 };
                assert!(acks.windows(2).all(|pair| pair[0].0 < pair[1].0) && acks.len() > least, "{} acks", acks.len());
                assert!(outcome.game.made_up <= if loss == 0. && late == 0. { 0 } else { 40 }, "{} records made up", outcome.game.made_up);
                if loss > 0. { assert!(outcome.counts.lost > 0 && outcome.counts.again > 0); }
            });
        }
    });
}

#[test]
fn respawns_never_mix_with_movement_from_before_them() {
    std::thread::scope(|scope| for seed in 0..6 {
        scope.spawn(move || {
            let outcome = play(Features { movement: true, input: true, compact: seed % 2 == 0, rounded: false }, 40, 0.05, 0.05, 900 + seed, 900, true, 0..0);
            for (entity, (actions, _, _)) in &outcome.expected {
                assert_eq!(&outcome.game.soldiers[entity].actions, actions, "actions since the last respawn of {entity}");
            }
        });
    });
}

#[test]
fn without_loss_a_respawn_loses_nothing() {
    for (seed, features) in all_features().enumerate() {
        let outcome = play(features, 40, 0., 0., 60 + seed as u64, 900, true, 0..0);
        assert_eq!(outcome.game.made_up, 0);
        for (entity, (actions, health, _)) in &outcome.expected {
            let played = &outcome.game.soldiers[entity];
            assert_eq!(played.actions, *actions, "actions of {entity}");
            assert_eq!(played.health, *health);
        }
    }
}

/// The byte that ties a record to the one before it reaches 127 back: about two seconds.
#[test]
fn play_goes_on_after_seconds_without_any_packet() {
    std::thread::scope(|scope| for (seed, features) in all_features().enumerate() {
        for respawns in [false, true] {
            scope.spawn(move || {
                let outcome = play(features, 40, 0.02, 0.02, 40 + seed as u64, 1400, respawns, 3000..7500);
                for (entity, (actions, health, _)) in &outcome.expected {
                    let played = &outcome.game.soldiers[entity];
                    let number = |action: &Action| u32::from_le_bytes(action.bytes[..4].try_into().unwrap());
                    let wrong = played.actions.iter().map(number).zip(actions.iter().map(number)).find(|(got, sent)| got != sent);
                    assert_eq!((wrong, played.actions.len()), (None, actions.len()), "{features:?}: actions of {entity}, first (got, sent) that differ");
                    assert_eq!(&played.actions, actions, "actions of {entity}");
                    assert_eq!(played.health.last(), health.last());
                }
            });
        }
    });
}

/// The game takes no more input after 300 without an acknowledgement. Events with one of their own start the count over,
/// at any moment between a packet and the client's report of it.
#[test]
fn acknowledgements_go_on_after_events_with_their_own() {
    for features in all_features() {
        for (delay, loss) in [(0, 0.), (3, 0.), (8, 0.), (15, 0.), (80, 0.), (8, 0.03), (80, 0.03)] {
            let table = any_table();
            let (mut server, mut client, mut uplink) = (Downlink::new(features, table), Viewer::new(features, table), Uplink::new(features, table, 2));
            let (mut down, mut stream) = (Wire::new(delay, loss, 0., &(0..0), 1), Wire::new(delay, loss, 0., &(0..0), 2));
            let (mut up, mut up_stream) = (Wire::new(delay, loss, 0., &(0..0), 3), Wire::new(delay, loss, 0., &(0..0), 4));
            let (mut own, mut random) = (Source::new(31 + delay), Random(delay + 5));
            let mut acknowledged = own.state.sequence;
            for now in 0..20_000 {
                if now % 16 == 0 {
                    let base = own.state.clock;
                    let mut record = own.record();
                    blank(&mut record.state);
                    // Without actions everything goes in datagrams.
                    record.actions = if record.state.flags & ACTIONS != 0 { vec![Action { index: WHOLE_LIST, bytes: vec![0], bits: vec![] }] } else { vec![] };
                    let sequence = record.state.sequence;
                    match client.input(Message { base, origin: [0; 3], records: vec![record] }, now) {
                        Some((packet, _)) => up.send(now, (Some(packet), sequence)),
                        None => up_stream.send_ordered(now, (None, sequence)),
                    }
                }
                while let Some((packet, sequence)) = up_stream.take(now).or_else(|| up.take(now)) {
                    if let Some(packet) = packet {
                        let Some(read) = uplink.datagram(&packet).unwrap() else { continue };
                        if let Some(report) = read.report { server.received(&report); }
                        if read.batch.is_none() { continue; }
                    }
                    if random.chance(0.05) { stream.send_ordered(now, (server.stream(&[Note::Acknowledges]).unwrap(), sequence)); } else { server.acknowledge(1, sequence); }
                }
                server.report(uplink.window());
                if !server.is_empty() { for packet in server.packets(1155).0 { down.send(now, packet); } }
                let mut out = Vec::new();
                while let Some(packet) = down.take(now) { client.datagram(&packet, now, &mut out); }
                while let Some((control, sequence)) = stream.take(now) { acknowledged = acknowledged.max(sequence); client.control(&control, now, &mut out); }
                if let Some(packet) = client.answer(now) { up.send(now, (Some(packet), 0)); }
                let mut game = Game::default();
                game.take(&out);
                if let Some((sequence, _)) = game.acks.last() { acknowledged = acknowledged.max(*sequence); }
                assert!(own.state.sequence - acknowledged < 60, "{features:?} {delay} ms {loss}: {} inputs without an acknowledgement", own.state.sequence - acknowledged);
            }
        }
    }
}

#[test]
fn windows_report_what_arrived() {
    let mut random = Random(4);
    for _ in 0..200 {
        let (mut window, mut got) = (Window::default(), std::collections::HashSet::new());
        let loss = [0.0, 0.02, 0.5, 0.99][random.below(4) as usize];
        for number in 1..=1 + random.below(1400) as u32 { if !random.chance(loss) { got.insert(number); assert!(window.arrive(number)); assert!(!window.arrive(number)); } }
        let report = window.report(0);
        for back in 0..window.newest().min(super::window::REACH) { assert_eq!(super::window::arrived(&report.runs, back), got.contains(&(window.newest() - back)), "{back}"); }
    }
}

#[test]
fn unreadable_packets_do_no_harm() {
    let table = any_table();
    let mut random = Random(8);
    for features in all_features() {
        let mut uplink = Uplink::new(features, table, 2);
        for _ in 0..20000 {
            let packet: Vec<u8> = (0..random.below(60)).map(|_| random.next() as u8).collect();
            let _ = uplink.datagram(&packet);
            let _ = uplink.stream(&packet);
        }
        let mut server = Downlink::new(features, table);
        for _ in 0..20000 { server.received(&crate::wire::compact::movement::Received { newest: random.next() as u16, runs: (0..random.below(9)).map(|_| random.next() as u8).collect() }); }
    }
}
