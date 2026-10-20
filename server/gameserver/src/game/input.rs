//! Client input batches and the server's acknowledgement of the newest input record.
//! Decoding is pure: callers apply a batch only after it decoded completely.

use anyhow::{Context, bail, ensure};

use crate::build::{Build, Codec};
use crate::wire::{Id, IdTable, Reader, Writer};

use super::actions::{BasicAction, EquipRequest, FactionRequest, ImpactRequest, NavigationAction, ThrowRequest, WeaponAction, WeaponStateAction};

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
    pub baseline: u64,
    pub actions: Vec<BasicAction>,
    pub faction_requests: Vec<FactionRequest>,
    pub weapon_actions: Vec<WeaponAction>,
    pub weapon_states: Vec<WeaponStateAction>,
    pub navigation_actions: Vec<NavigationAction>,
    pub equip_requests: Vec<EquipRequest>,
    pub throws: Vec<ThrowRequest>,
    pub impacts: Vec<ImpactRequest>,
}

impl Batch {
    /// The first record with the highest sequence newer than `latest`, as a checkpoint.
    pub fn newest(&self, latest: Option<Checkpoint>) -> Option<Checkpoint> {
        let newer = self.records.iter().filter(|record| latest.is_none_or(|latest| record.sequence > latest.sequence));
        let record = newer.reduce(|best, record| if record.sequence > best.sequence { record } else { best })?;
        // The clock keeps all 64 bits: the acknowledgement writes it as signed64 ZigZag.
        Some(Checkpoint { sequence: record.sequence, clock: self.baseline.wrapping_add_signed(record.offset.into()) as i64 })
    }
}

/// Decodes a client input batch. `latest` resolves compressed S3 sequences.
pub fn decode(build: &Build, body: &[u8], player: Id, latest: Option<Checkpoint>) -> anyhow::Result<Batch> {
    match build.codec {
        Codec::Season2 => decode_season2(build, body, player),
        Codec::Season3 => decode_season3(build, body, player, latest),
    }
}

/// Dispatches one input action by its index in the build's action registry.
fn read_action(build: &Build, r: &mut Reader, index: u16, player: Id, clock: i64, batch: &mut Batch) -> anyhow::Result<()> {
    let (actions, codec) = (&build.actions, build.codec);
    match index {
        _ if index == actions.navigation => batch.navigation_actions.push(NavigationAction::read(r, player, codec)?),
        _ if index == actions.basic => batch.actions.push(BasicAction::read(r, player, codec)?),
        _ if index == actions.equip => batch.equip_requests.push(EquipRequest::read(r, player, codec)?),
        _ if index == actions.weapon => batch.weapon_actions.push(WeaponAction::read(r, player, codec)?),
        _ if index == actions.throw => batch.throws.push(ThrowRequest::read(r, player, clock, codec)?),
        _ if index == actions.impact => batch.impacts.push(ImpactRequest::read(r, player, codec)?),
        _ if index == actions.faction => batch.faction_requests.push(FactionRequest::read(r, player, build)?),
        _ if Some(index) == actions.weapon_state => batch.weapon_states.push(WeaponStateAction::read(r, player)?),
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
            r.bytes(2)?;
            r.i16()?;
            r.finite_vec3()?;
        }
        if flags != 0 {
            let alternate_position = r.boolean()?;
            if alternate_position || flags & 4 != 0 {
                r.finite_vec3()?;
            }
            if flags & 128 != 0 {
                r.int()?;
            }
            if flags & 8 != 0 {
                r.byte()?;
            }
            if flags & 32 != 0 {
                r.byte()?;
            }
            if flags & 64 != 0 {
                for _ in 0..r.byte()? {
                    // Throw clocks are relative until the baseline after the records is known.
                    let index = u16::try_from(r.varint()?).context("input action registry index")?;
                    read_action(build, &mut r, index, player, i64::from(offset), &mut batch)?;
                }
            }
        }
        r.byte()?; // Record tag.
        batch.records.push(Record { sequence, offset });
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
        ensure!(r.varint()? <= sequence as u64, "input sequence delta exceeds sequence");
        let clock = base.checked_add(i64::from(r.int()?)).context("input clock overflow")?;
        ensure!(clock >= 0, "negative input clock");
        if flags & 1 != 0 {
            for _ in 0..4 {
                r.i16()?;
            }
        }
        if flags & 2 != 0 {
            r.bytes(2)?;
            r.i16()?;
            r.u16()?;
        }
        for flag in [4, 16] {
            if flags & flag != 0 {
                r.finite_vec3()?;
            }
        }
        if flags & 128 != 0 {
            r.int()?;
        }
        if flags & 8 != 0 {
            r.byte()?;
        }
        if flags & 32 != 0 {
            r.byte()?;
        }
        if flags & 64 != 0 {
            for _ in 0..r.byte()? {
                let index = r.u16()?;
                read_action(build, &mut r, index, player, clock, &mut batch)?;
            }
        }
        r.byte()?; // Record tag.
        if newest.is_none_or(|newest| sequence > newest.sequence && clock >= newest.clock) {
            newest = Some(Checkpoint { sequence, clock });
            batch.records.push(Record { sequence, offset: i32::try_from(clock - base)? });
        }
    }
    r.finish()?;
    Ok(batch)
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

/// Input acknowledgement. S2 also carries the server clock as a signed32 difference from the
/// input clock, which the client samples separately.
pub fn ack(build: &Build, player: Id, checkpoint: Checkpoint, server_clock: u64, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(player);
    w.int(checkpoint.sequence);
    w.i64(checkpoint.clock);
    w.byte(0); // Frame delta.
    let flags = match build.codec {
        Codec::Season2 => {
            w.int(server_clock.wrapping_sub(checkpoint.clock as u64) as i32);
            6
        }
        Codec::Season3 => {
            w.int(0);
            5
        }
    };
    for _ in 0..flags {
        w.boolean(false);
    }
    w.into_message(build.events.input_ack)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;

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
        let ack = Message::parse(&ack(season2(), LOCAL_PLAYER, batch.newest(None).unwrap(), 0, &ids())).unwrap();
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
    fn season2_ack_matches_the_native_encoder() {
        // Distinct-clock fixture: frame 10, input clock 1988, server clock 2100.
        let mut table = IdTable::default();
        table.add(&[Id::NULL, Id { low: 42, high: 0 }, LOCAL_PLAYER]);
        let event = Message::parse(&ack(season2(), LOCAL_PLAYER, Checkpoint { sequence: 10, clock: 1988 }, 2100, &table)).unwrap();
        assert_eq!(event.opcode, 33);
        assert_eq!(event.body, fixture!("season2-distinct-clock-checkpoint"));
        let event = Message::parse(&ack(season2(), LOCAL_PLAYER, Checkpoint { sequence: 1, clock: 199 }, 199, &table)).unwrap();
        assert_eq!(event.body, fixture!("season2-checkpoint"));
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
        let event = Message::parse(&ack(season3(), LOCAL_PLAYER, checkpoint, 0, &ids())).unwrap();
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
        assert!(batch.faction_requests.iter().any(|request| request.confirmed_character().is_some()));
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
