//! Practice Zone instance: PlayerReady -> faction/loadout selection -> in game.

use crate::build::{Build, Season};
use crate::wire::{Id, IdTable};

use super::events::{self, ExitAfterlife};
use super::input::{self, Checkpoint};
use super::match_info::{self, GameModeState};
use super::world::LOCAL_PLAYER;
use super::{navmesh, world_layers};

const INITIAL_HEALTH: i32 = 100;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    /// Waiting for the client's PlayerReady.
    #[default]
    AwaitingPlayer,
    /// The faction/loadout menu is open.
    SelectingLoadout,
    Playing,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Practice {
    phase: Phase,
    input: Option<Checkpoint>,
    /// Sequence of the newest echoed input action.
    action: Option<u32>,
    loadout: Option<Id>,
    /// Newest confirmed character change and the sequence of its request.
    character: Option<(Id, u32)>,
}

impl Practice {
    /// The character the player confirmed last. The matching character/model response
    /// is not reconstructed yet.
    pub fn character(&self) -> Option<Id> {
        self.character.map(|(character, _)| character)
    }

    /// PlayerReady confirms the local agent exists: initialize it, then enable the world.
    /// Vitals precede everything else, even when the first input batch is unsupported.
    pub fn on_player_ready(&mut self, build: &Build, ids: &IdTable, server_clock: u64) -> Option<Vec<u8>> {
        if self.phase != Phase::AwaitingPlayer {
            return None;
        }
        let mut reply = events::health_snapshot(build, LOCAL_PLAYER, server_clock as i64, INITIAL_HEALTH, ids);
        if let Some(stamina) = build.practice.initial_stamina {
            reply.extend(events::stamina_snapshot(build, LOCAL_PLAYER, stamina, ids));
        }
        reply.extend(world_layers::practice(build, ids));
        reply.extend(navmesh::practice(build));
        reply.extend(events::enter_world(build));
        reply.extend(match_info::game_mode_state(build, GameModeState::FactionAndLoadoutSelection));
        self.phase = Phase::SelectingLoadout;
        Some(reply)
    }

    /// The first loadout confirmation starts the session. MatchInfo needs the loaded PvP
    /// manager; sending ShootingRange at PlayerReady auto-equips the current loadout and
    /// skips the visible faction menu, so the mode is applied only now.
    pub fn on_loadout(&mut self, build: &Build, loadout: Id, ids: &IdTable) -> Option<Vec<u8>> {
        if self.phase == Phase::AwaitingPlayer {
            return None;
        }
        self.loadout = Some(loadout);
        if self.phase == Phase::Playing {
            return None;
        }
        self.phase = Phase::Playing;
        let mut reply = match_info::practice(build, ids);
        reply.extend(match_info::game_mode_state(build, GameModeState::InGame));
        if let Some(spawn) = build.practice.spawn {
            reply.extend(ExitAfterlife::spawn(LOCAL_PLAYER, spawn).message(build, ids));
        }
        Some(reply)
    }

    /// Acknowledges the newest input record and echoes newly accepted actions. A batch that
    /// fails to decode leaves the session unchanged.
    pub fn on_input(&mut self, build: &Build, body: &[u8], ids: &IdTable, server_clock: u64)
        -> anyhow::Result<Option<Vec<u8>>> {
        match build.season {
            Season::Season2 => self.on_season2_input(build, body, ids, server_clock),
            Season::Season3 => {
                let Some(checkpoint) = input::decode_season3(body, self.input)? else { return Ok(None) };
                self.input = Some(checkpoint);
                Ok(Some(input::ack(build, LOCAL_PLAYER, checkpoint, server_clock, ids)))
            }
        }
    }

    fn on_season2_input(&mut self, build: &Build, body: &[u8], ids: &IdTable, server_clock: u64)
        -> anyhow::Result<Option<Vec<u8>>> {
        let batch = input::decode_season2(body, LOCAL_PLAYER)?;
        for request in &batch.faction_requests {
            if let Some(character) = request.confirmed_character() {
                // A delayed request cannot replace a newer selection.
                if self.character.is_none_or(|(_, sequence)| request.sequence > sequence) {
                    self.character = Some((character, request.sequence));
                }
            }
        }
        let mut echoes = Vec::new();
        if let Some(delimiter) = build.events.agent_action.filter(|_| self.phase == Phase::Playing) {
            // Records arrive on streams 3 and 4; echo each action once.
            for action in &batch.actions {
                if self.action.is_none_or(|newest| action.sequence > newest) {
                    echoes.extend(action.message(delimiter, ids));
                    self.action = Some(action.sequence);
                }
            }
        }
        let Some(checkpoint) = batch.newest(self.input) else {
            return Ok((!echoes.is_empty()).then_some(echoes));
        };
        let mut reply = input::ack(build, LOCAL_PLAYER, checkpoint, server_clock, ids);
        reply.extend(echoes);
        self.input = Some(checkpoint);
        Ok(Some(reply))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{BUILDS, SEASON_2, SEASON_3};
    use crate::game::actions::BasicAction;
    use crate::wire::{FrameReader, Message, Reader, Writer};

    fn ids() -> IdTable {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&match_info::practice_ids());
        ids
    }

    fn playing() -> Practice {
        Practice { phase: Phase::Playing, ..Practice::default() }
    }

    fn messages(frames: &[u8]) -> Vec<Message> {
        let mut reader = FrameReader::default();
        reader.push(frames);
        let mut result = Vec::new();
        while let Some(frame) = reader.next_frame().unwrap() {
            result.push(Message::parse(&frame).unwrap());
        }
        result
    }

    fn opcodes(frames: &[u8]) -> Vec<u16> {
        messages(frames).iter().map(|message| message.opcode).collect()
    }

    /// Body of the first frame.
    fn body(frames: &[u8]) -> Vec<u8> {
        messages(frames).swap_remove(0).body
    }

    #[test]
    fn ready_initializes_vitals_before_entering_the_world() {
        for build in BUILDS {
            let mut practice = Practice::default();
            let reply = practice.on_player_ready(build, &ids(), 199).unwrap();
            let mut expected = vec![build.events.health_snapshot];
            if let Some(stamina) = build.practice.initial_stamina {
                expected.push(build.events.health_snapshot);
                let event = &messages(&reply)[1];
                let mut r = Reader::new(&event.body);
                assert_eq!(r.uint().unwrap(), 1, "local player table index");
                assert_eq!(r.byte().unwrap(), 2);
                assert_eq!(r.u64().unwrap(), 0x20);
                assert_eq!(r.int().unwrap(), stamina);
                r.finish().unwrap();
            }
            if !build.practice.mutex_layers.is_empty() {
                expected.push(build.events.generic_command);
            }
            if !build.practice.navmesh_states.is_empty() {
                expected.push(build.events.navmesh_sync.expect("verified NavMesh event"));
            }
            expected.extend([build.events.enter_world, build.events.game_mode_state]);
            assert_eq!(opcodes(&reply), expected);
            assert_eq!(body(&reply)[..], [1, 2, 16, 142, 3, 200, 1, 0]);
            assert_eq!(practice.input, None);
            assert!(practice.on_player_ready(build, &ids(), 200).is_none());
        }
    }

    #[test]
    fn selection_starts_only_a_ready_practice_once() {
        for build in BUILDS {
            let mut practice = Practice::default();
            let selected = Id { low: 42, high: 7 };
            assert!(practice.on_loadout(build, selected, &ids()).is_none());
            assert_eq!(practice.loadout, None);
            practice.on_player_ready(build, &ids(), 199).unwrap();
            let reply = practice.on_loadout(build, selected, &ids()).unwrap();
            let mut expected = vec![build.events.match_info, build.events.game_mode_state];
            if build.practice.spawn.is_some() {
                expected.push(build.events.exit_afterlife);
            }
            assert_eq!(opcodes(&reply), expected);
            assert_eq!(practice.loadout, Some(selected));
            assert!(practice.on_loadout(build, selected, &ids()).is_none());
        }
    }

    #[test]
    fn season2_acknowledgements_advance_with_distinct_server_time() {
        let mut practice = Practice::default();
        // Frame 10, offset -12, trailing baseline 2000.
        let batch = [0, 1, 0, 20, 0, 23, 0, 160, 31];
        let reply = practice.on_input(&SEASON_2, &batch, &ids(), 2100).unwrap().unwrap();
        assert_eq!(body(&reply), [1, 20, 136, 31, 0, 224, 1, 0]);
        assert_eq!(practice.input, Some(Checkpoint { sequence: 10, clock: 1988 }));
        let corrected = [0, 1, 0, 22, 0, 9, 0, 208, 15];
        practice.on_input(&SEASON_2, &corrected, &ids(), 2200).unwrap().unwrap();
        assert_eq!(practice.input, Some(Checkpoint { sequence: 11, clock: 995 }));
        assert_eq!(practice.on_input(&SEASON_2, &batch, &ids(), 0).unwrap(), None);
        assert_eq!(practice.input, Some(Checkpoint { sequence: 11, clock: 995 }));
    }

    #[test]
    fn basic_actions_are_echoed_once_across_both_input_streams() {
        let action = BasicAction { agent: LOCAL_PLAYER, clock: 0, sequence: 163, kind: 9 };
        let mut batch = Writer::default();
        batch.uint(0);
        batch.byte(1);
        batch.byte(64);
        batch.int(1);
        batch.uint(0);
        batch.int(199);
        batch.boolean(false);
        batch.byte(1);
        batch.uint(1);
        batch.raw_id(action.agent);
        batch.i64(action.clock);
        batch.uint(action.sequence);
        batch.int(action.kind);
        batch.byte(0);
        batch.i64(0);
        let batch = batch.into_bytes();
        let mut practice = playing();
        let reply = practice.on_input(&SEASON_2, &batch, &ids(), 200).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33, 205]);
        assert_eq!(practice.action, Some(163));
        assert!(practice.on_input(&SEASON_2, &batch, &ids(), 201).unwrap().is_none());
        for length in 0..batch.len() {
            let mut truncated = playing();
            assert!(truncated.on_input(&SEASON_2, &batch[..length], &ids(), 200).is_err());
            assert_eq!(truncated, playing());
        }
    }

    #[test]
    fn actions_are_not_echoed_before_the_session_starts() {
        let input = Message::parse(&fixture!("season2-landing-input")).unwrap();
        let mut practice = Practice::default();
        let reply = practice.on_input(&SEASON_2, &input.body, &ids(), 200).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33]);
        assert_eq!(practice.action, None);
        let mut started = playing();
        let reply = started.on_input(&SEASON_2, &input.body, &ids(), 200).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33, 205]);
        assert_eq!(started.action, Some(163));
        assert_eq!(messages(&reply)[1].body.last(), Some(&18), "landing kind");
    }

    #[test]
    fn captured_faction_requests_keep_input_advancing_and_record_the_character() {
        // Checked with the unmodified native registry-17 decoder: its booleans share the
        // batch's byte sequence across all three requests and both items.
        let character = Id { low: 8488504800590224999, high: 842423798969915 };
        let mut practice = playing();
        for frame in [fixture!("season2-faction-input-0"), fixture!("season2-faction-input-1")] {
            let input = Message::parse(&frame).unwrap();
            let reply = practice.on_input(&SEASON_2, &input.body, &ids(), 0).unwrap().unwrap();
            assert_eq!(opcodes(&reply), [33]);
            assert_eq!(practice.character(), Some(character));
            assert!(practice.on_input(&SEASON_2, &input.body, &ids(), 0).unwrap().is_none());
            for length in 0..input.body.len() {
                let mut truncated = Practice::default();
                assert!(truncated.on_input(&SEASON_2, &input.body[..length], &ids(), 0).is_err(), "length {length}");
                assert_eq!(truncated, Practice::default());
            }
        }
    }

    #[test]
    fn a_delayed_faction_request_cannot_restore_an_older_character() {
        let first = Message::parse(&fixture!("season2-faction-input-0")).unwrap();
        let second = Message::parse(&fixture!("season2-faction-input-1")).unwrap();
        let original = Id { low: 8488504800590224999, high: 842423798969915 };
        let newer = Id { low: original.low + 1, ..original };
        let encode = |id| {
            let mut w = Writer::default();
            w.raw_id(id);
            w.into_bytes()
        };
        let (encoded_original, encoded_newer) = (encode(original), encode(newer));
        assert_eq!(encoded_original.len(), encoded_newer.len());
        let mut newer_body = second.body.clone();
        let mut replacements = 0;
        for offset in 0..=newer_body.len() - encoded_original.len() {
            if newer_body[offset..offset + encoded_original.len()] == encoded_original {
                newer_body[offset..offset + encoded_original.len()].copy_from_slice(&encoded_newer);
                replacements += 1;
            }
        }
        assert_eq!(replacements, 2, "confirmed and preferred character requests");
        let mut practice = Practice::default();
        practice.on_input(&SEASON_2, &first.body, &ids(), 0).unwrap();
        practice.on_input(&SEASON_2, &newer_body, &ids(), 0).unwrap();
        assert_eq!(practice.character(), Some(newer));
        let before = practice;
        assert!(practice.on_input(&SEASON_2, &first.body, &ids(), 0).unwrap().is_none());
        assert_eq!(practice, before);
    }

    #[test]
    fn season3_rejected_input_cannot_delay_or_repeat_the_ready_health_update() {
        let mut practice = Practice::default();
        let reply = practice.on_input(&SEASON_3, &[200, 1, 1, 0, 21, 0, 2, 0], &ids(), 0).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [36]);
        let ready = practice.on_player_ready(&SEASON_3, &ids(), 199).unwrap();
        assert_eq!(opcodes(&ready)[0], 17);
        let state = practice;
        assert!(practice.on_input(&SEASON_3, &[], &ids(), 0).is_err());
        assert_eq!(practice, state);
        let reply = practice.on_input(&SEASON_3, &[200, 1, 1, 0, 23, 0, 4, 0], &ids(), 0).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [36]);
        assert!(practice.on_player_ready(&SEASON_3, &ids(), 200).is_none());
        let ack = body(&reply);
        let mut r = Reader::new(&ack);
        assert_eq!((r.varint().unwrap(), r.int().unwrap()), (1, 11));
    }
}
