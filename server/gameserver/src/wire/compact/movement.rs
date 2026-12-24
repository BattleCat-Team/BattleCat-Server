//! Soldier movement written as changes from a record the receiver confirmed. Everything is exact: the receiver gets
//! back every field, bit for bit. Predictions use integers only, so the client's copy computes the same.

use std::sync::Arc;

use super::coder::{Coder, NUMBER, PLACES};

/// One movement record with all its fields, including those the game's message leaves out.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct State {
    /// Which fields the game's message carries.
    pub flags: u8,
    pub sequence: i32,
    /// How many records back the left-out fields come from; 0 for a complete record.
    pub delta: u32,
    pub clock: i64,
    pub push: [i32; 4],
    pub turn: [i32; 3],
    /// Bits of the f32 coordinates.
    pub position: [u32; 3],
    pub lean: [u32; 3],
    pub health: i32,
    pub stance: u8,
    pub buttons: u8,
}

/// One action of a record. Its booleans are kept apart: the game packs those of a whole message together, so an
/// action can only move to another message without them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Action {
    /// The action's number in the game's registry, or `WHOLE_LIST`.
    pub index: u16,
    /// Everything but the booleans.
    pub bytes: Vec<u8>,
    /// The booleans, each with the number of bytes before it.
    pub bits: Vec<(u16, bool)>,
}

/// The index of an action that stands for a record's whole action list, exactly as a client wrote it.
pub const WHOLE_LIST: u16 = 31;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Record {
    pub state: State,
    /// The action list (flag 64).
    pub actions: Vec<Action>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Message {
    /// The clock the message's record clocks are counted from.
    pub base: i64,
    /// What the server added to the positions this soldier's client sent; zero if nothing.
    pub origin: [u32; 3],
    pub records: Vec<Record>,
}

/// The last record of a message, with what later messages are predicted from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Known {
    pub base: i64,
    pub origin: [u32; 3],
    pub state: State,
    /// Whether the message was written against nothing.
    first: bool,
    /// Whether `rate` was measured inside the message.
    measured: bool,
    /// Position change per 16 ms, in 1/2^24 m.
    rate: [i64; 3],
    /// Time between records, in 1/16 ms.
    spacing: i64,
    /// The size of the latest aim change.
    swing: i64,
    spread: i64,
    /// The speed of the latest directed movement.
    speed: i64,
    /// The latest action of each class.
    actions: [Option<Arc<Action>>; CLASSES],
    /// The soldier's ID index at the receiver.
    pub entity: u32,
    /// The input sequence the soldier's playback started after.
    pub seed: i32,
    /// The stream position that created the soldier, or brought it back.
    pub epoch: u32,
    /// The stream position the actions need.
    pub wait: u32,
    /// How many of the soldier's messages carried actions or a health change so far.
    pub groups: u32,
}

/// The messages of one soldier the other side has, or may have, by the number of their packet.
#[derive(Debug, Clone, Default)]
pub struct History { entries: std::collections::VecDeque<(u32, Known)> }

/// Longest pause between two records whose difference still says how fast the soldier moves.
const RATE_SPAN: i64 = 100;
/// The largest speed kept for predictions.
const FASTEST: i64 = 1 << 20;

impl History {
    /// Messages of one packet replace each other: the last one is the newest.
    pub fn add(&mut self, packet: u32, known: Known) {
        self.lost(packet);
        self.entries.push_back((packet, known));
        while self.entries.len() > 512 { self.entries.pop_front(); }
    }

    /// Forgets the message of a packet that never arrived.
    pub fn lost(&mut self, packet: u32) {
        if let Ok(at) = self.entries.binary_search_by_key(&packet, |(number, _)| *number) { self.entries.remove(at); }
    }

    pub fn clear(&mut self) { self.entries.clear(); }

    /// Forgets what nothing will be written against once the other side has everything here up to packet `newest`.
    pub fn forget(&mut self, newest: u32) {
        let known = self.entries.partition_point(|(number, _)| *number <= newest);
        self.entries.drain(..known.saturating_sub(2));
    }

    /// What to write against when the other side is known to have everything here up to packet `newest`.
    pub fn reference(&self, newest: u32) -> Option<Known> {
        let at = self.entries.partition_point(|(number, _)| *number <= newest).checked_sub(1)?;
        let mut known = self.entries[at].1.clone();
        if at > 0 && !known.first {
            let before = &self.entries[at - 1].1;
            let elapsed = known.state.clock.wrapping_sub(before.state.clock);
            if elapsed > 0 && elapsed <= RATE_SPAN {
                if !known.measured {
                    let (here, there) = (known.state.position.map(fixed), before.state.position.map(fixed));
                    known.rate = std::array::from_fn(|axis| rate(here[axis] - there[axis], elapsed));
                }
                known.swing = i64::from(known.state.turn[0].wrapping_sub(before.state.turn[0]) as i16) * 16 / elapsed;
                known.spread = i64::from(known.state.turn[2]) - i64::from(before.state.turn[2]);
            }
        }
        Some(known)
    }
}

/// What the parts of one packet share.
#[derive(Default)]
pub struct Packet {
    /// Whether positions are written to the nearest 1/256 m, at most 2 mm off, instead of exactly.
    pub rounded: bool,
    /// Time from the reference to the record of the previous soldier in the packet.
    elapsed: Option<i64>,
}

impl Packet {
    pub fn new(rounded: bool) -> Self { Self { rounded, elapsed: None } }
}

pub const COMPLETE: u8 = 0xff;
const ACTIONS: u8 = 64;

const AGES: usize = 6;
const STEPS: usize = 6;

/// Hands out table entries in order.
macro_rules! contexts {
    ($($name:ident: $size:expr;)*) => { contexts!(@ 0; $($name: $size;)*); };
    (@ $at:expr; $name:ident: $size:expr; $($rest:tt)*) => {
        const $name: usize = $at;
        contexts!(@ $at + $size; $($rest)*);
    };
    (@ $at:expr;) => { pub const TABLE: usize = $at; };
}

contexts! {
    COUNT: NUMBER;
    BASE: 2;
    MOVED: 2;
    BASE_CHANGE: 2 * NUMBER;
    ELAPSED: 3 * NUMBER;
    SEQUENCE: 3 * NUMBER;
    WHOLE: 4;
    DELTA: NUMBER;
    CHANGED: 7 * AGES * 8;
    FLAG: 8 * 8;
    DIRECTION: 10 * 16;
    LONGER: 4;
    PUSH: (AGES + 1) * NUMBER;
    SPEED: 3 * AGES * NUMBER;
    DRIFT: 4 * NUMBER;
    TURN: AGES * STEPS * NUMBER;
    PITCH: AGES * STEPS * NUMBER;
    SPREAD: AGES * STEPS * NUMBER;
    GRID: 6;
    ACROSS: 3 * AGES * STEPS * NUMBER;
    ALONG: 3 * AGES * STEPS * NUMBER;
    HEIGHT: 3 * AGES * STEPS * NUMBER;
    HEALTH: NUMBER;
    STANCE: 256;
    BUTTONS: 256;
    LIST: 2 * NUMBER;
    KIND: 32;
    LENGTH: CLASSES * NUMBER;
    REPEAT: CLASSES * PLACES * 5;
    BYTES: CLASSES * PLACES * 256;
    LAYOUT: CLASSES;
    BITS: CLASSES * NUMBER;
    GAP: CLASSES * NUMBER;
    BIT: CLASSES * 16;
    // The packets around the messages.
    HEADER: 4;
    ALSO: 2;
    MORE: 16;
    SLOT: 32;
    REFERENCE: 1;
    SAME: 1;
    WAIT: NUMBER;
    GROUP: 2;
    GROUPS: NUMBER;
}

/// Actions by what their bytes look like.
const CLASSES: usize = 6;

fn class(index: u16) -> usize { match index { 0 => 0, 1 => 1, 7 => 2, 12 => 3, 13 => 4, _ => 5 } }

/// The longest action either side accepts.
const LONGEST_ACTION: u64 = 4096;

/// Change per 16 ms, within limits that keep what follows from it small whatever a packet says.
fn rate(change: i64, elapsed: i64) -> i64 { (change * 16 / elapsed).clamp(-(1 << 40), 1 << 40) }

fn age(elapsed: i64) -> usize {
    match elapsed { ..=20 => 0, 21..=45 => 1, 46..=90 => 2, 91..=150 => 3, 151..=250 => 4, _ => 5 }
}

/// How large a change was, in steps of a few bits.
fn step(change: i64) -> usize {
    ((64 - change.unsigned_abs().leading_zeros() as usize).div_ceil(3)).min(STEPS - 1)
}

/// An f32 in 1/2^24, cut off towards zero. Values no soldier reaches count as 0.
fn fixed(bits: u32) -> i64 {
    let (exponent, fraction) = ((bits >> 23 & 0xff) as i32, i64::from(bits & 0x7f_ffff));
    if exponent == 0 || exponent > 150 { return 0; }
    let whole = fraction | 0x80_0000;
    let shift = exponent - 126;
    let size = if shift >= 0 { whole << shift } else if shift > -24 { whole >> -shift } else { 0 };
    if bits >> 31 != 0 { -size } else { size }
}

/// The f32 for a value in 1/2^24, cut off towards zero.
fn float(value: i64) -> u32 {
    let size = value.unsigned_abs();
    if size == 0 { return 0; }
    let top = 63 - size.leading_zeros();
    let fraction = if top >= 23 { size >> (top - 23) } else { size << (23 - top) } as u32 & 0x7f_ffff;
    (u32::from(value < 0) << 31) | (top + 103) << 23 | fraction
}

/// Float bits as integers in the order of their values.
fn ordered(bits: u32) -> i64 {
    if bits >> 31 != 0 { -1 - i64::from(bits & 0x7fff_ffff) } else { i64::from(bits) }
}

fn unordered(value: i64) -> u32 {
    if value < 0 { (!value) as u32 | 0x8000_0000 } else { value as u32 }
}

const ROUNDED_BITS: u32 = 16;

/// The same message with its positions as a `rounded` packet writes them.
pub fn round(message: &mut Message) {
    for record in &mut message.records {
        for (value, origin) in record.state.position.iter_mut().zip(message.origin) {
            *value = placed(nearest(*value, origin, ROUNDED_BITS) << (ROUNDED_BITS - GRID_BITS), origin);
        }
    }
}

fn nearest(bits: u32, origin: u32, step: u32) -> i64 { (fixed(bits) - fixed(origin) + (1 << (step - 1))) >> step }

/// Players' positions are whole multiples of 1/8192 m before the server moves them to the world.
const GRID_BITS: u32 = 11;

/// Moves a whole multiple of 1/8192 m to the world as the server does.
fn placed(steps: i64, origin: u32) -> u32 {
    if origin == 0 { return float(steps << GRID_BITS); }
    (f32::from_bits(float(steps << GRID_BITS)) + f32::from_bits(origin)).to_bits()
}

/// The multiple of 1/8192 m that ends up at `bits`, if there is one.
fn steps(bits: u32, origin: u32) -> Option<i64> {
    let near = nearest(bits, origin, GRID_BITS);
    (placed(near, origin) == bits).then_some(near)
}

/// The directions of a keyboard, by symbol.
const DIRECTIONS: [[i32; 2]; 9] = [[0, 0], [0, 32767], [0, -32767], [32767, 0], [-32767, 0], [23170, 23170], [-23170, 23170],
    [23170, -23170], [-23170, -23170]];

/// The square root, cut off.
fn root(value: i64) -> i64 {
    let (mut low, mut high) = (0i64, 32768i64);
    while high - low > 1 { let middle = (low + high) / 2; if middle * middle <= value { low = middle } else { high = middle } }
    low
}

fn direction(push: &[i32; 4]) -> usize { DIRECTIONS.iter().position(|way| way[..] == push[2..]).unwrap_or(9) }

/// One coordinate against where the soldier was expected.
fn coordinate<C: Coder>(c: &mut C, rounded: bool, grid: usize, context: usize, origin: u32, expected: i64, before: u32, value: u32) -> (u32, i64) {
    if rounded {
        let near = (expected - fixed(origin) + (1 << (ROUNDED_BITS - 1))) >> ROUNDED_BITS;
        let off = c.signed(context + 2 * AGES * STEPS * NUMBER, nearest(value, origin, ROUNDED_BITS) - near);
        return (placed(near.wrapping_add(off) << (ROUNDED_BITS - GRID_BITS), origin), off << (ROUNDED_BITS - GRID_BITS));
    }
    let whole = steps(value, origin);
    if c.bit(grid + usize::from(steps(before, origin).is_some()), whole.is_some()) {
        let near = (expected - fixed(origin) + (1 << (GRID_BITS - 1))) >> GRID_BITS;
        let off = c.signed(context, whole.unwrap_or(0) - near);
        (placed(near.wrapping_add(off), origin), off)
    } else {
        let near = ordered(float(expected));
        let off = c.signed(context + AGES * STEPS * NUMBER, ordered(value) - near);
        (unordered(near.wrapping_add(off)), off >> 5)
    }
}

/// Codes one message against `reference`, the newest record of this soldier the receiver is known to have, or against
/// nothing. A writer passes the message; a reader passes an empty one and gets the original back.
pub fn message<C: Coder>(c: &mut C, packet: &mut Packet, reference: Option<&Known>, message: &Message) -> (Message, Known) {
    c.mark("count");
    let mut known = reference.cloned().unwrap_or_default();
    let count = c.number(COUNT, message.records.len() as u64).min(64) as usize;
    c.mark("base");
    let changed = c.bit(BASE + usize::from(reference.is_none()), message.base != known.base);
    if reference.is_none() {
        if changed { known.base = c.signed(BASE_CHANGE, message.base); }
        known.state.clock = known.base;
        known.spacing = 256;
    }
    known.first = reference.is_none();
    known.measured = false;
    if c.bit(MOVED + usize::from(reference.is_none()), message.origin != known.origin) {
        for (axis, value) in known.origin.iter_mut().enumerate() { *value = c.raw(32, u64::from(message.origin[axis])) as u32; }
    }
    let mut out = Message { base: known.base, origin: known.origin, records: Vec::with_capacity(count) };
    let nothing = Record::default();
    for index in 0..count {
        if c.spent() { break; }
        let record = message.records.get(index).unwrap_or(&nothing);
        let state = one(c, packet, &mut known, index, reference.is_none() && index == 0, record);
        if index == 0 && changed && reference.is_some() {
            // Bots count from their first record.
            c.mark("base");
            known.base = state.state.clock.wrapping_add(c.signed(BASE_CHANGE + NUMBER, message.base.wrapping_sub(state.state.clock)));
            out.base = known.base;
        }
        out.records.push(state);
    }
    (out, known)
}

fn one<C: Coder>(c: &mut C, packet: &mut Packet, known: &mut Known, index: usize, first: bool, record: &Record) -> Record {
    let (before, now) = (known.state.clone(), &record.state);
    let mut state = State::default();
    c.mark("clock");
    let expected = if index > 0 { 16 } else { packet.elapsed.unwrap_or(16) };
    let kind = if index > 0 { 2 } else { usize::from(packet.elapsed.is_some()) };
    let elapsed = expected.wrapping_add(c.signed(ELAPSED + kind * NUMBER, now.clock.wrapping_sub(before.clock).wrapping_sub(expected)));
    state.clock = before.clock.wrapping_add(elapsed);
    if index == 0 && !first { packet.elapsed = Some(elapsed); }
    let elapsed = elapsed.clamp(0, 4096);
    let age = age(elapsed);
    c.mark("sequence");
    let steps = ((elapsed * 16 + known.spacing / 2) / known.spacing).max(1);
    let steps = steps.wrapping_add(c.signed(SEQUENCE + kind * NUMBER, i64::from(now.sequence) - i64::from(before.sequence) - steps));
    state.sequence = i64::from(before.sequence).wrapping_add(steps) as i32;
    if steps > 0 && !first { known.spacing = ((known.spacing + elapsed * 16 / steps) / 2).clamp(16, 1024); }

    c.mark("flags");
    let whole = c.bit(WHOLE + usize::from(before.flags == COMPLETE) + 2 * usize::from(first), now.flags == COMPLETE && now.delta == 0);
    if !whole { state.delta = c.number(DELTA, u64::from(now.delta)) as u32; }
    let changes = [now.push != before.push, now.turn != before.turn, now.position != before.position, now.stance != before.stance,
        now.lean != before.lean, now.buttons != before.buttons, now.health != before.health];
    let mut changed = [false; 7];
    let moving = usize::from(known.rate != [0; 3]);
    for (part, change) in changes.into_iter().enumerate() {
        let near = match part { 0 | 1 | 2 => moving + 2 * usize::from(before.flags >> part & 1) + 4 * usize::from(part > 0 && changed[part - 1]), _ => 0 };
        changed[part] = c.bit(CHANGED + (part * AGES + age) * 8 + near, change);
    }
    if whole { state.flags = COMPLETE } else {
        for (bit, part) in [Some(0), Some(1), Some(2), Some(3), Some(4), Some(5), None, Some(6)].into_iter().enumerate() {
            let near = part.map_or(0, |part: usize| usize::from(changed[part])) + 2 * usize::from(before.flags >> bit & 1) + 4 * usize::from(steps > 1);
            state.flags |= u8::from(c.bit(FLAG + bit * 8 + near, now.flags >> bit & 1 != 0)) << bit;
        }
    }

    c.mark("push");
    state.push = before.push;
    if changed[0] {
        let was = direction(&before.push);
        let way = c.tree(DIRECTION + was * 16, 4, direction(&now.push) as u32) as usize;
        if let Some(way) = DIRECTIONS.get(way) { state.push[2..].copy_from_slice(way); } else {
            let long = usize::from(c.bit(LONGER + usize::from(before.push[3].abs() > before.push[2].abs()), now.push[3].abs() > now.push[2].abs()));
            let (short, long) = (3 - long, 2 + long);
            state.push[short] = before.push[short].wrapping_add(c.signed(PUSH + age * NUMBER, i64::from(now.push[short]) - i64::from(before.push[short])) as i32);
            let side = c.bit(LONGER + 2 + usize::from(before.push[long] < 0), now.push[long] < 0);
            let size = root((32767i64 * 32767 - i64::from(state.push[short]).pow(2)).max(0));
            let size = size.wrapping_add(c.signed(PUSH + AGES * NUMBER, i64::from(now.push[long]).abs() - size));
            state.push[long] = if side { size.wrapping_neg() } else { size } as i32;
        }
        let [x, z] = [i64::from(state.push[2]), i64::from(state.push[3])];
        let mut speed = 0;
        if way != 0 {
            let along = i64::from(now.push[0]) * x + i64::from(now.push[1]) * z;
            let kind = if way == was { 0 } else if was == 0 { 1 } else { 2 };
            let measured = (along + if along < 0 { -16383 } else { 16383 }) / 32767;
            // The limit is far above any real speed. It keeps what follows from it small whatever a packet says.
            speed = known.speed.wrapping_add(c.signed(SPEED + (kind * AGES + age) * NUMBER, measured - known.speed)).clamp(-FASTEST, FASTEST);
            known.speed = speed;
        }
        for (part, way) in [x, z].into_iter().enumerate() {
            let expected = speed * way / 32767;
            state.push[part] = expected.wrapping_add(c.signed(DRIFT + (part + 2 * usize::from(speed == 0)) * NUMBER, i64::from(now.push[part]) - expected)) as i32;
        }
    }
    c.mark("turn");
    state.turn = before.turn;
    let mut swing = 0;
    if changed[1] {
        let turned = c.signed(TURN + (age * STEPS + step(known.swing)) * NUMBER, i64::from(now.turn[0].wrapping_sub(before.turn[0]) as i16));
        state.turn[0] = before.turn[0].wrapping_add(turned as i32) & 0xffff;
        let raised = c.signed(PITCH + (age * STEPS + step(turned)) * NUMBER, i64::from(now.turn[1]) - i64::from(before.turn[1]));
        state.turn[1] = state.turn[1].wrapping_add(raised as i32);
        c.mark("spread");
        let spread = c.signed(SPREAD + (age * STEPS + step(known.spread)) * NUMBER, i64::from(now.turn[2]) - i64::from(before.turn[2]));
        state.turn[2] = state.turn[2].wrapping_add(spread as i32);
        known.spread = spread;
        swing = turned.saturating_abs().max(raised.saturating_abs());
    }
    known.swing = swing;

    c.mark("position");
    state.position = before.position;
    let was = before.position.map(fixed);
    if changed[2] {
        let expected: [i64; 3] = std::array::from_fn(|axis| was[axis] + known.rate[axis] * elapsed / 16);
        let speed = known.rate[0].abs().max(known.rate[2].abs()) >> 14;
        let (x, off) = coordinate(c, packet.rounded, GRID, ACROSS + (age * STEPS + step(speed)) * NUMBER, known.origin[0], expected[0], before.position[0], now.position[0]);
        let (z, _) = coordinate(c, packet.rounded, GRID + 2, ALONG + (age * STEPS + step(off)) * NUMBER, known.origin[2], expected[2], before.position[2], now.position[2]);
        c.mark("height");
        let (y, _) = coordinate(c, packet.rounded, GRID + 4, HEIGHT + (age * STEPS + step(known.rate[1] >> 12)) * NUMBER, known.origin[1], expected[1], before.position[1], now.position[1]);
        state.position = [x, y, z];
    }
    if elapsed > 0 {
        let here = state.position.map(fixed);
        for axis in 0..3 {
            known.rate[axis] = if first { 0 } else { rate(here[axis] - was[axis], elapsed) };
        }
        if index > 0 { known.measured = true; }
    }

    c.mark("rest");
    state.lean = before.lean;
    if changed[4] { for (axis, value) in state.lean.iter_mut().enumerate() { *value = c.raw(32, u64::from(now.lean[axis])) as u32; } }
    state.health = before.health;
    if changed[6] { state.health = before.health.wrapping_add(c.signed(HEALTH, i64::from(now.health) - i64::from(before.health)) as i32); }
    state.stance = if changed[3] { c.tree(STANCE, 8, u32::from(now.stance)) as u8 } else { before.stance };
    state.buttons = if changed[5] { c.tree(BUTTONS, 8, u32::from(now.buttons)) as u8 } else { before.buttons };

    c.mark("actions");
    let actions = if state.flags & ACTIONS != 0 { list(c, &mut known.actions, usize::from(whole), &record.actions) } else { Vec::new() };
    known.state = state.clone();
    Record { state, actions }
}

/// Codes an action list against the latest action of each class.
fn list<C: Coder>(c: &mut C, latest: &mut [Option<Arc<Action>>; CLASSES], kind: usize, actions: &[Action]) -> Vec<Action> {
    let count = c.number(LIST + kind * NUMBER, actions.len() as u64).min(32) as usize;
    let nothing = Action::default();
    let mut out = Vec::new();
    let mut total_bytes = 0usize;
    while out.len() < count && !c.spent() && total_bytes < 8192 {
        let item = action(c, latest, actions.get(out.len()).unwrap_or(&nothing));
        total_bytes = total_bytes.saturating_add(item.bytes.len()).saturating_add(item.bits.len() * 3);
        out.push(item);
    }
    out
}

fn action<C: Coder>(c: &mut C, latest: &mut [Option<Arc<Action>>; CLASSES], now: &Action) -> Action {
    let mut action = Action { index: c.tree(KIND, 5, u32::from(now.index)) as u16, ..Action::default() };
    let class = class(action.index);
    let before = latest[class].take();
    let length = c.number(LENGTH + class * NUMBER, now.bytes.len() as u64).min(LONGEST_ACTION) as usize;
    action.bytes = c.bytes(REPEAT + class * PLACES * 5, BYTES + class * PLACES * 256, before.as_ref().map(|before| &before.bytes[..]), &now.bytes, length);
    let layout = |action: &Action| action.bits.iter().map(|bit| bit.0).collect::<Vec<_>>();
    let mut places = before.as_deref().map(layout).unwrap_or_default();
    if !c.bit(LAYOUT + class, layout(now) == places) {
        let count = c.number(BITS + class * NUMBER, now.bits.len() as u64).min(256) as usize;
        let mut last = 0u16;
        places = Vec::new();
        for at in 0..count {
            if c.spent() { break; }
            let place = now.bits.get(at).map_or(0, |bit| bit.0);
            last = last.wrapping_add(c.number(GAP + class * NUMBER, u64::from(place.wrapping_sub(last))) as u16);
            places.push(last);
        }
    }
    action.bits = places.iter().enumerate()
        .map(|(at, place)| (*place, c.bit(BIT + class * 16 + at.min(15), now.bits.get(at).is_some_and(|bit| bit.1)))).collect();
    latest[class] = Some(Arc::new(action.clone()));
    action
}

/// What a packet says about one soldier besides the movement itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Part {
    pub slot: u8,
    pub entity: u32,
    pub seed: i32,
    pub epoch: u32,
    pub wait: u32,
    /// The soldier's messages with actions or a health change up to and including this one.
    pub groups: u32,
    /// Whether this message is one of those.
    pub grouped: bool,
    /// Whether the soldier's health changed.
    pub hurt: bool,
    pub message: Message,
}

/// Actions and health of a message that was lost, on their own.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Group {
    pub slot: u8,
    pub entity: u32,
    pub epoch: u32,
    pub wait: u32,
    pub number: u32,
    pub health: Option<i32>,
    pub actions: Vec<Action>,
}

/// Which packets of the other direction arrived: the newest, and what is known about those before it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Received { pub newest: u16, pub runs: Vec<u8> }

/// A packet to a client, without its number.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Downlink {
    pub received: Option<Received>,
    /// The newest acknowledged input. With it, unless the client knows them already, the stream position it needs and
    /// the player's own ID index.
    pub ack: Option<(u16, Option<(u32, u32)>)>,
    pub groups: Vec<Group>,
    pub parts: Vec<Part>,
}

/// A packet from a client, without its number.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Uplink { pub received: Option<Received>, pub message: Option<Message> }

fn received<C: Coder>(c: &mut C, now: Option<&Received>) -> Option<Received> {
    if !c.bit(HEADER, now.is_some()) { return None; }
    let nothing = Received::default();
    let now = now.unwrap_or(&nothing);
    let newest = c.raw(16, u64::from(now.newest)) as u16;
    let mut runs = Vec::new();
    if c.bit(HEADER + 1, now.runs == [ALL]) { return Some(Received { newest, runs: vec![ALL] }); }
    while runs.len() < 1024 {
        let run = c.raw(8, u64::from(now.runs.get(runs.len()).copied().unwrap_or(ALL))) as u8;
        runs.push(run);
        if run == ALL { break; }
    }
    Some(Received { newest, runs })
}

/// Ends a list of runs: the rest is like the run it stands for.
pub const ALL: u8 = 255;

/// Stream positions and counts are sent in this many bits when nothing is known yet.
const POSITION: u32 = 24;

/// Codes a packet to a client, except its parts. A reader passes an empty packet.
pub fn head<C: Coder>(c: &mut C, now: &Downlink) -> Downlink {
    c.mark("report");
    let received = received(c, now.received.as_ref());
    c.mark("acknowledgement");
    let ack = c.bit(HEADER + 2, now.ack.is_some()).then(|| {
        let (sequence, epoch) = now.ack.unwrap_or_default();
        let sequence = c.raw(16, u64::from(sequence)) as u16;
        let epoch = c.bit(ALSO, epoch.is_some()).then(|| {
            let (epoch, player) = epoch.unwrap_or_default();
            (c.raw(POSITION, u64::from(epoch)) as u32, c.raw(32, u64::from(player)) as u32)
        });
        (sequence, epoch)
    });
    c.mark("groups");
    let mut groups = Vec::new();
    let nothing = Group::default();
    while c.bit(ALSO + 1, groups.len() < now.groups.len()) && groups.len() < 256 && !c.spent() {
        let next = group(c, now.groups.get(groups.len()).unwrap_or(&nothing));
        groups.push(next);
    }
    Downlink { received, ack, groups, parts: Vec::new() }
}

pub fn group<C: Coder>(c: &mut C, now: &Group) -> Group {
    let mut group = Group { slot: c.tree(SLOT, 5, u32::from(now.slot)) as u8, entity: c.raw(32, u64::from(now.entity)) as u32,
        epoch: c.raw(POSITION, u64::from(now.epoch)) as u32, wait: c.raw(POSITION, u64::from(now.wait)) as u32,
        number: c.raw(POSITION, u64::from(now.number)) as u32, ..Group::default() };
    group.health = c.even(now.health.is_some()).then(|| c.signed(HEALTH, i64::from(now.health.unwrap_or(0))) as i32);
    group.actions = list(c, &mut Default::default(), 0, &now.actions);
    group
}

/// Codes whether another part follows as number `at`.
pub fn another<C: Coder>(c: &mut C, at: usize, another: bool) -> bool { c.mark("slot"); c.bit(MORE + at.min(15), another) }

pub fn slot<C: Coder>(c: &mut C, slot: u8) -> u8 { c.tree(SLOT, 5, u32::from(slot)) as u8 }

/// Codes one soldier's part, after `slot`. None when it was written against a message the reader does not have.
pub fn part<C: Coder>(c: &mut C, packet: &mut Packet, slot: u8, reference: Option<&Known>, now: &Part) -> Option<(Part, Known)> {
    c.mark("about");
    let mut about = Part { slot, ..Part::default() };
    let known = c.bit(REFERENCE, reference.is_some());
    if known && reference.is_none() { return None; }
    let reference = reference.filter(|_| known);
    if let Some(known) = reference {
        (about.entity, about.seed) = (known.entity, known.seed);
        about.epoch = if c.bit(SAME, now.epoch == known.epoch) { known.epoch } else { c.raw(POSITION, u64::from(now.epoch)) as u32 };
        about.wait = known.wait.wrapping_add(c.number(WAIT, u64::from(now.wait.wrapping_sub(known.wait))) as u32);
        about.grouped = c.bit(GROUP, now.grouped);
        about.groups = known.groups.wrapping_add(c.number(GROUPS, u64::from(now.groups.wrapping_sub(known.groups).wrapping_sub(u32::from(now.grouped)))) as u32)
            .wrapping_add(u32::from(about.grouped));
    } else {
        about.entity = c.raw(32, u64::from(now.entity)) as u32;
        about.seed = c.raw(32, u64::from(now.seed as u32)) as u32 as i32;
        about.epoch = c.raw(POSITION, u64::from(now.epoch)) as u32;
        about.wait = c.raw(POSITION, u64::from(now.wait)) as u32;
        about.grouped = c.even(now.grouped);
        about.groups = c.raw(POSITION, u64::from(now.groups)) as u32;
    }
    if about.grouped { about.hurt = c.bit(GROUP + 1, now.hurt); }
    let (message, mut known) = message(c, packet, reference, &now.message);
    (known.entity, known.seed, known.epoch, known.wait, known.groups) = (about.entity, about.seed, about.epoch, about.wait, about.groups);
    about.message = message;
    Some((about, known))
}

/// Codes a packet from a client. None when it was written against a message the reader does not have.
pub fn uplink<C: Coder>(c: &mut C, reference: Option<&Known>, now: &Uplink) -> Option<(Uplink, Option<Known>)> {
    c.mark("report");
    let received = received(c, now.received.as_ref());
    if !c.bit(HEADER + 3, now.message.is_some()) { return Some((Uplink { received, message: None }, None)); }
    let nothing = Message::default();
    let known = c.bit(REFERENCE, reference.is_some());
    if known && reference.is_none() { return None; }
    let (message, known) = message(c, &mut Packet::new(false), reference.filter(|_| known), now.message.as_ref().unwrap_or(&nothing));
    Some((Uplink { received, message: Some(message) }, Some(known)))
}
