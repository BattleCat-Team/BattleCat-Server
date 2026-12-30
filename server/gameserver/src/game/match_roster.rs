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
    /// Whether the player's loadout and faction changes wait for the next respawn. The client's
    /// `DoesAgentRequireRespawnForEquipmentChange` reads it (record +260) and announces such changes;
    /// without an entry it assumes they wait.
    pub equipment_needs_respawn: bool,
    /// In a one-life mode, whether the player is out until the next round (record +217, read by
    /// `OrganizedPvP:GetPvPPlayerIsRespawnRestricted`); None in modes that respawn.
    pub respawn_restricted: Option<bool>,
    /// Round-trip latency in milliseconds (record +416, mask `0x100_0000`, read by `PlayerProfile:GetGameServerPing`).
    pub ping: u32,
    /// Whether the player uses a gamepad (record +408, mask `0x8_0000`, read by `PlayerProfile:GetPlatformIsInputGamepad`).
    pub gamepad: bool,
}

/// A player's match totals; the client assigns them rather than adding them (S3 263bcd0).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub kills: i32,
    /// Kills of people, not bots.
    pub player_kills: i32,
    pub deaths: i32,
    /// Health removed from and lost to other players.
    pub damage: i32,
    pub damage_received: i32,
    /// Kills of enemies this player damaged and another player finished.
    pub assists: i32,
    /// Match score from kills, streak bonuses and assists (`score_data.juice`).
    pub score: i32,
    pub longest_streak: i32,
    pub headshot_kills: i32,
    /// Kills of enemies who had just damaged a teammate.
    pub savior_kills: i32,
    /// Seconds spent pushing Escort's payload forward.
    pub escorting: i32,
    /// Seconds spent capturing/holding objectives (Domination, Occupy, Zone Control).
    pub capturing_time: i32,
    /// Seconds spent capturing in Zone Control (`LinearControlCapturingTime`).
    pub linear_capturing_time: i32,
    /// Zones or points captured.
    pub captures: i32,
    /// Seconds spent contesting objectives.
    pub contesting_time: i32,
    /// Enemy bounties collected in Hot Shot (`TrophyPickedUp` / `TokensCollected`).
    pub tokens_collected: i32,
    /// Allied bounties denied in Hot Shot (`TokenDenials`).
    pub token_denials: i32,
    /// Seconds spent as the Hot Shot (`TimeAsHighValueTarget`).
    pub time_as_hvt: i32,
    /// Total objective score earned (`GameModeObjectives`).
    pub objective_score: i32,
    pub offensive_kills: i32,
    /// Kills earned while defending an objective.
    pub defensive_kills: i32,
    /// Health restored by healing abilities and fields (`HealingDone`).
    pub healing_done: i32,
    /// Seconds survived during active play (`SurviveDuration`).
    pub survive_duration: i32,
}

pub fn message(build: &Build, entry: &Entry, departed: bool, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    let Stats { kills, deaths, damage, damage_received, assists, .. } = entry.stats;
    let stats = (kills, deaths, damage, damage_received) != (0, 0, 0, 0);
    // Name, presence, team, departure, account identity and the equipment respawn flag; 0x20 adds the respawn
    // restriction, 0x100 the scoreboard's assists (record +228, S3 `26502c0` stat 28), 0x40000 the statistics,
    // 0x100_0000 the game server ping (record +416, `PlayerProfile:GetGameServerPing`).
    // Fields follow the native serializer's order (S3 `266ca10`).
    w.u64(0x201f | if entry.respawn_restricted.is_some() { 0x20 } else { 0 } | if assists > 0 { 0x100 } else { 0 }
        | if stats { 0x4_0000 } else { 0 } | if entry.gamepad { 0x8_0000 } else { 0 } | if entry.ping > 0 { 0x100_0000 } else { 0 });
    w.id(entry.entity);
    LocText { guid: LITERAL_NAME, text: &entry.name, line_version: 0 }.write(&mut w);
    w.int(0); // Present, rather than the constructor's Missing state (3).
    w.int(team::native(entry.team));
    w.boolean(departed);
    w.byte(2); // Native account identity represented as text.
    w.string(&entry.profile);
    if let Some(restricted) = entry.respawn_restricted { w.boolean(restricted); }
    if assists > 0 { w.int(assists); }
    w.boolean(entry.equipment_needs_respawn);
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
    if entry.gamepad { w.boolean(true); }
    if entry.ping > 0 { w.uint(entry.ping); }
    w.into_message(build.events.match_player)
}

/// Links a party member to their soldier. The client looks its party entry up before the match roster (source 0 of
/// `74fed10`), and only this record gives that entry an agent; without it the scoreboard shows "Waiting for" and level 1
/// for the whole match. The client applies it to its party members only, so every player can be sent.
pub fn party_member(build: &Build, entity: Id, profile: &str, level: i32, ids: &IdTable) -> Vec<u8> {
    let Some(opcode) = build.events.party_member else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.u64(0x2010); // Player level and agent.
    w.byte(2); // Account identity as text, as in the roster.
    w.string(profile);
    w.int(level);
    w.id(entity);
    w.into_message(opcode)
}

/// The scoreboard's score for one player; the client assigns it.
pub fn score(build: &Build, entity: Id, score: i32, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.int(score);
    w.into_message(build.events.pvp_score)
}

/// Sends only changed fields when updating an existing roster entry.
/// Native handler `sub_7FF72D68BCD0` applies each bit independently and merges only the included stat entries.
fn diff_message(build: &Build, old: &Entry, entry: &Entry, ids: &IdTable) -> Vec<u8> {
    let actions = &build.event_actions;
    let mut changed_stats = Vec::with_capacity(4);
    if old.stats.kills != entry.stats.kills { changed_stats.push((actions.kill, entry.stats.kills)); }
    if old.stats.deaths != entry.stats.deaths { changed_stats.push((actions.death, entry.stats.deaths)); }
    if old.stats.damage != entry.stats.damage { changed_stats.push((actions.damage, entry.stats.damage)); }
    if old.stats.damage_received != entry.stats.damage_received {
        changed_stats.push((actions.damage_received, entry.stats.damage_received));
    }
    let name_changed = old.name != entry.name;
    let team_changed = old.team != entry.team;
    let profile_changed = old.profile != entry.profile;
    let respawn_changed = old.respawn_restricted != entry.respawn_restricted && entry.respawn_restricted.is_some();
    let assists_changed = old.stats.assists != entry.stats.assists;
    let equip_changed = old.equipment_needs_respawn != entry.equipment_needs_respawn;
    let gamepad_changed = old.gamepad != entry.gamepad;
    let ping_changed = old.ping != entry.ping;
    let mask = if name_changed { 0x1 } else { 0 }
        | if team_changed { 0x4 } else { 0 }
        | if profile_changed { 0x10 } else { 0 }
        | if respawn_changed { 0x20 } else { 0 }
        | if assists_changed { 0x100 } else { 0 }
        | if equip_changed { 0x2000 } else { 0 }
        | if !changed_stats.is_empty() { 0x4_0000 } else { 0 }
        | if gamepad_changed { 0x8_0000 } else { 0 }
        | if ping_changed { 0x100_0000 } else { 0 };
    if mask == 0 { return Vec::new(); }
    let mut w = Writer::with_ids(ids);
    w.u64(mask);
    w.id(entry.entity);
    if name_changed { LocText { guid: LITERAL_NAME, text: &entry.name, line_version: 0 }.write(&mut w); }
    if team_changed { w.int(team::native(entry.team)); }
    if profile_changed {
        w.byte(2);
        w.string(&entry.profile);
    }
    if respawn_changed && let Some(restricted) = entry.respawn_restricted { w.boolean(restricted); }
    if assists_changed { w.int(entry.stats.assists); }
    if equip_changed { w.boolean(entry.equipment_needs_respawn); }
    if !changed_stats.is_empty() {
        w.uint(changed_stats.len() as u32);
        for (action, value) in changed_stats {
            w.int(action);
            w.float(value as f32);
        }
    }
    if gamepad_changed { w.boolean(entry.gamepad); }
    if ping_changed { w.uint(entry.ping); }
    w.into_message(build.events.match_player)
}

/// Sends changed entries, or all of them with `resend`.
pub fn sync(build: &Build, entries: Vec<Entry>, previous: &mut Vec<Entry>, resend: bool, ids: &mut IdTable) -> Vec<u8> {
    let mut frames = Vec::new();
    for departed in previous.iter().filter(|old| !entries.iter().any(|new| new.entity == old.entity)) {
        frames.extend(message(build, departed, true, ids));
    }
    for entry in &entries {
        let old = previous.iter().find(|old| old.entity == entry.entity);
        if !resend && old == Some(entry) { continue; }
        frames.extend(events::announce(build, ids, &[LITERAL_NAME, entry.entity]));
        match (resend, old) {
            (false, Some(prev)) => frames.extend(diff_message(build, prev, entry, ids)),
            _ => frames.extend(message(build, entry, false, ids)),
        }
        if entry.stats.score != old.map_or(0, |old| old.stats.score) || resend && entry.stats.score != 0 {
            frames.extend(score(build, entry.entity, entry.stats.score, ids));
        }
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
            name: "MatchPlayer".into(), team: Some(Team::Bravo), stats: Stats::default(), equipment_needs_respawn: true, respawn_restricted: None, ping: 0, gamepad: false };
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
    fn a_party_record_carries_the_level_and_the_agent() {
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let packet = Message::parse(&party_member(season3(), LOCAL_PLAYER, "ab", 16, &ids)).unwrap();
        assert_eq!(packet.opcode, 29);
        assert_eq!(packet.body, [0x90, 0x40, 2, 2, b'a', b'b', 32, ids.index(LOCAL_PLAYER).unwrap() as u8]);
        assert!(party_member(season2(), LOCAL_PLAYER, "ab", 16, &ids).is_empty(), "the Season 2 event is not known");
    }

    #[test]
    fn the_respawn_restriction_follows_the_account_identity() {
        // The raw-ID forms decode natively with record +217 clear and set (build/check-zone-control-codec.py).
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, LITERAL_NAME]);
        for (restricted, expected) in [(None, fixture!("season3-match-player-present-raw")),
            (Some(true), fixture!("season3-match-player-restricted-raw"))] {
            let entry = Entry { entity: LOCAL_PLAYER, profile: "12345678-1234-5678-9012-345678901234".into(),
                name: "MatchPlayer".into(), team: Some(Team::Bravo), stats: Stats::default(), equipment_needs_respawn: true,
                respawn_restricted: restricted, ping: 0, gamepad: false };
            let body = Message::parse(&message(season3(), &entry, false, &ids)).unwrap().body;
            // The mask, then the entity and name IDs as indices 1 and 2.
            assert_eq!(&body[2..4], [1, 2]);
            let mut raw = Writer::default();
            raw.raw_id(LOCAL_PLAYER);
            raw.raw_id(LITERAL_NAME);
            assert_eq!([&body[..2], &raw.into_bytes(), &body[4..]].concat(), expected);
        }
    }

    #[test]
    fn assists_follow_the_identity_in_both_builds() {
        let entry = Entry { entity: LOCAL_PLAYER, profile: "12345678-1234-5678-9012-345678901234".into(),
            name: "MatchPlayer".into(), team: Some(Team::Bravo), stats: Stats { assists: 3, ..Stats::default() },
            equipment_needs_respawn: true, respawn_restricted: None, ping: 0, gamepad: false };
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, LITERAL_NAME]);
        for (build, expected) in [(season2(), fixture!("season2-match-player-assists")), (season3(), fixture!("season3-match-player-assists"))] {
            assert_eq!(Message::parse(&message(build, &entry, false, &ids)).unwrap().body, expected);
        }
    }

    #[test]
    fn a_changed_score_follows_the_entry_in_both_builds() {
        let entry = Entry { entity: LOCAL_PLAYER, profile: "12345678-1234-5678-9012-345678901234".into(),
            name: "MatchPlayer".into(), team: Some(Team::Bravo), stats: Stats::default(), equipment_needs_respawn: true, respawn_restricted: None, ping: 0, gamepad: false };
        let scored = Entry { stats: Stats { score: 1234, ..Stats::default() }, ..entry.clone() };
        for build in [season2(), season3()] {
            let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, LITERAL_NAME]);
            let opcodes = |frames: Vec<u8>| {
                let mut reader = crate::wire::FrameReader::default();
                reader.push(&frames);
                std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap().opcode).collect::<Vec<_>>()
            };
            let mut previous = Vec::new();
            assert!(!opcodes(sync(build, vec![entry.clone()], &mut previous, false, &mut ids)).contains(&build.events.pvp_score));
            assert!(opcodes(sync(build, vec![scored.clone()], &mut previous, false, &mut ids)).contains(&build.events.pvp_score));
            // Agent, then the zigzag-encoded score: 1234 is 2468.
            let body = Message::parse(&score(build, LOCAL_PLAYER, 1234, &ids)).unwrap().body;
            assert!(body.ends_with(&[0xa4, 0x13]));
        }
    }

    #[test]
    fn match_statistics_follow_the_identity_in_both_builds() {
        let entry = Entry { entity: LOCAL_PLAYER, profile: "12345678-1234-5678-9012-345678901234".into(),
            name: "MatchPlayer".into(), team: Some(Team::Bravo), stats: Stats { kills: 3, deaths: 1, damage: 287, damage_received: 100, ..Stats::default() },
            equipment_needs_respawn: true, respawn_restricted: None, ping: 0, gamepad: false };
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, LITERAL_NAME]);
        for build in [season2(), season3()] {
            assert_eq!(Message::parse(&message(build, &entry, false, &ids)).unwrap().body, fixture!("match-player-stats-raw"));
        }
    }

    #[test]
    fn ping_uses_bit_24_in_full_and_diff_messages() {
        let base = Entry { entity: LOCAL_PLAYER, profile: "12345678-1234-5678-9012-345678901234".into(),
            name: "MatchPlayer".into(), team: Some(Team::Bravo), stats: Stats::default(),
            equipment_needs_respawn: true, respawn_restricted: None, ping: 0, gamepad: false };
        let with_ping = Entry { ping: 42, ..base.clone() };
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, LITERAL_NAME]);
        let diff = Message::parse(&diff_message(season3(), &base, &with_ping, &ids)).unwrap();
        let mut reader = crate::wire::Reader::new(&diff.body);
        assert_eq!(reader.u64().unwrap(), 0x100_0000);
        assert_eq!(reader.uint().unwrap(), ids.index(LOCAL_PLAYER).unwrap());
        assert_eq!(reader.uint().unwrap(), 42);
        assert!(reader.finish().is_ok());

        let full = Message::parse(&message(season3(), &with_ping, false, &ids)).unwrap();
        let mut reader = crate::wire::Reader::new(&full.body);
        assert_eq!(reader.u64().unwrap() & 0x100_0000, 0x100_0000);
        assert_eq!(*full.body.last().unwrap(), 42);
    }

    #[test]
    fn a_changed_input_device_goes_out_both_ways() {
        let mouse = Entry { entity: LOCAL_PLAYER, profile: "12345678-1234-5678-9012-345678901234".into(),
            name: "MatchPlayer".into(), team: Some(Team::Bravo), stats: Stats::default(),
            equipment_needs_respawn: true, respawn_restricted: None, ping: 42, gamepad: false };
        let gamepad = Entry { gamepad: true, ..mouse.clone() };
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, LITERAL_NAME]);
        for (old, new) in [(&mouse, &gamepad), (&gamepad, &mouse)] {
            let diff = Message::parse(&diff_message(season3(), old, new, &ids)).unwrap();
            let mut reader = crate::wire::Reader::new(&diff.body);
            assert_eq!(reader.u64().unwrap(), 0x8_0000);
            assert_eq!(reader.uint().unwrap(), ids.index(LOCAL_PLAYER).unwrap());
            assert_eq!(reader.boolean().unwrap(), new.gamepad);
            assert!(reader.finish().is_ok());
        }
        // In a full record it comes before the ping.
        let full = Message::parse(&message(season3(), &gamepad, false, &ids)).unwrap();
        assert_eq!(crate::wire::Reader::new(&full.body).u64().unwrap() & 0x108_0000, 0x108_0000);
        assert_eq!(*full.body.last().unwrap(), 42);
    }
}
