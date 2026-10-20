//! Supported client builds. The server announces its protocol version before the client
//! identifies itself, so every build gets its own listener. Event delimiters are registry
//! indices and differ per build; sdk/data/builds.json is the shared source of these values.

use crate::wire::Id;

/// Selects the codecs whose layout differs between seasons beyond simple field counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Season {
    Season2,
    Season3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Events {
    pub id_table: u16,
    pub world_info: u16,
    pub client_player_ready: u16,
    pub enter_world: u16,
    pub exit_afterlife: u16,
    pub matchmaking_token: u16,
    pub request_matchmaking_token: u16,
    pub match_info: u16,
    pub game_mode_state: u16,
    pub profile_operation: u16,
    pub generic_command: u16,
    /// Menu playlists.
    pub playlists: u16,
    /// Client input batch (movement records and input actions).
    pub input_batch: u16,
    /// Server acknowledgement of the newest input record.
    pub input_ack: u16,
    /// Agent state snapshot (health, secondary resource, and stamina).
    pub health_snapshot: u16,
    /// Server echo of an accepted agent input action.
    pub agent_action: u16,
    /// NavMesh MultiState activation.
    pub navmesh_sync: u16,
    /// Server confirmations of navigation (mantle, vault, ladder) and weapon input actions.
    pub navigation_action: u16,
    pub weapon_action: u16,
    /// Server inventory actions AddItem, EquipItem and DestroyItem.
    pub inventory_add: u16,
    pub inventory_equip: u16,
    pub inventory_destroy: u16,
    /// Agent action list (S2 event 12, serializer 177aea0): the server applies replicated actions
    /// such as FactionUpdateAction on the owning client.
    pub agent_actions: u16,
    /// Persistent prop graph state; None until the build's codec is verified.
    pub prop_state: Option<u16>,
}

/// Build differences of the WorldInfo event, relative to the Season 3 struct offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorldInfoLayout {
    pub int_array_len: usize,
    pub byte_1440: bool,
    pub id_array_len: usize,
    pub collections_3432: usize,
    pub int_3500: i32,
    pub collections_4008: usize,
    pub member_4784_third_part: bool,
    pub match_settings_extra_fields: bool,
    pub map_5360: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spawn {
    pub position: [f32; 3],
    pub angle: f32,
}

/// Numeric NavMesh state ID and stage; independent of the visual mutex-layer indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavMeshState {
    pub id: u64,
    pub stage: u16,
}

#[derive(Debug, PartialEq)]
pub struct Practice {
    /// Indices in the world manager's layer-name table enabled for the Practice map.
    /// Empty until verified for the build.
    pub mutex_layers: &'static [u16],
    /// Entry spawn of the Practice map.
    pub spawn: Spawn,
    /// Initial stamina in native resource units.
    pub initial_stamina: i32,
    /// NavMesh states enabled for the Practice map; empty until verified for the build.
    pub navmesh_states: &'static [NavMeshState],
    /// Original firing-range prop instances; empty until verified for this build.
    pub range_targets: &'static [Id],
}

#[derive(Debug, PartialEq)]
pub struct Build {
    pub name: &'static str,
    pub app_build_id: &'static str,
    pub protocol_version: u32,
    pub season: Season,
    pub events: Events,
    pub world_info: WorldInfoLayout,
    /// The "Player" archetype resource referenced by WorldInfo; NULL yields no profile.
    pub player_profile: Id,
    pub practice: Practice,
}

/// The final shipped Season 3 client (historically labeled "beta").
pub const SEASON_3: Build = Build {
    name: "season3",
    app_build_id: "main_1963",
    protocol_version: 144_395,
    season: Season::Season3,
    events: Events {
        id_table: 26,
        world_info: 147,
        client_player_ready: 99,
        enter_world: 438,
        exit_afterlife: 155,
        matchmaking_token: 550,
        request_matchmaking_token: 551,
        match_info: 267,
        game_mode_state: 272,
        profile_operation: 190,
        generic_command: 131,
        playlists: 502,
        input_batch: 2,
        input_ack: 36,
        health_snapshot: 17,
        agent_action: 208,
        navmesh_sync: 335,
        navigation_action: 223,
        weapon_action: 546,
        inventory_add: 538,
        inventory_equip: 541,
        inventory_destroy: 539,
        agent_actions: 15,
        prop_state: None,
    },
    world_info: WorldInfoLayout {
        int_array_len: 43,
        byte_1440: true,
        id_array_len: 31,
        collections_3432: 4,
        int_3500: 4,
        collections_4008: 28,
        member_4784_third_part: true,
        match_settings_extra_fields: true,
        map_5360: true,
    },
    player_profile: Id { low: 0x6994_C4B6_5346_99A6, high: 0x0000_0013_72FE_B686 },
    practice: Practice {
        // Original S3 layer table: Practice, its weather and high-quality weather.
        mutex_layers: &[62, 63, 84],
        spawn: Spawn { position: [-750.47955, 25.002342, 290.38483], angle: 0.0 },
        initial_stamina: 200,
        navmesh_states: &[NavMeshState { id: 1, stage: 16 }],
        range_targets: &[],
    },
};

pub const SEASON_2: Build = Build {
    name: "season2",
    app_build_id: "s02_65",
    protocol_version: 138_251,
    season: Season::Season2,
    events: Events {
        id_table: 23,
        world_info: 143,
        client_player_ready: 95,
        enter_world: 437,
        exit_afterlife: 151,
        matchmaking_token: 546,
        request_matchmaking_token: 547,
        match_info: 264,
        game_mode_state: 269,
        profile_operation: 187,
        generic_command: 127,
        playlists: 499,
        input_batch: 2,
        input_ack: 33,
        health_snapshot: 14,
        agent_action: 205,
        navmesh_sync: 332,
        navigation_action: 220,
        weapon_action: 541,
        inventory_add: 533,
        inventory_equip: 536,
        inventory_destroy: 534,
        agent_actions: 12,
        prop_state: Some(40),
    },
    world_info: WorldInfoLayout {
        int_array_len: 29,
        byte_1440: false,
        id_array_len: 18,
        collections_3432: 3,
        int_3500: 3,
        collections_4008: 26,
        member_4784_third_part: false,
        match_settings_extra_fields: false,
        map_5360: false,
    },
    // Loaded archetype registry (GameResource +128) entry "Player"; WorldInfo struct +1256.
    player_profile: Id { low: 0x6994_C4B6_5346_99A6, high: 0x0000_0013_72FE_B686 },
    practice: Practice {
        // 64 = Practice, 65 = its weather, 96 = its high-quality weather.
        mutex_layers: &[64, 65, 96],
        initial_stamina: 200,
        navmesh_states: &[NavMeshState { id: 1, stage: 18 }],
        // 5, 10, 15, 25 and 50 m idle props from the loaded original Practice templates.
        range_targets: &[
            Id { low: 0x4CC2B4481C57A93E, high: 0xA55EB082BA0AC7F5 },
            Id { low: 0x4CC2B4481C57A93E, high: 0x336B4721B70C515C },
            Id { low: 0x4CC2B4481C57A93E, high: 0xE84A3E2D27204DCE },
            Id { low: 0x4CC2B4481C57A93E, high: 0xCE4A0AB83188654A },
            Id { low: 0x4CC2B4481C57A93E, high: 0x7F249A608FA029CD },
        ],
        // Navserver Practice MultiStateID 1, stage 18, spawn 93D8B0CA618540C7000AA4FACCEC2AD4
        // in pilot4283034180106622852, read through the original MC_Bin getter.
        spawn: Spawn { position: [-750.47955, 25.002342, 290.38483], angle: 0.0 },
    },
};

pub const BUILDS: &[&Build] = &[&SEASON_3, &SEASON_2];

/// Finds a build by short name or ubi-appbuildid.
pub fn find(key: &str) -> Option<&'static Build> {
    BUILDS.iter().copied().find(|build| build.name == key || build.app_build_id == key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn builds_are_found_by_name_and_app_build_id() {
        assert_eq!(find("main_1963"), Some(&SEASON_3));
        assert_eq!(find("season3"), Some(&SEASON_3));
        assert_eq!(find("season2"), Some(&SEASON_2));
        assert_eq!(find("s02_65"), Some(&SEASON_2));
        assert_eq!(find("beta"), None);
    }

    #[test]
    fn profiles_match_the_shared_sdk_data() {
        let data: Value = serde_json::from_str(include_str!("../../../sdk/data/builds.json")).unwrap();
        let profiles = data["builds"].as_array().unwrap();
        assert_eq!(profiles.len(), BUILDS.len());
        let optional = |value: Option<u16>| value.map_or(Value::Null, Value::from);
        for profile in profiles {
            let build = find(profile["name"].as_str().unwrap()).unwrap();
            assert_eq!(profile["appBuildId"], build.app_build_id);
            assert_eq!(profile["protocolVersion"], build.protocol_version);
            let events = &profile["events"];
            let e = &build.events;
            for (key, value) in [
                ("idTable", Value::from(e.id_table)),
                ("worldInfo", e.world_info.into()),
                ("clientPlayerReady", e.client_player_ready.into()),
                ("enterWorld", e.enter_world.into()),
                ("exitAfterlife", e.exit_afterlife.into()),
                ("matchmakingToken", e.matchmaking_token.into()),
                ("requestMatchmakingToken", e.request_matchmaking_token.into()),
                ("matchInfo", e.match_info.into()),
                ("gameModeState", e.game_mode_state.into()),
                ("profileOperation", e.profile_operation.into()),
                ("genericCommand", e.generic_command.into()),
                ("playlists", e.playlists.into()),
                ("inputBatch", e.input_batch.into()),
                ("inputAck", e.input_ack.into()),
                ("healthSnapshot", e.health_snapshot.into()),
                ("agentAction", e.agent_action.into()),
                ("navmeshSync", e.navmesh_sync.into()),
                ("navigationAction", e.navigation_action.into()),
                ("weaponAction", e.weapon_action.into()),
                ("inventoryAdd", e.inventory_add.into()),
                ("inventoryEquip", e.inventory_equip.into()),
                ("inventoryDestroy", e.inventory_destroy.into()),
                ("agentActions", e.agent_actions.into()),
                ("propState", optional(e.prop_state)),
            ] {
                assert_eq!(events[key], value, "{} {key}", build.name);
            }
            let layout = &profile["worldInfo"];
            let native = &build.world_info;
            assert_eq!(layout["intArrayLength"], native.int_array_len);
            assert_eq!(layout["byte1440"], native.byte_1440);
            assert_eq!(layout["idArrayLength"], native.id_array_len);
            assert_eq!(layout["collections3432"], native.collections_3432);
            assert_eq!(layout["int3500"], native.int_3500);
            assert_eq!(layout["collections4008"], native.collections_4008);
            assert_eq!(layout["member4784ThirdPart"], native.member_4784_third_part);
            assert_eq!(layout["matchSettingsExtraFields"], native.match_settings_extra_fields);
            assert_eq!(layout["map5360"], native.map_5360);
            let profile_guid = (build.player_profile != Id::NULL).then(|| build.player_profile.to_guid());
            assert_eq!(profile["playerProfile"].as_str(), profile_guid.as_deref(), "{}", build.name);
            let practice = &profile["practice"];
            assert_eq!(practice["mutexLayerIndices"], serde_json::json!(build.practice.mutex_layers));
            assert_eq!(practice["initialStamina"], Value::from(build.practice.initial_stamina));
            let navmesh: Vec<_> = build.practice.navmesh_states.iter()
                .map(|state| serde_json::json!({"id": state.id, "stage": state.stage})).collect();
            assert_eq!(practice["navmeshStates"], serde_json::json!(navmesh));
            let targets: Vec<_> = build.practice.range_targets.iter().map(|id| id.to_guid()).collect();
            assert_eq!(practice["rangeTargetProps"], serde_json::json!(targets));
            let spawn = &practice["spawn"];
            let expected = build.practice.spawn;
            let position: Vec<f32> = spawn["position"].as_array().unwrap().iter()
                .map(|value| value.as_f64().unwrap() as f32).collect();
            assert_eq!(position, expected.position, "{} spawn", build.name);
            assert_eq!(spawn["angle"].as_f64().unwrap() as f32, expected.angle, "{} spawn", build.name);
        }
    }

    #[test]
    fn the_season2_player_profile_matches_the_native_registry_capture() {
        let capture: Value = serde_json::from_str(include_str!("../test/fixtures/season2-player-profile.json")).unwrap();
        assert_eq!(capture["name"], "Player");
        assert_eq!(SEASON_2.player_profile, Id::from_guid(capture["guid"].as_str().unwrap()).unwrap());
    }
}
