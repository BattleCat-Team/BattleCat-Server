//! The server announces its version first; select each build by its listener endpoint.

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
    /// None until this build's playlist entry layout is reconstructed.
    pub playlists: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistLayout {
    Beta,
    Season2,
}

/// Offsets refer to the beta world-info struct; these fields describe build differences.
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

#[derive(Debug, PartialEq, Eq)]
pub struct Build {
    pub name: &'static str,
    pub app_build_id: &'static str,
    pub protocol_version: u32,
    pub events: Events,
    pub playlist_layout: PlaylistLayout,
    pub practice_mutex_layers: &'static [u16],
    pub world_info: WorldInfoLayout,
}

/// This was historically labeled beta; main_1963 is the shipped Season 3 client.
pub const BETA: Build = Build {
    name: "season3",
    app_build_id: "main_1963",
    protocol_version: 144_395,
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
    },
    playlist_layout: PlaylistLayout::Beta,
    practice_mutex_layers: &[],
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
};

pub const SEASON_2: Build = Build {
    name: "season2",
    app_build_id: "s02_65",
    protocol_version: 138_251,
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
    },
    playlist_layout: PlaylistLayout::Season2,
    practice_mutex_layers: &[64, 65, 96],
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
};

pub const BUILDS: &[&Build] = &[&BETA, &SEASON_2];

pub fn find(key: &str) -> Option<&'static Build> {
    let key = if key == "beta" { "season3" } else { key };
    BUILDS.iter().copied().find(|build| build.name == key || build.app_build_id == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_are_found_by_name_and_app_build_id() {
        assert_eq!(find("main_1963"), Some(&BETA));
        assert_eq!(find("season2"), Some(&SEASON_2));
        assert_eq!(find("s02_65"), Some(&SEASON_2));
        assert_eq!(find("s03_1"), None);
    }

    #[test]
    fn profiles_match_the_shared_sdk_data() {
        let data: serde_json::Value = serde_json::from_str(include_str!("../../../sdk/data/builds.json")).unwrap();
        let profiles = data["builds"].as_array().unwrap();
        assert_eq!(profiles.len(), 2);
        for profile in profiles {
            let build = find(profile["name"].as_str().unwrap()).unwrap();
            assert_eq!(profile["appBuildId"], build.app_build_id);
            assert_eq!(profile["protocolVersion"], build.protocol_version);
            let events = &profile["events"];
            for (key, value) in [
                ("idTable", build.events.id_table),
                ("worldInfo", build.events.world_info),
                ("clientPlayerReady", build.events.client_player_ready),
                ("enterWorld", build.events.enter_world),
                ("exitAfterlife", build.events.exit_afterlife),
                ("matchmakingToken", build.events.matchmaking_token),
                ("requestMatchmakingToken", build.events.request_matchmaking_token),
                ("matchInfo", build.events.match_info),
                ("gameModeState", build.events.game_mode_state),
                ("profileOperation", build.events.profile_operation),
                ("genericCommand", build.events.generic_command),
            ] {
                assert_eq!(events[key], value, "{} {key}", build.name);
            }
            assert_eq!(events["playlists"].as_u64(), build.events.playlists.map(u64::from));
            assert_eq!(profile["practice"]["mutexLayerIndices"], serde_json::json!(build.practice_mutex_layers));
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
        }
    }
}
