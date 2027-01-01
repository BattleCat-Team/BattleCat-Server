//! WorldInfo: the world the client loads and the local player it constructs.

use crate::build::{Build, WorldInfoLayout};
use crate::wire::{Id, IdTable, Writer};

use super::world::LocalPlayer;
use super::loadout::{self, CustomLoadout, LoadoutId};

/// IDs WorldInfo references, in announcement order.
pub fn ids(build: &Build, map: Id, player: &LocalPlayer) -> Vec<Id> {
    let mut ids = vec![Id::NULL, map, player.entity];
    if build.player_profile != Id::NULL {
        ids.push(build.player_profile);
    }
    if player.environment != Id::NULL { ids.push(player.environment); }
    if player.identity.is_some() { ids.push(super::match_roster::LITERAL_NAME); }
    if let Some(LoadoutId::Preset(preset)) = player.selected_loadout { ids.push(preset); }
    ids.extend(player.prestige_history.iter().map(|run| run.track));
    ids
}

pub fn event(build: &Build, map: Id, player: &LocalPlayer, menu: bool, loadouts: &[CustomLoadout], ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    body(&mut w, &build.world_info, map, player, build.player_profile, menu, loadouts);
    w.empties(3);
    w.into_message(build.events.world_info)
}

/// Field comments are Season 3 struct offsets (event +16); the layout holds build differences.
fn body(w: &mut Writer, layout: &WorldInfoLayout, map: Id, player: &LocalPlayer, profile: Id, menu: bool, loadouts: &[CustomLoadout]) {
    w.id(map); // +8 map ID, compared with the level's map descriptor
    w.uint(0); // +24
    w.int(-2); // +28 (reset value -2)
    w.int(0); // +32, must be < 256 (validator 246dab0)
    let xp_cfg = &super::progression::config().player_xp;
    for index in 0..layout.int_array_len {
        let value = if index == xp_cfg.xp_type_index {
            player.player_level
        } else if index == xp_cfg.prestige_xp_type_index {
            player.prestige_level
        } else {
            0
        };
        w.int(value); // +36..+208, level per XPTypes (Season 3: 43 entries; index 8 = BattleCatXP)
    }
    for index in 0..layout.int_array_len {
        let value = if index == xp_cfg.xp_type_index {
            player.player_xp
        } else if index == xp_cfg.prestige_xp_type_index {
            player.prestige_xp
        } else {
            0
        };
        w.int(value); // +208..+380, XP per XPTypes (Season 3: 43 entries; index 8 = BattleCatXP)
    }
    w.empty(); // +384
    w.boolean(false); // +400
    w.empties(2); // +408, +424
    // +440, read by `Prestige:GetPrestigeTrackHistoricalStats` (S3 `1101120`): track, start and finish, 0 for none.
    w.uint(u32::try_from(player.prestige_history.len()).expect("Prestige tracks"));
    for run in player.prestige_history {
        w.id(run.track);
        for date in [run.started_at, run.finished_at] { w.uint(if date == 0 { 0 } else { super::zone_control::packed_utc(date) }); }
    }
    w.uint(0); // +456
    w.empty(); // +464 (25ce2e0)
    w.empty(); // +488 (25ce2e0)
    // Applied during player construction, before PlayerReady and subsequent health snapshots.
    w.int(player.initial_health); // S3 +512, S2 +400: current health
    w.int(0); // +516
    let spawn = player.initial_spawn.unwrap_or(crate::content::Spawn { position: [0.0; 3], angle: 0.0 });
    // S3 fa2180 copies event +552/+564 into the initial player transform.
    for coordinate in spawn.position {
        w.float(coordinate); // +536 vector, must be finite
    }
    w.float(spawn.angle); // +548 heading, must be finite
    w.id(if player.identity.is_some() { super::match_roster::LITERAL_NAME } else { Id::NULL }); // +552
    w.string(player.identity.map_or("", |p| p.name.as_str())); // +568
    w.int(0); // +824
    w.id(Id::NULL); // +832
    w.string(""); // +848
    w.int(0); // +1104
    w.string(player.archetype); // +1108 local player archetype name
    w.id(profile); // S3 +1368 / S2 +1256: Player archetype; separate from class name.
    w.boolean(false); // +1384
    w.empty(); // +1392
    w.id(player.entity); // +1408 local player entity ID
    w.uint(0); // +1424 (22493e0)
    if layout.byte_1440 {
        w.byte(0xff); // +1440 (2247fd0, reset value -1)
    }
    if let Some(identity) = player.identity {
        w.raw(&super::remote_player::profile_key(&identity.profile).expect("admitted player UUID")); // +1456
        w.byte(2); // +1472 native account identity as text.
        w.string(&identity.profile);
    } else {
        w.raw(&[0; 16]);
        w.uint(0);
        w.uint(0);
    }
    w.int(1); // +1536 (reset value 1; native 184b20 zigzag serializer)
    w.raw(&[0; 16]); // +1540
    w.empties(13); // +1560 .. +1752
    w.empty(); // +1768
    w.boolean(false); // +1829
    // S3 1ac1990 / S2 2dcc300 copy this flag into the native IsInPvP state.
    w.boolean(!menu); // S3 +1851 / S2 +1723
    w.int(super::team::native(player.team)); // +1852 (native 184b20 zigzag serializer)
    w.boolean(player.joins_in_progress); // +1856, the agent's pending join in progress (S3 agent +586)
    w.id(player.environment); // +1784 environment preset
    w.id(Id::NULL); // +1800
    w.int(0); // +1816
    w.int(0); // +1820
    w.uint(player.time_of_day.unwrap_or(0)); // +1824, environment time in seconds.
    w.boolean(player.time_of_day.is_some()); // +1828, apply explicit environment time.
    w.boolean(false); // +1830
    w.boolean(false); // +1831
    w.float(0.0); // +1832
    w.boolean(false); // +1836
    w.float(0.0); // +1840
    w.u16(0); // +1844
    w.u16(0); // +1846
    w.u16(0); // +1848
    w.boolean(false); // +1850
    w.boolean(false); // +1857
    w.boolean(false); // +1858
    // The menu flag needs the client's -worldservermenu option to preserve the frontend UI.
    w.boolean(menu); // +1859
    w.id(Id::NULL); // +1864 (25c6c60): ID,
    w.empty(); //   entries
    w.empty(); // +1904
    w.int(i32::try_from(layout.id_array_len).expect("ID array length")); // +1920 (reset value: the length)
    for _ in 0..3 * layout.id_array_len {
        w.id(Id::NULL); // +1928..+3416, three ID arrays (Season 3: 31 each)
    }
    w.empty(); // +3416
    // Full profile entries initialize the custom slots and their selectable UIDs. Op 1
    // alone creates slots with null UIDs; op 5/6 deliberately preserve that null UID.
    w.uint(u32::try_from(loadouts.len()).expect("custom loadout count")); // S3 +3432, standard category
    for (index, entry) in loadouts.iter().enumerate() {
        loadout::write_entry(w, entry, loadout::custom_id(index));
    }
    w.empties(layout.collections_3432 - 1); // Other custom categories.
    // The last equipped loadout (+3496 custom flag, +3500 category, +3504 custom UID, +3520 preset UID).
    // The agent copies it (`18af3c0`); the loadout menu opens on its tab, presets when none is custom.
    match player.selected_loadout {
        Some(LoadoutId::Custom(index)) => {
            w.boolean(true);
            w.int(loadout::STANDARD);
            w.id(loadout::custom_id(index));
            w.id(Id::NULL);
        }
        selected => {
            w.boolean(false);
            w.int(layout.int_3500); // Reset value: no custom category (native 184b20 zigzag serializer).
            w.id(Id::NULL);
            w.id(match selected { Some(LoadoutId::Preset(id)) => id, _ => Id::NULL });
        }
    }
    w.empty(); // +3536
    w.empty(); // +3552
    w.boolean(false); // +3568 (1a737e0): enabled (false: no payload)
    w.boolean(false); //   flag
    w.int(0); //   int
    w.int(0); //   int
    w.id(Id::NULL); // +3680
    w.empty(); // +3696
    w.empty(); // +3712
    w.boolean(false); // +3728
    w.string(""); // +3736
    // Serialize the revision even for an empty collection or all following fields shift.
    w.empty();
    w.int(0);
    w.empty(); // +3800 (2432000): entries,
    w.empty(); //   entries,
    w.uint(0); //   uint,
    // Reset timestamps use the six-component format, not empty strings.
    w.string("0000-00-00-00-00-00");
    w.string("0000-00-00-00-00-00");
    w.id(Id::NULL); //   ID
    w.uint(0); // +3888
    w.empty(); // +3896
    w.empty(); // +3928
    w.empty(); // +3944
    w.int(0); // +520
    w.empty(); // +3912
    w.empty(); // +3960
    w.empty(); // +3976
    w.empty(); // +3992
    feature_rollout(w, layout, menu, player.rewards_track); // S3 +4008 / S2 +3240
    // +4480: the custom playlist, which the search after a match repeats (`1cacb40`).
    w.uint(u32::try_from(player.custom_playlists.len()).expect("custom playlist count"));
    for &playlist in player.custom_playlists { w.id(playlist); }
    w.boolean(false); // +4496
    for _ in 0..3 {
        w.id(Id::NULL); // +4504, +4520, +4536
    }
    for _ in 0..11 {
        w.id(Id::NULL); // +4552..+4728, arrays of 8 and 3 IDs
    }
    w.empty(); // +4728
    w.empty(); // +4744
    w.empty(); // +4760
    w.boolean(false); // +4776
    w.id(Id::NULL); // +4784 (2177eb0): ID,
    w.empties(3); //   +24 (1191fc0)
    w.empties(3); //   +80 (1192000)
    if layout.member_4784_third_part {
        w.empties(4); //   +136 (1847cb0): collections,
        w.boolean(false); //   bool,
        w.int(0); //   int
    }
    w.empty(); // +5000
    match_settings(w, layout.match_settings_extra_fields, player.predict_health); // +5016
    w.string(""); // +5336
    w.int(0); // +5352
    if layout.map_5360 {
        w.empty(); // +5360
    }
}

/// S3 (value, type) lists read by the client's weapon and character mastery accessors.
const WEAPON_MASTERY_TIER_COLLECTION: usize = 15;
const CHARACTER_MASTERY_TIER_COLLECTION: usize = 16;

/// The local player's record update (S3 event 477, handler `17fc560` -> `2263a40`). It replaces the
/// whole record the client first copies from WorldInfo's feature rollout, so it repeats those switches
/// and adds the mastery tiers; the codec (`2177e00`) ends with two packed bools.
pub fn player_record(build: &Build, menu: bool, rewards_track: bool) -> Vec<u8> {
    let Some(opcode) = build.events.player_record else { return Vec::new(); };
    let mut w = Writer::default();
    rollout_record(&mut w, &build.world_info, menu, rewards_track, true);
    w.boolean(false);
    w.boolean(false);
    w.into_message(opcode)
}

// Current world switches override the UbiServices base values.
fn feature_rollout(w: &mut Writer, layout: &WorldInfoLayout, menu: bool, rewards_track: bool) {
    rollout_record(w, layout, menu, rewards_track, false);
}

fn rollout_record(w: &mut Writer, layout: &WorldInfoLayout, menu: bool, rewards_track: bool, mastery_tiers: bool) {
    // KillSwitchState: Missing 0, Enabled 1, Disabled 2, Hidden 3; ZigZag in both native codecs.
    let switches: Vec<(&String, i32)> = if menu {
        let track: &[String] = if rewards_track { &layout.rewards_track_switches } else { &[] };
        layout.menu_switches.iter().chain(&layout.enabled_switches).chain(track).map(|switch| (switch, 1))
            .chain(layout.menu_hidden_switches.iter().filter(|switch| !track.contains(switch)).map(|switch| (switch, 3))).collect()
    } else {
        layout.enabled_switches.iter().map(|switch| (switch, 1))
            .chain(layout.game_disabled_switches.iter().map(|switch| (switch, 2))).collect()
    };
    w.string(""); // Configuration name.
    w.uint(switches.len() as u32); // First collection: switch name -> KillSwitchState.
    for (switch, state) in switches {
        w.string(switch);
        w.int(state);
    }
    for collection in 1..layout.collections_4008 {
        let tier = match collection {
            WEAPON_MASTERY_TIER_COLLECTION if mastery_tiers => Some(crate::game::progression::WEAPON_MASTERY_TIER),
            CHARACTER_MASTERY_TIER_COLLECTION if mastery_tiers => Some(crate::game::progression::CHARACTER_MASTERY_TIER),
            _ => None,
        };
        if let Some(tier) = tier {
            w.uint(1);
            w.int(tier);
            w.int(1);
        } else {
            w.uint(0);
        }
    }
}

fn match_settings(w: &mut Writer, extra_fields: bool, predict_health: bool) {
    // The runtime expects constructor defaults, including the two nonempty curves, not an all-zero ruleset.
    w.float(60.0); // +8
    if extra_fields {
        w.u16(2); // +16
        w.u16(5); // +18
        w.u16(4); // +20
        w.u16(6); // +22
    }
    w.float(3.0); // +24
    w.float(0.0); // +28
    w.int(80); // +32
    w.int(200); // +36
    w.int(80); // +40
    w.int(40); // +44
    w.float(1.5); // +48
    w.int(500); // +52
    w.int(500); // +56
    w.float(2.0); // +60
    w.float(1.0); // +64
    w.int(100); // +68
    w.int(250); // +72
    w.float(1.1); // +76
    w.float(0.2); // +80
    w.float(1.1); // +84
    w.boolean(true); // +88
    curve(w, &[(70, 1.1), (120, 1.2)]); // +96
    curve(w, &[(70, 1.1), (120, 1.2), (300, 1.5)]); // +112
    w.int(16); // +184
    w.int(5000); // +188
    w.int(5000); // +192
    w.int(200); // +196
    w.int(300); // +200
    w.int(3); // +204
    w.int(1); // +208
    w.float(50.0); // +212
    w.int(120); // +220
    w.float(0.7); // +224
    w.float(42.0); // +228
    w.float(0.75); // +232
    w.float(0.3); // +236
    w.float(0.000_025); // +252 (936490775)
    w.float(0.000_025); // +256
    w.boolean(true); // +260
    w.boolean(true); // +261
    w.int(120); // +264
    w.int(120); // +268
    w.boolean(false); // +284
    for offset in 285..=292 {
        // Native local health snapshots are ignored at +288 when prediction is enabled.
        w.boolean(offset != 288 || predict_health);
    }
    if extra_fields {
        w.boolean(false); // +308
    }
}

fn curve(w: &mut Writer, points: &[(i32, f32)]) {
    w.uint(u32::try_from(points.len()).expect("curve length"));
    for &(key, value) in points {
        w.uint(u32::try_from(key).expect("non-negative curve key"));
        w.float(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::all;
    use crate::game::world::{World, WorldKind};
    use crate::wire::{Message, Reader};

    fn world(kind: WorldKind) -> World {
        World { kind, map: crate::content::get().map("ubermap_alpha").unwrap() }
    }

    fn table(build: &Build, world: &World) -> IdTable {
        let mut ids = IdTable::default();
        ids.add(&super::ids(build, world.map, &world.player(build)));
        ids
    }

    #[test]
    fn prestige_history_reaches_the_client_with_unknown_dates_as_zero() {
        use crate::backend::PrestigeRun;
        let track = Id { low: 0x1122_3344_5566_7788, high: 0x99AA_BBCC_DDEE_FF00 };
        let history = [PrestigeRun { track, started_at: 1_798_761_600, finished_at: 0 }];
        for build in all() {
            let world = world(WorldKind::Menu);
            let player = LocalPlayer { prestige_history: &history, ..world.player(build) };
            assert!(super::ids(build, world.map, &player).contains(&track));
            let mut ids = table(build, &world);
            ids.add(&[track]);
            let mut expected = Writer::with_ids(&ids);
            expected.uint(1);
            expected.id(track);
            expected.uint(crate::game::zone_control::packed_utc(1_798_761_600));
            expected.uint(0);
            let expected = expected.into_message(build.events.world_info);
            let expected = Message::parse(&expected).unwrap().body.to_vec();
            let packet = event(build, world.map, &player, true, &[], &ids);
            assert!(packet.windows(expected.len()).any(|bytes| bytes == expected));
        }
    }

    #[test]
    fn gameplay_health_snapshots_reach_the_hud_independently_of_the_spawn() {
        for build in all() {
            for kind in [WorldKind::Match, WorldKind::Practice] {
                let world = world(kind);
                let mut player = world.player(build);
                assert!(!player.predict_health);
                player.initial_spawn = None;
                let ids = table(build, &world);
                let authoritative = event(build, world.map, &player, false, &[], &ids);
                player.predict_health = true;
                let predicted = event(build, world.map, &player, false, &[], &ids);
                let changes: Vec<_> = predicted.iter().zip(&authoritative).filter(|(before, after)| before != after).collect();
                assert_eq!(predicted.len(), authoritative.len());
                assert_eq!(changes.len(), 1);
                let bit = match build.codec { crate::build::Codec::Season2 => 2, crate::build::Codec::Season3 => 3 };
                assert_eq!(changes[0].0 ^ changes[0].1, 1 << bit);
                assert!(changes[0].0 & (1 << bit) != 0);
            }
        }
    }

    #[test]
    fn world_info_initializes_team_membership_before_the_player_is_ready() {
        use crate::game::team::{self, Team};
        for build in all() {
            let world = world(WorldKind::Practice);
            for assigned in [Some(Team::Alpha), Some(Team::Bravo), None] {
                let player = LocalPlayer { team: assigned, ..world.player(build) };
                let packet = Message::parse(&event(build, world.map, &player, false, &[], &table(build, &world))).unwrap();
                let mut r = Reader::new(&packet.body);
                for _ in 0..5 + 2 * build.world_info.int_array_len { r.varint().unwrap(); }
                r.byte().unwrap(); // Shared bool byte, including IsInPvP.
                for _ in 0..8 { r.varint().unwrap(); }
                r.bytes(16).unwrap(); // Spawn transform.
                for _ in 0..6 { r.varint().unwrap(); }
                assert_eq!(r.string(16).unwrap(), "soldier");
                for _ in 0..4 { r.varint().unwrap(); } // Profile, collection, entity, state.
                if build.world_info.byte_1440 { assert_eq!(r.byte().unwrap(), 0xff); }
                r.bytes(16).unwrap();
                assert_eq!(r.uint().unwrap(), 0); assert_eq!(r.uint().unwrap(), 0);
                assert_eq!(r.int().unwrap(), 1);
                r.bytes(16).unwrap();
                for _ in 0..14 { assert_eq!(r.uint().unwrap(), 0); }
                assert_eq!(r.int().unwrap(), team::native(assigned), "S2 +1724 / S3 +1852");
            }
        }
    }

    #[test]
    fn worlds_initialize_health_and_the_build_specific_start_transform() {
        for build in all() {
            for (kind, menu) in [(WorldKind::Menu, true), (WorldKind::Match, false), (WorldKind::Practice, false)] {
                let world = world(kind);
                let packet = Message::parse(&event(build, world.map, &world.player(build), menu, &[], &table(build, &world))).unwrap();
                let mut r = Reader::new(&packet.body);
                // Decode the native prefix through S3 event+528 / S2 event+416.
                for _ in 0..4 + 2 * build.world_info.int_array_len {
                    r.varint().unwrap();
                }
                assert_eq!(r.varint().unwrap(), 0); // Empty +384 collection.
                // The serializer shares this bool byte across later fields;
                // IsInPvP is bit 3 (S3 struct +1851 / S2 struct +1723).
                let world_flags = r.byte().unwrap();
                assert_eq!(world_flags & 8 != 0, !menu);
                for _ in 0..6 {
                    assert_eq!(r.varint().unwrap(), 0); // Three empty collections, uint, two empty collections.
                }
                assert_eq!(r.int().unwrap(), 100);
                assert_eq!(r.varint().unwrap(), 0); // Independent secondary resource.
                let spawn = if kind == WorldKind::Practice && build.codec == crate::build::Codec::Season3 {
                    crate::content::get().practice_zone.spawn
                } else {
                    crate::content::Spawn { position: [0.0; 3], angle: 0.0 }
                };
                assert_eq!([r.f32().unwrap(), r.f32().unwrap(), r.f32().unwrap()], spawn.position);
                assert_eq!(r.f32().unwrap(), spawn.angle);
            }
        }
    }

    #[test]
    fn the_player_profile_is_announced_and_selected() {
        for build in all() {
            let world = world(WorldKind::Practice);
            let ids = table(build, &world);
            let announced = super::ids(build, world.map, &world.player(build));
            assert_eq!(announced.contains(&crate::build::season2().player_profile), build.player_profile != Id::NULL);
            let packet = Message::parse(&event(build, world.map, &world.player(build), false, &[], &ids)).unwrap();
            let mut r = Reader::new(&packet.body);
            for _ in 0..4 + 2 * build.world_info.int_array_len {
                r.varint().unwrap();
            }
            r.varint().unwrap(); // Collection before the shared flag byte.
            r.byte().unwrap();
            for _ in 0..8 {
                r.varint().unwrap(); // Collections and two health fields.
            }
            r.bytes(16).unwrap(); // Position and heading.
            for _ in 0..6 {
                assert_eq!(r.varint().unwrap(), 0); // Two empty graph parameters.
            }
            assert_eq!(r.string(16).unwrap(), "soldier");
            assert_eq!(r.varint().unwrap(), u64::from(ids.index(build.player_profile).unwrap()));
        }
    }

    #[test]
    fn menu_feature_rollout_matches_both_native_codecs() {
        for (build, expected) in [
            (&crate::build::season2(), fixture!("season2-menu-feature-rollout")),
            (&crate::build::season3(), fixture!("season3-menu-feature-rollout")),
        ] {
            let mut w = Writer::default();
            feature_rollout(&mut w, &build.world_info, true, false);
            assert_eq!(w.into_bytes(), expected);
        }
    }

    #[test]
    fn player_record_repeats_the_menu_switches_and_adds_the_mastery_tiers() {
        let build = crate::build::season3();
        let mut frames = crate::wire::FrameReader::default();
        frames.push(&player_record(&build, true, false));
        let message = crate::wire::Message::parse(&frames.next_frame().unwrap().unwrap()).unwrap();
        assert_eq!(message.opcode, 477);
        let native = fixture!("season3-menu-feature-rollout");
        let mut r = Reader::new(&native);
        r.string(64).unwrap();
        for _ in 0..r.uint().unwrap() {
            r.string(128).unwrap();
            r.int().unwrap();
        }
        let at = r.position() + 14;
        let mut expected = native[..at].to_vec();
        expected.extend([1, 14, 2, 1, 6, 2]); // Collections 15 and 16 carry (7, 1) and (3, 1).
        expected.extend_from_slice(&native[at + 2..]);
        expected.push(0); // Two false flags share a byte.
        assert_eq!(message.body, expected);
        assert!(player_record(&crate::build::season2(), true, false).is_empty());
    }

    #[test]
    fn a_rewards_track_shows_the_battle_pass_screen_in_the_menu_only() {
        let build = crate::build::season3();
        let states = |menu, track| {
            let mut w = Writer::default();
            feature_rollout(&mut w, &build.world_info, menu, track);
            let bytes = w.into_bytes();
            let mut r = Reader::new(&bytes);
            r.string(64).unwrap();
            let switches: Vec<(String, i32)> = (0..r.uint().unwrap()).map(|_| (r.string(128).unwrap().to_owned(), r.int().unwrap())).collect();
            ["battlePass", "battlepassAsRewardsTrack"].map(|name| {
                let found: Vec<i32> = switches.iter().filter(|(switch, _)| switch == name).map(|&(_, state)| state).collect();
                assert!(found.len() < 2, "{name} is sent once");
                found.first().copied()
            })
        };
        assert_eq!(states(true, true), [Some(1), Some(1)]);
        assert_eq!(states(true, false), [Some(3), None]);
        assert_eq!(states(false, true), [None, None]);
        assert!(crate::build::season2().world_info.rewards_track_switches.is_empty());
    }

    #[test]
    fn gameplay_keeps_ownership_checks_and_the_native_disabled_switches() {
        fn switches(bytes: &[u8], collections: usize) -> std::collections::BTreeMap<String, i32> {
            let mut r = Reader::new(bytes);
            assert_eq!(r.string(64).unwrap(), "");
            let mut switches = std::collections::BTreeMap::new();
            for _ in 0..r.uint().unwrap() {
                let name = r.string(128).unwrap().to_owned();
                let state = r.int().unwrap();
                assert!(switches.insert(name, state).is_none());
            }
            for _ in 1..collections {
                assert_eq!(r.uint().unwrap(), 0);
            }
            r.finish().unwrap();
            switches
        }
        for (build, menu, game) in [
            (&crate::build::season2(), fixture!("season2-menu-feature-rollout"), fixture!("season2-game-feature-rollout")),
            (&crate::build::season3(), fixture!("season3-menu-feature-rollout"), fixture!("season3-game-feature-rollout")),
        ] {
            let collections = build.world_info.collections_4008;
            let mut expected = switches(&game, collections);
            expected.extend(switches(&menu, collections).into_iter().filter(|(name, _)| build.world_info.enabled_switches.contains(name)));
            assert_eq!(expected["validateStoreItemOwnership"], 1);
            assert_eq!(expected["textChat"], 1, "IsTextChatAllowed reads the current world's switch");
            assert_eq!(expected["validateStoreItemOwnership_WeaponsAndAttachments"], 1);
            assert_eq!(expected["kickAFK"], 2);
            let mut w = Writer::default();
            feature_rollout(&mut w, &build.world_info, false, false);
            assert_eq!(switches(&w.into_bytes(), collections), expected);
        }
    }

    #[test]
    fn world_info_initializes_custom_slots_with_the_native_profile_list() {
        let native = fixture!("custom-loadout-list-raw");
        for build in all() {
            let world = world(WorldKind::Practice);
            let loadouts = vec![CustomLoadout::new(&build.custom_loadouts.default); build.custom_loadouts.count];
            let encode = |entries: &[CustomLoadout]| {
                let mut w = Writer::default();
                body(&mut w, &build.world_info, world.map, &world.player(build), build.player_profile, false, entries);
                w.into_bytes()
            };
            let empty = encode(&[]);
            let full = encode(&loadouts);
            let at = full.windows(native.len()).position(|bytes| bytes == native).expect("original native list bytes");
            assert_eq!(full[..at], empty[..at]);
            assert_eq!(empty[at], 0, "the previously empty standard category");
            assert_eq!(full[at + native.len()..], empty[at + 1..], "other WorldInfo fields retain their bytes");
            let announced = loadout::ids(&loadouts);
            for index in 0..loadouts.len() {
                assert!(announced.contains(&loadout::custom_id(index)));
            }
        }
    }

    #[test]
    fn world_info_is_one_frame_using_table_indices() {
        for build in all() {
            let world = world(WorldKind::Match);
            let packet = Message::parse(&event(build, world.map, &world.player(build), false, &[], &table(build, &world))).unwrap();
            assert_eq!(packet.opcode, build.events.world_info);
            assert!(!packet.control);
            assert_eq!(packet.body[0], 1, "map index");
        }
    }
}
