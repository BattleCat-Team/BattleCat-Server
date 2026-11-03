//! Native match metadata and the PvP game-mode clock.

use std::time::Duration;

use crate::build::{Build, Codec, MatchMap, MatchMode};
use crate::wire::{Id, IdTable, Writer};

use super::playlists::{LocText, TeamLayout, PRACTICE_MAP, PRACTICE_MODE};

/// Native PvPGameModeStates values this server uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameModeState {
    Lobby = 1,
    WaitingForPlayers = 4,
    LoadoutSelection = 5,
    MapIntro = 6,
    PreGamePlayerPresentation = 7,
    FactionAndLoadoutSelection = 8,
    RoundStart = 9,
    PlayerPreparation = 10,
    InGame = 11,
    PostRoundLogic = 12,
    RoundEnd = 13,
    PostGamePreVictory = 14,
    PostGameVictory = 15,
    PostGamePlayerPresentation = 16,
    PostGameResults = 17,
}

/// Native game-mode type ShootingRange, instead of the client's default unspecified mode.
const SHOOTING_RANGE: i32 = 27;

pub fn practice_ids() -> [Id; 2] {
    [PRACTICE_MAP, PRACTICE_MODE]
}

/// Native MatchInfo serializers: Season 3 266be00, Season 2 1b208b0.
pub fn practice(build: &Build, ids: &IdTable) -> Vec<u8> {
    definition(build, ids, Definition { mode: PRACTICE_MODE, mode_type: SHOOTING_RANGE, mode_name: LocText::EMPTY,
        map: PRACTICE_MAP, map_name: LocText::EMPTY, map_description: LocText::EMPTY, teams: &[], score_limit: 0, playlist: Id::NULL,
        icons: ["", ""] })
}

pub fn lobby_ids(mode: &MatchMode, map: Option<&MatchMap>) -> Vec<Id> {
    let mut ids = vec![mode.id, mode.label];
    if let Some(map) = map { ids.extend([map.id, map.label, map.description]); }
    ids
}

pub fn lobby(build: &Build, ids: &IdTable, mode: &MatchMode, map: Option<&MatchMap>, teams: &[TeamLayout<'_>]) -> Vec<u8> {
    match_definition(build, ids, mode, map, teams, 0, Id::NULL)
}

/// The IDs a match world's MatchInfo names.
pub fn match_ids(mode: &MatchMode, map: &MatchMap) -> Vec<Id> {
    let mut ids = lobby_ids(mode, Some(map));
    ids.push(mode.playlist);
    ids
}

/// `playlist` (event +624, game mode +1984) selects the team layout `OrganizedPvP:GetTeamLayout` reads.
pub(super) fn match_definition(build: &Build, ids: &IdTable, mode: &MatchMode, map: Option<&MatchMap>, teams: &[TeamLayout<'_>],
    score_limit: i32, playlist: Id) -> Vec<u8> {
    definition(build, ids, Definition { playlist,
        mode: mode.id, mode_type: mode.native_type,
        mode_name: LocText { guid: mode.label, text: &mode.name, line_version: mode.label_version },
        map: map.map_or(Id::NULL, |m| m.id),
        map_name: map.map_or(LocText::EMPTY, |m| LocText { guid: m.label, text: &m.name, line_version: m.label_version }),
        map_description: map.map_or(LocText::EMPTY, |m| LocText { guid: m.description, text: "", line_version: m.description_version }),
        teams, score_limit,
        icons: [mode.icon_sprite.as_deref().unwrap_or(""), mode.large_icon_sprite.as_deref().unwrap_or("")],
    })
}

struct Definition<'a> {
    mode: Id,
    mode_type: i32,
    mode_name: LocText<'a>,
    map: Id,
    map_name: LocText<'a>,
    map_description: LocText<'a>,
    teams: &'a [TeamLayout<'a>],
    score_limit: i32,
    /// Sprite strings the MatchInfo handler (`1cd89b0`) loads into the HUD mode icons.
    icons: [&'a str; 2],
    playlist: Id,
}

fn definition(build: &Build, ids: &IdTable, info: Definition<'_>) -> Vec<u8> {
    let season3 = build.codec == Codec::Season3;
    let mut w = Writer::with_ids(ids);
    w.id(info.mode);
    w.id(Id::NULL);
    w.int(info.mode_type);
    w.int(0);
    info.mode_name.write(&mut w);
    LocText::EMPTY.write(&mut w);
    w.empty();
    w.i64(0);
    w.i64(0);
    w.boolean(false);
    w.int(1);
    w.int(1);
    w.id(info.map);
    info.map_name.write(&mut w);
    info.map_description.write(&mut w);
    w.empties(if season3 { 9 } else { 8 });
    w.int(0); // Default weather variant.
    w.int(0);
    w.boolean(false);
    w.i64(0);
    w.int(info.score_limit); // Native GetGameModeMaxScore reads this field.
    w.int(0);
    for icon in info.icons { w.string(icon); }
    w.int(1);
    w.boolean(false);
    w.uint(info.teams.len() as u32);
    for team in info.teams { team.write(&mut w, build.codec); }
    w.boolean(false);
    w.boolean(false);
    if season3 {
        w.boolean(true);
    }
    w.id(info.playlist);
    w.into_message(build.events.match_info)
}

/// GameModeState: state, duration, remaining/played milliseconds (ZigZag), paused.
/// Zero duration disables the timer. Repeated states retain played time, so duration = played + remaining.
pub fn game_mode_state(build: &Build, state: GameModeState, duration: Duration, played: Duration) -> Vec<u8> {
    state_message(build, state, duration, duration.saturating_sub(played), played)
}

pub(super) fn match_clock(build: &Build, snapshot: &super::match_world::Snapshot) -> Vec<u8> {
    state_message(build, snapshot.state, snapshot.duration, snapshot.duration.saturating_sub(snapshot.elapsed), Duration::ZERO)
}

fn state_message(build: &Build, state: GameModeState, duration: Duration, remaining: Duration, offset: Duration) -> Vec<u8> {
    let milliseconds = |time: Duration| i64::try_from(time.as_millis()).expect("state time");
    let mut w = Writer::default();
    w.int(state as i32);
    w.i64(milliseconds(duration));
    w.i64(milliseconds(remaining));
    w.i64(milliseconds(offset));
    w.boolean(false);
    w.into_message(build.events.game_mode_state)
}

pub(super) fn durations(build: &Build, rules: &crate::build::MatchRules) -> Vec<u8> {
    let mut w = Writer::default();
    for value in rules.state_durations_ms { w.i64(value as i64); }
    w.into_message(build.events.game_mode_durations)
}

pub(super) fn initial_scores(build: &Build) -> Vec<u8> {
    team_scores(build, [0; 2])
}

/// The leave answer (S3 229, handler `17ff6d0`) with exit reason Finished (2): the client stays in
/// its end-of-match state, as after leaving, until the proxy hands it the menu.
pub(super) fn match_finished(build: &Build) -> Vec<u8> {
    let Some(delimiter) = build.events.leave_match_reply else { return Vec::new() };
    let mut w = Writer::default();
    w.int(2);
    w.into_message(delimiter)
}

/// The winning teams (S3 278, handler `1803fb0` → `1cd99b0` game mode +760), empty for a draw;
/// `OrganizedPvp:GetWinningTeam` shows the first. The three trailing bools are left unset.
pub(super) fn match_winners(build: &Build, winners: &[super::team::Team]) -> Vec<u8> {
    let Some(delimiter) = build.events.match_winners else { return Vec::new() };
    let mut w = Writer::default();
    w.uint(winners.len() as u32);
    for &team in winners { w.int(super::team::native(Some(team))); }
    for _ in 0..3 { w.boolean(false); }
    w.into_message(delimiter)
}

/// One score per native team slot; Alpha and Bravo are slots 0 and 1.
pub(super) fn team_scores(build: &Build, scores: [i32; 2]) -> Vec<u8> {
    let mut w = Writer::default();
    for slot in 0..12 { w.int(scores.get(slot).copied().unwrap_or(0)); }
    w.into_message(build.events.team_scores)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{all, season2, season3};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::{Message, hex};

    #[test]
    fn match_winners_list_the_native_teams_with_unset_flags() {
        assert!(match_winners(crate::build::season2(), &[super::super::team::Team::Bravo]).is_empty());
        let message = crate::wire::Message::parse(&match_winners(crate::build::season3(), &[super::super::team::Team::Bravo])).unwrap();
        assert_eq!((message.opcode, message.body), (278, vec![1, 2, 0]));
        let draw = crate::wire::Message::parse(&match_winners(crate::build::season3(), &[])).unwrap();
        assert_eq!(draw.body, vec![0, 0], "the bools pack into one byte");
    }

    #[test]
    fn lobby_selection_limits_and_clearing_match_both_original_codecs_and_validators() {
        for (build, pending, selected, clear) in [
            (season2(), fixture!("season2-lobby-info-pending"), fixture!("season2-lobby-info-selected"), fixture!("season2-lobby-info-clear")),
            (season3(), fixture!("season3-lobby-info-pending"), fixture!("season3-lobby-info-selected"), fixture!("season3-lobby-info-clear")),
        ] {
            let mode = build.matchmaking.modes.iter().find(|m| m.key == "tdm").unwrap();
            let map = build.matchmaking.maps.iter().find(|m| m.key == "arena").unwrap();
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, mode.id, mode.label, map.id, map.label, map.description]);
            let teams = [TeamLayout { name: "Alpha", capacity: 2 }, TeamLayout { name: "Bravo", capacity: 2 }];
            for (map, teams, expected) in [(None, teams.as_slice(), pending), (Some(map), teams.as_slice(), selected), (None, &[], clear)] {
                let message = Message::parse(&lobby(build, &ids, mode, map, teams)).unwrap();
                assert_eq!(message.opcode, build.events.match_info);
                assert_eq!(message.body, expected);
            }
        }
    }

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
    fn authored_tdm_info_scores_and_start_clocks_match_the_original_codecs_and_validators() {
        for (build, info, table, scores, selection, countdown, playing) in [
            (season2(), fixture!("season2-tdm-match-info"), fixture!("season2-tdm-durations-raw"), fixture!("season2-tdm-initial-scores-raw"),
                fixture!("season2-tdm-selection-clock-raw"), fixture!("season2-tdm-countdown-clock-raw"), fixture!("season2-tdm-ingame-clock-raw")),
            (season3(), fixture!("season3-tdm-match-info"), fixture!("season3-tdm-durations-raw"), fixture!("season3-tdm-initial-scores-raw"),
                fixture!("season3-tdm-selection-clock-raw"), fixture!("season3-tdm-countdown-clock-raw"), fixture!("season3-tdm-ingame-clock-raw")),
        ] {
            let mode = build.matchmaking.modes.iter().find(|m| m.key == "tdm").unwrap();
            let map = build.matchmaking.maps.iter().find(|m| m.key == "arena").unwrap();
            let rules = mode.rules.as_ref().unwrap();
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, mode.id, mode.label, map.id, map.label, map.description]);
            let teams = [TeamLayout { name: "Alpha", capacity: 2 }, TeamLayout { name: "Bravo", capacity: 2 }];
            assert_eq!(Message::parse(&match_definition(build, &ids, mode, Some(map), &teams, rules.score_limit, Id::NULL)).unwrap().body, info);
            assert_eq!(Message::parse(&durations(build, rules)).unwrap().body, table);
            assert_eq!(Message::parse(&initial_scores(build)).unwrap().body, scores);
            for (state, elapsed, expected) in [(GameModeState::FactionAndLoadoutSelection, 0, selection),
                (GameModeState::RoundStart, 0, countdown), (GameModeState::InGame, 5000, playing)] {
                let snapshot = super::super::match_world::Snapshot { state,
                    duration: Duration::from_millis(rules.state_durations_ms[state as usize]), elapsed: Duration::from_millis(elapsed) };
                assert_eq!(Message::parse(&match_clock(build, &snapshot)).unwrap().body, expected);
            }
        }
    }

    #[test]
    fn pregame_phases_match_both_original_encoders_decoders_and_validators() {
        for (build, fixtures) in [
            (season2(), [fixture!("season2-tdm-phase-5-raw"), fixture!("season2-tdm-phase-6-raw"),
                fixture!("season2-tdm-phase-7-raw"), fixture!("season2-tdm-phase-10-raw")]),
            (season3(), [fixture!("season3-tdm-phase-5-raw"), fixture!("season3-tdm-phase-6-raw"),
                fixture!("season3-tdm-phase-7-raw"), fixture!("season3-tdm-phase-10-raw")]),
        ] {
            for (state, expected) in [GameModeState::LoadoutSelection, GameModeState::MapIntro,
                GameModeState::PreGamePlayerPresentation, GameModeState::PlayerPreparation].into_iter().zip(fixtures) {
                let packet = Message::parse(&game_mode_state(build, state, Duration::from_secs(10), Duration::ZERO)).unwrap();
                assert_eq!(packet.body, expected);
            }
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
