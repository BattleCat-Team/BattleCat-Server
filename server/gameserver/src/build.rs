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
    /// Menu playlists; None until the build's entry layout is reconstructed.
    pub playlists: Option<u16>,
    /// Client input batch (movement records and input actions).
    pub input_batch: u16,
    /// Server acknowledgement of the newest input record.
    pub input_ack: u16,
    /// Agent state snapshot (health, secondary resource, and stamina).
    pub health_snapshot: u16,
    /// Server echo of an accepted agent input action; None until reconstructed.
    pub agent_action: Option<u16>,
    /// NavMesh MultiState activation; None until its event codec is verified.
    pub navmesh_sync: Option<u16>,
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
    /// Entry spawn of the Practice map; None until verified against the build's assets.
    pub spawn: Option<Spawn>,
    /// Initial stamina in native resource units; None until its snapshot codec is verified.
    pub initial_stamina: Option<i32>,
    /// NavMesh states enabled for the Practice map; empty until verified for the build.
    pub navmesh_states: &'static [NavMeshState],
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
        playlists: Some(502),
        input_batch: 2,
        input_ack: 36,
        health_snapshot: 17,
        agent_action: None,
        navmesh_sync: None,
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
    player_profile: Id::NULL,
    practice: Practice { mutex_layers: &[], spawn: None, initial_stamina: None, navmesh_states: &[] },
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
        playlists: Some(499),
        input_batch: 2,
        input_ack: 33,
        health_snapshot: 14,
        agent_action: Some(205),
        navmesh_sync: Some(332),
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
        initial_stamina: Some(200),
        navmesh_states: &[NavMeshState { id: 1, stage: 18 }],
        // Navserver Practice MultiStateID 1, stage 18, spawn 93D8B0CA618540C7000AA4FACCEC2AD4
        // in pilot4283034180106622852, read through the original MC_Bin getter.
        spawn: Some(Spawn { position: [-750.47955, 25.002342, 290.38483], angle: 0.0 }),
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
                ("playlists", optional(e.playlists)),
                ("inputBatch", e.input_batch.into()),
                ("inputAck", e.input_ack.into()),
                ("healthSnapshot", e.health_snapshot.into()),
                ("agentAction", optional(e.agent_action)),
                ("navmeshSync", optional(e.navmesh_sync)),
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
            assert_eq!(practice["initialStamina"], build.practice.initial_stamina.map_or(Value::Null, Value::from));
            let navmesh: Vec<_> = build.practice.navmesh_states.iter()
                .map(|state| serde_json::json!({"id": state.id, "stage": state.stage})).collect();
            assert_eq!(practice["navmeshStates"], serde_json::json!(navmesh));
            let spawn = &practice["spawn"];
            match build.practice.spawn {
                Some(expected) => {
                    let position: Vec<f32> = spawn["position"].as_array().unwrap().iter()
                        .map(|value| value.as_f64().unwrap() as f32).collect();
                    assert_eq!(position, expected.position, "{} spawn", build.name);
                    assert_eq!(spawn["angle"].as_f64().unwrap() as f32, expected.angle, "{} spawn", build.name);
                }
                None => assert!(spawn.is_null(), "{} spawn", build.name),
            }
        }
    }

    #[test]
    fn the_season2_player_profile_matches_the_native_registry_capture() {
        let capture: Value = serde_json::from_str(include_str!("../test/fixtures/season2-player-profile.json")).unwrap();
        assert_eq!(capture["name"], "Player");
        assert_eq!(SEASON_2.player_profile, Id::from_guid(capture["guid"].as_str().unwrap()).unwrap());
    }
}
