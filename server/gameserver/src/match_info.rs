use crate::build::{Build, PlaylistLayout};
use crate::playlists::{LocText, PRACTICE_MAP, PRACTICE_MODE};
use crate::protocol;
use crate::serializer::{Id, IdTable, Writer};

pub fn practice_ids() -> [Id; 2] {
    [PRACTICE_MAP, PRACTICE_MODE]
}

// Native MatchInfo serializers: Season 3 266be00, Season 2 1b208b0.
pub fn practice(build: &Build, ids: &IdTable) -> Vec<u8> {
    let season3 = build.playlist_layout == PlaylistLayout::Beta;
    let mut w = Writer::with_ids(ids);
    w.id(PRACTICE_MODE);
    w.id(Id::NULL);
    w.int(27); // ShootingRange, rather than the client's default unspecified mode.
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
    for _ in 0..if season3 { 9 } else { 8 } {
        w.empty();
    }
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
    protocol::message(build.events.match_info, &w.into_bytes())
}

pub fn faction_selection(build: &Build) -> Vec<u8> {
    phase(build, 8)
}

pub fn in_game(build: &Build) -> Vec<u8> {
    phase(build, 11)
}

fn phase(build: &Build, value: i32) -> Vec<u8> {
    let mut w = Writer::default();
    // Native PvPGameModeStates: 8 = FactionAndLoadoutSelection, 11 = InGame.
    w.int(value);
    w.i64(3_600_000);
    w.i64(0);
    w.i64(0);
    w.boolean(false);
    protocol::message(build.events.game_mode_state, &w.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{BETA, SEASON_2};
    use crate::events;

    #[test]
    fn practice_configuration_matches_native_client_serializers() {
        for (build, expected) in [
            (&BETA, include_str!("../test/fixtures/season3-practice-match.hex")),
            (&SEASON_2, include_str!("../test/fixtures/season2-practice-match.hex")),
        ] {
            let mut ids = IdTable::default();
            // Frozen native captures use this three-entry ID table. WorldInfo can
            // announce additional IDs without changing the MatchInfo serializer.
            ids.add(&[Id::NULL, events::configured_practice_map().unwrap(), events::LocalPlayer::DEFAULT.entity]);
            ids.add(&practice_ids());
            let packet = protocol::parse_message(&practice(build, &ids)).unwrap();
            assert_eq!(packet.opcode, build.events.match_info);
            assert_eq!(crate::eventlog::hex(&packet.body), expected.trim());
        }
    }

    #[test]
    fn faction_selection_matches_both_native_serializers_and_decoders() {
        for build in [&BETA, &SEASON_2] {
            let packet = protocol::parse_message(&faction_selection(build)).unwrap();
            assert_eq!(packet.opcode, build.events.game_mode_state);
            assert_eq!(crate::eventlog::hex(&packet.body), "1080bab703000000");
        }
    }
}
