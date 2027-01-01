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
    pub player_level: i32,
    pub player_xp: i32,
    pub prestige_level: i32,
    pub prestige_xp: i32,
    /// When the player started and finished their Prestige tracks.
    pub prestige_history: &'a [crate::backend::PrestigeRun],
    /// The player joins a running match: the client keeps its loading screen until the spawn area is loaded, then
    /// opens the kit selection and reports when the player may spawn.
    pub joins_in_progress: bool,
    /// The loadout the player last selected; the loadout menu opens on its tab.
    pub selected_loadout: Option<super::loadout::LoadoutId>,
    /// The offered playlists in the player's custom playlist. The client drops its own list in every world.
    pub custom_playlists: &'a [Id],
    /// The menu shows the player's rewards track.
    pub rewards_track: bool,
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
            player_level: 0,
            player_xp: 0,
            prestige_level: 0,
            prestige_xp: 0,
            prestige_history: &[],
            joins_in_progress: false,
            selected_loadout: None,
            custom_playlists: &[],
            rewards_track: false,
            initial_spawn: if self.kind == WorldKind::Practice && build.codec == Codec::Season3 {
                Some(content::get().practice_zone.spawn)
            } else {
                None
            },
        }
    }

    /// The ID table announcement, WorldInfo, the menu's playlists and a matchmaking token.
    /// Returns the session's ID table and the bootstrap frames.
    pub fn bootstrap(&self, build: &Build, token: &MatchmakingToken, profile: &PlayerData, player: LocalPlayer<'_>,
        definitions: &[playlists::Definition])
        -> anyhow::Result<(IdTable, Vec<u8>)> {
        self.bootstrap_player(build, token, profile, player, definitions, None)
    }

    pub(crate) fn bootstrap_match(&self, build: &Build, token: &MatchmakingToken, profile: &PlayerData,
        plan: super::match_world::Plan, spawn: Spawn, joins_in_progress: bool, team: Option<super::team::Team>,
        identity: &crate::tickets::Player) -> anyhow::Result<(IdTable, Vec<u8>)> {
        let player = LocalPlayer { team, initial_spawn: Some(spawn), joins_in_progress, environment: plan.loading.environment,
            time_of_day: Some(plan.loading.time_of_day),
            identity: Some(identity),
            ..self.player(build) };
        self.bootstrap_player(build, token, profile, player, &[plan.playlist()], Some(plan))
    }

    fn bootstrap_player(&self, build: &Build, token: &MatchmakingToken, profile: &PlayerData, player: LocalPlayer<'_>,
        definitions: &[playlists::Definition], plan: Option<super::match_world::Plan>)
        -> anyhow::Result<(IdTable, Vec<u8>)> {
        let menu = self.kind == WorldKind::Menu;
        // A search with a playlist that is gone finds no match.
        let custom_playlists: Vec<_> = profile.custom_playlists.iter().copied()
            .filter(|&id| menu && definitions.iter().any(|list| list.id == id)).collect();
        let player = LocalPlayer {
            custom_playlists: &custom_playlists,
            player_level: profile.progression.level.max(1),
            player_xp: profile.progression.xp.max(0),
            prestige_level: profile.progression.prestige_level.max(1),
            prestige_xp: profile.progression.prestige_xp.max(0),
            prestige_history: &profile.progression.prestige.history,
            selected_loadout: profile.selected_loadout,
            rewards_track: profile.rewards_track.is_some(),
            ..player
        };
        let mut playlists = (menu || plan.is_some()).then(|| playlists::offered(definitions));
        // A client that did not search itself has no playlist to search with after the match.
        if let (Some(lists), Some(plan)) = (&mut playlists, &plan) {
            for list in lists { list.rejoin_matchmaking &= plan.searched; }
        }
        let loadouts: Vec<_> = (0..build.custom_loadouts.count).map(|index| profile.loadouts.get(&index).cloned()
            .unwrap_or_else(|| CustomLoadout::new(&build.custom_loadouts.default))).collect();
        let mut wanted = world_info::ids(build, self.map, &player);
        if let Some(lists) = &playlists {
            wanted.extend(playlists::ids(lists));
        }
        if self.kind == WorldKind::Practice {
            wanted.extend(match_info::practice_ids());
        }
        if let Some(plan) = plan { wanted.extend(match_info::match_ids(plan.mode, plan.map)); }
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
