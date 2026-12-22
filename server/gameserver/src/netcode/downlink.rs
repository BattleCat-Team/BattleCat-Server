//! The server's packets to one client.

use std::collections::{BTreeMap, VecDeque};

use crate::wire::compact::coder::{Coder, PlainWriter, Writer};
use crate::wire::compact::movement::{self, Group, History, Message, Packet, Part, Received, Record, State};
use crate::wire::compact::native;

use super::window::{REACH, Window, arrived};
use super::{Features, Movement, expand};

/// What a stream event means for movement in datagrams, which may overtake it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// The event respawns, moves or removes the soldier: movement from before it no longer counts, and movement from
    /// after it waits.
    Resets(u32),
    /// The same for an event that creates the soldier. The game counts its records from this sequence on, also after a
    /// respawn.
    Creates(u32, i32),
    /// The event is about the soldier's equipment or abilities: later actions wait for it.
    About(u32),
    /// The event names IDs for the first time: later actions wait for it.
    Announces,
    /// The event acknowledges input: later acknowledgements wait for it.
    Acknowledges,
}

/// How many soldiers have a slot at once.
const SLOTS: usize = 32;
/// Records kept to fill in what later ones leave out.
const STATES: usize = 128;
const MOST_RECORDS: usize = 8;
const MOST_BYTES: usize = 1000;
/// Packets waiting for a report. A client reports many times a second, so one that lets this many go by is gone, and
/// nothing is sent again for it.
const IN_FLIGHT: usize = 4096;

#[derive(Default)]
struct Slot {
    entity: u32,
    epoch: u32,
    wait: u32,
    history: History,
    states: BTreeMap<i32, State>,
    health: Option<i32>,
    groups: u32,
    /// The packet with the soldier's newest message.
    latest: u32,
    used: u64,
}

struct Sent {
    number: u32,
    parts: Vec<Part>,
    groups: Vec<Group>,
    ack: bool,
    /// The newest packet from the client it reported, or 0.
    report: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts { pub packets: u64, pub bytes: u64, pub lost: u64, pub again: u64 }

pub struct Downlink {
    features: Features,
    table: &'static [u16],
    number: u32,
    /// The newest packet the client reported, and whether it reported any.
    newest: u32,
    /// Stream positions given out so far.
    position: u32,
    announced: u32,
    slots: Vec<Slot>,
    sent: VecDeque<Sent>,
    parts: VecDeque<Part>,
    groups: VecDeque<Group>,
    ack: Option<i32>,
    /// The player's own ID index.
    player: u32,
    ack_due: bool,
    ack_epoch: u32,
    ack_epoch_known: bool,
    ack_packet: u32,
    report: Option<Received>,
    /// Whether to send a packet even if it is empty, for the client to answer.
    probe: bool,
    /// The newest packet from the client in the last report, and in the last one that arrived.
    reported: u32,
    settled: u32,
    uses: u64,
    pub counts: Counts,
}

impl Downlink {
    pub fn new(features: Features, table: &'static [u16]) -> Self {
        Self { features, table, number: 0, newest: 0, position: 0, announced: 0, slots: Vec::new(), sent: VecDeque::new(), parts: VecDeque::new(),
            groups: VecDeque::new(), ack: None, player: 0, ack_due: false, ack_epoch: 0, ack_epoch_known: false, ack_packet: 0, report: None, probe: false, reported: 0, settled: 0,
            uses: 0, counts: Counts::default() }
    }

    fn slot(&self, entity: u32) -> Option<usize> { self.slots.iter().position(|slot| slot.entity == entity) }

    /// Takes the notes of events written to the stream together. Returns the control message that must follow them.
    pub fn stream(&mut self, notes: &[Note]) -> Option<Vec<u8>> {
        if notes.is_empty() { return None; }
        self.position += 1;
        let mut control = Vec::new();
        for note in notes {
            match *note {
                Note::Resets(entity) | Note::Creates(entity, _) => {
                    crate::wire::varint(1 + 2 * u64::from(entity) + u64::from(matches!(note, Note::Creates(..))), &mut control);
                    if let Note::Creates(_, seed) = *note { crate::wire::varint(u64::from(seed as u32), &mut control); }
                    if let Some(at) = self.slot(entity) {
                        let used = self.slots[at].used;
                        self.slots[at] = Slot { entity, epoch: self.position, wait: self.position, used, ..Slot::default() };
                    } else { self.take_slot(entity); }
                }
                Note::About(entity) => if let Some(at) = self.slot(entity) { self.slots[at].wait = self.position; },
                Note::Announces => self.announced = self.position,
                Note::Acknowledges => {
                    control.push(0);
                    (self.ack_epoch, self.ack_epoch_known, self.ack_due) = (self.position, false, false);
                    // A report of an acknowledgement from before says nothing about this one.
                    self.ack_packet = 0;
                }
            }
        }
        Some(control)
    }

    /// A slot for a new soldier: a free one, or the one unused for longest.
    fn take_slot(&mut self, entity: u32) -> usize {
        let at = if self.slots.len() < SLOTS { self.slots.push(Slot::default()); self.slots.len() - 1 }
            else { (0..SLOTS).min_by_key(|at| self.slots[*at].used).expect("slots") };
        self.uses += 1;
        self.slots[at] = Slot { entity, epoch: self.position, wait: self.position, used: self.uses, ..Slot::default() };
        at
    }

    /// Queues another player's movement. Called in the order of the events around it.
    pub fn movement(&mut self, movement: &Movement) {
        let at = self.slot(movement.entity).unwrap_or_else(|| self.take_slot(movement.entity));
        self.uses += 1;
        let (uses, announced) = (self.uses, self.announced);
        let slot = &mut self.slots[at];
        slot.used = uses;
        // A long message goes as several, so that each fits a packet.
        for records in chunks(&movement.message.records) {
            let mut message = Message { records: records.to_vec(), ..movement.message };
            let mut hurt = false;
            for record in &mut message.records {
                let state = &mut record.state;
                if state.delta != 0 {
                    let base = state.sequence.wrapping_sub(state.delta as i32);
                    // Playback starts with a complete record, so the base is here unless it is very old.
                    if let Some(before) = slot.states.get(&base).or_else(|| slot.states.values().next_back()) { native::fill(state, before); }
                    if !slot.states.contains_key(&base) { native::complete(state); }
                }
                slot.states.insert(state.sequence, state.clone());
                while slot.states.len() > STATES { slot.states.pop_first(); }
                hurt |= slot.health != Some(state.health);
                slot.health = Some(state.health);
            }
            if self.features.rounded { movement::round(&mut message); }
            let grouped = hurt || message.records.iter().any(|record| !record.actions.is_empty());
            slot.groups += u32::from(grouped);
            self.parts.push_back(Part { slot: at as u8, entity: slot.entity, seed: movement.seed, epoch: slot.epoch, wait: slot.wait.max(announced),
                groups: slot.groups, grouped, hurt, message });
        }
    }

    /// Queues an acknowledgement of the client's input up to `sequence`; it covers all earlier ones.
    pub fn acknowledge(&mut self, player: u32, sequence: i32) { (self.player, self.ack, self.ack_due) = (player, Some(sequence), true); }

    /// Queues a report of the client's packets when there is enough news.
    pub fn report(&mut self, window: &Window) {
        if window.newest() == 0 || window.newest() == self.reported { return; }
        let report = window.report(self.settled);
        let fresh = window.newest() - self.reported;
        let news = fresh >= 4 || (0..fresh).any(|back| !arrived(&report.runs, back));
        if news { self.report = Some(report); self.reported = window.newest(); }
    }

    pub fn is_empty(&self) -> bool { self.parts.is_empty() && self.groups.is_empty() && !self.ack_due && !self.probe }

    /// Whether movement is on its way that the client has not reported yet. When nothing follows it, only a `probe` can
    /// tell whether it arrived.
    pub fn waits(&self) -> bool { self.sent.iter().any(|sent| !sent.parts.is_empty() || !sent.groups.is_empty()) }

    pub fn probe(&mut self) { self.probe = true; }

    /// Takes the client's report of the packets it read.
    pub fn received(&mut self, report: &Received) {
        let newest = expand(report.newest, self.newest.max(1));
        if newest > self.number || newest < self.newest || newest == 0 { return; }
        let mut unknown = false;
        while self.sent.front().is_some_and(|sent| sent.number <= newest) {
            let sent = self.sent.pop_front().expect("a sent packet");
            let back = newest - sent.number;
            if back < REACH && arrived(&report.runs, back) {
                if sent.ack && self.ack_packet == sent.number { self.ack_epoch_known = true; }
                self.settled = self.settled.max(sent.report);
                continue;
            }
            unknown |= back >= REACH;
            self.lost(sent);
        }
        self.newest = newest;
        for slot in &mut self.slots { if unknown { slot.history.clear(); } else { slot.history.forget(newest); } }
    }

    /// Queues what a lost packet carried and no later one replaced.
    fn lost(&mut self, sent: Sent) {
        self.counts.lost += 1;
        if sent.report != 0 && sent.report == self.reported { self.reported = self.settled; }
        if sent.ack && self.ack_packet == sent.number { self.ack_due = true; }
        let Self { slots, groups, parts, counts, .. } = self;
        for part in sent.parts.into_iter().rev() {
            let Some(slot) = slots.get_mut(usize::from(part.slot)) else { continue };
            if slot.entity != part.entity { continue; }
            slot.history.lost(sent.number);
            if slot.epoch != part.epoch { continue; }
            if slot.latest == sent.number {
                // Nothing newer went out: the soldier would stay a step behind.
                counts.again += 1;
                parts.push_front(part);
            } else if part.grouped {
                counts.again += 1;
                groups.push_back(group(part));
            }
        }
        for group in sent.groups {
            if slots.get(usize::from(group.slot)).is_some_and(|slot| slot.entity == group.entity && slot.epoch == group.epoch) {
                counts.again += 1;
                groups.push_back(group);
            }
        }
    }

    /// The newest packet could not be sent: the connection takes only shorter ones.
    pub fn unsent(&mut self) { if let Some(sent) = self.sent.pop_back() { self.lost(sent); } }

    /// The queued packets, each at most `most` bytes long, and actions too large for any packet, which go on the stream.
    pub fn packets(&mut self, most: usize) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let (mut packets, mut oversized) = (Vec::new(), Vec::new());
        let mut room = most;
        while !self.is_empty() {
            let packet = if self.features.compact { self.packet(Writer::new(self.table), room, &mut oversized) }
                else { self.packet(PlainWriter::default(), room, &mut oversized) };
            if packet.len() <= most { packets.push(packet); room = most; continue; }
            // Unlikely values took more than expected.
            self.unsent();
            room = (room / 2).max(200);
        }
        self.counts.packets += packets.len() as u64;
        self.counts.bytes += packets.iter().map(|packet| packet.len() as u64).sum::<u64>();
        (packets, oversized)
    }

    fn packet<W: Finish>(&mut self, mut w: W, most: usize, oversized: &mut Vec<Vec<u8>>) -> Vec<u8> {
        self.number += 1;
        self.probe = false;
        let number = self.number;
        let back = number - self.newest;
        let newest = (self.newest != 0 && back <= 255).then_some(self.newest);
        let mut packet = vec![number as u8, (number >> 8) as u8, newest.map_or(0, |_| back as u8)];
        let room = most.saturating_sub(packet.len());

        let mut head = movement::Downlink { received: self.report.take(), ..Default::default() };
        if std::mem::take(&mut self.ack_due) && let Some(sequence) = self.ack {
            head.ack = Some((sequence as u16, (!self.ack_epoch_known).then_some((self.ack_epoch, self.player))));
            self.ack_packet = number;
        }
        let mut size = 16 + head.received.as_ref().map_or(0, |report| report.runs.len());
        while let Some(group) = self.groups.pop_front() {
            let length = weight_of_actions(&group.actions) + 24;
            if length + 24 > room { oversized.push(self.alone(&group)); continue; }
            if size + length > room { self.groups.push_front(group); break; }
            size += length;
            head.groups.push(group);
        }
        movement::head(&mut w, &head);
        let mut sent = Sent { number, parts: Vec::new(), groups: head.groups, ack: head.ack.is_some(), report: if head.received.is_some() { self.reported } else { 0 } };
        let mut shared = Packet::new(self.features.rounded);
        while let Some(mut part) = self.parts.pop_front() {
            let slot = &mut self.slots[usize::from(part.slot)];
            if slot.entity != part.entity || slot.epoch != part.epoch { continue; }
            let records = part.message.records.len() * W::RECORD + 24;
            let actions = part.message.records.iter().map(|record| weight_of_actions(&record.actions)).sum::<usize>();
            if records + actions + 24 > room && part.message.records.iter().map(|record| record.actions.len()).sum::<usize>() > 0 {
                // Too much for one packet: the actions go by themselves, one by one where needed.
                let group = group(part.clone());
                for record in &mut part.message.records { record.actions.clear(); }
                self.split(&mut part, group);
                self.parts.push_front(part);
                break; // The actions lead the next packet.
            }
            if w.len() + records + actions > room && !(sent.parts.is_empty() && sent.groups.is_empty()) { self.parts.push_front(part); break; }
            movement::another(&mut w, sent.parts.len(), true);
            movement::slot(&mut w, part.slot);
            let slot = &mut self.slots[usize::from(part.slot)];
            let reference = newest.and_then(|newest| slot.history.reference(newest));
            let (_, known) = movement::part(&mut w, &mut shared, part.slot, reference.as_ref(), &part).expect("a written part");
            slot.history.add(number, known);
            slot.latest = number;
            sent.parts.push(part);
        }
        movement::another(&mut w, sent.parts.len(), false);
        packet.extend(w.finish());
        self.sent.push_back(sent);
        if self.sent.len() > IN_FLIGHT { self.sent.pop_front(); }
        packet
    }

    /// Turns a message's actions into groups of their own that fit a packet, numbered in order. The message keeps the
    /// last number but no actions, so the receiver plays the groups in later records.
    fn split(&mut self, part: &mut Part, whole: Group) {
        let count = whole.actions.len().max(1) as u32;
        let slot = &mut self.slots[usize::from(part.slot)];
        // Numbers after this message's are taken by later messages still in the queue: move them up.
        let extra = count - 1;
        slot.groups += extra;
        for later in self.parts.iter_mut().filter(|later| later.entity == part.entity && later.epoch == part.epoch && later.groups >= whole.number) { later.groups += extra; }
        for (at, action) in whole.actions.iter().enumerate() {
            let last = at as u32 == extra;
            self.groups.push_back(Group { number: whole.number + at as u32, health: whole.health.filter(|_| last), actions: vec![action.clone()], ..whole.clone() });
        }
        (part.groups, part.grouped, part.hurt) = (whole.number + extra, false, false);
    }

    /// A group as a control message for the stream.
    fn alone(&self, group: &Group) -> Vec<u8> {
        if self.features.compact { let mut w = Writer::new(self.table); movement::group(&mut w, group); w.finish() }
        else { let mut w = PlainWriter::default(); movement::group(&mut w, group); w.finish() }
    }
}

/// Splits a message's records so that each part fits a packet, unless one record alone is too large.
pub(super) fn chunks(records: &[Record]) -> impl Iterator<Item = &[Record]> {
    let mut rest = records;
    std::iter::from_fn(move || {
        let mut size = 0;
        let count = rest.iter().take(MOST_RECORDS).take_while(|record| { size += PlainWriter::RECORD + weight_of_actions(&record.actions); size <= MOST_BYTES }).count().max(1);
        let (chunk, later) = rest.split_at_checked(count)?;
        rest = later;
        Some(chunk)
    })
}

/// About how many bytes actions take.
fn weight_of_actions(actions: &[movement::Action]) -> usize { actions.iter().map(|action| action.bytes.len() * 9 / 8 + action.bits.len() * 2 + 8).sum() }

fn group(part: Part) -> Group {
    let health = part.hurt.then(|| part.message.records.last().map_or(0, |record| record.state.health));
    Group { slot: part.slot, entity: part.entity, epoch: part.epoch, wait: part.wait, number: part.groups, health,
        actions: part.message.records.into_iter().flat_map(|record| record.actions).collect() }
}

/// The two ways to write a packet.
trait Finish: Coder {
    /// The most one record takes, without its actions.
    const RECORD: usize;
    fn len(&self) -> usize;
    fn finish(self) -> Vec<u8>;
}

impl Finish for Writer<'_> {
    const RECORD: usize = 64;
    fn len(&self) -> usize { Writer::len(self) }
    fn finish(self) -> Vec<u8> { Writer::finish(self) }
}

impl Finish for PlainWriter {
    const RECORD: usize = 128;
    fn len(&self) -> usize { PlainWriter::len(self) }
    fn finish(self) -> Vec<u8> { PlainWriter::finish(self) }
}
