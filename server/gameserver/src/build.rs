//! Supported client builds, read from data/builds/<name>/build.json. The server announces
//! its protocol version before the client identifies itself, so every build gets its own
//! listener. Event numbers are registry indices and differ per build.

use std::collections::{HashMap, HashSet};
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

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Incendiary {
    pub damage: u32,
    pub tick_ms: u64,
    pub burn_ms: u64,
    /// Passive talent UID (`factionattribute_ApplyBurnOnShotsFired`) attributed for burn ticks and kills.
    pub talent: Id,
    /// The passive's drawback, from the talent's `myBonusList`: change of the weapon's short, medium and long range.
    pub ranges: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Events {
    pub booster_activate: Option<u16>,
    pub booster_consumed: Option<u16>,
    pub booster_status: Option<u16>,
    pub map_vote: u16,
    pub map_ballot: u16,
    pub map_vote_winner: Option<u16>,
    pub talent_rule: Option<u16>,
    pub shield_state: Option<u16>,
    pub pulse_creation: Option<u16>,
    pub validate_targets: Option<u16>,
    /// `ValidateCameraInfo`'s request and answer (S3 378).
    pub validate_camera: Option<u16>,
    pub continuous_fire: Option<u16>,
    pub skill_variables: Option<u16>,
    /// A node's output values, sent by the graph's owner (S3 42).
    pub graph_outputs: Option<u16>,
    pub melee_push: Option<u16>,
    /// Puts an enemy on the minimap, or takes them off it (S3 524, handler `180c3b0`).
    pub agent_perceived: Option<u16>,
    pub pulse_state: Option<u16>,
    pub metadata_sync: Option<u16>,
    pub skill_node_finished: Option<u16>,
    /// The owner held the ability button until an owned graph's `CancelSkill` node finished.
    pub skill_cancelled: Option<u16>,
    /// An owned graph's `InteractionNode` reports an agent's interaction.
    pub skill_interaction: u16,
    pub id_table: u16,
    pub world_info: u16,
    pub client_player_ready: u16,
    pub enter_world: u16,
    pub spawn_transition: u16,
    /// Pre-streams the upcoming spawn position (S3 452, `sub_7FF72C840600` -> `sub_7FF72C2211E0`),
    /// setting streaming focus slot 0 so the InGame PvP spawn transition skips the cell-mesh wait.
    #[serde(default)]
    pub prestream_spawn: Option<u16>,
    /// Returns a player to their own agent (S3 300, `sub_7FF72C857360`); it also restarts the native streaming wait.
    #[serde(default)]
    pub release_control: Option<u16>,
    pub teleport_finished: u16,
    pub client_spawn_state: u16,
    /// The steps of joining a running match (S3 484, Xbox `BCShared_PvPAgentJoinedInProgressEvent`); without it the
    /// server opens the kit selection itself.
    #[serde(default)]
    pub join_in_progress: Option<u16>,
    pub stream_tags: u16,
    pub match_player: u16,
    /// A player's scoreboard score (PvPScoreManager, S3 13): agent, then the signed score.
    pub pvp_score: u16,
    pub exit_afterlife: u16,
    pub leave_match: u16,
    /// Announces that the player moves to another server (S3 442, handler `180f460`). With reason 4 the client
    /// keeps its matchmaking state, and with it the selected playlist, across the move.
    #[serde(default)]
    pub change_server: Option<u16>,
    pub matchmaking_token: u16,
    pub request_matchmaking_token: u16,
    pub match_info: u16,
    pub game_mode_state: u16,
    pub game_mode_durations: u16,
    pub team_scores: u16,
    /// The agents a visibility sensor sees (S3 7); not reconstructed for Season 2.
    pub agent_visibility: Option<u16>,
    /// The winning teams the post-game screens show (S3 278); the Season 2 counterpart is not reconstructed.
    pub match_winners: Option<u16>,
    /// The retained match result the post-game screens list (S3 285); not reconstructed for Season 2.
    pub match_results: Option<u16>,
    /// Authored winner-circle stage transforms, shared by both teams.
    pub player_presentation_transforms: u16,
    /// A cutscene state change for the recipient's local soldier (S3 115); not reconstructed for Season 2.
    pub cutscene_change: Option<u16>,
    pub set_team: u16,
    pub teammates: u16,
    pub profile_operation: u16,
    pub change_loadout_name: u16,
    /// Store UID and quantity pairs the client keeps as the local player's owned store items.
    pub owned_store_items: u16,
    /// Cosmetic requests (local agent, item UID), confirmed by sending them back.
    pub equip_pose: u16,
    pub equip_player_card: u16,
    pub equip_emoji_pack: u16,
    pub equip_badge: u16,
    pub generic_command: u16,
    pub playlists: u16,
    pub input_batch: u16,
    pub input_ack: u16,
    /// Individual command receipts; the Season 2 counterpart is not reconstructed.
    pub input_receipt: Option<u16>,
    /// Agent state snapshot (health, resources, ammunition and stamina).
    pub health_snapshot: u16,
    pub damage_feedback: u16,
    /// Initial full sync of GameplayStatisticInstance counters, history and career stats (S3 23, S2 20).
    #[serde(default)]
    pub gameplay_statistics_initial: Option<u16>,
    /// Live update of GameplayStatisticInstance counters (S3 24, S2 21), driving the HUD killstreak counter.
    #[serde(default)]
    pub gameplay_statistics_update: Option<u16>,
    /// Weapon XP and weapon level map sync (S3 47, S2 44).
    #[serde(default)]
    pub weapon_xp_sync: Option<u16>,
    /// Character level-up HUD achievement notification popup (S3 505).
    #[serde(default)]
    pub character_level_up: Option<u16>,
    /// Weapon level-up HUD achievement notification popup (S3 506).
    #[serde(default)]
    pub weapon_level_up: Option<u16>,
    /// The local player's record update carrying the character mastery tier (S3 477).
    #[serde(default)]
    pub player_record: Option<u16>,
    /// The local agent's character XP and level map, read by faction mastery (S3 572).
    #[serde(default)]
    pub character_xp_sync: Option<u16>,
    /// Player XP and level update (S3 440, S2 439).
    #[serde(default)]
    pub xp_update: Option<u16>,
    /// A party member's record in the match (S3 29, serializer `25cac80`, handler `17ffde0`).
    #[serde(default)]
    pub party_member: Option<u16>,
    /// Challenge catalog and achievement completion (S3 19, S2 16).
    #[serde(default)]
    pub challenge_status: Option<u16>,
    /// A legacy challenge group opt-in: the cancelled and the started group (S3 530).
    #[serde(default)]
    pub legacy_opt_in: Option<u16>,
    /// The playlists the player ticked for their custom playlist (S3 507).
    #[serde(default)]
    pub custom_playlists: Option<u16>,
    /// Prestige gear unlock via Prestige Token or tier reward (S3 565, S2 561).
    #[serde(default)]
    pub prestige_unlock_gear: Option<u16>,
    /// Client request to start the next Prestige track (S3 566, S2 562).
    #[serde(default)]
    pub prestige_start_request: Option<u16>,
    /// Full Prestige state sync: isPrestiging, canPrestige, tokenCount, locked track/vault gear (S3 567, S2 563).
    #[serde(default)]
    pub prestige_sync: Option<u16>,
    /// Prestige token count update (S3 568, S2 564).
    #[serde(default)]
    pub prestige_token_count: Option<u16>,
    /// A player's death for the kill feed: identities, killer and weapon.
    pub death_info: u16,
    /// A victim's emoji reaction to their kill feed entry; the Season 2 counterpart is not reconstructed.
    pub kill_reaction: Option<u16>,
    pub mvp_emoji_vote: u16,
    pub mvp_emoji_update: u16,
    /// The client's game clock in whole seconds (S3 334); the respawn timer is stamped with it.
    pub game_clock: Option<u16>,
    /// A dead agent's respawn and forced-respawn countdowns for the death screen (S3 480).
    pub respawn_timer: Option<u16>,
    pub score_feedback: u16,
    pub agent_action: u16,
    pub navmesh_sync: u16,
    /// Server confirmations of navigation (mantle, vault, ladder) and weapon input actions.
    pub navigation_action: u16,
    pub weapon_action: u16,
    pub inventory_add: u16,
    pub inventory_equip: u16,
    pub inventory_destroy: u16,
    /// Agent action list: the server applies replicated actions such as FactionUpdateAction.
    pub agent_actions: u16,
    /// Persistent object state: prop graph inputs (mask 4), interactions (mask 2), capture points (mask 1 << 26)
    /// and skill objects (mask 0x2000).
    pub object_state: u16,
    /// Damage to skill objects (S3 149, `17f7900`): lowers the object's health and feeds its graph's damage listener.
    #[serde(default)]
    pub object_damage: Option<u16>,
    /// `PvPGameModeTeamRole` (None, Attacker, Defender) of each of the twelve native teams.
    pub team_roles: Option<u16>,
    pub game_mode_overtime: Option<u16>,
    /// The secondary countdown timer (S3 487, `OrganizedPvP:GetPvPSecondaryTimerInfo`), used by Occupy for zone
    /// unlock and expiration countdowns.
    #[serde(default)]
    pub game_mode_secondary_timer: Option<u16>,
    pub game_mode_round: Option<u16>,
    pub game_mode_notification: Option<u16>,
    /// The game mode's dynamic props (S3 469, `BCShared_GameModeDynamicPropManagerNetworkEvent`): the props players
    /// can collect, which the mode HUDs list with `GetGameModeDynamicPropsNode`.
    pub game_mode_dynamic_props: Option<u16>,
    /// Game mode countdown timers (S3 472, `BCShared_GameModeReplicatedTimerNetworkEvent`), such as Escort's time to beat.
    pub game_mode_timers: Option<u16>,
    /// Escort's checkpoint volumes (S3 468, `BCShared_GameModeCheckpointVolumeDataNetworkEvent`).
    pub game_mode_checkpoints: Option<u16>,
    /// Game mode tracked entities (S3 489, `BCShared_PvPGameModeTrackedEntityNetworkEvent`): the payload and who
    /// stands at it.
    pub tracked_entities: Option<u16>,
    /// The preset loadouts and the factions the selection offers (S3 478 and 464).
    pub loadout_rules: Option<u16>,
    pub faction_rules: Option<u16>,
    /// How many players of a team may choose each ability (S3 466). The client adds every one it receives.
    pub ability_limits: Option<u16>,
    /// Whether an agent may use its ability (S3 10).
    pub ability_usage: Option<u16>,
    /// The game mode's tracked path (S3 490, `BCShared_PvPGameModeTrackedPathNetworkEvent`).
    pub tracked_path: Option<u16>,
    /// Puts an NPC on a baked spline (S3 398, `RShared_NPCSplineNetworkEvent`), changes its speed (399) or its
    /// progress (400).
    pub npc_spline: Option<u16>,
    pub npc_spline_speed: Option<u16>,
    pub npc_spline_progress: Option<u16>,
    /// Removes persistent objects by UID, with the same masks and state group.
    pub object_removal: u16,
    pub weapon_pickup: Option<u16>,
    /// A player starts or stops an interaction with a prop (S3 257), sent by the client.
    pub interaction: Option<u16>,
    /// A player who is out for the round asks to watch a teammate; the server confirms with the same event (S3 339).
    #[serde(default)]
    pub spectator_target: Option<u16>,
    /// Makes a spectator pick another target (S3 225).
    #[serde(default)]
    pub next_spectator_target: Option<u16>,
    /// The camera of a player someone watches through their eyes, which that player's client streams (S3 396).
    #[serde(default)]
    pub spectator_camera: Option<u16>,
    /// A spectator enters or leaves their target's view; to the target, whether to stream its camera (S3 397).
    #[serde(default)]
    pub spectator_view: Option<u16>,
    /// What players may watch besides their teammates (S3 529, `BCShared_PvPUpdateRegisteredSpectatorTargets`).
    #[serde(default)]
    pub registered_spectator_targets: Option<u16>,
    pub throw_confirmation: u16,
    /// Native skill-graph start, sent by the client for its predictions and by the server.
    pub skill_start: u16,
    pub skill_stop: u16,
    pub skill_object_request: u16,
    /// Owner-scoped native data storage, including Practice zone and challenge HUD state.
    pub data_storage: u16,
    pub spawn_result: u16,
    pub create_npc: u16,
    /// An NPC's path waypoints and speed (`RShared_NPCMotionPlanNetworkEvent`, S3 28).
    pub npc_motion_plan: Option<u16>,
    pub ai_component: Option<u16>,
    /// An NPC's animation command (`RShared_AIAnimNetworkEvent`, S3 48): the agent, an animation name and a kind.
    pub ai_anim: Option<u16>,
    /// Plays an audio event on an agent (S3 80, serializer `232bb20`: the agent, then the audio event).
    pub agent_audio: Option<u16>,
    /// Another player's agent.
    pub create_player: Option<u16>,
    /// Another player's input records, relayed to drive their agent.
    pub relayed_input: Option<u16>,
    pub remove_entity: u16,
    /// ADS (`CatcherVolumeModifierNetworkEvent`, S3 389, S2 387): target owner, position, throw counter, live flag.
    pub catcher: u16,
}

impl Events {
    pub fn equip(&self, slot: Slot) -> u16 {
        match slot {
            Slot::Pose => self.equip_pose,
            Slot::PlayerCard => self.equip_player_card,
            Slot::EmojiPack => self.equip_emoji_pack,
            Slot::Badge(_) => self.equip_badge,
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
    pub skill_cooldown: Option<u16>,
    /// S2 only: the skill-weapon deploy action (registry 13).
    pub skill_deploy: Option<u16>,
    /// S3 dash-to-target action (DashToTarget skill node); absent in S2.
    #[serde(default)]
    pub dash: Option<u16>,
    /// S3 ground weapon-drop action sent on weapon swaps (registry 6, serializer `2247290`).
    #[serde(default)]
    pub weapon_drop: Option<u16>,
}

/// Counts that differ between builds of the same codec family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Layout {
    /// Levels in an agent creation event, one per XP type from type 8 on.
    #[serde(rename = "npcStateCounters")]
    pub agent_levels: usize,
    /// The native faction enum's "none" value; requests above it are invalid.
    pub faction_none: i32,
    /// A talent-rule record's int after the optional byte (S3 record +172); S2 records (176 bytes) have none.
    pub talent_rule_int: bool,
    /// The ints after a match result row's level (S3 285 34, S2 281 20).
    pub result_row_ints: usize,
    /// The match result's trailing record (S3 result +57328 `266d9a0`, S2 +53280 `1b22430`): its ints after the
    /// leading list and the lists after them.
    pub result_trailer_ints: usize,
    pub result_trailer_lists: usize,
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
    /// Enabled in menu and gameplay worlds.
    pub enabled_switches: Vec<String>,
    /// Feature switches the menu enables through WorldInfo; the frontend ignores their
    /// UbiServices values. Names the build does not know are left out.
    pub menu_switches: Vec<String>,
    /// Feature switches the menu hides, such as Season 3's battle pass tab.
    pub menu_hidden_switches: Vec<String>,
    /// Menu switches that show the backend's rewards track on the battle pass screen; it stays hidden without one.
    #[serde(default)]
    pub rewards_track_switches: Vec<String>,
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
    /// The unreleased zombie horde; absent in builds without it.
    pub horde: Option<PracticeHorde>,
}

/// `scr_trainingfield_hordemodemanager`'s NPC and props: shot buttons start or stop the horde and set its
/// starting wave, an in-world panel shows the wave.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PracticeHorde {
    /// `NPC_Hostile_Default_Zombie` and its faction.
    pub zombie: Id,
    pub zombie_faction: Id,
    pub start_button: Id,
    /// +1, +5 and +10 to the starting wave.
    pub skip_buttons: [Id; 3],
    pub reset_button: Id,
    /// The wave spawner's portal groups (world `PortalGroup_ZombieHorde_1` to `4`), in activation order.
    pub portal_groups: Vec<Vec<HordePortal>>,
    /// The spawner's "Portal Group Activation Ramp": wave and active group count keys.
    pub portal_group_ramp: Vec<(f32, f32)>,
    /// `scr_trainingfield_findrabbitsminigame`'s Rabbid props: shooting all of them unlocks the buttons.
    pub rabbids: [Id; 9],
}

/// A zombie spawn portal: where a zombie appears, after a delay within the range, one at a time.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HordePortal {
    pub position: [f32; 3],
    pub delay_ms: [u64; 2],
    /// Priority portals spawn first.
    pub priority: bool,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Build {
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
    #[serde(default)]
    pub faction_burn_mitigation: HashMap<i32, f32>,
    /// Passive talents that prevent acquisition by AI abilities and devices.
    #[serde(default)]
    pub tech_targeting_immunity: HashSet<Id>,
    /// Factions whose weapon hits set the victim on fire (Cleaners' Incendiary Rounds).
    #[serde(default)]
    pub incendiary_rounds: HashMap<i32, Incendiary>,
    #[serde(default)]
    pub revved: HashMap<i32, Revved>,
    pub burn_status: Option<crate::content::SelfStatus>,
    /// Ability mechanics whose client scripts have been verified for this build.
    pub ability_mechanics: HashSet<Id>,
    /// Equipment reconstructed for this build only; shared item grants otherwise stay unchanged.
    #[serde(default)]
    pub ability_equipment: HashMap<Id, AbilityEquipment>,
    /// Explosions of abilities by item: S3 graphs read them from `bc_skill_dictionary` attributes, S2 graphs hold
    /// their own constants.
    pub blasts: HashMap<Id, crate::content::Blast>,
    /// Smoke clouds of gadgets by item; the builds' impact graphs shape them differently.
    pub smoke_clouds: HashMap<Id, crate::content::SmokeCloud>,
    /// Server-flown rounds of ability weapons by item; an entry in `blasts` makes the round explode.
    #[serde(default)]
    pub projectile_weapons: HashMap<Id, crate::content::ProjectileWeapon>,
    /// The `WaitForSource` node from which S2's Hijack graph reports its own candidates (S3 asks for
    /// validation instead, event `validateTargets`).
    pub hijack_outputs_node: Option<i32>,
    /// S2's Spiderbot (v1): a hunter instead of S3's escort, with its own template and graph waits.
    pub spiderbot_hunter: Option<SpiderbotHunter>,
    /// The post-game MVP scene (`scr_bc_lt_mvp`).
    pub mvp_scene: Option<MvpScene>,
    /// Ultimate weapons by item whose fire switch damages the enemies around the shooter.
    #[serde(default)]
    pub area_weapons: HashMap<Id, crate::content::AreaWeapon>,
    /// Deployed devices whose cooldown and health differ in this build from the content's.
    #[serde(default)]
    pub deployed_npcs: HashMap<Id, DeployedNpcValues>,
    /// Network ID of the replicated Float `BattleCat/Skill013_AcquireTime` the Scrap Turret's alert graph reads:
    /// its index among the replicated variables of `_bc_metadata.juice`.
    pub turret_acquire_metadata: Option<i32>,
    /// Replicated Integer `BattleCat/Skill017_DestroyedGadgetCount`, read by the blocked-gadget HUD.
    pub ads_destroyed_gadget_metadata: i32,
    /// The Flash Shield deploy graph's `WaitForSource` before each flash (S3 45690). S2's graph flashes
    /// straight from its shoot listener, so the server only applies the blind.
    pub flash_shield_wait_node: Option<i32>,
    /// Native match charge rules; absent for builds whose rules are not reconstructed.
    pub ultimate_charge: Option<UltimateCharge>,
    /// Authored default announcer item UIDs by faction; empty until reconstructed for a build.
    pub faction_announcers: HashMap<i32, Id>,
    pub event_actions: EventActions,
    pub event_sources: EventSources,
    /// `ScoreData` "Healing" `myScore` (`score_data.juice`): the score for every 10 health healed on a teammate.
    pub heal_score: i32,
    pub world_info: WorldInfoLayout,
    /// The "Player" archetype resource referenced by WorldInfo.
    pub player_profile: Id,
    pub practice: Practice,
    /// Missing cosmetic confirmations leave slots empty, including the pose (T-pose).
    pub default_cosmetics: HashMap<Slot, Id>,
    pub custom_loadouts: CustomLoadouts,
    #[serde(skip)]
    pub combat: Combat,
    #[serde(skip)]
    pub matchmaking: MatchCatalog,
}

/// The post-game MVP scene: the male and female `.mcutscene` of each MVP animation cosmetic (`myMVPAnimation`, mapped by
/// `bc_ui_get_mvp_cutscene_uid`), all baked in the map's MVP stage, and the client's fallback (BottleShoot).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MvpScene {
    pub male_cutscene: Id,
    pub female_cutscene: Id,
    pub poses: HashMap<Id, MvpCutscenes>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct MvpCutscenes {
    pub male: Id,
    pub female: Id,
}

impl MvpScene {
    /// The cutscene of the player's MVP animation (the menu "pose" cosmetic).
    pub fn cutscene(&self, pose: Id, female: bool) -> Id {
        let fallback = MvpCutscenes { male: self.male_cutscene, female: self.female_cutscene };
        let cutscenes = self.poses.get(&pose).copied().unwrap_or(fallback);
        if female { cutscenes.female } else { cutscenes.male }
    }
}

/// The v1 Spiderbot (`npc_skill020`, `bhv_skill_skill020`): it stays with its controller until it sees a hostile
/// soldier, chases them and shocks them from `jump_distance` (`skill_player_skill020_facejump`), then dies.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpiderbotHunter {
    pub npc_template: Id,
    pub lifetime_ms: u64,
    /// The deploy graph's `WaitForSource` nodes with source Server; each waits for the server's (empty) answer.
    pub server_nodes: [i32; 2],
    /// The same wait in the graph's owner listener: a client that sees the bot change owner (Hijack) waits here.
    pub owner_change_node: i32,
    /// The graph kills the bot when its target is this far; it hunts only within it and in sight.
    pub chase_range: f32,
    pub jump_distance: f32,
    /// `skill_player_skill020_facejump`, which the behavior tree runs on the bot with its target (pin 200).
    pub jump_script: Id,
    /// The jump lasts this long (`Jump Duration`); the shock starts when it lands.
    pub jump_ms: u64,
    /// The leaping bot's hitbox, which the jump's head-collision graph requests at this node
    /// (`RequestSpawnSkillObject`). Each client shows the leap once the object exists.
    pub jump_object_type: u32,
    pub jump_object_node: i32,
    /// The `skill020` shock: a talent action of its rule, the rule's status graph and duration.
    pub shock_action: Id,
    pub shock_script: Id,
    pub shock_ms: u64,
    /// The rule's `ApplyDamageOrHealing`: this much in total over the shock, in ticks.
    pub shock_damage: f32,
    pub shock_tick_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployedNpcValues {
    pub cooldown_ms: u64,
    pub max_health: u16,
    pub base_health: u16,
}

#[derive(Debug, PartialEq, Deserialize)]
pub struct AbilityEquipment {
    pub module: crate::content::Module,
    pub ammo: crate::content::Ammo,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Revved {
    pub thresholds: [u32; 3],
    pub rpm_per_tier: f32,
    /// The extra rate of fire per tier while a signature weapon (ultimate or M79) is held.
    pub signature_rpm: [f32; 3],
}

impl Revved {
    pub fn tier(self, kills: u32) -> u32 { self.thresholds.iter().filter(|&&threshold| kills >= threshold).count() as u32 }

    pub fn rpm(self, kills: u32, signature: bool) -> f32 {
        let tier = self.tier(kills) as usize;
        tier as f32 * self.rpm_per_tier + if signature && tier > 0 { self.signature_rpm[tier - 1] } else { 0. }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UltimateCharge {
    pub starting_charge: i32,
    pub kill: i32,
    pub damage_assist: i32,
    pub kill_assist: i32,
    pub skill_destroyed: i32,
}

#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchCatalog {
    /// Bots can fill this build's matches (`game::bots`).
    #[serde(default)]
    pub player_bots: bool,
    pub random_vote_id: Id,
    pub modes: Vec<MatchMode>,
    pub maps: Vec<MatchMap>,
    /// `pvpspawnsettings.juice`, by name.
    pub respawn_presets: HashMap<String, RespawnPreset>,
    pub playlists: Vec<MatchPreset>,
}

/// Weights by distance in metres or by seconds.
pub type Curve = Vec<(f32, f32)>;

/// What makes a spawn point good or bad. The distances are to the nearest one of a kind.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RespawnPreset {
    pub sight: Option<RespawnSight>,
    pub ally_death: Option<RespawnAllyDeath>,
    #[serde(default)]
    pub since_used: Curve,
    /// A soldier of either team.
    #[serde(default)]
    pub agent: Curve,
    #[serde(default)]
    pub ally: Curve,
    #[serde(default)]
    pub enemy: Curve,
    #[serde(default)]
    pub enemy_point: Curve,
    #[serde(default)]
    pub ally_point: Curve,
    #[serde(default)]
    pub neutral_point: Curve,
    #[serde(default)]
    pub active_hill: Curve,
    #[serde(default)]
    pub locked_hill: Curve,
    /// A point below this weight is unsafe.
    #[serde(default)]
    pub safe_weight: f32,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RespawnSight {
    /// How far an enemy who sees the point counts, whichever way they face.
    pub range: f32,
    pub weight: f32,
    /// The cone an enemy faces: its length, full angle in degrees and weights by distance.
    pub cone_range: f32,
    pub cone_angle: f32,
    pub cone: Curve,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RespawnAllyDeath {
    pub distance: f32,
    pub age_ms: u64,
    pub weight: f32,
}

/// `PvPMapModeSettings` of a map and mode.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RespawnSettings {
    pub preset: String,
    /// In the order of the mode's respawn sectors.
    pub sectors: Vec<SectorRule>,
}

/// How often a safe sector is chosen, and how many unsafe points it may have to count as one.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct SectorRule {
    pub weight: usize,
    pub unsafe_points: usize,
}

impl MatchCatalog {
    /// A native mode, or the variant of it.
    pub fn mode(&self, id: Id, variant: i32) -> Option<&MatchMode> {
        self.modes.iter().find(|mode| mode.id == id && mode.variant_type == variant)
    }
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchPreset {
    pub key: String,
    pub name: String,
    pub id: Id,
    pub label: Id,
    pub label_version: u32,
    pub screen: i32,
    pub modes: Vec<String>,
    pub maps: Vec<String>,
    pub minimum_players: u32,
    pub maximum_players: u32,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchMode {
    pub key: String,
    pub name: String,
    pub id: Id,
    pub playlist: Id,
    pub label: Id,
    pub label_version: u32,
    /// The mode's HUD and large icon sprites (`pvpgamemodes.juice` myIconSprite, myLargeIconSprite); the
    /// Season 2 MatchInfo fields are not reconstructed.
    pub icon_sprite: Option<String>,
    pub large_icon_sprite: Option<String>,
    pub native_type: i32,
    /// `PvPGameModeVariantType`; 0 for the mode itself. A variant shares its base mode's `id` and native type.
    #[serde(default)]
    pub variant_type: i32,
    /// The key of the mode a variant plays on: its spawns and challenges.
    #[serde(default)]
    pub base: Option<String>,
    pub rules: Option<MatchRules>,
}

impl MatchMode {
    pub fn base(&self) -> &str { self.base.as_deref().unwrap_or(&self.key) }
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchRules {
    pub state_durations_ms: [u64; 22],
    pub score_limit: i32,
    /// Team score for killing another team's player; 0 when kills do not score.
    pub kill_score: i32,
    /// A dead player may ask to respawn after this delay: `myIndividualRespawnDelay`.
    pub respawn_delay_ms: u64,
    /// A dead player respawns after this delay without asking: `myIndividualRespawnDelay` plus
    /// the additional `myIndividualForcedRespawnDelay` (pvprespawnsettings.fruit).
    pub forced_respawn_delay_ms: u64,
    /// Teams take turns attacking; Alpha attacks first.
    #[serde(default)]
    pub attack_defend: bool,
    /// Both teams capture and hold the map's Domination points, which score for their owner.
    #[serde(default)]
    pub capture_points: bool,
    /// Rounds of the match definition: the most a match plays.
    #[serde(default = "one_round")]
    pub rounds: i32,
    /// Round wins that end the match (`SetRoundBasedGameMode`).
    #[serde(default = "one_round")]
    pub rounds_to_win: i32,
    /// Team Elimination: one life per round; a knockout wins the round, expiry draws it, and this many draws end the match.
    #[serde(default)]
    pub elimination_draws: Option<i32>,
    /// FactionAndLoadoutSelection after the first round (`mySubsequentTimeInState`), when it differs.
    #[serde(default)]
    pub later_selection_ms: Option<u64>,
    /// Time added to the round for each captured zone: `Control2_CaptureBonusTime`.
    #[serde(default)]
    pub capture_bonus_ms: u64,
    /// Time for the overtime meter to empty without capture activity.
    #[serde(default)]
    pub overtime_depletion_ms: u64,
    /// Overtime starts depleting after this long even if attackers stay on a zone.
    #[serde(default)]
    pub overtime_max_active_ms: u64,
    /// Scripted RoundEnd duration before the next round's faction selection.
    #[serde(default)]
    pub between_rounds_ms: u64,
    /// Team Elimination's trophy, which wins the round for the team that touches it.
    #[serde(default)]
    pub trophy: Option<TrophyRules>,
    /// Escort's payload: the attackers push it along the map's path.
    #[serde(default)]
    pub escort: Option<EscortRules>,
    /// Occupy (`scr_pvp_hdp`): a single rotating capture zone with an unlock countdown and a score tick.
    #[serde(default)]
    pub occupy: Option<OccupyRules>,
    /// Hot Shot (`scr_pvp_gm_012`): killed soldiers drop bounties that score for the team that collects them.
    #[serde(default)]
    pub hot_shot: Option<HotShotRules>,
    /// Bomb! (`scr_pvp_gm_017`): the attackers plant a detonator that the defenders defuse, with one life per round.
    #[serde(default)]
    pub bomb: Option<BombRules>,
    /// The attackers of a one-life mode change once, after this many rounds; without it they change every round.
    #[serde(default)]
    pub swap_after: Option<i32>,
    /// What each round allows, in play order; a match longer than the list repeats its last entry.
    #[serde(default)]
    pub round_rules: Vec<RoundRules>,
    /// `FactionSkill_RANKED`: each ability only once in a team.
    #[serde(default)]
    pub unique_abilities: bool,
    /// The mode's entries of `ultimate_settings.juice`, where they replace the build's.
    #[serde(default)]
    pub ultimate_charge: Option<UltimateCharge>,
}

impl MatchRules {
    /// Soldiers have one life per round and return at the next one's initial spawns.
    pub fn one_life(&self) -> bool {
        self.elimination_draws.is_some() || self.bomb.is_some()
    }
}

/// `game_mode_rules.juice`: what soldiers may use in a round.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoundRules {
    /// The preset loadouts to choose from; empty for the player's own choice.
    #[serde(default)]
    pub loadouts: Vec<Id>,
    /// `SkillsAvailable` off: no abilities, but ultras stay.
    #[serde(default)]
    pub no_abilities: bool,
    /// The factions the attackers and the defenders may play; empty for all.
    #[serde(default)]
    pub factions: [Vec<i32>; 2],
}

impl RoundRules {
    pub fn factions_of(&self, attacks: bool) -> &[i32] { &self.factions[usize::from(!attacks)] }
}

/// `scr_pvp_gm_017`, its phase attributes and `gm017_hold_interaction_setting`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BombRules {
    /// The time from the plant to the explosion.
    pub fuse_ms: u64,
    pub plant_ms: u64,
    pub defuse_ms: u64,
    /// The detonator's collection radius.
    pub pickup_radius: f32,
    /// Ultra charge for a plant and a defuse.
    pub objective_charge: i32,
    /// Ultra charge for a kill near a terminal, and how near that is (`NearGM017ObjectiveDistance`).
    pub near_kill_charge: i32,
    pub near_kill_radius: f32,
    /// The `DynamicPropSpawnInfo` of the terminals and the detonator.
    pub terminal_prop: String,
    pub detonator_prop: String,
    /// `ultimate_settings.juice` "Survival": Ultra charge for every interval alive.
    #[serde(default)]
    pub survival_charge: i32,
    /// Defuse: Ultra charge for dying.
    #[serde(default)]
    pub death_charge: i32,
    #[serde(default)]
    pub ultra_pickups: Option<UltraPickupRules>,
}

/// Defuse's Ultra pickups (`scr_pvp_pick_up_manager`), collected by holding an interaction.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UltraPickupRules {
    pub prop: String,
    pub hold_ms: u64,
    pub charge: i32,
    /// How many appear in each round, each in another sector of the map.
    pub per_round: Vec<usize>,
}

/// `scr_pvp_gm_012` and its `pvp_gamemodes_dictionnary` HotShot attributes.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HotShotRules {
    /// The `DynamicPropSpawnInfo` of a bounty, which `HotShot_TokenProp` selects.
    pub bounty_prop: String,
    /// Lum Hunt: bounties that lie in the world for either team.
    #[serde(default)]
    pub lums: Option<LumRules>,
    /// `HotShot_ValueForStandardToken`: team score of an enemy bounty.
    pub bounty_value: i32,
    /// `GM012_HVTMultiplier`: the Hot Shot's pickups score this many times the bounty value.
    pub hot_shot_multiplier: i32,
    /// `HotShot_PlayerMaxBountiesDropped`.
    pub player_bounties: usize,
    /// `HotShot_HotShotMaxBountiesDropped`.
    pub hot_shot_bounties: usize,
    /// `HotShot_HVTMinRequiredStreak`: enemy bounties a life needs to become the Hot Shot.
    pub hot_shot_streak: i32,
    /// `HotShot_DenialsEnabled`: an allied bounty can be picked up to deny it.
    pub denials: bool,
    /// `ultimate_settings.juice` Hotshot `TrophyPickedUp`.
    pub pickup_charge: i32,
    /// The Hot Shot's status (`Adrenaline`): movement and reload bonuses, trails and the Hot Shot screen.
    pub status: crate::content::SelfStatus,
    /// Network IDs of the replicated `_bc_metadata.juice` variables the mode sets.
    pub metadata: HotShotMetadata,
}

/// `scr_pvp_gm_012_inworldspawning`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LumRules {
    pub prop: String,
    pub value: i32,
    /// A collected lum returns to its place after this long.
    pub respawn_ms: u64,
    #[serde(default)]
    pub power_ups: Option<PowerUpRules>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PowerUpKind { Health, Weapon }

/// The status effects `GM012V002_01` (health) and `GM012V002_02` (weapon) and the props that give them.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PowerUpRules {
    pub health_prop: String,
    pub weapon_prop: String,
    pub radius: f32,
    /// When a power-up first appears, and returns after it was collected.
    pub respawn_ms: u64,
    /// `GM012V002_01_Duration_Final`, which no game file defines (server policy).
    pub duration_ms: u64,
    pub health_status: crate::content::SelfStatus,
    pub weapon_status: crate::content::SelfStatus,
    /// Added to the maximum health, which fills at once.
    pub extra_health: crate::content::HealthBonus,
    /// `WeaponDamageModBonus` and `WeaponRPMModBonus`.
    pub weapon_damage: f32,
    pub weapon_rpm: f32,
}

impl PowerUpRules {
    pub fn prop(&self, kind: PowerUpKind) -> &str {
        match kind { PowerUpKind::Health => &self.health_prop, PowerUpKind::Weapon => &self.weapon_prop }
    }

    pub fn status(&self, kind: PowerUpKind) -> crate::content::SelfStatus {
        match kind { PowerUpKind::Health => self.health_status, PowerUpKind::Weapon => self.weapon_status }
    }

    pub fn weapon_bonus(&self) -> CombatBonus {
        CombatBonus { damage: self.weapon_damage, rpm: self.weapon_rpm, ..CombatBonus::default() }
    }
}

#[derive(Debug, PartialEq, Deserialize)]
pub struct PowerUpPlace {
    pub kind: PowerUpKind,
    pub position: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HotShotMetadata {
    /// `GameMode_100_TotalTagPickedup` on a soldier: the points collected this life, which the HUD shows.
    pub held: i32,
    /// `GameMode_100_EnemyTagPickedup` on a bounty: its value.
    pub value: i32,
    /// `GameMode_100_TagSourceTeam` on a bounty: the team of the soldier who dropped it, which colors it.
    pub source_team: i32,
}

/// `scr_pvp_hdp` and `GameMode_101CapturePointSettings` rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OccupyRules {
    /// `rotationTime`: how long each hill remains active and unlocked before rotating (60 s).
    pub rotation_ms: u64,
    /// `lockTime`: how long the opening hill stays locked at InGame, and how early the next hill previews locked (10 s).
    pub lock_ms: u64,
    /// `myTimeBetweenScoreUpdates`: interval between +1 team score ticks while held uncontested (1 s).
    pub score_ms: u64,
}

/// `pvp_gamemodes_dictionnary` Escort attributes.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EscortRules {
    /// `Escort_Speed`, metres per second with one attacker.
    pub speed: f32,
    /// `Escort_SpeedMultiplier2P` and `Escort_SpeedMultiplier3P`: two, and three or more attackers.
    pub speed_multipliers: [f32; 2],
    /// `Escort Move Back Speed`, metres per second while retreating (`bhv_payload.mbehavior`).
    pub move_back_speed: f32,
    /// `Escort_Radius` and `Escort_Height`: the cylinder around the payload where soldiers escort or block it.
    pub radius: f32,
    pub height: f32,
    /// `Escort_StartDelay`: how long a powered-down payload takes to power on when an attacker arrives.
    pub start_delay_ms: u64,
    /// `Escort_TurnOffDelay`: how long an active payload stays powered on without an attacker before turning off.
    pub turn_off_delay_ms: u64,
    /// `Escort_MoveBackDelay`: a powered-down payload rolls back after this long without an attacker.
    pub move_back_delay_ms: u64,
    /// `scr_pvp_ESC_BigDogFinish`: the payload's animation at the end of a round.
    pub finish_script: Id,
}

/// `pvp_gamemodes_dictionnary` attributes `TeamElimination_TrophyTimer` and `TeamElimination_TrophyRadius`;
/// `scr_pvp_tdm` warns `warning_ms` before the trophy appears.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrophyRules {
    /// Round time before the trophy appears.
    pub spawn_ms: u64,
    pub warning_ms: u64,
    pub radius: f32,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchMap {
    pub key: String,
    pub name: String,
    pub id: Id,
    pub world: Id,
    pub modes: Vec<String>,
    pub label: Id,
    pub label_version: u32,
    pub description: Id,
    pub description_version: u32,
    pub loading: Option<MapLoading>,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapLoading {
    pub environment: Id,
    pub time_of_day: u32,
    pub stream_tags: Vec<u16>,
    /// The `GenericBoxEntity` of each `scr_LT_killVolume` script: world-to-local rows whose local cube is [-1, 1].
    pub kill_volumes: Vec<[[f32; 4]; 3]>,
    pub navmesh_states: Vec<NavMeshState>,
    pub spawns: HashMap<String, [Vec<crate::content::Spawn>; 2]>,
    /// Per mode, the authored respawn sectors (BCSpawnPointSector type 3 and above) and their points.
    pub respawns: HashMap<String, Vec<Vec<crate::content::Spawn>>>,
    /// How each mode chooses among them.
    #[serde(default)]
    pub respawn_settings: HashMap<String, RespawnSettings>,
    /// Every MVP stage's NPC portal (`MvpPosition`); the stages' sequence entities place the NPC. Carlyle's Lab
    /// and Skell City have none.
    #[serde(default)]
    pub mvp_stages: Vec<crate::content::Spawn>,
    /// Row-major asset matrices from scr_bc_player_presentation_setup, in input order.
    pub player_presentation_transforms: Vec<[[f32; 4]; 4]>,
    /// The phases of the map's `scr_pvp_ctrl2` root.
    pub zone_control: Option<ZoneControl>,
    /// The `scr_pvp_SKM` root's objective.
    pub team_elimination: Option<TeamElimination>,
    /// The `scr_pvp_gm_017` root's terminals and detonator.
    pub bomb: Option<BombSites>,
    /// Lum Hunt: the places of the lums (`BCGameModeTokenSpawnLocation` type `Token`).
    #[serde(default)]
    pub lums: Vec<[f32; 3]>,
    /// Lum Hunt: the places of the types `HealthPowerUp` and `PowerUp`.
    #[serde(default)]
    pub power_ups: Vec<PowerUpPlace>,
    /// The capture points `scr_pvp_dom` registers.
    pub domination: Option<Domination>,
    /// The rotating hills of the map's `scr_pvp_HDP` root.
    pub occupy: Option<Occupy>,
    /// The payload path and checkpoints of the map's `scr_pvp_ESC` root.
    pub escort: Option<Escort>,
    /// Volumes with `VolumeModifier_ApplyStatusEffect` of a healing status, confined to the volume.
    #[serde(default)]
    pub healing_volumes: Vec<HealingVolume>,
    /// Volumes with `VolumeModifier_ApplyStatusEffect` of a damaging status, confined to the volume.
    pub damage_volumes: Option<DamageVolumes>,
}

/// Map volumes that keep a damaging status on every living player inside them (Esperanza's red gas applies `Poison`).
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DamageVolumes {
    pub status: crate::content::SelfStatus,
    pub tick_damage: f32,
    pub tick_ms: u64,
    pub volumes: Vec<SpawnZone>,
}

/// A map volume that keeps an ability's healing status on every living player inside it (Razia's Realm's
/// fountains apply `SwarmHeal`, El Remedio's status). Floor and height are the volume's position and Y scale.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HealingVolume {
    /// The ability whose area healing status the volume applies.
    pub ability: Id,
    pub floor: f32,
    pub height: f32,
    pub polygon: Vec<[f32; 2]>,
}

/// Escort (`scr_pvp_esc`): the payload NPC follows the baked spline from its start; checkpoints along it add time and
/// move the spawns forward. The path's end is the destination.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SpawnZone {
    pub floor: f32,
    pub height: f32,
    pub polygon: Vec<[f32; 2]>,
}

/// A `.mcutscene` baked at the path's end and what the script binds to its slots.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArrivalCutscene {
    pub cutscene: Id,
    #[serde(default)]
    pub props: Vec<Id>,
    /// The payload plays the cutscene's agent slot.
    #[serde(default)]
    pub payload: bool,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Escort {
    /// The baked `SplinePath` (root pin 209), which the client's NPC follower moves the payload along.
    pub spline: Id,
    /// The payload NPC template (pin 220, `npc_payload` by default).
    pub template: Id,
    /// The cutscene the map's script plays when the payload is delivered; not every map has one.
    pub arrival: Option<ArrivalCutscene>,
    /// Doors of the opening spawn areas (pins 222 and 223).
    pub attacker_doors: Vec<Id>,
    pub defender_doors: Vec<Id>,
    /// Team barrier props (`vfx_gamemode_spawn_barrier_plane_1m`, pin 103) of the opening spawn areas.
    #[serde(default)]
    pub attacker_barriers: Vec<Id>,
    #[serde(default)]
    pub defender_barriers: Vec<Id>,
    /// Spawn area volumes (pin 102) of the opening spawn areas, used to keep enemy bots out.
    #[serde(default)]
    pub attacker_spawn_zones: Vec<SpawnZone>,
    #[serde(default)]
    pub defender_spawn_zones: Vec<SpawnZone>,
    /// Doorways whose doors never open although the game's navigation mesh runs through them: bots would pass a
    /// locked checkpoint there.
    #[serde(default)]
    pub closed_doorways: Vec<CheckpointDoor>,
    /// The doorways the opening spawn areas' barriers stand in: soldiers see through them.
    #[serde(default)]
    pub spawn_doorways: Vec<CheckpointDoor>,
    /// The spline sampled into world points, at most a metre apart.
    pub path: Vec<[f32; 3]>,
    pub checkpoints: Vec<EscortCheckpoint>,
}

/// A `scr_pvp_ESC_Checkpoint` script and its volume's `VolumeModifier_GameModeCheckpoint`.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EscortCheckpoint {
    pub volume: Id,
    /// Metres along the path.
    pub distance: f32,
    /// The payload waits here this long before it moves on.
    pub waiting_ms: u64,
    /// Round time added when the payload arrives (pin 106).
    pub bonus_ms: u64,
    /// `isLastCheckpoint`: the destination.
    pub last: bool,
    /// Interactive props that open when the payload arrives (pin 105).
    pub props: Vec<Id>,
    /// Doors of the spawn areas the checkpoint activates (pins 113 and 114).
    pub attacker_doors: Vec<Id>,
    pub defender_doors: Vec<Id>,
    /// Team barrier props (pin 103) of the spawn areas the checkpoint activates.
    #[serde(default)]
    pub attacker_barriers: Vec<Id>,
    #[serde(default)]
    pub defender_barriers: Vec<Id>,
    /// Spawn area volumes (pin 102) of the spawn areas the checkpoint activates.
    #[serde(default)]
    pub attacker_spawn_zones: Vec<SpawnZone>,
    #[serde(default)]
    pub defender_spawn_zones: Vec<SpawnZone>,
    /// The doorways the barriers of the spawn areas the checkpoint activates stand in.
    #[serde(default)]
    pub spawn_doorways: Vec<CheckpointDoor>,
    /// The doorways the checkpoint props close until the payload arrives, measured on the baked collision
    /// (docs/assets.md).
    #[serde(default)]
    pub doors: Vec<CheckpointDoor>,
}

/// A closed doorway as a vertical wall from `a` to `b` (x, z), `height` metres above `floor`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckpointDoor {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub floor: f32,
    pub height: f32,
}

fn one_round() -> i32 { 1 }

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|axis| (a[axis] - b[axis]).powi(2)).sum::<f32>().sqrt()
}

/// Zone Control: the attackers capture every zone of a phase to open the next one.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoneControl {
    pub phases: Vec<ZonePhase>,
}

/// One phase: its capture zones (root pins 204-206) and the doors of the spawn areas that become
/// active with it (pins 221-226, each area's pin 104).
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZonePhase {
    pub zones: Vec<CaptureZone>,
    pub attacker_doors: Vec<Id>,
    pub defender_doors: Vec<Id>,
    #[serde(default)]
    pub attacker_barriers: Vec<Id>,
    #[serde(default)]
    pub defender_barriers: Vec<Id>,
    #[serde(default)]
    pub attacker_spawn_zones: Vec<SpawnZone>,
    #[serde(default)]
    pub defender_spawn_zones: Vec<SpawnZone>,
    /// The doorways the barriers of the phase's spawn areas stand in.
    #[serde(default)]
    pub spawn_doorways: Vec<CheckpointDoor>,
}

/// A capture volume (`GenericPolygonEntity` with `VolumeModifier_CapturePoint`) and its
/// `pvpcapturepoints.juice` settings.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureZone {
    /// The baked volume's UID, the client's lookup key for the point.
    pub volume: Id,
    /// `myLabel`, 1 = A.
    pub label: i32,
    /// The volume's base height and vertical scale.
    pub floor: f32,
    pub height: f32,
    /// World X/Z corners.
    pub polygon: Vec<[f32; 2]>,
    pub segments: i32,
    /// `myTimeBetweenCapturePercentUpdates`.
    pub update_ms: u64,
    /// Progress (0-1) each attacker adds per update, up to `max_agents` attackers.
    pub per_agent_progress: f32,
    pub max_agents: u32,
}

/// Team Elimination: the trophy spawns at the root's `SKM_Mid` volume (pin 154).
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamElimination {
    pub trophy: [f32; 3],
}

/// Bomb!: the terminals A and B (pins 101 and 102 of the `scr_pvp_gm_017` root) and the detonator's place (106).
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BombSites {
    pub terminals: [Terminal; 2],
    pub detonator: [f32; 3],
    /// Defuse: the `vfx_gm_020_spawn_barrier_plane_1m` props that close both spawns until play starts
    /// (`scr_pvp_warmup_zone` pin 113).
    #[serde(default)]
    pub gates: Vec<Id>,
    /// Defuse: the places of the Ultra pickups in each sector (`scr_pvp_pick_up_manager` pins 105 to 107).
    #[serde(default)]
    pub ultra_sectors: Vec<Vec<[f32; 3]>>,
}

#[derive(Debug, PartialEq, Deserialize)]
pub struct Terminal {
    /// The map entity that marks the place.
    pub id: Id,
    pub position: [f32; 3],
    pub angle: f32,
}

/// Domination: points A, B and C, each a capture volume with a `Domination` record of `pvpcapturepoints.juice`.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Domination {
    pub points: Vec<DominationPoint>,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DominationPoint {
    pub volume: Id,
    pub label: i32,
    pub floor: f32,
    pub height: f32,
    /// The footprint for markers and bots; a polygon or cylinder volume's own outline.
    pub polygon: Vec<[f32; 2]>,
    /// A `GenericBoxEntity` volume, which can be tilted: world-to-local rows whose local cube is [-1, 1].
    #[serde(rename = "box")]
    pub box_bounds: Option<[[f32; 4]; 3]>,
    /// `myTimeBetweenCapturePercentUpdates`.
    pub update_ms: u64,
    /// `myTimeBetweenScoreUpdates`: an owned point scores 1 for its team on each tick of the shared score timer.
    pub score_ms: u64,
    /// Progress per update of one agent: `myInitialPerAgentCapturePercent` for a point never captured,
    /// `myPerAgentCapturePercent` after.
    pub initial_per_agent_progress: f32,
    pub per_agent_progress: f32,
    /// `myCaptureRateAgentMultiplier`: each further agent, up to `max_agents`, adds this share of one agent's rate.
    pub agent_multiplier: f32,
    pub max_agents: u32,
}

/// Occupy (`scr_pvp_hdp`): ordered hills (root pin 171) and each hill's eligible respawn sectors (pins 180-184).
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Occupy {
    pub hills: Vec<OccupyHill>,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OccupyHill {
    pub volume: Id,
    pub label: i32,
    pub floor: f32,
    pub height: f32,
    /// The footprint for markers and bots; a polygon or cylinder volume's own outline.
    pub polygon: Vec<[f32; 2]>,
    /// A `GenericBoxEntity` volume, which can be tilted: world-to-local rows whose local cube is [-1, 1].
    #[serde(rename = "box")]
    pub box_bounds: Option<[[f32; 4]; 3]>,
    /// Indices into `respawns["occupy"]` eligible while this hill is active.
    #[serde(default)]
    pub respawn_sectors: Vec<usize>,
}

/// Values of the data-defined `BCShared_EventActionType` enum (`tracked_statistics.fruit`) that
/// key a match player's statistics.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventActions {
    pub damage: i32,
    pub damage_received: i32,
    pub death: i32,
    pub kill: i32,
}

/// Values of the data-defined `BCShared_EventSourceType` enum (`tracked_statistics.fruit`),
/// which gains entries between builds. A score record's source selects its HUD icon.
#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventSources {
    pub headshot_kill: i32,
    /// `MeleeAttack`, the melee kill icon.
    pub melee_attack: i32,
    /// Per-item `BCShared_EventSourceType` values for ability, ultimate, and gadget kill feedback icons.
    #[serde(default)]
    pub weapons: HashMap<Id, i32>,
}

#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Combat {
    pub health_regen: HealthRegen,
    pub melee: Option<MeleeCombat>,
    pub weapons: HashMap<Id, WeaponCombat>,
    pub modifiers: HashMap<Id, CombatBonus>,
    /// `OnDamagedShake` (shake_presets.juice), the hit camera shake of a soldier whose weapon has none of its own;
    /// only builds with player bots need it.
    pub damaged_shake: Option<CameraShake>,
}

/// A camera shake's view rotation: pitch (up positive) and yaw keys of (share of `duration_ms`, radians), with the
/// preset's amplitudes applied. Its other channels move the camera without turning the aim.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraShake {
    pub duration_ms: u64,
    pub pitch: [[f32; 2]; 4],
    pub yaw: [[f32; 2]; 4],
}

impl CameraShake {
    fn valid(&self) -> bool {
        let keys = || self.pitch.iter().chain(&self.yaw);
        self.duration_ms > 0 && keys().all(|[at, angle]| (0. ..=1.).contains(at) && angle.is_finite())
            && [self.pitch, self.yaw].iter().all(|keys| keys.windows(2).all(|pair| pair[0][0] < pair[1][0]))
    }

    /// The view's pitch and yaw offset `elapsed_ms` into the shake, interpolated linearly between keys.
    pub fn offset(&self, elapsed_ms: u64) -> [f32; 2] {
        let at = elapsed_ms as f32 / self.duration_ms as f32;
        let sample = |keys: &[[f32; 2]; 4]| {
            if at >= 1. { return 0.; }
            keys.windows(2).find(|pair| at <= pair[1][0])
                .map_or(0., |pair| pair[0][1] + (pair[1][1] - pair[0][1]) * (at - pair[0][0]) / (pair[1][0] - pair[0][0]).max(1e-6))
        };
        [sample(&self.pitch), sample(&self.yaw)]
    }
}

/// A weapon's hit flinch (its juice and parents). Its hits play the victim's hit camera shake at `amplitude[1]` up to
/// its first range, falling linearly to `amplitude[0]` at its second, and not at all beyond its third
/// (`myCameraShakeAmplitudeMax`/`Min` over its short, medium and long ranges). `shake` is the shake its holder plays
/// when hit (`myHitProjectileDamageCameraShake`) instead of the combat's `damaged_shake`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HitFlinch {
    pub amplitude: [f32; 2],
    pub shake: Option<CameraShake>,
}

impl WeaponCombat {
    /// How strongly this weapon's hit from `range` metres away shakes its victim's view; 1 without flinch data.
    pub fn flinch_amplitude(&self, range: f32) -> f32 {
        let Some(flinch) = self.flinch else { return 1. };
        let [short, medium, long] = self.ranges;
        let [min, max] = flinch.amplitude;
        if range > long { 0. } else if range > medium { min } else if range > short {
            max + (min - max) * (range - short) / (medium - short).max(1e-6)
        } else { max }
    }
}

/// Native melee damage and range with the server's minimum swing interval.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeleeCombat {
    pub damage: f32,
    pub range: f32,
    pub interval_ms: u64,
}

/// Player health regeneration (attribute_dictionary.mdict `HealthRegen*Final`): `per_tick` health
/// every `tick_ms` from `delay_ms` after the last damage, or a faction's own delay.
#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthRegen {
    pub delay_ms: u64,
    pub tick_ms: u64,
    pub per_tick: f32,
    /// Native faction index to its delay.
    pub faction_delays_ms: HashMap<i32, u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeaponCombat {
    pub damage: [f32; 3],
    pub ranges: [f32; 3],
    pub multipliers: [f32; 13],
    pub bullets_per_round: u32,
    /// Rounds per minute; `burst_rpm` inside a burst, 0 for weapons without bursts.
    pub rpm: f32,
    pub burst_rpm: f32,
    /// Rounds fired per burst for burst weapons (e.g. 3 for M16A4, FAMAS, 93R); 0 for non-burst weapons.
    #[serde(default)]
    pub rounds_per_burst: u32,
    /// Authored tactical reload duration in ms (`myReloadTime + myReloadEndTime` or `myReloadTimeMS`).
    #[serde(default)]
    pub reload_ms: Option<u64>,
    /// Authored empty-clip reload duration in ms (`myReloadTimeEmptyClip + myReloadEndTimeEmptyClip` or `myEmptyClipFirstRoundReloadTimeMS`).
    #[serde(default)]
    pub empty_reload_ms: Option<u64>,
    /// Hip-fire spread and sprint delays; only builds with player bots need them.
    pub hip_fire: Option<HipFire>,
    /// Hit flinch; only builds with player bots need it.
    pub flinch: Option<HitFlinch>,
    /// Native `myRangeMax` where projectiles disappear (shorter than `ranges[2]` on shotguns).
    #[serde(default)]
    pub max_range: Option<f32>,
    #[serde(default)]
    pub penetrates_soldiers: bool,
}

/// A weapon's hip fire (its juice). Its spread is a cone that widens from `min` to `max` degrees over `grow_ms` of
/// firing, counting each round for `increase_ms`, and narrows back over `recover_ms`. Movement faster than
/// `movement_threshold` adds up to `movement` degrees, reached at `movement_speed_cap` more metres per second.
/// A sprinting soldier fires `sprint_shoot_delay_ms` after it stops sprinting, and sprints again
/// `shoot_sprint_delay_ms` after a round.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HipFire {
    pub min: f32,
    pub max: f32,
    /// Rounds spread evenly over the cone rather than towards its centre.
    pub uniform: bool,
    pub increase_ms: u64,
    pub grow_ms: u64,
    pub recover_ms: u64,
    pub movement: f32,
    pub movement_speed_cap: f32,
    pub movement_threshold: f32,
    pub sprint_shoot_delay_ms: u64,
    pub shoot_sprint_delay_ms: u64,
    /// Authored jump/slide spread (`myInAirSpreadMin`/`Max`, `myCrouchSlideSpreadMin`/`Max`).
    #[serde(default)]
    pub air_min: Option<f32>,
    #[serde(default)]
    pub air_max: Option<f32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CombatBonus {
    pub damage: f32,
    pub head_flat: f32,
    pub head_mod: f32,
    pub ranges: [f32; 3],
    /// Fire-rate change (WeaponRPMModBonus and WeaponNegativeRPMModBonus).
    pub rpm: f32,
}

impl CombatBonus {
    pub fn add(&mut self, other: Self) {
        self.damage += other.damage;
        self.head_flat += other.head_flat;
        self.head_mod += other.head_mod;
        for (range, other) in self.ranges.iter_mut().zip(other.ranges) { *range += other; }
        self.rpm += other.rpm;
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
        anyhow::ensure!(build.ultimate_charge.is_none_or(|rules|
            [rules.starting_charge, rules.kill, rules.damage_assist, rules.kill_assist, rules.skill_destroyed].iter().all(|&value| value >= 0)),
            "invalid ultimate charge in {}", path.display());
        anyhow::ensure!(build.blasts.values().all(|blast| [blast.min_damage, blast.max_damage, blast.min_radius].iter().all(|&v| v >= 0.)
            && blast.min_radius < blast.max_radius && blast.max_radius.is_finite() && blast.min_damage <= blast.max_damage),
            "invalid blast in {}", path.display());
        anyhow::ensure!(build.faction_announcers.iter().all(|(&faction, &announcer)|
            (0..build.layout.faction_none).contains(&faction) && announcer != Id::NULL),
            "invalid faction announcer in {}", path.display());
        let path = folder.join("combat.json");
        let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        build.combat = serde_json::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
        let path = folder.join("matchmaking.json");
        let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        build.matchmaking = serde_json::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
        anyhow::ensure!(!build.matchmaking.player_bots || build.codec == Codec::Season3,
            "bots write Season 3 input; {} enables them for another codec", path.display());
        anyhow::ensure!(!build.matchmaking.modes.is_empty() && build.matchmaking.modes.len() <= 64
            && !build.matchmaking.maps.is_empty() && build.matchmaking.maps.len() <= 128,
            "invalid matchmaking catalog size in {}", path.display());
        let mut keys = std::collections::HashSet::new();
        let mut playlists = std::collections::HashSet::new();
        for mode in &build.matchmaking.modes {
            anyhow::ensure!(!mode.key.is_empty() && !mode.name.is_empty() && mode.id != Id::NULL
                && mode.playlist != Id::NULL && mode.label != Id::NULL && keys.insert(&mode.key) && playlists.insert(mode.playlist),
                "invalid or duplicate matchmaking mode in {}", path.display());
            if let Some(rules) = &mode.rules {
                anyhow::ensure!(rules.state_durations_ms[0] == 0 && rules.score_limit > 0
                    && rules.state_durations_ms.iter().all(|n| *n <= 7 * 24 * 3600 * 1000)
                    && [4, 8, 9, 11].iter().all(|&i| rules.state_durations_ms[i] > 0)
                    && (1..=rules.rounds).contains(&rules.rounds_to_win) && rules.rounds <= 32
                    && rules.elimination_draws.is_none_or(|draws| draws > 0 && !rules.attack_defend)
                    && rules.escort.as_ref().is_none_or(|escort| rules.attack_defend && escort.speed > 0. && escort.radius > 0.
                        && escort.height > 0. && escort.speed_multipliers.iter().all(|m| *m >= 1.))
                    && rules.occupy.as_ref().is_none_or(|occupy| !rules.attack_defend && !rules.capture_points
                        && occupy.rotation_ms > occupy.lock_ms && occupy.lock_ms > 0 && occupy.score_ms > 0)
                    && rules.hot_shot.as_ref().is_none_or(|hot_shot| !rules.attack_defend && !rules.capture_points
                        && rules.occupy.is_none() && rules.kill_score == 0 && hot_shot.bounty_value > 0
                        && hot_shot.hot_shot_multiplier > 0 && (1..=5).contains(&hot_shot.player_bounties)
                        && (1..=5).contains(&hot_shot.hot_shot_bounties) && hot_shot.hot_shot_streak > 0
                        && hot_shot.pickup_charge >= 0 && !hot_shot.bounty_prop.is_empty()
                        && hot_shot.lums.as_ref().and_then(|lums| lums.power_ups.as_ref()).is_none_or(|power_ups| power_ups.radius > 0.
                            && (1..=power_ups.respawn_ms).contains(&power_ups.duration_ms) && power_ups.extra_health.amount > 0
                            && power_ups.weapon_damage >= 0. && power_ups.weapon_rpm >= 0.))
                    && rules.bomb.as_ref().is_none_or(|bomb| !rules.attack_defend && rules.elimination_draws.is_none()
                        && rules.kill_score == 0 && bomb.fuse_ms > bomb.defuse_ms && bomb.plant_ms > 0 && bomb.defuse_ms > 0
                        && bomb.pickup_radius > 0. && bomb.near_kill_radius >= 0. && bomb.survival_charge >= 0
                        && bomb.death_charge >= 0 && bomb.ultra_pickups.as_ref().is_none_or(|ultra| !ultra.prop.is_empty() && ultra.hold_ms > 0
                            && ultra.charge > 0 && ultra.per_round.len() == rules.rounds as usize)
                        && !bomb.terminal_prop.is_empty() && !bomb.detonator_prop.is_empty())
                    && rules.swap_after.is_none_or(|rounds| rules.bomb.is_some() && (1..rules.rounds).contains(&rounds))
                    && rules.round_rules.iter().flat_map(|round| round.factions.iter().flatten())
                        .all(|&faction| (0..build.layout.faction_none).contains(&faction)),
                    "invalid reconstructed match rules in {}", path.display());
            }
        }
        anyhow::ensure!(build.matchmaking.modes.iter().all(|mode| match &mode.base {
                Some(base) => mode.variant_type > 0 && build.matchmaking.modes.iter().any(|other| &other.key == base
                    && other.base.is_none() && other.id == mode.id && other.native_type == mode.native_type),
                None => mode.variant_type == 0,
            }), "invalid game mode variant in {}", path.display());
        let mut maps = std::collections::HashSet::new();
        for map in &build.matchmaking.maps {
            anyhow::ensure!(!map.key.is_empty() && !map.name.is_empty() && map.id != Id::NULL
                && map.world != Id::NULL && maps.insert(&map.key) && !map.modes.is_empty()
                && map.modes.iter().all(|key| keys.contains(key)), "invalid matchmaking map in {}", path.display());
            if let Some(loading) = &map.loading {
                anyhow::ensure!(loading.environment != Id::NULL && loading.time_of_day < 86400 && !loading.stream_tags.is_empty()
                    && loading.stream_tags.len() <= 128 && loading.stream_tags.iter().all(|n| *n < 4096)
                    && !loading.navmesh_states.is_empty() && loading.navmesh_states.len() <= 32
                    && loading.navmesh_states.iter().all(|n| n.id > 0) && !loading.spawns.is_empty()
                    && !loading.kill_volumes.is_empty() && loading.kill_volumes.iter().flatten().flatten().all(|n| n.is_finite()),
                    "invalid map loading data for {} in {}", map.key, path.display());
                anyhow::ensure!(!loading.player_presentation_transforms.is_empty()
                    && loading.player_presentation_transforms.len() <= 8192
                    && loading.player_presentation_transforms.iter().all(|m|
                        m.iter().flatten().all(|v| v.is_finite() && v.abs() < 100000.)
                        && m[3] == [0., 0., 0., 1.]),
                    "invalid player presentation transforms for {} in {}", map.key, path.display());
                if let Some(zones) = &loading.zone_control {
                    let sectors = loading.respawns.get("zone-control").map_or(0, Vec::len);
                    anyhow::ensure!(map.modes.iter().any(|m| m == "zone-control") && loading.spawns.contains_key("zone-control")
                        && (1..=8).contains(&zones.phases.len()) && sectors == 2 * zones.phases.len()
                        && zones.phases.iter().all(|phase| (1..=8).contains(&phase.zones.len()) && phase.zones.iter().all(|zone|
                            (3..=64).contains(&zone.polygon.len()) && (1..=32).contains(&zone.segments) && (1..=10).contains(&zone.max_agents)
                            && zone.update_ms > 0 && zone.per_agent_progress > 0. && zone.per_agent_progress <= 1.
                            && zone.height > 0. && zone.polygon.iter().flatten().chain([&zone.floor, &zone.height]).all(|n| n.is_finite() && n.abs() < 100000.))),
                        "invalid Zone Control data for {} in {}", map.key, path.display());
                    // The round ends when the attackers' score, 100 per captured zone, reaches the limit.
                    let limit = build.matchmaking.modes.iter().find(|m| m.key == "zone-control").and_then(|m| m.rules.as_ref())
                        .map(|rules| rules.score_limit);
                    let zone_count = zones.phases.iter().map(|phase| phase.zones.len() as i32).sum::<i32>();
                    anyhow::ensure!(limit.is_none_or(|limit| limit == 100 * zone_count),
                        "the Zone Control score limit differs from {}'s {zone_count} zones in {}", map.key, path.display());
                }
                if let Some(escort) = &loading.escort {
                    let length = escort.path.windows(2).map(|leg| distance(leg[0], leg[1])).sum::<f32>();
                    let checkpoints = &escort.checkpoints;
                    // Every checkpoint before the destination starts a spawn phase with an attacker and a defender sector.
                    let phases = 1 + checkpoints.iter().filter(|checkpoint| !checkpoint.last).count();
                    anyhow::ensure!(map.modes.iter().any(|m| m == "escort") && loading.spawns.contains_key("escort")
                        && loading.respawns.get("escort").map_or(0, Vec::len) == 2 * phases
                        && (2..=4096).contains(&escort.path.len()) && escort.path.iter().flatten().all(|n| n.is_finite() && n.abs() < 100000.)
                        && escort.spline != Id::NULL && escort.template != Id::NULL && (1..=8).contains(&checkpoints.len())
                        && checkpoints.windows(2).all(|pair| pair[0].distance < pair[1].distance)
                        && checkpoints.iter().all(|c| c.distance > 0. && c.distance <= length + 1. && c.waiting_ms <= 60_000 && c.bonus_ms <= 600_000)
                        && checkpoints.iter().rev().skip(1).all(|c| !c.last),
                        "invalid Escort data for {} in {}", map.key, path.display());
                }
                if let Some(domination) = &loading.domination {
                    let score_ms = domination.points.first().map(|point| point.score_ms);
                    anyhow::ensure!(map.modes.iter().any(|m| m == "domination") && loading.spawns.contains_key("domination")
                        && domination.points.iter().map(|point| point.label).eq(1..=3)
                        && domination.points.iter().all(|point| (3..=64).contains(&point.polygon.len()) && (1..=10).contains(&point.max_agents)
                            && point.update_ms > 0 && Some(point.score_ms) == score_ms && point.score_ms > 0
                            && [point.per_agent_progress, point.initial_per_agent_progress].iter().all(|n| *n > 0. && *n <= 1.)
                            && (0. ..=1.).contains(&point.agent_multiplier) && point.height > 0.
                            && point.box_bounds.iter().flatten().flatten().all(|n| n.is_finite())
                            && point.polygon.iter().flatten().chain([&point.floor, &point.height]).all(|n| n.is_finite() && n.abs() < 100000.)),
                        "invalid Domination data for {} in {}", map.key, path.display());
                }
                anyhow::ensure!(loading.healing_volumes.iter().all(|volume| (3..=64).contains(&volume.polygon.len()) && volume.height > 0.
                    && volume.polygon.iter().flatten().chain([&volume.floor, &volume.height]).all(|n| n.is_finite() && n.abs() < 100000.)),
                    "invalid healing volumes for {} in {}", map.key, path.display());
                anyhow::ensure!(loading.damage_volumes.as_ref().is_none_or(|damage| damage.tick_damage > 0. && damage.tick_ms > 0
                    && damage.volumes.iter().all(|volume| (3..=64).contains(&volume.polygon.len()) && volume.height > 0.
                        && volume.polygon.iter().flatten().chain([&volume.floor, &volume.height]).all(|n| n.is_finite() && n.abs() < 100000.))),
                    "invalid damage volumes for {} in {}", map.key, path.display());
                if let Some(occupy) = &loading.occupy {
                    let sector_count = loading.respawns.get("occupy").map_or(0, Vec::len);
                    anyhow::ensure!(map.modes.iter().any(|m| m == "occupy") && loading.spawns.contains_key("occupy")
                        && (2..=16).contains(&occupy.hills.len())
                        && occupy.hills.iter().all(|hill| hill.volume != Id::NULL && (3..=64).contains(&hill.polygon.len())
                            && hill.height > 0. && hill.box_bounds.iter().flatten().flatten().all(|n| n.is_finite())
                            && hill.polygon.iter().flatten().chain([&hill.floor, &hill.height]).all(|n| n.is_finite() && n.abs() < 100000.)
                            && hill.respawn_sectors.iter().all(|&index| index < sector_count)),
                        "invalid Occupy data for {} in {}", map.key, path.display());
                }
                anyhow::ensure!(loading.respawns.iter().all(|(mode, sectors)| loading.respawn_settings.get(mode).is_some_and(|settings|
                    settings.sectors.len() == sectors.len() && build.matchmaking.respawn_presets.contains_key(&settings.preset))),
                    "invalid respawn settings for {} in {}", map.key, path.display());
                for (mode, teams) in &loading.spawns {
                    anyhow::ensure!(map.modes.contains(mode) && teams.iter().all(|team| team.len() == 6 && team.iter().all(|p|
                        p.position.iter().chain(std::iter::once(&p.angle)).all(|n| n.is_finite() && n.abs() < 100000.))),
                        "invalid team spawns for {} in {}", map.key, path.display());
                }
            }
        }
        anyhow::ensure!(keys.iter().all(|key| build.matchmaking.maps.iter().any(|map| map.modes.contains(key))),
            "matchmaking mode has no maps in {}", path.display());
        let path = folder.join("combat.json");
        for weapon in build.combat.weapons.values() {
            anyhow::ensure!(weapon.damage.iter().chain(&weapon.multipliers).all(|n| n.is_finite() && *n >= 0.)
                && weapon.ranges.iter().all(|n| n.is_finite() && *n > 0.)
                && weapon.ranges.windows(2).all(|n| n[0] <= n[1])
                && (1..=64).contains(&weapon.bullets_per_round), "invalid weapon combat data in {}", path.display());
            anyhow::ensure!(weapon.hip_fire.is_some() || !build.matchmaking.player_bots, "player bots need every weapon's hip fire in {}",
                path.display());
            anyhow::ensure!(weapon.flinch.is_some() || !build.matchmaking.player_bots, "player bots need every weapon's flinch in {}",
                path.display());
            if let Some(flinch) = weapon.flinch {
                anyhow::ensure!(flinch.amplitude.iter().all(|n| (0. ..=1.).contains(n)) && flinch.shake.is_none_or(|shake| shake.valid()),
                    "invalid weapon flinch in {}", path.display());
            }
            if let Some(spread) = weapon.hip_fire {
                anyhow::ensure!([spread.min, spread.max, spread.movement, spread.movement_threshold].iter().all(|n| n.is_finite() && *n >= 0.)
                    && spread.min <= spread.max && spread.movement_speed_cap > 0. && spread.grow_ms > 0 && spread.recover_ms > 0,
                    "invalid weapon spread in {}", path.display());
            }
        }
        anyhow::ensure!(build.combat.damaged_shake.map_or(!build.matchmaking.player_bots, |shake| shake.valid()),
            "player bots need a valid damagedShake in {}", path.display());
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
    fn the_rev_meter_adds_its_tiers_and_the_signature_bonus_from_the_client_values() {
        let revved = season3().revved[&5];
        assert_eq!([0, 1, 2, 3, 4, 9].map(|kills| revved.tier(kills)), [0, 1, 2, 2, 3, 3]);
        assert_eq!(revved.rpm(0, true), 0.);
        assert_eq!(revved.rpm(2, false), 0.05);
        assert_eq!(revved.rpm(4, true), 0.075 + 0.375);
    }

    #[test]
    fn hit_flinch_follows_the_shooters_range_and_the_victims_shake() {
        let combat = &season3().combat;
        let ak47 = &combat.weapons[&Id::from_guid("DD5C99645E55979300030891AEDA3051").unwrap()];
        assert_eq!(ak47.ranges, [29., 43., 300.]);
        assert_eq!([10., 29., 36., 43., 100., 301.].map(|range| ak47.flinch_amplitude(range)), [0.25, 0.25, 0.2, 0.15, 0.15, 0.]);
        let shake = ak47.flinch.unwrap().shake.unwrap();
        assert_eq!(shake.duration_ms, 400);
        let [pitch, yaw] = shake.offset(100);
        assert!((pitch - 0.02).abs() < 1e-6 && (yaw - 0.02).abs() < 1e-6, "2.0 x 0.01 rad a quarter in");
        assert_eq!(shake.offset(200), [0., 0.]);
        assert_eq!(shake.offset(400), [0., 0.]);
        let tac50 = &combat.weapons[&Id::from_guid("6ACD23B05EE02ED30003EAB4FBB06551").unwrap()];
        assert!((tac50.flinch.unwrap().shake.unwrap().offset(125)[0] + 0.16).abs() < 1e-6, "snipers kick -4.0 x 0.04 rad");
        assert_eq!(combat.damaged_shake.unwrap().duration_ms, 200);
    }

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
