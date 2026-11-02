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
}

pub fn message(build: &Build, entry: &Entry, departed: bool, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.u64(0x1f); // Name, presence, team, departure and account identity.
    w.id(entry.entity);
    LocText { guid: LITERAL_NAME, text: &entry.name, line_version: 0 }.write(&mut w);
    w.int(0); // Present, rather than the constructor's Missing state (3).
    w.int(team::native(entry.team));
    w.boolean(departed);
    w.byte(2); // Native account identity represented as text.
    w.string(&entry.profile);
    w.into_message(build.events.match_player)
}

pub fn sync(build: &Build, entries: Vec<Entry>, previous: &mut Vec<Entry>, ids: &mut IdTable) -> Vec<u8> {
    let mut frames = Vec::new();
    for departed in previous.iter().filter(|old| !entries.iter().any(|new| new.entity == old.entity)) {
        frames.extend(message(build, departed, true, ids));
    }
    for entry in &entries {
        if previous.contains(entry) { continue; }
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
            name: "MatchPlayer".into(), team: Some(Team::Bravo) };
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
}
