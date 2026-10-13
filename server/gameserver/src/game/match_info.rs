//! MatchInfo and the PvP game-mode state of a Practice instance.

use crate::build::{Build, Season};
use crate::wire::{Id, IdTable, Writer};

use super::playlists::{LocText, PRACTICE_MAP, PRACTICE_MODE};

/// Native PvPGameModeStates values this server uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameModeState {
    FactionAndLoadoutSelection = 8,
    InGame = 11,
}

/// Native game-mode type ShootingRange, instead of the client's default unspecified mode.
const SHOOTING_RANGE: i32 = 27;

pub fn practice_ids() -> [Id; 2] {
    [PRACTICE_MAP, PRACTICE_MODE]
}

/// Native MatchInfo serializers: Season 3 266be00, Season 2 1b208b0.
pub fn practice(build: &Build, ids: &IdTable) -> Vec<u8> {
    let season3 = build.season == Season::Season3;
    let mut w = Writer::with_ids(ids);
    w.id(PRACTICE_MODE);
    w.id(Id::NULL);
    w.int(SHOOTING_RANGE);
    w.int(0);
    LocText::EMPTY.write(&mut w);
    LocText::EMPTY.write(&mut w);
    w.empty();
    w.i64(0);
    w.i64(0);
    w.boolean(false);
    w.int(1);
    w.int(1);
    w.id(PRACTICE_MAP);
    LocText::EMPTY.write(&mut w);
    LocText::EMPTY.write(&mut w);
    w.empties(if season3 { 9 } else { 8 });
    w.int(0); // The Practice map has one weather variant, indexed zero.
    w.int(0);
    w.boolean(false);
    w.i64(0);
    w.int(0);
    w.int(0);
    w.empty();
    w.empty();
    w.int(1);
    w.boolean(false);
    w.uint(0);
    w.boolean(false);
    w.boolean(false);
    if season3 {
        w.boolean(true);
    }
    w.id(Id::NULL);
    w.into_message(build.events.match_info)
}

pub fn game_mode_state(build: &Build, state: GameModeState) -> Vec<u8> {
    let mut w = Writer::default();
    w.int(state as i32);
    w.i64(3_600_000);
    w.i64(0);
    w.i64(0);
    w.boolean(false);
    w.into_message(build.events.game_mode_state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{BUILDS, SEASON_2, SEASON_3};
    use crate::game::{maps, world::LOCAL_PLAYER};
    use crate::wire::{Message, hex};

    #[test]
    fn practice_configuration_matches_the_native_serializers() {
        for (build, expected) in [(&SEASON_3, fixture!("season3-practice-match")),
                                  (&SEASON_2, fixture!("season2-practice-match"))] {
            // The frozen native captures used this ID table.
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, maps::id("ubermap_alpha"), LOCAL_PLAYER]);
            ids.add(&practice_ids());
            let packet = Message::parse(&practice(build, &ids)).unwrap();
            assert_eq!(packet.opcode, build.events.match_info);
            assert_eq!(packet.body, expected);
        }
    }

    #[test]
    fn game_mode_states_match_both_native_serializers_and_decoders() {
        for build in BUILDS {
            for (state, expected) in [(GameModeState::FactionAndLoadoutSelection, "1080bab703000000"),
                                      (GameModeState::InGame, "1680bab703000000")] {
                let packet = Message::parse(&game_mode_state(build, state)).unwrap();
                assert_eq!(packet.opcode, build.events.game_mode_state);
                assert_eq!(hex::encode(&packet.body), expected);
            }
        }
    }
}
