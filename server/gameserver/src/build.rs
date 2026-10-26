//! Supported client builds, read from data/builds/<name>/build.json. The server announces
//! its protocol version before the client identifies itself, so every build gets its own
//! listener. Event numbers are registry indices and differ per build.

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::backend::Slot;
use crate::wire::Id;

/// Codec family. Selects the encodings whose structure differs between builds, beyond
/// the numbers and counts the profile carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    Season2,
    Season3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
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
    /// Store UID and quantity pairs the client keeps as the local player's owned store items.
    pub owned_store_items: u16,
    /// Cosmetic requests (local agent, item UID), confirmed by sending them back.
    pub equip_pose: u16,
    pub equip_player_card: u16,
    pub equip_emoji_pack: u16,
    pub generic_command: u16,
    /// Menu playlists.
    pub playlists: u16,
    /// Client input batch (movement records and input actions).
    pub input_batch: u16,
    /// Server acknowledgement of the newest input record.
    pub input_ack: u16,
    /// Agent state snapshot (health, resources, ammunition and stamina).
    pub health_snapshot: u16,
    /// Native damage notification for the existing hit HUD and audio.
    pub damage_feedback: u16,
    /// Native per-player score records for the kill-score HUD.
    pub score_feedback: u16,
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
    /// Agent action list: the server applies replicated actions such as FactionUpdateAction.
    pub agent_actions: u16,
    /// Persistent object state: prop graph inputs (mask 4) and skill objects (mask 0x2000).
    pub object_state: u16,
    /// Removes persistent objects by UID, with the same masks and state group.
    pub object_removal: u16,
    pub throw_confirmation: u16,
    /// Native skill-graph start, sent by the client for its predictions and by the server.
    pub skill_start: u16,
    pub skill_stop: u16,
    /// Local skill-object prediction requests.
    pub skill_object_request: u16,
    /// Owner-scoped native data storage, including Practice zone and challenge HUD state.
    pub data_storage: u16,
    /// Result returned to a SpawnNPC graph node.
    pub spawn_result: u16,
    pub create_npc: u16,
    pub remove_entity: u16,
}

impl Events {
    /// The request and confirmation event of a cosmetic slot.
    pub fn equip(&self, slot: Slot) -> u16 {
        match slot {
            Slot::Pose => self.equip_pose,
            Slot::PlayerCard => self.equip_player_card,
            Slot::EmojiPack => self.equip_emoji_pack,
        }
    }

    /// The named events (build.json keys) of this build with their delimiters, for the admin console.
    pub fn named(&self) -> Vec<(String, u16)> {
        let serde_json::Value::Object(events) = serde_json::to_value(self).expect("event table") else {
            unreachable!("the event table serializes as an object")
        };
        events.into_iter().filter_map(|(name, delimiter)| Some((name, u16::try_from(delimiter.as_u64()?).ok()?))).collect()
    }
}

/// Indices in the client's action registry, used by input records and agent action lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Actions {
    pub navigation: u16,
    pub basic: u16,
    pub equip: u16,
    pub weapon: u16,
    pub throw: u16,
    pub impact: u16,
    pub faction: u16,
    pub weapon_state: Option<u16>,
}

/// Counts that differ between builds of the same codec family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Layout {
    /// Agent state counters in an NPC creation event; they are not hit points.
    pub npc_state_counters: usize,
    /// The native faction enum's "none" value; requests above it are invalid.
    pub faction_none: i32,
}

/// Build differences of the WorldInfo event, relative to the Season 3 struct offsets.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldInfoLayout {
    #[serde(rename = "intArrayLength")]
    pub int_array_len: usize,
    #[serde(rename = "byte1440")]
    pub byte_1440: bool,
    #[serde(rename = "idArrayLength")]
    pub id_array_len: usize,
    #[serde(rename = "collections3432")]
    pub collections_3432: usize,
    #[serde(rename = "int3500")]
    pub int_3500: i32,
    #[serde(rename = "collections4008")]
    pub collections_4008: usize,
    #[serde(rename = "member4784ThirdPart")]
    pub member_4784_third_part: bool,
    pub match_settings_extra_fields: bool,
    #[serde(rename = "map5360")]
    pub map_5360: bool,
    /// Feature switches the menu enables through WorldInfo; the frontend ignores their
    /// UbiServices values. Names the build does not know are left out.
    pub menu_switches: Vec<String>,
    /// Feature switches the menu hides, such as Season 3's battle pass tab.
    pub menu_hidden_switches: Vec<String>,
    /// Client features disabled in gameplay worlds until their server flow exists.
    pub game_disabled_switches: Vec<String>,
}

/// Numeric NavMesh state ID and stage; independent of the visual mutex-layer indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct NavMeshState {
    pub id: u64,
    pub stage: u16,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Practice {
    /// Indices in the world manager's layer-name table enabled for the Practice map.
    #[serde(rename = "mutexLayerIndices")]
    pub mutex_layers: Vec<u16>,
    /// Initial stamina in native resource units.
    pub initial_stamina: i32,
    pub navmesh_states: Vec<NavMeshState>,
    /// Original firing-range prop instances; empty until verified for this build.
    #[serde(rename = "rangeTargetProps")]
    pub range_targets: Vec<Id>,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Build {
    /// The build's folder name under data/builds.
    #[serde(skip)]
    pub name: String,
    pub app_build_id: String,
    pub protocol_version: u32,
    pub codec: Codec,
    pub events: Events,
    pub actions: Actions,
    pub layout: Layout,
    /// Maximum health of factions whose talent changes the base health, as the build's
    /// client computes it. The talent script raises only the maximum.
    pub faction_max_health: HashMap<i32, i32>,
    pub event_sources: EventSources,
    pub world_info: WorldInfoLayout,
    /// The "Player" archetype resource referenced by WorldInfo.
    pub player_profile: Id,
    pub practice: Practice,
    /// What a player without a saved choice wears; the client leaves an unconfirmed slot empty
    /// (a pose-less character stands in a T-pose). Cosmetics manager +0x658 pose, +0x668 player
    /// card (S3 221e430's fallback), +0x678 emoji pack; S2 keeps the same three side by side.
    pub default_cosmetics: HashMap<Slot, Id>,
    pub custom_loadouts: CustomLoadouts,
    #[serde(skip)]
    pub combat: Combat,
}

/// Values of the data-defined `BCShared_EventSourceType` enum (`tracked_statistics.fruit`),
/// which gains entries between builds. A score record's source selects its HUD icon.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventSources {
    pub headshot_kill: i32,
}

#[derive(Debug, Default, PartialEq, Deserialize)]
pub struct Combat {
    pub weapons: HashMap<Id, WeaponCombat>,
    pub modifiers: HashMap<Id, CombatBonus>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeaponCombat {
    pub damage: [f32; 3],
    pub ranges: [f32; 3],
    pub multipliers: [f32; 13],
    pub bullets_per_round: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CombatBonus {
    pub damage: f32,
    pub head_flat: f32,
    pub head_mod: f32,
    pub ranges: [f32; 3],
}

impl CombatBonus {
    pub fn add(&mut self, other: Self) {
        self.damage += other.damage;
        self.head_flat += other.head_flat;
        self.head_mod += other.head_mod;
        for (range, other) in self.ranges.iter_mut().zip(other.ranges) { *range += other; }
    }
}

/// The client's PlayerLoadoutSettings (S3 [[game+0x1a8]+0x310]).
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomLoadouts {
    /// myStandardCustomLoadoutCount: the "UNRANKED" custom loadouts a player has.
    pub count: usize,
    /// myDefaultCustomLoadout: what a custom loadout holds before the player edits it.
    pub default: DefaultLoadout,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultLoadout {
    pub primary: Id,
    pub primary_texture: String,
    pub secondary: Id,
    pub secondary_texture: String,
    pub skill: Id,
    pub gadget: Id,
}

static BUILDS: OnceLock<Vec<Build>> = OnceLock::new();

/// Reads every build profile under `data`; the server calls this once at startup.
pub fn load(data: &Path) -> anyhow::Result<()> {
    let builds = read(data)?;
    BUILDS.set(builds).map_err(|_| anyhow::anyhow!("build profiles are already loaded"))
}

fn read(data: &Path) -> anyhow::Result<Vec<Build>> {
    let folder = data.join("builds");
    let mut builds = Vec::new();
    for entry in std::fs::read_dir(&folder).with_context(|| format!("cannot read {}", folder.display()))? {
        let folder = entry?.path();
        let path = folder.join("build.json");
        let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let mut build: Build = serde_json::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
        let path = folder.join("combat.json");
        let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        build.combat = serde_json::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
        for weapon in build.combat.weapons.values() {
            anyhow::ensure!(weapon.damage.iter().chain(&weapon.multipliers).all(|n| n.is_finite() && *n >= 0.)
                && weapon.ranges.iter().all(|n| n.is_finite() && *n > 0.)
                && weapon.ranges.windows(2).all(|n| n[0] <= n[1])
                && (1..=64).contains(&weapon.bullets_per_round), "invalid weapon combat data in {}", path.display());
        }
        for bonus in build.combat.modifiers.values() {
            anyhow::ensure!([bonus.damage, bonus.head_flat, bonus.head_mod].iter().chain(&bonus.ranges)
                .all(|n| n.is_finite()), "non-finite weapon modifier in {}", path.display());
        }
        build.name = folder.file_name().context("build folder name")?.to_string_lossy().into_owned();
        builds.push(build);
    }
    anyhow::ensure!(!builds.is_empty(), "{} contains no build profiles", folder.display());
    // Highest folder name first, as the services list them.
    builds.sort_by(|a, b| b.name.cmp(&a.name));
    Ok(builds)
}

pub fn all() -> &'static [Build] {
    #[cfg(test)]
    return BUILDS.get_or_init(|| read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")).unwrap());
    #[cfg(not(test))]
    BUILDS.get().expect("build profiles are loaded at startup")
}

/// Finds a build by folder name or ubi-appbuildid.
pub fn find(key: &str) -> Option<&'static Build> {
    all().iter().find(|build| build.name == key || build.app_build_id == key)
}

#[cfg(test)]
pub fn season2() -> &'static Build {
    find("season2").unwrap()
}

#[cfg(test)]
pub fn season3() -> &'static Build {
    find("season3").unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn builds_are_found_by_name_and_app_build_id() {
        assert_eq!(find("main_1963").unwrap().name, "season3");
        assert_eq!(find("season3").unwrap().app_build_id, "main_1963");
        assert_eq!(find("s02_65").unwrap().codec, Codec::Season2);
        assert!(find("beta").is_none());
    }

    #[test]
    fn the_season2_player_profile_matches_the_native_registry_capture() {
        let capture: Value = serde_json::from_str(include_str!("../test/fixtures/season2-player-profile.json")).unwrap();
        assert_eq!(capture["name"], "Player");
        assert_eq!(season2().player_profile, Id::from_guid(capture["guid"].as_str().unwrap()).unwrap());
    }
}
