//! The world a connection joins and its bootstrap, sent first on runtime stream 2.

use crate::build::{Build, Codec};
use crate::backend::PlayerData;
use crate::content::{self, Spawn};
use crate::config::Config;
use crate::tickets::MatchmakingToken;
use crate::wire::{Id, IdTable};

use super::{events, match_info, playlists, world_info, loadout::{self, CustomLoadout}};

/// The local player's entity in every world.
pub const LOCAL_PLAYER: Id = Id { low: 1, high: 0x0000_0001_0000_0000 };

#[derive(Debug, Clone, Copy)]
pub struct LocalPlayer<'a> {
    pub entity: Id,
    pub team: Option<super::team::Team>,
    pub archetype: &'static str,
    /// Gameplay worlds use authoritative health snapshots for the local player and HUD.
    pub predict_health: bool,
    /// Zero initial health creates a Dead camera that survives world changes, even from the menu.
    pub initial_health: i32,
    /// Initial transform used by S3 when constructing the local player.
    pub initial_spawn: Option<Spawn>,
    pub environment: Id,
    pub time_of_day: Option<u32>,
    pub identity: Option<&'a crate::tickets::Player>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldKind {
    /// The main menu: a world-server instance (requires the client's -worldservermenu).
    Menu,
    /// A match world; an assigned plan selects its map region and player placement.
    Match,
    /// A Practice Zone instance assigned through the proxy's pvp_match service.
    Practice,
}

#[derive(Debug, Clone, Copy)]
pub struct World {
    pub kind: WorldKind,
    pub map: Id,
}

impl World {
    pub fn for_join(practice: bool, config: &Config) -> Self {
        match (practice, config.menu_world) {
            (true, _) => Self { kind: WorldKind::Practice, map: content::get().practice_zone.map },
            (false, true) => Self { kind: WorldKind::Menu, map: config.world_map },
            (false, false) => Self { kind: WorldKind::Match, map: config.world_map },
        }
    }

    pub fn player(&self, build: &Build) -> LocalPlayer<'static> {
        LocalPlayer {
            entity: LOCAL_PLAYER,
            team: None,
            archetype: "soldier",
            predict_health: self.kind == WorldKind::Menu,
            initial_health: 100,
            environment: Id::NULL,
            time_of_day: None,
            identity: None,
            initial_spawn: if self.kind == WorldKind::Practice && build.codec == Codec::Season3 {
                Some(content::get().practice_zone.spawn)
            } else {
                None
            },
        }
    }

    /// The ID table announcement, WorldInfo, the menu's playlists and a matchmaking token.
    /// Returns the session's ID table and the bootstrap frames.
    pub fn bootstrap(&self, build: &Build, token: &MatchmakingToken, profile: &PlayerData, team: Option<super::team::Team>,
        definitions: &[playlists::Definition])
        -> anyhow::Result<(IdTable, Vec<u8>)> {
        let player = LocalPlayer { team, ..self.player(build) };
        self.bootstrap_player(build, token, profile, player, definitions, None)
    }

    pub(crate) fn bootstrap_match(&self, build: &Build, token: &MatchmakingToken, profile: &PlayerData,
        plan: super::match_world::Plan, team: Option<super::team::Team>, identity: &crate::tickets::Player) -> anyhow::Result<(IdTable, Vec<u8>)> {
        let player = LocalPlayer { team, initial_spawn: Some(plan.spawn), environment: plan.loading.environment,
            time_of_day: Some(plan.loading.time_of_day),
            identity: Some(identity),
            ..self.player(build) };
        self.bootstrap_player(build, token, profile, player, &[], Some(plan))
    }

    fn bootstrap_player(&self, build: &Build, token: &MatchmakingToken, profile: &PlayerData, player: LocalPlayer<'_>,
        definitions: &[playlists::Definition], plan: Option<super::match_world::Plan>)
        -> anyhow::Result<(IdTable, Vec<u8>)> {
        let menu = self.kind == WorldKind::Menu;
        let playlists = menu.then(|| playlists::offered(definitions));
        let loadouts: Vec<_> = (0..build.custom_loadouts.count).map(|index| profile.loadouts.get(&index).cloned()
            .unwrap_or_else(|| CustomLoadout::new(&build.custom_loadouts.default))).collect();
        let mut wanted = world_info::ids(build, self.map, &player);
        if let Some(lists) = &playlists {
            wanted.extend(playlists::ids(lists));
        }
        if self.kind == WorldKind::Practice {
            wanted.extend(match_info::practice_ids());
        }
        if let Some(plan) = plan { wanted.extend(match_info::lobby_ids(plan.mode, Some(plan.map))); }
        wanted.extend(loadout::ids(&loadouts));
        let mut ids = IdTable::default();
        let added = ids.add(&wanted);
        let mut frames = events::id_table(build, 0, &added);
        frames.extend(world_info::event(build, self.map, &player, menu, &loadouts, &ids));
        if let Some(plan) = plan { frames.extend(super::world_layers::activate(build, &plan.loading.stream_tags)); }
        if let Some(lists) = &playlists {
            frames.extend(playlists::event(build.events.playlists, build.codec, lists, &ids));
        }
        frames.extend(token.event(build, &[], &ids)?);
        Ok((ids, frames))
    }
}
