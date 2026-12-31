//! Menu playlists. Entry layouts differ per codec; a playlist whose map/mode references
//! do not resolve, or whose feature switch is off, leaves its play-screen tile disabled.

use crate::build::Codec;
use crate::wire::{Id, IdTable, Writer, message};

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Definition {
    pub key: String,
    pub id: Id,
    pub name: String,
    pub label: Id,
    pub label_version: u32,
    pub screen: i32,
    pub minimum_players: u32,
    pub maximum_players: u32,
    pub items: Vec<DefinitionItem>,
}

impl Definition {
    pub fn validate(&self, build: &crate::build::Build) -> anyhow::Result<()> {
        use anyhow::{Context, ensure};
        let p = self;
        ensure!(p.id != crate::wire::Id::NULL && p.label != crate::wire::Id::NULL && !p.name.is_empty()
            && p.name.len() <= 128 && p.minimum_players >= 2 && p.maximum_players <= 2 * super::match_world::TEAM_LIMIT as u32
            && p.minimum_players <= p.maximum_players && p.maximum_players.is_multiple_of(2) && [3, 6, 7].contains(&p.screen)
            && (p.screen != 6 || p.maximum_players <= 6)
            && !p.items.is_empty() && p.items.len() <= 256, "invalid playlist definition");
        for item in &p.items {
            let mode = build.matchmaking.mode(item.mode, item.variant).context("unknown playlist mode")?;
            ensure!(build.matchmaking.maps.iter().any(|m| m.id == item.map && m.modes.contains(&mode.key)), "unknown playlist map/mode pair");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct DefinitionItem {
    pub name: String,
    pub map: Id,
    pub mode: Id,
    #[serde(default)]
    pub variant: i32,
}

#[cfg(test)]
pub fn defaults(build: &crate::build::Build) -> Vec<Definition> {
    build.matchmaking.playlists.iter().map(|p| Definition {
        key: p.key.clone(), id: p.id, name: p.name.clone(), label: p.label, label_version: p.label_version,
        screen: p.screen, minimum_players: p.minimum_players, maximum_players: p.maximum_players,
        items: p.maps.iter().flat_map(|key| {
            let map = build.matchmaking.maps.iter().find(|m| &m.key == key).expect("preset map");
            p.modes.iter().filter(|k| map.modes.contains(k)).map(|key| {
                let mode = build.matchmaking.modes.iter().find(|m| &m.key == key).expect("preset mode");
                DefinitionItem { name: map.name.clone(), map: map.id, mode: mode.id, variant: mode.variant_type }
            })
        }).collect(),
    }).collect()
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub enum MenuScreen {
    Legacy = 0,
    /// "Practice Zone"
    ShootingGallery = 1,
    CustomMatch = 2,
    /// "Unranked"
    Casual = 3,
    Ranked = 4,
    Welcome = 5,
    PvE = 6,
    HighlightedMode = 7,
}

/// Variant names follow the native enums.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code, clippy::enum_variant_names)]
pub enum VotingType {
    NoVoting = 0,
    DevVoting = 1,
    PlayerVoting = 2,
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code, clippy::enum_variant_names)]
pub enum LimitedTimeMode {
    None = 0,
    LimitedTimeMode = 1,
    EventLimitedTimeMode = 2,
}

/// Localization token: text GUID, fallback text, line version.
#[derive(Debug, Clone, Copy)]
pub struct LocText<'a> {
    pub guid: Id,
    pub text: &'a str,
    pub line_version: u32,
}

impl LocText<'_> {
    pub const EMPTY: LocText<'static> = LocText { guid: Id::NULL, text: "", line_version: 0 };

    pub fn write(&self, w: &mut Writer) {
        w.id(self.guid);
        w.string(self.text);
        w.uint(self.line_version);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Item<'a> {
    pub common_name: &'a str,
    pub map: Id,
    pub game_mode: Id,
    pub all_maps_in_game_mode: Id,
    pub all_game_modes_in_map: Id,
    pub test_map_game_mode: Id,
    pub variant_type: i32,
}

impl Item<'_> {
    fn ids(&self) -> [Id; 5] {
        [self.map, self.game_mode, self.all_maps_in_game_mode, self.all_game_modes_in_map, self.test_map_game_mode]
    }

    fn write(&self, w: &mut Writer) {
        w.empty();
        w.empty();
        w.string(self.common_name);
        w.id(self.map);
        w.id(self.game_mode);
        w.id(self.all_maps_in_game_mode);
        w.id(self.test_map_game_mode);
        w.id(self.all_game_modes_in_map);
        w.int(self.variant_type);
    }
}

#[derive(Debug, Clone)]
pub struct Playlist<'a> {
    pub uid: Id,
    pub common_name: &'a str,
    pub name: LocText<'a>,
    pub short_description: LocText<'a>,
    pub limited_time_mode: LimitedTimeMode,
    pub date_range: &'a str,
    pub items: Vec<Item<'a>>,
    pub teams: Vec<TeamLayout<'a>>,
    pub player_level_gate: (i32, i32),
    pub ranked_points_gate: (i32, i32),
    pub priority: i32,
    pub icon_sprite: &'a str,
    pub large_icon_sprite: &'a str,
    pub background_image: &'a str,
    pub bink_video: &'a str,
    pub menu_screen: MenuScreen,
    pub first_party_activity_id: &'a str,
    pub voting_type: VotingType,
    pub lobby_quorum_percent: f32,
    pub skip_matchmaking: bool,
    pub is_customizable: bool,
    pub filter_maps: bool,
    pub is_test_map_playlist: bool,
    pub auto_balance_teams: bool,
    pub allow_join_in_progress: bool,
    pub bot_config_to_replace_players: &'a str,
    pub available_in_private_match: bool,
    pub enable_forfeit_timer: bool,
    // Season 3 only:
    pub enable_kill_cam_replay: bool,
    pub is_onboarding: bool,
    pub is_versus_bots: bool,
    pub show_progression: bool,
    pub rejoin_matchmaking: bool,
    pub force_session_creation_timeout_sec: u32,
}

#[derive(Debug, Clone)]
pub struct TeamLayout<'a> {
    pub name: &'a str,
    pub capacity: i32,
    /// Bot configs and their bot counts (`myBotConfigs`); the lobby counts a team's capacity minus its bots
    /// as player slots (S3 `1c8a850` → `221bd60`).
    pub bots: &'static [(&'static str, i32)],
}

/// The original Versus Bots "Bot Team": one bot of each faction's config.
pub const VERSUS_BOTS: [(&str, i32); 6] = [("bot_vs_gsk", 1), ("bot_vs_cleaner", 1), ("bot_vs_echelon", 1), ("bot_vs_phantom", 1),
    ("bot_vs_dedsec", 1), ("bot_vs_libertad", 1)];

impl TeamLayout<'_> {
    pub(super) fn write(&self, w: &mut Writer, codec: Codec) {
        w.int(self.capacity);
        if codec == Codec::Season3 { w.string(self.name); }
        w.uint(self.bots.len() as u32);
        for &(config, count) in self.bots {
            w.string(config);
            w.int(count);
        }
    }
}

impl Playlist<'_> {
    fn write(&self, w: &mut Writer, codec: Codec) {
        w.id(self.uid);
        w.string(self.common_name);
        self.name.write(w);
        self.short_description.write(w);
        w.int(self.limited_time_mode as i32);
        w.string(self.date_range);
        w.uint(u32::try_from(self.items.len()).expect("item count"));
        for item in &self.items {
            item.write(w);
        }
        w.uint(u32::try_from(self.teams.len()).expect("team count"));
        for team in &self.teams {
            team.write(w, codec);
        }
        w.empties(2);
        w.int(self.player_level_gate.0);
        w.int(self.player_level_gate.1);
        w.int(self.ranked_points_gate.0);
        w.int(self.ranked_points_gate.1);
        w.int(self.priority);
        w.string(self.icon_sprite);
        w.string(self.large_icon_sprite);
        w.string(self.background_image);
        w.string(self.bink_video);
        w.int(self.menu_screen as i32);
        w.string(self.first_party_activity_id);
        w.int(self.voting_type as i32);
        w.float(self.lobby_quorum_percent);
        w.boolean(self.skip_matchmaking);
        w.boolean(self.is_customizable);
        w.boolean(self.filter_maps);
        w.boolean(self.is_test_map_playlist);
        w.boolean(self.auto_balance_teams);
        w.boolean(self.allow_join_in_progress);
        w.string(self.bot_config_to_replace_players);
        w.boolean(self.available_in_private_match);
        w.boolean(self.enable_forfeit_timer);
        if codec == Codec::Season3 {
            w.boolean(self.enable_kill_cam_replay);
            w.boolean(self.is_onboarding);
            w.boolean(self.is_versus_bots);
            w.boolean(self.show_progression);
            w.boolean(self.rejoin_matchmaking);
            w.uint(self.force_session_creation_timeout_sec);
        }
    }

    fn ids(&self) -> Vec<Id> {
        let mut ids = vec![self.uid, self.name.guid, self.short_description.guid];
        for item in &self.items {
            ids.extend(item.ids());
        }
        ids
    }
}

/// More playlists than a menu offers; bounds a client's list.
const MAX_CUSTOM: usize = 64;

/// The playlists the client reports for its custom playlist (S3 507, serializer `2248bb0`): the whole list with
/// operation 0. Operation 1 reports the tile last played, which is not kept.
pub fn custom(body: &[u8]) -> anyhow::Result<Option<Vec<Id>>> {
    let mut r = crate::wire::Reader::new(body);
    let operation = r.int()?;
    let count = r.uint()? as usize;
    anyhow::ensure!(count <= MAX_CUSTOM, "too many custom playlists");
    let mut lists = Vec::with_capacity(count);
    for _ in 0..count {
        let id = r.raw_id()?;
        anyhow::ensure!(id != Id::NULL && !lists.contains(&id), "invalid custom playlist");
        lists.push(id);
    }
    r.raw_id()?;
    r.boolean()?;
    r.finish()?;
    Ok((operation == 0).then_some(lists))
}

pub fn ids(playlists: &[Playlist]) -> Vec<Id> {
    playlists.iter().flat_map(Playlist::ids).collect()
}

pub fn event(delimiter: u16, codec: Codec, playlists: &[Playlist], ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.uint(u32::try_from(playlists.len()).expect("playlist count"));
    for playlist in playlists {
        playlist.write(&mut w, codec);
    }
    message(delimiter, &w.into_bytes())
}

/// Playlist maps reference the PvP map descriptor, not the loaded world's UID.
pub const PRACTICE_MAP: Id = Id { low: 0xebd0_34bb_617a_4b1d, high: 0x0006_404b_2c68_2409 };
pub const PRACTICE_MODE: Id = Id { low: 0x93d8_b0ca_6070_20cc, high: 0x0002_d131_69f7_9247 };

/// The playlists this server offers: the Practice Zone.
pub fn local() -> Vec<Playlist<'static>> {
    let item = |common_name| Item {
        common_name,
        map: PRACTICE_MAP,
        game_mode: PRACTICE_MODE,
        all_maps_in_game_mode: Id::NULL,
        all_game_modes_in_map: Id::NULL,
        test_map_game_mode: Id::NULL,
        variant_type: 0,
    };
    let playlist = |low, common_name, menu_screen| Playlist {
        uid: Id { high: 0x5245_5649_5641_4c31, low },
        common_name,
        name: LocText { text: common_name, ..LocText::EMPTY },
        short_description: LocText::EMPTY,
        limited_time_mode: LimitedTimeMode::None,
        // An empty date range is never active; use All dates or a valid bounded range.
        date_range: "All dates",
        items: vec![item(common_name)],
        teams: Vec::new(),
        // Max <= 0 means unlimited; player level is -1 until progression data exists.
        player_level_gate: (-1000, 0),
        ranked_points_gate: (-1_000_000, 0),
        priority: 1,
        icon_sprite: "",
        large_icon_sprite: "",
        background_image: "",
        bink_video: "",
        menu_screen,
        first_party_activity_id: "",
        voting_type: VotingType::NoVoting,
        lobby_quorum_percent: 0.5,
        skip_matchmaking: true,
        is_customizable: false,
        filter_maps: false,
        is_test_map_playlist: false,
        auto_balance_teams: false,
        allow_join_in_progress: false,
        bot_config_to_replace_players: "",
        available_in_private_match: false,
        enable_forfeit_timer: false,
        enable_kill_cam_replay: true,
        is_onboarding: false,
        is_versus_bots: false,
        show_progression: true,
        rejoin_matchmaking: false,
        force_session_creation_timeout_sec: 30,
    };
    vec![playlist(2, "Practice Zone", MenuScreen::ShootingGallery)]
}

pub fn offered(definitions: &[Definition]) -> Vec<Playlist<'_>> {
    let mut lists = local();
    for definition in definitions {
        let mut playlist = lists[0].clone();
        playlist.uid = definition.id;
        playlist.common_name = &definition.key;
        playlist.name.text = &definition.name;
        playlist.name.guid = definition.label;
        playlist.name.line_version = definition.label_version;
        playlist.menu_screen = match definition.screen {
            3 => MenuScreen::Casual, 6 => MenuScreen::PvE, 7 => MenuScreen::HighlightedMode,
            _ => unreachable!("validated menu screen"),
        };
        playlist.voting_type = if definition.screen == 6 { VotingType::NoVoting } else { VotingType::PlayerVoting };
        playlist.skip_matchmaking = false;
        playlist.is_versus_bots = definition.screen == 6;
        playlist.auto_balance_teams = !playlist.is_versus_bots;
        playlist.teams = if playlist.is_versus_bots {
            vec![TeamLayout { name: "Player Team", capacity: definition.maximum_players as i32, bots: &[] },
                TeamLayout { name: "Bot Team", capacity: VERSUS_BOTS.len() as i32, bots: &VERSUS_BOTS }]
        } else {
            let capacity = (definition.maximum_players / 2) as i32;
            vec![TeamLayout { name: "Alpha", capacity, bots: &[] }, TeamLayout { name: "Bravo", capacity, bots: &[] }]
        };
        playlist.enable_kill_cam_replay = !playlist.is_versus_bots;
        playlist.force_session_creation_timeout_sec = if playlist.is_versus_bots { 60 } else { 30 };
        playlist.lobby_quorum_percent = definition.minimum_players as f32 / definition.maximum_players as f32;
        playlist.items = definition.items.iter().map(|map| Item {
            common_name: &map.name,
            map: map.map,
            game_mode: map.mode,
            all_maps_in_game_mode: Id::NULL,
            all_game_modes_in_map: Id::NULL,
            test_map_game_mode: Id::NULL,
            variant_type: map.variant,
        }).collect();
        playlist.rejoin_matchmaking = true;
        playlist.available_in_private_match = true;
        lists.push(playlist);
    }
    lists
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::wire::{Message, Reader};

    #[test]
    fn a_custom_playlist_report_carries_the_whole_list_once() {
        let id = |low| Id { low, high: 9 };
        let report = |operation: i32, lists: &[Id]| {
            let mut w = Writer::default();
            w.int(operation);
            w.uint(lists.len() as u32);
            for &list in lists { w.raw_id(list); }
            w.raw_id(Id::NULL);
            w.boolean(false);
            w.into_bytes()
        };
        assert_eq!(custom(&report(0, &[id(2), id(1)])).unwrap(), Some(vec![id(2), id(1)]));
        assert_eq!(custom(&report(0, &[])).unwrap(), Some(vec![]));
        assert_eq!(custom(&report(1, &[])).unwrap(), None, "the tile last played");
        for lists in [vec![id(1), id(1)], vec![Id::NULL], (1..=65).map(id).collect()] {
            assert!(custom(&report(0, &lists)).is_err());
        }
        assert!(custom(&report(0, &[id(1)])[..4]).is_err());
    }

    #[test]
    fn only_the_menu_restores_the_offered_part_of_a_custom_playlist() {
        use crate::game::world::{World, WorldKind};
        let build = season3();
        let definitions = defaults(build);
        let chosen = definitions[1].id;
        let info = |kind, custom_playlists| {
            let world = World { kind, map: crate::content::get().map("bc_frontend").unwrap() };
            let profile = crate::backend::PlayerData { custom_playlists, ..Default::default() };
            let (ids, frames) = world.bootstrap(build, &crate::tickets::MatchmakingToken::fixed("t"), &profile, world.player(build), &definitions).unwrap();
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&frames);
            let body = std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap())
                .find(|message| message.opcode == build.events.world_info).unwrap().body;
            (ids, body)
        };
        let saved = || vec![chosen, Id { low: 1, high: 2 }];
        let ((ids, full), (_, empty)) = (info(WorldKind::Menu, saved()), info(WorldKind::Menu, Vec::new()));
        let at = full.iter().zip(&empty).position(|(a, b)| a != b).expect("the list");
        let mut list = Writer::with_ids(&ids);
        list.uint(1);
        list.id(chosen);
        let list = list.into_bytes();
        assert_eq!((&full[at..at + list.len()], empty[at]), (&list[..], 0));
        assert_eq!(full[at + list.len()..], empty[at + 1..], "other WorldInfo fields retain their bytes");
        assert_eq!(info(WorldKind::Practice, saved()).1, info(WorldKind::Practice, Vec::new()).1);
    }

    #[test]
    fn the_lobby_counts_each_playlists_player_limit_as_its_slots() {
        for build in [season2(), season3()] {
            let definitions = defaults(build);
            for (definition, list) in definitions.iter().zip(&offered(&definitions)[1..]) {
                // S3 1c8a850 → 221bd60: the sum of each team's capacity minus its bots.
                let slots: i32 = list.teams.iter().map(|team| team.capacity - team.bots.iter().map(|(_, count)| count).sum::<i32>()).sum();
                assert_eq!(slots, definition.maximum_players as i32, "{}", definition.key);
            }
        }
    }

    #[test]
    fn offered_menus_match_both_original_playlist_and_item_codecs() {
        for (build, fixture) in [
            (season2(), include_str!("../../test/fixtures/season2-playlists-raw.hex")),
            (season3(), include_str!("../../test/fixtures/season3-playlists-raw.hex")),
        ] {
            let definitions = defaults(build);
            let lists = offered(&definitions);
            let mut table = IdTable::default();
            table.add(&[Id::NULL]);
            table.add(&ids(&lists));
            let message = Message::parse(&event(build.events.playlists, build.codec, &lists, &table)).unwrap();
            assert_eq!(crate::wire::hex::encode(&message.body), fixture.trim());
            assert_eq!(lists.len(), definitions.len() + 1);
            for list in &lists[1..] {
                assert_ne!(list.name.guid, Id::NULL);
                assert!(!list.skip_matchmaking);
                assert!(!list.is_customizable);
                assert!(list.rejoin_matchmaking);
                assert_eq!(list.auto_balance_teams, !list.is_versus_bots);
                assert!(!list.items.is_empty());
            }
        }
    }

    #[test]
    fn both_native_layouts_decode_without_trailing_fields() {
        for build in [season3(), season2()] {
            let lists = local();
            let mut table = IdTable::default();
            table.add(&[Id::NULL]);
            table.add(&ids(&lists));
            let message = Message::parse(&event(build.events.playlists, build.codec, &lists, &table)).unwrap();
            assert_eq!(message.opcode, build.events.playlists);
            let mut r = Reader::new(&message.body);
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.varint().unwrap(), u64::from(table.index(lists[0].uid).unwrap()));
            assert_eq!(r.string(64).unwrap(), "Practice Zone");
            for expected in ["Practice Zone", ""] {
                assert_eq!(r.varint().unwrap(), 0);
                assert_eq!(r.string(64).unwrap(), expected);
                assert_eq!(r.varint().unwrap(), 0);
            }
            assert_eq!(r.int().unwrap(), 0);
            assert_eq!(r.string(64).unwrap(), "All dates");
            assert_eq!(r.varint().unwrap(), 1);
            assert_eq!(r.varint().unwrap(), 0);
            assert_eq!(r.varint().unwrap(), 0);
            assert_eq!(r.string(64).unwrap(), "Practice Zone");
            for id in [PRACTICE_MAP, PRACTICE_MODE, Id::NULL, Id::NULL, Id::NULL] {
                assert_eq!(r.varint().unwrap(), u64::from(table.index(id).unwrap()));
            }
            assert_eq!(r.int().unwrap(), 0);
            for _ in 0..3 {
                assert_eq!(r.varint().unwrap(), 0);
            }
            assert_eq!((r.int().unwrap(), r.int().unwrap()), (-1000, 0));
            assert_eq!((r.int().unwrap(), r.int().unwrap()), (-1_000_000, 0));
            assert_eq!(r.int().unwrap(), 1);
            for _ in 0..4 {
                assert_eq!(r.string(64).unwrap(), "");
            }
            assert_eq!(r.int().unwrap(), MenuScreen::ShootingGallery as i32);
            assert_eq!(r.string(64).unwrap(), "");
            assert_eq!(r.int().unwrap(), VotingType::NoVoting as i32);
            assert_eq!(r.f32().unwrap(), 0.5);
            // Six flags before the bot string and two after it share this byte.
            assert_eq!(r.bytes(1).unwrap(), [1]);
            assert_eq!(r.string(64).unwrap(), "");
            if build.codec == Codec::Season3 {
                assert_eq!(r.bytes(1).unwrap(), [0x09], "kill cam replay and show progression");
                assert_eq!(r.varint().unwrap(), 30);
            }
            r.finish().unwrap();
        }
    }

    #[test]
    fn practice_uses_asset_guids_in_client_byte_order() {
        assert_eq!(PRACTICE_MAP, Id::from_guid("EBD034BB617A4B1D0006404B2C682409").unwrap());
        assert_eq!(PRACTICE_MODE, Id::from_guid("93D8B0CA607020CC0002D13169F79247").unwrap());
        let lists = local();
        assert_eq!(lists.len(), 1);
        assert!(lists[0].skip_matchmaking);
        assert!(!lists[0].rejoin_matchmaking);
        assert_eq!((lists[0].items[0].map, lists[0].items[0].game_mode), (PRACTICE_MAP, PRACTICE_MODE));
    }
}
