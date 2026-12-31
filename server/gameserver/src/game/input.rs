//! Client input batches, per-record receipts and prediction acknowledgements.
//! Decoding is pure: callers apply a batch only after it decoded completely.

use anyhow::{Context, bail, ensure};

use crate::build::{Build, Codec};
use crate::content::{self, Spawn};
use crate::netcode::Movement;
use crate::wire::compact::{movement as compact, native};
use crate::wire::{Id, IdTable, Reader, Writer, varint};

use super::actions::{BasicAction, DashAction, Echo, EquipRequest, FactionRequest, ImpactRequest, NavigationAction, ThrowRequest, WeaponAction,
    SkillCooldownAction, skip_skill_deploy, skip_weapon_drop};

mod history;
pub use history::History;

/// The newest acknowledged input record: frame sequence and input clock in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checkpoint {
    pub sequence: i32,
    pub clock: i64,
}

/// One Season 2 input record (record codec 16898a0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub sequence: i32,
    /// Input time relative to the batch baseline (222e180 subtracts the baseline).
    pub offset: i32,
}

#[derive(Debug, Default, PartialEq)]
pub struct Batch {
    pub records: Vec<Record>,
    /// The batch's own newest record in S3, also when newer input came before it.
    pub own: Option<Checkpoint>,
    /// Every received record, including retransmissions already retired from prediction.
    pub received_sequences: Vec<i32>,
    /// Native positions keyed by input sequence: world coordinates in S2, offsets in S3.
    pub positions: Vec<(i32, [f32; 3])>,
    /// Yaw in radians and vertical look in π/32767 steps upwards.
    pub looks: Vec<(i32, (f32, i16))>,
    /// Movement-state bytes (S3 input part 4, S2 flag 8); bit 4 is set while crouched or sliding.
    pub movement_states: Vec<(i32, u8)>,
    pub baseline: u64,
    pub actions: Vec<BasicAction>,
    pub faction_requests: Vec<FactionRequest>,
    pub weapon_actions: Vec<WeaponAction>,
    pub skill_cooldowns: Vec<SkillCooldownAction>,
    pub navigation_actions: Vec<NavigationAction>,
    pub dashes: Vec<DashAction>,
    pub equip_requests: Vec<EquipRequest>,
    pub throws: Vec<ThrowRequest>,
    pub impacts: Vec<ImpactRequest>,
    states: Vec<history::Delta>,
}

impl Batch {
    pub fn look(&self, latest: Option<Checkpoint>, newest: Checkpoint) -> Option<(f32, i16)> {
        newest_value(&self.looks, latest, newest)
    }
    /// Every view direction after `latest` and up to `newest`, in order.
    pub fn looks(&self, latest: Option<Checkpoint>, newest: Checkpoint) -> impl Iterator<Item = super::recording::Look> + '_ {
        let mut last = latest.map(|latest| latest.sequence);
        self.records.iter().filter_map(move |record| {
            if record.sequence > newest.sequence || last.is_some_and(|last| record.sequence <= last) { return None; }
            let &(_, (yaw, pitch)) = self.looks.iter().find(|(sequence, _)| *sequence == record.sequence)?;
            last = Some(record.sequence);
            Some(super::recording::Look { clock: self.baseline.wrapping_add_signed(record.offset.into()) as i64, yaw: super::recording::yaw_steps(yaw), pitch })
        })
    }
    pub fn crouched(&self, latest: Option<Checkpoint>, newest: Checkpoint) -> Option<bool> {
        newest_value(&self.movement_states, latest, newest).map(|state| state & CROUCHED != 0)
    }
    /// Sprinting; a slide sets the sprint bit together with the crouch bit.
    pub fn sprinting(&self, latest: Option<Checkpoint>, newest: Checkpoint) -> Option<bool> {
        newest_value(&self.movement_states, latest, newest).map(|state| state & (SPRINTING | CROUCHED) == SPRINTING)
    }
    pub fn sliding(&self, latest: Option<Checkpoint>, newest: Checkpoint) -> Option<bool> {
        newest_value(&self.movement_states, latest, newest).map(|state| state & (SPRINTING | CROUCHED) == SPRINTING | CROUCHED)
    }
    pub fn world_position(&self, latest: Option<Checkpoint>, newest: Checkpoint, origin: [f32; 3]) -> Option<[f32; 3]> {
        self.positions.iter().filter(|(sequence, _)| *sequence <= newest.sequence
            && latest.is_none_or(|latest| *sequence > latest.sequence))
            .max_by_key(|(sequence, _)| sequence)
            .map(|(_, position)| std::array::from_fn(|axis| origin[axis] + position[axis]))
    }

    /// The first record with the highest sequence newer than `latest`, as a checkpoint.
    pub fn newest(&self, latest: Option<Checkpoint>) -> Option<Checkpoint> {
        let newer = self.records.iter().filter(|record| latest.is_none_or(|latest| record.sequence > latest.sequence));
        let record = newer.reduce(|best, record| if record.sequence > best.sequence { record } else { best })?;
        // The clock keeps all 64 bits: the acknowledgement writes it as signed64 ZigZag.
        Some(Checkpoint { sequence: record.sequence, clock: self.baseline.wrapping_add_signed(record.offset.into()) as i64 })
    }
}

const SPRINTING: u8 = 2;
const CROUCHED: u8 = 4;

/// The value of the newest record up to `newest` that `latest` has not applied yet.
fn newest_value<T: Copy>(values: &[(i32, T)], latest: Option<Checkpoint>, newest: Checkpoint) -> Option<T> {
    values.iter().filter(|(sequence, _)| *sequence <= newest.sequence && latest.is_none_or(|latest| *sequence > latest.sequence))
        .max_by_key(|(sequence, _)| sequence).map(|(_, value)| *value)
}

/// Decodes a client input batch. `latest` resolves compressed S3 sequences.
pub fn decode(build: &Build, body: &[u8], player: Id, latest: Option<Checkpoint>) -> anyhow::Result<Batch> {
    match build.codec {
        Codec::Season2 => decode_season2(build, body, player),
        Codec::Season3 => decode_season3(build, body, player, latest),
    }
}

fn read_action(build: &Build, r: &mut Reader, index: u16, player: Id, input: Checkpoint, batch: &mut Batch) -> anyhow::Result<()> {
    let (actions, codec) = (&build.actions, build.codec);
    match index {
        _ if index == actions.navigation => batch.navigation_actions.push(NavigationAction::read(r, player, codec)?),
        _ if index == actions.basic => batch.actions.push(BasicAction::read(r, player, codec)?),
        _ if index == actions.equip => batch.equip_requests.push(EquipRequest::read(r, player, codec)?),
        _ if index == actions.weapon => batch.weapon_actions.push(WeaponAction::read(r, player, codec)?),
        _ if index == actions.throw => batch.throws.push(ThrowRequest::read(r, player, input, codec)?),
        _ if index == actions.impact => batch.impacts.push(ImpactRequest::read(r, player, codec)?),
        _ if index == actions.faction => batch.faction_requests.push(FactionRequest::read(r, player, build)?),
        _ if Some(index) == actions.dash => batch.dashes.push(DashAction::read(r, player, codec)?),
        _ if Some(index) == actions.skill_cooldown => batch.skill_cooldowns.push(SkillCooldownAction::read(r, player, codec)?),
        _ if Some(index) == actions.skill_deploy => skip_skill_deploy(r, player, codec)?,
        _ if Some(index) == actions.weapon_drop => skip_weapon_drop(r, player, codec)?,
        _ => bail!("unsupported input action registry entry {index}"),
    }
    Ok(())
}

/// Season 2 batch: a native nested header, the record count, the records, then the input
/// baseline. Booleans share one byte sequence across the whole batch, including the actions
/// inside records.
fn decode_season2(build: &Build, body: &[u8], player: Id) -> anyhow::Result<Batch> {
    let mut r = Reader::new(body);
    r.uint()?; // Native nested header, not a base clock.
    let count = r.byte()?;
    ensure!(count != 0, "empty input batch");
    let mut batch = Batch::default();
    for _ in 0..count {
        let flags = r.byte()?;
        let sequence = r.int()?;
        ensure!(sequence >= 0, "negative input sequence");
        ensure!(r.varint()? <= sequence as u64, "input sequence delta exceeds sequence");
        let offset = r.int()?;
        if flags & 1 != 0 {
            for _ in 0..4 {
                r.i16()?;
            }
        }
        if flags & 2 != 0 {
            // Yaw as in S3: raw little-endian u16 in 2π/65536 steps; the ZigZag int after it is pitch.
            let yaw = r.bytes(2)?;
            let yaw = f32::from(u16::from_le_bytes([yaw[0], yaw[1]])) * std::f32::consts::TAU / 65536.;
            batch.looks.push((sequence, (if yaw > std::f32::consts::PI { yaw - std::f32::consts::TAU } else { yaw }, r.i16()?)));
            r.finite_vec3()?;
        }
        if flags != 0 {
            let alternate_position = r.boolean()?;
            if alternate_position {
                r.finite_vec3()?;
            } else if flags & 4 != 0 {
                batch.positions.push((sequence, r.finite_vec3()?));
            }
            if flags & 128 != 0 {
                r.int()?;
            }
            if flags & 8 != 0 {
                batch.movement_states.push((sequence, r.byte()?));
            }
            if flags & 32 != 0 {
                r.byte()?;
            }
            if flags & 64 != 0 {
                for _ in 0..r.byte()? {
                    // Throw clocks are relative until the baseline after the records is known.
                    let index = u16::try_from(r.varint()?).context("input action registry index")?;
                    read_action(build, &mut r, index, player, Checkpoint { sequence, clock: i64::from(offset) }, &mut batch)?;
                }
            }
        }
        r.byte()?; // Record tag.
        batch.records.push(Record { sequence, offset });
        batch.received_sequences.push(sequence);
    }
    batch.baseline = r.i64()? as u64;
    for request in &mut batch.throws {
        request.input_clock = batch.baseline.wrapping_add_signed(request.input_clock) as i64;
    }
    r.finish()?;
    Ok(batch)
}

/// Season 3 batch: a base clock, the record count and the records. Sequences may be
/// compressed relative to the newest accepted record, so decoding needs the current checkpoint.
fn decode_season3(build: &Build, body: &[u8], player: Id, latest: Option<Checkpoint>) -> anyhow::Result<Batch> {
    let mut r = Reader::new(body);
    let base = r.i64()?;
    let count = r.byte()?;
    ensure!(count != 0, "empty input batch");
    let mut batch = Batch { baseline: base as u64, ..Batch::default() };
    let mut newest = latest;
    for _ in 0..count {
        let flags = r.byte()?;
        let sequence = season3_sequence(r.uint()?, newest.map(|checkpoint| checkpoint.sequence))?;
        let delta = r.varint()?;
        ensure!(delta <= sequence as u64, "input sequence delta exceeds sequence");
        let mut state = history::Delta { sequence, base: (delta != 0).then_some(sequence - delta as i32),
            parts: std::array::from_fn(|_| None) };
        let clock = base.checked_add(i64::from(r.int()?)).context("input clock overflow")?;
        ensure!(clock >= 0, "negative input clock");
        if flags & 1 != 0 {
            let at = r.position();
            for _ in 0..4 {
                r.i16()?;
            }
            state.parts[0] = Some(body[at..r.position()].to_vec());
        }
        let look = if flags & 2 != 0 {
            let at = r.position();
            // Yaw: raw little-endian u16 in 2π/65536 steps, the spawn heading's convention. The
            // ZigZag int after it follows vertical look (pitch), not the facing.
            let yaw = r.bytes(2)?;
            let yaw = f32::from(u16::from_le_bytes([yaw[0], yaw[1]])) * std::f32::consts::TAU / 65536.;
            let pitch = r.i16()?;
            r.u16()?;
            state.parts[1] = Some(body[at..r.position()].to_vec());
            Some((if yaw > std::f32::consts::PI { yaw - std::f32::consts::TAU } else { yaw }, pitch))
        } else { None };
        let position = if flags & 4 != 0 {
            let at = r.position(); let position = r.finite_vec3()?;
            state.parts[2] = Some(body[at..r.position()].to_vec());
            Some(position)
        } else { None };
        if flags & 16 != 0 {
            let at = r.position(); r.finite_vec3()?;
            state.parts[3] = Some(body[at..r.position()].to_vec());
        }
        if flags & 128 != 0 {
            r.int()?;
        }
        let movement_state = if flags & 8 != 0 {
            let state_byte = r.byte()?;
            state.parts[4] = Some(vec![state_byte]);
            Some(state_byte)
        } else { None };
        if flags & 32 != 0 {
            state.parts[5] = Some(vec![r.byte()?]);
        }
        if flags & 64 != 0 {
            for _ in 0..r.byte()? {
                let index = r.u16()?;
                read_action(build, &mut r, index, player, Checkpoint { sequence, clock }, &mut batch)?;
            }
        }
        r.byte()?; // Record tag.
        batch.states.push(state);
        batch.received_sequences.push(sequence);
        if batch.own.is_none_or(|own| sequence > own.sequence) { batch.own = Some(Checkpoint { sequence, clock }); }
        if newest.is_none_or(|newest| sequence > newest.sequence && clock >= newest.clock) {
            if let Some(position) = position { batch.positions.push((sequence, position)); }
            if let Some(look) = look { batch.looks.push((sequence, look)); }
            if let Some(movement_state) = movement_state { batch.movement_states.push((sequence, movement_state)); }
            newest = Some(Checkpoint { sequence, clock });
            batch.records.push(Record { sequence, offset: i32::try_from(clock - base)? });
        }
    }
    r.finish()?;
    Ok(batch)
}

/// A batch re-encoded for other clients, which play it on the sender's soldier.
#[derive(Debug, Clone, PartialEq)]
pub struct Relayed {
    codec: Codec,
    /// The batch's base clock as sent.
    base: Vec<u8>,
    /// What was added to the sender's positions.
    origin: [f32; 3],
    records: Vec<RelayedRecord>,
}

#[derive(Debug, Clone, PartialEq)]
struct RelayedRecord {
    sequence: i32,
    /// The earlier record whose fields this one leaves out; None for a complete record (delta 0).
    base: Option<i32>,
    offset: i32,
    complete_head: Option<Vec<u8>>,
    /// Flags, absolute sequence and the fields before the action list.
    head: Vec<u8>,
    /// S2's alternate-position bool shares the action bool stream.
    alternate_position: Option<bool>,
    after_position_bool: Vec<u8>,
    /// The action list (flag 64) by action registry index.
    actions: Option<Vec<(u16, Echo)>>,
}

impl Relayed {
    /// New observers need a full state even when the owner now sends only deltas.
    pub fn complete_from(&mut self, history: &History, health: i32, origin: [f32; 3]) {
        if self.codec != Codec::Season3 { return; }
        for record in &mut self.records {
            if record.base.is_none() { continue; }
            let Some(parts) = history.state(record.sequence) else { continue; };
            let mut w = Writer::default();
            w.byte(0xff); w.uint((record.sequence as u32) << 1 | 1); w.uint(0); w.int(record.offset);
            w.raw(&parts[0]); w.raw(&parts[1]);
            let mut coords = [0.0f32; 3];
            let mut finite = true;
            for (axis, bytes) in parts[2].chunks_exact(4).enumerate() {
                let v = f32::from_le_bytes(bytes.try_into().expect("position coordinate")) + origin[axis];
                if !v.is_finite() { finite = false; break; }
                coords[axis] = v;
            }
            if !finite { continue; }
            for v in coords { w.float(v); }
            w.raw(&parts[3]); w.int(health); w.raw(&parts[4]); w.raw(&parts[5]);
            record.complete_head = Some(w.into_bytes());
        }
    }

    /// Remote soldiers take health only from records with the health field (flag 0x80); owners
    /// send it rarely, so a record goes out complete: the first one, or for zero health the one
    /// with the dying locomotion action (`basic` is its registry index). Zero health in an earlier
    /// record left the soldier standing. Returns the sequence of the carrying record, or None.
    pub fn carry_health(&mut self, health: i32, basic: u16) -> Option<i32> {
        let record = if health > 0 { self.records.first_mut() } else {
            self.records.iter_mut().find(|record| record.actions.as_ref()
                .is_some_and(|actions| actions.iter().any(|(index, echo)| *index == basic && echo.is_dying())))
        };
        let record = record?;
        if record.head[0] & 0x80 != 0 { return Some(record.sequence); }
        let head = record.complete_head.take()?;
        record.head = head;
        record.base = None;
        record.actions = Some(record.actions.take().unwrap_or_default());
        Some(record.sequence)
    }

    /// Fallback when a dead player's client never emits `BasicAction(DYING)` (for example when
    /// killed mid-jump): upgrades the first record to carry zero health and injects `DYING` so
    /// remote clients ragdoll the soldier instead of leaving it frozen until respawn.
    pub fn carry_dying_fallback(&mut self, basic: u16, player: Id, sequence: u32) -> Option<i32> {
        let record = self.records.first_mut()?;
        if record.head[0] & 0x80 == 0 {
            let head = record.complete_head.take()?;
            record.head = head;
            record.base = None;
        } else {
            record.head[0] |= 0x40;
        }
        let dying = BasicAction { agent: player, clock: 0, sequence, kind: super::actions::DYING }.echo();
        record.actions.get_or_insert_with(Vec::new).push((basic, dying));
        Some(record.sequence)
    }

    /// Lets the soldier die in this batch, which its client sent before it knew: the first record carries zero health
    /// and `DYING`, and the body stays there. Returns that record's sequence and the body for `keep_down`; None, with
    /// nothing changed, when no full state is known (S2, a first delta).
    pub fn lay_down(&mut self, basic: u16, player: Id, sequence: u32) -> Option<(i32, Vec<u8>)> {
        if self.codec != Codec::Season3 { return None; }
        let body = self.records.first()?.body()?;
        self.keep_down(&body, basic);
        let record = self.records.first_mut()?;
        let dying = BasicAction { agent: player, clock: 0, sequence, kind: super::actions::DYING }.echo();
        record.actions = Some(vec![(basic, dying)]);
        Some((record.sequence, body))
    }

    /// Keeps a soldier who was laid down where the body lies: what its client sent before it knew of the death moves
    /// nothing and plays nothing. From the client's own `DYING` on, whose sequence it returns, records count again,
    /// without that action: the others have seen the death.
    pub fn keep_down(&mut self, body: &[u8], basic: u16) -> Option<i32> {
        let dies = |(index, echo): &(u16, Echo)| *index == basic && echo.is_dying();
        for record in &mut self.records {
            if let Some(actions) = record.actions.as_mut().filter(|actions| actions.iter().any(dies)) {
                actions.retain(|action| !dies(action));
                // The records it builds on reached the others as the body.
                if let Some(head) = record.complete_head.take() {
                    record.head = head;
                    record.base = None;
                }
                return Some(record.sequence);
            }
            let mut w = Writer::default();
            w.byte(0xff); w.uint((record.sequence as u32) << 1 | 1); w.uint(0); w.int(record.offset); w.raw(body);
            (record.head, record.complete_head, record.base, record.actions) = (w.into_bytes(), None, None, Some(Vec::new()));
        }
        None
    }

    /// Upgrades delta records whose base predates `health_seq` (the last server-injected health
    /// change) to complete records carrying the current authoritative health. On high-RTT
    /// connections, delta bases trail 10-20 records behind; without this, a delta referencing a
    /// pre-damage or pre-death base copies the stale health on observers' clients, rolling back
    /// health bars or resurrecting a dead soldier until respawn.
    pub fn preserve_health_since(&mut self, health_seq: i32) {
        for record in &mut self.records {
            if record.sequence > health_seq
                && record.head[0] & 0x80 == 0
                && record.base.is_some_and(|base| base < health_seq)
                && let Some(head) = record.complete_head.take()
            {
                record.head = head;
                record.base = None;
                record.actions = Some(record.actions.take().unwrap_or_default());
            }
        }
    }

    /// Puts actions that arrived after newer movement in front of this batch's own.
    pub fn lead_with(&mut self, late: &mut Vec<(u16, Echo)>) {
        if late.is_empty() { return; }
        let Some(record) = self.records.first_mut() else { return };
        let actions = record.actions.get_or_insert_with(Vec::new);
        let most = late.len().min(usize::from(u8::MAX) - actions.len().min(usize::from(u8::MAX)));
        actions.splice(..0, late.drain(..most));
        record.head[0] |= native::ACTIONS;
    }

    /// Leaves out the actions `fits` refuses by their size; how many those were.
    pub fn limit_actions(&mut self, mut fits: impl FnMut(usize) -> bool) -> usize {
        let mut refused = 0;
        for actions in self.records.iter_mut().filter_map(|record| record.actions.as_mut()) {
            actions.retain(|(_, echo)| { let fits = fits(echo.size()); refused += usize::from(!fits); fits });
        }
        refused
    }

    /// The batch as one receiver sees it; actions naming an ID without a counterpart there are left out.
    pub fn translated(&self, translate: impl Fn(Id) -> Option<Id>) -> Relayed {
        let records = self.records.iter().map(|record| RelayedRecord {
            actions: record.actions.as_ref().map(|actions| actions.iter()
                .filter_map(|(index, echo)| Some((*index, echo.translated(&translate)?))).collect()),
            ..record.clone()
        }).collect();
        Relayed { base: self.base.clone(), records, ..*self }
    }

    /// The records this receiver can play next, each with its trailing playback byte; None when
    /// none is left.
    pub fn play(&self, playback: &mut Playback) -> Option<Played> {
        let mut records = Vec::with_capacity(self.records.len());
        for (index, record) in self.records.iter().enumerate() {
            if record.sequence <= playback.newest { continue; }
            let mut record = record.clone();
            if !playback.has_base(&record) && let Some(head) = record.complete_head.take() {
                record.head = head;
                record.base = None;
                record.actions = Some(record.actions.unwrap_or_default());
            }
            if !playback.has_base(&record) { continue; }
            // Remote playback (f9f8c0) stalls and exits with DELTA-42 if a record's distance
            // from the previous sequence exceeds 127; bridge larger gaps with complete keyframes.
            if self.codec == Codec::Season3 && record.sequence.wrapping_sub(playback.newest) > 127
                && let Some(body) = record.body()
            {
                if let Some(head) = record.complete_head.take() {
                    record.head = head;
                    record.base = None;
                    record.actions = Some(record.actions.unwrap_or_default());
                }
                let room = usize::from(u8::MAX).saturating_sub(self.records.len() - index);
                while record.sequence.wrapping_sub(playback.newest) > 127 && records.len() < room {
                    let step = playback.newest.wrapping_add(127);
                    let offset = record.offset.wrapping_sub(16 * record.sequence.wrapping_sub(step));
                    let mut w = Writer::default();
                    w.byte(0xff); w.uint((step as u32) << 1 | 1); w.uint(0); w.int(offset); w.raw(&body);
                    let bridge = RelayedRecord {
                        sequence: step, base: None, offset, complete_head: None,
                        head: w.into_bytes(), alternate_position: None,
                        after_position_bool: Vec::new(), actions: Some(Vec::new()),
                    };
                    if let Some(byte) = playback.play(&bridge) {
                        records.push((bridge, byte));
                    } else {
                        break;
                    }
                }
            }
            if let Some(byte) = playback.play(&record) {
                records.push((record, byte));
            }
        }
        (!records.is_empty()).then(|| Played { codec: self.codec, base: self.base.clone(), origin: self.origin, seed: playback.seed, records })
    }
}

impl RelayedRecord {
    /// This soldier's full state with the sticks at rest, when it is known.
    fn body(&self) -> Option<Vec<u8>> {
        let head = self.complete_head.as_ref()
            .or_else(|| (self.base.is_none() && self.head.first().is_some_and(|b| b | native::ACTIONS == 0xff)).then_some(&self.head))?;
        still_body(head).ok()
    }
}

/// The state in a complete S3 record's head, after its clock, with the sticks at rest.
fn still_body(head: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut r = Reader::new(head);
    r.byte()?; r.uint()?; r.varint()?; r.int()?;
    let mut w = Writer::default();
    for _ in 0..4 { r.i16()?; w.int(0); }
    w.raw(&head[r.position()..]);
    Ok(w.into_bytes())
}

/// Where one receiver's playback of a sender's records stands.
///
/// A receiver plays a remote record once its trailing byte allows it (eeee40, f9f8c0): bit 7
/// marks a keyframe and the low bits give the distance to the sequence it builds on. Clients
/// send other values there, so each record goes out as a keyframe after the receiver's previous
/// one. A record with a nonzero delta takes its missing fields from an earlier record, so a
/// receiver starts with a complete one; without it, playback stalls and the client leaves with
/// DELTA-42. S3 reconstructs a missing first base from the owner's received state history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Playback {
    /// The sequence playback started after.
    seed: i32,
    newest: i32,
    /// The first complete record this receiver was sent.
    first: Option<i32>,
}

impl Playback {
    /// Playback that continues after `sequence`, the soldier's creation seed (+888).
    pub fn after(sequence: i32) -> Self {
        Self { seed: sequence, newest: sequence, first: None }
    }

    fn play(&mut self, record: &RelayedRecord) -> Option<u8> {
        if record.sequence <= self.newest || !self.has_base(record) {
            return None;
        }
        let distance = (record.sequence - self.newest).clamp(1, 127);
        self.newest = record.sequence;
        self.first.get_or_insert(record.sequence);
        Some(0x80 | distance as u8)
    }

    fn has_base(&self, record: &RelayedRecord) -> bool {
        record.base.is_none_or(|base| self.first.is_some_and(|first| base >= first && base <= self.newest))
    }
}

/// Relayed records for one receiver, with their playback bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct Played {
    codec: Codec,
    base: Vec<u8>,
    origin: [f32; 3],
    seed: i32,
    records: Vec<(RelayedRecord, u8)>,
}

impl Played {
    /// IDs the actions reference; they must be in the receiver's table first.
    pub fn ids(&self) -> Vec<Id> {
        self.records.iter().flat_map(|(record, _)| record.actions.iter().flatten()).flat_map(|(_, echo)| echo.ids()).collect()
    }

    /// The same records for the datagram format, which S3 clients with the current patch take instead of `write`.
    pub fn movement(&self, entity: u32, ids: &IdTable) -> anyhow::Result<Movement> {
        ensure!(self.codec == Codec::Season3, "only Season 3 has movement datagrams");
        let base = Reader::new(&self.base).i64()?;
        let records = self.records.iter().map(|(record, _)| Ok(compact::Record {
            state: native::read_head(&mut Reader::new(&record.head), base)?,
            actions: record.actions.iter().flatten().map(|(index, echo)| echo.action(*index, ids)).collect(),
        })).collect::<anyhow::Result<_>>()?;
        Ok(Movement { entity, seed: self.seed, message: compact::Message { base, origin: self.origin.map(f32::to_bits), records } })
    }

    /// Booleans inside the actions share the writer's bit-packed bytes, as in the client's batch.
    pub fn write(&self, w: &mut Writer) {
        if self.codec == Codec::Season3 { w.raw(&self.base); }
        w.byte(u8::try_from(self.records.len()).expect("at most the batch's records"));
        for (record, playback) in &self.records {
            w.raw(&record.head);
            if let Some(alternate) = record.alternate_position { w.boolean(alternate); }
            w.raw(&record.after_position_bool);
            if let Some(actions) = &record.actions {
                w.byte(u8::try_from(actions.len()).expect("at most the record's actions"));
                for (index, echo) in actions {
                    w.u16(*index);
                    echo.write_in_record(w, self.codec);
                }
            }
            w.byte(*playback);
        }
        if self.codec == Codec::Season2 {
            w.raw(&self.base);
            w.boolean(false); // Event 3's optional pair of control bytes is absent.
        }
    }
}

/// Movement, locomotion, equipment, weapon and throw actions replay on the sender's soldier; the
/// projectile itself comes from the throw confirmation. Impacts and faction requests act on the
/// sender's own world and stay there. Skill cooldowns also stay with their owner: their native
/// handler updates the receiving client's cooldown manager, regardless of the relayed actor.
fn relayed_action(build: &Build, r: &mut Reader, index: u16, player: Id, input: Checkpoint) -> anyhow::Result<Option<Echo>> {
    let (actions, codec) = (&build.actions, build.codec);
    Ok(match index {
        _ if index == actions.navigation => Some(NavigationAction::read(r, player, codec)?.echo),
        _ if index == actions.basic => Some(BasicAction::read(r, player, codec)?.echo()),
        _ if index == actions.equip => Some(EquipRequest::read(r, player, codec)?).filter(|request| relayable_equip(build, request)).map(|request| request.echo),
        _ if index == actions.weapon => Some(WeaponAction::read(r, player, codec)?.presentation),
        _ if index == actions.throw => Some(ThrowRequest::read(r, player, input, codec)?.echo),
        _ => {
            read_action(build, r, index, player, input, &mut Batch::default())?;
            None
        }
    })
}

/// QuickDeploy's weapon action already draws the thrown-script ability. Its additional equip
/// request queues a second draw; keep the later action 3 so the soldier can put it away.
/// Unsupported abilities stay out because their equip animation cannot finish without a use.
fn relayable_equip(build: &Build, request: &EquipRequest) -> bool {
    #[cfg(test)]
    if request.item.high >= crate::wire::RECORDED { return true; }
    if request.c4_swap || request.action == 2 { return false; }
    match content::get().ability(request.item_type) {
        Some(ability) => build.ability_mechanics.contains(&request.item_type) && ability.mechanic.is_some()
            && !(request.action == 0 && matches!(ability.mechanic, Some(content::Mechanic::ThrownScript(_)))),
        None => !super::inventory::skill_slot(request.slot),
    }
}

/// The actions other players see from a batch whose movement is outdated.
pub fn late_actions(build: &Build, body: &[u8], player: Id) -> anyhow::Result<Vec<(u16, Echo)>> {
    let relayed = relay(build, body, player, None, 0, &mut None, RelayOrigin::sender([0.; 3]))?;
    Ok(relayed.into_iter().flat_map(|relayed| relayed.records).flat_map(|record| record.actions.unwrap_or_default()).collect())
}

/// An S3 batch re-encoded for another client: a receiver has no baseline for compressed
/// sequences, so every record's sequence becomes absolute. Actions name the sender's IDs; each
/// receiver gets them through `Relayed::translated`. Clients send zero in the record's health
/// field (flag 0x80); a remote agent takes its health from it, so the relay writes the sender's
/// `health`. Every other byte is kept; each receiver's `Playback` writes the trailing byte. The
/// receiver's validator (246dba0) requires a record whose delta is zero to keep all eight field
/// flags. `relayed` is the newest sequence already relayed; older records are left out.
/// Where a client measures its input positions until the server corrects one: S3 from the Practice entry spawn, S2 from
/// the world origin. A correction (a spawn or respawn) makes its transform the origin in both builds.
pub fn practice_origin(codec: Codec) -> [f32; 3] {
    match codec {
        Codec::Season2 => [0.; 3],
        Codec::Season3 => content::get().practice_zone.spawn.position,
    }
}

/// Where a sender's relayed positions appear: the sender's input origin, from which records are measured, and the
/// offset an admin mirror shows the sender at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RelayOrigin {
    pub input: [f32; 3],
    pub offset: [f32; 3],
}

impl RelayOrigin {
    pub const fn sender(input: [f32; 3]) -> Self { Self { input, offset: [0.; 3] } }

    pub fn shown(self) -> [f32; 3] { std::array::from_fn(|axis| self.input[axis] + self.offset[axis]) }
}

/// Records are offsets from the sender's input origin, but a remote agent takes them as world positions, so the relay
/// adds the origin. Returns None when the batch held nothing new.
pub fn relay(build: &Build, body: &[u8], player: Id, latest: Option<Checkpoint>, health: i32, relayed: &mut Option<i32>,
    origin: RelayOrigin) -> anyhow::Result<Option<Relayed>> {
    if build.codec == Codec::Season2 { return relay_season2(build, body, player, health, relayed, origin.shown()) }
    let origin = origin.shown();
    let mut r = Reader::new(body);
    let base = r.i64()?;
    let mut out = Relayed { codec: build.codec, base: body[..r.position()].to_vec(), origin, records: Vec::new() };
    let count = r.byte()?;
    let mut newest = latest;
    let mut sent = *relayed;
    for _ in 0..count {
        let flags = r.byte()?;
        let sequence = season3_sequence(r.uint()?, newest.map(|checkpoint| checkpoint.sequence))?;
        let fields = r.position();
        let delta = r.varint()?;
        ensure!(delta <= sequence as u64, "input sequence delta exceeds sequence");
        let offset = r.int()?;
        let clock = base.checked_add(i64::from(offset)).context("input clock overflow")?;
        if flags & 1 != 0 { for _ in 0..4 { r.i16()?; } }
        if flags & 2 != 0 { r.bytes(2)?; r.i16()?; r.u16()?; }
        let position_at = r.position();
        let position = if flags & 4 != 0 { Some(r.finite_vec3()?) } else { None };
        if flags & 16 != 0 { r.finite_vec3()?; }
        let before_health = r.position();
        if flags & 128 != 0 { r.int()?; }
        let after_health = r.position();
        if flags & 8 != 0 { r.byte()?; }
        if flags & 32 != 0 { r.byte()?; }
        let kept = r.position();
        let actions = if flags & 64 != 0 {
            let mut actions = Vec::new();
            for _ in 0..r.byte()? {
                let index = r.u16()?;
                if let Some(echo) = relayed_action(build, &mut r, index, player, Checkpoint { sequence, clock })? {
                    actions.push((index, echo));
                }
            }
            Some(actions)
        } else {
            None
        };
        r.byte()?;
        let accepted = newest.is_none_or(|newest| sequence > newest.sequence && clock >= newest.clock);
        if accepted {
            newest = Some(Checkpoint { sequence, clock });
        }
        if !accepted || sent.is_some_and(|previous| sequence <= previous) {
            continue;
        }
        sent = Some(sequence);
        let mut head = vec![flags];
        varint(u64::from(sequence as u32) << 1 | 1, &mut head);
        let record = head.len();
        head.extend_from_slice(&body[fields..before_health]);
        if let Some(position) = position {
            let at = record + position_at - fields;
            for (axis, value) in position.iter().enumerate() {
                head[at + 4 * axis..at + 4 * axis + 4].copy_from_slice(&(value + origin[axis]).to_le_bytes());
            }
        }
        if flags & 128 != 0 {
            varint(u64::from(((health << 1) ^ (health >> 31)) as u32), &mut head);
        }
        head.extend_from_slice(&body[after_health..kept]);
        let base = (delta != 0).then(|| sequence - i32::try_from(delta).expect("delta checked against the sequence"));
        out.records.push(RelayedRecord { sequence, base, offset, complete_head: None, head, alternate_position: None,
            after_position_bool: Vec::new(), actions });
    }
    r.finish()?;
    *relayed = sent;
    Ok((!out.records.is_empty()).then_some(out))
}

fn relay_season2(build: &Build, body: &[u8], player: Id, health: i32, relayed: &mut Option<i32>, origin: [f32; 3])
    -> anyhow::Result<Option<Relayed>> {
    let mut r = Reader::new(body);
    r.uint()?; // The receiver gets the remote soldier's numeric handle instead.
    let count = r.byte()?;
    ensure!(count != 0, "empty input batch");
    let mut out = Relayed { codec: build.codec, base: Vec::new(), origin, records: Vec::new() };
    let mut sent = *relayed;
    for _ in 0..count {
        let start = r.position();
        let flags = r.byte()?;
        let sequence = r.int()?;
        ensure!(sequence >= 0, "negative input sequence");
        let delta = r.uint()?;
        ensure!(delta <= sequence as u32, "input sequence delta exceeds sequence");
        let offset = r.int()?;
        if flags & 1 != 0 { for _ in 0..4 { r.i16()?; } }
        if flags & 2 != 0 { r.bytes(2)?; r.i16()?; r.finite_vec3()?; }
        let before_bool = r.position();
        let alternate_position = if flags != 0 { Some(r.boolean()?) } else { None };
        let after_bool = r.position();
        let position = if alternate_position == Some(true) || flags & 4 != 0 { Some(r.finite_vec3()?) } else { None };
        let before_health = r.position();
        if flags & 128 != 0 { r.int()?; }
        let after_health = r.position();
        if flags & 8 != 0 { r.byte()?; }
        if flags & 32 != 0 { r.byte()?; }
        let kept = r.position();
        let actions = if flags & 64 != 0 {
            let mut actions = Vec::new();
            for _ in 0..r.byte()? {
                let index = r.u16()?;
                if let Some(echo) = relayed_action(build, &mut r, index, player, Checkpoint { sequence, clock: i64::from(offset) })? { actions.push((index, echo)); }
            }
            Some(actions)
        } else { None };
        r.byte()?;
        if sent.is_some_and(|previous| sequence <= previous) { continue }
        sent = Some(sequence);
        let mut after_position_bool = body[after_bool..before_health].to_vec();
        if origin != [0.; 3] && let Some(position) = position {
            for axis in 0..3 {
                after_position_bool[4 * axis..4 * axis + 4].copy_from_slice(&(position[axis] + origin[axis]).to_le_bytes());
            }
        }
        if flags & 128 != 0 { varint(u64::from(((health << 1) ^ (health >> 31)) as u32), &mut after_position_bool); }
        after_position_bool.extend_from_slice(&body[after_health..kept]);
        out.records.push(RelayedRecord { sequence, base: (delta != 0).then_some(sequence - delta as i32), offset, complete_head: None,
            head: body[start..before_bool].to_vec(), alternate_position, after_position_bool, actions });
    }
    let baseline = r.position();
    r.i64()?;
    out.base = body[baseline..r.position()].to_vec();
    r.finish()?;
    *relayed = sent;
    Ok((!out.records.is_empty()).then_some(out))
}

/// Odd values carry an absolute sequence; even values carry its low 12 bits, resolved
/// within the native window around the previous sequence.
fn season3_sequence(encoded: u32, previous: Option<i32>) -> anyhow::Result<i32> {
    if encoded & 1 != 0 {
        return Ok((encoded >> 1) as i32);
    }
    let previous = previous.context("compressed input sequence has no baseline")?;
    let block = previous & !4095;
    let low = ((encoded >> 1) & 4095) as i32;
    for offset in [0i64, -4096, 4096] {
        let value = i64::from(block | low) + offset;
        if value >= 0 && (value - i64::from(previous)).abs() < 2047 {
            return Ok(i32::try_from(value)?);
        }
    }
    bail!("compressed input sequence is outside the native window")
}

/// Transmission receipts are per record, independently of the prediction checkpoint.
pub fn receipts(build: &Build, sequences: &[i32]) -> Vec<u8> {
    let Some(delimiter) = build.events.input_receipt else { return Vec::new() };
    sequences.iter().flat_map(|&sequence| {
        let mut w = Writer::default();
        w.int(sequence);
        w.into_message(delimiter)
    }).collect()
}

/// Prediction acknowledgement. S2 also carries the server clock as a signed32 difference
/// from the input clock, which the client samples separately.
pub fn ack(build: &Build, player: Id, checkpoint: Checkpoint, server_clock: u64, correction: Option<Spawn>, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(player);
    w.int(checkpoint.sequence);
    w.i64(checkpoint.clock);
    w.byte(0); // Frame delta.
    let correct = correction.is_some();
    let flags: &[bool] = match build.codec {
        Codec::Season2 => {
            w.int(server_clock.wrapping_sub(checkpoint.clock as u64) as i32);
            // Native fields 76 (apply correction), 77 (replace history), 75, 74 (position), 73, 78.
            &[correct, correct, false, correct, false, false]
        }
        Codec::Season3 => {
            w.int(0);
            // Native fields 75 (position), 74, 76 (apply correction), 77 (replace history), 78.
            &[correct, false, correct, correct, false]
        }
    };
    for &flag in flags {
        w.boolean(flag);
    }
    if let Some(spawn) = correction {
        for coordinate in spawn.position { w.float(coordinate); }
        w.float(spawn.angle);
    }
    w.into_message(build.events.input_ack)
}

/// Reads a recorded relayed message: the soldier, the records as the server had them, and their trailing bytes.
#[cfg(test)]
pub fn recorded(body: &[u8]) -> anyhow::Result<(u32, compact::Message, Vec<u8>)> {
    let build = crate::build::season3();
    let mut r = Reader::new(body);
    let (entity, base) = (r.uint()?, r.i64()?);
    r.recorded = Some(entity);
    let soldier = Id { high: crate::wire::RECORDED + 1, low: u64::from(entity) };
    let ids = IdTable::default();
    let mut records = Vec::new();
    let mut tails = Vec::new();
    for _ in 0..r.byte()? {
        let state = native::read_head(&mut r, base)?;
        let mut actions = Vec::new();
        if state.flags & native::ACTIONS != 0 {
            for _ in 0..r.byte()? {
                let index = r.u16()?;
                let echo = relayed_action(build, &mut r, index, soldier, Checkpoint { sequence: state.sequence, clock: state.clock })?;
                actions.push(echo.context("a relayed action")?.action(index, &ids));
            }
        }
        tails.push(r.byte()?);
        records.push(compact::Record { state, actions });
    }
    r.finish()?;
    Ok((entity, compact::Message { base, origin: [0; 3], records }, tails))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;

    #[test]
    fn c4_swaps_are_identified_by_flags_and_never_relay_uninitialized_fields() {
        for (capture, item_type) in [(fixture!("season3-c4-swap-input"), crate::content::C4_DETONATOR),
            (fixture!("season3-c4-swap-back-input"), crate::content::C4)] {
            let raw = Message::parse(&capture).unwrap();
            let batch = decode(season3(), &raw.body, LOCAL_PLAYER, None).unwrap();
            let request = batch.equip_requests.iter().find(|request| request.c4_swap).unwrap();
            assert_eq!((request.item_type, request.slot), (item_type, 5));
            assert!(!relayable_equip(season3(), request));
        }
    }

    #[test]
    fn biovida_uses_the_weapon_action_to_draw_once_and_still_relays_put_away() {
        let build = season3();
        for (bytes, previous, action) in [
            (fixture!("season3-biovida-draw-input"), 2870, Some(build.actions.weapon)),
            (fixture!("season3-biovida-equip-input"), 2880, None),
            (fixture!("season3-biovida-holster-input"), 2946, Some(build.actions.equip)),
        ] {
            let frame = Message::parse(&bytes).unwrap();
            let latest = Some(Checkpoint { sequence: previous, clock: 0 });
            let batch = decode(build, &frame.body, LOCAL_PLAYER, latest).unwrap();
            let relayed = relay(build, &frame.body, LOCAL_PLAYER, latest, 100, &mut None, RelayOrigin::sender([0.; 3])).unwrap().unwrap();
            let actions: Vec<_> = relayed.records.iter().flat_map(|record| record.actions.iter().flatten()).collect();
            match action {
                Some(index) if index == build.actions.weapon => {
                    assert_eq!(batch.weapon_actions.len(), 1);
                    assert_eq!(actions, [&(index, batch.weapon_actions[0].presentation.clone())]);
                }
                Some(index) => {
                    assert_eq!(batch.equip_requests[0].action, 3);
                    assert_eq!(actions, [&(index, batch.equip_requests[0].echo.clone())]);
                }
                None => {
                    assert_eq!(batch.equip_requests[0].action, 0);
                    assert_eq!(batch.equip_requests[0].item_type, content::items::BIOVIDA_BOOST);
                    assert!(actions.is_empty(), "the owner still equips, but observers get no second draw");
                }
            }
        }
    }

    #[test]
    fn biovida_cooldown_is_decoded_without_replaying_it_on_observers() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-biovida-cooldown-input")).unwrap();
        let latest = Some(Checkpoint { sequence: 8819, clock: 0 });
        let batch = decode(build, &frame.body, LOCAL_PLAYER, latest).unwrap();
        let action = &batch.skill_cooldowns[0];
        assert_eq!(action.script, Id::from_guid("271647AA623A95C7000487E68D68C042").unwrap());
        assert_eq!(action.attribute, Id::from_guid("271647AA62ABB5B100031B2B1734568E").unwrap());
        assert_eq!(action.operation, 1);
        let relayed = relay(build, &frame.body, LOCAL_PLAYER, latest, 40, &mut None, RelayOrigin::sender([0.; 3])).unwrap().unwrap();
        assert!(relayed.records.iter().all(|record| record.actions.as_ref().unwrap().is_empty()));
    }

    #[test]
    fn weapon_drop_after_swap_is_decoded_and_keeps_bundled_equip_and_weapon_actions() {
        let build = season3();
        // Live S3 captures right after a ground weapon swap: registry entry 6 (weapon drop)
        // followed in the same record by entry 7 (unequip action 2, flags 3) and entry 12 (weapon action).
        for (hex, previous, expected_item) in [
            ("aa02029c890b0142e32801fc48000000bd0803060504808080801001808080801083808080c001ce88e5c4d2a1cdc0e3573b44\
              07060204808080801001808080801083808080c0018c9199e29da1cc01a58dfff685f6c8e66a00000000010001000022040002\
              0000000300ff0c07808080801001808080801083808080c0018c9199e29da1cc01a58dfff685f6c8e66a00000000140080",
             1094, "0000000C000000030000000100000000"),
            ("a20202b8e7030140cb2e01d29c0803066404808080801001808080801091808080c00187d9e243fcb6f43f5ca6cf43\
              07650204808080801001808080801091808080c001f5b0fdf2fafe8404a5e192f285f6c8e66a00000000010001000022040002\
              0400000300ff0c66808080801001808080801091808080c001f5b0fdf2fafe8404a5e192f285f6c8e66a00000004140080",
             2000, "0000000C000000110000000100000000"),
        ] {
            let frame = crate::wire::hex::decode(hex).unwrap();
            let message = Message::parse(&frame).unwrap();
            let latest = Some(Checkpoint { sequence: previous, clock: 0 });
            let batch = decode(build, &message.body, LOCAL_PLAYER, latest).unwrap();
            assert_eq!(batch.equip_requests.len(), 1);
            assert_eq!(batch.equip_requests[0].action, 2);
            assert_eq!(batch.weapon_actions.len(), 1);
            assert_eq!(batch.equip_requests[0].item, Id::from_guid(expected_item).unwrap());
            let relayed = relay(build, &message.body, LOCAL_PLAYER, latest, 100, &mut None, RelayOrigin::sender([0.; 3])).unwrap().unwrap();
            let indices: Vec<u16> = relayed.records.iter().flat_map(|r| r.actions.iter().flatten()).map(|(i, _)| *i).collect();
            assert_eq!(indices, vec![build.actions.weapon],
                "entry 6 and unequip action 2 stay with their owner while the weapon action still relays");
        }
    }

    #[test]
    fn receipt_matches_the_original_encoder_decoder_and_validator() {
        let frames = receipts(season3(), &[30000]);
        let message = Message::parse(&frames).unwrap();
        assert_eq!(message.opcode, season3().events.input_receipt.unwrap());
        assert_eq!(message.body, fixture!("season3-input-receipt-raw"));
        assert!(receipts(season2(), &[30000]).is_empty());
    }

    #[test]
    fn retransmissions_still_receive_individual_receipts_after_prediction_was_retired() {
        let frame = crate::wire::hex::decode(
            "60020001ff830e0092ae0600000000000000e80700000000bb012cbe94f61c3e00000000000000000000000000007f0008").unwrap();
        let message = Message::parse(&frame).unwrap();
        let first = decode(season3(), &message.body, LOCAL_PLAYER, None).unwrap();
        let repeated = decode(season3(), &message.body, LOCAL_PLAYER, first.newest(None)).unwrap();
        assert!(repeated.records.is_empty());
        assert_eq!(repeated.received_sequences, first.received_sequences);
        assert!(!receipts(season3(), &repeated.received_sequences).is_empty());
    }

    #[test]
    fn shield_shots_retain_both_the_wall_and_the_player_candidates() {
        for (frame, wall, player, hit_player) in [
            (fixture!("season3-shield-player-shot-input"), 0x8000_0000, 0x3_0000, false),
            (fixture!("season3-own-shield-shot-input"), 0x114, 0x3_0001, true),
        ] {
            let message = Message::parse(&frame).unwrap();
            let batch = decode(season3(), &message.body, LOCAL_PLAYER, None).unwrap();
            let shot = &batch.weapon_actions[0];
            let wall = Id { low: wall, high: 0x1_0000_0000 };
            let player = Id { low: player, high: wall.high };
            assert!(shot.echo.ids().contains(&wall));
            assert!(shot.echo.ids().contains(&player));
            assert!(shot.rays[0].agents.contains(&wall));
            assert!(shot.rays[0].agents.contains(&player));
            assert_eq!(shot.hits.iter().any(|hit| hit.entity == player), hit_player, "{:?}", shot.hits);
        }
    }

    #[test]
    fn character_hits_report_their_body_part_at_a_world_space_impact() {
        use crate::{content::TargetPart, game::damage_feedback::part_of};
        let message = Message::parse(&fixture!("season3-own-shield-shot-input")).unwrap();
        let batch = decode(season3(), &message.body, LOCAL_PLAYER, None).unwrap();
        let hit = batch.weapon_actions[0].rays.iter().flat_map(|ray| &ray.hits)
            .find(|hit| hit.entity == Id { low: 0x3_0001, high: 0x1_0000_0000 }).unwrap();
        assert_eq!(hit.part.and_then(part_of), Some(TargetPart::LowerBody));
        let message = Message::parse(&fixture!("season2-practice-target-shot-input")).unwrap();
        let batch = decode(season2(), &message.body, LOCAL_PLAYER, None).unwrap();
        let hit = batch.weapon_actions[0].rays[0].hits[0];
        assert_eq!(hit.part.and_then(part_of), Some(TargetPart::UpperBody));
        // The contact ends at the impact; its offset from the target's feet is reported separately.
        let feet: [f32; 3] = std::array::from_fn(|axis| hit.impact[axis] - hit.position[axis]);
        assert!((feet[1] - 25.).abs() < 0.01, "{feet:?}");
    }

    #[test]
    fn relayed_season3_records_keep_their_fields_with_absolute_sequences() {
        let frame = crate::wire::hex::decode(
            "60020001ff830e0092ae0600000000000000e80700000000bb012cbe94f61c3e00000000000000000000000000007f0008").unwrap();
        let body = Message::parse(&frame).unwrap().body;
        let relayed = written(&relay(season3(), &body, LOCAL_PLAYER, None, 0, &mut None, RelayOrigin::sender([0.0; 3])).unwrap().unwrap());
        let (original, copy) = (decode(season3(), &body, LOCAL_PLAYER, None).unwrap(), decode(season3(), &relayed, LOCAL_PLAYER, None).unwrap());
        assert_eq!(copy.records, original.records);
        assert_eq!(copy.positions, original.positions);
        assert_eq!(copy.actions, original.actions);
        // The native event 3 validator accepted this record only with its flags unchanged.
        assert_eq!(relayed[2], body[2], "record flags");
        // A compressed sequence resolves against the sender's checkpoint and leaves as an absolute one.
        let latest = Some(Checkpoint { sequence: original.records[0].sequence - 1, clock: 0 });
        assert_eq!(written(&relay(season3(), &relayed, LOCAL_PLAYER, latest, 0, &mut None, RelayOrigin::sender([0.0; 3])).unwrap().unwrap()), relayed);
        // A record is relayed once, as a keyframe one sequence after the previous one.
        let mut sent = Some(original.records[0].sequence - 1);
        let once = written(&relay(season3(), &body, LOCAL_PLAYER, None, 0, &mut sent, RelayOrigin::sender([0.0; 3])).unwrap().unwrap());
        assert_eq!(*once.last().unwrap(), 0x81);
        assert!(relay(season3(), &body, LOCAL_PLAYER, None, 0, &mut sent, RelayOrigin::sender([0.0; 3])).unwrap().is_none(), "a retransmission is not relayed again");
    }

    #[test]
    fn malformed_relay_batches_do_not_consume_the_senders_sequence() {
        let body = season3_capture();
        let mut broken = body.clone();
        broken.push(0);
        let mut sent = Some(896);
        assert!(relay(season3(), &broken, LOCAL_PLAYER, None, 100, &mut sent, RelayOrigin::sender([0.0; 3])).is_err());
        assert_eq!(sent, Some(896));
        assert!(relay(season3(), &body, LOCAL_PLAYER, None, 100, &mut sent, RelayOrigin::sender([0.0; 3])).unwrap().is_some());
        assert_eq!(sent, Some(897));
    }

    #[test]
    fn season2_relay_adds_the_origin_a_correction_set() {
        let body = Message::parse(&fixture!("season2-practice-input")).unwrap().body;
        let practice = written(&relay(season2(), &body, LOCAL_PLAYER, None, 100, &mut None,
            RelayOrigin::sender(practice_origin(Codec::Season2))).unwrap().unwrap());
        let mirror = written(&relay(season2(), &body, LOCAL_PLAYER, None, 100, &mut None,
            RelayOrigin { input: practice_origin(Codec::Season2), offset: [2., 0., 0.] }).unwrap().unwrap());
        let spawned = written(&relay(season2(), &body, LOCAL_PLAYER, None, 100, &mut None,
            RelayOrigin { input: [2., 0., 0.], offset: [0.; 3] }).unwrap().unwrap());
        assert_ne!(mirror, practice);
        assert_eq!(spawned, mirror, "a corrected origin moves the records as a mirror offset does");
    }

    #[test]
    fn season2_relay_keeps_world_positions_and_reencodes_the_shared_bool_stream() {
        let origin = practice_origin(Codec::Season2);
        for (capture, expected) in [(fixture!("season2-practice-input"), fixture!("season2-practice-relay-raw")),
            (fixture!("season2-m4a1-reload-start-input"), fixture!("season2-m4a1-reload-start-relay-raw")),
            (fixture!("season2-equip-input-m9"), fixture!("season2-equip-relay-m9-raw"))] {
            let body = Message::parse(&capture).unwrap().body;
            let relayed = relay(season2(), &body, LOCAL_PLAYER, None, 100, &mut None, RelayOrigin::sender(origin)).unwrap().unwrap();
            let remote = Id { low: 0x30001, ..LOCAL_PLAYER };
            let view = relayed.translated(|id| Some(if id == LOCAL_PLAYER { remote } else { id }));
            let played = view.play(&mut Playback::after(-1)).unwrap();
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, remote]);
            ids.add(&played.ids());
            let mut w = Writer::with_ids(&ids);
            w.uint(remote.low as u32);
            played.write(&mut w);
            assert_eq!(w.into_bytes(), expected);
            let mut sent = None;
            let mut broken = body.clone();
            broken.push(0);
            assert!(relay(season2(), &broken, LOCAL_PLAYER, None, 100, &mut sent, RelayOrigin::sender(origin)).is_err());
            assert_eq!(sent, None);
        }
    }

    /// A relayed batch whose actions name no IDs, as a receiver that played every earlier record gets it.
    fn written(relayed: &Relayed) -> Vec<u8> {
        let ids = IdTable::default();
        let mut w = Writer::with_ids(&ids);
        relayed.play(&mut Playback::after(relayed.records[0].sequence - 1)).unwrap().write(&mut w);
        w.into_bytes()
    }

    #[test]
    fn the_equip_after_a_thrown_barrier_decodes_and_reaches_other_players() {
        // Captured after a Mag Barrier throw: equip action 3 with the thrown item and slot 9.
        let raw = Message::parse(&fixture!("season3-barrier-equip-type3-input")).unwrap();
        let batch = decode(season3(), &raw.body, LOCAL_PLAYER, None).unwrap();
        let request = &batch.equip_requests[0];
        assert_eq!((request.action, request.item, request.slot), (3, Id { low: 0x10b, high: LOCAL_PLAYER.high }, 9));
        let relayed = relay(season3(), &raw.body, LOCAL_PLAYER, None, 100, &mut None, RelayOrigin::sender([0.0; 3])).unwrap().unwrap();
        assert_eq!(relayed.records.iter().flat_map(|record| record.actions.iter().flatten()).map(|(index, _)| *index).collect::<Vec<_>>(),
            [season3().actions.equip]);
    }

    #[test]
    fn soldiers_follow_weapons_and_the_skills_the_server_runs() {
        let raw = Message::parse(&fixture!("season3-barrier-equip-type3-input")).unwrap();
        let barrier = decode(season3(), &raw.body, LOCAL_PLAYER, None).unwrap().equip_requests.remove(0);
        assert!(relayable_equip(season3(), &barrier));
        let with = |item_type, slot| { let mut request = barrier.clone(); (request.item_type, request.slot) = (item_type, slot); request };
        let spiderbot = Id::from_guid("93D3086562B5BA440011B9FB1942B98B").unwrap();
        assert!(relayable_equip(season3(), &with(spiderbot, 3)));
        let eagle_vision = Id::from_guid("D678526962E956370002E13FA9E01A0D").unwrap();
        assert!(!relayable_equip(season2(), &with(eagle_vision, 3)), "an ability S2 does not run");
        let unknown = Id::from_guid("00000000000000010000000000000001").unwrap();
        assert!(!relayable_equip(season3(), &with(unknown, 4)), "an unknown ultimate");
        assert!(relayable_equip(season3(), &with(unknown, 0)), "a weapon");
        for build in [season2(), season3()] {
            assert!(relayable_equip(build, &barrier));
            assert!(relayable_equip(build, &with(content::items::FRAG, 2)), "Frag presentation remains supported");
        }
        assert!(relayable_equip(season2(), &with(content::items::BIOVIDA_BOOST, 3)), "verified in both builds");
    }

    #[test]
    fn a_receiver_starts_with_a_complete_record_and_plays_from_its_own_newest() {
        // Captured: the client resends complete record 117 with a faction request, then sends 118,
        // which takes its fields from 117. A receiver whose soldier was seeded with 117 never got
        // 117's fields, so 118 waits for the next complete record.
        let raw = Message::parse(&fixture!("season3-partial-record-input")).unwrap();
        let relayed = relay(season3(), &raw.body, LOCAL_PLAYER, None, 100, &mut Some(117), RelayOrigin::sender([0.0; 3])).unwrap().unwrap();
        assert_eq!(relayed.records.iter().map(|record| (record.sequence, record.base)).collect::<Vec<_>>(), [(118, Some(117))]);
        let mut playback = Playback::after(117);
        assert!(relayed.play(&mut playback).is_none());
        let record = |sequence, base| RelayedRecord { sequence, base, offset: 0, complete_head: None, head: Vec::new(), alternate_position: None,
            after_position_bool: Vec::new(), actions: None };
        let later = Relayed { codec: Codec::Season3, base: vec![0], origin: [0.; 3], records: vec![record(119, None), record(120, Some(119))] };
        let played = later.play(&mut playback).unwrap();
        assert_eq!(played.records.iter().map(|(record, byte)| (record.sequence, *byte)).collect::<Vec<_>>(), [(119, 0x82), (120, 0x81)]);
        assert!(later.play(&mut playback).is_none(), "each record plays once");
        // Another receiver that already played 118 continues from there.
        let mut synced = Playback { seed: 0, newest: 118, first: Some(100) };
        assert_eq!(later.play(&mut synced).unwrap().records[0].1, 0x81);
    }

    #[test]
    fn a_new_observer_gets_the_cached_full_state_when_the_owner_only_sends_deltas() {
        let raw = Message::parse(&fixture!("season3-partial-record-input")).unwrap();
        let mut history = History::default();
        history.observe(&decode(season3(), &raw.body, LOCAL_PLAYER, None).unwrap());
        let mut relayed = relay(season3(), &raw.body, LOCAL_PLAYER, None, 115, &mut Some(117), RelayOrigin::sender([1., 2., 3.])).unwrap().unwrap();
        relayed.complete_from(&history, 115, [1., 2., 3.]);
        let remote = Id { low: 0x30001, ..LOCAL_PLAYER };
        let view = relayed.translated(|id| Some(if id == LOCAL_PLAYER { remote } else { id }));
        let mut playback = Playback::after(117);
        let played = view.play(&mut playback).expect("a new observer need not wait for another owner keyframe");
        assert_eq!(played.records[0].0.base, None);
        assert_eq!(played.records[0].0.actions, Some(Vec::new()), "old baseline actions must not replay");
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, remote]);
        let mut w = Writer::with_ids(&ids); w.id(remote); played.write(&mut w);
        assert_eq!(w.into_bytes(), fixture!("season3-late-observer-relay-raw"));
        assert!(view.play(&mut playback).is_none(), "the expanded state plays once");
        let mut continuing = Playback { seed: 0, newest: 117, first: Some(100) };
        let ordinary = view.play(&mut continuing).unwrap();
        assert_eq!(ordinary.records[0].0.base, Some(117), "existing receivers keep their original delta bytes");
        assert_eq!(ordinary.records[0].0.head, relayed.records[0].head);
    }

    #[test]
    fn season3_relay_bridges_sequence_gaps_over_127_with_stepping_stones() {
        let raw = Message::parse(&fixture!("season3-partial-record-input")).unwrap();
        let mut history = History::default();
        history.observe(&decode(season3(), &raw.body, LOCAL_PLAYER, None).unwrap());
        let mut relayed = relay(season3(), &raw.body, LOCAL_PLAYER, None, 115, &mut Some(117), RelayOrigin::sender([1., 2., 3.])).unwrap().unwrap();
        relayed.complete_from(&history, 115, [1., 2., 3.]);
        // Simulate a 300-sequence (>1.05s) gap: receiver last played 100, next record is 400.
        relayed.records[0].sequence = 400;
        relayed.records[0].base = Some(399);
        let mut playback = Playback { seed: 0, newest: 100, first: Some(100) };
        let played = relayed.play(&mut playback).unwrap();
        let steps: Vec<_> = played.records.iter().map(|(r, b)| (r.sequence, r.base, *b)).collect();
        assert_eq!(steps, [
            (227, None, 0x80 | 127),
            (354, None, 0x80 | 127),
            (400, None, 0x80 | 46),
        ]);
        assert_eq!(playback.newest, 400);
        // Every bridged record must serialize cleanly for both the stream and datagram paths.
        let ids = IdTable::default();
        let mut w = Writer::with_ids(&ids);
        played.write(&mut w);
        assert!(!w.into_bytes().is_empty());
        assert_eq!(played.movement(1, &ids).unwrap().message.records.len(), 3);
        // A smaller gap (<127) whose delta base was never sent to this receiver must also upgrade to complete.
        relayed.records[0].sequence = 450;
        relayed.records[0].base = Some(449);
        let upgraded = relayed.play(&mut playback).unwrap();
        assert_eq!(upgraded.records.len(), 1);
        assert_eq!(upgraded.records[0].0.base, None);
        assert_eq!(upgraded.records[0].1, 0x80 | 50);
    }

    #[test]
    fn zero_health_travels_with_the_dying_action() {
        let basic = season3().actions.basic;
        let dying = BasicAction { agent: LOCAL_PLAYER, clock: 0, sequence: 9, kind: crate::game::actions::DYING }.echo();
        let record = |sequence, actions| RelayedRecord { sequence, base: Some(sequence - 1), offset: 0, complete_head: Some(vec![0xff]),
            head: vec![0x02], alternate_position: None, after_position_bool: Vec::new(), actions };
        let batch = |records| Relayed { codec: Codec::Season3, base: vec![0], origin: [0.; 3], records };
        let mut before = batch(vec![record(8, None)]);
        assert_eq!(before.carry_health(0, basic), None, "the dying action has not arrived");
        assert_eq!(before.carry_health(100, basic), Some(8));
        assert_eq!(before.records[0].head, [0xff]);
        let mut dead = batch(vec![record(8, None), record(9, Some(vec![(basic, dying)]))]);
        assert_eq!(dead.carry_health(0, basic), Some(9));
        assert_eq!(dead.records.iter().map(|record| (record.head[0], record.base)).collect::<Vec<_>>(), [(0x02, Some(7)), (0xff, None)]);
        let mut midair = batch(vec![record(10, None)]);
        assert_eq!(midair.carry_health(0, basic), None);
        assert_eq!(midair.carry_dying_fallback(basic, LOCAL_PLAYER, 11), Some(10));
        assert_eq!(midair.records[0].head, [0xff]);
        assert_eq!(midair.records[0].base, None);
        let actions = midair.records[0].actions.as_ref().unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].0, basic);
        assert!(actions[0].1.is_dying());
        // High-RTT delta whose base predates the death record (seq 10) must be upgraded so it
        // does not copy stale positive health from seq 5 on observers' clients.
        let mut after = batch(vec![
            RelayedRecord { sequence: 12, base: Some(5), ..record(12, None) },
            RelayedRecord { sequence: 13, base: Some(10), ..record(13, None) },
        ]);
        after.preserve_health_since(10);
        assert_eq!(after.records[0].head, [0xff]);
        assert_eq!(after.records[0].base, None);
        assert_eq!(after.records[1].head, [0x02]);
        assert_eq!(after.records[1].base, Some(10));
    }

    #[test]
    fn a_soldier_laid_down_stays_down_until_its_client_dies_too() {
        let basic = season3().actions.basic;
        let action = |kind| (basic, BasicAction { agent: LOCAL_PLAYER, clock: 0, sequence: 9, kind }.echo());
        let dying = |record: &RelayedRecord| record.actions.iter().flatten().filter(|(_, echo)| echo.is_dying()).count();
        let full = |sequence: i32, x: f32| {
            let mut w = Writer::default();
            w.byte(0xff); w.uint((sequence as u32) << 1 | 1); w.uint(0); w.int(33);
            for _ in 0..4 { w.int(-900); }
            w.raw(&[1, 2, 3, 4]); for v in [x, 0., 0.] { w.float(v); } w.raw(&[7; 12]); w.int(0); w.raw(&[1, 127]);
            w.into_bytes()
        };
        let record = |sequence: i32, actions| RelayedRecord { sequence, base: Some(sequence - 6), offset: 33, complete_head: Some(full(sequence, sequence as f32)),
            head: vec![0x02], alternate_position: None, after_position_bool: Vec::new(), actions };
        let batch = |records| Relayed { codec: Codec::Season3, base: vec![0], origin: [0.; 3], records };
        let state = |record: &RelayedRecord| still_body(&record.head).unwrap();

        let mut killed = batch(vec![record(10, Some(vec![action(1)])), record(11, None)]);
        let (at, body) = killed.lay_down(basic, LOCAL_PLAYER, 12).unwrap();
        assert_eq!((at, killed.records.iter().map(dying).collect::<Vec<_>>()), (10, vec![1, 0]));
        assert!(killed.records.iter().all(|record| record.base.is_none() && state(record) == body), "the body stays where the soldier died");
        assert_eq!(body, still_body(&full(10, 10.)).unwrap());

        let mut unaware = batch(vec![record(12, Some(vec![action(1)]))]);
        assert_eq!(unaware.keep_down(&body, basic), None);
        assert_eq!((state(&unaware.records[0]), &unaware.records[0].actions), (body.clone(), &Some(Vec::new())), "no move, no action");

        let mut aware = batch(vec![record(13, None), record(14, Some(vec![action(crate::game::actions::DYING), action(1)])), record(15, None)]);
        assert_eq!(aware.keep_down(&body, basic), Some(14));
        aware.preserve_health_since(14);
        assert!(aware.records.iter().all(|record| dying(record) == 0 && record.base.is_none()), "one death; nothing builds on the body");
        assert_eq!((state(&aware.records[0]), aware.records[1].actions.as_ref().unwrap().len()), (body, 1));
        assert_eq!(aware.records[2].head, full(15, 15.));

        let mut unknown = batch(vec![RelayedRecord { complete_head: None, ..record(10, None) }]);
        let before = unknown.clone();
        assert!(unknown.lay_down(basic, LOCAL_PLAYER, 12).is_none() && unknown == before);
    }

    #[test]
    fn relayed_season3_shots_name_the_receivers_ids_or_are_left_out() {
        let raw = Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap();
        let shot = decode(season3(), &raw.body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
        let relayed = relay(season3(), &raw.body, LOCAL_PLAYER, None, 100, &mut None, RelayOrigin::sender([0.0; 3])).unwrap().unwrap();
        let actions = |relayed: &Relayed| relayed.records.iter().flat_map(|record| record.actions.iter().flatten()).count();
        assert_eq!(actions(&relayed), 1);
        let (soldier, weapon) = (Id { low: 0x3_0001, ..LOCAL_PLAYER }, Id { low: 0x5_0100, ..LOCAL_PLAYER });
        let view = relayed.translated(|id| match id {
            LOCAL_PLAYER => Some(soldier),
            id if id == shot.item => Some(weapon),
            id => (id.high != LOCAL_PLAYER.high).then_some(id),
        });
        assert_eq!(actions(&view), 1);
        let ids = view.play(&mut Playback::after(view.records[0].sequence - 1)).unwrap().ids();
        assert!(ids.contains(&soldier) && ids.contains(&weapon) && ids.contains(&shot.item_type));
        assert!(!ids.contains(&LOCAL_PLAYER) && !ids.contains(&shot.item));
        // Without a counterpart for the weapon the shot is left out, but the movement stays.
        let unknown = relayed.translated(|id| (id.high != LOCAL_PLAYER.high).then_some(id));
        assert_eq!(actions(&unknown), 0);
        assert_eq!(unknown.records.len(), relayed.records.len());
    }

    fn ids() -> IdTable {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids
    }

    /// The checkpoint a Season 3 batch advances to, if any.
    fn newest_season3(body: &[u8], latest: Option<Checkpoint>) -> anyhow::Result<Option<Checkpoint>> {
        Ok(decode(season3(), body, LOCAL_PLAYER, latest)?.newest(latest))
    }

    #[test]
    fn season2_records_carry_the_crouch_bit() {
        let frame = Message::parse(&fixture!("season2-crouched-walk-input")).unwrap();
        let batch = decode(season2(), &frame.body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(batch.movement_states, [(14330, 6)]);
        assert_eq!(batch.crouched(None, batch.newest(None).unwrap()), Some(true));
    }

    #[test]
    fn season3_frag_requests_match_the_original_native_decoders() {
        let throw = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let batch = decode(season3(), &throw.body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(batch.throws.len(), 1);
        let request = &batch.throws[0];
        assert_eq!((request.echo.sequence, request.started_at, request.path_points), (33, 218365, 12));
        assert_eq!(request.item, Id { low: 0x10a, high: 0x100000000 });
        assert_eq!(request.origin, [-751.9081, 26.625662, 304.18222]);
        assert_eq!(request.object_ids, [Id { low: 14002553548166129458, high: 311725377528340 },
            Id { low: 14002553548166129458, high: 311719204441351 }]);

        let impact = Message::parse(&fixture!("season3-frag-impact-input")).unwrap();
        let batch = decode(season3(), &impact.body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(batch.impacts.len(), 1);
        let request = &batch.impacts[0];
        assert_eq!((request.echo.sequence, request.started_at, request.impact_at), (36, 218365, 219593));
        assert_eq!(request.object, Id { low: 15464968123938287926, high: 2632528928752119 });
        assert_eq!(request.other, Id::NULL);
        assert_eq!(request.position, [-744.53326, 25.035688, 306.0916]);
        for frame in [&throw, &impact] {
            for length in 0..frame.body.len() {
                assert!(decode(season3(), &frame.body[..length], LOCAL_PLAYER, None).is_err(), "truncated at {length}");
            }
            let foreign = Id { low: 2, ..LOCAL_PLAYER };
            assert!(decode(season3(), &frame.body, foreign, None).is_err());
        }
    }

    fn season3_capture() -> Vec<u8> {
        let frame = crate::wire::hex::decode(
            "60020001ff830e0092ae0600000000000000e80700000000bb012cbe94f61c3e00000000000000000000000000007f0008").unwrap();
        Message::parse(&frame).unwrap().body
    }

    #[test]
    fn practice_target_hit_resolves_the_projectile_local_id_table() {
        let frame = crate::wire::Message::parse(&fixture!("season2-practice-target-shot-input")).unwrap();
        let batch = decode(season2(), &frame.body, super::super::world::LOCAL_PLAYER, None).unwrap();
        let shot = &batch.weapon_actions[0];
        assert_eq!((shot.echo.sequence, shot.clip_ammo, shot.projectiles), (321, 34, 1));
        assert_eq!(shot.hits.len(), 1);
        assert_eq!(shot.hits[0].entity, Id { low: 0x10000, high: 0x100000000 });
        assert_eq!(shot.hits[0].position, [0.2987671, 1.3174019, 0.08746338]);
    }

    #[test]
    fn season3_practice_target_hits_are_retained() {
        let frame = Message::parse(&fixture!("season3-practice-target-shot-input")).unwrap();
        let batch = decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap();
        let shot = &batch.weapon_actions[0];
        // One shot entered and exited the target, then entered and exited scenery.
        // Later contact records append IDs to the same action-local table.
        assert_eq!((shot.echo.sequence, shot.projectiles, shot.hits.len()), (55, 4, 4));
        assert_eq!(shot.hits[0].entity, season3().practice.range_targets[4]);
        assert_eq!(shot.hits[1].entity, shot.hits[0].entity);
        assert_eq!(shot.hits[2].entity, Id::from_guid("EBD034BB617A4B1D000641F8B9BA680E").unwrap());
        assert_eq!(shot.hits[3].entity, shot.hits[2].entity);
        let expected = [0.3598911, 1.5089877, 0.0372424];
        for (actual, expected) in shot.hits[0].position.into_iter().zip(expected) {
            assert!((actual - expected).abs() < 0.00001);
        }
        for length in 0..frame.body.len() {
            assert!(decode(season3(), &frame.body[..length], LOCAL_PLAYER, None).is_err(), "truncated at {length}");
        }
    }

    #[test]
    fn npc_candidates_and_penetration_segments_are_retained_separately_from_prop_hits() {
        let frame = Message::parse(&fixture!("season3-practice-npc-shot-input")).unwrap();
        let batch = decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap();
        let shot = &batch.weapon_actions[0];
        assert_eq!(shot.projectiles, 4);
        assert_eq!(shot.rays.len(), 1);
        let ray = &shot.rays[0];
        assert_eq!(ray.origin, Some([-779.8528, 26.55476, 276.31927]));
        assert_eq!(ray.end, [-811.3965, 25.071924, 281.2927]);
        assert_eq!(ray.agents, [Id { low: 0x10000, high: 0x100000000 }]);
        // An NPC candidate is not an exact hit. The other records are the entry/exit
        // of a prop farther downrange and a later scenery contact.
        assert_eq!(shot.hits.len(), 3);
        assert_eq!(shot.hits[0].entity, season3().practice.range_targets[1]);
        assert_eq!(shot.hits[1].entity, shot.hits[0].entity);
        assert_eq!(shot.hits[2].entity, Id::from_guid("EBD034BB617A4B1D00064211F9C82A96").unwrap());
        for length in 0..frame.body.len() {
            assert!(decode(season3(), &frame.body[..length], LOCAL_PLAYER, None).is_err(), "truncated at {length}");
        }
    }

    #[test]
    fn season2_live_full_flags_match_the_native_decoder() {
        let frame = crate::wire::hex::decode(
            "5a020001ef00000a0000000000000000000000206e6f40f83f7f3f00000000006131e6bd0535013e00007f008000").unwrap();
        let batch = decode(season2(), &Message::parse(&frame).unwrap().body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(batch.newest(None), Some(Checkpoint { sequence: 0, clock: 5 }));
    }

    #[test]
    fn season2_capture_uses_native_frame_offsets_and_the_shared_bool() {
        // The original S2 decoder yields frames 0/1, time offsets 100/199 and baseline 0.
        let body = Message::parse(&fixture!("season2-practice-input")).unwrap().body;
        let batch = decode(season2(), &body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(batch.records, [Record { sequence: 0, offset: 100 }, Record { sequence: 1, offset: 199 }]);
        assert_eq!(batch.baseline, 0);
        assert!(newest_season3(&body, None).is_err());
    }

    #[test]
    fn season2_clock_reconstruction_preserves_signed_bits() {
        let batch = decode(season2(), &[0, 1, 0, 0, 0, 23, 0, 0], LOCAL_PLAYER, None).unwrap();
        assert_eq!(batch.newest(None), Some(Checkpoint { sequence: 0, clock: -12 }));
        let ack = Message::parse(&ack(season2(), LOCAL_PLAYER, batch.newest(None).unwrap(), 0, None, &ids())).unwrap();
        let mut r = Reader::new(&ack.body);
        assert_eq!((r.varint().unwrap(), r.int().unwrap(), r.i64().unwrap()), (1, 0, -12));
    }

    #[test]
    fn season2_newest_record_is_the_first_with_the_highest_newer_sequence() {
        let batch = Batch {
            records: vec![Record { sequence: 4, offset: 1 }, Record { sequence: 9, offset: 2 },
                          Record { sequence: 9, offset: 3 }, Record { sequence: 2, offset: 4 }],
            baseline: 1000,
            ..Batch::default()
        };
        assert_eq!(batch.newest(None), Some(Checkpoint { sequence: 9, clock: 1002 }));
        assert_eq!(batch.newest(Some(Checkpoint { sequence: 9, clock: 0 })), None);
    }

    #[test]
    fn station_positions_only_advance_with_a_fresh_acknowledged_record() {
        let batch = Batch { positions: vec![(4, [1.; 3]), (9, [2.; 3]), (12, [3.; 3])], ..Batch::default() };
        let checkpoint = Checkpoint { sequence: 9, clock: 100 };
        let origin = [-750., 25., 290.];
        assert_eq!(batch.world_position(Some(Checkpoint { sequence: 4, clock: 0 }), checkpoint, origin), Some([-748., 27., 292.]));
        assert_eq!(batch.world_position(Some(checkpoint), checkpoint, origin), None);
    }

    #[test]
    fn captured_firing_range_movement_is_relative_to_the_initial_network_transform() {
        let frame = Message::parse(&fixture!("season3-practice-zone-input")).unwrap();
        let batch = decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap();
        let checkpoint = batch.newest(None).unwrap();
        assert_eq!(checkpoint.sequence, 1080);
        assert_eq!(batch.positions, [(1080, [-23.032043, -0.00083732605, -24.906311])]);
        let zone = &crate::content::get().practice_zone;
        let position = batch.world_position(None, checkpoint, practice_origin(Codec::Season3)).unwrap();
        assert_eq!(position, [-773.5116, 25.001505, 265.47852]);
        assert!(zone.stations[0].volume.contains(position));
        assert!(!zone.stations[0].volume.contains(batch.positions[0].1));
    }

    #[test]
    fn captured_season2_practice_movement_is_measured_from_the_world_origin() {
        let frame = Message::parse(&fixture!("season2-practice-zone-input")).unwrap();
        let batch = decode(season2(), &frame.body, LOCAL_PLAYER, None).unwrap();
        let checkpoint = batch.newest(None).unwrap();
        let position = batch.world_position(None, checkpoint, practice_origin(Codec::Season2)).unwrap();
        assert_eq!(position, [-779.84766, 25.0017, 277.0682]);
        assert_eq!(position, batch.positions[0].1);
        assert!(crate::content::get().practice_zone.stations[0].volume.contains(position));
        assert_eq!(batch.world_position(Some(checkpoint), checkpoint, [0.; 3]), None);
    }

    #[test]
    fn season2_ack_matches_the_native_encoder() {
        // Distinct-clock fixture: frame 10, input clock 1988, server clock 2100.
        let mut table = IdTable::default();
        table.add(&[Id::NULL, Id { low: 42, high: 0 }, LOCAL_PLAYER]);
        let event = Message::parse(&ack(season2(), LOCAL_PLAYER, Checkpoint { sequence: 10, clock: 1988 }, 2100, None, &table)).unwrap();
        assert_eq!(event.opcode, 33);
        assert_eq!(event.body, fixture!("season2-distinct-clock-checkpoint"));
        let event = Message::parse(&ack(season2(), LOCAL_PLAYER, Checkpoint { sequence: 1, clock: 199 }, 199, None, &table)).unwrap();
        assert_eq!(event.body, fixture!("season2-checkpoint"));
    }

    #[test]
    fn spawn_corrections_match_both_native_encoders_decoders_and_validators() {
        // The captures face the other way than the practice zone's own spawn.
        let mut spawn = crate::content::get().practice_zone.spawn;
        spawn.angle = 0.0;
        for (build, raw) in [(season2(), fixture!("season2-ack-history-reset-raw")),
                             (season3(), fixture!("season3-ack-history-reset-raw"))] {
            let event = Message::parse(&ack(build, LOCAL_PLAYER, Checkpoint { sequence: 1, clock: 199 },
                199, Some(spawn), &ids())).unwrap();
            assert_eq!(event.opcode, build.events.input_ack);
            assert_eq!(event.body[0], 1);
            // The original codecs wrote a six-byte raw player UID instead of its table index.
            assert_eq!(&event.body[1..], &raw[6..]);
        }
    }

    #[test]
    fn season2_rejects_truncation_trailing_bytes_and_unknown_actions() {
        let body = Message::parse(&fixture!("season2-practice-input")).unwrap().body;
        for length in 0..body.len() {
            assert!(decode(season2(), &body[..length], LOCAL_PLAYER, None).is_err(), "{length}");
        }
        let mut trailing = body;
        trailing.push(0);
        assert!(decode(season2(), &trailing, LOCAL_PLAYER, None).is_err());
        assert!(decode(season2(), &[0, 1, 64, 0, 0, 2, 0, 1, 0, 0], LOCAL_PLAYER, None).is_err());
    }

    #[test]
    fn ultra008_dashes_decode_completely() {
        let body = Message::parse(&fixture!("season3-ultra008-dash-input")).unwrap().body;
        let batch = decode(season3(), &body, LOCAL_PLAYER, None).unwrap();
        let [first, second] = batch.dashes.as_slice() else { panic!("two dashes: {:?}", batch.dashes) };
        assert_eq!((first.sequence, second.sequence), (0x52, 0x53));
        assert_eq!(first.animation(), "Ult008_Melee");
        assert_eq!((first.floats[0], first.floats[5]), (50., 110.), "speed and the graph's 110 input");
        eprintln!("{first:?}\n{second:?}");
    }

    #[test]
    fn season2_reports_a_skill_cooldown_without_s3s_trailing_flag() {
        let body = Message::parse(&fixture!("season2-skill-cooldown-input")).unwrap().body;
        let batch = decode(season2(), &body, LOCAL_PLAYER, None).unwrap();
        let [cooldown] = batch.skill_cooldowns.as_slice() else { panic!("one cooldown") };
        assert_eq!(cooldown.script.to_guid(), "5C421F5C60B5E8A40004E1B95B6CA763", "Hijack's equip graph");
        assert_eq!((cooldown.attribute, cooldown.operation), (Id::NULL, 1));
        assert!((cooldown.seconds - 25.546).abs() < 0.01);
    }

    #[test]
    fn season2_captured_equips_preserve_modifiers_and_the_switch_counter() {
        for (fixture, slot, counter, item_type) in [
            (fixture!("season2-equip-input-m9"), 0, 0, "694566366196C7620002DF68CCF14EE3"),
            (fixture!("season2-equip-input-m4a1-mods"), 2, 1, "6ACD23B05EDFC6A500033109DC46488C"),
        ] {
            let body = Message::parse(&fixture).unwrap().body;
            let batch = decode(season2(), &body, LOCAL_PLAYER, None).unwrap();
            assert_eq!(batch.equip_requests.len(), 1);
            let equip = &batch.equip_requests[0];
            assert_eq!((equip.slot, equip.counter), (slot, counter));
            assert_eq!(equip.item_type, Id::from_guid(item_type).unwrap());
            assert!(batch.newest(None).is_some());
            let echo = equip.confirmation();
            let mut ids = IdTable::default();
            ids.add(&echo.ids());
            let event = Message::parse(&echo.message(536, &ids, Codec::Season2)).unwrap();
            assert_eq!(event.body.last(), Some(&counter));
            for length in 0..body.len() {
                assert!(decode(season2(), &body[..length], LOCAL_PLAYER, None).is_err());
            }
            assert!(decode(season2(), &body, Id::NULL, None).is_err());
        }
    }

    #[test]
    fn season2_shock_wire_deploy_and_cooldown_flags_keep_the_batch_aligned() {
        // A deploy action (registry 13) and two cooldowns, each with a shared flag bit, precede a shot.
        let deploy = decode(season2(), &Message::parse(&fixture!("season2-shock-wire-deploy-input")).unwrap().body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(deploy.records.len(), 1);
        let batch = decode(season2(), &Message::parse(&fixture!("season2-cooldowns-before-shot-input")).unwrap().body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(batch.skill_cooldowns.iter().map(|action| action.seconds).collect::<Vec<_>>(), [3., 6.]);
        assert_eq!((batch.weapon_actions[0].clip_ammo, batch.weapon_actions[0].projectiles), (35, 0));
    }

    #[test]
    fn season2_live_weapon_actions_decode_completely() {
        // M4A1 test shots: the first hits an entity, a later one carries two projectiles.
        let m4a1 = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let item = Id::from_guid("00000000000000020000000100000000").unwrap();
        for (fixture, sequence, clip_ammo, projectiles) in [
            (fixture!("season2-weapon-input-hit"), 53, 29, 1),
            (fixture!("season2-weapon-input-two-projectiles"), 72, 10, 2),
        ] {
            let body = Message::parse(&fixture).unwrap().body;
            let batch = decode(season2(), &body, LOCAL_PLAYER, None).unwrap();
            let shot = batch.weapon_actions.iter().find(|action| action.echo.sequence == sequence).unwrap();
            assert_eq!((shot.item, shot.item_type), (item, m4a1));
            assert_eq!((shot.reload_state, shot.clip_ammo, shot.projectiles), (0, clip_ammo, projectiles));
            assert!(batch.newest(None).is_some());
            for length in 0..body.len() {
                assert!(decode(season2(), &body[..length], LOCAL_PLAYER, None).is_err(), "{sequence} {length}");
            }
            assert!(decode(season2(), &body, Id::NULL, None).is_err());
        }
    }

    #[test]
    fn season3_capture_produces_the_live_verified_checkpoint() {
        let checkpoint = newest_season3(&season3_capture(), None).unwrap().unwrap();
        assert_eq!(checkpoint, Checkpoint { sequence: 897, clock: 52105 });
        assert_eq!(newest_season3(&season3_capture(), Some(checkpoint)).unwrap(), None);
        let event = Message::parse(&ack(season3(), LOCAL_PLAYER, checkpoint, 0, None, &ids())).unwrap();
        assert_eq!(event.opcode, 36);
        assert_eq!(event.body, [1, 0x82, 0x0e, 0x92, 0xae, 0x06, 0, 0, 0]);
    }

    #[test]
    fn season3_rejects_malformed_batches_and_actions() {
        let body = season3_capture();
        for length in 0..body.len() {
            assert!(newest_season3(&body[..length], None).is_err());
        }
        let mut trailing = body.clone();
        trailing.push(0);
        assert!(newest_season3(&trailing, None).is_err());
        let mut actions = body;
        let index = actions.len() - 2;
        actions[index] = 1;
        assert!(newest_season3(&actions, None).is_err());
    }

    #[test]
    fn season3_batches_acknowledge_the_newest_record_without_regressing() {
        // Base time 100, two empty-flag records: absolute frame 10, then compressed frame 11.
        let checkpoint = newest_season3(&[200, 1, 2, 0, 21, 0, 2, 0, 0, 22, 0, 4, 0], None).unwrap();
        assert_eq!(checkpoint, Some(Checkpoint { sequence: 11, clock: 102 }));
        assert_eq!(newest_season3(&[200, 1, 1, 0, 19, 0, 0, 0], checkpoint).unwrap(), None);
    }

    #[test]
    fn season3_compressed_sequences_use_the_native_wrap_window() {
        assert_eq!(season3_sequence(2, Some(4095)).unwrap(), 4097);
        assert_eq!(season3_sequence(8190, Some(4097)).unwrap(), 4095);
        assert!(season3_sequence(4094, Some(0)).is_err());
        assert!(season3_sequence(2, None).is_err());
    }
    #[test]
    fn season3_captured_actions_decode_with_the_implicit_actor() {
        let raw = Message::parse(&fixture!("season3-locomotion-input")).unwrap();
        let batch = decode(season3(), &raw.body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(batch.actions.len(), 1);
        assert_eq!(batch.actions[0].agent, LOCAL_PLAYER);
        let raw = Message::parse(&fixture!("season3-faction-input")).unwrap();
        let batch = decode(season3(), &raw.body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(batch.faction_requests.len(), 3);
        assert!(batch.faction_requests.iter().any(|request| request.selected_character().is_some()));
        for length in 0..raw.body.len() {
            assert!(decode(season3(), &raw.body[..length], LOCAL_PLAYER, None).is_err(), "length {length}");
        }
    }

    #[test]
    fn season3_captured_shot_has_a_clip_transaction_and_compressed_hit() {
        let raw = Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap();
        let batch = decode(season3(), &raw.body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(batch.weapon_actions.len(), 1);
        let shot = &batch.weapon_actions[0];
        assert_eq!(shot.item_type, Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap());
        assert_eq!((shot.clip_ammo, shot.projectiles), (29, 1));
        assert_eq!(shot.ammo_operations.as_ref().unwrap()[0].kind, 5);
        for length in 0..raw.body.len() {
            assert!(decode(season3(), &raw.body[..length], LOCAL_PLAYER, None).is_err());
        }
    }

}

/// Debug aids that decode what clients sent, from a session's log: `BATTLECAT_SCAN_LOG=<gameserver.ndjson>`, and
/// `BATTLECAT_SCAN_CONN=<conn>` for those that follow one client. Run with `--ignored --nocapture`.
#[cfg(test)]
mod log_scan {
    use super::*;
    use crate::build::season3;
    use crate::game::collision::{self, Query};
    use crate::game::skills::{ObjectRequest, StartRequest};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;
    use serde_json::Value;

    fn events(delimiter: u16) -> impl Iterator<Item = (Value, Message)> {
        let log = std::env::var("BATTLECAT_SCAN_LOG").expect("BATTLECAT_SCAN_LOG");
        let events: Vec<_> = std::fs::read_to_string(log).unwrap().lines().filter_map(|line| {
            let value: Value = serde_json::from_str(line).ok()?;
            if value["event"] != "client-event" || value["delimiter"] != delimiter { return None; }
            let frame = crate::wire::hex::decode(value["hex"].as_str().unwrap()).unwrap();
            Some((value, Message::parse(&frame).ok()?))
        }).collect();
        events.into_iter()
    }

    /// The input batches of the followed client, with the time each arrived.
    fn batches() -> impl Iterator<Item = (Value, Batch)> {
        let conn: u64 = std::env::var("BATTLECAT_SCAN_CONN").expect("BATTLECAT_SCAN_CONN").parse().unwrap();
        let mut latest = None;
        events(2).filter(move |(value, _)| value["conn"] == conn).filter_map(move |(value, message)| {
            let utc = value["utc"].clone();
            match decode(season3(), &message.body, LOCAL_PLAYER, latest) {
                Ok(batch) => {
                    latest = batch.newest(latest).or(latest);
                    Some((utc, batch))
                }
                Err(error) => { eprintln!("{utc} undecoded: {error:#}"); None }
            }
        })
    }

    #[test]
    #[ignore = "reads a session log"]
    fn print_logged_throws() {
        for (utc, batch) in batches() {
            for throw in &batch.throws {
                eprintln!("{utc} {:?} objects {:?} item {:?} counter {} started {} input {} fuse {}", throw.end, throw.object_ids, throw.item, throw.counter, throw.started_at, throw.input_clock, throw.fuse_ms);
                eprintln!("FIELDS {:?}", throw.echo);
            }
            for dash in &batch.dashes { eprintln!("{utc} DASH {dash:?}"); }
        }
    }

    #[test]
    #[ignore = "reads a session log"]
    fn print_logged_mantles() {
        for (utc, batch) in batches() {
            for action in batch.navigation_actions.iter().filter(|action| action.kind == 14) { eprintln!("{utc} NAV echo={:?}", action.echo); }
        }
    }

    /// Each hit whose segment the collision of `BATTLECAT_SCAN_MAP=<map key>` blocks for shots or sight, and where.
    #[test]
    #[ignore = "reads a session log"]
    fn print_logged_shot_blocks() {
        let key = std::env::var("BATTLECAT_SCAN_MAP").expect("BATTLECAT_SCAN_MAP");
        let _ = collision::load(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"));
        let map = season3().matchmaking.maps.iter().find(|map| map.key == key).unwrap();
        let collision = collision::for_map(season3(), map, 0).unwrap();
        let (mut hits, mut blocked) = (0, 0);
        for (utc, batch) in batches() {
            for (origin, impact) in batch.weapon_actions.iter().flat_map(|action| &action.rays)
                .filter_map(|ray| Some((ray.origin?, &ray.hits))).flat_map(|(origin, hits)| hits.iter().map(move |hit| (origin, hit.impact))) {
                hits += 1;
                let range = (0..3).map(|axis| (impact[axis] - origin[axis]).powi(2)).sum::<f32>().sqrt();
                let along = |t: f32| -> [f32; 3] { std::array::from_fn(|axis| origin[axis] + (impact[axis] - origin[axis]) * t) };
                // The server's own clearances at both ends (`instance::shot_violation`).
                let (from, to) = (along(0.1 / range), along((range - 0.3) / range));
                let [shot, sight] = [Query::Shot, Query::Sight].map(|query| collision.blocked_beyond_panes(from, to, query)
                    .then(|| collision.impact(from, to, query)));
                if shot.is_some() || sight.is_some() {
                    blocked += 1;
                    eprintln!("{utc} origin {origin:?} impact {impact:?} range {range:.1} shot {:?} sight {:?}", shot.flatten(), sight.flatten());
                }
            }
        }
        eprintln!("{blocked} of {hits} reported hits blocked");
    }

    #[test]
    #[ignore = "reads a session log"]
    fn print_logged_object_requests() {
        for (value, message) in events(season3().events.skill_object_request) {
            let actor = ObjectRequest::actor(season3(), &message.body).unwrap();
            eprintln!("{} {:?}", value["utc"], ObjectRequest::parse(season3(), &message.body, actor));
        }
    }

    #[test]
    #[ignore = "reads a session log"]
    fn print_logged_skill_starts() {
        for (value, message) in events(season3().events.skill_start) {
            match StartRequest::parse(&message.body, LOCAL_PLAYER) {
                Ok(request) => {
                    eprintln!("{} conn={} script={} flags={}", value["utc"], value["conn"], request.scripts[0].to_guid(), request.flags);
                    for argument in &request.arguments { eprintln!("   {}: {}", argument.type_name, argument.text); }
                }
                Err(error) => eprintln!("{} {error:#}", value["utc"]),
            }
        }
    }
}
