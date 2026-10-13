//! Runtime event opcodes are build-specific registry delimiters; server events use stream 2.

use crate::build::{Build, WorldInfoLayout};
use crate::protocol;
use crate::serializer::{Id, IdTable, Writer};

pub fn enter_world(build: &Build) -> Vec<u8> {
    protocol::message(build.events.enter_world, &[])
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExitAfterlife {
    pub agent: Id,
    pub position: [f32; 3],
    pub angle: f32,
    pub value: i32,
    pub kind: i32,
    pub other: Id,
    pub first: u64,
    pub second: u64,
}

impl ExitAfterlife {
    pub fn parse(body: &[u8]) -> anyhow::Result<Self> {
        let mut r = protocol::Reader::new(body);
        let id = |r: &mut protocol::Reader| -> anyhow::Result<Id> {
            let high = r.varint()?;
            Ok(Id { high, low: r.varint()? })
        };
        let agent = id(&mut r)?;
        let position = [r.f32()?, r.f32()?, r.f32()?];
        let angle = r.f32()?;
        let int = |r: &mut protocol::Reader| -> anyhow::Result<i32> {
            let encoded = u32::try_from(r.varint()?)?;
            Ok(((encoded >> 1) as i32) ^ -((encoded & 1) as i32))
        };
        let value = int(&mut r)?;
        let kind = int(&mut r)?;
        let other = id(&mut r)?;
        let event = Self { agent, position, angle, value, kind, other, first: r.varint()?, second: r.varint()? };
        r.finish()?;
        Ok(event)
    }

    pub fn message(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.id(self.agent);
        for coordinate in self.position {
            w.float(coordinate);
        }
        w.float(self.angle);
        w.int(self.value);
        w.int(self.kind);
        w.id(self.other);
        w.u64(self.first);
        w.u64(self.second);
        protocol::message(build.events.exit_afterlife, &w.into_bytes())
    }
}

/// ID-table events contain raw IDs and must precede events using their indices.
pub fn id_table(build: &Build, ids: &[Id]) -> Vec<u8> {
    let mut w = Writer::default();
    w.uint(0);
    w.uint(u32::try_from(ids.len()).expect("ID count"));
    for &id in ids {
        w.raw_id(id);
    }
    protocol::message(build.events.id_table, &w.into_bytes())
}

#[derive(Debug, Clone, Copy)]
pub struct LocalPlayer<'a> {
    pub entity: Id,
    pub archetype: &'a str,
    pub predict_health: bool,
    pub initial_health: i32,
}

impl LocalPlayer<'_> {
    pub const DEFAULT: LocalPlayer<'static> = LocalPlayer {
        entity: Id { low: 1, high: 0x0000_0001_0000_0000 },
        archetype: "soldier",
        predict_health: true,
        // The frontend also constructs a player; zero health starts a Dead camera
        // beneath the menu camera which can survive the subsequent world switch.
        initial_health: 100,
    };

    pub const TRAINING: LocalPlayer<'static> = LocalPlayer {
        predict_health: false,
        ..Self::DEFAULT
    };
}

// Loaded S2 archetype registry (GameResource +128), entry named "Player".
// 24277a0 resolves WorldInfo struct +1256 through 1868b80; a null ID yields no profile.
const SEASON2_PLAYER_PROFILE: Id = Id { low: 0x6994_C4B6_5346_99A6, high: 0x0000_0013_72FE_B686 };

fn player_profile(build: &Build) -> Id {
    if build.app_build_id == "s02_65" { SEASON2_PLAYER_PROFILE } else { Id::NULL }
}

pub fn world_info_ids(build: &Build, map: Id, player: &LocalPlayer) -> Vec<Id> {
    let mut ids = vec![Id::NULL, map, player.entity];
    if player_profile(build) != Id::NULL { ids.push(player_profile(build)); }
    ids
}

pub const MAPS: &[(&str, &str)] = &[
    ("level_frontend", "7818B682561BE256000007B8A06F30C6"),
    ("bc_frontend", "4F163D6C5F4EF4320002F198D055DBDC"),
    ("ubermap_alpha", "3668D4135E956C9F00031B698F4DFE2F"),
    ("ubermap_beta", "1246CAC96373D7F60004B07352021EB0"),
    ("ubermap_dev", "71D852A85FB2F6030004321A380434F7"),
];

/// level_frontend is a sentinel rejected by the loading monitor as a world map.
pub const DEFAULT_MAP: &str = "ubermap_alpha";

pub fn configured_map() -> anyhow::Result<Id> {
    let text = std::env::var("XD_GAMESERVER_MAP").unwrap_or_else(|_| DEFAULT_MAP.to_owned());
    let guid = MAPS.iter().find(|(name, _)| *name == text).map_or(text.as_str(), |(_, guid)| guid);
    Id::from_guid(guid)
}

pub fn configured_practice_map() -> anyhow::Result<Id> {
    let text = std::env::var("XD_GAMESERVER_PRACTICE_MAP").unwrap_or_else(|_| "ubermap_alpha".to_owned());
    let guid = MAPS.iter().find(|(name, _)| *name == text).map_or(text.as_str(), |(_, guid)| guid);
    Id::from_guid(guid)
}

pub fn configured_menu_world() -> bool {
    std::env::var("XD_GAMESERVER_WORLD").is_ok_and(|kind| kind == "menu")
}

pub fn world_info(build: &Build, map: Id, player: &LocalPlayer, menu: bool, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    world_info_body(&mut w, &build.world_info, map, player, player_profile(build), menu);
    w.empties(3);
    protocol::message(build.events.world_info, &w.into_bytes())
}

/// Field offsets are beta world-info struct offsets (event +16); layout holds build differences.
fn world_info_body(w: &mut Writer, layout: &WorldInfoLayout, map: Id, player: &LocalPlayer, profile: Id, menu: bool) {
    w.id(map); // +8 map ID, compared with the level's map descriptor
    w.uint(0); // +24
    w.int(-2); // +28 (reset value -2)
    w.int(0); // +32, must be < 256 (validator 246dab0)
    for _ in 0..2 * layout.int_array_len {
        w.int(0); // +36..+380, two int arrays (beta: 43 each)
    }
    w.empty(); // +384
    w.boolean(false); // +400
    w.empties(3); // +408, +424, +440
    w.uint(0); // +456
    w.empty(); // +464 (25ce2e0)
    w.empty(); // +488 (25ce2e0)
    // Applied during player construction, before PlayerReady and subsequent health snapshots.
    w.int(player.initial_health); // S3 +512, S2 +400: current health
    w.int(0); // +516
    for _ in 0..3 {
        w.float(0.0); // +536 vector, must be finite
    }
    w.float(0.0); // +548, must be finite
    w.id(Id::NULL); // +552
    w.string(""); // +568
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
    w.raw(&[0; 16]); // +1456
    w.uint(0); // +1472 (418320): kind,
    w.uint(0); //   length 0 (no text)
    w.int(1); // +1536 (reset value 1; native 184b20 zigzag serializer)
    w.raw(&[0; 16]); // +1540
    w.empties(13); // +1560 .. +1752
    w.empty(); // +1768
    w.boolean(false); // +1829
    // S3 1ac1990 / S2 2dcc300 copy this flag into the native IsInPvP state.
    w.boolean(!menu); // S3 +1851 / S2 +1723
    w.int(12); // +1852 (reset value 12; native 184b20 zigzag serializer)
    w.boolean(false); // +1856
    w.id(Id::NULL); // +1784
    w.id(Id::NULL); // +1800
    w.int(0); // +1816
    w.int(0); // +1820
    w.uint(0); // +1824
    w.boolean(false); // +1828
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
        w.id(Id::NULL); // +1928..+3416, three ID arrays (beta: 31 each)
    }
    w.empty(); // +3416
    w.empties(layout.collections_3432); // +3432 .. +3480
    w.boolean(false); // +3496
    w.int(layout.int_3500); // +3500 (reset value; native 184b20 zigzag serializer)
    w.id(Id::NULL); // +3504
    w.id(Id::NULL); // +3520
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
    w.string(""); // +4008 (2247450): name,
    w.empties(layout.collections_4008); //   collections
    w.empty(); // +4480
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
    use crate::build::BETA;

    #[test]
    fn training_prediction_setting_is_independent_of_initial_health() {
        let mut ids = IdTable::default();
        let map = Id::from_guid(MAPS[2].1).unwrap();
        for build in crate::build::BUILDS {
            ids.add(&world_info_ids(build, map, &LocalPlayer::DEFAULT));
            let normal = world_info(build, map, &LocalPlayer::DEFAULT, false, &ids);
            let training = world_info(build, map, &LocalPlayer::TRAINING, false, &ids);
            assert_eq!(normal.len(), training.len());
            let changes: Vec<_> = normal.iter().zip(&training)
                .filter(|(before, after)| before != after).collect();
            assert_eq!(changes.len(), 1);
            let bit = if build.app_build_id == "s02_65" { 2 } else { 3 };
            assert_eq!(changes[0].0 ^ changes[0].1, 1 << bit);
            assert!(changes[0].0 & (1 << bit) != 0);
        }
    }

    #[test]
    fn menu_and_practice_create_a_living_player_before_ready() {
        let map = Id::from_guid(MAPS[2].1).unwrap();
        let mut ids = IdTable::default();
        for build in crate::build::BUILDS {
            ids.add(&world_info_ids(build, map, &LocalPlayer::DEFAULT));
            for (player, menu) in [(LocalPlayer::DEFAULT, true), (LocalPlayer::TRAINING, false)] {
                let packet = protocol::parse_message(&world_info(build, map, &player, menu, &ids)).unwrap();
                let mut r = protocol::Reader::new(&packet.body);
                // Decode the native prefix through S3 event+528 / S2 event+416.
                for _ in 0..4 + 2 * build.world_info.int_array_len {
                    r.varint().unwrap();
                }
                assert_eq!(r.varint().unwrap(), 0); // Empty +384 collection.
                let world_flags = r.bytes(1).unwrap()[0];
                // Native WorldInfo serializers share this byte across intervening fields;
                // IsInPvP is bit3 (S3 struct1851 / S2 struct1723).
                assert_eq!(world_flags & 8 != 0, !menu);
                for _ in 0..6 { // Three empty collections, uint, two empty collections.
                    assert_eq!(r.varint().unwrap(), 0);
                }
                let encoded = r.varint().unwrap() as u32;
                let health = ((encoded >> 1) as i32) ^ -((encoded & 1) as i32);
                assert_eq!(health, 100);
                assert_eq!(r.varint().unwrap(), 0); // Independent secondary resource.
                assert_eq!([r.f32().unwrap(), r.f32().unwrap(), r.f32().unwrap()], [0.0; 3]);
            }
        }
    }

    #[test]
    fn season2_world_info_announces_and_selects_the_original_player_profile() {
        let original: serde_json::Value = serde_json::from_str(
            include_str!("../test/fixtures/season2-player-profile.json")).unwrap();
        let original_id = Id::from_guid(original["guid"].as_str().unwrap()).unwrap();
        let map = Id::from_guid(MAPS[2].1).unwrap();
        for build in crate::build::BUILDS {
            let player = LocalPlayer::TRAINING;
            let mut ids = IdTable::default();
            let announced = ids.add(&world_info_ids(build, map, &player));
            let expected = if build.app_build_id == "s02_65" { original_id } else { Id::NULL };
            assert_eq!(announced.contains(&original_id), build.app_build_id == "s02_65");
            let packet = protocol::parse_message(&world_info(build, map, &player, false, &ids)).unwrap();
            let mut r = protocol::Reader::new(&packet.body);
            for _ in 0..4 + 2 * build.world_info.int_array_len { r.varint().unwrap(); }
            r.varint().unwrap(); // Collection before the shared flag byte.
            r.bytes(1).unwrap();
            for _ in 0..8 { r.varint().unwrap(); } // Collections and two health fields.
            r.bytes(16).unwrap(); // Position and heading.
            for _ in 0..6 { assert_eq!(r.varint().unwrap(), 0); } // Two empty graph parameters.
            let length = r.varint().unwrap() as usize;
            assert_eq!(r.bytes(length).unwrap(), b"soldier");
            assert_eq!(r.varint().unwrap(), u64::from(ids.index(expected).unwrap()));
        }
    }

    #[test]
    fn empty_id_update_is_a_complete_message_without_consuming_the_next_event() {
        for build in crate::build::BUILDS {
            let marker = id_table(build, &[]);
            let next = enter_world(build);
            let mut reader = protocol::MessageReader::default();
            for byte in marker.iter().chain(&next) {
                reader.push(&[*byte]);
            }
            let first = protocol::parse_message(&reader.next_raw().unwrap().unwrap()).unwrap();
            assert_eq!(first.opcode, build.events.id_table);
            assert_eq!(first.body, [0, 0]);
            assert_eq!(reader.next_raw().unwrap(), Some(next));
            assert_eq!(reader.next_raw().unwrap(), None);
        }
    }

    #[test]
    fn world_info_is_one_snowdrop_message() {
        let map = Id::from_guid(MAPS[2].1).unwrap();
        let mut table = IdTable::default();
        let player = LocalPlayer::DEFAULT;
        let added = table.add(&world_info_ids(&BETA, map, &player));
        let announce = protocol::parse_message(&id_table(&BETA, &added)).unwrap();
        assert_eq!(announce.opcode, BETA.events.id_table);
        assert_eq!(&announce.body[..4], [0, 3, 0, 0]);
        let message = world_info(&BETA, map, &player, false, &table);
        let parsed = protocol::parse_message(&message).unwrap();
        assert_eq!(parsed.opcode, BETA.events.world_info);
        assert!(!parsed.control);
        assert_eq!(parsed.body[0], 1);
    }

    #[test]
    fn exit_afterlife_round_trips_the_captured_respawn() {
        let raw = [0x48, 0x9b, 0x01, 0x80, 0x80, 0x80, 0x80, 0x10, 0x01, 0, 0, 0, 0, 0x03, 0x9a, 0x15,
            0xc0, 0, 0, 0, 0, 0, 0, 0, 0, 0xc8, 0x01, 0, 0, 0, 0x80, 0x87, 0xa7, 0x0e, 0x88, 0xfd, 0x07];
        let message = protocol::parse_message(&raw).unwrap();
        assert_eq!(message.opcode, BETA.events.exit_afterlife);
        let event = ExitAfterlife::parse(&message.body).unwrap();
        assert_eq!(event.agent, LocalPlayer::DEFAULT.entity);
        assert_eq!((event.value, event.kind, event.other), (100, 0, Id::NULL));
        assert_eq!((event.first, event.second), (30_000_000, 130_696));
        let mut table = IdTable::default();
        table.add(&[Id::NULL, LocalPlayer::DEFAULT.entity]);
        let reply = protocol::parse_message(&event.message(&BETA, &table)).unwrap();
        assert_eq!(reply.opcode, BETA.events.exit_afterlife);
        assert_eq!(reply.body[0], 1);
        assert_eq!(&reply.body[1..20], &message.body[6..25]);
        assert_eq!(reply.body[20], 0);
        assert_eq!(&reply.body[21..], &message.body[27..]);
    }

    #[test]
    fn exit_afterlife_uses_native_signed_fields() {
        let mut raw = Writer::default();
        raw.id(LocalPlayer::DEFAULT.entity);
        for _ in 0..4 { raw.float(0.0); }
        raw.int(-1);
        raw.int(2);
        raw.id(Id::NULL);
        raw.u64(0);
        raw.u64(0);
        let event = ExitAfterlife::parse(&raw.into_bytes()).unwrap();
        assert_eq!((event.value, event.kind), (-1, 2));
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LocalPlayer::DEFAULT.entity]);
        for build in crate::build::BUILDS {
            let message = protocol::parse_message(&event.message(build, &ids)).unwrap();
            assert_eq!(message.opcode, build.events.exit_afterlife);
            // Native int@104 and int@96: -1 -> 1, permission kind 2 -> 4.
            assert_eq!(&message.body[17..19], &[1, 4]);
        }
    }
}
