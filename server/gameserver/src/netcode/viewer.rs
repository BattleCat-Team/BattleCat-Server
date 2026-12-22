//! The client's side of the packets, as the client patch does it (`game/netcode/` there). The tests here run both sides
//! against each other, and write the exchange down for the patch's own test.

use std::collections::{BTreeMap, VecDeque};

use crate::wire::compact::coder::{Coder, PlainReader, PlainWriter, Reader, Writer};
use crate::wire::compact::movement::{self, Action, Group, History, Message, Packet, Part, Received, Record, State, WHOLE_LIST};
use crate::wire::compact::native::{self, ACTIONS, HEALTH};
use crate::wire;

use super::window::{Passed, REACH, Window, arrived};
use super::{Features, expand};

/// Actions with no record to go with leave in one of their own after this long.
const PATIENCE_MS: u64 = 50;
const HELD: usize = 4096;
/// A datagram arrives just ahead of what the stream carries from the same moment. Records with actions that belong after
/// that wait for it, but no longer than this: then it was lost, and only the actions still wait.
const CATCH_UP_MS: u64 = 5;
/// The player's input carries the reports. Without any for this long, reports go alone: at once after a loss, or when
/// this many packets arrived.
const SILENCE_MS: u64 = 50;
const UNREPORTED: u32 = 16;
/// The game plays a record when its last byte tells exactly how far back the newest record before it is, up to this far.
/// If one does not fit, none after it ever plays, and the game leaves with DELTA-42.
const FARTHEST: i32 = 127;

#[derive(Default)]
struct Soldier {
    entity: u32,
    history: History,
    epoch: Option<u32>,
    passed: Passed,
    /// The health the game was told, and what it was in the last records that reached it.
    health: Option<i32>,
    /// The first health came with this group count, ahead of the groups up to there.
    health_from: u32,
    shown: VecDeque<(i32, i32)>,
    /// The number of the next group to play.
    next: u32,
    held: BTreeMap<u32, Group>,
    ready: Vec<Action>,
    ready_health: Option<i32>,
    ready_since: Option<u64>,
    newest: Option<(i64, State)>,
    /// Messages that need more of the stream, with the time they came.
    waiting: Vec<(u64, Part)>,
}

pub struct Viewer {
    features: Features,
    table: &'static [u16],
    window: Window,
    /// Control messages read from the stream so far.
    position: u32,
    /// The position that last reset each soldier.
    resets: BTreeMap<u32, u32>,
    /// The newest record the game has of each soldier, or what it counts from since the soldier's creation.
    played: BTreeMap<u32, i32>,
    soldiers: Vec<Soldier>,
    /// Lost actions that came before the movement they belong to.
    early: Vec<Group>,
    ack_epoch: u32,
    /// The player's own ID index.
    player: u32,
    ack_reset: u32,
    ack: Option<(u32, i32)>,
    acked: Option<i32>,
    /// The clocks of the inputs sent.
    clocks: VecDeque<(i32, i64)>,
    // The client's own packets.
    number: u32,
    confirmed: u32,
    /// Packets on their way, each with the newest packet it reported; and the newest report that arrived.
    sent: VecDeque<(u32, u32)>,
    settled: u32,
    own: History,
    own_states: BTreeMap<i32, State>,
    /// When the last packet left, and the newest of the server's packets it reported.
    left: u64,
    told: u32,
    /// Whether the server waits for an answer.
    asked: bool,
    /// Every call with its input and output, for the test of the client's own code: kind, time, both with their lengths.
    pub trace: Vec<u8>,
}

impl Viewer {
    pub fn new(features: Features, table: &'static [u16]) -> Self {
        Self { features, table, window: Window::default(), position: 0, resets: BTreeMap::new(), played: BTreeMap::new(), soldiers: Vec::new(), early: Vec::new(), ack_epoch: 0, player: 0, ack_reset: 0,
            ack: None, acked: None, clocks: VecDeque::new(), number: 0, confirmed: 0, sent: VecDeque::new(), settled: 0, own: History::default(), own_states: BTreeMap::new(), left: 0, told: 0, asked: false, trace: Vec::new() }
    }

    fn note(&mut self, kind: u8, now: u64, input: &[u8], output: &[u8]) {
        self.trace.push(kind);
        self.trace.extend(now.to_le_bytes());
        for bytes in [input, output] { self.trace.extend((bytes.len() as u32).to_le_bytes()); self.trace.extend(bytes); }
    }

    /// Takes a control message from the stream. `out` gets messages for the game, as if the stream had carried them.
    pub fn control(&mut self, control: &[u8], now: u64, out: &mut Vec<u8>) {
        let before = out.len();
        self.position += 1;
        let mut r = wire::Reader::new(control);
        while r.position() < control.len() {
            match r.varint().unwrap() {
                0 => { self.ack_reset = self.position; self.ack = self.ack.filter(|(epoch, _)| *epoch >= self.position); self.acked = None; }
                about => {
                    let (entity, created) = ((about - 1 >> 1) as u32, about - 1 & 1 != 0);
                    self.resets.insert(entity, self.position);
                    if created { self.played.insert(entity, r.varint().unwrap() as u32 as i32); }
                    for soldier in self.soldiers.iter_mut().filter(|soldier| soldier.entity == entity && soldier.epoch < Some(self.position)) {
                        let (history, waiting) = (std::mem::take(&mut soldier.history), std::mem::take(&mut soldier.waiting));
                        *soldier = Soldier { entity, history, waiting, ..Soldier::default() };
                    }
                }
            }
        }
        for at in 0..self.soldiers.len() {
            self.settle(at, now, out);
            self.release(at, now);
        }
        self.retry(now);
        self.acknowledge(out);
        self.note(1, now, control, &out[before..]);
    }

    /// Takes a group that was too large for a packet.
    pub fn oversized(&mut self, bytes: &[u8], now: u64) {
        let nothing = Group::default();
        let group = if self.features.compact { movement::group(&mut Reader::new(self.table, bytes), &nothing) } else { movement::group(&mut PlainReader::new(bytes), &nothing) };
        self.group(group, now);
        self.note(2, now, bytes, &[]);
    }

    /// Takes a datagram; false if it was late or unreadable.
    pub fn datagram(&mut self, packet: &[u8], now: u64, out: &mut Vec<u8>) -> bool {
        let before = out.len();
        let read = self.take(packet, now, out);
        self.note(3, now, packet, &out[before..]);
        read
    }

    fn take(&mut self, packet: &[u8], now: u64, out: &mut Vec<u8>) -> bool {
        if packet.len() < 3 { return false; }
        let number = expand(u16::from_le_bytes([packet[0], packet[1]]), self.window.newest().max(1));
        if number <= self.window.newest() { return false; }
        let newest = if packet[2] == 0 { None } else { number.checked_sub(u32::from(packet[2])) };
        let read = if self.features.compact { let mut r = Reader::new(self.table, &packet[3..]); self.read(&mut r, newest).filter(|_| r.complete()) }
            else { let mut r = PlainReader::new(&packet[3..]); self.read(&mut r, newest).filter(|_| r.complete()) };
        let Some((head, parts)) = read else { return false };
        self.asked |= number > self.window.newest() + 1 || (parts.is_empty() && head.groups.is_empty() && head.ack.is_none());
        self.window.arrive(number);
        if let Some(newest) = newest { for soldier in &mut self.soldiers { soldier.history.forget(newest); } }
        if let Some(report) = &head.received { self.report(report); }
        for group in head.groups { self.group(group, now); }
        for (part, known) in parts {
            let slot = usize::from(part.slot);
            if self.soldiers[slot].entity != part.entity { self.soldiers[slot] = Soldier { entity: part.entity, ..Soldier::default() }; }
            self.soldiers[slot].history.add(number, known);
            self.part(slot, now, part, now, out);
        }
        self.retry(now);
        if let Some((sequence, epoch)) = head.ack {
            if let Some((epoch, player)) = epoch { (self.ack_epoch, self.player) = (epoch, player); }
            if self.ack_epoch >= self.ack_reset && let Some((newest, _)) = self.clocks.back() {
                let sequence = newest.wrapping_add(i32::from(sequence.wrapping_sub(*newest as u16) as i16));
                if sequence <= *newest && self.ack.is_none_or(|(_, waiting)| sequence > waiting) { self.ack = Some((self.ack_epoch, sequence)); }
            }
            self.acknowledge(out);
        }
        self.play_late(now, out);
        true
    }

    fn read<C: Coder>(&mut self, c: &mut C, newest: Option<u32>) -> Option<(movement::Downlink, Vec<(Part, movement::Known)>)> {
        let head = movement::head(c, &movement::Downlink::default());
        let (mut parts, mut shared, nothing) = (Vec::new(), Packet::new(self.features.rounded), Part::default());
        while movement::another(c, parts.len(), false) {
            if parts.len() >= 256 { return None; }
            let slot = movement::slot(c, 0);
            while self.soldiers.len() <= usize::from(slot) { self.soldiers.push(Soldier::default()); }
            let reference = newest.and_then(|newest| self.soldiers[usize::from(slot)].history.reference(newest));
            parts.push(movement::part(c, &mut shared, slot, reference.as_ref(), &nothing)?);
        }
        Some((head, parts))
    }

    fn acknowledge(&mut self, out: &mut Vec<u8>) {
        let Some((epoch, sequence)) = self.ack.filter(|(epoch, _)| *epoch <= self.position) else { return };
        self.ack = None;
        if epoch < self.ack_reset || self.acked.is_some_and(|acked| sequence <= acked) { return; }
        while self.clocks.front().is_some_and(|(known, _)| *known < sequence) { self.clocks.pop_front(); }
        let Some((_, clock)) = self.clocks.front().filter(|(known, _)| *known == sequence) else { return };
        self.acked = Some(sequence);
        out.extend(ack(self.player, sequence, *clock));
    }

    /// Takes the actions of a message that was lost.
    fn group(&mut self, group: Group, now: u64) {
        if self.resets.get(&group.entity).is_some_and(|reset| group.epoch < *reset) { return; }
        let at = usize::from(group.slot);
        match self.soldiers.get_mut(at).filter(|soldier| soldier.entity == group.entity && soldier.epoch >= Some(group.epoch)) {
            Some(soldier) => {
                if soldier.epoch != Some(group.epoch) || group.number < soldier.next || soldier.held.len() >= HELD { return; }
                soldier.held.insert(group.number, group);
                self.release(at, now);
            }
            None => if self.early.len() < HELD { self.early.push(group); },
        }
    }

    fn retry(&mut self, now: u64) { for group in std::mem::take(&mut self.early) { self.group(group, now); } }

    /// Makes the groups that are next in order ready to go with the soldier's next record.
    fn release(&mut self, at: usize, now: u64) {
        let position = self.position;
        let soldier = &mut self.soldiers[at];
        while soldier.held.first_key_value().is_some_and(|(number, group)| *number == soldier.next && group.wait <= position) {
            let (_, group) = soldier.held.pop_first().unwrap();
            soldier.next += 1;
            soldier.ready.extend(group.actions);
            soldier.ready_health = group.health.filter(|_| group.number > soldier.health_from).or(soldier.ready_health);
            soldier.ready_since.get_or_insert(now);
        }
    }

    fn part(&mut self, at: usize, came: u64, part: Part, now: u64, out: &mut Vec<u8>) {
        if self.resets.get(&part.entity).is_some_and(|reset| part.epoch < *reset) { return; }
        let soldier = &mut self.soldiers[at];
        let next = if soldier.epoch == Some(part.epoch) { soldier.next } else { 1 };
        let early = part.grouped && part.groups == next && part.wait > self.position && now < came + CATCH_UP_MS;
        if part.epoch > self.position || early || !soldier.waiting.is_empty() {
            if soldier.waiting.len() < HELD { soldier.waiting.push((came, part)); }
            return;
        }
        if soldier.epoch != Some(part.epoch) {
            let Soldier { entity, history, .. } = std::mem::take(soldier);
            let newest = self.played.get(&entity).copied().unwrap_or(part.seed);
            *soldier = Soldier { entity, history, epoch: Some(part.epoch), next: 1, passed: Passed::after(newest), ..Soldier::default() };
        }
        let own = part.grouped && part.groups == soldier.next && part.wait <= self.position;
        if own { soldier.next += 1; } else if part.grouped && part.groups >= soldier.next && soldier.held.len() < HELD {
            let health = part.hurt.then(|| part.message.records.last().map_or(0, |record| record.state.health));
            soldier.held.insert(part.groups, Group { slot: part.slot, entity: part.entity, epoch: part.epoch, wait: part.wait, number: part.groups, health,
                actions: part.message.records.iter().flat_map(|record| record.actions.clone()).collect() });
        }
        if soldier.health.is_none() { soldier.health_from = part.groups; }
        let mut records = Vec::new();
        for record in &part.message.records {
            let (mut state, mut actions) = (record.state.clone(), if own { record.actions.clone() } else { Vec::new() });
            if own && part.hurt { soldier.health = Some(state.health); }
            let mut last = soldier.passed.newest.unwrap_or(part.seed);
            if state.sequence <= last {
                soldier.ready.append(&mut actions);
                if own && part.hurt { soldier.ready_health = Some(state.health); }
                if !soldier.ready.is_empty() || soldier.ready_health.is_some() { soldier.ready_since.get_or_insert(now); }
                continue;
            }
            if state.delta != 0 && !soldier.passed.has(state.sequence.wrapping_sub(state.delta as i32)) { native::complete(&mut state); }
            if !soldier.ready.is_empty() || soldier.ready_health.is_some() {
                // The byte before the list counts at most 255 actions.
                soldier.ready.append(&mut actions);
                let most = soldier.ready.len().min(255);
                actions = soldier.ready.drain(..most).collect();
                if let Some(health) = soldier.ready_health.take() {
                    if !(own && part.hurt) { soldier.health = Some(health); }
                    native::complete(&mut state);
                }
                if soldier.ready.is_empty() { soldier.ready_since = None; }
                state.flags |= ACTIONS;
            } else if part.grouped && !own && state.delta != 0 { state.flags &= !ACTIONS; }
            soldier.newest = Some((part.message.base, state.clone()));
            state.health = *soldier.health.get_or_insert(state.health);
            // After seconds without packets, records made up here lead to this one.
            while state.sequence.wrapping_sub(last) > FARTHEST && records.len() < 200 {
                let mut between = state.clone();
                native::complete(&mut between);
                last = last.wrapping_add(FARTHEST);
                between.sequence = last;
                between.clock = state.clock.wrapping_sub(16 * i64::from(state.sequence.wrapping_sub(last)));
                soldier.passed.add(last, false);
                records.push((between, Vec::new(), 0x80 | FARTHEST as u8));
            }
            // The game takes a left-out health from the record this one builds on.
            let base = state.sequence.wrapping_sub(state.delta as i32);
            if state.flags & HEALTH == 0 && soldier.shown.iter().any(|(sequence, health)| *sequence == base && *health != state.health) { native::complete(&mut state); }
            soldier.shown.push_back((state.sequence, state.health));
            if soldier.shown.len() > 65 { soldier.shown.pop_front(); }
            soldier.passed.add(state.sequence, true);
            self.played.insert(soldier.entity, state.sequence);
            let distance = state.sequence.wrapping_sub(last).clamp(1, FARTHEST) as u8;
            records.push((state, actions, 0x80 | distance));
        }
        if !records.is_empty() { out.extend(relayed(soldier.entity, part.message.base, &records)); }
        self.release(at, now);
    }

    /// Plays what waited for the stream, as far as it came or was waited for long enough.
    fn settle(&mut self, at: usize, now: u64, out: &mut Vec<u8>) {
        for (came, part) in std::mem::take(&mut self.soldiers[at].waiting) { self.part(at, came, part, now, out); }
    }

    /// Plays what waited long enough, and actions whose soldier sends no more records in one record more, where the
    /// soldier stands.
    pub fn flush(&mut self, now: u64, out: &mut Vec<u8>) {
        let (before, waited) = (out.len(), self.soldiers.iter().any(|soldier| !soldier.waiting.is_empty()));
        self.play_late(now, out);
        if waited || out.len() > before { self.note(4, now, &[], &out[before..]); }
    }

    fn play_late(&mut self, now: u64, out: &mut Vec<u8>) {
        for at in 0..self.soldiers.len() { self.settle(at, now, out); }
        for soldier in &mut self.soldiers {
            if soldier.ready_since.is_none_or(|since| now < since + PATIENCE_MS) { continue; }
            let Some((base, state)) = &soldier.newest else { continue };
            let mut state = state.clone();
            native::complete(&mut state);
            state.sequence = state.sequence.wrapping_add(1);
            state.clock = state.clock.wrapping_add(16);
            if let Some(health) = soldier.ready_health.take() { soldier.health = Some(health); }
            let most = soldier.ready.len().min(255);
            let actions: Vec<Action> = soldier.ready.drain(..most).collect();
            if soldier.ready.is_empty() { soldier.ready_since = None; }
            let base = *base;
            soldier.newest = Some((base, state.clone()));
            soldier.passed.add(state.sequence, false);
            self.played.insert(soldier.entity, state.sequence);
            if let Some(health) = soldier.health { state.health = health; }
            out.extend(relayed(soldier.entity, base, &[(state, actions, 0x81)]));
        }
    }

    fn report(&mut self, report: &Received) {
        let newest = expand(report.newest, self.confirmed.max(1));
        if newest <= self.confirmed || newest > self.number { return; }
        while self.sent.front().is_some_and(|(number, _)| *number <= newest) {
            let (number, told) = self.sent.pop_front().unwrap();
            let back = newest - number;
            if back >= REACH { self.own.clear(); } else if arrived(&report.runs, back) { self.settled = told; } else { self.own.lost(number); }
        }
        self.confirmed = newest;
        self.own.forget(newest);
    }

    /// Takes every input batch the game sends, and turns it into a packet; the flag tells whether that goes on the
    /// ordered stream. `message` has the batch's actions as whole lists. None if the server takes no packets, or the
    /// batch builds on a record that was never seen: it then goes as it is.
    pub fn input(&mut self, input: Message, now: u64) -> Option<(Vec<u8>, bool)> {
        let mut w = wire::Writer::default();
        w.i64(input.base);
        w.byte(input.records.len() as u8);
        for record in &input.records { native::write(&mut w, input.base, &record.state, &record.actions, 0x80); }
        let out = self.send(input, now);
        let packet = out.as_ref().map(|(packet, ordered)| [&[u8::from(*ordered)], &packet[..]].concat()).unwrap_or_default();
        self.note(5, now, &w.into_bytes(), &packet);
        out
    }

    fn send(&mut self, mut input: Message, now: u64) -> Option<(Vec<u8>, bool)> {
        let mut known = self.features.input;
        for record in &mut input.records {
            // Input that starts over, as in a new match.
            if record.state.delta == 0 && self.clocks.back().is_some_and(|(newest, _)| record.state.sequence <= *newest) {
                self.own_states.clear();
                self.clocks.clear();
                (self.ack, self.acked) = (None, None);
            }
            // The server acknowledges every input by packet, however it was sent.
            self.clocks.push_back((record.state.sequence, record.state.clock));
            while self.clocks.len() > 4096 { self.clocks.pop_front(); }
            if record.state.delta != 0 {
                let Some(before) = self.own_states.get(&record.state.sequence.wrapping_sub(record.state.delta as i32)) else { known = false; continue };
                native::fill(&mut record.state, before);
            }
            self.own_states.insert(record.state.sequence, record.state.clone());
            while self.own_states.len() > 128 { self.own_states.pop_first(); }
        }
        if !known { return None; }
        let ordered = input.records.iter().any(|record| record.state.flags & ACTIONS != 0 && record.actions.iter().any(|list| list.bytes != [0]));
        Some((self.packet(Some(input), ordered, now), ordered))
    }

    /// A packet with only a report, where the server needs one and the player sends nothing.
    pub fn answer(&mut self, now: u64) -> Option<Vec<u8>> {
        let due = self.asked || self.window.newest() - self.told >= UNREPORTED;
        let packet = (due && now >= self.left + SILENCE_MS).then(|| self.packet(None, false, now))?;
        self.note(6, now, &[], &packet);
        Some(packet)
    }

    fn packet(&mut self, message: Option<Message>, ordered: bool, now: u64) -> Vec<u8> {
        (self.left, self.told, self.asked) = (now, self.window.newest(), false);
        self.number += 1;
        let back = self.number - self.confirmed;
        let newest = (self.confirmed != 0 && back <= 255).then_some(self.confirmed);
        let reference = newest.and_then(|newest| self.own.reference(newest));
        let content = movement::Uplink { received: (self.window.newest() != 0).then(|| self.window.report(self.settled)), message };
        let mut packet = vec![self.number as u8, (self.number >> 8) as u8, newest.map_or(0, |_| back as u8)];
        let known = if self.features.compact {
            let mut w = Writer::new(self.table);
            let known = movement::uplink(&mut w, reference.as_ref(), &content).unwrap().1;
            packet.extend(w.finish());
            known
        } else {
            let mut w = PlainWriter::default();
            let known = movement::uplink(&mut w, reference.as_ref(), &content).unwrap().1;
            packet.extend(w.finish());
            known
        };
        if !ordered {
            if let Some(known) = known { self.own.add(self.number, known); }
            self.sent.push_back((self.number, self.told));
        }
        packet
    }
}

/// Reads the game's own input batch. None for one that this format cannot carry: compressed sequences, or actions in any
/// record but the last, whose end only the server can find.
pub fn batch(body: &[u8]) -> Option<Message> {
    let mut r = wire::Reader::new(body);
    let base = r.i64().ok()?;
    let count = r.byte().ok()?;
    let mut records = Vec::new();
    for left in (0..count).rev() {
        let state = native::read_head(&mut r, base).ok()?;
        let mut actions = Vec::new();
        if state.flags & ACTIONS != 0 {
            let rest = body.len() - r.position();
            let list = if left == 0 { r.bytes(rest.checked_sub(1)?).ok()? } else { r.bytes(1).ok().filter(|list| *list == [0])? };
            actions.push(Action { index: WHOLE_LIST, bytes: list.to_vec(), bits: Vec::new() });
        }
        r.byte().ok()?;
        records.push(Record { state, actions });
    }
    (r.position() == body.len() && !records.is_empty()).then_some(Message { base, origin: [0; 3], records })
}

/// The game's relayed movement message.
fn relayed(entity: u32, base: i64, records: &[(State, Vec<Action>, u8)]) -> Vec<u8> {
    let mut w = wire::Writer::default();
    w.uint(entity);
    w.i64(base);
    w.byte(records.len() as u8);
    for (state, actions, last) in records { native::write(&mut w, base, state, actions, *last); }
    w.into_message(crate::build::season3().events.relayed_input.unwrap())
}

/// The game's acknowledgement without a correction.
fn ack(player: u32, sequence: i32, clock: i64) -> Vec<u8> {
    let mut w = wire::Writer::default();
    w.uint(player);
    w.int(sequence);
    w.i64(clock);
    w.byte(0);
    w.int(0);
    w.boolean(false);
    w.into_message(crate::build::season3().events.input_ack)
}
