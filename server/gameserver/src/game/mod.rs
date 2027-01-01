//! Game layer: the worlds players join and the handling of their client events.

mod abilities;
mod badges;
mod actions;
pub mod bots;
mod agent_state;
pub mod admin;
mod clock;
mod conduct;
pub use conduct::Flag;
mod cutscene;
pub mod collision;
pub mod connection;
mod data_storage;
mod damage_feedback;
mod score_feedback;
mod events;
pub(crate) mod input;
pub mod instance;
mod inventory;
pub mod loadout;
mod match_info;
mod match_roster;
mod mvp;
pub mod match_world;
pub mod lobby;
mod navmesh;
pub mod navigation;
mod npc;
mod pathing;
mod object_state;
mod player;
pub mod plausibility;
pub(crate) mod playlists;
pub mod practice;
pub mod progression;
pub(crate) mod gameplay;
mod practice_horde;
mod practice_stations;
mod practice_targets;
pub mod recording;
mod remote_player;
mod respawn;
mod talents;
mod team;
pub(crate) mod skills;
pub mod world;
mod time;
mod world_info;
mod world_layers;
mod zone_control;
mod domination;
mod occupy;
mod bomb;
mod spectating;
mod hot_shot;
mod power_ups;
mod escort;
mod trophy;
mod weapon_drops;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use serde_json::json;

use crate::backend::{PlayerData, Slot, outfit_key};
use crate::build::Build;
use crate::eventlog::EventLog;
use crate::session::Reply;
use crate::tickets::Admission;
use crate::wire::{Id, IdTable, Message, hex};

use events::ExitAfterlife;
use agent_state::AgentState;
use inventory::Inventory;
use remote_player::{Remote, Shown};
use loadout::{CustomLoadout, Edit, Selection};
use gameplay::Gameplay;
use world::{World, WorldKind};

/// A camera the owner validates sits at the eyes (captured 1.55 m above the feet); movement between the
/// client's input and this request is allowed for, as for shot origins.
/// How long a client gets to undo what an ended ability changed before it leaves the world.
pub const FIELD_CLEANUP: Duration = Duration::from_millis(abilities::FIELD_CLEANUP_MS);

const CAMERA_HEIGHT: f32 = 1.55;
const CAMERA_TOLERANCE: f32 = 4.;
/// How often the selection of a player who joins a running match is sent until the client answers it.
const JOIN_SELECTION_RESEND_MS: u64 = 1000;

/// The clients open the faction and loadout screens only in the match's selection state. Once open, they stay open
/// in the running match as "Match already in progress" until the player confirms a kit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JoinSelection {
    /// The client was sent the selection state, last until `resend`, instead of the match's own state.
    Opening { resend: u64 },
    /// The client follows the match while its player chooses.
    Choosing,
    /// The client joins in progress by itself (`Events::join_in_progress`) and says when its player may spawn.
    Native,
}

pub struct ClientEvent {
    pub stream_type: u16,
    pub frame: Vec<u8>,
    pub message: Message,
}

/// A choice the session saves with the backend before confirming it.
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    Cosmetic(Slot, Id),
    Booster { store: Id, activation: crate::backend::BoosterActivation },
    /// A character's preferred outfit, from a faction request with this faction and sequence.
    Outfit { character: Id, outfit: Id, faction: i32, sequence: u32 },
    /// A custom loadout edit and the loadout it results in.
    Loadout(Box<(Edit, CustomLoadout)>),
    /// The legacy challenge group the player cancelled and the one they started, if any.
    LegacyOptIn { cancelled: Option<Id>, started: Option<Id> },
    /// Client requested starting the next Prestige track; backend fills in the updated PrestigeState.
    PrestigeStart(Option<crate::backend::PrestigeState>),
    /// Client requested unlocking a prestige-locked gear item with a Prestige Token.
    PrestigeUnlock { item: Id, result: Option<crate::backend::PrestigeUnlockAnswer> },
}

/// A stand-in replaying the player's own input: its entity, the newest relayed sequence and its
/// distance from the player.
pub struct Mirror {
    entity: Id,
    relayed: Option<i32>,
    playback: input::Playback,
    offset: [f32; 3],
    inventory: Inventory,
}

/// What other members need to show a playing member.
pub struct Shared {
    conn: usize,
    slot: u64,
    appearance: player::Appearance,
    /// Their stream plays after this input sequence.
    sequence: i32,
    spawn: crate::content::Spawn,
    incarnation: u64,
    /// Whether their first spawn completed.
    deployed: bool,
    selected_weapon: usize,
    team: Option<team::Team>,
    /// Their agent state bits: which are known, and their values.
    state: AgentState,
    /// Their ability uses still running.
    ongoing: Vec<Shown>,
    profile: String,
    /// A connected player rather than a bot.
    human: bool,
    name: String,
    pose: Id,
    card: Id,
    score: i32,
    xp: i32,
    levels: npc::Levels,
}

/// What a session's connection task handles, in arrival order.
pub enum Input {
    Client(ClientEvent),
    Admin(admin::Command, tokio::sync::oneshot::Sender<anyhow::Result<serde_json::Value>>),
}

/// A player inside a world: their ID table, admission and state there. The world's task handles
/// their events from all runtime streams in order.
pub struct Member {
    build: &'static Build,
    playlists: Vec<playlists::Definition>,
    lobby: lobby::Frontend,
    world: World,
    /// World membership is independent of the agent's loadout and character faction.
    team: Option<team::Team>,
    ready: bool,
    ids: IdTable,
    admission: Admission,
    gameplay: Option<Gameplay>,
    /// Session time is measured from the moment the player joined.
    started: Instant,
    /// The connection's round trip, measured by the session.
    latency: Arc<plausibility::Latency>,
    /// Last ping (ms) published to the match scoreboard, throttled so 1 ms RTT jitter does not flood roster diffs.
    reported_ping: u32,
    ping_reported_at: Option<Instant>,
    /// Set once the client signals reliable-stream input mode (via BCZ4), suppressing redundant `inputReceipt` frames.
    no_receipts: Arc<std::sync::atomic::AtomicBool>,
    /// Whether the client takes other players' movement in packets (`netcode`).
    packets: bool,
    /// Actions of this player that arrived after newer movement; they go with the next records other players get.
    late_actions: Vec<(u16, actions::Echo)>,
    relay_budget: plausibility::RelayBudget,
    /// Per-window netcode telemetry counters when `NetcodeDebug=true`.
    netcode: plausibility::NetcodeStats,
    /// Session time at which the match began (the first loadout); its played time sets a new time left.
    in_game_since: Option<u64>,
    overtime_active: bool,
    /// How far a player who joined a running match is with choosing their kit.
    join_selection: Option<JoinSelection>,
    /// The player joined in progress and spawns; everyone hears of it once they have.
    joined_in_progress: bool,
    /// This client has received the payload NPC and still needs its spline.
    escort_spline_pending: bool,
    /// The client has reported a completed spawn or acknowledged an authoritative respawn.
    native_spawn_confirmed: bool,
    /// Session time at which the Practice session's time is up.
    session_ends_at: Option<u64>,
    /// Answered once the player's client can leave this world.
    leaving: Option<tokio::sync::oneshot::Sender<()>>,
    /// Stand-ins for other players shown to this player (admin `bot`).
    bots: u64,
    /// A stand-in that replays this player's own input (admin `mirror`).
    mirror: Option<Mirror>,
    /// The newest of this player's input sequences relayed to the other members.
    relayed: Option<i32>,
    /// The health the other members' soldiers of this player last received.
    relayed_health: Option<i32>,
    relayed_health_seq: Option<i32>,
    /// The body the others see since the server let this player die, until their own client reports the death.
    laid_down: Option<Vec<u8>>,
    /// Other members by connection, as shown to this player; None when this build cannot show them.
    remotes: HashMap<usize, Option<Remote>>,
    match_roster: Vec<match_roster::Entry>,
    /// This player's match totals, shown in every member's roster.
    stats: match_roster::Stats,
    /// Weapon XP accumulated per weapon item UID during the current match.
    match_weapon_xp: HashMap<Id, u32>,
    booster_used_ms: [u64; 2],
    last_booster_tick: Option<Instant>,
    match_character_xp: HashMap<Id, u32>,
    match_medal_kills: HashMap<Id, u32>,
    /// Match medals: the statistic's total this match and how much of it the client was sent.
    action_medals: HashMap<progression::ActionMedal, (u32, u32)>,
    /// When this player last killed someone, for the Multi-Kill medal.
    last_kill_at: Option<u64>,
    match_badge_stats: HashMap<&'static str, u32>,
    badges: badges::Badges,
    legacy_progress_dirty: bool,
    sent_legacy_progress: HashMap<Id, u32>,
    /// Challenge statistics that follow the player's state over time: sprint time not yet a whole second, the score
    /// already credited to a faction, the Ghillie Suit's 3 s grace and the last primary/sidearm swap.
    sidearm_sprint_ms: u64,
    faction_scored: i32,
    camo_until: u64,
    held_weapon: Option<Id>,
    switched_at: Option<u64>,
    /// Player XP and level at the moment this member joined the match (for post-match delta and early-leave persistence).
    match_start_xp: i32,
    match_start_level: i32,
    /// True once `send_results` persisted this match's progression to the backend.
    match_persisted: bool,
    /// Alive playtime per faction (milliseconds) during the current match.
    faction_playtime_ms: HashMap<i32, u64>,
    /// This player's latest death record until they react to it.
    death_record: Option<Id>,
    /// What this player watches while out for the round.
    spectating: Option<spectating::Watch>,
    /// The client streams its camera for teammates who watch through its eyes.
    watched: bool,
    mvp_emoji: Option<(usize, Id)>,
    /// What this player's visibility sensor holds.
    sensor: Sensor,
    /// One pool for all other players' deployed NPCs in this client's world.
    remote_npcs: npc::Handles,
    /// The MVP's stand-in and its cutscene from the victory screen until the results.
    mvp_stand_in: Option<(Id, Id)>,
    /// The agent state bits this player reported: which are known, and their values.
    state: AgentState,
    state_incarnation: u64,
    /// What the other members have yet to see of this player beyond the relayed input.
    shown: Vec<Shown>,
    /// The player's owned store items and equipped cosmetics (backend), sent once the player is ready.
    player: PlayerData,
    /// A bot's decisions; the server writes its input instead of a connection.
    brain: Option<Box<bots::Brain>>,
    log: EventLog,
    conn: usize,
}

/// The visibility a client's sensor holds, by remote soldier, as last sent.
#[derive(Default)]
struct Sensor {
    /// Server clock of the newest refresh.
    refreshed: Option<u64>,
    /// The player's incarnation the targets were sent to; a new life resends them.
    incarnation: u64,
    /// The sensor's flags per target (`team::sensor`).
    targets: HashMap<Id, u8>,
    /// The enemies on this player's minimap because they fired.
    audible_enemies: HashSet<Id>,
}

impl Sensor {
    /// Records what the sensor sees now (None keeps the last state, initially not visible); returns the changes.
    fn update(&mut self, seen: impl IntoIterator<Item = (Id, Option<u8>)>) -> Vec<(Id, u8)> {
        let mut changed = Vec::new();
        for (target, flags) in seen {
            let previous = self.targets.get(&target).copied();
            let flags = flags.or(previous).unwrap_or(0);
            if previous != Some(flags) {
                self.targets.insert(target, flags);
                changed.push((target, flags));
            }
        }
        changed
    }

    /// Records whether an enemy is heard now; returns whether that changed.
    fn hear(&mut self, enemy: Id, audible: bool) -> bool {
        if audible { self.audible_enemies.insert(enemy) } else { self.audible_enemies.remove(&enemy) }
    }
}

impl Member {
    pub fn new(build: &'static Build, world: World, ids: IdTable, admission: Admission, log: EventLog, conn: usize,
        settings: practice::Settings, player: PlayerData, playlists: Vec<playlists::Definition>) -> Self {
        let gameplay = (world.kind == WorldKind::Practice).then(|| {
            let mut practice = Gameplay::practice(settings, player.outfits.clone());
            practice.player.set_custom_loadouts(player.loadouts.clone());
            if let Some(horde) = build.practice.horde.as_ref().filter(|_| settings.zombie_horde != practice::ZombieHorde::Off) {
                practice.enable_horde(horde, settings.zombie_horde == practice::ZombieHorde::Ready);
            }
            practice
        });
        let match_start_xp = player.progression.xp.max(0);
        let match_start_level = player.progression.level.max(1);
        Self { build, playlists, lobby: lobby::Frontend::default(), world, team: None, ready: false, ids, admission, gameplay, started: crate::game::time::now(),
            latency: Arc::default(), reported_ping: 0, ping_reported_at: None, no_receipts: Arc::default(), packets: false, late_actions: Vec::new(), relay_budget: plausibility::RelayBudget::default(), netcode: plausibility::NetcodeStats::default(), in_game_since: None, overtime_active: false, join_selection: None, joined_in_progress: false,
            escort_spline_pending: false, native_spawn_confirmed: false,
            session_ends_at: None, leaving: None, bots: 0, mirror: None, relayed: None,
            relayed_health: None, relayed_health_seq: None, laid_down: None, remotes: HashMap::new(), match_roster: Vec::new(), stats: match_roster::Stats::default(), match_weapon_xp: HashMap::new(), match_start_xp, match_start_level, match_persisted: false, faction_playtime_ms: HashMap::new(), death_record: None, spectating: None, watched: false, mvp_emoji: None, sensor: Sensor::default(), remote_npcs: npc::Handles::default(), mvp_stand_in: None, state: AgentState::default(), state_incarnation: 0,
            match_character_xp: HashMap::new(), booster_used_ms: [0; 2], last_booster_tick: None, match_medal_kills: HashMap::new(), action_medals: HashMap::new(), last_kill_at: None, match_badge_stats: HashMap::new(), badges: badges::Badges::default(),
            legacy_progress_dirty: false, sent_legacy_progress: HashMap::new(),
            sidearm_sprint_ms: 0, faction_scored: 0, camo_until: 0, held_weapon: None, switched_at: None,
            shown: Vec::new(), player, brain: None, log, conn }
    }

    pub fn with_no_receipts(mut self, no_receipts: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.no_receipts = no_receipts;
        self
    }

    pub fn with_packets(mut self, packets: bool) -> Self {
        self.packets = packets;
        self
    }

    pub fn conn(&self) -> usize {
        self.conn
    }

    /// Adds to a challenge statistic the match saves; bots keep none.
    pub(super) fn count_stat(&mut self, stat: &'static str, amount: u32) {
        if amount > 0 && self.brain.is_none() {
            let total = self.match_badge_stats.entry(stat).or_default();
            *total = total.saturating_add(amount);
            self.legacy_progress_dirty = true;
        }
    }

    /// Awards player XP live during a match and returns the `xpUpdate` wire frames (S3 440 / S2 439),
    /// which update the client's XP bar and automatically fire the Player Level Up HUD popup on level gain.
    pub(super) fn award_player_xp(&mut self, amount: i32) -> Vec<u8> {
        if amount <= 0 || self.brain.is_some() || self.world.kind != WorldKind::Match { return Vec::new(); }
        let xp_after = self.player.progression.xp.max(0).saturating_add(amount);
        let level_after = progression::player_level_from_xp(xp_after);
        self.player.progression.xp = xp_after;
        self.player.progression.level = level_after;
        self.legacy_progress_dirty |= self.player.progression.legacy_opted_in.is_some();
        let character = self.gameplay.as_ref().and_then(|g| g.player.applied?.character);
        let mut character_xp = 0;
        let mut leveled_character = None;
        if self.build.codec == crate::build::Codec::Season3 && self.world.kind == WorldKind::Match
            && let Some(character) = character.filter(|id| progression::config().character_mastery.contains_key(id))
        {
            character_xp = if self.player.boosters[1] > 0 { amount.saturating_mul(2) } else { amount };
            *self.match_character_xp.entry(character).or_default() += character_xp as u32;
            let entry = self.player.progression.character_xp.entry(character).or_insert(0);
            let old_level = progression::character_level(*entry);
            *entry = entry.saturating_add(character_xp as u32);
            let new_level = progression::character_level(*entry);
            leveled_character = Some((character, (new_level > old_level).then_some(new_level)));
        }
        let mut frames = progression::xp_update(
            self.build, &mut self.ids, world::LOCAL_PLAYER, amount, character_xp, xp_after, level_after,
            progression::config().player_xp.xp_type_index as i32,
        );
        if let Some((character, new_level)) = leveled_character {
            frames.extend(progression::character_xp_sync(self.build, &mut self.ids, world::LOCAL_PLAYER, &self.player.progression));
            if let Some(level) = new_level {
                frames.extend(progression::character_level_up(self.build, &mut self.ids, character, level as i32));
            }
        }
        // Advance Prestige XP & unlock crossed Prestige tier rewards while on an active track.
        if self.player.progression.prestige.is_prestiging
            && let Some(track) = progression::prestige_track_for_level(self.player.progression.prestige_level)
        {
            let level_before = self.player.progression.prestige_level.max(1);
            let xp_before = self.player.progression.prestige_xp.max(0);
            let track_end_level = track.start_level + track.tiers.len() as i32;
            let track_end_xp = progression::prestige_xp_for_level(track_end_level);
            let xp_after = xp_before.saturating_add(amount).min(track_end_xp);
            let gained = (xp_after - xp_before).max(0);
            if gained > 0 {
                let level_after = progression::prestige_level_from_xp(xp_after).min(track_end_level);
                self.player.progression.prestige_xp = xp_after;
                self.player.progression.prestige_level = level_after;
                frames.extend(progression::xp_update(
                    self.build, &mut self.ids, world::LOCAL_PLAYER, gained, 0, xp_after, level_after,
                    progression::config().player_xp.prestige_xp_type_index as i32,
                ));
                let mut unlocked_all_vault = false;
                let mut tokens_changed = false;
                for tier in &track.tiers {
                    if tier.level < level_before || tier.level >= level_after { continue; }
                    if let Some(item_uid) = tier.item_uid {
                        let before_len = self.player.progression.prestige.locked_track_gear.len();
                        self.player.progression.prestige.locked_track_gear.retain(|&id| id != item_uid);
                        if self.player.progression.prestige.locked_track_gear.len() != before_len {
                            let tokens = self.player.progression.prestige.tokens;
                            frames.extend(progression::prestige_unlock_gear(
                                self.build, &mut self.ids, item_uid, false, false, tokens,
                            ));
                        }
                    }
                    if tier.tokens > 0 {
                        self.player.progression.prestige.tokens = self.player.progression.prestige.tokens.saturating_add(tier.tokens);
                        tokens_changed = true;
                    }
                    if tier.unlock_all_gun_vault {
                        unlocked_all_vault = true;
                        self.player.progression.prestige.locked_track_gear.clear();
                        self.player.progression.prestige.locked_vault_gear.clear();
                    }
                }
                if tokens_changed {
                    frames.extend(progression::prestige_token_count(self.build, self.player.progression.prestige.tokens));
                }
                if unlocked_all_vault {
                    let tokens = self.player.progression.prestige.tokens;
                    frames.extend(progression::prestige_unlock_gear(
                        self.build, &mut self.ids, Id::NULL, true, true, tokens,
                    ));
                }
                if level_after >= track_end_level {
                    self.player.progression.prestige.is_prestiging = false;
                    self.player.progression.prestige.tokens = 0;
                    self.player.progression.prestige.locked_track_gear.clear();
                    self.player.progression.prestige.locked_vault_gear.clear();
                    self.player.progression.prestige.can_prestige =
                        progression::prestige_track_for_level(level_after).is_some();
                    frames.extend(progression::prestige_sync(
                        self.build, &mut self.ids, &self.player.progression.prestige,
                    ));
                }
            }
        }
        frames
    }

    fn award_weapon_medals(&mut self, weapon: Id, conditions: [(progression::MedalCondition, bool); 5]) -> (u32, Vec<u8>) {
        if self.brain.is_some() || self.world.kind != WorldKind::Match { return (0, Vec::new()); }
        let Some(medals) = progression::config().weapon_medals.get(&weapon) else { return (0, Vec::new()); };
        let mut frames = Vec::new();
        let mut xp = 0;
        let mut completions = Vec::new();
        for (condition, met) in conditions {
            let Some(medal) = medals.get(&condition).filter(|_| met) else { continue; };
            let count = self.match_medal_kills.entry(medal.stat_uid).or_default();
            *count += 1;
            let completed = *count % medal.threshold == 0;
            frames.extend(score_feedback::pvp_stat_update(self.build, &mut self.ids, medal.stat_uid, *count));
            if completed {
                xp += medal.xp_reward;
                completions.push(medal);
            }
        }
        frames.extend(progression::weapon_medal_completions(self.build, &mut self.ids, &completions));
        (xp, frames)
    }

    /// Adds to a match medal's statistic; the next tick shows and rewards what it completes. Bots earn none.
    fn count_medal(&mut self, medal: progression::ActionMedal, amount: u32) {
        if amount == 0 || self.brain.is_some() || self.world.kind != WorldKind::Match { return; }
        let (total, _) = self.action_medals.entry(medal).or_default();
        *total = total.saturating_add(amount);
    }

    /// The updates of the match medals' statistics since the last call, with a medal and its XP for every
    /// completed threshold.
    fn award_action_medals(&mut self, xp_factor: f32) -> Vec<u8> {
        if self.brain.is_some() || self.world.kind != WorldKind::Match { return Vec::new(); }
        // The scoreboard already keeps these totals.
        for (medal, total) in [(progression::ActionMedal::Assist, self.stats.assists),
            (progression::ActionMedal::Objective, self.stats.objective_score),
            (progression::ActionMedal::Healing, self.stats.healing_done)] {
            if total > 0 { self.action_medals.entry(medal).or_default().0 = total as u32; }
        }
        let mut frames = Vec::new();
        let mut completions = Vec::new();
        let mut xp = 0;
        for (kind, (total, sent)) in &mut self.action_medals {
            if total == sent { continue; }
            let Some(medal) = progression::config().medals.get(kind) else { continue; };
            let earned = (*total / medal.threshold).saturating_sub(*sent / medal.threshold);
            *sent = *total;
            frames.extend(score_feedback::pvp_stat_update(self.build, &mut self.ids, medal.stat_uid, *total));
            for _ in 0..earned { completions.push(medal); }
            xp += earned * medal.xp_reward;
        }
        frames.extend(progression::action_medal_completions(self.build, &mut self.ids, &completions));
        frames.extend(self.award_player_xp((xp as f32 * xp_factor).round() as i32));
        frames
    }

    /// Whole seconds played in this match, in total and per faction.
    fn playtime(&self) -> (u32, HashMap<String, u32>) {
        let factions = self.faction_playtime_ms.iter().map(|(faction, ms)| (faction.to_string(), (ms / 1000) as u32))
            .filter(|(_, seconds)| *seconds > 0).collect();
        ((self.faction_playtime_ms.values().sum::<u64>() / 1000) as u32, factions)
    }

    /// The experience earned in this match, as the server keeps it for a match that is never recorded.
    fn earned(&self) -> serde_json::Value {
        let items = |earned: &HashMap<Id, u32>| earned.iter().filter(|(_, xp)| **xp != 0).map(|(id, xp)| (id.to_guid(), (*xp).into()))
            .collect::<serde_json::Map<_, _>>();
        serde_json::json!({"xp": (self.player.progression.xp - self.match_start_xp).max(0), "weapons": items(&self.match_weapon_xp),
            "characters": items(&self.match_character_xp)})
    }

    /// Awards weapon XP live during a match, updating the client's weapon XP map & fractional level ring
    /// (S3 47 / S2 44) and firing the Weapon Level Up HUD popup (S3 506) whenever the integer level increases.
    pub(super) fn award_weapon_xp(&mut self, weapon: Id, amount: u32) -> Vec<u8> {
        // Only real firearms (with a WeaponGroup in ammo.json) track weapon XP/levels, and only in matches;
        // abilities (e.g. Highwaymen turret), ultimates, gadgets and melee do not.
        if amount == 0 || weapon == Id::NULL || self.brain.is_some()
            || self.world.kind != WorldKind::Match
            || crate::content::get().weapon_group(weapon).is_none()
        {
            return Vec::new();
        }
        let amount = if self.player.boosters[0] > 0 { amount.saturating_mul(2) } else { amount };
        *self.match_weapon_xp.entry(weapon).or_insert(0) += amount;
        let entry = self.player.progression.weapons.entry(weapon).or_default();
        let old_level = entry.level.max(1);
        entry.xp = entry.xp.saturating_add(amount);
        let new_level = progression::weapon_level_from_xp(entry.xp);
        entry.level = new_level;
        let mut frames = progression::weapon_xp_sync(self.build, &mut self.ids, world::LOCAL_PLAYER, &self.player.progression);
        if new_level > old_level {
            frames.extend(progression::weapon_level_up(self.build, &mut self.ids, weapon, new_level as i32));
            frames.extend(progression::weapon_mastery_update(self.build, &mut self.ids, &self.player.progression, weapon,
                old_level, new_level));
        }
        frames
    }

    /// The session's measurement of the connection, for the player's hits.
    pub fn with_latency(mut self, latency: Arc<plausibility::Latency>) -> Self {
        self.latency = latency;
        self
    }

    /// The player's scoreboard ping in milliseconds, refreshed every 2 seconds (or on the first non-zero sample).
    pub(super) fn reported_ping(&mut self, now: Instant) -> u32 {
        if self.brain.is_some() { return 0; }
        let rtt = self.latency.rtt().min(u32::MAX as u64) as u32;
        let due = self.ping_reported_at.is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_secs(2))
            || (self.reported_ping == 0 && rtt > 0);
        if due {
            self.reported_ping = rtt;
            self.ping_reported_at = Some(now);
        }
        self.reported_ping
    }

    pub fn with_match(mut self, plan: match_world::Plan) -> Self {
        let mut gameplay = Gameplay::for_match(plan, self.player.outfits.clone());
        gameplay.player.set_custom_loadouts(self.player.loadouts.clone());
        self.gameplay = Some(gameplay);
        self.team = Some(plan.team);
        self
    }

    fn gameplay_label(&self, practice: &'static str, regular: &'static str) -> &'static str {
        if self.world.kind == WorldKind::Practice { practice } else { regular }
    }

    fn match_plan(&self) -> Option<match_world::Plan> { self.gameplay.as_ref()?.plan }

    fn match_state(&mut self, snapshot: &match_world::Snapshot) -> Reply {
        use match_info::GameModeState::*;
        if matches!(self.join_selection, Some(JoinSelection::Opening { .. })) {
            if matches!(snapshot.state, RoundStart | PlayerPreparation | InGame) { return ("match-state", Vec::new()); }
            self.join_selection = Some(JoinSelection::Choosing);
        }
        let playing = snapshot.state == InGame;
        let gameplay = self.gameplay.as_mut().expect("match gameplay");
        // The next round's own selection takes over.
        if snapshot.state == FactionAndLoadoutSelection && self.join_selection.take().is_some() && gameplay.waiting_for_round() {
            gameplay.release_spawn();
        }
        gameplay.selection_open = matches!(snapshot.state, WaitingForPlayers | LoadoutSelection | FactionAndLoadoutSelection);
        gameplay.preparing = snapshot.state == PlayerPreparation;
        let changed_playing = std::mem::replace(&mut gameplay.match_started, playing) != playing;
        if playing && self.in_game_since.is_none() { self.in_game_since = Some(self.server_clock()); }
        let label = match snapshot.state {
            match_info::GameModeState::InGame => "match-in-game",
            _ => "match-state",
        };
        let mut frames = match_info::match_clock(self.build, snapshot);
        if changed_playing && self.player.boosters != [0; 2] {
            frames.extend(events::booster_status(self.build, self.player.boosters));
        }
        let active = snapshot.overtime.is_some();
        let was_active = std::mem::replace(&mut self.overtime_active, active);
        if active || was_active {
            frames.extend(match_info::game_mode_overtime(self.build, snapshot.overtime));
        }
        (label, frames)
    }

    /// A round with these rules starts, or the player joins during it: what they may use, and what they hold of it.
    fn enter_round(&mut self, rules: &'static crate::build::RoundRules, attacks: bool) -> Vec<u8> {
        let (build, bot, now) = (self.build, self.brain.is_some(), self.server_clock());
        let player = &mut self.gameplay.as_mut().expect("a match member plays").player;
        if bot { player.offer_bot_loadout(build, rules, self.conn, &mut self.ids); }
        let first = !player.in_rounds();
        let mut frames = player.enter_round(build, rules, attacks, &mut self.ids);
        if first && !bot && self.match_plan().is_some_and(|plan| plan.rules.unique_abilities) {
            frames.extend(match_info::unique_abilities(build, &mut self.ids));
        }
        if !bot {
            frames.extend(match_info::round_rules(build, rules, attacks, &mut self.ids));
            let player = &mut self.gameplay.as_mut().expect("a match member plays").player;
            frames.extend(player.preselect_faction(build, &mut self.ids, now));
            let last = self.player.selected_loadout;
            if let Some(loadout) = self.gameplay.as_mut().expect("a match member plays").player.round_loadout(last) {
                frames.extend(loadout::select(build, loadout, &mut self.ids));
            }
        }
        frames
    }

    /// Opens the kit selection of a player who joins after the match's own, at `current`. They stay out of the world
    /// until they confirm it: S3 opens the selection by itself and reports that (`on_ready_to_join`), S2 is shown the
    /// match's own selection first (`confirm_join_selection`).
    fn select_to_join(&mut self, current: &match_world::Snapshot) -> Vec<u8> {
        if self.build.events.join_in_progress.is_some() {
            let known = self.join_selection.replace(JoinSelection::Native).is_some();
            let mut frames = if known { Vec::new() } else { events::join_pending(self.build, &self.ids) };
            self.gameplay.as_mut().expect("match gameplay").hold_spawn();
            frames.extend(self.match_state(current).1);
            return frames;
        }
        let (_, frames) = self.match_state(&self.selection_state());
        self.gameplay.as_mut().expect("match gameplay").hold_spawn();
        self.join_selection = Some(JoinSelection::Opening { resend: self.server_clock() + JOIN_SELECTION_RESEND_MS });
        frames
    }

    fn selection_state(&self) -> match_world::Snapshot {
        let rules = self.match_plan().expect("a match member has a plan").rules;
        let state = match_info::GameModeState::FactionAndLoadoutSelection;
        match_world::Snapshot { state, duration: Duration::from_millis(rules.state_durations_ms[state as usize]),
            elapsed: Duration::ZERO, paused: false, overtime: None }
    }

    /// The client reports its default loadout as the selection opens, the character once it is picked, and the
    /// loadout again when the player confirms it.
    fn confirm_join_selection(&mut self) {
        let Some(selection) = self.join_selection.filter(|&selection| selection != JoinSelection::Native) else { return };
        let Some(gameplay) = self.gameplay.as_mut().filter(|gameplay| gameplay.player.character().is_some()) else { return };
        if gameplay.waiting_for_round() { gameplay.release_spawn(); }
        if selection == JoinSelection::Choosing { self.join_selection = None; }
    }

    /// The client joining in progress loaded the spawn area and its player confirmed a kit.
    fn on_ready_to_join(&mut self) {
        // The next round's own selection may have released them already.
        if self.join_selection.take_if(|selection| *selection == JoinSelection::Native).is_some()
            && let Some(gameplay) = self.gameplay.as_mut().filter(|gameplay| gameplay.waiting_for_round()) {
            gameplay.release_spawn();
        }
        self.joined_in_progress = self.gameplay.as_ref().is_some_and(|gameplay| !gameplay.spawned());
        self.log.event("join-in-progress-ready", json!({"conn": self.conn, "afterMs": self.server_clock()}));
    }

    /// Lets a joining player follow the match, at `current`, once their selection is open. Before InGame the match's
    /// states would close it, so they follow after their placement. A client whose world UI was not listening yet
    /// gets the selection again.
    fn join_match(&mut self, current: &match_world::Snapshot) -> Option<Reply> {
        let Some(JoinSelection::Opening { resend }) = self.join_selection else { return None };
        let (now, gameplay) = (self.server_clock(), self.gameplay.as_ref()?);
        let opened = gameplay.player.loadout.is_some();
        if gameplay.placement_finished() || opened && current.state == match_info::GameModeState::InGame {
            self.join_selection = gameplay.waiting_for_round().then_some(JoinSelection::Choosing);
            return Some(self.match_state(current));
        }
        if opened || now < resend { return None; }
        self.join_selection = Some(JoinSelection::Opening { resend: now + JOIN_SELECTION_RESEND_MS });
        Some(("match-state", match_info::match_clock(self.build, &self.selection_state())))
    }

    /// Where this player's S3 input positions are measured from.
    fn input_origin(&self) -> [f32; 3] {
        self.gameplay.as_ref().expect("a gameplay member has an input origin").player.origin
    }

    fn health(&self) -> i32 {
        self.gameplay.as_ref().expect("a gameplay member has health").player.shown_health()
    }

    /// Build WorldInfo only after the world's admission rule assigned the team.
    fn bootstrap(&mut self) -> anyhow::Result<Vec<u8>> {
        let token = self.admission.issue_matchmaking_token()?;
        let (ids, frames) = match self.match_plan() {
            Some(plan) => {
                let spawn = self.gameplay.as_ref().map_or(plan.spawn, |gameplay| gameplay.spawn);
                self.world.bootstrap_match(self.build, &token, &self.player, plan, spawn,
                    self.join_selection == Some(JoinSelection::Native), self.team, &self.admission.player)?
            }
            None => {
                // The menu's party code skips "self" by this identity and crashes on matchmaking without it.
                let player = world::LocalPlayer { team: self.team, identity: Some(&self.admission.player),
                    ..self.world.player(self.build) };
                self.world.bootstrap(self.build, &token, &self.player, player, &self.playlists)?
            }
        };
        self.ids = ids;
        Ok(frames)
    }

    /// How other members see this player, once they play.
    fn appearance(&self) -> Option<player::Appearance> {
        self.gameplay.as_ref()?.player.appearance(self.build)
    }

    fn playing(&self) -> bool {
        self.gameplay.as_ref().is_some_and(|practice| practice.player.phase == player::Phase::Playing)
    }

    fn input_checkpoint(&self) -> Option<input::Checkpoint> {
        self.gameplay.as_ref()?.player.input
    }

    fn inventory(&self) -> Option<&Inventory> {
        Some(&self.gameplay.as_ref()?.player.inventory)
    }

    /// Another member's soldier in this player's view, playing their input after `sequence`.
    fn show_remote(&mut self, other: &Shared, entity: Id) -> anyhow::Result<(Vec<u8>, Inventory)> {
        let player = remote_player::RemotePlayer { entity, role: npc::PLAYER_ROLE, spawn: other.spawn,
            health: other.appearance.health, input_sequence: other.sequence, profile: remote_player::profile_key(&other.profile)?,
            name: other.name.clone(), team: other.team, pose: other.pose, card: other.card, score: other.score, levels: other.levels };
        let server_clock = self.server_clock();
        let (mut frames, mut inventory) = remote_player::show(self.build, &player, &other.appearance, &mut self.ids, server_clock)?;
        if other.selected_weapon != inventory.selected_weapon {
            inventory.selected_weapon = other.selected_weapon;
            frames.extend(inventory.draw_weapons(self.build, entity, &self.ids));
        }
        Ok((frames, inventory))
    }

    /// The player and prestige level other players see.
    fn levels(&self) -> npc::Levels {
        let progression = &self.player.progression;
        let prestige = if progression.prestige.is_prestiging || progression.prestige_level > 1 { progression.prestige_level.max(1) } else { 0 };
        npc::Levels { player: progression.level.max(1), prestige }
    }

    /// The player's input replayed on their mirror, if they have one.
    fn mirror_input(&mut self, body: &[u8], previous: Option<input::Checkpoint>, entry: [f32; 3]) -> anyhow::Result<Option<Vec<u8>>> {
        let (Some(mirror), Some(practice)) = (self.mirror.as_mut(), self.gameplay.as_ref()) else { return Ok(None) };
        // The player's input moved by the offset, so they see the stand-in copy them.
        let origin = input::RelayOrigin { input: entry, offset: mirror.offset };
        let health = practice.player.shown_health();
        let Some(mut relayed) = input::relay(self.build, body, world::LOCAL_PLAYER, previous, health, &mut mirror.relayed,
            origin)? else { return Ok(None) };
        relayed.complete_from(&practice.player.input_history, health, origin.shown());
        let relayed = relayed.translated(|id|
            remote_player::counterpart(id, mirror.entity, &practice.player.inventory, &mirror.inventory, |_| None));
        let Some(played) = relayed.play(&mut mirror.playback) else { return Ok(None) };
        remote_player::relayed_input(self.build, mirror.entity, &played, &mut self.ids).map(Some)
    }

    /// Dresses another member's soldier in their changed appearance. A failed update is not
    /// repeated; the member's next change tries again.
    fn update_remote(&mut self, conn: usize, appearance: &player::Appearance) -> anyhow::Result<Vec<u8>> {
        let Some(Some(remote)) = self.remotes.get_mut(&conn) else { anyhow::bail!("the member is not shown to this player") };
        let selected = remote.inventory.selected_weapon;
        let mut result = remote_player::dress(self.build, remote.entity, &mut remote.inventory, Some(&remote.appearance), appearance,
            &mut self.ids);
        if let Ok(frames) = &mut result && remote.inventory.selected_weapon != selected {
            remote.inventory.selected_weapon = selected;
            frames.extend(remote.inventory.draw_weapons(self.build, remote.entity, &self.ids));
        }
        remote.appearance = appearance.clone();
        result
    }

    fn respawn_remote(&mut self, other: &Shared) -> anyhow::Result<Vec<u8>> {
        let remote = self.remotes.get_mut(&other.conn).and_then(Option::as_mut).context("the member is not shown to this player")?;
        let mut frames = remote_player::dress(self.build, remote.entity, &mut remote.inventory, None, &other.appearance, &mut self.ids)?;
        frames.extend(ExitAfterlife { health: other.appearance.health, kind: 1,
            ..ExitAfterlife::spawn(remote.entity, other.spawn) }.message(self.build, &self.ids));
        remote.appearance = other.appearance.clone();
        remote.incarnation = other.incarnation;
        remote.deployed = other.deployed;
        remote.playback = input::Playback::after(other.sequence);
        Ok(frames)
    }

    /// Takes what the other members have yet to see of this player.
    fn take_shown(&mut self) -> Vec<Shown> {
        if let Some(practice) = &self.gameplay && practice.player.incarnation != self.state_incarnation {
            self.state_incarnation = practice.player.incarnation;
            self.state.clear();
            self.shown.push(Shown::State(self.state));
        }
        let mut shown = std::mem::take(&mut self.shown);
        if let Some(practice) = &mut self.gameplay {
            shown.extend(practice.player.abilities.take_shown());
        }
        shown
    }

    fn ongoing(&self) -> Vec<Shown> {
        let now = self.server_clock();
        self.gameplay.as_ref().map_or_else(Vec::new, |practice| {
            let mut shown = practice.player.abilities.ongoing(now);
            shown.extend(practice.area_healing.iter().filter_map(|healing| healing.observed_status(now)).map(Shown::Status));
            if let Some(status) = practice.burning.and_then(|burn| burn.status).filter(|status| now < status.until) {
                shown.push(Shown::Status(skills::UserStatus { remaining_ms: status.until - now, ..status }));
            }
            for status in practice.hot_shot.into_iter().chain(practice.power_ups.iter().map(|&(_, status)| status)) {
                shown.push(Shown::Status(skills::UserStatus { remaining_ms: status.until.saturating_sub(now), ..status }));
            }
            shown
        })
    }

    /// Uses of other members held back for this tick.
    fn render_pending(&mut self) -> Vec<u8> {
        let server_clock = u64::try_from(crate::game::time::since(self.started).as_millis()).unwrap_or(u64::MAX);
        let Some(practice) = &self.gameplay else { return Vec::new() };
        let clock = practice.player.snapshot_clock(self.build, server_clock);
        let mut frames = Vec::new();
        for remote in self.remotes.values_mut().flatten() {
            match remote.render_pending(self.build, &mut self.ids, &mut self.remote_npcs, clock) {
                Ok(rendered) => frames.extend(rendered),
                Err(error) => self.log.event("remote-use-failed", json!({"conn": self.conn, "error": format!("{error:#}")})),
            }
        }
        frames
    }

    /// Shows another member's use on their soldier in this player's view.
    fn render_shown(&mut self, conn: usize, shown: &Shown) -> anyhow::Result<Vec<u8>> {
        // A stuck grenade's graph names its victim as this client's world does.
        let mut shown = shown.clone();
        if let Shown::Grenade { grenade, .. } = &mut shown && let Some(stuck) = grenade.stuck.as_mut() && let Some((victim, _)) = stuck.victim {
            stuck.entity = if victim == self.conn { world::LOCAL_PLAYER } else {
                self.remotes.get(&victim).and_then(|remote| remote.as_ref()).map_or(Id::NULL, |remote| remote.entity)
            };
        }
        let shown = &shown;
        let Some(Some(remote)) = self.remotes.get_mut(&conn) else { anyhow::bail!("the member is not shown to this player") };
        let server_clock = u64::try_from(crate::game::time::since(self.started).as_millis()).unwrap_or(u64::MAX);
        let clock = self.gameplay.as_ref().context("only gameplay worlds show other players")?.player.snapshot_clock(self.build, server_clock);
        remote.render(self.build, shown, &mut self.ids, &mut self.remote_npcs, clock)
    }

    /// The client reports its own agent's state bits; the other members see them on its soldier.
    fn on_agent_report(&mut self, event: &ClientEvent) -> Option<Reply> {
        match agent_state::report(&event.message.body, world::LOCAL_PLAYER) {
            Ok(Some(state)) => {
                self.state.merge(state);
                if let Some(gameplay) = self.gameplay.as_mut() {
                    gameplay.player.aiming = self.state.is_aiming();
                }
                self.shown.push(Shown::State(state));
            }
            Ok(None) => {}
            Err(error) => return self.rejected(event, error),
        }
        None
    }

    /// Milliseconds since the player joined.
    pub fn server_clock(&self) -> u64 {
        u64::try_from(crate::game::time::since(self.started).as_millis()).unwrap_or(u64::MAX)
    }

    /// What the client needs before it leaves this world for another.
    pub fn leave_world(&mut self, server_clock: u64) -> Vec<u8> {
        let Some(gameplay) = self.gameplay.as_mut() else { return Vec::new() };
        let player = &mut gameplay.player;
        player.abilities.leave_world(self.build, &mut player.inventory, &self.ids, server_clock)
    }

    /// Answers a leave request once the client has nothing left to clean up.
    pub fn let_leave(&mut self) {
        if self.gameplay.as_ref().is_some_and(|gameplay| gameplay.player.abilities.cleaning_up()) { return; }
        if let Some(leaving) = self.leaving.take() { let _ = leaving.send(()); }
    }

    /// Advances the player's time-driven world state.
    pub fn tick(&mut self, server_clock: u64) -> Option<Reply> {
        let gameplay = self.gameplay.as_mut()?;
        let mut frames = gameplay.tick(self.build, &mut self.ids, server_clock);
        if self.brain.is_some() {
            let player = &mut gameplay.player;
            player.abilities.sync_bot_objects(self.build, &mut player.inventory, &mut self.ids, server_clock);
        }
        if std::mem::take(&mut self.legacy_progress_dirty) && self.world.kind == WorldKind::Match && !self.match_persisted {
            let xp = self.player.progression.xp.saturating_sub(self.match_start_xp).max(0) as u32;
            frames.extend(progression::live_legacy_update(self.build, &mut self.ids, &self.player.progression,
                &self.player.owned, &self.match_badge_stats, xp, &mut self.sent_legacy_progress));
        }
        if !frames.is_empty() {
            return Some((self.gameplay_label("practice-tick", "match-tick"), frames));
        }
        // The session sends a player whose Practice time is up back to the menu.
        if self.session_ends_at.is_some_and(|end| server_clock >= end) {
            self.session_ends_at = None;
            self.log.event("practice-session-ended", json!({"conn": self.conn}));
            return Some(("practice-session-ended", self.leave_world(server_clock)));
        }
        None
    }

    pub fn confirm(&mut self, choice: Choice) -> Reply {
        match choice {
            Choice::Booster { store, activation } => {
                self.player.boosters = activation.remaining;
                if activation.stock == 0 { self.player.owned.retain(|&item| item != store); }
                let mut frames = events::booster_consumed(self.build, &mut self.ids, store, activation.stock);
                frames.extend(events::booster_status(self.build, self.player.boosters));
                ("booster-activated", frames)
            }
            Choice::Cosmetic(slot, item) => {
                self.log.event("cosmetic-equipped", json!({"conn": self.conn, "key": slot.name(), "item": item.to_guid()}));
                self.player.cosmetics.retain(|(saved, _)| *saved != slot);
                self.player.cosmetics.push((slot, item));
                ("cosmetic-equipped", events::equipped(self.build, slot, item, &mut self.ids))
            }
            Choice::Outfit { character, outfit, faction, sequence } => {
                self.log.event("cosmetic-equipped", json!({"conn": self.conn, "key": outfit_key(character), "item": outfit.to_guid()}));
                self.player.outfits.insert(character, outfit);
                if let Some(practice) = &mut self.gameplay {
                    practice.player.prefer_outfit(character, outfit);
                }
                ("outfit-preferred", events::preferred_outfit(self.build, character, outfit, faction, sequence, &mut self.ids))
            }
            Choice::Loadout(saved) => {
                let (edit, loadout) = *saved;
                let current = self.custom_loadout(edit.index);
                let reply = edit.confirmation(self.build, &mut self.ids, &current, &loadout);
                self.log.event("custom-loadout-saved", json!({"conn": self.conn, "index": edit.index, "loadout": loadout}));
                if let Some(practice) = &mut self.gameplay {
                    practice.player.save_loadout(edit.index, loadout.clone());
                }
                self.player.loadouts.insert(edit.index, loadout);
                ("custom-loadout-saved", reply)
            }
            Choice::LegacyOptIn { cancelled, started } => {
                self.log.event("legacy-opt-in", json!({"conn": self.conn, "cancelled": cancelled.map(Id::to_guid),
                    "started": started.map(Id::to_guid)}));
                self.player.progression.legacy_opted_in = started;
                let groups: Vec<Id> = cancelled.into_iter().chain(started).collect();
                ("legacy-opt-in", progression::legacy_update(self.build, &mut self.ids, &self.player.progression, &self.player.owned, &groups))
            }
            Choice::PrestigeStart(state) => {
                if let Some(state) = state {
                    self.log.event("prestige-started", json!({"conn": self.conn,
                        "lockedTrack": state.locked_track_gear.len(), "lockedVault": state.locked_vault_gear.len()}));
                    self.player.progression.prestige = state;
                }
                ("prestige-started", progression::prestige_sync(self.build, &mut self.ids, &self.player.progression.prestige))
            }
            Choice::PrestigeUnlock { item, result } => {
                if let Some(ans) = result {
                    self.log.event("prestige-gear-unlocked", json!({"conn": self.conn, "item": ans.item_uid.to_guid(),
                        "isVault": ans.is_vault, "tokens": ans.tokens}));
                    self.player.progression.prestige = ans.prestige;
                    ("prestige-gear-unlocked", progression::prestige_unlock_gear(
                        self.build, &mut self.ids, ans.item_uid, ans.unlock_all_vault, ans.is_vault, ans.tokens,
                    ))
                } else {
                    ("prestige-gear-unlocked", progression::prestige_unlock_gear(
                        self.build, &mut self.ids, item, false, false, self.player.progression.prestige.tokens,
                    ))
                }
            }
        }
    }

    /// The player's custom loadout at `index`, or the build's default before they edited it.
    fn custom_loadout(&self, index: usize) -> CustomLoadout {
        self.player.loadouts.get(&index).cloned().unwrap_or_else(|| CustomLoadout::new(&self.build.custom_loadouts.default))
    }

    /// Handles one client event; `server_clock` is the session time in milliseconds.
    pub fn handle(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Reply> {
        let events = &self.build.events;
        let opcode = event.message.opcode;
        if opcode == events.input_batch && self.gameplay.is_some() {
            self.on_input(event, server_clock)
        } else if opcode == events.client_player_ready {
            self.on_player_ready(server_clock)
        } else if opcode == events.teleport_finished && let Some(gameplay) = self.gameplay.as_mut() {
            match events::teleport_finished(&event.message.body) {
                Ok(()) => {
                    gameplay.on_teleport_finished();
                    self.native_spawn_confirmed |= gameplay.spawned();
                    None
                }
                Err(error) => self.rejected(event, error),
            }
        } else if opcode == events.client_spawn_state && let Some(gameplay) = self.gameplay.as_mut() {
            match events::spawn_completed(&event.message.body) {
                Ok(completed) => {
                    if !completed { return None; }
                    let reply = gameplay.on_spawn_completed(self.build, &self.ids);
                    if let Some(wait) = gameplay.take_spawn_wait() {
                        self.log.event("spawn-completed", json!({"conn": self.conn, "waitMs": wait.as_millis() as u64}));
                    }
                    self.native_spawn_confirmed |= gameplay.spawned();
                    (!reply.is_empty()).then_some(("spawn-loading-finished", reply))
                }
                Err(error) => self.rejected(event, error),
            }
        } else if Some(opcode) == events.join_in_progress && self.gameplay.is_some() {
            match events::ready_to_join(&event.message.body) {
                Ok(()) => { self.on_ready_to_join(); None }
                Err(error) => self.rejected(event, error),
            }
        } else if opcode == events.request_matchmaking_token {
            let token = self.admission.issue_matchmaking_token();
            match token.and_then(|token| token.event(self.build, &event.message.body, &self.ids)) {
                Ok(reply) => Some(("matchmaking-token", reply)),
                Err(error) => self.rejected(event, error),
            }
        } else if opcode == events.profile_operation && self.gameplay.is_some() {
            self.on_profile_operation(event, server_clock)
        } else if opcode == events.exit_afterlife {
            self.on_exit_afterlife(event, server_clock)
        } else if opcode == events.health_snapshot && self.gameplay.is_some() {
            self.on_agent_report(event)
        } else if Some(opcode) == events.continuous_fire && self.gameplay.is_some() {
            let result = skills::fire::FireRequest::parse(&event.message.body, world::LOCAL_PLAYER, self.build.codec).and_then(|request| {
                let player = &mut self.gameplay.as_mut().expect("gameplay").player;
                anyhow::ensure!(player.alive(), "a dead player cannot fire");
                player.abilities.on_fire(self.build, request, &player.inventory, server_clock)
            });
            match result { Ok(()) => None, Err(error) => self.rejected(event, error) }
        } else if Some(opcode) == events.validate_targets && let Some(gameplay) = self.gameplay.as_mut() {
            match gameplay.on_hijack_targets(self.build, &event.message.body, server_clock) {
                Ok(()) => None,
                Err(error) => self.rejected(event, error),
            }
        } else if let Some(event_id) = events.validate_camera.filter(|&id| id == opcode) && self.gameplay.is_some() {
            self.on_camera_info(event, event_id)
        } else if Some(opcode) == events.graph_outputs && self.gameplay.is_some() {
            match skills::NodeOutputs::parse(&event.message.body, world::LOCAL_PLAYER) {
                Ok(outputs) if self.build.hijack_outputs_node == Some(outputs.node) => {
                    match self.gameplay.as_mut()?.on_hijack_outputs(self.build, &outputs) {
                        Ok(()) => None,
                        Err(error) => self.rejected(event, error),
                    }
                }
                Ok(outputs) => {
                    let gameplay = self.gameplay.as_mut()?;
                    if let Some(frames) = gameplay.on_flash_camera(self.build, &outputs, &mut self.ids, server_clock) {
                        return (!frames.is_empty()).then_some(("flash-blind", frames));
                    }
                    gameplay.player.abilities.on_graph_outputs(&outputs);
                    None
                }
                Err(error) => self.rejected(event, error),
            }
        } else if opcode == events.skill_start && self.gameplay.is_some() {
            self.on_skill_start(event, server_clock)
        } else if Some(opcode) == events.skill_node_finished && self.gameplay.is_some() {
            match skills::NodeFinished::parse(&event.message.body, world::LOCAL_PLAYER) {
                Ok(request) => {
                    let player = &mut self.gameplay.as_mut()?.player;
                    if player.phase != player::Phase::Playing || player.health <= 0. { return None; }
                    player.abilities.track_pending_field_position(player.position.position);
                    let frames = player.abilities.on_node_finished(self.build, request, &self.ids, server_clock, player.aiming);
                    (!frames.is_empty()).then_some(("skill-node-finished", frames))
                }
                Err(error) => self.rejected(event, error),
            }
        } else if Some(opcode) == events.skill_cancelled && self.gameplay.is_some() {
            match skills::NodeFinished::parse_cancel(&event.message.body, world::LOCAL_PLAYER) {
                Ok(request) => {
                    // It counts even when its owner has just died: their graph has already let go of the device.
                    let player = &mut self.gameplay.as_mut()?.player;
                    player.abilities.recall_deployment(self.build, &mut player.inventory, request, &self.ids, server_clock)
                        .map(|frames| ("deployment-recalled", frames))
                }
                Err(error) => self.rejected(event, error),
            }
        } else if opcode == events.skill_interaction && self.gameplay.is_some() {
            match skills::Interaction::parse(&event.message.body, world::LOCAL_PLAYER) {
                Ok(interaction) => {
                    let player = &mut self.gameplay.as_mut()?.player;
                    if !player.alive() { return None; }
                    let position = player.position.position;
                    let frames = player.abilities.pick_up_mine(self.build, &mut player.inventory, &interaction, position, &self.ids);
                    self.log.event(if frames.is_some() { "mine-picked-up" } else { "interaction-ignored" }, json!({"conn": self.conn,
                        "instance": interaction.instance.to_guid(), "node": interaction.node, "state": interaction.state}));
                    match frames {
                        Some(frames) => Some(("mine-picked-up", frames)),
                        // The mine's graph adds the mine to the client's count before the server answers, also for
                        // one the server no longer has: without the correction it can be picked up and thrown for ever.
                        None if interaction.state == skills::Interaction::INTERACTED => Some(("gadget-corrected",
                            player.inventory.gadget_snapshot(self.build, world::LOCAL_PLAYER, &self.ids))),
                        None => None,
                    }
                }
                Err(error) => self.rejected(event, error),
            }
        } else if opcode == events.skill_object_request && self.gameplay.is_some() {
            let request = skills::ObjectRequest::actor(self.build, &event.message.body).and_then(|actor| {
                let request = skills::ObjectRequest::parse(self.build, &event.message.body, actor)?;
                if actor == world::LOCAL_PLAYER {
                    self.gameplay.as_mut().expect("gameplay").player.on_skill_object(self.build, &request, &mut self.ids)
                } else {
                    let remote = self.remotes.values().flatten().find(|remote| remote.entity == actor)
                        .context("skill object targets an unknown player")?;
                    remote.requested_object(self.build, &request, &mut self.ids)
                }
            });
            match request {
                Ok(reply) => reply.map(|reply| ("practice-skill-object", reply)),
                Err(error) => self.rejected(event, error),
            }
        } else {
            None
        }
    }

    /// The camera must lie at the player's eyes, within the tolerance shots get for their origin.
    fn on_camera_info(&mut self, event: &ClientEvent, event_id: u16) -> Option<Reply> {
        let info = match skills::camera::CameraInfo::parse(&event.message.body, world::LOCAL_PLAYER) {
            Ok(info) => info,
            Err(error) => return self.rejected(event, error),
        };
        let feet = self.gameplay.as_ref()?.player.position.position;
        let valid = skills::ballistic::distance(info.position(), [feet[0], feet[1] + CAMERA_HEIGHT, feet[2]]) <= CAMERA_TOLERANCE;
        if self.ids.index(info.instance).is_none() && self.ids.next_index() >= 8192 {
            return self.rejected(event, anyhow::anyhow!("ID table capacity reached"));
        }
        let mut frames = events::announce(self.build, &mut self.ids, &[info.instance]);
        frames.extend(info.reply(event_id, world::LOCAL_PLAYER, valid, &self.ids));
        self.log.event("camera-validated", json!({"conn": self.conn, "node": info.node, "valid": valid}));
        Some(("camera-validated", frames))
    }

    fn on_skill_start(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Reply> {
        match skills::StartRequest::parse(&event.message.body, world::LOCAL_PLAYER) {
            Ok(request) => {
                let reply = self.gameplay.as_mut()?.player.on_skill_start(self.build, &request, &mut self.ids, server_clock);
                self.log.event(if reply.is_some() { "practice-skill-start-replied" } else { "practice-skill-start-unimplemented" }, json!({"conn": self.conn,
                    "script": request.scripts[0].to_guid(), "instance": request.instance.to_guid(),
                    "argumentTypes": request.arguments.iter().map(|argument| &argument.type_name).collect::<Vec<_>>(),
                    "flags": request.flags, "reusedInstance": request.reused_instance}));
                reply.map(|reply| ("practice-skill-instance", reply))
            }
            Err(error) => self.rejected(event, error),
        }
    }

    fn on_input(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Reply> {
        let previous = self.gameplay.as_ref()?.player.input;
        let origin = self.input_origin();
        let reply = self.on_practice_input(event, server_clock);
        if self.input_checkpoint() == previous { return reply }
        let mirrored = self.mirror_input(&event.message.body, previous, origin);
        match mirrored {
            Ok(None) => reply,
            Ok(Some(frames)) => {
                let (label, mut reply) = reply.unwrap_or(("practice-mirror", Vec::new()));
                reply.extend(frames);
                Some((label, reply))
            }
            Err(error) => {
                self.log.event("practice-mirror-unsupported", json!({"conn": self.conn, "error": format!("{error:#}")}));
                reply
            }
        }
    }

    fn on_practice_input(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Reply> {
        let practice = self.gameplay.as_mut()?;
        let before = practice.player.character();
        let previous_origin = practice.player.clock_origin();
        let suspicion = (practice.rejected_shots, practice.implausible_moves);
        let suppress_receipts = self.no_receipts.load(std::sync::atomic::Ordering::Relaxed);
        match practice.on_input_opts(self.build, &event.message.body, &mut self.ids, server_clock, suppress_receipts,
            event.stream_type == crate::netcode::PACKET_INPUT) {
            Ok(reply) => {
                if (practice.rejected_shots, practice.implausible_moves) != suspicion {
                    self.log.event("implausible-input", json!({"conn": self.conn, "rejectedShots": practice.rejected_shots,
                        "implausibleMoves": practice.implausible_moves}));
                }
                if practice.player.abilities.take_field_cleaned() { self.log.event("ability-field-cleaned", json!({"conn": self.conn})); }
                if let Some((item, sequence)) = practice.player.abilities.take_refused_throw() {
                    self.log.event("throw-refused", json!({"conn": self.conn, "sequence": sequence,
                        "item": practice.player.inventory.item_type(item).map(Id::to_guid)}));
                }
                for refused in practice.refused_ammo.drain(..) {
                    self.log.event("ammo-corrected", json!({"conn": self.conn, "weapon": refused.weapon.to_guid(),
                        "clip": refused.server.clip, "reserve": refused.server.reserve,
                        "reported": refused.reported.iter().map(|operation| json!({"kind": operation.kind, "clip": operation.clip, "reserve": operation.reserve})).collect::<Vec<_>>()}));
                }
                if let Some((input, elapsed)) = practice.player.clock_origin().filter(|origin| Some(*origin) != previous_origin) {
                    self.log.event("practice-clock-origin", json!({"conn": self.conn,
                        "inputClock": input as i64, "connectionElapsed": elapsed}));
                }
                if let Some(character) = practice.player.character().filter(|_| practice.player.character() != before) {
                    self.log.event("practice-character-request", json!({"conn": self.conn, "type": event.stream_type,
                        "character": character.to_guid(), "applied": practice.player.applied.is_some_and(|applied| applied.character == Some(character))}));
                }
                reply.map(|reply| ("practice-input-checkpoint", reply))
            }
            Err(error) => {
                self.log.event("practice-input-unsupported", json!({"conn": self.conn, "type": event.stream_type,
                    "hex": hex::encode(&event.frame), "error": format!("{error:#}")}));
                None
            }
        }
    }

    fn on_player_ready(&mut self, server_clock: u64) -> Option<Reply> {
        if self.ready {
            // A menu reload can clear the server-ready confirmation after the first reply.
            return (self.world.kind == WorldKind::Menu).then(|| ("enter-world", events::enter_world(self.build)));
        }
        let (label, enter_world) = match &mut self.gameplay {
            Some(gameplay) => (if self.world.kind == WorldKind::Match { "match-enter-world" } else { "practice-enter-world" },
                gameplay.on_player_ready(self.build, &self.ids, server_clock)?),
            None => ("enter-world", events::enter_world(self.build)),
        };
        let mut reply = Vec::new();
        self.ready = true;
        // Before the owned items: on those the client works out by itself whether the player may start a Prestige
        // track, unless it knows that they are on one (S3 `2268640`). A later sync then looks like a track's start
        // (`1801690`), and that refresh crashes the game once the player has passed the track's first level.
        reply.extend(progression::prestige_sync(self.build, &mut self.ids, &self.player.progression.prestige));
        if !self.player.owned.is_empty() {
            reply.extend(events::owned_store_items(self.build, &self.player.store_quantities(), &mut self.ids));
        }
        for (slot, item) in equipped_cosmetics(self.build, &self.player.cosmetics) {
            reply.extend(events::equipped(self.build, slot, item, &mut self.ids));
        }
        let mut outfits: Vec<(Id, Id)> = self.player.outfits.iter().map(|(&character, &outfit)| (character, outfit)).collect();
        outfits.sort_by_key(|&(character, _)| character.to_guid());
        for (character, outfit) in outfits {
            let faction = crate::content::get().character(character).map_or(self.build.layout.faction_none, |known| known.faction);
            reply.extend(events::preferred_outfit(self.build, character, outfit, faction, 0, &mut self.ids));
        }
        // Sync career statistics, skill rating, badges, weapon XP and (in menu) last match results.
        reply.extend(progression::gameplay_statistics_initial(self.build, &mut self.ids, &self.player.progression));
        reply.extend(progression::challenge_catalog(self.build, &mut self.ids, &self.player.progression, &self.player.owned));
        reply.extend(progression::weapon_xp_sync(self.build, &mut self.ids, world::LOCAL_PLAYER, &self.player.progression));
        reply.extend(progression::character_xp_sync(self.build, &mut self.ids, world::LOCAL_PLAYER, &self.player.progression));
        reply.extend(world_info::player_record(self.build, self.world.kind == WorldKind::Menu, self.player.rewards_track.is_some()));
        if self.world.kind == WorldKind::Menu
            && let Some(saved) = &self.player.progression.last_match_result
        {
            reply.extend(progression::saved_match_results(self.build, &mut self.ids, &self.admission.player.profile, saved));
        }
        // Opening faction selection builds its tiles from the ownership already received.
        if self.world.kind != WorldKind::Menu {
            reply.extend(team::message(self.build, world::LOCAL_PLAYER, self.team, &self.ids));
        }
        reply.extend(enter_world);
        if self.world.kind == WorldKind::Menu && self.player.boosters != [0; 2] {
            reply.extend(events::booster_status(self.build, self.player.boosters));
        }
        Some((label, reply))
    }

    /// Why the player may not select a loadout: a custom loadout uses gear an active Prestige track
    /// locks, or an unearned challenge reward. Preset loadouts remain usable even when they include
    /// locked gear, matching the original server.
    fn loadout_lock(&self, loadout: loadout::LoadoutId) -> Option<&'static str> {
        let prestige = &self.player.progression.prestige;
        let (primary, secondary, gadget, items) = match loadout {
            loadout::LoadoutId::Custom(index) => {
                let custom = self.custom_loadout(index);
                let l = &custom.loadout;
                let items: Vec<Id> = [&l.primary, &l.secondary].into_iter()
                    .flat_map(|weapon| std::iter::once(weapon.item).chain(weapon.attachments.iter().copied()))
                    .chain([l.skill, l.gadget]).collect();
                (l.primary.item, l.secondary.item, Some(l.gadget), items)
            }
            loadout::LoadoutId::Preset(_) | loadout::LoadoutId::Admin => return None,
        };
        if prestige.is_prestiging && (prestige.is_locked(primary) || prestige.is_locked(secondary) || gadget.is_some_and(|g| prestige.is_locked(g))) {
            return Some("loadout contains prestige-locked gear");
        }
        items.iter().any(|item| self.player.challenge_locked.contains(item)).then_some("loadout contains a locked challenge reward")
    }

    fn on_profile_operation(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Reply> {
        let selected = loadout::selected(&event.message.body, self.build.custom_loadouts.count).map(|selection| match selection {
            // A client in a running match names its first loadout as one for the next respawn.
            Some(Selection::OnRespawn(loadout)) if self.join_selection.is_some() || self.joined_in_progress => Some(Selection::Now(loadout)),
            selection => selection,
        });
        match selected {
            Ok(Some(Selection::Now(loadout))) => {
                // Even a refused loadout ends the selection: the player keeps the default one.
                self.confirm_join_selection();
                if let Some(reason) = self.loadout_lock(loadout) {
                    return self.rejected(event, anyhow::anyhow!(reason));
                }
                let asked = loadout;
                let loadout = self.gameplay.as_mut()?.player.permitted(asked);
                let replaced = if loadout == asked { Vec::new() } else { loadout::select(self.build, loadout, &mut self.ids) };
                self.log.event("practice-loadout-selected", json!({"conn": self.conn,
                    "loadout": format!("{loadout:?}")}));
                let reply = match self.gameplay.as_mut()?.on_loadout(self.build, loadout, &mut self.ids) {
                    Ok(None) if replaced.is_empty() => return None,
                    Ok(reply) => [replaced, reply.unwrap_or_default()].concat(),
                    Err(error) => return self.rejected(event, error),
                };
                if self.world.kind == WorldKind::Practice && self.in_game_since.is_none() {
                    self.in_game_since = Some(server_clock);
                    let session = self.gameplay.as_ref()?.session();
                    self.session_ends_at = Some(server_clock + session.as_millis() as u64);
                }
                Some((self.gameplay_label("practice-match-start", "match-player-start"), reply))
            }
            Ok(Some(Selection::OnRespawn(loadout))) => {
                if let Some(reason) = self.loadout_lock(loadout) {
                    return self.rejected(event, anyhow::anyhow!(reason));
                }
                let asked = loadout;
                let loadout = self.gameplay.as_mut()?.player.permitted(asked);
                let replaced = if loadout == asked { Vec::new() } else { loadout::select(self.build, loadout, &mut self.ids) };
                self.log.event("practice-respawn-loadout-selected", json!({"conn": self.conn,
                    "loadout": format!("{loadout:?}")}));
                match self.gameplay.as_mut()?.on_respawn_loadout(self.build, loadout, &mut self.ids, server_clock) {
                    Ok(None) if replaced.is_empty() => None,
                    Ok(reply) => Some(("practice-loadout-change", [replaced, reply.unwrap_or_default()].concat())),
                    Err(error) => self.rejected(event, error),
                }
            }
            Ok(None) => None,
            Err(error) => self.rejected(event, error),
        }
    }

    /// The client requests a respawn; the server chooses its position.
    fn on_exit_afterlife(&mut self, event: &ClientEvent, server_clock: u64) -> Option<Reply> {
        match ExitAfterlife::request(&event.message.body, world::LOCAL_PLAYER) {
            Ok(request) if self.ids.index(request.other).is_some() => {
                // A loadout changed during play is granted before the spawn, like the first one.
                let reply = match &mut self.gameplay {
                    Some(gameplay) if gameplay.plan.is_some_and(|plan| plan.rules.one_life()) => {
                        return self.rejected(event, anyhow::anyhow!("the player respawns at the next round"));
                    }
                    // Practice offers a respawn at any time; a match only after the mode's respawn delay.
                    Some(practice) if practice.plan.as_ref().is_some_and(|plan| practice.died_at
                        .is_none_or(|died_at| server_clock < died_at + plan.rules.respawn_delay_ms)) => {
                        if !practice.dead() {
                            return self.rejected(event, anyhow::anyhow!("only a dead match player respawns"));
                        }
                        // The client's countdown can end a tick before the server's and asks only once;
                        // the world respawns the player when the delay ends.
                        practice.respawn_requested = true;
                        self.log.event("respawn-request-deferred", json!({"conn": self.conn}));
                        return None;
                    }
                    Some(practice) => {
                        match practice.respawn_chosen(self.build, &mut self.ids, server_clock) {
                            Ok(reply) => reply,
                            Err(error) => return self.rejected(event, error),
                        }
                    }
                    None => request.message(self.build, &self.ids),
                };
                Some(("exit-afterlife", reply))
            }
            Ok(request) => {
                self.log.event("exit-afterlife-unknown-ids", json!({"conn": self.conn, "request": format!("{request:?}")}));
                None
            }
            Err(error) => self.rejected(event, error),
        }
    }

    fn rejected(&self, event: &ClientEvent, error: anyhow::Error) -> Option<Reply> {
        self.log.event("client-event-error", json!({"conn": self.conn, "type": event.stream_type,
            "delimiter": event.message.opcode, "error": format!("{error:#}")}));
        None
    }
}

/// Each slot's saved cosmetic, otherwise the build's default.
fn equipped_cosmetic(build: &Build, saved: &[(Slot, Id)], slot: Slot) -> Id {
    equipped_cosmetics(build, saved).into_iter().find(|&(equipped, _)| equipped == slot).map_or(Id::NULL, |(_, item)| item)
}

fn equipped_cosmetics(build: &Build, saved: &[(Slot, Id)]) -> Vec<(Slot, Id)> {
    Slot::ALL.into_iter().chain(Slot::BADGES).filter_map(|slot| {
        let item = saved.iter().find(|(saved, _)| *saved == slot).map(|&(_, item)| item);
        item.or_else(|| build.default_cosmetics.get(&slot).copied()).map(|item| (slot, item))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;
    use std::time::Duration;

    #[test]
    fn a_loadout_with_a_locked_challenge_reward_is_kept_but_not_selectable() {
        let build = season3();
        let world = World { kind: WorldKind::Menu, map: Id::NULL };
        let folder = std::env::temp_dir().join(format!("battlecat-challenge-lock-{}", std::process::id()));
        let locked = Id { low: 0x93, high: 0x52 };
        let mut custom = CustomLoadout::new(&build.custom_loadouts.default);
        custom.loadout.secondary.item = locked;
        let player = PlayerData { loadouts: HashMap::from([(1, custom)]), challenge_locked: std::collections::HashSet::from([locked]), ..PlayerData::default() };
        let member = Member::new(build, world, IdTable::default(), Admission::new(&[0; 32], &build.app_build_id, "test-auth"),
            EventLog::open(&folder).unwrap(), 1, practice::Settings::default(), player, playlists::defaults(build));
        assert_eq!(member.custom_loadout(1).loadout.secondary.item, locked, "the loadout is still sent");
        assert_eq!(member.loadout_lock(loadout::LoadoutId::Custom(1)), Some("loadout contains a locked challenge reward"));
        assert_eq!(member.loadout_lock(loadout::LoadoutId::Custom(0)), None);
        // Preset loadouts containing locked weapons or gadgets remain selectable.
        let preset = &crate::content::get().loadouts[0];
        let mut preset_player = PlayerData::default();
        preset_player.challenge_locked.insert(preset.primary.item_type);
        if let Some(gadget) = preset.gadget { preset_player.challenge_locked.insert(gadget); }
        preset_player.progression.prestige.is_prestiging = true;
        let preset_member = Member::new(build, world, IdTable::default(), Admission::new(&[0; 32], &build.app_build_id, "test-auth"),
            EventLog::open(&folder).unwrap(), 2, practice::Settings::default(), preset_player, playlists::defaults(build));
        assert_eq!(preset_member.loadout_lock(loadout::LoadoutId::Preset(preset.id)), None);
    }

    #[test]
    fn a_retried_menu_ready_does_not_reinitialize_the_world() {
        for build in crate::build::all() {
            let world = World { kind: WorldKind::Menu, map: Id::NULL };
            let mut ids = IdTable::default(); ids.add(&[Id::NULL, world::LOCAL_PLAYER]);
            let folder = std::env::temp_dir().join(format!("battlecat-menu-ready-{}-{}", std::process::id(), build.name));
            let mut member = Member::new(build, world, ids, Admission::new(&[0; 32], &build.app_build_id, "test-auth"),
                EventLog::open(&folder).unwrap(), 1, practice::Settings::default(), PlayerData::default(), playlists::defaults(build));
            member.player.owned.push(Id { low: 7, high: 8 });
            let (_, initial) = member.on_player_ready(0).unwrap();
            assert!(initial.len() > events::enter_world(build).len());
            assert!(member.ready);
            let (label, frames) = member.on_player_ready(1).unwrap();
            assert_eq!(label, "enter-world");
            assert_eq!(frames, events::enter_world(build), "retry acknowledges entry without repeating initialization");
        }
    }

    #[test]
    fn a_practice_session_ends_once_its_time_is_up() {
        let build = season3();
        let world = World { kind: WorldKind::Practice, map: crate::content::get().practice_zone.map };
        let folder = std::env::temp_dir().join(format!("battlecat-practice-end-{}", std::process::id()));
        let mut member = Member::new(build, world, IdTable::default(), Admission::new(&[0; 32], &build.app_build_id, "test-auth"),
            EventLog::open(&folder).unwrap(), 1, practice::Settings::default(), PlayerData::default(), playlists::defaults(build));
        member.session_ends_at = Some(5000);
        assert!(member.tick(4999).is_none());
        assert_eq!(member.tick(5000), Some(("practice-session-ended", Vec::new())));
        assert!(member.tick(6000).is_none(), "the session ends once");
    }

    #[test]
    fn a_late_match_spawn_request_rebases_prediction_once() {
        for build in crate::build::all() {
            let plan = match_world::test_plan(build, 1, 0, 0, 2);
            let world = World { kind: WorldKind::Match, map: plan.map.world };
            let folder = std::env::temp_dir().join(format!("battlecat-spawn-completion-{}-{}", std::process::id(), build.name));
            let log = EventLog::open(&folder).unwrap();
            let mut member = Member::new(build, world, IdTable::default(), Admission::new(&[0;32], &build.app_build_id, "test-auth"),
                log, 1, practice::Settings::default(), PlayerData::default(), playlists::defaults(build)).with_match(plan);
            member.bootstrap().unwrap();
            let frame = crate::wire::message(build.events.client_spawn_state, &fixture!("player-spawn-completed-raw"));
            let completed = ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame };
            assert!(member.handle(&completed, 0).is_none(), "completion before a server spawn is ignored");
            member.on_player_ready(0).unwrap();
            member.match_state(&match_world::Snapshot { state: match_info::GameModeState::InGame,
                duration: Duration::from_secs(600), elapsed: Duration::from_secs(1), paused: false, overtime: None });
            member.gameplay.as_mut().unwrap().on_loadout(build, loadout::LoadoutId::Custom(0), &mut member.ids).unwrap().unwrap();
            assert!(member.handle(&completed, 0).is_none(), "an automatic loadout alone does not request the initial spawn");
            assert!(member.gameplay.as_ref().unwrap().player.position_correction.is_none());
            let frame = match build.codec {
                crate::build::Codec::Season2 => fixture!("season2-faction-input-0"),
                crate::build::Codec::Season3 => fixture!("season3-match-initial-faction-input"),
            };
            let faction = ClientEvent { stream_type: 4, message: Message::parse(&frame).unwrap(), frame };
            let (_, frames) = member.handle(&faction, 0).expect("a character and faction start the native spawn");
            let mut reader = crate::wire::FrameReader::default(); reader.push(&frames);
            let messages: Vec<_> = std::iter::from_fn(|| reader.next_frame().unwrap())
                .map(|frame| Message::parse(&frame).unwrap()).collect();
            let at = |opcode| messages.iter().position(|message| message.opcode == opcode).unwrap();
            assert!(at(build.events.agent_actions) < at(build.events.spawn_transition), "initialize the character before requesting its spawn");
            assert!(at(build.events.input_ack) < at(build.events.spawn_transition));
            let ack = &messages[at(build.events.input_ack)];
            let mut r = crate::wire::Reader::new(&ack.body);
            assert_eq!(r.uint().unwrap(), member.ids.index(world::LOCAL_PLAYER).unwrap());
            assert_eq!(r.int().unwrap(), member.input_checkpoint().unwrap().sequence);
            r.i64().unwrap(); r.byte().unwrap(); r.int().unwrap();
            let flags: &[bool] = if build.codec == crate::build::Codec::Season2 {
                &[true, true, false, true, false, false]
            } else { &[true, false, true, true, false] };
            for &flag in flags { assert_eq!(r.boolean().unwrap(), flag); }
            assert_eq!(r.finite_vec3().unwrap(), plan.spawn.position);
            assert_eq!(r.f32().unwrap(), plan.spawn.angle);
            r.finish().unwrap();
            assert_eq!(member.gameplay.as_ref().unwrap().player.position, plan.spawn);
            let (_, repeated) = member.handle(&faction, 0).unwrap_or(("empty", Vec::new()));
            let mut reader = crate::wire::FrameReader::default(); reader.push(&repeated);
            assert!(!std::iter::from_fn(|| reader.next_frame().unwrap())
                .any(|frame| Message::parse(&frame).unwrap().opcode == build.events.spawn_transition));
            member.gameplay.as_mut().unwrap().player.position.position[1] -= 2.3;
            for body in [vec![0], vec![0x80,0x80,0x80,0x80,0x10,2,4],
                vec![0x80,0x80,0x80,0x80,0x10,1,6], vec![0x80,0x80,0x80,0x80,0x10,1,4,0]] {
                let frame = crate::wire::message(build.events.client_spawn_state, &body);
                let invalid = ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame };
                assert!(member.handle(&invalid, 1).is_none(), "invalid or foreign reports cannot place the player");
            }
            for state in [0, 1] {
                let mut body = crate::wire::Writer::default(); body.raw_id(world::LOCAL_PLAYER); body.int(state);
                let frame = body.into_message(build.events.client_spawn_state);
                let event = ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame };
                assert!(member.handle(&event, 2).is_none(), "an unfinished spawn does not place the player");
            }
            let game = member.gameplay.as_ref().unwrap();
            assert_ne!(game.player.position, plan.spawn);
            assert!(game.player.position_correction.is_none());
            let before = game.player.clone();
            assert_eq!(member.handle(&completed, 3).is_some(), build.events.release_control.is_some(), "completion records the finished native transition");
            assert_eq!(member.gameplay.as_ref().unwrap().player, before, "completion cannot rebase or refill a second time");
            assert!(member.handle(&completed, 4).is_none());
            assert!(member.gameplay.as_ref().unwrap().player.position_correction.is_none());
            member.gameplay.as_mut().unwrap().respawn(build, plan.spawn, &mut member.ids, 5).unwrap();
            let player = &member.gameplay.as_ref().unwrap().player;
            assert_eq!((player.position_correction, player.origin), (None, plan.spawn.position), "a respawn rebases the client at once");
            assert!(member.handle(&completed, 6).is_none(), "later respawns do not rearm initial placement");

            let mut practice = Gameplay::default();
            let mut table = IdTable::default(); table.add(&[Id::NULL, world::LOCAL_PLAYER]);
            table.add(&match_info::practice_ids());
            practice.on_player_ready(build, &table, 0).unwrap();
            practice.on_loadout(build, loadout::LoadoutId::Custom(0), &mut table).unwrap();
            assert!(practice.on_spawn_completed(build, &table).is_empty());
            assert!(practice.player.position_correction.is_none(), "Practice keeps its existing spawn flow");
        }
    }

    #[test]
    fn menu_refresh_announces_new_labels_before_the_update_without_resetting_the_world() {
        for build in crate::build::all() {
            let world = World { kind: WorldKind::Menu, map: crate::content::get().map("bc_frontend").unwrap() };
            let log = EventLog::open(&std::env::temp_dir().join(format!("battlecat-playlists-{}-{}", std::process::id(),build.name))).unwrap();
            let mut member = Member::new(build, world, IdTable::default(), Admission::new(&[0;32], &build.app_build_id,"test-auth"),
                log, 1, practice::Settings::default(), PlayerData::default(), playlists::defaults(build));
            member.bootstrap().unwrap();
            let mut definitions = member.playlists.clone();
            definitions.truncate(1);
            definitions[0].name = "Host's renamed playlist".into();
            definitions[0].label = Id { low: 500, high: 600 };
            let (_, frames) = member.admin(&admin::Command::Playlists(definitions.clone()), 0).unwrap();
            let mut reader = crate::wire::FrameReader::default(); reader.push(&frames);
            let messages: Vec<_> = std::iter::from_fn(|| reader.next_frame().unwrap())
                .map(|f| Message::parse(&f).unwrap().opcode).collect();
            assert_eq!(messages, vec![build.events.id_table,build.events.playlists]);
            assert_eq!(member.world.kind,world.kind);
            assert_eq!(member.world.map,world.map);
            assert_eq!(member.playlists,definitions);
            let (_, frames) = member.admin(&admin::Command::Playlists(definitions),0).unwrap();
            reader.push(&frames);
            assert_eq!(Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap().opcode,build.events.playlists);
            assert!(reader.next_frame().unwrap().is_none());
        }
    }

    #[test]
    fn a_saved_rename_reaches_later_edits_and_the_next_menu_and_practice_world() {
        use crate::wire::FrameReader;
        for build in crate::build::all() {
            let mut old = CustomLoadout::new(&build.custom_loadouts.default);
            old.name = "Old name".to_owned();
            old.loadout.primary.attachments.push(Id::from_guid("6ACD23B05ECD8EBA000331A497962FB7").unwrap());
            let loadouts = HashMap::from([(1, old.clone())]);
            let folder = std::env::temp_dir().join(format!("battlecat-rename-{}-{}", std::process::id(), build.name));
            let log = EventLog::open(&folder).unwrap();
            let mut connection = connection::Connection::new(build, "profile".to_owned(), false, loadouts.clone(), log.clone(), 1);
            let frame = crate::wire::message(build.events.change_loadout_name, &fixture!("custom-loadout-rename-raw"));
            let request = ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame };
            let choice = connection.choice_request(&request).unwrap().unwrap();
            let mut expected = old;
            expected.name = "Test".to_owned();
            let Choice::Loadout(saved) = &choice else { panic!("rename must be saved as a loadout") };
            assert_eq!(saved.1, expected);
            assert_eq!(saved.0.save_mode(), "edit");
            connection.saved(&choice);

            let admission = Admission::new(&[0; 32], &build.app_build_id, "test-auth");
            let world = World { kind: WorldKind::Menu, map: crate::content::get().map("bc_frontend").unwrap() };
            let player = PlayerData { loadouts, ..PlayerData::default() };
            let token = crate::tickets::MatchmakingToken::fixed("rename-test");
            let (ids, _) = world.bootstrap(build, &token, &player, world.player(build), &playlists::defaults(build)).unwrap();
            let mut member = Member::new(build, world, ids, admission, log, 1, practice::Settings::default(), player, playlists::defaults(build));
            let (_, frames) = member.confirm(choice);
            let mut reader = FrameReader::default(); reader.push(&frames);
            let confirmation = std::iter::from_fn(|| reader.next_frame().unwrap())
                .map(|frame| Message::parse(&frame).unwrap()).find(|message| message.opcode == build.events.profile_operation).unwrap();
            assert_eq!(crate::wire::Reader::new(&confirmation.body).int().unwrap(), 6);
            assert_eq!(member.player.loadouts[&1], expected);

            let mut edit = crate::wire::Writer::default();
            edit.int(1); edit.raw_id(Id::NULL); edit.int(1); edit.int(2);
            edit.raw_id(expected.loadout.gadget); edit.raw_id(Id::NULL); edit.boolean(true); edit.int(0);
            loadout::write_entry(&mut edit, &expected, Id::NULL);
            let followup = edit.into_message(build.events.profile_operation);
            let request = ClientEvent { stream_type: 3, message: Message::parse(&followup).unwrap(), frame: followup };
            let Choice::Loadout(next) = connection.choice_request(&request).unwrap().unwrap() else { panic!("loadout") };
            assert_eq!(next.1, expected, "an equipment edit after a rename must keep the saved name");

            for kind in [WorldKind::Menu, WorldKind::Practice] {
                let world = World { kind, map: if kind == WorldKind::Menu { world.map } else { crate::content::get().practice_zone.map } };
                let player = world::LocalPlayer { team: member.team, ..world.player(build) };
                let expected_player = world::LocalPlayer {
                    player_level: member.player.progression.level.max(1),
                    prestige_level: member.player.progression.prestige_level.max(1),
                    ..player
                };
                let (ids, frames) = world.bootstrap(build, &token, &member.player, player, &member.playlists).unwrap();
                let mut reader = FrameReader::default(); reader.push(&frames);
                let info = std::iter::from_fn(|| reader.next_frame().unwrap())
                    .map(|frame| Message::parse(&frame).unwrap()).find(|message| message.opcode == build.events.world_info).unwrap();
                let mut slots = vec![CustomLoadout::new(&build.custom_loadouts.default); build.custom_loadouts.count];
                slots[1] = expected.clone();
                assert_eq!(info, Message::parse(&world_info::event(build, world.map, &expected_player,
                    kind == WorldKind::Menu, &slots, &ids)).unwrap());
            }
        }
    }

    #[test]
    fn menu_and_practice_bootstraps_identify_the_local_player() {
        use crate::wire::{FrameReader, Reader};
        for (build, kind) in crate::build::all().into_iter().flat_map(|build| [(build, WorldKind::Menu), (build, WorldKind::Practice)]) {
            let world = World { kind, map: crate::content::get().practice_zone.map };
            let mut admission = Admission::new(&[0; 32], &build.app_build_id, "test-auth");
            admission.player.name = "PracticePlayer".into();
            let profile = admission.player.profile.clone();
            let folder = std::env::temp_dir().join(format!("battlecat-practice-identity-{}-{}", std::process::id(), build.name));
            let mut member = Member::new(build, world, IdTable::default(), admission, EventLog::open(&folder).unwrap(),
                1, practice::Settings::default(), PlayerData::default(), playlists::defaults(build));
            let mut frames = FrameReader::default(); frames.push(&member.bootstrap().unwrap());
            let info = std::iter::from_fn(|| frames.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap())
                .find(|message| message.opcode == build.events.world_info).unwrap();
            let mut r = Reader::new(&info.body);
            for _ in 0..5 + 2 * build.world_info.int_array_len { r.varint().unwrap(); }
            r.byte().unwrap();
            for _ in 0..8 { r.varint().unwrap(); }
            r.bytes(16).unwrap();
            assert_eq!(r.uint().unwrap(), member.ids.index(match_roster::LITERAL_NAME).unwrap());
            assert_eq!(r.string(255).unwrap(), "PracticePlayer");
            r.int().unwrap(); r.uint().unwrap(); r.string(255).unwrap(); r.int().unwrap();
            assert_eq!(r.string(16).unwrap(), "soldier");
            for _ in 0..4 { r.varint().unwrap(); }
            if build.world_info.byte_1440 { r.byte().unwrap(); }
            assert_eq!(r.bytes(16).unwrap(), remote_player::profile_key(&profile).unwrap());
            assert_eq!(r.byte().unwrap(), 2, "the profile cache needs a Uplay identity");
            assert_eq!(r.string(36).unwrap(), profile);
        }
    }

    #[test]
    fn the_prestige_state_reaches_the_client_before_the_owned_items() {
        use crate::wire::FrameReader;
        for (build, kind) in crate::build::all().iter().flat_map(|build| [(build, WorldKind::Menu), (build, WorldKind::Practice)]) {
            let Some(sync) = build.events.prestige_sync else { continue; };
            let map = if kind == WorldKind::Menu { Id::NULL } else { crate::content::get().practice_zone.map };
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, world::LOCAL_PLAYER]);
            let folder = std::env::temp_dir().join(format!("battlecat-prestige-order-{}-{}", std::process::id(), build.name));
            let owned = Id::from_guid("EC7D1F47612FE3410002CDD8A76C1205").unwrap();
            let mut player = PlayerData { owned: vec![owned], ..PlayerData::default() };
            player.progression.prestige.is_prestiging = true;
            player.progression.prestige_level = 2;
            let mut game = Member::new(build, World { kind, map }, ids, Admission::new(&[0; 32], &build.app_build_id, "test-auth"),
                EventLog::open(&folder).unwrap(), 1, practice::Settings::default(), player, playlists::defaults(build));
            let (_, frames) = game.on_player_ready(0).unwrap();
            let mut reader = FrameReader::default();
            reader.push(&frames);
            let opcodes: Vec<u16> = std::iter::from_fn(|| reader.next_frame().unwrap())
                .map(|frame| Message::parse(&frame).unwrap().opcode).collect();
            let at = |opcode| opcodes.iter().position(|&sent| sent == opcode).unwrap();
            assert!(at(sync) < at(build.events.owned_store_items));
            assert_eq!(opcodes.iter().filter(|&&sent| sent == sync).count(), 1, "the state is sent once");
        }
    }

    #[test]
    fn ownership_reaches_the_client_before_practice_opens_faction_selection() {
        use crate::wire::FrameReader;
        for build in crate::build::all() {
            let admission = Admission::new(&[0; 32], &build.app_build_id, "test-auth");
            let world = World { kind: WorldKind::Practice, map: crate::content::get().practice_zone.map };
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, world::LOCAL_PLAYER]);
            let folder = std::env::temp_dir().join(format!("battlecat-ownership-order-{}-{}", std::process::id(), build.name));
            let log = EventLog::open(&folder).unwrap();
            let owned = Id::from_guid("EC7D1F47612FE3410002CDD8A76C1205").unwrap();
            let player = PlayerData { owned: vec![owned], ..PlayerData::default() };
            let mut game = Member::new(build, world, ids, admission, log, 1, practice::Settings::default(), player, playlists::defaults(build));
            let (_, frames) = game.on_player_ready(0).unwrap();
            let mut reader = FrameReader::default();
            reader.push(&frames);
            let messages: Vec<Message> = std::iter::from_fn(|| reader.next_frame().unwrap())
                .map(|frame| Message::parse(&frame).unwrap()).collect();
            let at = |opcode| messages.iter().position(|message| message.opcode == opcode).unwrap();
            assert!(at(build.events.owned_store_items) < at(build.events.enter_world));
            assert!(at(build.events.owned_store_items) < at(build.events.game_mode_state));
            assert!(game.on_player_ready(1).is_none(), "a repeated ready event must not reopen selection");
        }
    }

    #[test]
    fn a_client_respawn_completes_at_the_server_spawn_instead_of_the_death_position() {
        use crate::wire::{FrameReader, Writer};
        for build in crate::build::all() {
            let admission = Admission::new(&[0; 32], &build.app_build_id, "test-auth");
            let zone = &crate::content::get().practice_zone;
            let world = World { kind: WorldKind::Practice, map: zone.map };
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, world::LOCAL_PLAYER]);
            ids.add(&crate::game::match_info::practice_ids());
            let folder = std::env::temp_dir().join(format!("battlecat-respawn-test-{}-{}", std::process::id(), build.name));
            let log = EventLog::open(&folder).unwrap();
            let mut game = Member::new(build, world, ids, admission, log, 1, practice::Settings::default(), PlayerData::default(), playlists::defaults(build));
            game.on_player_ready(0).unwrap();
            game.gameplay.as_mut().unwrap().on_loadout(build, loadout::LoadoutId::Custom(0), &mut game.ids).unwrap().unwrap();
            let requested = ExitAfterlife { position: [1.0, 2.0, 3.0], angle: 1.25, kind: 0,
                ..ExitAfterlife::spawn(world::LOCAL_PLAYER, zone.spawn) };
            let mut raw = Writer::default();
            raw.id(requested.agent);
            for coordinate in requested.position { raw.float(coordinate); }
            raw.float(requested.angle); raw.int(requested.health); raw.int(requested.kind); raw.id(requested.other);
            raw.u64(requested.first); raw.u64(requested.second);
            let body = raw.into_bytes();
            let frame = crate::wire::message(build.events.exit_afterlife, &body);
            let event = ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame };
            let (_, frames) = game.handle(&event, 1000).expect("respawn response");
            let mut reader = FrameReader::default(); reader.push(&frames);
            let messages: Vec<Message> = std::iter::from_fn(|| reader.next_frame().unwrap())
                .map(|frame| Message::parse(&frame).unwrap()).collect();
            let response = messages.last().unwrap();
            assert_eq!(response.opcode, build.events.exit_afterlife);
            let expected = ExitAfterlife::spawn(world::LOCAL_PLAYER, zone.spawn);
            assert_eq!(response.body, Message::parse(&expected.message(build, &game.ids)).unwrap().body);
            assert_ne!(expected.position, requested.position);
            assert_eq!(expected.kind, 0, "the local player needs the positional spawn variant");
            assert_eq!(expected.health, 0, "health is restored in the preceding snapshot");
            let input = match build.codec {
                crate::build::Codec::Season2 => vec![0, 1, 0, 2, 0, 0, 0, 0],
                crate::build::Codec::Season3 => vec![0, 1, 0, 3, 0, 0, 0],
            };
            let frame = crate::wire::message(build.events.input_batch, &input);
            let event = ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame };
            let (_, frames) = game.handle(&event, 1001).expect("spawn movement correction");
            let mut reader = FrameReader::default(); reader.push(&frames);
            let ack = std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap())
                .find(|message| message.opcode == build.events.input_ack).unwrap();
            assert_eq!(ack, Message::parse(&input::ack(build, world::LOCAL_PLAYER,
                input::Checkpoint { sequence: 1, clock: 0 }, 0, Some(zone.spawn), &game.ids)).unwrap(),
                "the movement correction must also use the server spawn, not the death position");
        }
    }

    #[test]
    fn saved_cosmetics_replace_the_builds_defaults() {
        for build in crate::build::all() {
            assert_eq!(equipped_cosmetics(build, &[]).len(), Slot::ALL.len(), "{} has a default for every slot", build.name);
        }
        let defaults = &season3().default_cosmetics;
        assert_eq!(equipped_cosmetics(season3(), &[]), Slot::ALL.map(|slot| (slot, defaults[&slot])));
        let echelon = Id::from_guid("1C860E0F62D8894E000302642074F906").unwrap();
        assert_eq!(equipped_cosmetics(season3(), &[(Slot::PlayerCard, echelon)]),
            [(Slot::Pose, defaults[&Slot::Pose]), (Slot::PlayerCard, echelon), (Slot::EmojiPack, defaults[&Slot::EmojiPack])]);
    }
}
