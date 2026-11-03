//! The native match player list, independent of world-agent creation.

use crate::{build::Build, wire::{Id, IdTable, Writer}};
use super::{events, playlists::LocText, team::{self, Team}};

/// Native literal-text identity used by player names (S3 627bf0).
pub const LITERAL_NAME: Id = Id { low: 0x4F40_8CC9_262A_9E45, high: 0x9284_1558_9F6E_2459 };

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub entity: Id,
    pub profile: String,
    pub name: String,
    pub team: Option<Team>,
    pub stats: Stats,
}

/// A player's match totals; the client assigns them rather than adding them (S3 263bcd0).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub kills: i32,
    pub deaths: i32,
    /// Health removed from and lost to other players.
    pub damage: i32,
    pub damage_received: i32,
}

pub fn message(build: &Build, entry: &Entry, departed: bool, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    let stats = entry.stats != Stats::default();
    // Name, presence, team, departure and account identity; 0x40000 adds the statistics.
    w.u64(if stats { 0x4_001f } else { 0x1f });
    w.id(entry.entity);
    LocText { guid: LITERAL_NAME, text: &entry.name, line_version: 0 }.write(&mut w);
    w.int(0); // Present, rather than the constructor's Missing state (3).
    w.int(team::native(entry.team));
    w.boolean(departed);
    w.byte(2); // Native account identity represented as text.
    w.string(&entry.profile);
    if stats {
        let actions = &build.event_actions;
        let values = [(actions.kill, entry.stats.kills), (actions.death, entry.stats.deaths),
            (actions.damage, entry.stats.damage), (actions.damage_received, entry.stats.damage_received)];
        w.uint(values.len() as u32);
        for (action, value) in values {
            w.int(action);
            w.float(value as f32);
        }
    }
    w.into_message(build.events.match_player)
}

/// Sends changed entries, or all of them with `resend`.
pub fn sync(build: &Build, entries: Vec<Entry>, previous: &mut Vec<Entry>, resend: bool, ids: &mut IdTable) -> Vec<u8> {
    let mut frames = Vec::new();
    for departed in previous.iter().filter(|old| !entries.iter().any(|new| new.entity == old.entity)) {
        frames.extend(message(build, departed, true, ids));
    }
    for entry in &entries {
        if !resend && previous.contains(entry) { continue; }
        frames.extend(events::announce(build, ids, &[LITERAL_NAME, entry.entity]));
        frames.extend(message(build, entry, false, ids));
    }
    *previous = entries;
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::{season2, season3}, game::world::LOCAL_PLAYER, wire::Message};

    #[test]
    fn present_and_departed_players_match_both_native_codecs_and_validators() {
        let entry = Entry { entity: LOCAL_PLAYER, profile: "12345678-1234-5678-9012-345678901234".into(),
            name: "MatchPlayer".into(), team: Some(Team::Bravo), stats: Stats::default() };
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, LITERAL_NAME]);
        for (build, present, left) in [(season2(), fixture!("season2-match-player-present"), fixture!("season2-match-player-left")),
            (season3(), fixture!("season3-match-player-present"), fixture!("season3-match-player-left"))] {
            for (departed, expected) in [(false, present), (true, left)] {
                let packet = Message::parse(&message(build, &entry, departed, &ids)).unwrap();
                assert_eq!(packet.opcode, build.events.match_player);
                assert_eq!(packet.body, expected);
            }
        }
    }

    #[test]
    fn match_statistics_follow_the_identity_in_both_builds() {
        let entry = Entry { entity: LOCAL_PLAYER, profile: "12345678-1234-5678-9012-345678901234".into(),
            name: "MatchPlayer".into(), team: Some(Team::Bravo), stats: Stats { kills: 3, deaths: 1, damage: 287, damage_received: 100 } };
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, LITERAL_NAME]);
        for build in [season2(), season3()] {
            assert_eq!(Message::parse(&message(build, &entry, false, &ids)).unwrap().body, fixture!("match-player-stats-raw"));
        }
    }
}
