//! MatchInfo and the PvP game-mode state of a Practice instance.

use std::time::Duration;

use crate::build::{Build, Codec};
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
    let season3 = build.codec == Codec::Season3;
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

/// GameModeState (S2 serializer 1b20c40, applied by 2f811a0): the state, then signed ZigZag
/// (1a713d0) milliseconds of duration, time left and the time already played in the state
/// (state +56, which 1b1c9b0 extends at each pause), and a pause flag. The client counts the time left
/// down from arrival (3b1630); a zero duration disables the state's timer (1b09e30). With no
/// time left the state is already over: the Practice HUD showed "SESSION ENDS IN 00:00", and
/// the full time made it disappear live. A repeated state keeps the client's played time, so
/// a new time left needs the duration of played time plus time left.
pub fn game_mode_state(build: &Build, state: GameModeState, duration: Duration, played: Duration) -> Vec<u8> {
    let milliseconds = |time: Duration| i64::try_from(time.as_millis()).expect("state time");
    let mut w = Writer::default();
    w.int(state as i32);
    w.i64(milliseconds(duration));
    w.i64(milliseconds(duration.saturating_sub(played)));
    w.i64(milliseconds(played));
    w.boolean(false);
    w.into_message(build.events.game_mode_state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{all, season2, season3};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::{Message, hex};

    #[test]
    fn practice_configuration_matches_the_native_serializers() {
        for (build, expected) in [(season3(), fixture!("season3-practice-match")),
                                  (season2(), fixture!("season2-practice-match"))] {
            // The frozen native captures used this ID table.
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, crate::content::get().map("ubermap_alpha").unwrap(), LOCAL_PLAYER]);
            ids.add(&practice_ids());
            let packet = Message::parse(&practice(build, &ids)).unwrap();
            assert_eq!(packet.opcode, build.events.match_info);
            assert_eq!(packet.body, expected);
        }
    }

    #[test]
    fn game_mode_states_match_both_native_serializers_and_decoders() {
        // The layout both native codecs round-tripped: state, duration, time left, accumulated
        // pause time, pause flag. A full InGame time left was applied live.
        let hour = Duration::from_secs(3600);
        for build in all() {
            for (state, limit, expected) in [(GameModeState::FactionAndLoadoutSelection, Duration::ZERO, "1000000000"),
                                             (GameModeState::InGame, hour, "1680bab70380bab7030000")] {
                let packet = Message::parse(&game_mode_state(build, state, limit, Duration::ZERO)).unwrap();
                assert_eq!(packet.opcode, build.events.game_mode_state);
                assert_eq!(hex::encode(&packet.body), expected);
            }
        }
    }

    #[test]
    fn a_new_time_left_extends_the_duration_by_the_played_time() {
        let packet = Message::parse(&game_mode_state(season2(), GameModeState::InGame, Duration::from_secs(900),
            Duration::from_secs(300))).unwrap();
        // InGame, duration 900000 ms, time left 600000 ms, played 300000 ms, not paused.
        assert_eq!(hex::encode(&packet.body), "16c0ee6d809f49c0cf2400");
    }
}
