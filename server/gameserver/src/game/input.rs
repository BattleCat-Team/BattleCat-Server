//! Client input batches and the server's acknowledgement of the newest input record.
//! Decoding is pure: callers apply a batch only after it decoded completely.

use anyhow::{Context, bail, ensure};

use crate::build::{Build, Season};
use crate::wire::{Id, IdTable, Reader, Writer};

use super::actions::{BasicAction, FactionRequest};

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
pub struct Season2Batch {
    pub records: Vec<Record>,
    pub baseline: u64,
    pub actions: Vec<BasicAction>,
    pub faction_requests: Vec<FactionRequest>,
}

impl Season2Batch {
    /// The first record with the highest sequence newer than `latest`, as a checkpoint.
    pub fn newest(&self, latest: Option<Checkpoint>) -> Option<Checkpoint> {
        let newer = self.records.iter().filter(|record| latest.is_none_or(|latest| record.sequence > latest.sequence));
        let record = newer.reduce(|best, record| if record.sequence > best.sequence { record } else { best })?;
        // The clock keeps all 64 bits: event 33 writes it as signed64 ZigZag.
        Some(Checkpoint { sequence: record.sequence, clock: self.baseline.wrapping_add_signed(record.offset.into()) as i64 })
    }
}

/// Season 2 batch (event 2, serializer 1a6a810): a native nested header, the record count,
/// the records, then the input baseline. Booleans share one byte sequence across the
/// whole batch, including the actions inside records.
pub fn decode_season2(body: &[u8], player: Id) -> anyhow::Result<Season2Batch> {
    let mut r = Reader::new(body);
    r.uint()?; // Native nested header, not a base clock.
    let count = r.byte()?;
    ensure!(count != 0, "empty input batch");
    let mut batch = Season2Batch::default();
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
                    match r.varint()? {
                        1 => batch.actions.push(BasicAction::read(&mut r, player)?),
                        17 => batch.faction_requests.push(FactionRequest::read(&mut r, player)?),
                        index => bail!("unsupported S2 input action registry entry {index}"),
                    }
                }
            }
        }
        r.byte()?; // Record tag.
        batch.records.push(Record { sequence, offset });
    }
    batch.baseline = r.i64()? as u64;
    r.finish()?;
    Ok(batch)
}

/// Season 3 batch (serializers 1a72c60, 2433480, 22461c0): a base clock, the record count
/// and the records. Sequences may be compressed relative to the newest accepted record,
/// so decoding needs the current checkpoint. Returns the new checkpoint, if any record
/// advanced it. Input actions are not supported yet.
pub fn decode_season3(body: &[u8], latest: Option<Checkpoint>) -> anyhow::Result<Option<Checkpoint>> {
    let mut r = Reader::new(body);
    let base = r.i64()?;
    let count = r.byte()?;
    ensure!(count != 0, "empty input batch");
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
            // Action bodies have their own registry and cannot be skipped as opaque bytes.
            ensure!(r.byte()? == 0, "practice input actions are not implemented");
        }
        r.byte()?; // Record tag.
        if newest.is_none_or(|newest| sequence > newest.sequence && clock >= newest.clock) {
            newest = Some(Checkpoint { sequence, clock });
        }
    }
    r.finish()?;
    Ok(newest.filter(|_| newest != latest))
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

/// Input acknowledgement. S2 event 33 (1a78b00) also carries the server clock as a signed32
/// difference from the input clock (1a78b00 +32), which the client samples separately.
pub fn ack(build: &Build, player: Id, checkpoint: Checkpoint, server_clock: u64, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(player);
    w.int(checkpoint.sequence);
    w.i64(checkpoint.clock);
    w.byte(0); // Frame delta.
    let flags = match build.season {
        Season::Season2 => {
            w.int(server_clock.wrapping_sub(checkpoint.clock as u64) as i32);
            6
        }
        Season::Season3 => {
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
    use crate::build::{SEASON_2, SEASON_3};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;

    fn ids() -> IdTable {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids
    }

    fn season3_capture() -> Vec<u8> {
        let frame = crate::wire::hex::decode(
            "60020001ff830e0092ae0600000000000000e80700000000bb012cbe94f61c3e00000000000000000000000000007f0008").unwrap();
        Message::parse(&frame).unwrap().body
    }

    #[test]
    fn season2_live_full_flags_match_the_native_decoder() {
        let frame = crate::wire::hex::decode(
            "5a020001ef00000a0000000000000000000000206e6f40f83f7f3f00000000006131e6bd0535013e00007f008000").unwrap();
        let batch = decode_season2(&Message::parse(&frame).unwrap().body, LOCAL_PLAYER).unwrap();
        assert_eq!(batch.newest(None), Some(Checkpoint { sequence: 0, clock: 5 }));
    }

    #[test]
    fn season2_capture_uses_native_frame_offsets_and_the_shared_bool() {
        // The original S2 decoder yields frames 0/1, time offsets 100/199 and baseline 0.
        let body = Message::parse(&fixture!("season2-practice-input")).unwrap().body;
        let batch = decode_season2(&body, LOCAL_PLAYER).unwrap();
        assert_eq!(batch.records, [Record { sequence: 0, offset: 100 }, Record { sequence: 1, offset: 199 }]);
        assert_eq!(batch.baseline, 0);
        assert!(decode_season3(&body, None).is_err());
    }

    #[test]
    fn season2_clock_reconstruction_preserves_signed_bits() {
        let batch = decode_season2(&[0, 1, 0, 0, 0, 23, 0, 0], LOCAL_PLAYER).unwrap();
        assert_eq!(batch.newest(None), Some(Checkpoint { sequence: 0, clock: -12 }));
        let ack = Message::parse(&ack(&SEASON_2, LOCAL_PLAYER, batch.newest(None).unwrap(), 0, &ids())).unwrap();
        let mut r = Reader::new(&ack.body);
        assert_eq!((r.varint().unwrap(), r.int().unwrap(), r.i64().unwrap()), (1, 0, -12));
    }

    #[test]
    fn season2_newest_record_is_the_first_with_the_highest_newer_sequence() {
        let batch = Season2Batch {
            records: vec![Record { sequence: 4, offset: 1 }, Record { sequence: 9, offset: 2 },
                          Record { sequence: 9, offset: 3 }, Record { sequence: 2, offset: 4 }],
            baseline: 1000,
            ..Season2Batch::default()
        };
        assert_eq!(batch.newest(None), Some(Checkpoint { sequence: 9, clock: 1002 }));
        assert_eq!(batch.newest(Some(Checkpoint { sequence: 9, clock: 0 })), None);
    }

    #[test]
    fn season2_ack_matches_the_native_encoder() {
        // Distinct-clock fixture: frame 10, input clock 1988, server clock 2100.
        let mut table = IdTable::default();
        table.add(&[Id::NULL, Id { low: 42, high: 0 }, LOCAL_PLAYER]);
        let event = Message::parse(&ack(&SEASON_2, LOCAL_PLAYER, Checkpoint { sequence: 10, clock: 1988 }, 2100, &table)).unwrap();
        assert_eq!(event.opcode, 33);
        assert_eq!(event.body, fixture!("season2-distinct-clock-checkpoint"));
        let event = Message::parse(&ack(&SEASON_2, LOCAL_PLAYER, Checkpoint { sequence: 1, clock: 199 }, 199, &table)).unwrap();
        assert_eq!(event.body, fixture!("season2-checkpoint"));
    }

    #[test]
    fn season2_rejects_truncation_trailing_bytes_and_unknown_actions() {
        let body = Message::parse(&fixture!("season2-practice-input")).unwrap().body;
        for length in 0..body.len() {
            assert!(decode_season2(&body[..length], LOCAL_PLAYER).is_err(), "{length}");
        }
        let mut trailing = body;
        trailing.push(0);
        assert!(decode_season2(&trailing, LOCAL_PLAYER).is_err());
        assert!(decode_season2(&[0, 1, 64, 0, 0, 2, 0, 1, 0, 0], LOCAL_PLAYER).is_err());
    }

    #[test]
    fn season3_capture_produces_the_live_verified_checkpoint() {
        let checkpoint = decode_season3(&season3_capture(), None).unwrap().unwrap();
        assert_eq!(checkpoint, Checkpoint { sequence: 897, clock: 52105 });
        assert_eq!(decode_season3(&season3_capture(), Some(checkpoint)).unwrap(), None);
        let event = Message::parse(&ack(&SEASON_3, LOCAL_PLAYER, checkpoint, 0, &ids())).unwrap();
        assert_eq!(event.opcode, 36);
        assert_eq!(event.body, [1, 0x82, 0x0e, 0x92, 0xae, 0x06, 0, 0, 0]);
    }

    #[test]
    fn season3_rejects_malformed_batches_and_actions() {
        let body = season3_capture();
        for length in 0..body.len() {
            assert!(decode_season3(&body[..length], None).is_err());
        }
        let mut trailing = body.clone();
        trailing.push(0);
        assert!(decode_season3(&trailing, None).is_err());
        let mut actions = body;
        let index = actions.len() - 2;
        actions[index] = 1;
        assert!(decode_season3(&actions, None).is_err());
    }

    #[test]
    fn season3_batches_acknowledge_the_newest_record_without_regressing() {
        // Base time 100, two empty-flag records: absolute frame 10, then compressed frame 11.
        let checkpoint = decode_season3(&[200, 1, 2, 0, 21, 0, 2, 0, 0, 22, 0, 4, 0], None).unwrap();
        assert_eq!(checkpoint, Some(Checkpoint { sequence: 11, clock: 102 }));
        assert_eq!(decode_season3(&[200, 1, 1, 0, 19, 0, 0, 0], checkpoint).unwrap(), None);
    }

    #[test]
    fn season3_compressed_sequences_use_the_native_wrap_window() {
        assert_eq!(season3_sequence(2, Some(4095)).unwrap(), 4097);
        assert_eq!(season3_sequence(8190, Some(4097)).unwrap(), 4095);
        assert!(season3_sequence(4094, Some(0)).is_err());
        assert!(season3_sequence(2, None).is_err());
    }
}
