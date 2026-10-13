use anyhow::{Context, ensure};

use crate::build::Build;
use crate::protocol::{self, Reader};
use crate::serializer::{Id, IdTable, Writer};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputClock {
    latest: Option<(i32, i64)>,
    entered_world: bool,
    started: bool,
    selected_loadout: Option<Id>,
    latest_action: Option<u32>,
    selected_character: Option<Id>,
    selected_character_sequence: Option<u32>,
}

impl InputClock {
    pub fn selected_character(&self) -> Option<Id> { self.selected_character }

    pub fn enter_world(&mut self, build: &Build, player: Id, ids: &IdTable, server_clock: u64) -> Option<Vec<u8>> {
        if self.entered_world {
            return None;
        }
        // PlayerReady confirms the agent exists. Initialize it before enabling the world,
        // even when its first input batch contains an unsupported action.
        let mut reply = if build.app_build_id == "s02_65" {
            season2_initial_health(player, server_clock, ids)
        } else {
            beta_initial_health(player, server_clock as i64, ids)
        };
        reply.extend(crate::world_layers::practice(build, ids));
        reply.extend(crate::events::enter_world(build));
        reply.extend(crate::match_info::faction_selection(build));
        self.entered_world = true;
        Some(reply)
    }

    pub fn select_loadout(&mut self, build: &Build, loadout: Id, ids: &IdTable) -> Option<Vec<u8>> {
        if !self.entered_world {
            return None;
        }
        self.selected_loadout = Some(loadout);
        if self.started {
            return None;
        }
        self.started = true;
        // The loaded PvP manager must exist before MatchInfo. Sending ShootingRange
        // during PlayerReady also auto-equips the current loadout, which skips the
        // visible faction menu when treated as confirmation. Preserve the verified
        // selection flow, then apply the Practice mode before enabling gameplay.
        let mut reply = crate::match_info::practice(build, ids);
        reply.extend(crate::match_info::in_game(build));
        if let Some(spawn) = initial_spawn(build, ids) {
            reply.extend(spawn);
        }
        Some(reply)
    }

    pub fn checkpoint(&mut self, build: &Build, body: &[u8], player: Id, ids: &IdTable, server_clock: u64) -> anyhow::Result<Option<Vec<u8>>> {
        if build.app_build_id == "s02_65" {
            self.season2_checkpoint(body, player, ids, server_clock)
        } else {
            self.beta_checkpoint(body, player, ids)
        }
    }

    // S2: 16898a0 writes signed32 frame/time; 222e180 makes time relative to event88.
    fn season2_checkpoint(&mut self, body: &[u8], player: Id, ids: &IdTable, server_clock: u64) -> anyhow::Result<Option<Vec<u8>>> {
        let mut r = Reader::new(body);
        u32::try_from(r.varint()?)?; // Native nested header, not the S3 base clock.
        let count = r.bytes(1)?[0];
        ensure!(count != 0, "empty input batch");
        let mut candidate = self.latest;
        let mut actions = Vec::new();
        let mut character = self.selected_character;
        let mut character_sequence = self.selected_character_sequence;
        let (mut bool_byte, mut bool_bit) = (0u8, 8u8);
        for _ in 0..count {
            let flags = r.bytes(1)?[0];
            let sequence = i32::try_from(signed(r.varint()?))?;
            ensure!(sequence >= 0, "negative input sequence");
            ensure!(r.varint()? <= sequence as u64, "input sequence delta exceeds sequence");
            let offset = i32::try_from(signed(r.varint()?))?;
            if flags & 1 != 0 {
                for _ in 0..4 {
                    i16::try_from(signed(r.varint()?))?;
                }
            }
            if flags & 2 != 0 {
                r.bytes(2)?;
                i16::try_from(signed(r.varint()?))?;
                finite_position(&mut r)?;
            }
            if flags != 0 {
                if bool_bit == 8 {
                    bool_byte = r.bytes(1)?[0];
                    bool_bit = 0;
                }
                let alternate_position = bool_byte & (1 << bool_bit) != 0;
                bool_bit += 1;
                if alternate_position || flags & 4 != 0 {
                    finite_position(&mut r)?;
                }
                if flags & 128 != 0 {
                    i32::try_from(signed(r.varint()?))?;
                }
                if flags & 8 != 0 {
                    r.bytes(1)?;
                }
                if flags & 32 != 0 {
                    r.bytes(1)?;
                }
                if flags & 64 != 0 {
                    let count = r.bytes(1)?[0];
                    for _ in 0..count {
                        match r.varint()? {
                            1 => actions.push(BasicAction::read(&mut r, player)?),
                            17 => {
                                let request = FactionRequest::read(&mut r, player, &mut bool_byte, &mut bool_bit)?;
                                // Native enum 73d50: confirmed character changes, as distinct
                                // from preferred-character updates and outfit/ability requests.
                                if matches!(request.kind, 4 | 5) && request.character != Id::NULL
                                    && character_sequence.is_none_or(|previous| request.sequence > previous) {
                                    character = Some(request.character);
                                    character_sequence = Some(request.sequence);
                                }
                            }
                            index => anyhow::bail!("unsupported S2 input action registry entry {index}"),
                        }
                    }
                }
            }
            r.bytes(1)?;
            if candidate.is_none_or(|(previous, _)| sequence > previous) {
                candidate = Some((sequence, i64::from(offset)));
            }
        }
        let baseline = signed(r.varint()?) as u64;
        r.finish()?;
        self.selected_character = character;
        self.selected_character_sequence = character_sequence;
        let new_input = candidate.map(|(sequence, _)| sequence) != self.latest.map(|(sequence, _)| sequence);
        let mut next_action = self.latest_action;
        let mut action_replies = Vec::new();
        if self.started {
            for action in actions {
                if next_action.is_none_or(|previous| action.sequence > previous) {
                    action_replies.extend(action.message(ids));
                    next_action = Some(action.sequence);
                }
            }
        }
        if !new_input {
            self.latest_action = next_action;
            return Ok((!action_replies.is_empty()).then_some(action_replies));
        }
        let (sequence, offset) = candidate.context("no input clock")?;
        // Native 222e180 subtracts this u64 baseline; event33 preserves all 64 clock bits using signed64 ZigZag.
        let clock = baseline.wrapping_add_signed(offset);
        let mut w = Writer::with_ids(ids);
        w.id(player);
        w.int(sequence);
        w.i64(clock as i64);
        w.byte(0);
        // 1a78b00 stores server time as a signed32 difference from the acknowledged input time.
        w.int(server_clock.wrapping_sub(clock) as i32);
        for _ in 0..6 {
            w.boolean(false);
        }
        let mut reply = protocol::message(33, &w.into_bytes());
        reply.extend(action_replies);
        self.latest_action = next_action;
        self.latest = Some((sequence, clock as i64));
        Ok(Some(reply))
    }

    // Beta serializers: 1a72c60, 2433480, 22461c0; movement checkpoint: 217cf80.
    pub fn beta_checkpoint(&mut self, body: &[u8], player: Id, ids: &IdTable) -> anyhow::Result<Option<Vec<u8>>> {
        let mut r = Reader::new(body);
        let base = signed(r.varint()?);
        let count = r.bytes(1)?[0];
        ensure!(count != 0, "empty input batch");
        let mut candidate = self.latest;
        for _ in 0..count {
            let flags = r.bytes(1)?[0];
            let encoded = u32::try_from(r.varint()?)?;
            let sequence = sequence(encoded, candidate.map(|v| v.0))?;
            ensure!(r.varint()? <= sequence as u64, "input sequence delta exceeds sequence");
            let delta = i32::try_from(signed(r.varint()?))?;
            let clock = base.checked_add(i64::from(delta)).context("input clock overflow")?;
            ensure!(clock >= 0, "negative input clock");
            if flags & 1 != 0 {
                for _ in 0..4 {
                    i16::try_from(signed(r.varint()?))?;
                }
            }
            if flags & 2 != 0 {
                r.bytes(2)?;
                i16::try_from(signed(r.varint()?))?;
                u16::try_from(r.varint()?)?;
            }
            for flag in [4, 16] {
                if flags & flag != 0 {
                    for _ in 0..3 {
                        ensure!(r.f32()?.is_finite(), "non-finite input position");
                    }
                }
            }
            if flags & 128 != 0 {
                i32::try_from(signed(r.varint()?))?;
            }
            if flags & 8 != 0 {
                r.bytes(1)?;
            }
            if flags & 32 != 0 {
                r.bytes(1)?;
            }
            if flags & 64 != 0 {
                // Action bodies have their own registry and cannot be skipped as opaque bytes.
                ensure!(r.bytes(1)?[0] == 0, "practice input actions are not implemented");
            }
            r.bytes(1)?;
            if candidate.is_none_or(|(previous, time)| sequence > previous && clock >= time) {
                candidate = Some((sequence, clock));
            }
        }
        r.finish()?;
        if candidate == self.latest {
            return Ok(None);
        }
        let (sequence, clock) = candidate.context("no input clock")?;
        let mut w = Writer::with_ids(ids);
        w.id(player);
        w.int(sequence);
        w.i64(clock);
        w.byte(0);
        w.int(0);
        for _ in 0..5 {
            w.boolean(false);
        }
        let reply = protocol::message(36, &w.into_bytes());
        self.latest = candidate;
        Ok(Some(reply))
    }
}

fn finite_position(r: &mut Reader<'_>) -> anyhow::Result<()> {
    for _ in 0..3 {
        ensure!(r.f32()?.is_finite(), "non-finite input position");
    }
    Ok(())
}

fn season2_initial_health(player: Id, clock: u64, ids: &IdTable) -> Vec<u8> {
    // Native event14: 1a66980 -> 177b3e0 -> 177aef0/16b13b0; clock uses signed64 ZigZag.
    let mut w = Writer::with_ids(ids);
    w.id(player);
    w.byte(2);
    w.u64(16);
    w.i64(clock as i64);
    w.int(100);
    w.int(0);
    protocol::message(14, &w.into_bytes())
}

fn beta_initial_health(player: Id, clock: i64, ids: &IdTable) -> Vec<u8> {
    // Native event17: 232b820 -> 232b330 -> 226e320; only health mask0x10.
    let mut w = Writer::with_ids(ids);
    w.id(player);
    w.byte(2);
    w.u64(16);
    w.i64(clock);
    w.int(100);
    w.int(0);
    protocol::message(17, &w.into_bytes())
}

fn signed(encoded: u64) -> i64 {
    ((encoded >> 1) as i64) ^ -((encoded & 1) as i64)
}

fn sequence(encoded: u32, previous: Option<i32>) -> anyhow::Result<i32> {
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
    anyhow::bail!("compressed input sequence is outside the native window")
}

// S2 action registry 1: original body codec 1a6cd10, base 177ae60.
// Main event 205 (body wrapper 1a6cbd0) routes these actions back to the
// native agent controller through 2adf790. Accept only verified basic
// locomotion variants without weapon, damage or extra payload fields.
#[derive(Clone, Copy, Debug)]
struct BasicAction {
    agent: Id,
    clock: i64,
    sequence: u32,
    kind: i32,
}

impl BasicAction {
    fn read(r: &mut Reader<'_>, player: Id) -> anyhow::Result<Self> {
        let agent = Id { high: r.varint()?, low: r.varint()? };
        ensure!(agent == player, "input action belongs to a different player");
        let clock = signed(r.varint()?);
        let sequence = u32::try_from(r.varint()?)?;
        let kind = i32::try_from(signed(r.varint()?))?;
        ensure!(matches!(kind, 1 | 2 | 7 | 8 | 9 | 10 | 16 | 18 | 19 | 20 | 21),
                "unsupported S2 locomotion action {kind}");
        Ok(Self { agent, clock, sequence, kind })
    }

    fn message(&self, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.id(self.agent);
        w.i64(self.clock);
        w.uint(self.sequence);
        w.int(self.kind);
        protocol::message(205, &w.into_bytes())
    }
}

// S2 registry 17: FactionUpdateAction (160c1b0 / 168a100 / 16889b0).
// These are server requests. Main event 461 has no client handler and must not
// be echoed as an acknowledgement. Parse them so a selection request does not
// discard the movement checkpoint bundled in the same input frame.
#[derive(Debug)]
struct FactionRequest {
    sequence: u32,
    kind: i32,
    character: Id,
}

impl FactionRequest {
    fn read(r: &mut Reader<'_>, player: Id, byte: &mut u8, bit: &mut u8) -> anyhow::Result<Self> {
        ensure!(raw_id(r)? == player, "faction action belongs to a different player");
        r.varint()?; // Original base action clock; some captured requests leave it uninitialized.
        let sequence = u32::try_from(r.varint()?)?; // Base action sequence.
        ensure!(raw_id(r)? == player, "faction request targets a different player"); // +328
        let kind = read_int(r)?; // +408
        ensure!((0..13).contains(&kind), "unsupported S2 faction request {kind}");
        let character = raw_id(r)?; // +344; character change requests 4/5/8.
        raw_id(r)?; // +360
        let faction = read_int(r)?; // +412: native 18-value faction enum.
        ensure!((0..=18).contains(&faction), "invalid S2 faction enum");
        read_bool(r, byte, bit)?; // +436
        raw_id(r)?; // +416
        raw_id(r)?; // +376
        raw_id(r)?; // +392
        read_int(r)?; // +432
        read_selection_item(r, byte, bit)?; // +168
        read_selection_item(r, byte, bit)?; // +8
        read_bool(r, byte, bit)?; // +437
        Ok(Self { sequence, kind, character })
    }
}

fn raw_id(r: &mut Reader<'_>) -> anyhow::Result<Id> {
    Ok(Id { high: r.varint()?, low: r.varint()? })
}

fn read_int(r: &mut Reader<'_>) -> anyhow::Result<i32> {
    Ok(i32::try_from(signed(u32::try_from(r.varint()?)?.into()))?)
}

fn read_bool(r: &mut Reader<'_>, byte: &mut u8, bit: &mut u8) -> anyhow::Result<bool> {
    if *bit == 8 {
        *byte = r.bytes(1)?[0];
        *bit = 0;
    }
    let value = *byte & (1 << *bit) != 0;
    *bit += 1;
    Ok(value)
}

// Original item codecs 168da40 -> 168d9a0 / 18ba460 / 168db80.
// Empty modifier collections are verified in the captured selection packets;
// reject richer unverified variants instead of skipping their bytes.
fn read_selection_item(r: &mut Reader<'_>, byte: &mut u8, bit: &mut u8) -> anyhow::Result<()> {
    raw_id(r)?;
    raw_id(r)?;
    r.bytes(4)?; // Native fixed four-byte field 18ba460 +8.
    u32::try_from(r.varint()?)?;
    read_int(r)?;
    read_int(r)?;
    r.bytes(2)?;
    read_int(r)?;
    read_bool(r, byte, bit)?;
    read_bool(r, byte, bit)?;
    read_int(r)?;
    read_int(r)?;
    read_int(r)?;
    ensure!(r.varint()? == 0, "unsupported S2 selection item modifiers");
    let count = r.varint()?;
    ensure!(count <= 0x2000, "S2 selection item ID collection too large");
    for _ in 0..count { raw_id(r)?; }
    u32::try_from(r.varint()?)?;
    ensure!(r.varint()? == 0, "unsupported S2 selection item customization");
    Ok(())
}

// Original S2 navserver: Practice MultiStateID 1, stage 18, valid spawn
// 93D8B0CA618540C7000AA4FACCEC2AD4 in pilot4283034180106622852.
// The original MC_Bin getter and ExitAfterlife encoder/decoder confirm these
// coordinates and the packet below. S3 has not been checked against its assets.
fn initial_spawn(build: &Build, ids: &IdTable) -> Option<Vec<u8>> {
    (build.app_build_id == "s02_65").then(|| crate::events::ExitAfterlife {
        agent: crate::events::LocalPlayer::TRAINING.entity,
        position: [-750.47955, 25.002342, 290.38483],
        angle: 0.0,
        value: 0,
        kind: 0,
        other: Id::NULL,
        first: 0,
        second: 0,
    }.message(build, ids))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::LocalPlayer;

    fn ids() -> IdTable {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LocalPlayer::DEFAULT.entity]);
        ids.add(&crate::match_info::practice_ids());
        ids
    }

    fn messages(bytes: &[u8]) -> Vec<protocol::Message> {
        let mut reader = protocol::MessageReader::default();
        reader.push(bytes);
        let mut result = Vec::new();
        while let Some(raw) = reader.next_raw().unwrap() {
            result.push(protocol::parse_message(&raw).unwrap());
        }
        result
    }

    fn hex(text: &str) -> Vec<u8> {
        let text = text.trim();
        (0..text.len()).step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    fn captured_season2() -> Vec<u8> {
        protocol::parse_message(&hex(include_str!("../test/fixtures/season2-practice-input.hex"))).unwrap().body
    }

    #[test]
    fn season2_health_matches_native_encoder_and_decoder() {
        let mut table = IdTable::default();
        table.add(&[Id::NULL, Id { low: 42, high: 0 }, LocalPlayer::DEFAULT.entity]);
        let event = protocol::parse_message(&season2_initial_health(LocalPlayer::DEFAULT.entity, 52105, &table)).unwrap();
        assert_eq!(event.opcode, 14);
        assert_eq!(event.body, hex(include_str!("../test/fixtures/season2-initial-health.hex")));
    }

    #[test]
    fn season2_live_full_flags_match_the_native_decoder() {
        let wire = hex("5a020001ef00000a0000000000000000000000206e6f40f83f7f3f00000000006131e6bd0535013e00007f008000");
        let body = protocol::parse_message(&wire).unwrap().body;
        let mut clock = InputClock::default();
        let reply = clock.season2_checkpoint(&body, LocalPlayer::DEFAULT.entity, &ids(), 0).unwrap().unwrap();
        assert_eq!(protocol::parse_message(&reply).unwrap().opcode, 33);
        assert_eq!(clock.latest, Some((0, 5)));
    }

    #[test]
    fn season2_captured_batch_uses_native_frame_time_offset_and_shared_boolean() {
        // Original S2 decoder yields frames 0/1, time offsets 100/199 and baseline 0.
        let mut clock = InputClock::default();
        let body = captured_season2();
        let reply = clock.checkpoint(&crate::build::SEASON_2, &body, LocalPlayer::DEFAULT.entity, &ids(), 199).unwrap().unwrap();
        let event = protocol::parse_message(&reply).unwrap();
        assert_eq!(event.opcode, 33);
        assert_eq!(event.body, [1, 2, 142, 3, 0, 0, 0]);
        assert_eq!(clock.latest, Some((1, 199)));
        assert_eq!(clock.season2_checkpoint(&body, LocalPlayer::DEFAULT.entity, &ids(), 0).unwrap(), None);
        assert!(InputClock::default().beta_checkpoint(&body, LocalPlayer::DEFAULT.entity, &ids()).is_err());
    }

    #[test]
    fn season2_negative_offsets_and_time_corrections_keep_acknowledgements_advancing() {
        let mut clock = InputClock::default();
        // Native event2: frame 10, offset -12, trailing baseline 2000.
        let body = [0, 1, 0, 20, 0, 23, 0, 160, 31];
        let reply = clock.season2_checkpoint(&body, LocalPlayer::DEFAULT.entity, &ids(), 2100).unwrap().unwrap();
        assert_eq!(protocol::parse_message(&reply).unwrap().body, [1, 20, 136, 31, 0, 224, 1, 0]);
        assert_eq!(clock.latest, Some((10, 1988)));
        let corrected = [0, 1, 0, 22, 0, 9, 0, 208, 15];
        clock.season2_checkpoint(&corrected, LocalPlayer::DEFAULT.entity, &ids(), 2200).unwrap().unwrap();
        assert_eq!(clock.latest, Some((11, 995)));
        assert_eq!(clock.season2_checkpoint(&body, LocalPlayer::DEFAULT.entity, &ids(), 0).unwrap(), None);
        assert_eq!(clock.latest, Some((11, 995)));
    }

    #[test]
    fn season2_distinct_clocks_match_native_checkpoint_and_health() {
        // Original 1a78b00 encoder and decoder preserve input1988/server2100 separately.
        let mut table = IdTable::default();
        table.add(&[Id::NULL, Id { low: 42, high: 0 }, LocalPlayer::DEFAULT.entity]);
        table.add(&crate::match_info::practice_ids());
        let mut clock = InputClock::default();
        let ready = clock.enter_world(&crate::build::SEASON_2, LocalPlayer::DEFAULT.entity, &table, 2100).unwrap();
        let body = [0, 1, 0, 20, 0, 23, 0, 160, 31];
        let reply = clock.season2_checkpoint(&body, LocalPlayer::DEFAULT.entity, &table, 2100).unwrap().unwrap();
        let events = messages(&reply);
        assert_eq!(events.iter().map(|e| e.opcode).collect::<Vec<_>>(), [33]);
        assert_eq!(events[0].body, hex(include_str!("../test/fixtures/season2-distinct-clock-checkpoint.hex")));
        let ready_events = messages(&ready);
        let mut health = Reader::new(&ready_events[0].body);
        assert_eq!(health.varint().unwrap(), 2); // Player ID.
        assert_eq!(health.varint().unwrap(), 2); // Snapshot flag.
        assert_eq!(health.bytes(1).unwrap(), [16]); // Health field mask.
        assert_eq!(signed(health.varint().unwrap()), 2100); // Server snapshot time, not input time.
    }

    #[test]
    fn season2_clock_reconstruction_preserves_signed_native_bits() {
        let mut clock = InputClock::default();
        let body = [0, 1, 0, 0, 0, 23, 0, 0];
        let reply = clock.season2_checkpoint(&body, LocalPlayer::DEFAULT.entity, &ids(), 0).unwrap().unwrap();
        let event = protocol::parse_message(&reply).unwrap();
        let mut r = Reader::new(&event.body);
        assert_eq!(r.varint().unwrap(), 1);
        assert_eq!(r.varint().unwrap(), 0);
        assert_eq!(signed(r.varint().unwrap()), -12);
        assert_eq!(clock.latest, Some((0, -12)));
    }

    #[test]
    fn ready_initializes_health_before_entering_the_world_without_input() {
        for build in crate::build::BUILDS {
            let mut clock = InputClock::default();
            let reply = clock.enter_world(build, LocalPlayer::DEFAULT.entity, &ids(), 199).unwrap();
            let events = messages(&reply);
            let health = if build.app_build_id == "s02_65" { 14 } else { 17 };
            let mut expected = vec![health];
            if !build.practice_mutex_layers.is_empty() { expected.push(build.events.generic_command); }
            expected.extend([build.events.enter_world, build.events.game_mode_state]);
            assert_eq!(events.iter().map(|e| e.opcode).collect::<Vec<_>>(), expected);
            assert_eq!(events[0].body, [1, 2, 16, 142, 3, 200, 1, 0]);
            if !build.practice_mutex_layers.is_empty() {
                assert_eq!(events[1].body, protocol::parse_message(&crate::world_layers::practice(build, &ids())).unwrap().body);
            }
            assert_eq!(events.last().unwrap().body, [16, 128, 186, 183, 3, 0, 0, 0]);
            assert_eq!(clock.latest, None);
            assert!(clock.enter_world(build, LocalPlayer::DEFAULT.entity, &ids(), 200).is_none());
        }
    }

    #[test]
    fn selection_starts_only_a_ready_practice_once() {
        for build in crate::build::BUILDS {
            let mut clock = InputClock::default();
            let selected = Id { low: 42, high: 7 };
            assert!(clock.select_loadout(build, selected, &ids()).is_none());
            assert_eq!(clock.selected_loadout, None);
            clock.enter_world(build, LocalPlayer::DEFAULT.entity, &ids(), 199).unwrap();
            let reply = clock.select_loadout(build, selected, &ids()).unwrap();
            let events = messages(&reply);
            let mut expected = vec![build.events.match_info, build.events.game_mode_state];
            if build.app_build_id == "s02_65" { expected.push(build.events.exit_afterlife); }
            assert_eq!(events.iter().map(|e| e.opcode).collect::<Vec<_>>(), expected);
            assert_eq!(events[0].body, protocol::parse_message(&crate::match_info::practice(build, &ids())).unwrap().body);
            assert_eq!(events[1].body, [22, 128, 186, 183, 3, 0, 0, 0]);
            assert_eq!(clock.selected_loadout, Some(selected));
            assert!(clock.select_loadout(build, selected, &ids()).is_none());
        }
    }

    #[test]
    fn practice_spawn_matches_original_s2_codec_and_is_build_specific() {
        let mut table = IdTable::default();
        table.add(&[Id::NULL, Id { low: 42, high: 0 }, LocalPlayer::TRAINING.entity]);
        let message = initial_spawn(&crate::build::SEASON_2, &table).unwrap();
        let event = protocol::parse_message(&message).unwrap();
        assert_eq!(event.opcode, crate::build::SEASON_2.events.exit_afterlife);
        assert_eq!(crate::eventlog::hex(&event.body),
                   include_str!("../test/fixtures/season2-practice-spawn.hex").trim());
        for build in crate::build::BUILDS {
            if build.app_build_id != "s02_65" { assert!(initial_spawn(build, &table).is_none()); }
        }
    }

    #[test]
    fn native_basic_action_replies_are_deduplicated_across_input_streams() {
        let mut table = IdTable::default();
        table.add(&[Id::NULL, Id { low: 42, high: 0 }, LocalPlayer::TRAINING.entity]);
        let action = BasicAction { agent: LocalPlayer::TRAINING.entity, clock: 0, sequence: 163, kind: 9 };
        let packet = protocol::parse_message(&action.message(&table)).unwrap();
        assert_eq!(packet.opcode, 205);
        assert_eq!(crate::eventlog::hex(&packet.body),
                   include_str!("../test/fixtures/season2-landing-action.hex").trim());

        let mut body = Writer::default();
        body.uint(0);
        body.byte(1);
        body.byte(64);
        body.int(1);
        body.uint(0);
        body.int(199);
        body.boolean(false);
        body.byte(1);
        body.uint(1);
        body.raw_id(action.agent);
        body.i64(action.clock);
        body.uint(action.sequence);
        body.int(action.kind);
        body.byte(0);
        body.i64(0);
        let body = body.into_bytes();
        let mut clock = InputClock { entered_world: true, started: true, ..InputClock::default() };
        let reply = clock.season2_checkpoint(&body, action.agent, &table, 200).unwrap().unwrap();
        assert_eq!(messages(&reply).iter().map(|e| e.opcode).collect::<Vec<_>>(), [33, 205]);
        assert_eq!(clock.latest_action, Some(163));
        assert!(clock.season2_checkpoint(&body, action.agent, &table, 201).unwrap().is_none());
        for length in 0..body.len() {
            let mut clock = InputClock { entered_world: true, started: true, ..InputClock::default() };
            let before = clock;
            assert!(clock.season2_checkpoint(&body[..length], action.agent, &table, 200).is_err());
            assert_eq!(clock, before);
        }
    }

    #[test]
    fn captured_faction_requests_keep_input_clock_advancing_and_preserve_character() {
        // Checked with the unmodified native registry-17 decoder. Its booleans
        // share the input serializer byte across all three requests and both items.
        let character = Id { low: 8488504800590224999, high: 842423798969915 };
        let mut clock = InputClock { entered_world: true, started: true, ..InputClock::default() };
        for fixture in [include_str!("../test/fixtures/season2-faction-input-0.hex"),
                        include_str!("../test/fixtures/season2-faction-input-1.hex")] {
            let input = protocol::parse_message(&hex(fixture)).unwrap();
            let reply = clock.season2_checkpoint(&input.body, LocalPlayer::DEFAULT.entity, &ids(), 0).unwrap().unwrap();
            assert_eq!(messages(&reply).iter().map(|e| e.opcode).collect::<Vec<_>>(), [33]);
            assert_eq!(clock.selected_character, Some(character));
            assert!(clock.season2_checkpoint(&input.body, LocalPlayer::DEFAULT.entity, &ids(), 0).unwrap().is_none());
            for length in 0..input.body.len() {
                let mut truncated = InputClock::default();
                let before = truncated;
                assert!(truncated.season2_checkpoint(&input.body[..length], LocalPlayer::DEFAULT.entity, &ids(), 0).is_err(), "length {length}");
                assert_eq!(truncated, before);
            }
        }
    }

    #[test]
    fn delayed_faction_request_cannot_restore_an_older_character() {
        let first = protocol::parse_message(&hex(include_str!("../test/fixtures/season2-faction-input-0.hex"))).unwrap();
        let second = protocol::parse_message(&hex(include_str!("../test/fixtures/season2-faction-input-1.hex"))).unwrap();
        let original = Id { low: 8488504800590224999, high: 842423798969915 };
        let newer = Id { low: original.low + 1, ..original };
        let mut encoded_original = Writer::default();
        encoded_original.raw_id(original);
        let encoded_original = encoded_original.into_bytes();
        let mut encoded_newer = Writer::default();
        encoded_newer.raw_id(newer);
        let encoded_newer = encoded_newer.into_bytes();
        assert_eq!(encoded_original.len(), encoded_newer.len());
        let mut newer_body = second.body.clone();
        let mut replacements = 0;
        for offset in 0..=newer_body.len() - encoded_original.len() {
            if newer_body[offset..offset + encoded_original.len()] == encoded_original {
                newer_body[offset..offset + encoded_original.len()].copy_from_slice(&encoded_newer);
                replacements += 1;
            }
        }
        assert_eq!(replacements, 2); // Confirmed and preferred character requests.
        let mut clock = InputClock::default();
        clock.season2_checkpoint(&first.body, LocalPlayer::DEFAULT.entity, &ids(), 0).unwrap();
        clock.season2_checkpoint(&newer_body, LocalPlayer::DEFAULT.entity, &ids(), 0).unwrap();
        assert_eq!(clock.selected_character, Some(newer));
        let before = clock;
        assert!(clock.season2_checkpoint(&first.body, LocalPlayer::DEFAULT.entity, &ids(), 0).unwrap().is_none());
        assert_eq!(clock, before);
    }

    #[test]
    fn captured_landing_input_now_produces_clock_and_native_action_reply() {
        let fixture = include_str!("../test/fixtures/season2-landing-input.hex").trim();
        let raw: Vec<_> = (0..fixture.len()).step_by(2)
            .map(|i| u8::from_str_radix(&fixture[i..i + 2], 16).unwrap()).collect();
        let input = protocol::parse_message(&raw).unwrap();
        let mut clock = InputClock { entered_world: true, started: true, ..InputClock::default() };
        let reply = clock.season2_checkpoint(&input.body, LocalPlayer::TRAINING.entity, &ids(), 200).unwrap().unwrap();
        let events = messages(&reply);
        assert_eq!(events.iter().map(|e| e.opcode).collect::<Vec<_>>(), [33, 205]);
        assert_eq!(clock.latest_action, Some(163));
        assert_eq!(events[1].body.last(), Some(&18));
    }

    #[test]
    fn season2_acknowledgements_do_not_repeat_initial_health() {
        let mut clock = InputClock::default();
        clock.enter_world(&crate::build::SEASON_2, LocalPlayer::DEFAULT.entity, &ids(), 199).unwrap();
        let reply = clock.season2_checkpoint(&captured_season2(), LocalPlayer::DEFAULT.entity, &ids(), 199).unwrap().unwrap();
        let events = messages(&reply);
        assert_eq!(events.iter().map(|e| e.opcode).collect::<Vec<_>>(), [33]);
        let next = [0, 1, 0, 4, 0, 200, 3, 0, 0];
        let reply = clock.season2_checkpoint(&next, LocalPlayer::DEFAULT.entity, &ids(), 228).unwrap().unwrap();
        assert_eq!(messages(&reply).len(), 1);
        assert_eq!(clock.latest, Some((2, 228)));
    }

    #[test]
    fn season2_rejects_truncation_and_actions_without_advancing_session_state() {
        let body = captured_season2();
        let mut clock = InputClock::default();
        let unchanged = clock;
        for length in 0..body.len() {
            assert!(clock.season2_checkpoint(&body[..length], LocalPlayer::DEFAULT.entity, &ids(), 0).is_err(), "{length}");
            assert_eq!(clock, unchanged);
        }
        let mut trailing = body;
        trailing.push(0);
        assert!(clock.season2_checkpoint(&trailing, LocalPlayer::DEFAULT.entity, &ids(), 0).is_err());
        let actions = [0, 1, 64, 0, 0, 2, 0, 1, 0, 0];
        assert!(clock.season2_checkpoint(&actions, LocalPlayer::DEFAULT.entity, &ids(), 0).is_err());
        assert_eq!(clock, unchanged);
    }

    #[test]
    fn initial_health_matches_the_native_beta_serializer_and_decoder() {
        // 1a72690/232b820 and 232b330/226e320 executed in an isolated dump emulator.
        let fixture = include_str!("../test/fixtures/beta-initial-health.hex").trim();
        let expected: Vec<_> = (0..fixture.len()).step_by(2)
            .map(|i| u8::from_str_radix(&fixture[i..i + 2], 16).unwrap()).collect();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, Id { low: 42, high: 0 }, LocalPlayer::DEFAULT.entity]);
        let event = protocol::parse_message(&beta_initial_health(LocalPlayer::DEFAULT.entity, 52105, &ids)).unwrap();
        assert_eq!(event.opcode, 17);
        assert_eq!(event.body, expected);
    }

    #[test]
    fn rejected_input_cannot_delay_or_repeat_the_ready_health_update() {
        let mut clock = InputClock::default();
        let before_ready = [200, 1, 1, 0, 21, 0, 2, 0];
        let reply = clock.beta_checkpoint(&before_ready, LocalPlayer::DEFAULT.entity, &ids()).unwrap().unwrap();
        assert_eq!(messages(&reply).len(), 1);
        let ready = clock.enter_world(&crate::build::BETA, LocalPlayer::DEFAULT.entity, &ids(), 199).unwrap();
        assert_eq!(messages(&ready)[0].opcode, 17);
        let ready_state = clock;
        assert!(clock.beta_checkpoint(&[], LocalPlayer::DEFAULT.entity, &ids()).is_err());
        assert_eq!(clock, ready_state);
        let after_ready = [200, 1, 1, 0, 23, 0, 4, 0];
        let reply = clock.beta_checkpoint(&after_ready, LocalPlayer::DEFAULT.entity, &ids()).unwrap().unwrap();
        let events = messages(&reply);
        assert_eq!(events.iter().map(|event| event.opcode).collect::<Vec<_>>(), [36]);
        assert!(clock.enter_world(&crate::build::BETA, LocalPlayer::DEFAULT.entity, &ids(), 200).is_none());
        let subsequent = [200, 1, 1, 0, 25, 0, 6, 0];
        let reply = clock.beta_checkpoint(&subsequent, LocalPlayer::DEFAULT.entity, &ids()).unwrap().unwrap();
        assert_eq!(messages(&reply).len(), 1);
    }

    fn captured() -> Vec<u8> {
        let hex = "60020001ff830e0092ae0600000000000000e80700000000bb012cbe94f61c3e00000000000000000000000000007f0008";
        let bytes: Vec<_> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        protocol::parse_message(&bytes).unwrap().body
    }

    #[test]
    fn captured_beta_input_produces_the_live_verified_checkpoint() {
        let mut clock = InputClock::default();
        let message = clock.beta_checkpoint(&captured(), LocalPlayer::DEFAULT.entity, &ids()).unwrap().unwrap();
        let parsed = protocol::parse_message(&message).unwrap();
        assert_eq!(parsed.opcode, 36);
        assert_eq!(parsed.body, [1, 0x82, 0x0e, 0x92, 0xae, 0x06, 0, 0, 0]);
        assert_eq!(clock.latest, Some((897, 52105)));
        assert_eq!(clock.beta_checkpoint(&captured(), LocalPlayer::DEFAULT.entity, &ids()).unwrap(), None);
    }

    #[test]
    fn malformed_packets_do_not_advance_the_clock() {
        let fixture = captured();
        for length in 0..fixture.len() {
            let mut clock = InputClock::default();
            assert!(clock.beta_checkpoint(&fixture[..length], LocalPlayer::DEFAULT.entity, &ids()).is_err());
            assert_eq!(clock.latest, None);
        }
        let mut clock = InputClock::default();
        let mut trailing = fixture.clone();
        trailing.push(0);
        assert!(clock.beta_checkpoint(&trailing, LocalPlayer::DEFAULT.entity, &ids()).is_err());
        let mut actions = fixture;
        let index = actions.len() - 2;
        actions[index] = 1;
        assert!(clock.beta_checkpoint(&actions, LocalPlayer::DEFAULT.entity, &ids()).is_err());
        assert_eq!(clock.latest, None);
    }

    #[test]
    fn compressed_sequence_uses_the_native_wrap_window() {
        assert_eq!(sequence(2, Some(4095)).unwrap(), 4097);
        assert_eq!(sequence(8190, Some(4097)).unwrap(), 4095);
        assert!(sequence(4094, Some(0)).is_err());
        assert!(sequence(2, None).is_err());
    }

    #[test]
    fn batches_acknowledge_the_newest_record_without_regressing() {
        let mut clock = InputClock::default();
        // Base time 100, two empty-flag records: absolute frame 10 then compressed frame 11.
        let body = [200, 1, 2, 0, 21, 0, 2, 0, 0, 22, 0, 4, 0];
        clock.beta_checkpoint(&body, LocalPlayer::DEFAULT.entity, &ids()).unwrap();
        assert_eq!(clock.latest, Some((11, 102)));
        let old = [200, 1, 1, 0, 19, 0, 0, 0];
        assert_eq!(clock.beta_checkpoint(&old, LocalPlayer::DEFAULT.entity, &ids()).unwrap(), None);
        assert_eq!(clock.latest, Some((11, 102)));
    }
}
