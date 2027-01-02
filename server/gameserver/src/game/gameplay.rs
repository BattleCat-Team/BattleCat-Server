//! Shared player execution, with Practice range behavior kept optional.

use std::collections::HashMap;
use std::time::Duration;

use crate::build::Build;
use crate::wire::{Id, IdTable};

use crate::content;

use super::abilities::Refill;
use super::actions::{BasicAction, Echo};
use super::events::{self, ExitAfterlife};
use super::input;
use super::plausibility::Movement;
use super::loadout::LoadoutId;
use super::match_info::{self, GameModeState};
use super::player::{INITIAL_HEALTH, Phase, Player};
use super::skills;
use super::world::LOCAL_PLAYER;
use super::{navmesh, practice_stations, score_feedback, world_layers};
use super::practice::{Settings, LoadoutChange};
use super::match_world::Plan;

/// Persistent world script, outside the inventory's item-instance range (0x100 and up).
const REFILL_INSTANCE: Id = Id { low: 2, ..LOCAL_PLAYER };
/// A placed ability is ready again when the original Practice graph resets its native cooldown
/// (docs/abilities.md); the HUD shows it ready from then on.
const ABILITY_REFILL_MS: u64 = 225;
/// The ultimate is ready again before the client's native short recharge allows another use.
const ULTIMATE_REFILL_MS: u64 = 1000;
const GADGET_REFILL_MS: u64 = 5000;

/// One player, with optional range stations and a frozen match plan.
#[derive(Debug, Clone, PartialEq)]
pub struct Gameplay {
    session: Duration,
    loadout_change: LoadoutChange,
    stations: Option<practice_stations::Stations>,
    pub(super) plan: Option<Plan>,
    pub(super) spawn: content::Spawn,
    /// A match respawn point the world chose for the next respawn request.
    pub(super) respawn_at: Option<content::Spawn>,
    /// The `respawn-chosen` entry of a late joiner's placement, until they are placed.
    pub(super) placement: Option<(std::time::Instant, serde_json::Value)>,
    /// The server clock when the world first saw this player dead; None while alive.
    pub(super) died_at: Option<u64>,
    /// The dead match player asked to respawn before the respawn delay ended.
    pub(super) respawn_requested: bool,
    pub(super) proximity_healing: Option<super::talents::ProximityHealing>,
    pub(super) area_healing: Vec<super::talents::AreaHealing>,
    /// Non-renewing areas already applied to this player, by owner connection and graph instance.
    pub(super) applied_healing_areas: Vec<(usize, Id)>,
    pub(super) disruption: Option<super::talents::Disruption>,
    /// Every view direction since the last tick, while the match is recorded.
    pub(super) looks: Option<Vec<super::recording::Look>>,
    pub(super) flash_looks: Vec<super::talents::FlashLook>,
    pub(super) blind: Option<super::talents::Blind>,
    pub(super) flash_hits: Vec<usize>,
    /// The smoke status: its rule instance, its action and when it runs out unless renewed.
    pub(super) smoked: Option<(Id, Id, u64)>,
    pub(super) burning: Option<super::skills::fire::Burning>,
    /// Hot Shot's status while this player is the Hot Shot.
    pub(super) hot_shot: Option<super::skills::UserStatus>,
    pub(super) power_ups: Vec<(crate::build::PowerUpKind, super::skills::UserStatus)>,
    pub(super) fire_patches: Vec<super::skills::fire::FirePatch>,
    /// Sweeps that already reached this player, by owner connection and graph instance.
    pub(super) swept_by: Vec<(usize, Id)>,
    pub(super) devices_swept_by: Vec<(Id, (usize, Id))>,
    /// Sweeps that already hit this player's field object (Drone Swarm's spike), by field instance.
    pub(super) field_objects_swept_by: Vec<(Id, (usize, Id))>,
    pub(super) combat_statuses: Vec<super::skills::UserStatus>,
    /// When a map's damage volume may hurt this player next.
    pub(super) volume_damage_at: u64,
    shot_budget: super::plausibility::ShotBudget,
    movement_budget: super::plausibility::MovementBudget,
    pub(super) conduct: super::conduct::Conduct,
    /// First recording position at which anti-cheat evidence became a visible flag.
    pub(super) flagged_at: Option<u32>,
    /// Shots before this server clock deal no damage, after implausible movement.
    suspect_until: u64,
    /// Counts for the session log and the panel: shots beyond the weapon's cadence, implausible moves and the
    /// player hits the server refused, by reason.
    pub(super) rejected_shots: u64,
    /// Weapon actions whose ammunition the server could not accept, for the session log.
    pub(super) refused_ammo: Vec<RefusedAmmo>,
    /// When the server last corrected the client's ammunition after such an action.
    ammo_corrected_at: Option<u64>,
    pub(super) implausible_moves: u64,
    pub(super) rejected_hits: std::collections::BTreeMap<&'static str, u64>,
    pub(super) selection_open: bool,
    /// The round's preparation runs: nobody can fight yet, so a kit change still counts for this round.
    pub(super) preparing: bool,
    pub(super) match_started: bool,
    initial_spawn: InitialSpawn,
    /// When the client was asked to place the player for their first spawn.
    placing_since: Option<std::time::Instant>,
    /// Where the client last loaded the map around, until its first spawn completes.
    load_center: [f32; 3],
    pub player: Player,
    shots: Vec<AcceptedShot>,
    /// Hijack validation requests the world has yet to answer, with the granted Hijack.
    hijacks: Vec<(super::skills::Targets, content::Hijack)>,
    teleports: Vec<(super::skills::Targets, content::Teleport)>,
    /// The life (incarnation) whose weapon this match player dropped, and a drop the world has yet to place.
    dropped_in: Option<u64>,
    weapon_drop: Option<super::weapon_drops::Thrown>,
    /// Accepted Ultra008 teleports whose damage waits for the client's dash to arrive.
    pub(super) teleport_strikes: Vec<TeleportStrike>,
    /// Kills of range targets and players share the local Kill popup.
    pub(super) popup: score_feedback::Popup,
    pub(super) assist_popup: score_feedback::Popup,
    pub(super) heal_popup: score_feedback::Popup,
    pub(super) blocking_popup: score_feedback::Popup,
    /// Devices this player destroyed; a different device type replaces the popup.
    pub(super) destroyed_popup: score_feedback::Popup,
    /// One popup per objective score event type.
    pub(super) objective_popups: Vec<score_feedback::Popup>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InitialSpawn {
    WaitingForRound,
    WaitingForCharacter,
    Placing,
    Placed,
    Requested,
    Completed,
}

/// When an input batch acted, and where.
#[derive(Clone, Copy)]
struct Moment {
    server_clock: u64,
    /// The input clock, as the server follows it and as the batch reports it.
    clock: u64,
    raw_clock: i64,
    /// How long the batch was held up behind newer movement.
    held: u64,
    acted_at: [f32; 3],
}

/// A weapon action's own ammunition report and the server's count it did not fit.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RefusedAmmo {
    pub weapon: Id,
    pub reported: Vec<super::actions::AmmoOperation>,
    pub server: content::Ammo,
}

/// At most one ammunition correction per this time: the client's next actions were sent before it arrives.
const AMMO_CORRECTION_MS: u64 = 500;
/// How far a placed player walks before the client loads the map around them again, in metres.
const LOAD_CENTER_STEP: f32 = 25.0;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct AcceptedShot {
    pub action: super::actions::WeaponAction,
    pub rounds: i32,
    pub bonus: crate::build::CombatBonus,
    /// For a round that arrived after its shooter's death: when it would have arrived without a delay
    /// spike, in milliseconds after the death. `plausibility::late_round_hits` decides whom it still hits.
    pub late: Option<i64>,
    /// How long the round was held up behind newer movement, in milliseconds.
    pub held: u64,
}

impl Default for Gameplay {
    fn default() -> Self {
        Self::practice(Settings::default(), HashMap::new())
    }
}

impl Gameplay {
    pub fn practice(settings: Settings, outfits: HashMap<Id, Id>) -> Self {
        let refill = Refill { ability_ms: ABILITY_REFILL_MS, ultimate_ms: ULTIMATE_REFILL_MS,
            gadget_ms: GADGET_REFILL_MS };
        Self { session: settings.session, loadout_change: settings.loadout_change, stations: Some(practice_stations::Stations::default()), plan: None,
            spawn: content::get().practice_zone.spawn, respawn_at: None, placement: None, died_at: None, respawn_requested: false, looks: None, proximity_healing: None, area_healing: Vec::new(), applied_healing_areas: Vec::new(), disruption: None, flash_looks: Vec::new(), blind: None, flash_hits: Vec::new(), smoked: None, burning: None, hot_shot: None, power_ups: Vec::new(), fire_patches: Vec::new(), swept_by: Vec::new(), devices_swept_by: Vec::new(), field_objects_swept_by: Vec::new(), combat_statuses: Vec::new(), volume_damage_at: 0, shot_budget: Default::default(), movement_budget: Default::default(),
            conduct: Default::default(), flagged_at: None, suspect_until: 0, rejected_shots: 0, refused_ammo: Vec::new(), ammo_corrected_at: None, implausible_moves: 0, rejected_hits: Default::default(), selection_open: false, preparing: false, match_started: true,
            initial_spawn: InitialSpawn::Completed, placing_since: None, load_center: [0.0; 3],
            player: Player::new(Some(refill), outfits), shots: Vec::new(), hijacks: Vec::new(), teleports: Vec::new(), dropped_in: None, weapon_drop: None, teleport_strikes: Vec::new(), popup: score_feedback::Popup::default(),
            assist_popup: score_feedback::Popup::new(score_feedback::Kind::DamageAssist),
            heal_popup: score_feedback::Popup::new(score_feedback::Kind::Heal), blocking_popup: score_feedback::Popup::new(score_feedback::Kind::Blocking),
            destroyed_popup: score_feedback::Popup::default(), objective_popups: Vec::new() }
    }

    pub fn for_match(plan: Plan, outfits: HashMap<Id, Id>) -> Self {
        let mut player = Player::new(None, outfits);
        player.position = plan.spawn;
        player.origin = plan.spawn.position;
        player.abilities.charge_rules = plan.rules.ultimate_charge;
        Self { session: Duration::ZERO, loadout_change: LoadoutChange::Respawn,
            stations: None, plan: Some(plan), spawn: plan.spawn, respawn_at: None, placement: None, died_at: None, respawn_requested: false, looks: None, proximity_healing: None, area_healing: Vec::new(), applied_healing_areas: Vec::new(), disruption: None, flash_looks: Vec::new(), blind: None, flash_hits: Vec::new(), smoked: None, burning: None, hot_shot: None, power_ups: Vec::new(), fire_patches: Vec::new(), swept_by: Vec::new(), devices_swept_by: Vec::new(), field_objects_swept_by: Vec::new(), combat_statuses: Vec::new(), volume_damage_at: 0, shot_budget: Default::default(), movement_budget: Default::default(),
            conduct: Default::default(), flagged_at: None, suspect_until: 0, rejected_shots: 0, refused_ammo: Vec::new(), ammo_corrected_at: None, implausible_moves: 0, rejected_hits: Default::default(), selection_open: true, preparing: false, match_started: false,
            initial_spawn: InitialSpawn::WaitingForCharacter, placing_since: None, load_center: [0.0; 3], player, shots: Vec::new(), hijacks: Vec::new(), teleports: Vec::new(), dropped_in: None, weapon_drop: None, teleport_strikes: Vec::new(), popup: score_feedback::Popup::default(),
            assist_popup: score_feedback::Popup::new(score_feedback::Kind::DamageAssist),
            heal_popup: score_feedback::Popup::new(score_feedback::Kind::Heal), blocking_popup: score_feedback::Popup::new(score_feedback::Kind::Blocking),
            destroyed_popup: score_feedback::Popup::default(), objective_popups: Vec::new() }
    }

    pub(super) fn take_shots(&mut self) -> Vec<AcceptedShot> { std::mem::take(&mut self.shots) }
    pub(super) fn take_weapon_drop(&mut self) -> Option<super::weapon_drops::Thrown> { self.weapon_drop.take() }

    /// Queues Hijack's candidates for the world, which knows the other players' devices.
    pub fn on_hijack_targets(&mut self, build: &Build, body: &[u8], now: u64) -> anyhow::Result<()> {
        let targets = super::skills::Targets::parse(body, LOCAL_PLAYER)?;
        if let Some(teleport) = self.player.abilities.teleport(now).filter(|teleport| teleport.validate_node == targets.node) {
            anyhow::ensure!(self.teleports.len() < 4, "too many unanswered teleport requests");
            self.teleports.push((targets, teleport));
            return Ok(());
        }
        let Some((_, content::Mechanic::Hijack(hijack))) = super::abilities::granted_item(build, &self.player.inventory)
            else { anyhow::bail!("no Hijack is granted") };
        anyhow::ensure!(targets.node == hijack.validate_node, "validation comes from a different node");
        anyhow::ensure!(self.hijacks.len() < 4, "too many unanswered validation requests");
        self.hijacks.push((targets, hijack));
        Ok(())
    }

    /// S2's Hijack graph reports its candidates itself; the world takes the valid ones as S3's answer does.
    /// A flashbang look-at script's camera report: blinds the thrower or a hostile victim for the duration its graph computes.
    /// Returns None when the outputs belong to no waiting look-at script.
    pub fn on_flash_camera(&mut self, build: &Build, outputs: &super::skills::NodeOutputs, ids: &mut IdTable, now: u64) -> Option<Vec<u8>> {
        self.flash_looks.retain(|look| now < look.until);
        let index = self.flash_looks.iter().position(|look| look.instance == outputs.instance && look.flash.camera_node == outputs.node)?;
        let look = self.flash_looks.swap_remove(index);
        let [camera, view] = outputs.vectors::<2>()?;
        let player = &mut self.player;
        if !look.blinds || !player.alive() { return Some(Vec::new()); }
        let distance = super::skills::ballistic::distance(look.position, player.position.position);
        let Some(duration) = look.flash.blind_ms(look.position, distance, camera, view) else { return Some(Vec::new()) };
        let until = now + duration;
        if let Some(thrower) = look.thrower {
            self.flash_hits.push(thrower);
        }
        Some(match self.blind.as_mut() {
            Some(blind) => {
                blind.until = blind.until.max(until);
                super::events::talent_rule(build, LOCAL_PLAYER, blind.instance, look.flash.status_action,
                    super::events::TalentRuleState::Refresh { remaining_ms: blind.until - now }, ids)
            }
            None => {
                let instance = player.inventory.instance();
                let mut frames = super::events::announce(build, ids, &[look.flash.status_action, instance]);
                frames.extend(super::events::talent_rule(build, LOCAL_PLAYER, instance, look.flash.status_action,
                    super::events::TalentRuleState::Activate { remaining_ms: duration }, ids));
                self.blind = Some(super::talents::Blind { flash: look.flash, instance, graph: None, until });
                frames
            }
        })
    }

    /// Computes blind duration directly for a bot from its position and heading (bots have no client camera report).
    pub fn blind_bot(&mut self, build: &Build, ids: &mut IdTable, flash: content::Flash, source_pos: [f32; 3], camera: [f32; 3], view: [f32; 3], now: u64) -> bool {
        if !self.player.alive() { return false; }
        let dist = super::skills::ballistic::distance(source_pos, self.player.position.position);
        let Some(duration) = flash.blind_ms(source_pos, dist, camera, view) else { return false };
        let until = now + duration;
        match self.blind.as_mut() {
            Some(blind) => blind.until = blind.until.max(until),
            None => {
                let instance = self.player.inventory.instance();
                let _ = super::events::announce(build, ids, &[flash.status_action, instance]);
                self.blind = Some(super::talents::Blind { flash, instance, graph: None, until });
            }
        }
        true
    }

    pub fn is_blinded(&self, now: u64) -> bool {
        self.blind.is_some_and(|blind| now < blind.until)
    }

    pub fn on_hijack_outputs(&mut self, build: &Build, outputs: &super::skills::NodeOutputs) -> anyhow::Result<()> {
        let targets = super::skills::Targets::reported(outputs, LOCAL_PLAYER)?;
        let Some((_, content::Mechanic::Hijack(hijack))) = super::abilities::granted_item(build, &self.player.inventory)
            else { anyhow::bail!("no Hijack is granted") };
        anyhow::ensure!(self.hijacks.len() < 4, "too many unhandled Hijack reports");
        self.hijacks.push((targets, hijack));
        Ok(())
    }

    pub(super) fn take_teleports(&mut self) -> Vec<(super::skills::Targets, content::Teleport)> { std::mem::take(&mut self.teleports) }

    /// The server approved a teleport of `metres`: the movement check lets the dash's reports through.
    pub(super) fn grant_teleport(&mut self, metres: f32) {
        self.movement_budget.grant(metres);
        self.conduct.excused();
    }

    /// Moves the player to `spawn` through the next input acknowledgement's correction, which the client takes as
    /// its new transform (Ultra008's teleport: S3's client dash ends at once, see docs/abilities.md).
    pub(super) fn teleport_to(&mut self, spawn: content::Spawn) {
        self.player.position_correction = Some(spawn);
        self.player.position = spawn;
        self.player.trail.clear();
    }

    pub(super) fn take_hijacks(&mut self) -> Vec<(super::skills::Targets, content::Hijack)> { std::mem::take(&mut self.hijacks) }

    /// PlayerReady confirms the local agent exists: initialize it, then enable the world.
    /// Vitals precede everything else, even when the first input batch is unsupported.
    pub fn on_player_ready(&mut self, build: &Build, ids: &IdTable, server_clock: u64) -> Option<Vec<u8>> {
        let player = &mut self.player;
        if player.phase != Phase::AwaitingPlayer {
            return None;
        }
        player.health = INITIAL_HEALTH as f32;
        let mut reply = player.health_snapshot(build, ids, server_clock);
        reply.extend(events::stamina_snapshot(build, LOCAL_PLAYER, build.practice.initial_stamina, ids));
        if let Some(plan) = self.plan {
            reply.extend(plan.info(build, ids));
            reply.extend(match_info::durations(build, plan.rules));
            reply.extend(match_info::initial_scores(build));
            reply.extend(world_layers::activate(build, &plan.loading.stream_tags));
            reply.extend(navmesh::sync(build, &plan.loading.navmesh_states));
        } else {
            player.origin = super::input::practice_origin(build.codec);
            reply.extend(world_layers::practice(build, ids));
            reply.extend(navmesh::practice(build));
        }
        reply.extend(events::enter_world(build));
        // The client loads the map around its spawn while the player chooses a kit. Without this it starts once they
        // confirm, and a late joiner then stands in the running match without a weapon until it is done.
        if self.plan.is_some() { reply.extend(events::prestream_spawn(build, 0, self.spawn.position)); }
        // The match instance supplies its current phase, including for late arrivals.
        if self.plan.is_none() {
            reply.extend(match_info::game_mode_state(build, GameModeState::FactionAndLoadoutSelection, Duration::ZERO, Duration::ZERO));
        }
        player.phase = Phase::SelectingLoadout;
        Some(reply)
    }

    /// Grant the first loadout before spawning. Practice starts here; a match also waits for
    /// its character. Later selections replace the initial grant.
    /// How long a Practice session lasts once it began.
    pub fn session(&self) -> Duration {
        self.session
    }

    /// Whether a loadout or faction chosen during play waits for the next respawn.
    pub fn equipment_needs_respawn(&self) -> bool {
        self.loadout_change == LoadoutChange::Respawn
    }

    /// Whether the player gets a kit they choose now at once, instead of with their next respawn.
    fn changes_kit_at_once(&self) -> bool {
        self.selection_open || self.preparing || self.initial_spawn != InitialSpawn::Completed || self.loadout_change == LoadoutChange::Immediate
    }

    pub fn on_loadout(&mut self, build: &Build, loadout: LoadoutId, ids: &mut IdTable) -> anyhow::Result<Option<Vec<u8>>> {
        if self.player.phase == Phase::AwaitingPlayer {
            return Ok(None);
        }
        if self.plan.is_some() && !self.selection_open && !self.preparing && self.initial_spawn == InitialSpawn::Completed
            && self.player.phase == Phase::Playing {
            self.player.select_on_respawn(build, loadout)?;
            return Ok(None);
        }
        let Some(granted) = self.player.select(build, loadout, ids)? else { return Ok(None) };
        if self.player.phase == Phase::Playing || self.waiting_for_round() {
            return Ok(Some(granted));
        }
        self.player.phase = Phase::Playing;
        let mut reply = Vec::new();
        if self.plan.is_none() {
            reply.extend(match_info::practice(build, ids));
            reply.extend(match_info::game_mode_state(build, GameModeState::InGame, self.session, Duration::ZERO));
        }
        // The loadout's weapons enter the inventory before the spawn, with their initial ammo.
        reply.extend(granted);
        if self.plan.is_none() { reply.extend(ExitAfterlife::spawn(LOCAL_PLAYER, self.spawn).message(build, ids)); }
        if let Some(stations) = &mut self.stations {
            reply.extend(stations.initialize(build, ids, self.spawn.position));
            let script = content::get().practice_zone.refill_script;
            reply.extend(events::announce(build, ids, &[script, REFILL_INSTANCE]));
            reply.extend(skills::start(build, LOCAL_PLAYER, script, REFILL_INSTANCE, ids));
        }
        Ok(Some(reply))
    }

    /// Turns on the unreleased Rabbid hunt and zombie horde in this Practice session.
    pub fn enable_horde(&mut self, props: &'static crate::build::PracticeHorde, skip_buttons: bool) {
        if let Some(stations) = &mut self.stations { stations.horde = Some(super::practice_horde::Horde::new(props, skip_buttons)); }
    }

    /// Pre-match placement (reason 1) completes on TeleportFinished during selection; the PvP
    /// transition (reason 3) completes on InitialSpawnState::Completed once the match is running.
    pub fn on_teleport_finished(&mut self) {
        if self.initial_spawn == InitialSpawn::Placing {
            self.initial_spawn = InitialSpawn::Placed;
        }
    }

    /// How long the client took to spawn the player after they confirmed their kit; reads once.
    pub(super) fn take_spawn_wait(&mut self) -> Option<Duration> { self.placing_since.take().map(|since| since.elapsed()) }

    /// Records the finished initial spawn and ends the client's loading mode so mesh streaming resumes.
    pub fn on_spawn_completed(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        if !matches!(self.initial_spawn, InitialSpawn::Placing | InitialSpawn::Placed | InitialSpawn::Requested) { return Vec::new(); }
        self.initial_spawn = InitialSpawn::Completed;
        events::finish_spawn_loading(build, LOCAL_PLAYER, ids)
    }

    /// A loadout changed during play is granted at once or waits for the next respawn,
    /// depending on the host setting.
    pub fn on_respawn_loadout(&mut self, build: &Build, loadout: LoadoutId, ids: &mut IdTable, server_clock: u64)
        -> anyhow::Result<Option<Vec<u8>>> {
        // Once the match runs, the client names even a first loadout as one for the next respawn.
        if self.plan.is_some() && self.player.phase == Phase::SelectingLoadout {
            return self.on_loadout(build, loadout, ids);
        }
        if self.player.phase != Phase::Playing {
            return Ok(None);
        }
        self.player.select_on_respawn(build, loadout)?;
        if self.changes_kit_at_once() {
            Ok(Some(self.player.on_respawn(build, ids, server_clock)?).filter(|reply| !reply.is_empty()))
        } else {
            Ok(None)
        }
    }

    #[cfg(test)]
    pub(super) fn complete_initial_spawn(&mut self) { self.initial_spawn = InitialSpawn::Completed; }

    /// Whether the player's first spawn completed; Practice starts spawned.
    pub fn spawned(&self) -> bool {
        self.initial_spawn == InitialSpawn::Completed
    }

    pub(super) fn waiting_for_round(&self) -> bool {
        self.initial_spawn == InitialSpawn::WaitingForRound
    }

    /// Whether the player's first placement waits for their character.
    pub(super) fn awaits_placement(&self) -> bool {
        self.initial_spawn == InitialSpawn::WaitingForCharacter
    }

    /// Assigns the authored sector for a one-life round and releases queued kit selections.
    pub(super) fn elimination_spawn(&mut self, spawn: content::Spawn, wait: bool) {
        self.spawn = spawn;
        if wait { self.hold_spawn(); } else if !self.spawned() { self.release_spawn(); }
    }

    /// Keeps the player out of the world while their kit choices are stored.
    pub(super) fn hold_spawn(&mut self) {
        self.initial_spawn = InitialSpawn::WaitingForRound;
    }

    /// Lets a held player spawn with the kit they chose.
    pub(super) fn release_spawn(&mut self) {
        self.initial_spawn = InitialSpawn::WaitingForCharacter;
        if self.player.loadout.is_some() { self.player.phase = Phase::Playing; }
    }

    /// Whether the player stands at their match spawn, from the pre-match placement on.
    pub fn placed(&self) -> bool {
        matches!(self.initial_spawn, InitialSpawn::Placing | InitialSpawn::Placed | InitialSpawn::Requested | InitialSpawn::Completed)
    }

    /// Whether the client has finished the pre-match placement (`TeleportFinished`) or a later spawn.
    pub fn placement_finished(&self) -> bool {
        matches!(self.initial_spawn, InitialSpawn::Placed | InitialSpawn::Requested | InitialSpawn::Completed)
    }

    /// Whether the player died after their first spawn completed; before it, health is still zero.
    pub fn dead(&self) -> bool {
        self.initial_spawn == InitialSpawn::Completed && !self.player.alive()
    }

    /// Respawns at the position the world chose, or at the player's own spawn.
    pub fn respawn_chosen(&mut self, build: &Build, ids: &mut IdTable, server_clock: u64) -> anyhow::Result<Vec<u8>> {
        let spawn = self.respawn_at.take().unwrap_or(self.spawn);
        self.respawn(build, spawn, ids, server_clock)
    }

    /// Respawns the player at `spawn`; the range follows the new position.
    pub fn respawn(&mut self, build: &Build, spawn: content::Spawn, ids: &mut IdTable, server_clock: u64)
        -> anyhow::Result<Vec<u8>> {
        let mut frames = self.player.respawn(build, spawn, ids, server_clock)?;
        self.initial_spawn = InitialSpawn::Completed;
        // Rebase the client's movement origin in the same packet as ExitAfterlife so a deferred
        // InputAck correction (apply_correction + replace_history) cannot arrive mid-jump/slide
        // on the player's first movement input after respawn.
        if let Some(checkpoint) = self.player.input
            && let Some(correction) = self.player.position_correction.take()
        {
            self.player.origin = correction.position;
            self.movement_budget.place();
            self.conduct.excused();
            let clock = self.player.clock.now(server_clock);
            frames.extend(input::ack(build, LOCAL_PLAYER, checkpoint, clock, Some(correction), ids));
        }
        // Every local death (`KillSync` -> `RClient_Agent::OnKillerChanged` `1184250`) calls `18ab1c0`
        // (focus slot 2) and turns global loading mode on without clearing the streaming gate (`+0xC48`).
        // `ExitAfterlife` does not clear it either, so clear the gate here once `InitialSpawnState == 2`.
        if self.plan.is_some() {
            frames.extend(events::finish_spawn_loading(build, LOCAL_PLAYER, ids));
        }
        if let Some(stations) = &mut self.stations { frames.extend(stations.position(build, ids, spawn.position)); }
        Ok(frames)
    }

    /// Advances time-driven state: target recovery and ability timers.
    pub fn tick(&mut self, build: &Build, ids: &mut IdTable, server_clock: u64) -> Vec<u8> {
        let player = &mut self.player;
        if player.phase != Phase::Playing {
            return Vec::new();
        }
        let clock = player.clock.now(server_clock);
        let mut frames = self.popup.tick(build, server_clock, ids);
        frames.extend(self.assist_popup.tick(build, server_clock, ids));
        frames.extend(self.heal_popup.tick(build, server_clock, ids));
        frames.extend(self.blocking_popup.tick(build, server_clock, ids));
        frames.extend(self.destroyed_popup.tick(build, server_clock, ids));
        for popup in &mut self.objective_popups { frames.extend(popup.tick(build, server_clock, ids)); }
        if !player.alive() && player.abilities.equipped.is_some_and(|skill| skill.flame().is_some()) {
            frames.extend(player.abilities.finish_ultimate(build, ids, server_clock, true, &mut player.inventory));
        }
        frames.extend(self.stations.as_mut().map_or_else(Vec::new, |stations|
            stations.targets.tick(build, ids, server_clock, player.snapshot_clock(build, server_clock))));
        let horde = self.stations.as_mut().and_then(|stations| stations.horde.as_mut());
        let horde_running = horde.as_ref().is_some_and(|horde| horde.running());
        if let Some(horde) = horde {
            let tick = horde.tick(build, ids, super::navigation::for_practice(build), server_clock, player.snapshot_clock(build, server_clock),
                player.position.position, player.alive());
            frames.extend(tick.frames);
            let maximum = player.maximum_health(build);
            if !player.alive() {
                // A player killed by something else respawns through the client's own request; healing them here
                // would leave the client dead with a living server player.
                if horde_running { frames.extend(horde.stop(build, ids)); }
            } else if tick.bites.len() as f32 * super::practice_horde::MELEE_DAMAGE >= player.health {
                // The original's death listener ends the horde ("GAME OVER"). Practice has no death flow to return
                // from, so the player recovers instead of dying.
                frames.extend(horde.stop(build, ids));
                player.heal(build, maximum);
                frames.extend(player.health_snapshot(build, ids, server_clock));
            } else {
                let healed = tick.new_wave && player.heal(build, maximum * super::practice_horde::NEW_WAVE_HEAL);
                let mut hits = Vec::new();
                for bite in &tick.bites {
                    let (damage, health_lost) = player.take_damage(build, super::practice_horde::MELEE_DAMAGE, server_clock);
                    // The client's damage feedback shows the hit and its direction, as for a player's melee.
                    hits.extend(super::damage_feedback::Hit { source: bite.zombie, target: LOCAL_PLAYER, weapon: Id::NULL,
                        origin: bite.from, position: player.position.position, part: content::TargetPart::Body, damage, health_lost,
                        killed: false }.message(build, ids));
                }
                if healed || !hits.is_empty() { frames.extend(player.health_snapshot(build, ids, server_clock)); }
                frames.extend(hits);
            }
        }
        player.abilities.track_pending_field_position(player.position.position);
        frames.extend(player.abilities.tick(build, &mut player.inventory, ids, server_clock, clock));
        let regenerates = !horde_running && self.combat_statuses.is_empty() && !self.burning.is_some_and(|burn| burn.incendiary);
        let health_ammo = player.abilities.equipped.is_some_and(|skill| skill.health_ammo().is_some());
        if health_ammo && player.alive() {
            let amount = player.abilities.equipped.as_mut().unwrap().health_recovery(server_clock);
            if player.heal(build, amount) { frames.extend(player.health_snapshot(build, ids, server_clock)); }
        } else if regenerates && player.regenerate(build, server_clock) { frames.extend(player.health_snapshot(build, ids, server_clock)); }
        frames
    }

    /// Acknowledges the newest input record and echoes newly accepted actions. A batch that
    /// fails to decode leaves the session unchanged.
    #[cfg(test)]
    pub fn on_input(&mut self, build: &Build, body: &[u8], ids: &mut IdTable, server_clock: u64)
        -> anyhow::Result<Option<Vec<u8>>> {
        self.on_input_opts(build, body, ids, server_clock, false, false)
    }

    /// `packet`: the batch came in a movement packet (`netcode`). One with actions can arrive after newer movement; the
    /// checks then judge its actions by the time it was held up, as if the movement had been held up with it.
    pub fn on_input_opts(&mut self, build: &Build, body: &[u8], ids: &mut IdTable, server_clock: u64, suppress_receipts: bool, packet: bool)
        -> anyhow::Result<Option<Vec<u8>>> {
        let player = &mut self.player;
        let batch = input::decode(build, body, LOCAL_PLAYER, player.input)?;
        player.input_history.observe(&batch);
        let mut reply = if suppress_receipts { Vec::new() } else { input::receipts(build, &batch.received_sequences) };
        let checkpoint = batch.newest(player.input);
        let clock = match checkpoint {
            Some(checkpoint) => {
                self.shot_budget.arrive(server_clock);
                self.conduct.heard(checkpoint.clock, server_clock);
                player.arrivals.record(server_clock, checkpoint.clock);
                player.clock.observe(checkpoint.clock, server_clock)
            }
            None => player.clock.now(server_clock),
        };
        let held = batch.own.zip(player.input).filter(|_| packet && checkpoint.is_none())
            .and_then(|(own, newest)| u64::try_from(newest.clock.saturating_sub(own.clock)).ok())
            .filter(|held| *held <= super::plausibility::MAX_INPUT_PAUSE_MS).unwrap_or(0);
        if held > 0 {
            self.shot_budget.hold(server_clock, held);
            player.arrivals.record_held(server_clock, held);
        }
        // Where the player was at the time of the batch's actions.
        let acted_at = if held == 0 { player.position.position } else {
            player.trail.sample_at(server_clock, held, player.current_pose(server_clock)).position
        };
        player.on_faction_requests(build, &batch.faction_requests);
        let playing = player.phase == Phase::Playing;
        let mut echoes = Vec::new();
        if playing {
            let raw_clock = checkpoint.or(batch.own.filter(|_| held > 0)).map_or(clock as i64, |newest| newest.clock);
            echoes = self.on_actions(build, &batch, ids, Moment { server_clock, clock, raw_clock, held, acted_at });
            echoes.extend(if self.changes_kit_at_once() {
                self.player.apply_faction(build, ids, server_clock)
            } else {
                self.player.confirm_on_respawn(build, ids)
            });
        }
        let Some(checkpoint) = checkpoint else {
            reply.extend(echoes);
            return Ok((!reply.is_empty()).then_some(reply));
        };
        echoes.extend(self.on_movement(build, &batch, checkpoint, ids, server_clock));
        if playing { echoes.extend(self.advance_initial_spawn(build, ids)); }
        // S3 f9fbb0 makes the corrected transform the origin of every later input position (23e8060).
        let correction = self.player.position_correction.take();
        if let Some(correction) = correction {
            self.player.origin = correction.position;
            self.movement_budget.place();
            self.conduct.excused();
        }
        reply.extend(input::ack(build, LOCAL_PLAYER, checkpoint, clock, correction, ids));
        reply.extend(echoes);
        self.player.input = Some(checkpoint);
        Ok(Some(reply))
    }

    /// Applies a playing client's new actions. Records arrive on streams 3 and 4 and are retransmitted; each action counts once.
    fn on_actions(&mut self, build: &Build, batch: &input::Batch, ids: &mut IdTable, moment: Moment) -> Vec<u8> {
        let Moment { server_clock, clock, .. } = moment;
        let player = &mut self.player;
        let mut echoes = Vec::new();
        for action in &batch.actions {
            if player.action.is_none_or(|newest| action.sequence > newest) {
                echoes.extend(BasicAction { clock: clock as i64, ..*action }.message(build.events.agent_action, ids, build.codec));
                player.action = Some(action.sequence);
            }
        }
        let mut confirmed = Vec::new();
        for action in &batch.navigation_actions {
            if newer(&mut player.navigation, action.echo.sequence) {
                self.conduct.excused();
                confirmed.push((build.events.navigation_action, action.echo.clone().at_clock(clock)));
            }
        }
        let mut weapons: Vec<_> = batch.weapon_actions.iter().collect();
        weapons.sort_by_key(|action| action.echo.sequence);
        let mut confirm_ammo = false;
        for action in weapons {
            let (frames, confirm) = self.on_weapon_action(build, action, ids, moment);
            echoes.extend(frames);
            confirm_ammo |= confirm;
        }
        // Only drawing is confirmed; put-away actions are relayed to observers.
        let player = &mut self.player;
        for request in &batch.equip_requests {
            if !request.c4_swap && request.action == 0 && player.inventory.accepts(request) && newer(&mut player.equip, request.echo.sequence) {
                player.inventory.select_weapon(request);
                if player.inventory.is_c4_detonator(request.item) {
                    echoes.extend(player.abilities.detonate_c4(build, &mut player.inventory, ids, server_clock));
                }
                echoes.extend(player.abilities.on_equip(build, request.item, request.item_type, &mut player.inventory, ids, server_clock));
                confirmed.push((build.events.inventory_equip, request.confirmation().at_clock(clock)));
            }
        }
        echoes.extend(self.on_throws(build, batch, ids, moment));
        let player = &mut self.player;
        for request in &batch.equip_requests {
            if request.action == 3 && request.slot == 9
                && player.inventory.ability() == Some((request.item, request.item_type))
                && newer(&mut player.equip, request.echo.sequence) {
                echoes.extend(player.abilities.put_away_ammo(build, &player.inventory, ids));
            }
        }
        // C4 swaps use canonical inventory frames; their request payload is uninitialized.
        let mut swapped = Vec::new();
        for request in &batch.equip_requests {
            if request.c4_swap
                && (request.item_type != crate::content::C4_DETONATOR || player.abilities.has_waiting_c4())
                && newer(&mut player.equip, request.echo.sequence)
                && let Some(frames) = player.inventory.swap_c4(build, LOCAL_PLAYER, request, ids) {
                swapped.extend(frames);
            }
        }
        player.abilities.on_impacts(&batch.impacts);
        echoes.extend(player.abilities.on_cooldowns(build, &mut player.inventory, &batch.skill_cooldowns, ids, server_clock));
        confirmed.sort_by_key(|(_, echo)| echo.sequence);
        echoes.extend(confirm(build, ids, confirmed));
        echoes.extend(swapped);
        if confirm_ammo {
            if self.stations.is_some() || player.infinite_ammo { player.inventory.replenish_reserves(); }
            echoes.extend(player.inventory.snapshot(build, LOCAL_PLAYER, ids));
        }
        echoes
    }

    /// Whether a status keeps the player from firing.
    fn fire_blocked(&self, server_clock: u64) -> bool {
        self.combat_statuses.iter().any(|status| status.kind.blocks_fire && server_clock < status.until)
    }

    /// Applies a weapon action to the ammunition and accepts its shots; also whether the client needs its ammunition confirmed.
    fn on_weapon_action(&mut self, build: &Build, action: &super::actions::WeaponAction, ids: &mut IdTable, moment: Moment) -> (Vec<u8>, bool) {
        let Moment { server_clock, held, .. } = moment;
        let player = &mut self.player;
        let sidearm_drawn = player.abilities.flash_shield_active(server_clock);
        let skill = player.abilities.equipped.filter(|skill| skill.item == action.item);
        let skill_weapon = player.inventory.is_skill_weapon(action.item);
        if skill_weapon && skill.is_none_or(|skill| skill.expired(server_clock)) && !(player.inventory.is_sidearm(action.item) && sidearm_drawn)
            || player.weapon.is_some_and(|newest| action.echo.sequence <= newest) { return (Vec::new(), false); }
        let Some((before, mut bonus)) = player.inventory.weapon(action.item) else { return (Vec::new(), false) };
        let Some(confirm) = player.inventory.on_weapon(action) else {
            return (Vec::new(), self.refuse_ammo(action, before, server_clock));
        };
        // This client already predicted its shots and reload transitions.
        // Confirm the input and authoritative ammo without replaying its effects.
        player.weapon = Some(action.echo.sequence);
        bonus.add(player.weapon_bonus(build));
        let after = player.inventory.weapon(action.item).unwrap().0;
        if after.clip > before.clip && let Some(weapon) = build.combat.weapons.get(&action.item_type)
            && let Some(takes) = if before.clip > 0 { weapon.reload_ms } else { weapon.empty_reload_ms.or(weapon.reload_ms) } {
            self.conduct.reloaded(action.item_type, takes);
        }
        let health_fed = skill.is_some_and(|skill| skill.health_ammo().is_some());
        // Health-fed weapons report hit rays without consuming clip ammunition.
        let rounds = if health_fed { i32::from(!action.rays.is_empty()) } else { before.spent(after) };
        if rounds <= 0 || action.reload_state != 0 { return (Vec::new(), confirm); }
        if !health_fed && before.clip == 0 { self.conduct.unloaded_shot(); }
        if player.alive() { return (self.on_rounds(build, action, rounds, bonus, ids, moment), confirm); }
        // Rounds a dying client still fired before it learned of its death only hit soldiers.
        if !health_fed && let Some(late) = player.late_round(action, server_clock)
            && !skill_weapon && !self.fire_blocked(server_clock)
            && server_clock >= self.suspect_until && build.combat.weapons.get(&action.item_type)
                .is_some_and(|weapon| self.shot_budget.take(weapon, bonus, rounds, server_clock)) {
            self.shots.push(AcceptedShot { action: action.clone(), rounds, bonus, late: Some(late), held });
        }
        (Vec::new(), confirm)
    }

    /// Records a weapon action whose ammunition does not fit the server's count; also whether to correct the client.
    /// A client with fewer than zero rounds in its clip fires on without spending any and cannot reload, so
    /// without the correction all its shots stay without effect until it dies.
    fn refuse_ammo(&mut self, action: &super::actions::WeaponAction, server: content::Ammo, server_clock: u64) -> bool {
        let Some(reported) = action.ammo_operations.as_ref().filter(|operations| !operations.is_empty()) else { return false };
        if !self.player.alive() || self.player.inventory.is_sidearm(action.item) { return false; }
        if action.reload_state == 0 && server.clip == 0 { self.conduct.unloaded_shot(); }
        if self.ammo_corrected_at.is_some_and(|at| server_clock < at + AMMO_CORRECTION_MS) { return false; }
        self.ammo_corrected_at = Some(server_clock);
        self.refused_ammo.push(RefusedAmmo { weapon: action.item_type, reported: reported.clone(), server });
        true
    }

    /// Accepts the rounds a living player fired, as far as the weapon, its status and the plausibility checks allow.
    fn on_rounds(&mut self, build: &Build, action: &super::actions::WeaponAction, rounds: i32, mut bonus: crate::build::CombatBonus, ids: &mut IdTable, moment: Moment) -> Vec<u8> {
        let Moment { server_clock, raw_clock, held, acted_at, .. } = moment;
        if self.fire_blocked(server_clock) { return Vec::new(); }
        let player = &mut self.player;
        let skill_weapon = player.inventory.is_skill_weapon(action.item);
        let skill = player.abilities.equipped.filter(|skill| skill.item == action.item);
        let revved = player.revved_rpm(build, skill_weapon);
        let allowed = if player.inventory.is_sidearm(action.item) {
            player.abilities.can_fire_sidearm(player.aiming, server_clock)
        } else {
            !skill_weapon || skill.is_some_and(|skill| skill.can_fire(server_clock, revved + player.power_up_weapon.rpm))
        };
        if !allowed { return Vec::new(); }
        bonus.rpm += revved;
        if let Some(weapon) = build.combat.weapons.get(&action.item_type) {
            self.conduct.fired(action.item_type, weapon, bonus, rounds, raw_clock);
            for ray in &action.rays {
                if let Some(origin) = ray.origin { self.conduct.aimed(player.position.angle, origin, ray.end); }
            }
        }
        // Nor do rounds beyond the weapon's cadence or right after implausible movement.
        let plausible = server_clock >= self.suspect_until && build.combat.weapons.get(&action.item_type)
            .is_none_or(|weapon| self.shot_budget.take(weapon, bonus, rounds, server_clock));
        if !plausible {
            self.rejected_shots += 1;
            return Vec::new();
        }
        let mut echoes = Vec::new();
        if let Some(ammo) = skill.and_then(|skill| skill.health_ammo()) {
            if player.health <= 1. { return echoes; }
            player.health = (player.health - ammo.per_round * rounds as f32).max(1.);
            player.abilities.equipped.as_mut().unwrap().spend_health(server_clock, player.health <= 1.);
            echoes.extend(player.health_snapshot(build, ids, server_clock));
            if player.health <= 1. && let Some(kind) = ammo.overheat
                && !self.combat_statuses.iter().any(|status| status.kind == kind && server_clock < status.until) {
                let status = super::skills::UserStatus { kind, rule: player.inventory.instance(), item: action.item,
                    refill_ms: 0, graph: None, remaining_ms: ammo.overheat_ms, until: server_clock + ammo.overheat_ms };
                echoes.extend(status.activate(build, LOCAL_PLAYER, ids));
                player.abilities.show_status(super::remote_player::Shown::Status(status));
                self.combat_statuses.push(status);
            }
        }
        let fired = action.rays.first().and_then(|ray| Some((ray.origin?, ray.end)));
        if let Some(config) = skill.and_then(|skill| skill.projectile()).filter(|config| config.round_scripts[0] == Id::NULL) {
            if rounds != 1 || player.abilities.projectiles.len() >= 16 { return echoes; }
            if let Some((origin, end)) = fired && super::skills::ballistic::distance(origin, acted_at) <= 4.
                && let Some(flight) = super::skills::ballistic::Flight::new(action.item_type, config, origin, end, server_clock) {
                player.abilities.projectiles.push(flight);
            }
        }
        player.abilities.fired(action.item, server_clock);
        if let Some((origin, end)) = fired { player.abilities.aim_flame(origin, end); }
        self.shots.push(AcceptedShot { action: action.clone(), rounds, bonus, late: None, held });
        echoes.extend(player.abilities.end_status(build, ids, server_clock));
        if let Some(stations) = self.stations.as_mut() {
            let record_stats = stations.inside_classic();
            echoes.extend(stations.targets.on_shot(build, action, rounds, bonus, record_stats, &mut self.popup,
                ids, server_clock, player.snapshot_clock(build, server_clock)));
            player.count_revved_kills(build, stations.targets.take_kills());
            if let Some(horde) = stations.horde.as_mut() {
                echoes.extend(horde.on_shot(build, action, rounds, bonus, &mut self.popup, ids, server_clock, player.snapshot_clock(build, server_clock)));
            }
        }
        echoes
    }

    fn on_throws(&mut self, build: &Build, batch: &input::Batch, ids: &mut IdTable, moment: Moment) -> Vec<u8> {
        let Moment { server_clock, clock, raw_clock, acted_at, .. } = moment;
        let can_move = self.can_move();
        let player = &mut self.player;
        let mut echoes = Vec::new();
        // A dying client throws its held weapon; the world places it for pickups.
        let (drops, throws): (Vec<_>, Vec<_>) = batch.throws.iter().cloned()
            .partition(|request| player.inventory.loadout_weapon(request.item).is_some());
        for request in drops {
            if self.plan.is_none() || player.alive() || self.dropped_in == Some(player.incarnation) { continue; }
            let Some(weapon) = player.inventory.dropped_weapon(request.item) else { continue };
            let Some(variant) = content::get().drop_variant(weapon.loadout.item_type) else { continue };
            if !super::weapon_drops::plausible(&request, acted_at, variant) { continue; }
            self.dropped_in = Some(player.incarnation);
            self.weapon_drop = Some(super::weapon_drops::Thrown::new(&request, weapon));
            echoes.extend(events::announce(build, ids, &request.echo.ids()));
            echoes.extend(request.confirmation(ids, build, clock));
            player.abilities.show_status(super::remote_player::Shown::Thrown { request, clock });
        }
        let (last_input, origin, movement_budget) = (player.input, player.origin, self.movement_budget);
        let firebomb_position = |request: &super::actions::ThrowRequest| {
            // Use the movement up to the throw, rather than a later position from the same batch.
            // Preview the normal movement check without spending the live budget twice.
            let at_throw = input::Checkpoint { sequence: request.input_sequence, clock: request.input_clock };
            let reported = can_move.then(|| batch.world_position(last_input, at_throw, origin)).flatten();
            reported.filter(|&at| {
                let mut budget = movement_budget;
                budget.spend(acted_at, at, server_clock) == Movement::Plausible
            }).unwrap_or(acted_at)
        };
        echoes.extend(player.abilities.on_throws_at(build, &mut player.inventory, &throws, ids, server_clock, clock, raw_clock, acted_at, firebomb_position));
        echoes
    }

    /// Whether the server takes the player's reported positions: placed, and without an open correction.
    fn can_move(&self) -> bool {
        self.player.position_correction.is_none() && matches!(self.initial_spawn, InitialSpawn::Placed | InitialSpawn::Completed)
    }

    /// Follows the player's movement up to `checkpoint`.
    fn on_movement(&mut self, build: &Build, batch: &input::Batch, checkpoint: input::Checkpoint, ids: &mut IdTable, server_clock: u64) -> Vec<u8> {
        let moves = self.player.phase == Phase::Playing && self.can_move();
        let player = &mut self.player;
        if let Some(looks) = self.looks.as_mut().filter(|_| player.position_correction.is_none() && player.alive()) {
            looks.extend(batch.looks(player.input, checkpoint));
        }
        if player.position_correction.is_none() && let Some((heading, pitch)) = batch.look(player.input, checkpoint) {
            (player.position.angle, player.pitch) = (heading, pitch);
            if player.alive() { self.conduct.looked(heading, checkpoint.clock); }
        }
        if let Some(crouched) = batch.crouched(player.input, checkpoint) { player.crouched = crouched; }
        if let Some(sprinting) = batch.sprinting(player.input, checkpoint) { player.sprinting = sprinting; }
        if let Some(sliding) = batch.sliding(player.input, checkpoint) { player.sliding = sliding; }
        let Some(position) = batch.world_position(player.input, checkpoint, player.origin).filter(|_| moves) else { return Vec::new() };
        let from = player.position.position;
        let movement = self.movement_budget.spend(from, position, server_clock);
        match movement {
            Movement::Plausible => self.conduct.moved((position[0] - from[0]).hypot(position[2] - from[2]), checkpoint.clock),
            Movement::Stale | Movement::Implausible => self.conduct.displaced(),
        }
        if movement == Movement::Implausible {
            self.suspect_until = server_clock + super::plausibility::SUSPECT_MS;
            self.implausible_moves += 1;
        }
        if movement == Movement::Stale { return Vec::new(); }
        player.position.position = position;
        let pose = player.current_pose(server_clock);
        player.trail.record_pose(pose);
        self.stations.as_mut().map_or_else(Vec::new, |stations| stations.position(build, ids, position))
    }

    /// Pre-match placement uses reason 1 (skips S3 `11e9e90` phase 2's InGame gate so the first-person
    /// weapon is visible during countdown) plus S3 event 452 (`prestream_spawn`) to populate streaming
    /// focus slot 0 and finish cell-mesh streaming during the countdown. At InGame (11), reason 3
    /// (`SpawnReason::PvP`) sees slot 0 already active (`sub_7FF72C83A8B0`), skips re-clearing the
    /// streaming gate, and completes `InitialSpawnState = 2` in ~1 frame so later `ExitAfterlife`
    /// respawns skip the 2 s streaming timeout. A late joiner is placed the same way and gets reason 3 as soon
    /// as the placement finishes: sent straight to reason 3, its client froze after jumps and respawns.
    fn advance_initial_spawn(&mut self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let player = &mut self.player;
        if self.initial_spawn == InitialSpawn::WaitingForCharacter && player.applied.is_some_and(|applied| applied.character.is_some()) {
            // A late joiner's was chosen among the respawn points.
            let spawn = self.respawn_at.take().unwrap_or(self.spawn);
            player.position = spawn;
            player.trail.clear();
            player.position_correction = Some(spawn);
            self.initial_spawn = InitialSpawn::Placing;
            self.placing_since = Some(std::time::Instant::now());
            // Prestream before placement so `SetPositionAndHeading` clears `+0xC48` and lets the
            // streaming wait turn loading mode back off during countdown (avoiding low LODs and
            // loading-mode movement freezes before `InGame`).
            self.load_center = player.position.position;
            let mut frames = events::prestream_spawn(build, 0, player.position.position);
            frames.extend(events::spawn_transition(build, LOCAL_PLAYER, player.position, events::SpawnReason::Placement, ids));
            return frames;
        }
        if self.initial_spawn != InitialSpawn::Placed { return Vec::new(); }
        if !self.match_started { return self.follow_load_center(build); }
        self.initial_spawn = InitialSpawn::Requested;
        events::spawn_transition(build, LOCAL_PLAYER, player.position, events::SpawnReason::PvP, ids)
    }

    /// The prestream pins the client's map loading to its position until the PvP spawn completes, which waits for
    /// InGame. A player who leaves the loaded cells (about 75 m) freezes until then, so the position follows them.
    fn follow_load_center(&mut self, build: &Build) -> Vec<u8> {
        let position = self.player.position.position;
        if super::instance::distance(position, self.load_center) < LOAD_CENTER_STEP { return Vec::new(); }
        self.load_center = position;
        events::prestream_spawn(build, 0, position)
    }

    /// Gives a match player Practice's refills (an admin test aid): the native Practice graph removes each
    /// cooldown, and the server accepts the next use as soon as the graph allows it.
    pub fn set_unlimited(&mut self, build: &Build, on: bool, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(self.plan.is_some(), "Practice always refills");
        self.player.playing()?;
        if on == self.player.abilities.refill().is_some() { return Ok(Vec::new()); }
        let script = content::get().practice_zone.refill_script;
        if !on {
            self.player.abilities.set_refill(None);
            return Ok(skills::stop(build, LOCAL_PLAYER, REFILL_INSTANCE, ids));
        }
        self.player.abilities.set_refill(Some(Refill { ability_ms: ABILITY_REFILL_MS, ultimate_ms: ULTIMATE_REFILL_MS,
            gadget_ms: GADGET_REFILL_MS }));
        // The client starts an ultimate only from a full meter; the server restores it after each use.
        let mut frames = self.player.abilities.admin_charge(build, &self.player.inventory, i32::MAX, ids)?;
        frames.extend(events::announce(build, ids, &[script, REFILL_INSTANCE]));
        frames.extend(skills::start(build, LOCAL_PLAYER, script, REFILL_INSTANCE, ids));
        Ok(frames)
    }

    pub fn admin_state(&self) -> serde_json::Value {
        let player = &self.player;
        serde_json::json!({
            "godmode": player.godmode, "infiniteAmmo": player.infinite_ammo, "health": player.shown_health(),
            "position": player.position.position, "heading": player.position.angle,
            "matchStarted": self.match_started, "spawnCompleted": self.initial_spawn == InitialSpawn::Completed,
            "phase": format!("{:?}", player.phase),
            "loadout": player.loadout.map(|loadout| match loadout {
                LoadoutId::Preset(id) => serde_json::Value::String(id.to_guid()),
                LoadoutId::Custom(index) => serde_json::json!({"custom": index}),
                LoadoutId::Admin => serde_json::json!("admin"),
            }),
            "faction": player.applied.map(|applied| applied.faction),
            "ability": player.applied.map(|applied| applied.ability.to_guid()),
            "deployment": player.abilities.deployment.map(|device| serde_json::json!({
                "entity": device.entity.to_guid(), "instance": device.instance.to_guid(),
                "position": device.position(), "linked": device.linked(), "alive": device.alive(),
                "health": device.remaining_health(),
            })),
            "character": player.character().map(Id::to_guid),
            "firingRange": self.stations.as_ref().map(|s| s.targets.state()),
            "horde": self.stations.as_ref().and_then(|s| s.horde.as_ref()).map(|horde| horde.state()),
            "ammunition": player.inventory.ammunition().iter().map(|(item, ammo)|
                serde_json::json!({"item": item.to_guid(), "clip": ammo.clip, "reserve": ammo.reserve})).collect::<Vec<_>>(),
            "unlimited": self.plan.is_some() && player.abilities.refill().is_some(),
            "antiCheat": {"shotsOverCadence": self.rejected_shots, "implausibleMoves": self.implausible_moves,
                "rejectedHits": &self.rejected_hits},
        })
    }

    /// A new time left for the session, `played` after it began.
    pub fn admin_time_left(&self, build: &Build, time_left: Duration, played: Duration) -> anyhow::Result<Vec<u8>> {
        self.player.playing()?;
        Ok(match_info::game_mode_state(build, GameModeState::InGame, played + time_left, played))
    }
}

/// Echoes accepted actions in sequence order. Hit targets and navigated objects may be new
/// to the session table.
fn confirm(build: &Build, ids: &mut IdTable, confirmed: Vec<(u16, Echo)>) -> Vec<u8> {
    let wanted: Vec<Id> = confirmed.iter().flat_map(|(_, echo)| echo.ids()).collect();
    let mut frames = events::announce(build, ids, &wanted);
    for (delimiter, echo) in confirmed {
        frames.extend(echo.message(delimiter, ids, build.codec));
    }
    frames
}

fn newer(newest: &mut Option<u32>, sequence: u32) -> bool {
    let advanced = newest.is_none_or(|newest| sequence > newest);
    if advanced {
        *newest = Some(sequence);
    }
    advanced
}

/// The damage of an accepted teleport: the client's graph applies it at `DashCompleted`, so the server waits for
/// the dash (distance over its speed). Killing the target at once makes the client interrupt the dash.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct TeleportStrike {
    pub victim: usize,
    pub weapon: crate::wire::Id,
    pub origin: [f32; 3],
    pub impact: [f32; 3],
    pub amount: f32,
    pub due: u64,
}

#[cfg(test)]
mod attacks;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::Codec;
    use crate::game::inventory::Inventory;
    use crate::game::input::Checkpoint;
    use crate::game::loadout::CustomLoadout;
    use crate::game::player::Applied;
    use crate::game::skills::StartRequest;
    use crate::build::{all, season2, season3};
    use crate::content::items;
    use crate::game::actions::{BasicAction, FactionUpdate};
    use crate::wire::{FrameReader, Message, Reader, Writer};

    #[test]
    fn a_match_uses_its_spawn_and_metadata_without_range_stations_or_refill_scripts() {
        for build in all() {
            let plan = super::super::match_world::test_plan(build, 1, 1, 0, 2);
            let world = super::super::world::World { kind: super::super::world::WorldKind::Match, map: plan.map.world };
            let token = crate::tickets::MatchmakingToken::fixed("test");
            let (mut ids, _) = world.bootstrap_match(build, &token, &crate::backend::PlayerData::default(), plan, plan.spawn, false, Some(plan.team), &crate::tickets::Player { profile: "12345678-1234-5678-9012-345678901234".into(), name: "MatchPlayer".into() }).unwrap();
            let mut game = Gameplay::for_match(plan, HashMap::new());
            assert!(game.stations.is_none());
            assert_eq!(game.player.position, plan.spawn);
            let ready = game.on_player_ready(build, &ids, 0).unwrap();
            let packets = messages(&ready);
            let (layers, navigation) = if build.codec == Codec::Season2 {
                (fixture!("season2-arena-stream-tags"), fixture!("season2-arena-navmesh-raw"))
            } else { (fixture!("season3-arena-stream-tags"), fixture!("season3-arena-navmesh-raw")) };
            assert_eq!(packets.iter().find(|m| m.opcode == build.events.stream_tags).unwrap().body, layers);
            assert!(!packets.iter().any(|m| m.opcode == build.events.generic_command), "match loading never clears the world's tags");
            assert_eq!(packets.iter().find(|m| m.opcode == build.events.navmesh_sync).unwrap().body, navigation);
            let spawned = game.on_loadout(build, LoadoutId::Custom(0), &mut ids).unwrap().unwrap();
            assert!(!opcodes(&spawned).contains(&build.events.spawn_transition), "the automatic loadout cannot start an uninitialized character");
            assert!(!opcodes(&spawned).contains(&build.events.exit_afterlife), "the first spawn must run the native initial-spawn lifecycle");
            assert_eq!(game.player.phase, Phase::Playing);
            assert_eq!(ids.index(content::get().practice_zone.refill_script), None);
            let selection = game.on_loadout(build, LoadoutId::Custom(1), &mut ids).unwrap().unwrap();
            assert!(!opcodes(&selection).contains(&build.events.spawn_transition), "a selection update does not repeat the first spawn");
            assert_eq!(game.player.loadout, Some(LoadoutId::Custom(1)));
            game.selection_open = false;
            assert!(game.on_loadout(build, LoadoutId::Custom(0), &mut ids).unwrap().is_some(), "the first selection can finish after the shared deadline");
            game.respawn(build, plan.spawn, &mut ids, 1000).unwrap();
            assert_eq!(game.player.loadout, Some(LoadoutId::Custom(0)));
            assert_eq!(game.player.position, plan.spawn);
            assert!(game.on_loadout(build, LoadoutId::Custom(1), &mut ids).unwrap().is_none(), "in-game changes wait for respawn");
            assert_eq!(game.player.respawn_loadout, Some(LoadoutId::Custom(1)));

            game.player.loadout = None;
            game.player.phase = Phase::SelectingLoadout;
            assert!(game.on_respawn_loadout(build, LoadoutId::Custom(0), &mut ids, 2000).unwrap().is_some(), "a first loadout named for the next respawn");
            assert_eq!((game.player.loadout, game.player.phase), (Some(LoadoutId::Custom(0)), Phase::Playing));
        }
    }

    #[test]
    fn the_initial_match_spawn_receives_matching_active_pending_and_preferred_selections() {
        for build in all() {
            let plan = super::super::match_world::test_plan(build, 1, 0, 0, 2);
            let mut game = Gameplay::for_match(plan, HashMap::new());
            let mut table = ids();
            table.add(&super::super::match_info::match_ids(plan.mode, plan.map));
            game.on_player_ready(build, &table, 0).unwrap();
            game.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap();
            let input = Message::parse(&match build.codec {
                Codec::Season2 => fixture!("season2-faction-input-0"),
                Codec::Season3 => fixture!("season3-match-initial-faction-input"),
            }).unwrap();
            let reply = messages(&game.on_input(build, &input.body, &mut table, 1).unwrap().unwrap());
            let applied = game.player.applied.unwrap();
            let appearance = game.player.appearance(build).unwrap();
            let selections: Vec<_> = reply.iter().filter(|m| m.opcode == build.events.agent_actions).map(|m| {
                let mut r = Reader::new(&m.body);
                assert_eq!(r.uint().unwrap(), table.index(LOCAL_PLAYER).unwrap());
                if build.codec == Codec::Season2 { assert_eq!(r.uint().unwrap(), 1); }
                r.u64().unwrap();
                assert_eq!(r.byte().unwrap(), 1);
                assert_eq!(r.u16().unwrap(), build.actions.faction);
                if build.codec == Codec::Season2 { r.uint().unwrap(); r.i64().unwrap(); }
                r.uint().unwrap();
                assert_eq!(r.uint().unwrap(), table.index(LOCAL_PLAYER).unwrap());
                let kind = r.int().unwrap();
                let character = r.uint().unwrap();
                let announcer = r.uint().unwrap();
                assert_eq!(r.int().unwrap(), applied.faction);
                r.boolean().unwrap();
                let ability = r.uint().unwrap();
                let outfit = r.uint().unwrap();
                (kind, character, ability, outfit, announcer)
            }).collect();
            let mut expected = vec![8, 1, 5, 0];
            if build.faction_announcers.contains_key(&applied.faction) { expected.push(FactionUpdate::ANNOUNCER); }
            expected.extend([4, 9, 6, 7]);
            assert_eq!(selections.iter().map(|s| s.0).collect::<Vec<_>>(), expected);
            for selection in &selections {
                match selection.0 {
                    8 | 5 | 4 => assert_eq!(selection.1, table.index(applied.character.unwrap()).unwrap()),
                    1 | 0 => assert_eq!(selection.2, table.index(applied.ability).unwrap()),
                    9 | 6 | 7 => assert_eq!(selection.3, table.index(appearance.outfit.unwrap()).unwrap()),
                    FactionUpdate::ANNOUNCER => assert_eq!(selection.4, table.index(build.faction_announcers[&applied.faction]).unwrap()),
                    _ => unreachable!(),
                }
            }
            let spawn = reply.iter().position(|m| m.opcode == build.events.spawn_transition).unwrap();
            assert!(reply.iter().rposition(|m| m.opcode == build.events.agent_actions).unwrap() < spawn);
            assert!(game.player.apply_faction(build, &mut table, 2).is_empty(), "a confirmed selection is sent once");
        }
    }

    fn ids() -> IdTable {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&match_info::practice_ids());
        ids
    }

    #[test]
    fn an_initial_character_report_delayed_past_selection_is_still_applied() {
        for (build, frame) in [(season2(), fixture!("season2-faction-input-0")),
            (season3(), fixture!("season3-match-initial-faction-input"))] {
            let plan = super::super::match_world::test_plan(build, 1, 0, 0, 2);
            let mut game = Gameplay::for_match(plan, HashMap::new());
            let world = super::super::world::World { kind: super::super::world::WorldKind::Match, map: plan.map.world };
            let token = crate::tickets::MatchmakingToken::fixed("test");
            let (mut table, _) = world.bootstrap_match(build, &token, &crate::backend::PlayerData::default(), plan, plan.spawn, false, Some(plan.team), &crate::tickets::Player { profile: "12345678-1234-5678-9012-345678901234".into(), name: "MatchPlayer".into() }).unwrap();
            game.on_player_ready(build, &table, 0).unwrap();
            game.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
            game.selection_open = false;
            game.match_started = true;
            let body = Message::parse(&frame).unwrap().body;
            let reply = game.on_input(build, &body, &mut table, 100).unwrap().unwrap();
            assert!(game.player.applied.unwrap().character.is_some());
            assert!(game.player.inventory.skill_items().is_some(), "ability and ultimate are granted before faction confirmation");
            assert!(game.player.appearance(build).is_some());
            assert!(opcodes(&reply).contains(&build.events.agent_actions));
            complete_late_spawn(build, &mut game, &mut table, 150);
            assert!(game.on_respawn_loadout(build, LoadoutId::Custom(1), &mut table, 200).unwrap().is_none());
            assert_eq!(game.player.loadout, Some(LoadoutId::Custom(0)), "later in-game changes remain deferred");
        }
    }

    fn late_faction_input(build: &Build) -> Vec<u8> {
        let captured = Message::parse(&fixture!("season3-match-late-faction-input")).unwrap();
        if build.codec == Codec::Season3 { return captured.body; }
        let batch = input::decode(season3(), &captured.body, LOCAL_PLAYER, None).unwrap();
        let mut w = Writer::default();
        w.uint(0); w.byte(1); w.byte(64);
        w.int(batch.records[0].sequence); w.uint(0); w.int(0); w.boolean(false);
        w.byte(batch.faction_requests.len() as u8);
        for request in batch.faction_requests {
            w.u16(build.actions.faction);
            w.raw_id(LOCAL_PLAYER); w.i64(0); w.uint(request.sequence);
            w.raw_id(LOCAL_PLAYER); w.int(request.kind); w.raw_id(request.character);
            w.raw_id(Id::NULL); w.int(request.faction); w.boolean(false);
            w.raw_id(request.ability); w.raw_id(Id::NULL); w.raw_id(Id::NULL); w.int(-1);
            for _ in 0..2 {
                super::super::inventory::write_skill_selection(&mut w, Id::NULL, Id::NULL, None, build.codec);
            }
            w.boolean(false);
        }
        w.byte(0); w.i64(batch.baseline as i64);
        w.into_bytes()
    }

    fn empty_input_after(build: &Build, checkpoint: Checkpoint) -> Vec<u8> {
        let mut w = Writer::default();
        if build.codec == Codec::Season2 { w.uint(0); } else { w.i64(checkpoint.clock + 1); }
        w.byte(1); w.byte(0);
        if build.codec == Codec::Season2 { w.int(checkpoint.sequence + 1); }
        else { w.uint(((checkpoint.sequence + 1) * 2 + 1) as u32); }
        w.uint(0); w.int(0); w.byte(0);
        if build.codec == Codec::Season2 { w.i64(checkpoint.clock + 1); }
        w.into_bytes()
    }

    #[test]
    fn a_pregame_selection_requests_the_pvp_spawn_once_without_regranting_equipment() {
        for build in all() {
            let plan = super::super::match_world::test_plan(build, 1, 0, 0, 2);
            let mut game = Gameplay::for_match(plan, HashMap::new());
            let mut table = ids();
            table.add(&super::super::match_info::match_ids(plan.mode, plan.map));
            game.on_player_ready(build, &table, 0).unwrap();
            game.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap();
            assert_eq!(game.initial_spawn, InitialSpawn::WaitingForCharacter);
            let reply = messages(&game.on_input(build, &late_faction_input(build), &mut table, 100).unwrap().unwrap());
            let transition = reply.iter().find(|m| m.opcode == build.events.spawn_transition).unwrap();
            assert_eq!(transition.body[2], events::SpawnReason::Placement as u8, "pre-match selection uses reason 1 so the weapon appears during the countdown");
            let mut spawn = Reader::new(&transition.body);
            spawn.uint().unwrap(); assert_eq!(spawn.int().unwrap(), 2); spawn.byte().unwrap();
            spawn.i64().unwrap(); spawn.i64().unwrap(); spawn.int().unwrap();
            assert_eq!(spawn.finite_vec3().unwrap(), plan.spawn.position);
            assert_eq!(spawn.f32().unwrap(), plan.spawn.angle); spawn.finish().unwrap();
            let at = |opcode| reply.iter().position(|message| message.opcode == opcode).unwrap();
            assert!(at(build.events.input_ack) < at(build.events.spawn_transition));
            assert_eq!(game.initial_spawn, InitialSpawn::Placing);
            assert!(game.placed() && !game.spawned());
            let inventory = game.player.inventory.clone();
            game.on_teleport_finished();
            assert_eq!(game.initial_spawn, InitialSpawn::Placed);
            game.selection_open = false;
            game.match_started = true;
            let body = empty_input_after(build, game.player.input.unwrap());
            let reply = messages(&game.on_input(build, &body, &mut table, 200).unwrap().unwrap());
            let pvp = reply.iter().find(|m| m.opcode == build.events.spawn_transition).unwrap();
            assert_eq!(pvp.body[2], events::SpawnReason::PvP as u8, "match start completes the PvP initial spawn state");
            assert_eq!(game.initial_spawn, InitialSpawn::Requested);
            game.on_spawn_completed(build, &table);
            assert_eq!(game.initial_spawn, InitialSpawn::Completed);
            let body = empty_input_after(build, game.player.input.unwrap());
            let reply = game.on_input(build, &body, &mut table, 300).unwrap().unwrap();
            assert!(!opcodes(&reply).contains(&build.events.spawn_transition));
            assert_eq!(game.player.inventory, inventory, "the spawn neither grants equipment nor refills ammunition");
            assert!(game.on_respawn_loadout(build, LoadoutId::Custom(1), &mut table, 301).unwrap().is_none());
        }
    }

    #[test]
    fn late_initial_selection_accepts_preferred_character_and_immediate_faction() {
        for build in all() {
            for loadout_before_faction in [false, true] {
                let plan = super::super::match_world::test_plan(build, 1, 0, 0, 2);
                let mut game = Gameplay::for_match(plan, HashMap::new());
                let mut table = ids();
                table.add(&super::super::match_info::match_ids(plan.mode, plan.map));
                game.on_player_ready(build, &table, 0).unwrap();
                game.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
                game.selection_open = false;
                game.match_started = true;
                let body = late_faction_input(build);
                let requests = input::decode(build, &body, LOCAL_PLAYER, None).unwrap().faction_requests;
                assert_eq!(requests.iter().map(|request| request.kind).collect::<Vec<_>>(), [8, 0]);
                if loadout_before_faction {
                    game.on_loadout(build, LoadoutId::Custom(1), &mut table).unwrap().unwrap();
                }
                let reply = opcodes(&game.on_input(build, &body, &mut table, 100_000).unwrap().unwrap());
                assert_eq!(game.player.applied.unwrap(), Applied { faction: requests[1].faction,
                    ability: requests[1].ability, character: Some(requests[0].character) });
                assert_eq!(game.player.position, plan.spawn);
                let at = |opcode| reply.iter().position(|&event| event == opcode).unwrap();
                assert!(at(build.events.input_ack) < at(build.events.spawn_transition));
                assert!(at(build.events.agent_actions) < at(build.events.spawn_transition));
                if !loadout_before_faction {
                    game.on_respawn_loadout(build, LoadoutId::Custom(1), &mut table, 100_001).unwrap().unwrap();
                }
                assert_eq!(game.player.loadout, Some(LoadoutId::Custom(1)));
                complete_late_spawn(build, &mut game, &mut table, 100_001);
                let repeated = game.on_input(build, &body, &mut table, 100_002).unwrap().unwrap_or_default();
                assert!(!opcodes(&repeated).contains(&build.events.spawn_transition));
                assert!(game.on_respawn_loadout(build, LoadoutId::Custom(0), &mut table, 100_003).unwrap().is_none());
                assert_eq!(game.player.loadout, Some(LoadoutId::Custom(1)), "changes after spawning still wait for respawn");
                game.preparing = true;
                for (loadout, clock) in [(0, 100_004), (1, 100_005), (0, 100_006)] {
                    game.on_respawn_loadout(build, LoadoutId::Custom(loadout), &mut table, clock).unwrap().unwrap();
                    assert_eq!(game.player.loadout, Some(LoadoutId::Custom(loadout)), "every change before the round counts for it");
                }
                game.preparing = false;
                assert!(game.on_respawn_loadout(build, LoadoutId::Custom(1), &mut table, 100_007).unwrap().is_none());
                assert_eq!(game.player.loadout, Some(LoadoutId::Custom(0)));
            }
        }
    }

    #[test]
    fn a_delayed_initial_choice_waits_for_a_fresh_checkpoint_before_spawning() {
        for build in all() {
            let plan = super::super::match_world::test_plan(build, 1, 0, 0, 2);
            let mut game = Gameplay::for_match(plan, HashMap::new());
            let mut table = ids();
            table.add(&super::super::match_info::match_ids(plan.mode, plan.map));
            game.on_player_ready(build, &table, 0).unwrap();
            game.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap();
            game.selection_open = false;
            game.match_started = true;
            let body = late_faction_input(build);
            let checkpoint = input::decode(build, &body, LOCAL_PLAYER, None).unwrap().newest(None).unwrap();
            game.player.input = Some(checkpoint);
            let reply = game.on_input(build, &body, &mut table, 100_000).unwrap().unwrap();
            assert!(game.player.applied.unwrap().character.is_some());
            assert!(!opcodes(&reply).contains(&build.events.spawn_transition));
            let fresh = empty_input_after(build, checkpoint);
            let reply = opcodes(&game.on_input(build, &fresh, &mut table, 100_001).unwrap().unwrap());
            assert!(reply.iter().position(|&event| event == build.events.input_ack).unwrap()
                < reply.iter().position(|&event| event == build.events.spawn_transition).unwrap());
            assert_eq!(game.player.position, plan.spawn);
        }
    }

    #[test]
    fn health_regenerates_after_the_delay_since_the_latest_damage() {
        for (build, faction, delay) in [(season2(), 8, 4000), (season3(), 8, 5000), (season3(), 0, 4000)] {
            let mut game = playing();
            game.player.applied = Some(Applied { faction, ability: Id::NULL, character: None });
            game.player.health = 50.;
            game.player.take_damage(build, 10., 1000);
            assert!(!game.player.regenerate(build, 1000 + delay), "no tick has passed yet");
            assert!(game.player.regenerate(build, 1000 + delay + 50));
            assert_eq!(game.player.health, 41.5);
            // A hit restarts the delay; time already passed does not count twice.
            game.player.take_damage(build, 1.5, 2000);
            assert!(!game.player.regenerate(build, 2000 + delay - 1));
            assert!(game.player.regenerate(build, 2000 + delay + 1000));
            assert_eq!(game.player.health, 40. + 20. * 1.5);
            assert!(game.player.regenerate(build, 1_000_000));
            assert!(!game.player.regenerate(build, 1_000_050), "full health stays");
            let full = game.player.health;
            game.player.take_damage(build, full, 1_000_100);
            assert!(!game.player.regenerate(build, 2_000_000), "the dead do not regenerate");
        }
    }

    #[test]
    fn only_a_player_who_has_spawned_can_be_dead() {
        let plan = super::super::match_world::test_plan(crate::build::season3(), 1, 0, 0, 2);
        let mut game = Gameplay::for_match(plan, std::collections::HashMap::new());
        game.player.take_damage(crate::build::season3(), 10_000., 0);
        assert!(!game.dead(), "before the first spawn");
        game.initial_spawn = InitialSpawn::Completed;
        assert!(game.dead());
    }

    #[test]
    fn an_idle_horde_leaves_a_dead_practice_player_dead() {
        let build = crate::build::season3();
        let mut game = started(Gameplay::practice(Default::default(), HashMap::new()));
        game.enable_horde(build.practice.horde.as_ref().expect("S3 horde"), false);
        game.player.take_damage(build, 10_000., 0);
        let mut table = IdTable::default();
        table.add(&[Id::NULL, LOCAL_PLAYER]);
        game.tick(build, &mut table, 100);
        assert!(!game.player.alive(), "the client's respawn request brings the player back");
    }

    fn playing() -> Gameplay {
        started(Gameplay::default())
    }

    fn started(mut practice: Gameplay) -> Gameplay {
        practice.player.phase = Phase::Playing;
        practice
    }

    fn link_aegis_prediction(practice: &mut Gameplay, build: &Build, table: &mut IdTable) {
        let skill = practice.player.abilities.equipped.unwrap();
        let mut request = skills::ObjectRequest::parse(season2(), &fixture!("season2-aegis-object-request-raw"), LOCAL_PLAYER).unwrap();
        request.source = skill.resources()[1];
        request.object = Id { low: skill.instance.low.wrapping_add(0x10000000), high: skill.instance.high };
        let frames = practice.player.on_skill_object(build, &request, table).unwrap().unwrap();
        assert_eq!(opcodes(&frames), [build.events.id_table, build.events.object_state]);
    }

    /// The world's tick at `now`, then the input at the same time.
    fn step(practice: &mut Gameplay, build: &Build, body: &[u8], table: &mut IdTable, now: u64) -> anyhow::Result<Option<Vec<u8>>> {
        let mut frames = practice.tick(build, table, now);
        frames.extend(practice.on_input(build, body, table, now)?.unwrap_or_default());
        Ok((!frames.is_empty()).then_some(frames))
    }

    fn messages(frames: &[u8]) -> Vec<Message> {
        let mut reader = FrameReader::default();
        reader.push(frames);
        let mut result = Vec::new();
        while let Some(frame) = reader.next_frame().unwrap() {
            result.push(Message::parse(&frame).unwrap());
        }
        result
    }

    /// The five classic range targets and the eleven challenge silhouettes.
    const TARGETS: usize = 16;

    fn opcodes(frames: &[u8]) -> Vec<u16> {
        messages(frames).iter().map(|message| message.opcode).collect()
    }

    fn body(frames: &[u8]) -> Vec<u8> {
        messages(frames).swap_remove(0).body
    }

    #[test]
    fn a_stun_discards_shots_until_its_firing_block_expires() {
        let build = season2();
        let body = Message::parse(&fixture!("season2-m4a1-shot-input")).unwrap().body;
        let batch = input::decode(build, &body, LOCAL_PLAYER, None).unwrap();
        let item = batch.weapon_actions[0].item;
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        let preset = content::get().loadout(assault).unwrap();
        let bare = content::Loadout { primary: content::LoadoutWeapon { modifiers: Vec::new(), ..preset.primary.clone() }, ..preset.clone() };
        let punch = content::get().ability(Id::from_guid("E514ACF964F55F5800049ED5172BDADD").unwrap()).unwrap();
        let Some(content::Mechanic::DeployedField(field)) = punch.mechanic else { panic!("Shock Punch field") };
        let content::FieldEffect::ShockPunch { shock_punch, .. } = field.effect else { panic!("Shock Punch pulse") };
        let action = shock_punch.stun_actions.iter().find(|action| action.blocks_fire).unwrap();
        for now in [4499, 4500] {
            let mut table = ids();
            let mut game = Gameplay::default();
            game.on_player_ready(build, &table, 0).unwrap();
            game.on_loadout(build, assault.into(), &mut table).unwrap().unwrap();
            game.player.inventory = Inventory::starting_at(item.low);
            game.player.inventory.grant(build, LOCAL_PLAYER, &bare, &mut table).unwrap();
            game.player.position.position = batch.positions[0].1;
            game.combat_statuses.push(super::super::skills::UserStatus {
                kind: content::SelfStatus { status_action: action.action, status_script: None, blocks_fire: true, blocks_melee: false },
                rule: Id::NULL, item: punch.item, refill_ms: 0, graph: None, remaining_ms: 500, until: 4500,
            });
            game.on_input(build, &body, &mut table, now).unwrap();
            assert_eq!(game.take_shots().len(), usize::from(now == 4500));
            game.on_input(build, &body, &mut table, 4501).unwrap();
            assert!(game.take_shots().is_empty(), "a shot discarded during the stun cannot be replayed after it");
        }
    }

    #[test]
    fn rounds_that_arrive_after_the_death_are_marked_late_until_the_limit() {
        let build = season3();
        let body = Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body;
        let batch = input::decode(build, &body, LOCAL_PLAYER, None).unwrap();
        let shot = &batch.weapon_actions[0];
        let fired = (shot.rays[0].shot.unwrap().0 / 2) as i64;
        let newest = batch.newest(None).unwrap().clock;
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        let preset = content::get().loadout(assault).unwrap();
        let bare = content::Loadout { primary: content::LoadoutWeapon { modifiers: Vec::new(), ..preset.primary.clone() }, ..preset.clone() };
        for (died, late) in [(None, None), (Some(900), Some(100 + fired - newest)), (Some(499), None)] {
            let mut table = ids();
            let mut game = Gameplay::default();
            game.on_player_ready(build, &table, 0).unwrap();
            game.on_loadout(build, assault.into(), &mut table).unwrap().unwrap();
            game.player.inventory = Inventory::starting_at(shot.item.low);
            game.player.inventory.grant(build, LOCAL_PLAYER, &bare, &mut table).unwrap();
            if let Some(died) = died {
                let health = game.player.health;
                game.player.take_damage(build, health, died);
                assert!(!game.player.alive());
            }
            game.on_input(build, &body, &mut table, 1000).unwrap();
            let shots = game.take_shots();
            assert_eq!(shots.len(), usize::from(died != Some(499)), "died at {died:?}");
            assert_eq!(shots.first().and_then(|shot| shot.late), late);
        }
    }

    /// Incendiary Rounds shorten the short and medium range by 5%, for a client's shots and for a bot's weapon.
    #[test]
    fn cleaners_hit_for_less_just_inside_a_range_band() {
        use super::super::practice_targets;
        let build = season3();
        let body = Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body;
        let shot = input::decode(build, &body, LOCAL_PLAYER, None).unwrap().weapon_actions[0].clone();
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        let preset = content::get().loadout(assault).unwrap();
        let bare = content::Loadout { primary: content::LoadoutWeapon { modifiers: Vec::new(), ..preset.primary.clone() }, ..preset.clone() };
        // The M4A1 deals 18 up to 38 m, 16 up to 50 m and 14 up to 300 m.
        for (faction, damage) in [(0, [18., 16., 16., 14., 14.]), (8, [18., 18., 16., 16., 14.])] {
            let mut table = ids();
            let mut game = Gameplay::default();
            game.on_player_ready(build, &table, 0).unwrap();
            game.on_loadout(build, assault.into(), &mut table).unwrap().unwrap();
            game.player.applied = Some(Applied { faction, ability: Id::NULL, character: None });
            game.player.inventory = Inventory::starting_at(shot.item.low);
            game.player.inventory.grant(build, LOCAL_PLAYER, &bare, &mut table).unwrap();
            let held = crate::game::bots::held_weapon(build, &game.player, 1000).unwrap();
            game.on_input(build, &body, &mut table, 1000).unwrap();
            let shots = game.take_shots();
            for bonus in [shots[0].bonus, held.bonus] {
                let dealt = [36., 37., 47., 49., 299.].map(|range|
                    practice_targets::damage(&build.combat.weapons[&shot.item_type], bonus, range, content::TargetPart::Body));
                assert_eq!(dealt, damage, "faction {faction}");
            }
        }
    }

    /// A lost packet holds up only the actions behind it, while movement in datagrams goes on. The checks must take
    /// these rounds as they do when the whole input stops for that long.
    #[test]
    fn rounds_held_up_behind_newer_movement_count_like_those_after_a_pause() {
        let build = season3();
        let body = Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body;
        let batch = input::decode(build, &body, LOCAL_PLAYER, None).unwrap();
        let (shot, own) = (&batch.weapon_actions[0], batch.newest(None).unwrap());
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        let preset = content::get().loadout(assault).unwrap();
        let bare = content::Loadout { primary: content::LoadoutWeapon { modifiers: Vec::new(), ..preset.primary.clone() }, ..preset.clone() };
        let weapon = &build.combat.weapons[&shot.item_type];
        // (in a packet, how far the movement is ahead, held up)
        for (packet, ahead, held) in [(true, 211, 211), (false, 211, 0), (true, 0, 0), (true, -50, 0), (true, 60_000, 0)] {
            let mut table = ids();
            let mut game = Gameplay::default();
            game.on_player_ready(build, &table, 0).unwrap();
            game.on_loadout(build, assault.into(), &mut table).unwrap().unwrap();
            game.player.inventory = Inventory::starting_at(shot.item.low);
            game.player.inventory.grant(build, LOCAL_PLAYER, &bare, &mut table).unwrap();
            let now = 10_000;
            for step in (0..=30).rev() {
                let clock = own.clock + ahead - step * 11;
                game.shot_budget.arrive(now - step as u64 * 11);
                game.player.arrivals.record(now - step as u64 * 11, clock);
                game.player.input = Some(input::Checkpoint { sequence: own.sequence + 20 - step as i32, clock });
            }
            // The last round before the loss.
            assert!(game.shot_budget.take(weapon, crate::build::CombatBonus::default(), 1, now - 211));
            assert_eq!(game.player.arrivals.jitter(), 0);
            let input = game.player.input;
            game.on_input_opts(build, &body, &mut table, now, true, packet).unwrap();
            assert_eq!(game.player.input, input, "the movement stays the newer one");
            let shots = game.take_shots();
            assert_eq!((shots.len(), shots[0].held), (1, held), "packet {packet}, {ahead} ms");
            assert_eq!(game.shot_budget.take(weapon, crate::build::CombatBonus::default(), 3, now), held > 0, "the rest of the burst");
            assert_eq!(game.player.arrivals.jitter(), held, "a delay spike widens the rewind");
        }
    }

    #[test]
    fn owned_weapon_input_updates_ammunition_once_without_replaying_its_effects() {
        let body = Message::parse(&fixture!("season2-m4a1-shot-input")).unwrap().body;
        let batch = input::decode(season2(), &body, LOCAL_PLAYER, None).unwrap();
        assert!(!batch.weapon_actions.is_empty());
        let mut table = ids();
        let mut practice = Gameplay::default();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let previous_ids = table.next_index();
        let reply = step(&mut practice, season2(), &body, &mut table, 4000).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [[14; TARGETS].as_slice(), &[33, 14]].concat()); // The first tick sends the targets' health.
        assert_eq!(table.next_index(), previous_ids, "hit IDs are not needed for local ammo replication");
        let before = practice.clone();
        assert!(step(&mut practice, season2(), &body, &mut table, 4100).unwrap().is_none());
        assert_eq!(practice, before);
    }

    /// A Season 3 client with a clip below zero fires without end and cannot reload; it needs the server's count.
    #[test]
    fn a_client_with_an_impossible_clip_gets_the_servers_ammunition_back() {
        use super::super::actions::AmmoOperation;
        let body = Message::parse(&fixture!("season2-m4a1-shot-input")).unwrap().body;
        let mut action = input::decode(season2(), &body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
        let mut table = ids();
        let mut practice = playing();
        practice.on_loadout(season3(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        practice.player.health = 100.;
        let before = practice.player.inventory.held_weapon().unwrap();
        (action.item, action.item_type) = (before.item, before.item_type);
        let mut fire = |practice: &mut Gameplay, clip: i32, now: u64| {
            action.echo.sequence += 1;
            action.ammo_operations = Some(vec![AmmoOperation { kind: 5, counter: 0, clip: Some(clip), reserve: None }]);
            let moment = Moment { server_clock: now, clock: now, raw_clock: now as i64, held: 0, acted_at: [0.; 3] };
            practice.on_weapon_action(season3(), &action, &mut table, moment).1
        };
        assert!(fire(&mut practice, -1, 1000));
        assert_eq!(practice.player.inventory.held_weapon().unwrap(), before, "a refused round spends nothing");
        assert_eq!(practice.refused_ammo.len(), 1);
        assert!(!fire(&mut practice, -1, 1100), "the correction is still on its way");
        assert!(fire(&mut practice, -1, 1000 + AMMO_CORRECTION_MS), "it is repeated for a client that goes on");
        assert!(!fire(&mut practice, before.ammo.clip - 1, 3000), "an accepted round needs no snapshot");
        assert_eq!(practice.refused_ammo.len(), 2);
    }

    #[test]
    fn a_granted_aegis_selection_and_return_to_the_rifle_are_confirmed_once() {
        let mut practice = Gameplay::default();
        let mut table = ids();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let phantoms = content::get().faction(8).unwrap();
        practice.player.inventory.grant_skills(season2(), LOCAL_PLAYER, items::MAG_BARRIER, phantoms.ultimate, &mut table);
        let captured = Message::parse(&fixture!("season2-aegis-equip-input")).unwrap();
        let batch = input::decode(season2(), &captured.body, LOCAL_PLAYER, None).unwrap();
        let request = &batch.equip_requests[0];
        assert_eq!((request.item_type, request.slot, request.counter), (phantoms.ultimate, 4, 8));
        let reply = step(&mut practice, season2(), &captured.body, &mut table, 100).unwrap().unwrap();
        assert!(opcodes(&reply).contains(&season2().events.inventory_equip));
        assert!(step(&mut practice, season2(), &captured.body, &mut table, 101).unwrap().is_none());
        let mut foreign = request.clone();
        foreign.item = Id::NULL;
        assert!(!practice.player.inventory.accepts(&foreign));
        let mut foreign = request.clone();
        foreign.item_type = items::MAG_BARRIER;
        assert!(!practice.player.inventory.accepts(&foreign));
        let mut foreign = request.clone();
        foreign.slot = 3;
        assert!(!practice.player.inventory.accepts(&foreign));
        let returned = Message::parse(&fixture!("season2-aegis-return-weapon-input")).unwrap();
        let reply = step(&mut practice, season2(), &returned.body, &mut table, 5000).unwrap().unwrap();
        assert!(opcodes(&reply).contains(&season2().events.inventory_equip));
        assert!(!opcodes(&reply).contains(&34), "there is no tracked skill to stop");
        assert!(step(&mut practice, season2(), &returned.body, &mut table, 5001).unwrap().is_none());
        practice.player.inventory.grant_skills(season2(), LOCAL_PLAYER, items::MAG_BARRIER, phantoms.ultimate, &mut table);
        assert!(!practice.player.inventory.accepts(request), "replaced skill instances cannot be selected");
    }

    #[test]
    fn aegis_return_to_weapon_stops_only_the_owned_active_instance_once() {
        let mut practice = Gameplay::default();
        let mut table = ids();
        let start = Message::parse(&fixture!("season2-aegis-skill-start")).unwrap();
        let mut request = StartRequest::parse(&start.body, LOCAL_PLAYER).unwrap();
        assert!(practice.player.on_skill_start(season2(), &request, &mut table, 0).is_none());
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        assert!(practice.player.on_skill_start(season2(), &request, &mut table, 0).is_none(), "Aegis was not granted");
        let phantoms = content::get().faction(8).unwrap();
        practice.player.inventory.grant_skills(season2(), LOCAL_PLAYER, items::MAG_BARRIER, phantoms.ultimate, &mut table);
        let reply = practice.player.on_skill_start(season2(), &request, &mut table, 0).unwrap();
        assert_eq!(opcodes(&reply), [23, 37, 23, 37],
            "start the dome graph without creating a second object beside its local prediction");
        link_aegis_prediction(&mut practice, season2(), &mut table);
        let skill = practice.player.abilities.equipped.unwrap();
        assert!(practice.player.on_skill_start(season2(), &request, &mut table, 1).is_none());
        let selected = Message::parse(&fixture!("season2-aegis-equip-input")).unwrap();
        let reply = step(&mut practice, season2(), &selected.body, &mut table, 100).unwrap().unwrap();
        assert!(!opcodes(&reply).contains(&34), "equipping Aegis does not cancel it");
        assert_eq!(practice.player.abilities.equipped.map(|skill| skill.instance), Some(skill.instance));
        let returned = Message::parse(&fixture!("season2-aegis-return-weapon-input")).unwrap();
        let reply = step(&mut practice, season2(), &returned.body, &mut table, 5000).unwrap().unwrap();
        let frames = messages(&reply);
        let equip = frames.iter().position(|frame| frame.opcode == season2().events.inventory_equip).unwrap();
        assert!(frames[..equip].iter().any(|frame| frame.opcode == 398), "a weapon change removes the dome at once");
        let stop = messages(&skill.stop(LOCAL_PLAYER, &table, season2()));
        assert!(frames.windows(stop.len()).position(|window| window == stop).unwrap() < equip);
        assert!(practice.player.abilities.equipped.is_none());
        assert!(step(&mut practice, season2(), &returned.body, &mut table, 5001).unwrap().is_none());
        let late = skills::ObjectRequest::parse(season2(), &fixture!("season2-aegis-object-request-raw"), LOCAL_PLAYER).unwrap();
        let count = table.next_index();
        assert!(practice.player.on_skill_object(season2(), &late, &mut table).is_err(), "an ended use cannot create another object");
        assert_eq!(table.next_index(), count);
        assert!(practice.player.on_skill_start(season2(), &request, &mut table, 5002).is_none(), "finished instances cannot be replayed");
        assert_eq!(practice.player.abilities.ultra_refill.map(|refill| (refill.item, refill.at)), Some((skill.item, 6000)));
        assert_eq!(opcodes(&step(&mut practice, season2(), &returned.body, &mut table, 6000).unwrap().unwrap()), [14]);
        request.instance.low += 1;
        request.instance.high = LOCAL_PLAYER.high;
        assert!(practice.player.on_skill_start(season2(), &request, &mut table, 10_001).is_none(), "client cannot reserve server IDs");
        request.instance.high = skill.instance.high;
        assert!(practice.player.on_skill_start(season2(), &request, &mut table, 10_001).is_some(), "a subsequent use gets its own instance");
        link_aegis_prediction(&mut practice, season2(), &mut table);
        let reply = practice.player.on_respawn(season2(), &mut table, 0).unwrap();
        assert_eq!(opcodes(&reply), [398, 34, 14]);
        assert!(practice.player.abilities.equipped.is_none());
    }

    #[test]
    fn both_builds_end_aegis_after_fifteen_seconds_and_refill_once_in_practice() {
        let frame = Message::parse(&fixture!("season2-aegis-skill-start")).unwrap();
        let request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        for (build, input) in [(season2(), fixture!("season2-aegis-equip-input")),
                               (season3(), fixture!("season3-locomotion-input"))] {
            let receipts: Vec<_> = build.events.input_receipt.into_iter().collect();
            let mut practice = Gameplay::default();
            let mut table = ids();
            practice.on_player_ready(build, &table, 0).unwrap();
            practice.on_loadout(build, Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
            practice.player.inventory.grant_skills(build, LOCAL_PLAYER, items::MAG_BARRIER, content::get().faction(8).unwrap().ultimate, &mut table);
            practice.player.on_skill_start(build, &request, &mut table, 1000).unwrap();
            link_aegis_prediction(&mut practice, build, &mut table);
            let body = Message::parse(&input).unwrap().body;
            step(&mut practice, build, &body, &mut table, 15_999).unwrap();
            assert!(practice.player.abilities.equipped.is_some());
            let reply = step(&mut practice, build, &body, &mut table, 16_000).unwrap().unwrap();
            assert!(opcodes(&reply).contains(&build.events.skill_stop));
            assert!(!opcodes(&reply).contains(&build.events.object_removal), "the dome waits for the break effect");
            assert!(practice.player.abilities.equipped.is_none());
            let before = practice.clone();
            assert_eq!(opcodes(&step(&mut practice, build, &body, &mut table, 16_001).unwrap().unwrap_or_default()), receipts);
            assert_eq!(practice, before);
            assert!(practice.player.on_skill_start(build, &request, &mut table, 16_999).is_none());
            assert_eq!(opcodes(&step(&mut practice, build, &body, &mut table, 16_999).unwrap().unwrap_or_default()), receipts);
            let reply = step(&mut practice, build, &body, &mut table, 17_000).unwrap().unwrap();
            assert_eq!(opcodes(&reply), [vec![build.events.object_removal, build.events.health_snapshot], receipts.clone()].concat(),
                "without a weapon change the dome goes after the removal delay");
            assert!(practice.player.abilities.ultra_refill.is_none());
            assert_eq!(opcodes(&step(&mut practice, build, &body, &mut table, 17_001).unwrap().unwrap_or_default()), receipts);

        }
    }

    #[test]
    fn blocked_deployment_put_away_reconciles_only_the_owned_charge_once() {
        let build = season3();
        let body = Message::parse(&fixture!("season3-blocked-deployment-put-away")).unwrap().body;
        let batch = input::decode(build, &body, LOCAL_PLAYER, None).unwrap();
        assert!(batch.throws.is_empty());
        let request = &batch.equip_requests[0];
        assert_eq!((request.action, request.slot), (3, 9));
        for cooldown in [false, true] {
            let mut game = Gameplay::default();
            let mut table = ids();
            game.on_player_ready(build, &table, 0).unwrap();
            game.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap();
            game.player.inventory = Inventory::starting_at(request.item.low);
            let faction = content::get().faction(7).unwrap();
            game.player.inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[1], faction.ultimate, &mut table);
            game.player.abilities = super::super::abilities::Abilities::new(None);
            if cooldown { game.player.abilities.deployment_refill = Some((request.item, 30_000)); }
            let expected = super::super::inventory::ammo_snapshot(build, LOCAL_PLAYER,
                &[(request.item, content::Ammo { clip: i32::from(!cooldown), reserve: 0 })], &table);
            let reply = game.on_input(build, &body, &mut table, 1000).unwrap().unwrap();
            assert!(reply.windows(expected.len()).any(|bytes| bytes == expected));
            assert!(game.player.abilities.deployment.is_none());
            assert_eq!(game.player.abilities.deployment_refill.is_some(), cooldown);
            let reply = game.on_input(build, &body, &mut table, 1001).unwrap().unwrap_or_default();
            assert!(!opcodes(&reply).contains(&build.events.health_snapshot), "retransmissions do not restore another charge");
        }
    }

    /// The client refuses an ultimate whose weapon is empty, so every way one ends has to refill it.
    #[test]
    fn an_ended_ultimate_gets_its_ammunition_back() {
        let build = season3();
        let mut game = Gameplay::default();
        let mut table = ids();
        game.on_player_ready(build, &table, 0).unwrap();
        game.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
        let echelon = content::get().faction(4).unwrap();
        let player = &mut game.player;
        player.inventory.grant_skills(build, LOCAL_PLAYER, echelon.abilities[0], echelon.ultimate, &mut table);
        let item = player.inventory.ammunition()[2].0;
        let Some(content::Mechanic::EquippedTimed(timed)) = content::get().ability(echelon.ultimate).unwrap().mechanic else { panic!("Sonar Goggles") };
        let full = super::super::inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(item, content::Ammo { clip: 10, reserve: 40 })], &table);
        let refills = |frames: Vec<u8>| frames.windows(full.len()).any(|bytes| bytes == full);
        let running = Id { low: 0x350, ..LOCAL_PLAYER };
        super::super::events::announce(build, &mut table, &[running]);
        let used = || Some(super::super::skills::EquippedSkill::accepted(item, running, timed, 0, Id::NULL));
        player.abilities.equipped = used();
        assert!(refills(player.abilities.finish_ultimate(build, &table, 10_000, false, &mut player.inventory)), "it ran out");
        player.abilities.equipped = used();
        assert!(refills(player.abilities.stop_ultimate(build, &mut player.inventory, &table)), "its user died");
    }

    #[test]
    fn rapid_practice_reuse_cancels_rejected_predictions_and_accepts_ready_starts_without_an_input_tick() {
        let start = Message::parse(&fixture!("season2-aegis-skill-start")).unwrap();
        for build in [season2(), season3()] {
            let mut request = StartRequest::parse(&start.body, LOCAL_PLAYER).unwrap();
            let mut practice = Gameplay::default();
            let mut table = ids();
            practice.on_player_ready(build, &table, 0).unwrap();
            practice.on_loadout(build, Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
            practice.player.inventory.grant_skills(build, LOCAL_PLAYER, items::MAG_BARRIER, content::get().faction(8).unwrap().ultimate, &mut table);
            practice.player.on_skill_start(build, &request, &mut table, 0).unwrap();
            let active = practice.player.abilities.equipped;
            request.instance.low += 1;
            let stop = build.events.skill_stop;
            let reply = practice.player.on_skill_start(build, &request, &mut table, 100).unwrap();
            assert_eq!(opcodes(&reply), [build.events.id_table, stop]);
            assert_eq!(practice.player.abilities.equipped, active, "a rejected new prediction cannot replace the active graph");
            practice.player.abilities.finish_ultimate(build, &table, 1000, true, &mut practice.player.inventory);
            request.instance.low += 1;
            let reply = practice.player.on_skill_start(build, &request, &mut table, 1999).unwrap();
            assert_eq!(opcodes(&reply), [build.events.id_table, stop]);
            assert!(practice.player.abilities.equipped.is_none());
            assert!(practice.player.abilities.ultra_refill.is_some());
            request.instance.low += 1;
            let reply = practice.player.on_skill_start(build, &request, &mut table, 2000).unwrap();
            let expected = vec![build.events.id_table, build.events.health_snapshot, build.events.skill_start,
                build.events.id_table, build.events.skill_start];
            assert_eq!(opcodes(&reply), expected);
            assert_eq!(practice.player.abilities.equipped.unwrap().instance, request.instance);
            assert!(practice.player.abilities.ultra_refill.is_none());
            assert!(practice.player.on_skill_start(build, &request, &mut table, 2001).is_none(), "duplicate packets cannot restart a graph");
        }
    }

    #[test]
    fn a_recorded_match_keeps_every_view_direction_once() {
        use super::super::bots::record::{self, Record};
        use super::super::recording::{Look, yaw_steps};
        let build = season3();
        let mut game = playing();
        let mut table = ids();
        game.looks = Some(Vec::new());
        let record = |sequence: i32| Record { sequence, clock: 1000 + 7 * sequence as u64, stick: [0; 4], heading: 0.1 * sequence as f32, pitch: -100 * sequence as i16,
            offset: [0.; 3], state: 0, actions: Vec::new() };
        for sequences in [10..13, 11..15] {
            let body = record::batch(build, &sequences.map(record).collect::<Vec<_>>(), &game.player.inventory);
            game.on_input(build, &body, &mut table, 1000).unwrap();
        }
        let expected: Vec<Look> = (10..15).map(|sequence| Look { clock: 1000 + 7 * i64::from(sequence), yaw: yaw_steps(0.1 * sequence as f32), pitch: -100 * sequence as i16 }).collect();
        let looks = game.looks.unwrap();
        assert_eq!(looks.iter().map(|look| (look.clock, look.pitch)).collect::<Vec<_>>(), expected.iter().map(|look| (look.clock, look.pitch)).collect::<Vec<_>>());
        assert!(looks.iter().zip(&expected).all(|(look, expected)| look.yaw.abs_diff(expected.yaw) <= 1));
        assert_eq!(game.player.pitch, -1400);
    }

    #[test]
    fn a_moving_firebomb_uses_the_pose_at_the_throw_record() {
        use super::super::bots::record::{self, Action, BotThrow, Record};
        let build = season3();
        let frame = Message::parse(&fixture!("season3-firebomb-throw-input")).unwrap();
        let request = input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        for (throw_x, expected_x) in [(2., 2.), (100., 0.)] {
            let mut game = playing();
            let mut table = ids();
            game.player.position.position = [10., 4., 20.];
            game.player.origin = game.player.position.position;
            game.player.inventory = Inventory::starting_at(request.item.low);
            let faction = content::get().faction(0).unwrap();
            game.player.inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[1], faction.ultimate, &mut table);
            let records = [
                Record { sequence: 10, clock: 1000, stick: [0; 4], heading: 0., pitch: 0,
                    offset: [throw_x, 0., 0.], state: 0, actions: vec![Action::Throw(BotThrow {
                        sequence: request.echo.sequence, item: request.item, object_ids: request.object_ids,
                        origin: request.origin, direction: request.direction, landing: request.end.position,
                        landing_rotation: request.landing_rotation, normal: request.end.normal, started_at: request.started_at,
                        fuse_ms: request.fuse_ms, flight_ms: request.end.elapsed_ms, variant: request.variant, counter: request.counter,
                    })] },
                Record { sequence: 11, clock: 1016, stick: [0; 4], heading: 0., pitch: 0,
                    offset: [3., 0., 0.], state: 0, actions: Vec::new() },
            ];
            let body = record::batch(build, &records, &game.player.inventory);
            game.on_input(build, &body, &mut table, 1000).unwrap();
            let grenade = game.player.abilities.grenades[0].grenade;
            assert_eq!(grenade.position(), [10. + expected_x, 4., 20.]);
            assert_eq!(game.player.position.position, [13., 4., 20.], "the later movement is still processed");
        }
    }

    #[test]
    fn season2_frag_is_handed_over_once_and_replenished_after_five_seconds() {
        let mut practice = Gameplay::default();
        let mut table = ids();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let frame = Message::parse(&fixture!("season2-frag-throw-input")).unwrap();
        let reply = step(&mut practice, season2(), &frame.body, &mut table, 100).unwrap().unwrap();
        assert!(opcodes(&reply).contains(&543));
        assert!(!opcodes(&reply).contains(&37));
        assert_eq!(practice.player.abilities.grenades.len(), 1);
        assert_eq!(practice.player.abilities.gadget_refill_at, Some(5100));
        let frag = practice.player.abilities.grenades[0].clone();
        assert_eq!((frag.grenade.handover_at, frag.grenade.explode_at), (1001, 3594));
        let repeated = Message::parse(&fixture!("season2-frag-throw-retransmit-input")).unwrap();
        step(&mut practice, season2(), &repeated.body, &mut table, 101).unwrap();
        assert_eq!(practice.player.abilities.grenades, [frag], "a retransmitted throw must not consume another grenade");
        assert_eq!(practice.player.abilities.gadget_refill_at, Some(5100));
        assert!(step(&mut practice, season2(), &repeated.body, &mut table, 1000).unwrap().is_none());
        assert_eq!(opcodes(&step(&mut practice, season2(), &repeated.body, &mut table, 1001).unwrap().unwrap()), [23, 37]);
        assert_eq!(practice.player.abilities.grenades.len(), 1);
        assert!(step(&mut practice, season2(), &repeated.body, &mut table, 5099).unwrap().is_none());
        assert_eq!(opcodes(&step(&mut practice, season2(), &repeated.body, &mut table, 5100).unwrap().unwrap()), [14]);
        assert!(step(&mut practice, season2(), &repeated.body, &mut table, 5101).unwrap().is_none());
        let mut unarmed = playing();
        let reply = step(&mut unarmed, season2(), &frame.body, &mut ids(), 100).unwrap().unwrap();
        assert!(!opcodes(&reply).contains(&543) && unarmed.player.abilities.grenades.is_empty());
    }

    #[test]
    fn practice_accepts_a_grenade_the_client_resupplied_before_the_server_did() {
        let mut practice = Gameplay::default();
        let mut table = ids();
        practice.on_player_ready(season3(), &table, 0).unwrap();
        practice.on_loadout(season3(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        step(&mut practice, season3(), &frame.body, &mut table, 100).unwrap();
        // The next throw, before the server's own resupply is due.
        let mut next = practice.player.abilities.grenades[0].request.clone();
        next.echo.sequence += 1;
        next.object_ids = [Id { low: 0x9999, high: 1 }, Id::NULL]; // Each throw names a new object.
        let player = &mut practice.player;
        assert!(player.abilities.gadget_refill_at.is_some_and(|at| at > 4000));
        player.abilities.on_throws(season3(), &mut player.inventory, &[next], &mut table, 4000, 4000, [0.; 3]);
        assert_eq!(player.abilities.take_refused_throw(), None);
        assert_eq!(player.abilities.grenades.len(), 2);
    }

    #[test]
    fn a_refused_throw_corrects_the_clients_gadget_count_once() {
        let mut practice = Gameplay::default();
        let mut table = ids();
        practice.on_player_ready(season3(), &table, 0).unwrap();
        practice.on_loadout(season3(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        step(&mut practice, season3(), &frame.body, &mut table, 100).unwrap();
        let mut next = practice.player.abilities.grenades[0].request.clone();
        next.echo.sequence += 1;
        next.object_ids = [Id { low: 0x9999, high: 1 }, Id::NULL];
        let player = &mut practice.player;
        player.abilities.set_refill(None); // A match: no second grenade until the server grants one.
        let correction = player.inventory.gadget_snapshot(season3(), LOCAL_PLAYER, &table);
        let throws = [next];
        assert_eq!(player.abilities.on_throws(season3(), &mut player.inventory, &throws, &mut table, 4000, 4000, [0.; 3]), correction);
        assert!(!correction.is_empty() && player.abilities.take_refused_throw().is_some());
        assert!(player.abilities.on_throws(season3(), &mut player.inventory, &throws, &mut table, 4001, 4001, [0.; 3]).is_empty());
    }

    #[test]
    fn season3_owned_frag_is_confirmed_once_and_replenished_after_the_practice_delay() {
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let mut practice = Gameplay::default();
        let mut table = ids();
        practice.on_player_ready(season3(), &table, 0).unwrap();
        practice.on_loadout(season3(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let reply = step(&mut practice, season3(), &frame.body, &mut table, 100).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [[17; TARGETS].as_slice(), &[4, 36, 26, 547]].concat()); // The first tick sends the targets' health.
        let state = practice.clone();
        assert_eq!(opcodes(&step(&mut practice, season3(), &frame.body, &mut table, 101).unwrap().unwrap_or_default()), [4]);
        assert_eq!(practice, state, "retransmissions neither consume twice nor postpone resupply");
        let frag = practice.player.abilities.grenades[0].clone();
        assert!(frag.grenade.handover_at < frag.grenade.explode_at && frag.grenade.explode_at < 5099);
        assert_eq!(opcodes(&step(&mut practice, season3(), &frame.body, &mut table, frag.grenade.handover_at - 1).unwrap().unwrap_or_default()), [4]);
        let handover = step(&mut practice, season3(), &frame.body, &mut table, frag.grenade.handover_at).unwrap().unwrap();
        assert_eq!(opcodes(&handover), [26, 40, 4]);
        assert_eq!(practice.player.abilities.grenades.len(), 1);
        assert_eq!(opcodes(&step(&mut practice, season3(), &frame.body, &mut table, frag.grenade.handover_at + 1).unwrap().unwrap_or_default()), [4]);
        assert_eq!(opcodes(&step(&mut practice, season3(), &frame.body, &mut table, frag.grenade.explode_at).unwrap().unwrap_or_default()), [4]);
        assert_eq!(opcodes(&step(&mut practice, season3(), &frame.body, &mut table, 5099).unwrap().unwrap_or_default()), [4]);
        let refill = step(&mut practice, season3(), &frame.body, &mut table, 5100).unwrap().unwrap();
        assert_eq!(opcodes(&refill), [17, 4]);
        assert_eq!(practice.player.abilities.gadget_refill_at, None);
        assert_eq!(opcodes(&step(&mut practice, season3(), &frame.body, &mut table, 5200).unwrap().unwrap_or_default()), [4]);

        let mut unarmed = playing();
        let mut table = ids();
        let reply = step(&mut unarmed, season3(), &frame.body, &mut table, 100).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [4, 36], "unowned objects are not announced or created");
        assert_eq!((unarmed.player.abilities.thrown, unarmed.player.abilities.gadget_refill_at), (None, None));
        assert!(unarmed.player.abilities.grenades.is_empty());
    }

    #[test]
    fn season3_frag_confirmation_accepts_fresh_object_ids_and_changing_throw_counters() {
        let mut practice = Gameplay::default();
        let mut table = ids();
        practice.on_player_ready(season3(), &table, 0).unwrap();
        practice.on_loadout(season3(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        let captures = [fixture!("season3-frag-throw-counter-1"), fixture!("season3-frag-throw-counter-3")];
        for (index, capture) in captures.iter().enumerate() {
            if index != 0 { practice.player.inventory.replenish_gadget(season3(), LOCAL_PLAYER, &table); }
            let frame = Message::parse(capture).unwrap();
            let reply = step(&mut practice, season3(), &frame.body, &mut table, 100 + index as u64).unwrap().unwrap();
            let expected = if index == 0 { [[17; TARGETS].as_slice(), &[4, 36, 26, 547]].concat() } else { vec![4, 36, 26, 547] };
            assert_eq!(opcodes(&reply), expected, "target health is initialized only once");
            let before = practice.clone();
            assert_eq!(opcodes(&step(&mut practice, season3(), &frame.body, &mut table, 200 + index as u64).unwrap().unwrap_or_default()), [4]);
            assert_eq!(practice, before);
        }
        let frame = Message::parse(&captures[1]).unwrap();
        let refill = step(&mut practice, season3(), &frame.body, &mut table, 5101).unwrap().unwrap();
        assert_eq!(opcodes(&refill), [26, 40, 26, 40, 17, 4]);
        assert!(practice.player.abilities.grenades.is_empty());
        assert_eq!(opcodes(&step(&mut practice, season3(), &frame.body, &mut table, 5102).unwrap().unwrap_or_default()), [4]);
    }

    #[test]
    fn season2_barrier_uses_its_native_routes_and_practice_resupply() {
        let frame = Message::parse(&fixture!("season2-barrier-throw-input")).unwrap();
        let mut practice = playing();
        let mut table = ids();
        let ultimate = content::get().faction(1).unwrap().ultimate;
        practice.player.inventory.grant_skills(season2(), LOCAL_PLAYER, items::MAG_BARRIER, ultimate, &mut table);
        let first = step(&mut practice, season2(), &frame.body, &mut table, 100).unwrap().unwrap();
        assert_eq!(opcodes(&first), [33, 23, 14, 23, 543]);
        let before = practice.clone();
        assert!(step(&mut practice, season2(), &frame.body, &mut table, 100).unwrap().is_none());
        assert_eq!(practice, before);
        assert_eq!(opcodes(&step(&mut practice, season2(), &frame.body, &mut table, 200).unwrap().unwrap()), [37, 24]);
        assert_eq!(opcodes(&step(&mut practice, season2(), &frame.body, &mut table, 201).unwrap().unwrap()), [14, 36]);
        assert!(step(&mut practice, season2(), &frame.body, &mut table, 324).unwrap().is_none());
        assert!(step(&mut practice, season2(), &frame.body, &mut table, 325).unwrap().is_none());
        assert_eq!(opcodes(&step(&mut practice, season2(), &frame.body, &mut table, 10_200).unwrap().unwrap()), [76]);
        assert!(step(&mut practice, season2(), &frame.body, &mut table, 10_424).unwrap().is_none());
        assert_eq!(opcodes(&step(&mut practice, season2(), &frame.body, &mut table, 10_425).unwrap().unwrap()), [14]);
        assert!(practice.player.abilities.deployment.is_none() && practice.player.abilities.deployment_refill.is_none());
    }

    #[test]
    fn barrier_uses_require_ownership_and_expire_before_one_cooldown_refill() {
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let mut practice = playing();
        let mut table = ids();
        let phantoms = content::get().faction(1).unwrap();
        practice.player.inventory.grant_skills(season3(), LOCAL_PLAYER, items::MAG_BARRIER, phantoms.ultimate, &mut table);
        let (item, _) = practice.player.inventory.ability().unwrap();
        let raw_id = |id| { let mut w = Writer::default(); w.raw_id(id); w.into_bytes() };
        let (old, new) = (raw_id(request.item), raw_id(item));
        assert_eq!(old.len(), new.len());
        let mut body = frame.body;
        let at = body.windows(old.len()).position(|bytes| bytes == old).unwrap();
        body[at..at + old.len()].copy_from_slice(&new);
        let mut unarmed = playing();
        assert_eq!(opcodes(&step(&mut unarmed, season3(), &body, &mut ids(), 100).unwrap().unwrap()), [4, 36]);
        assert!(unarmed.player.abilities.deployment.is_none());

        let reply = step(&mut practice, season3(), &body, &mut table, 100).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [4, 36, 26, 17, 26, 547]);
        let land = 100 + request.end.elapsed_ms as u64;
        let refill_at = land + 10_000 + ABILITY_REFILL_MS;
        assert_eq!(practice.player.abilities.deployment_refill, Some((item, refill_at)));
        let before = practice.clone();
        assert_eq!(opcodes(&step(&mut practice, season3(), &body, &mut table, 100).unwrap().unwrap_or_default()), [4]);
        assert_eq!(practice, before);
        assert_eq!(opcodes(&step(&mut practice, season3(), &body, &mut table, land).unwrap().unwrap()), [40, 27, 4]);
        assert_eq!(opcodes(&step(&mut practice, season3(), &body, &mut table, land + 1).unwrap().unwrap()), [17, 39, 4]);
        assert_eq!(opcodes(&step(&mut practice, season3(), &body, &mut table, 5099).unwrap().unwrap_or_default()), [4]);
        assert_eq!(opcodes(&step(&mut practice, season3(), &body, &mut table, 5100).unwrap().unwrap_or_default()), [4]);
        assert_eq!(opcodes(&step(&mut practice, season3(), &body, &mut table, 5101).unwrap().unwrap_or_default()), [4]);
        assert_eq!(opcodes(&step(&mut practice, season3(), &body, &mut table, land + 9999).unwrap().unwrap_or_default()), [4]);
        assert_eq!(opcodes(&step(&mut practice, season3(), &body, &mut table, land + 10_000).unwrap().unwrap()), [79, 4]);
        assert!(practice.player.abilities.deployment.is_none());
        assert_eq!(opcodes(&step(&mut practice, season3(), &body, &mut table, refill_at - 1).unwrap().unwrap_or_default()), [4]);
        assert_eq!(opcodes(&step(&mut practice, season3(), &body, &mut table, refill_at).unwrap().unwrap()), [17, 4]);
        assert!(practice.player.abilities.deployment_refill.is_none());
    }

    #[test]
    fn season2_refill_during_the_throw_animation_must_not_replace_the_wall() {
        let captures = messages(&fixture!("season2-barrier-refill-burst"));
        let mut practice = playing();
        let mut table = ids();
        let preset = content::get().loadout(Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap()).unwrap();
        practice.player.inventory.grant(season2(), LOCAL_PLAYER, preset, &mut table).unwrap();
        let ultimate = content::get().faction(1).unwrap().ultimate;
        practice.player.inventory.grant_skills(season2(), LOCAL_PLAYER, items::MAG_BARRIER, ultimate, &mut table);
        let mut entity = None;
        let mut confirmations = 0;
        for (index, frame) in captures.iter().enumerate() {
            let batch = input::decode(season2(), &frame.body, LOCAL_PLAYER, None).unwrap();
            assert_eq!(batch.throws[0].counter, 9 + index as u8);
            let reply = step(&mut practice, season2(), &frame.body, &mut table, 1000 + 245 * index as u64).unwrap().unwrap();
            let current = practice.player.abilities.deployment.unwrap().entity;
            assert_eq!(current, *entity.get_or_insert(current), "the same animation must not repeatedly replace the wall");
            let sent = opcodes(&reply);
            confirmations += sent.iter().filter(|&&op| op == season2().events.throw_confirmation).count();
            assert!(!sent.contains(&season2().events.remove_entity));
        }
        assert_eq!(confirmations, 1);
        let refill_at = practice.player.abilities.deployment_refill.unwrap().1;
        let last = &captures.last().unwrap().body;
        assert_eq!(opcodes(&step(&mut practice, season2(), last, &mut table, refill_at - 225).unwrap().unwrap()), [76]);
        assert!(step(&mut practice, season2(), last, &mut table, refill_at - 1).unwrap().is_none());
        assert_eq!(opcodes(&step(&mut practice, season2(), last, &mut table, refill_at).unwrap().unwrap()), [14]);
        assert!(practice.player.abilities.deployment.is_none(), "late retries must not create another wall after refill");
    }

    #[test]
    fn invalid_fuses_do_not_consume_a_grenade() {
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let mut request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let mut inventory = Inventory::default();
        let preset = content::get().loadout(Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap()).unwrap();
        inventory.grant(season3(), LOCAL_PLAYER, preset, &mut ids()).unwrap();
        let before = inventory.clone();
        for fuse in [-1, 3501, i64::MAX] {
            request.fuse_ms = fuse;
            assert!(inventory.consume_throw(&request).is_none());
            assert_eq!(inventory, before);
        }
        request.fuse_ms = 3500;
        assert!(inventory.consume_throw(&request).is_some());
    }

    #[test]
    fn captured_reload_updates_ammo_once_and_rejects_ungranted_weapon_actions() {
        let mut practice = Gameplay::default();
        let mut table = ids();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        practice.on_loadout(season2(), assault.into(), &mut table).unwrap().unwrap();
        // The captures come from a bare M4A1 (30 rounds) as the first granted instance.
        let preset = content::get().loadout(assault).unwrap();
        let bare = content::Loadout {
            primary: content::LoadoutWeapon { modifiers: Vec::new(), ..preset.primary.clone() },
            ..preset.clone()
        };
        practice.player.inventory = Inventory::default();
        practice.player.inventory.grant(season2(), LOCAL_PLAYER, &bare, &mut table).unwrap();
        for captured in [fixture!("season2-m4a1-shot-input"), fixture!("season2-m4a1-reload-start-input"),
                         fixture!("season2-m4a1-reload-complete-input")] {
            let frame = Message::parse(&captured).unwrap();
            let reply = step(&mut practice, season2(), &frame.body, &mut table, 200).unwrap().unwrap();
            assert!(opcodes(&reply).contains(&14), "accepted ammunition changes need a snapshot");
            assert!(!opcodes(&reply).contains(&541), "local weapon effects must not be replayed");
            let before = practice.clone();
            assert!(step(&mut practice, season2(), &frame.body, &mut table, 201).unwrap().is_none());
            assert_eq!(practice, before);
        }
        let snapshot = Message::parse(&practice.player.inventory.snapshot(season2(), LOCAL_PLAYER, &table)).unwrap();
        let mut r = Reader::new(&snapshot.body);
        assert_eq!(r.uint().unwrap(), table.index(LOCAL_PLAYER).unwrap());
        assert_eq!((r.byte().unwrap(), r.u64().unwrap()), (2, 0x400000));
        assert_eq!(r.uint().unwrap(), 2);
        r.uint().unwrap(); assert_eq!(r.int().unwrap(), 30);
        r.uint().unwrap(); assert_eq!(r.int().unwrap(), 15);
        assert_eq!(r.uint().unwrap(), 2);
        r.uint().unwrap(); assert_eq!(r.int().unwrap(), 120, "Gameplay replenishes the reserve after reloading");
        r.uint().unwrap(); assert_eq!(r.int().unwrap(), 60);
        assert_eq!(r.uint().unwrap(), 0);
        r.finish().unwrap();
        // An old manual diagnostic instance is not owned by this fresh session.
        let foreign = Message::parse(&fixture!("season2-weapon-input-two-projectiles")).unwrap();
        let before_inventory = practice.player.inventory.clone();
        let reply = step(&mut practice, season2(), &foreign.body, &mut table, 202).unwrap().unwrap_or_default();
        assert!(!opcodes(&reply).contains(&541) && !opcodes(&reply).contains(&14));
        assert_eq!(practice.player.inventory, before_inventory);
    }

    #[test]
    fn ready_initializes_vitals_before_entering_the_world() {
        for build in all() {
            let mut practice = Gameplay::default();
            let reply = practice.on_player_ready(build, &ids(), 199).unwrap();
            let mut expected = vec![build.events.health_snapshot];
            expected.push(build.events.health_snapshot);
            let event = &messages(&reply)[1];
            let mut r = Reader::new(&event.body);
            assert_eq!(r.uint().unwrap(), 1, "local player table index");
            assert_eq!(r.byte().unwrap(), 2);
            assert_eq!(r.u64().unwrap(), 0x20);
            assert_eq!(r.int().unwrap(), build.practice.initial_stamina);
            r.finish().unwrap();
            if !build.practice.mutex_layers.is_empty() {
                expected.push(build.events.generic_command);
            }
            if !build.practice.navmesh_states.is_empty() {
                expected.push(build.events.navmesh_sync);
            }
            expected.extend([build.events.enter_world, build.events.game_mode_state]);
            assert_eq!(opcodes(&reply), expected);
            let expected = if build.codec == Codec::Season2 { vec![1, 2, 16, 0, 200, 1, 0] }
                else { vec![1, 2, 16, 142, 3, 200, 1, 0] };
            assert_eq!(body(&reply), expected);
            assert_eq!(practice.player.input, None);
            assert!(practice.on_player_ready(build, &ids(), 200).is_none());
        }
    }

    #[test]
    fn selection_starts_only_a_ready_practice_once() {
        for build in all() {
            let mut practice = Gameplay::default();
            let selected = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
            assert!(practice.on_loadout(build, selected.into(), &mut ids()).unwrap().is_none());
            assert_eq!(practice.player.loadout, None);
            practice.on_player_ready(build, &ids(), 199).unwrap();
            assert!(practice.on_loadout(build, Id { low: 42, high: 7 }.into(), &mut ids()).is_err());
            assert_eq!(practice.player.loadout, None, "unknown loadouts cannot start gameplay");
            let reply = practice.on_loadout(build, selected.into(), &mut ids()).unwrap().unwrap();
            let sent = opcodes(&reply);
            assert_eq!(sent[..2], [build.events.match_info, build.events.game_mode_state]);
            assert!(sent.contains(&build.events.exit_afterlife));
            assert!(sent.contains(&build.events.inventory_add));
            if !build.practice.range_targets.is_empty() {
                assert!(sent.contains(&build.events.object_state));
            }
            assert!(sent.contains(&build.events.skill_start));
            let start = messages(&reply).pop().unwrap();
            assert_eq!(start.opcode, build.events.skill_start);
            assert_eq!(practice.player.loadout, Some(selected.into()));
            assert!(practice.on_loadout(build, selected.into(), &mut ids()).unwrap().is_none());
            assert!(practice.on_loadout(build, Id { low: 43, high: 7 }.into(), &mut ids()).is_err());
        }
    }

    #[test]
    fn the_chosen_loadout_replaces_the_one_confirmed_when_the_menu_opened() {
        let mut practice = Gameplay::default();
        let mut table = ids();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        let smg = Id::from_guid("EC556D615F737E320003002F9517F25E").unwrap();
        // Live: the client confirmed Assault when the menu opened, then the player's MP5.
        practice.on_loadout(season2(), assault.into(), &mut table).unwrap().unwrap();
        let reply = practice.on_loadout(season2(), smg.into(), &mut table).unwrap().unwrap();
        let sent = opcodes(&reply);
        assert_eq!(sent[..7], [23, 533, 533, 533, 536, 536, 536]);
        assert_eq!(sent.iter().filter(|&&opcode| opcode == 534).count(), 11);
        assert_eq!(practice.player.loadout, Some(smg.into()));
        assert!(practice.on_loadout(season2(), smg.into(), &mut table).unwrap().is_none());
    }

    #[test]
    fn a_loadout_changed_during_play_waits_for_the_respawn_when_configured() {
        let mut practice = Gameplay::practice(Settings { loadout_change: LoadoutChange::Respawn, ..Settings::default() }, HashMap::new());
        let mut table = ids();
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        let smg = Id::from_guid("EC556D615F737E320003002F9517F25E").unwrap();
        assert!(practice.on_respawn_loadout(season2(), smg.into(), &mut table, 0).unwrap().is_none());
        assert_eq!(practice.player.respawn_loadout, None, "only a running session can change its loadout");
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), assault.into(), &mut table).unwrap().unwrap();
        assert!(practice.on_respawn_loadout(season2(), smg.into(), &mut table, 0).unwrap().is_none());
        assert_eq!(practice.player.loadout, Some(assault.into()));
        let reply = practice.player.on_respawn(season2(), &mut table, 0).unwrap();
        assert_eq!(opcodes(&reply)[..7], [23, 533, 533, 533, 536, 536, 536]);
        assert_eq!(practice.player.loadout, Some(smg.into()));
        assert!(practice.player.on_respawn(season2(), &mut table, 0).unwrap().is_empty());
        practice.on_respawn_loadout(season2(), assault.into(), &mut table, 0).unwrap();
        practice.on_respawn_loadout(season2(), smg.into(), &mut table, 0).unwrap();
        assert!(practice.player.on_respawn(season2(), &mut table, 0).unwrap().is_empty());
    }

    #[test]
    fn a_loadout_changed_during_play_applies_at_once_by_default() {
        let mut practice = Gameplay::default();
        let mut table = ids();
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        let smg = Id::from_guid("EC556D615F737E320003002F9517F25E").unwrap();
        practice.on_player_ready(season2(), &table, 0).unwrap();
        practice.on_loadout(season2(), assault.into(), &mut table).unwrap().unwrap();
        let reply = practice.on_respawn_loadout(season2(), smg.into(), &mut table, 0).unwrap().unwrap();
        let sent = opcodes(&reply);
        assert_eq!(sent[..7], [23, 533, 533, 533, 536, 536, 536]);
        assert_eq!(sent.iter().filter(|&&opcode| opcode == 534).count(), 11);
        assert_eq!((practice.player.loadout, practice.player.respawn_loadout), (Some(smg.into()), None));
        assert!(practice.on_respawn_loadout(season2(), smg.into(), &mut table, 0).unwrap().is_none());
    }

    #[test]
    fn saved_custom_loadouts_are_granted_with_their_attachments_on_selection_and_respawn() {
        for build in all() {
            let mut practice = Gameplay::practice(Settings { loadout_change: LoadoutChange::Respawn, ..Settings::default() }, HashMap::new());
            let mut table = ids();
            let mut saved = CustomLoadout::new(&build.custom_loadouts.default);
            let assault = content::get().loadout(Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap()).unwrap();
            saved.loadout.primary.attachments.clone_from(&assault.primary.modifiers);
            practice.player.save_loadout(2, saved);
            practice.on_player_ready(build, &table, 0).unwrap();
            let first = practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
            assert!(opcodes(&first).contains(&build.events.inventory_add));
            let before = practice.player.inventory.clone();
            assert!(practice.on_respawn_loadout(build, LoadoutId::Custom(2), &mut table, 0).unwrap().is_none());
            assert_eq!(practice.player.inventory, before);
            let reply = practice.player.on_respawn(build, &mut table, 0).unwrap();
            assert!(opcodes(&reply).contains(&build.events.inventory_destroy));
            assert_eq!(practice.player.loadout, Some(LoadoutId::Custom(2)));
            assert_ne!(practice.player.inventory, before);
            let ammo = practice.player.inventory.ammunition();
            assert!(ammo.iter().any(|(_, ammo)| ammo.clip == 35), "the saved Quick Mag affects ammunition");
            // Editing the active slot changes its next grant even though the index is unchanged.
            practice.player.save_loadout(2, CustomLoadout::new(&build.custom_loadouts.default));
            assert!(practice.on_respawn_loadout(build, LoadoutId::Custom(2), &mut table, 0).unwrap().is_none());
            assert_eq!(practice.player.respawn_loadout, Some(LoadoutId::Custom(2)));
            practice.player.on_respawn(build, &mut table, 0).unwrap();
            assert!(practice.player.inventory.ammunition().iter().any(|(_, ammo)| ammo.clip == 30));
            let before = practice.clone();
            let mut invalid = CustomLoadout::new(&build.custom_loadouts.default);
            invalid.loadout.primary.item = Id::NULL;
            practice.player.save_loadout(3, invalid);
            assert!(practice.on_loadout(build, LoadoutId::Custom(3), &mut table).is_err());
            assert_eq!(practice.player.inventory, before.player.inventory);
            assert_eq!(practice.player.loadout, before.player.loadout);
        }
    }

    #[test]
    fn native_custom_uid_selection_grants_the_saved_famas_with_its_skin() {
        let build = season3();
        let mut practice = Gameplay::default();
        let mut table = ids();
        let mut saved = CustomLoadout::new(&build.custom_loadouts.default);
        saved.loadout.primary.item = Id::from_guid("F0F399BA62BCC8700002BDDE3A3F63E5").unwrap();
        saved.loadout.primary.attachments = [
            "1C727621623BA03B0002BB9FF0B01F63", // muzzle
            "6ACD23B05FCE7DD10003210DA8CCB4BE", // optic
            "2C75626666476A080004A777F2853A5E", // camo
        ].map(|id| Id::from_guid(id).unwrap()).to_vec();
        practice.player.save_loadout(1, saved.clone());
        practice.on_player_ready(build, &table, 0).unwrap();
        let preset = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        practice.on_loadout(build, preset.into(), &mut table).unwrap().unwrap();
        let before = practice.player.inventory.clone();
        let selection = super::super::loadout::selected(&fixture!("custom-loadout-select-raw"), build.custom_loadouts.count).unwrap();
        let Some(super::super::loadout::Selection::OnRespawn(selected)) = selection else { panic!("native custom choice") };
        let frames = practice.on_respawn_loadout(build, selected, &mut table, 0).unwrap().expect("saved custom loadout applies immediately");
        assert_eq!(practice.player.loadout, Some(LoadoutId::Custom(1)));
        assert_ne!(practice.player.inventory, before);
        assert!(opcodes(&frames).contains(&build.events.inventory_add));
        assert!(opcodes(&frames).contains(&build.events.inventory_destroy));
        assert_eq!(practice.player.loadout_contents, saved.inventory());
        assert!(practice.player.inventory.ammunition().iter().any(|(_, ammo)| ammo.clip == 36 && ammo.reserve == 144));
        for item in &saved.loadout.primary.attachments { assert!(table.index(*item).is_some()); }
    }

    #[test]
    fn saved_acr_with_six_attachments_can_replace_a_preset_and_respawn() {
        let saved: CustomLoadout = serde_json::from_str(include_str!("../../test/fixtures/season3-loadout-acr.json")).unwrap();
        for build in all() {
            for change in [LoadoutChange::Immediate, LoadoutChange::Respawn] {
                let mut practice = Gameplay::practice(Settings { loadout_change: change, ..Settings::default() }, HashMap::new());
                let mut table = ids();
                practice.player.save_loadout(1, saved.clone());
                practice.on_player_ready(build, &table, 0).unwrap();
                practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
                let before = practice.player.inventory.clone();
                let selection = super::super::loadout::selected(&fixture!("custom-loadout-select-raw"), build.custom_loadouts.count).unwrap();
                let Some(super::super::loadout::Selection::OnRespawn(selected)) = selection else { panic!("native custom choice") };
                let changed = practice.on_respawn_loadout(build, selected, &mut table, 200).unwrap();
                if change == LoadoutChange::Respawn {
                    assert!(changed.is_none());
                    assert_eq!(practice.player.inventory, before);
                } else {
                    assert!(changed.is_some());
                }
                practice.respawn(build, content::get().practice_zone.spawn, &mut table, 300).unwrap();
                assert_eq!(practice.player.loadout, Some(LoadoutId::Custom(1)));
                assert_eq!(practice.player.loadout_contents, saved.inventory());
                assert_ne!(practice.player.inventory, before);
                assert!(practice.player.inventory.ammunition().iter().any(|(_, ammo)| *ammo == content::Ammo { clip: 35, reserve: 140 }));
                for weapon in [&saved.loadout.primary, &saved.loadout.secondary] {
                    assert!(table.index(weapon.item).is_some());
                    for item in &weapon.attachments { assert!(table.index(*item).is_some()); }
                }
            }
        }
    }

    #[test]
    fn saved_famas_and_pistol_with_replaced_muzzle_can_be_selected_and_respawned() {
        let saved: CustomLoadout = serde_json::from_str(include_str!("../../test/fixtures/season3-loadout-famas.json")).unwrap();
        for build in all() {
            for change in [LoadoutChange::Immediate, LoadoutChange::Respawn] {
                let mut practice = Gameplay::practice(Settings { loadout_change: change, ..Settings::default() }, HashMap::new());
                let mut table = ids();
                practice.player.save_loadout(0, saved.clone());
                practice.on_player_ready(build, &table, 0).unwrap();
                let preset = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
                practice.on_loadout(build, preset.into(), &mut table).unwrap().unwrap();
                let selected = LoadoutId::Custom(0);
                let mut conflicting = saved.clone();
                conflicting.loadout.secondary.attachments.insert(0, Id::from_guid("6ACD23B05FB814AD00031ECF77EBB332").unwrap());
                practice.player.save_loadout(0, conflicting);
                let inventory = practice.player.inventory.clone();
                assert!(practice.on_loadout(build, selected, &mut table).unwrap_err().to_string().contains("more than one attachment in socket 3"));
                assert_eq!(practice.player.inventory, inventory, "a conflicting grant cannot replace the active weapons");
                practice.player.save_loadout(0, saved.clone());
                let changed = practice.on_respawn_loadout(build, selected, &mut table, 100).unwrap();
                if change == LoadoutChange::Immediate {
                    assert!(opcodes(&changed.unwrap()).contains(&build.events.inventory_add));
                    assert_eq!(practice.player.loadout_contents, saved.inventory());
                } else {
                    assert!(changed.is_none());
                    assert_eq!(practice.player.loadout, Some(preset.into()));
                }
                practice.respawn(build, content::get().practice_zone.spawn, &mut table, 200).unwrap();
                assert_eq!(practice.player.loadout, Some(selected));
                assert_eq!(practice.player.loadout_contents, saved.inventory());
                for weapon in [&saved.loadout.primary, &saved.loadout.secondary] {
                    for item in &weapon.attachments { assert!(table.index(*item).is_some()); }
                }
            }
        }
    }

    #[test]
    fn custom_loadout_changes_and_respawns_remove_the_active_aegis_dome() {
        let saved: CustomLoadout = serde_json::from_str(include_str!("../../test/fixtures/season3-loadout-acr.json")).unwrap();
        let start = Message::parse(&fixture!("season2-aegis-skill-start")).unwrap();
        let request = StartRequest::parse(&start.body, LOCAL_PLAYER).unwrap();
        for build in all() {
            for change in [LoadoutChange::Immediate, LoadoutChange::Respawn] {
                let mut practice = Gameplay::practice(Settings { loadout_change: change, ..Settings::default() }, HashMap::new());
                let mut table = ids();
                practice.player.save_loadout(1, saved.clone());
                practice.on_player_ready(build, &table, 0).unwrap();
                practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
                practice.player.faction = Some((8, items::MAG_BARRIER, 1));
                practice.player.apply_faction(build, &mut table, 10);
                practice.player.on_skill_start(build, &request, &mut table, 100).unwrap();
                link_aegis_prediction(&mut practice, build, &mut table);
                let skill = practice.player.abilities.equipped.unwrap();
                let removal = messages(&skill.remove_object(&table, build));
                let changed = practice.on_respawn_loadout(build, LoadoutId::Custom(1), &mut table, 200).unwrap();
                if change == LoadoutChange::Respawn {
                    assert!(changed.is_none());
                    assert_eq!(practice.player.abilities.equipped, Some(skill));
                } else {
                    let frames = messages(&changed.unwrap());
                    assert_eq!(frames[0], removal[0]);
                    assert_eq!(frames.iter().filter(|frame| frame.opcode == build.events.object_removal).count(), 1);
                    assert!(practice.player.abilities.equipped.is_none());
                }
                let spawn = content::get().practice_zone.spawn;
                let frames = practice.respawn(build, spawn, &mut table, 300).unwrap();
                let frames = messages(&frames);
                if change == LoadoutChange::Respawn {
                    assert_eq!(frames[0], removal[0]);
                    assert_eq!(frames.iter().filter(|frame| frame.opcode == build.events.object_removal).count(), 1);
                } else {
                    assert!(!frames.iter().any(|frame| frame.opcode == build.events.object_removal));
                }
                assert!(practice.player.abilities.equipped.is_none());
                assert!(practice.player.abilities.object_removal.is_none());
                assert_eq!(practice.player.loadout, Some(LoadoutId::Custom(1)));
                assert_eq!(practice.player.loadout_contents, saved.inventory());
                assert!(practice.player.inventory.ammunition().iter().any(|(_, ammo)| *ammo == content::Ammo { clip: 35, reserve: 140 }));
                let completed = ExitAfterlife::spawn(LOCAL_PLAYER, spawn).message(build, &table);
                assert_eq!(frames.last(), Some(&Message::parse(&completed).unwrap()));
            }
        }
    }

    #[test]
    fn a_rejected_loadout_reports_the_weapon_and_preserves_the_active_inventory() {
        let build = season3();
        let mut practice = Gameplay::default();
        let mut table = ids();
        practice.on_player_ready(build, &table, 0).unwrap();
        practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
        let mut invalid = CustomLoadout::new(&build.custom_loadouts.default);
        invalid.loadout.primary.item = Id::NULL;
        practice.player.save_loadout(1, invalid);
        let before = practice.clone();
        let count = table.next_index();
        let error = practice.on_respawn_loadout(build, LoadoutId::Custom(1), &mut table, 200).unwrap_err();
        assert!(error.to_string().contains("no ammunition data for weapon 00000000000000000000000000000000"));
        assert_eq!(practice.player.inventory, before.player.inventory);
        assert_eq!(practice.player.abilities, before.player.abilities);
        assert_eq!(practice.player.loadout, before.player.loadout);
        assert_eq!(practice.player.respawn_loadout, Some(LoadoutId::Custom(1)), "a failed grant does not discard the pending selection");
        assert_eq!(table.next_index(), count);
    }

    #[test]
    fn admin_vitals_and_respawn_require_a_spawned_player() {
        for build in all() {
            let mut practice = Gameplay::default();
            let mut table = ids();
            for ready in [false, true] {
                if ready { practice.on_player_ready(build, &table, 0).unwrap(); }
                assert!(practice.player.admin_health(build, 0, &table, 100).is_err());
                assert!(practice.player.admin_heal(build, &table, 100).is_err());
                assert!(practice.player.admin_refill(build, &mut table).is_err());
                assert!(practice.respawn(build, content::get().practice_zone.spawn, &mut table, 100).is_err());
            }
        }
    }

    #[test]
    fn kill_heal_and_respawn_use_faction_health_and_fresh_ammunition() {
        for build in all() {
            let mut practice = Gameplay::default();
            let mut table = ids();
            practice.on_player_ready(build, &table, 0).unwrap();
            practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
            let health = |frames: &[u8]| {
                let event = messages(frames).into_iter().find(|message| message.opcode == build.events.health_snapshot
                    && message.body.get(2) == Some(&0x10)).expect("health snapshot");
                let mut r = Reader::new(&event.body);
                r.uint().unwrap(); r.byte().unwrap(); assert_eq!(r.u64().unwrap(), 0x10);
                r.i64().unwrap();
                r.int().unwrap()
            };
            assert_eq!(health(&practice.player.admin_health(build, 0, &table, 100).unwrap()), 0);
            assert_eq!(health(&practice.player.admin_heal(build, &table, 200).unwrap()), INITIAL_HEALTH);
            practice.player.applied = Some(Applied { faction: 8, ability: items::MAG_BARRIER, character: None });
            let maximum = build.faction_max_health[&8];
            assert_eq!(health(&practice.player.admin_heal(build, &table, 300).unwrap()), maximum);
            let before = practice.player.inventory.clone();
            let frames = practice.respawn(build, content::get().practice_zone.spawn, &mut table, 400).unwrap();
            assert_eq!(health(&frames), maximum);
            assert_ne!(practice.player.inventory, before, "respawn grants new instances even with the same loadout");
            assert_eq!(practice.player.inventory.ammunition().iter().map(|(_, ammo)| *ammo).collect::<Vec<_>>(),
                [content::Ammo { clip: 30, reserve: 120 }, content::Ammo { clip: 15, reserve: 60 }]);
            assert_eq!(messages(&frames).last().unwrap().opcode, build.events.exit_afterlife, "equipment and vitals precede spawn");
        }
    }

    #[test]
    fn respawns_correct_movement_immediately_when_input_exists_and_otherwise_at_next_checkpoint() {
        for build in all() {
            let receipts: Vec<_> = build.events.input_receipt.into_iter().collect();
            let mut practice = Gameplay::default();
            let mut table = ids();
            practice.on_player_ready(build, &table, 0).unwrap();
            practice.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap().unwrap();
            let batch = |sequence: u8| match build.codec {
                Codec::Season2 => vec![0, 1, 0, sequence * 2, 0, 0, 0, 0],
                Codec::Season3 => vec![0, 1, 0, sequence * 2 + 1, 0, 0, 0],
            };
            // Before any input checkpoint exists, respawn defers the correction until the first fresh valid checkpoint.
            let initial_spawn = content::get().practice_zone.spawn;
            let pre_input_respawn = practice.respawn(build, initial_spawn, &mut table, 0).unwrap();
            assert!(!messages(&pre_input_respawn).iter().any(|m| m.opcode == build.events.input_ack));
            let before = practice.clone();
            assert!(practice.on_input(build, &[0], &mut table, 0).is_err());
            assert_eq!(practice, before, "malformed input cannot discard the pending correction");
            let reply = step(&mut practice, build, &batch(1), &mut table, 0).unwrap().unwrap();
            assert_eq!(messages(&reply).into_iter().find(|m| m.opcode == build.events.input_ack).unwrap(),
                Message::parse(&input::ack(build, LOCAL_PLAYER, Checkpoint { sequence: 1, clock: 0 }, 0, Some(initial_spawn), &table)).unwrap());
            assert_eq!(practice.player.position_correction, None);

            // Once an input checkpoint exists, respawn rebases immediately in the same packet as ExitAfterlife so the
            // player's first post-respawn jump/slide input receives a clean ack without a history-wiping correction.
            for (sequence, spawn) in [(2, content::get().practice_zone.spawn),
                                      (4, content::Spawn { position: [1.0, 2.0, 3.0], angle: 1.25 })] {
                let respawn_frames = practice.respawn(build, spawn, &mut table, 0).unwrap();
                assert_eq!(practice.player.position_correction, None);
                assert_eq!(practice.player.origin, spawn.position);
                assert_eq!(messages(&respawn_frames).into_iter().find(|m| m.opcode == build.events.input_ack).unwrap(),
                    Message::parse(&input::ack(build, LOCAL_PLAYER, Checkpoint { sequence: (sequence - 1).into(), clock: 0 }, 0, Some(spawn), &table)).unwrap());
                assert_eq!(opcodes(&step(&mut practice, build, &batch(sequence - 1), &mut table, 0).unwrap().unwrap_or_default()), receipts);
                let reply = step(&mut practice, build, &batch(sequence), &mut table, 0).unwrap().unwrap();
                assert_eq!(messages(&reply).into_iter().find(|m| m.opcode == build.events.input_ack).unwrap(),
                    Message::parse(&input::ack(build, LOCAL_PLAYER, Checkpoint { sequence: sequence.into(), clock: 0 }, 0, None, &table)).unwrap());
                let reply = step(&mut practice, build, &batch(sequence + 1), &mut table, 0).unwrap().unwrap();
                assert_eq!(messages(&reply).into_iter().find(|m| m.opcode == build.events.input_ack).unwrap(),
                    Message::parse(&input::ack(build, LOCAL_PLAYER, Checkpoint { sequence: (sequence + 1).into(), clock: 0 }, 0, None, &table)).unwrap());
            }
        }
    }

    #[test]
    fn session_states_carry_their_configured_time_left() {
        let settings = Settings { session: Duration::from_secs(600), ..Settings::default() };
        let mut practice = Gameplay::practice(settings, HashMap::new());
        let mut table = ids();
        let state = |frames: &[u8]| -> Vec<u8> {
            messages(frames).into_iter().find(|message| message.opcode == season2().events.game_mode_state).unwrap().body
        };
        let ready = practice.on_player_ready(season2(), &table, 0).unwrap();
        assert_eq!(state(&ready), Message::parse(&match_info::game_mode_state(season2(),
            GameModeState::FactionAndLoadoutSelection, Duration::ZERO, Duration::ZERO)).unwrap().body);
        let start = practice.on_loadout(season2(), Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut table).unwrap().unwrap();
        assert_eq!(state(&start), Message::parse(&match_info::game_mode_state(season2(),
            GameModeState::InGame, settings.session, Duration::ZERO)).unwrap().body);
    }

    #[test]
    fn weapon_changes_are_confirmed_once_without_resetting_ammunition() {
        let mut practice = Gameplay::default();
        let mut ids = ids();
        practice.on_player_ready(season2(), &ids, 199).unwrap();
        let assault = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        practice.on_loadout(season2(), assault.into(), &mut ids).unwrap().unwrap();
        // Captured while an older server had added the M9 without equipping it, so the request
        // names slot 0. This server equips it in slot 2: acknowledged, but not confirmed.
        let stale = Message::parse(&fixture!("season2-equip-input-m9")).unwrap();
        let reply = step(&mut practice, season2(), &stale.body, &mut ids, 200).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [[14; TARGETS].as_slice(), &[33]].concat()); // The first tick sends the targets' health.
        // The diagnostic M4A1 clone was never granted by this server session: its input
        // is acknowledged, but must not create or equip an unsolicited item.
        let clone = Message::parse(&fixture!("season2-equip-input-m4a1-mods")).unwrap();
        let reply = step(&mut practice, season2(), &clone.body, &mut ids, 202).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33]);
    }

    #[test]
    fn season2_acknowledgements_share_the_input_epoch_and_handle_rebases() {
        let mut practice = Gameplay::default();
        // Frame 10, offset -12, trailing baseline 2000.
        let batch = [0, 1, 0, 20, 0, 23, 0, 160, 31];
        let reply = step(&mut practice, season2(), &batch, &mut ids(), 2100).unwrap().unwrap();
        assert_eq!(body(&reply), [1, 20, 136, 31, 0, 0, 0]);
        assert_eq!(practice.player.input, Some(Checkpoint { sequence: 10, clock: 1988 }));
        let corrected = [0, 1, 0, 22, 0, 9, 0, 208, 15];
        step(&mut practice, season2(), &corrected, &mut ids(), 2200).unwrap().unwrap();
        assert_eq!(practice.player.input, Some(Checkpoint { sequence: 11, clock: 995 }));
        assert_eq!(step(&mut practice, season2(), &batch, &mut ids(), 0).unwrap(), None);
        assert_eq!(practice.player.input, Some(Checkpoint { sequence: 11, clock: 995 }));
    }

    #[test]
    fn basic_actions_are_echoed_once_across_both_input_streams() {
        let action = BasicAction { agent: LOCAL_PLAYER, clock: 0, sequence: 163, kind: 9 };
        let mut batch = Writer::default();
        batch.uint(0);
        batch.byte(1);
        batch.byte(64);
        batch.int(1);
        batch.uint(0);
        batch.int(199);
        batch.boolean(false);
        batch.byte(1);
        batch.uint(1);
        batch.raw_id(action.agent);
        batch.i64(action.clock);
        batch.uint(action.sequence);
        batch.int(action.kind);
        batch.byte(0);
        batch.i64(0);
        let batch = batch.into_bytes();
        let mut practice = playing();
        let reply = step(&mut practice, season2(), &batch, &mut ids(), 200).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33, 205]);
        assert_eq!(practice.player.action, Some(163));
        assert!(step(&mut practice, season2(), &batch, &mut ids(), 201).unwrap().is_none());
        for length in 0..batch.len() {
            let mut truncated = playing();
            assert!(step(&mut truncated, season2(), &batch[..length], &mut ids(), 200).is_err());
            assert_eq!(truncated, playing());
        }
    }

    #[test]
    fn actions_are_not_echoed_before_the_session_starts() {
        let input = Message::parse(&fixture!("season2-landing-input")).unwrap();
        let mut practice = Gameplay::default();
        let reply = step(&mut practice, season2(), &input.body, &mut ids(), 200).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33]);
        assert_eq!(practice.player.action, None);
        let mut started = playing();
        let reply = step(&mut started, season2(), &input.body, &mut ids(), 200).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33, 205]);
        assert_eq!(started.player.action, Some(163));
        assert_eq!(messages(&reply)[1].body.last(), Some(&18), "landing kind");
    }

    #[test]
    fn captured_faction_requests_keep_input_advancing_and_record_the_character() {
        // Checked with the unmodified native registry-17 decoder: its booleans share the
        // batch's byte sequence across all three requests and both items.
        let character = Id { low: 8488504800590224999, high: 842423798969915 };
        let mut practice = playing();
        let mut table = ids();
        for (index, frame) in [fixture!("season2-faction-input-0"), fixture!("season2-faction-input-1")].into_iter().enumerate() {
            let input = Message::parse(&frame).unwrap();
            let reply = step(&mut practice, season2(), &input.body, &mut table, 0).unwrap().unwrap();
            // The first choice is applied: faction skills, then faction, character and outfit
            // actions. The repeated choice changes nothing.
            if index == 0 {
                assert_eq!(opcodes(&reply), [33, 23, 533, 533, 536, 536, 23, 12, 12, 12, 12, 23, 12, 23, 37, 14, 23, 12, 12, 12, 12, 23, 533, 536, 14]);
                assert_eq!(messages(&reply).last().unwrap().body, Message::parse(&events::appearance_snapshot(season2(), LOCAL_PLAYER, &table)).unwrap().body);
            } else {
                assert_eq!(opcodes(&reply), [33]);
            }
            assert_eq!(practice.player.character(), Some(character));
            assert!(step(&mut practice, season2(), &input.body, &mut ids(), 0).unwrap().is_none());
            for length in 0..input.body.len() {
                let mut truncated = Gameplay::default();
                assert!(step(&mut truncated, season2(), &input.body[..length], &mut ids(), 0).is_err(), "length {length}");
                assert_eq!(truncated, Gameplay::default());
            }
        }
    }

    #[test]
    fn faction_choices_wait_for_the_respawn_when_the_host_says_so() {
        let input = Message::parse(&fixture!("season2-faction-input-0")).unwrap();
        let settings = Settings { loadout_change: LoadoutChange::Respawn, ..Settings::default() };
        let mut practice = started(Gameplay::practice(settings, HashMap::new()));
        let mut table = ids();
        let reply = step(&mut practice, season2(), &input.body, &mut table, 0).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [33, 23, 23, 12, 12, 12], "preferred character, on-respawn faction and character at once");
        let respawn = practice.player.on_respawn(season2(), &mut table, 0).unwrap();
        assert_eq!(opcodes(&respawn), [23, 533, 533, 536, 536, 12, 23, 12, 23, 37, 14, 23, 12, 12, 12, 12, 23, 533, 536, 14]);
        assert!(practice.player.on_respawn(season2(), &mut table, 0).unwrap().is_empty(), "applied once");
        // The S3 action list has its own registry and inherited actor header.
        let faction = practice.player.faction;
        let mut practice = playing();
        practice.player.faction = faction;
        assert!(!practice.player.apply_faction(season3(), &mut ids(), 0).is_empty());
    }

    #[test]
    fn a_faction_chosen_during_a_match_is_confirmed_at_once_and_applied_at_the_respawn() {
        let (phantoms, echelon) = (content::get().faction(8).unwrap(), content::get().faction(0).unwrap());
        for build in [season2(), season3()] {
            let (mut confirmed, mut table) = (playing(), ids());
            confirmed.player.faction = Some((8, phantoms.abilities[0], 1));
            confirmed.player.apply_faction(build, &mut table, 0);
            let (mut unconfirmed, mut other_table) = (confirmed.clone(), table.clone());
            for practice in [&mut confirmed, &mut unconfirmed] { practice.player.faction = Some((0, echelon.abilities[0], 2)); }
            let frames = messages(&confirmed.player.confirm_on_respawn(build, &mut table));
            assert_eq!(frames.iter().filter(|frame| frame.opcode == build.events.agent_actions).count(), 1,
                "{}: the on-respawn faction alone, which the client announces", build.name);
            assert!(confirmed.player.confirm_on_respawn(build, &mut table).is_empty(), "confirmed once");
            assert_eq!(confirmed.player.applied.map(|applied| applied.faction), Some(8), "play goes on with the old faction");
            let applied = messages(&confirmed.player.apply_faction(build, &mut table, 0));
            assert_eq!(applied.len() + 1, messages(&unconfirmed.player.apply_faction(build, &mut other_table, 0)).len(),
                "{}: the respawn applies the faction without confirming it again", build.name);
            assert_eq!(confirmed.player.applied.map(|applied| applied.faction), Some(0));
        }
    }

    #[test]
    fn announcers_change_with_the_applied_faction_and_not_an_ability_choice() {
        let build = season3();
        let phantoms = content::get().faction(8).unwrap();
        let mut practice = playing();
        let mut table = ids();
        let selections = |frames: &[u8]| {
            messages(frames).into_iter().filter(|frame| frame.opcode == build.events.agent_actions).map(|frame| {
                let mut r = Reader::new(&frame.body);
                r.uint().unwrap(); r.u64().unwrap(); r.byte().unwrap(); r.u16().unwrap();
                r.uint().unwrap(); r.uint().unwrap();
                let kind = r.int().unwrap();
                r.uint().unwrap();
                (kind, r.uint().unwrap())
            }).filter(|&(kind, _)| kind == FactionUpdate::ANNOUNCER).map(|(_, voice)| voice).collect::<Vec<_>>()
        };
        practice.player.faction = Some((8, phantoms.abilities[0], 1));
        let first = practice.player.apply_faction(build, &mut table, 0);
        assert_eq!(selections(&first), [table.index(build.faction_announcers[&8]).unwrap()]);
        practice.player.faction = Some((8, phantoms.abilities[1], 2));
        assert!(selections(&practice.player.apply_faction(build, &mut table, 0)).is_empty());
        practice.player.faction = Some((0, content::get().faction(0).unwrap().abilities[0], 3));
        assert!(selections(&practice.player.confirm_on_respawn(build, &mut table)).is_empty());
        let changed = practice.player.apply_faction(build, &mut table, 0);
        assert_eq!(selections(&changed), [table.index(build.faction_announcers[&0]).unwrap()]);
        assert!(practice.player.apply_faction(build, &mut table, 0).is_empty());
    }

    #[test]
    fn faction_talents_restart_only_when_the_faction_changes() {
        let phantoms = content::get().faction(8).unwrap();
        let script = phantoms.talents[0].script.unwrap();
        for build in [season2(), season3()] {
            let mut practice = playing();
            let mut table = ids();
            practice.player.faction = Some((8, phantoms.abilities[0], 1));
            let frames = messages(&practice.player.apply_faction(build, &mut table, 0));
            let starts: Vec<_> = frames.iter().filter(|frame| frame.opcode == build.events.skill_start).collect();
            assert_eq!(starts.len(), 1, "{} starts the Phantoms talent", build.name);
            let health = frames.iter().find(|frame| frame.opcode == build.events.health_snapshot).unwrap();
            let expected = build.faction_max_health.get(&8).copied().unwrap_or(INITIAL_HEALTH);
            let mut r = Reader::new(&health.body);
            let (_actor, _flags, _mask, _clock) = (r.varint().unwrap(), r.byte().unwrap(), r.varint().unwrap(), r.i64().unwrap());
            assert_eq!(r.int().unwrap(), expected, "{} Phantoms health", build.name);
            assert_eq!(u32::from(starts[0].body[1]), table.index(script).unwrap(), "the talent script follows the actor");
            // Another ability of the same faction keeps the passive running.
            practice.player.faction = Some((8, phantoms.abilities[1], 2));
            let frames = opcodes(&practice.player.apply_faction(build, &mut table, 0));
            assert!(!frames.contains(&build.events.skill_start) && !frames.contains(&build.events.skill_stop));
            // A new faction stops the old talent before starting its own.
            practice.player.faction = Some((0, content::get().faction(0).unwrap().abilities[0], 3));
            let frames = opcodes(&practice.player.apply_faction(build, &mut table, 0));
            let stop = frames.iter().position(|&op| op == build.events.skill_stop).unwrap();
            let start = frames.iter().position(|&op| op == build.events.skill_start).unwrap();
            assert!(stop < start, "{}", build.name);
        }
    }

    #[test]
    fn a_delayed_faction_request_cannot_restore_an_older_character() {
        let first = Message::parse(&fixture!("season2-faction-input-0")).unwrap();
        let second = Message::parse(&fixture!("season2-faction-input-1")).unwrap();
        let original = Id { low: 8488504800590224999, high: 842423798969915 };
        let newer = Id { low: original.low + 1, ..original };
        let encode = |id| {
            let mut w = Writer::default();
            w.raw_id(id);
            w.into_bytes()
        };
        let (encoded_original, encoded_newer) = (encode(original), encode(newer));
        assert_eq!(encoded_original.len(), encoded_newer.len());
        let mut newer_body = second.body.clone();
        let mut replacements = 0;
        for offset in 0..=newer_body.len() - encoded_original.len() {
            if newer_body[offset..offset + encoded_original.len()] == encoded_original {
                newer_body[offset..offset + encoded_original.len()].copy_from_slice(&encoded_newer);
                replacements += 1;
            }
        }
        assert_eq!(replacements, 2, "confirmed and preferred character requests");
        let mut practice = Gameplay::default();
        step(&mut practice, season2(), &first.body, &mut ids(), 0).unwrap();
        step(&mut practice, season2(), &newer_body, &mut ids(), 0).unwrap();
        assert_eq!(practice.player.character(), Some(newer));
        let before = practice.clone();
        assert!(step(&mut practice, season2(), &first.body, &mut ids(), 0).unwrap().is_none());
        assert_eq!(practice, before);
    }

    #[test]
    fn a_round_replaces_loadout_faction_and_ability_and_the_next_one_returns_them() {
        use crate::build::RoundRules;
        let build = season3();
        let pistols = build.matchmaking.modes.iter().find(|mode| mode.key == "defuse").unwrap().rules.as_ref().unwrap().round_rules[0].loadouts.clone();
        let restricted: &'static RoundRules = Box::leak(Box::new(RoundRules { loadouts: pistols.clone(), no_abilities: true, factions: [vec![7, 1, 4], vec![0, 8]] }));
        let open: &'static RoundRules = Box::leak(Box::default());
        let (mut game, mut table) = (Gameplay::default(), ids());
        let own = LoadoutId::Preset(content::get().loadouts[2].id);
        game.player.choose_kit(0, content::get().faction(0).unwrap().abilities[0], Id::NULL);
        game.player.phase = super::super::player::Phase::Playing;
        game.on_loadout(build, own, &mut table).unwrap();
        game.player.apply_faction(build, &mut table, 0);
        let spawn = content::get().practice_zone.spawn;

        let count = |frames: &[u8], opcode| opcodes(frames).iter().filter(|&&found| found == opcode).count();
        game.player.enter_round(build, restricted, true, &mut table);
        let frames = game.respawn(build, spawn, &mut table, 10).unwrap();
        assert!(count(&frames, build.events.ability_usage.unwrap()) > 0, "the client locks the ability");
        assert_eq!(game.player.loadout, Some(LoadoutId::Preset(pistols[0])));
        assert!([7, 1, 4].contains(&game.player.applied.unwrap().faction));
        assert_eq!(game.player.abilities.deployment_refill.map(|(_, at)| at), Some(u64::MAX), "the server refuses the ability");
        assert_eq!(game.player.permitted(LoadoutId::Preset(pistols[2])), LoadoutId::Preset(pistols[2]));
        assert_eq!(game.player.permitted(LoadoutId::Custom(1)), LoadoutId::Preset(pistols[0]), "a custom loadout waits");
        assert_eq!(game.player.permitted(own), LoadoutId::Preset(pistols[0]));

        let frames = game.player.enter_round(build, open, false, &mut table);
        assert_eq!(count(&frames, build.events.ability_usage.unwrap()), 1, "the client frees the ability");
        game.respawn(build, spawn, &mut table, 20).unwrap();
        assert_eq!((game.player.loadout, game.player.applied.unwrap().faction), (Some(own), 0));
        assert_ne!(game.player.abilities.deployment_refill.map(|(_, at)| at), Some(u64::MAX));

        let mut new = Gameplay::default();
        new.player.enter_round(build, open, true, &mut table);
        assert!(new.player.preselect_faction(build, &mut table, 0).is_empty(), "every faction is open");
        new.player.enter_round(build, restricted, true, &mut table);
        assert!(count(&new.player.preselect_faction(build, &mut table, 0), build.events.agent_actions) > 0, "the client starts on a locked one");
        assert_eq!(new.player.faction.unwrap().0, 7);
        assert!(new.player.preselect_faction(build, &mut table, 0).is_empty(), "once");
        assert_eq!(new.player.round_loadout(None), Some(LoadoutId::Preset(pistols[0])));
        assert_eq!(new.player.round_loadout(Some(own)), Some(LoadoutId::Preset(pistols[0])), "before the first selection");
        new.player.phase = super::super::player::Phase::Playing;
        new.on_loadout(build, LoadoutId::Preset(pistols[1]), &mut table).unwrap();
        assert_eq!(new.player.round_loadout(Some(own)), Some(LoadoutId::Preset(pistols[1])));
        new.player.enter_round(build, open, false, &mut table);
        assert_eq!(new.player.round_loadout(None), Some(own), "the last match's loadout returns with the first open round");
    }

    #[test]
    fn preferred_characters_belong_to_their_faction_and_do_not_select_it() {
        let body = late_faction_input(season3());
        let requests = input::decode(season3(), &body, LOCAL_PLAYER, None).unwrap().faction_requests;
        let mut player = Player::new(None, HashMap::new());
        player.on_faction_requests(season3(), &requests[..1]);
        assert_eq!(player.faction, None);
        assert_eq!(player.character(), None);
        player.on_faction_requests(season3(), &requests[1..]);
        assert_eq!(player.character(), Some(requests[0].character));
        let mut other = requests[0].clone();
        other.faction = 0;
        other.character.low += 1;
        other.sequence += 10;
        player.on_faction_requests(season3(), &[other.clone()]);
        assert_eq!(player.character(), Some(requests[0].character), "another faction's preference cannot replace the active character");
        let mut activate = requests[1].clone();
        activate.faction = other.faction;
        activate.ability = content::get().faction(other.faction).unwrap().abilities[0];
        activate.sequence = other.sequence + 1;
        player.on_faction_requests(season3(), &[activate]);
        assert_eq!(player.character(), Some(other.character));
        player.on_faction_requests(season3(), &requests);
        assert_eq!(player.character(), Some(other.character), "an old activation cannot restore the previous faction");
    }

    #[test]
    fn season3_rejected_input_cannot_delay_or_repeat_the_ready_health_update() {
        let mut practice = Gameplay::default();
        let reply = step(&mut practice, season3(), &[200, 1, 1, 0, 21, 0, 2, 0], &mut ids(), 0).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [4, 36]);
        let ready = practice.on_player_ready(season3(), &ids(), 199).unwrap();
        assert_eq!(opcodes(&ready)[0], 17);
        let state = practice.clone();
        assert!(step(&mut practice, season3(), &[], &mut ids(), 0).is_err());
        assert_eq!(practice, state);
        let reply = step(&mut practice, season3(), &[200, 1, 1, 0, 23, 0, 4, 0], &mut ids(), 0).unwrap().unwrap();
        assert_eq!(opcodes(&reply), [4, 36]);
        assert!(practice.on_player_ready(season3(), &ids(), 200).is_none());
        let ack = messages(&reply).into_iter().find(|m| m.opcode == season3().events.input_ack).unwrap().body;
        let mut r = Reader::new(&ack);
        assert_eq!((r.varint().unwrap(), r.int().unwrap()), (1, 11));
    }

    /// Finishes a placement the way the client does: TeleportFinished, then reason 3 on the next input.
    fn complete_late_spawn(build: &Build, game: &mut Gameplay, table: &mut IdTable, clock: u64) {
        assert_eq!(game.initial_spawn, InitialSpawn::Placing);
        game.on_teleport_finished();
        let body = empty_input_after(build, game.player.input.unwrap());
        let reply = messages(&game.on_input(build, &body, table, clock).unwrap().unwrap());
        let pvp = reply.iter().find(|m| m.opcode == build.events.spawn_transition).unwrap();
        assert_eq!(pvp.body[2], events::SpawnReason::PvP as u8);
        game.on_spawn_completed(build, table);
        assert_eq!(game.initial_spawn, InitialSpawn::Completed);
    }

    #[test]
    fn a_late_joiner_is_placed_and_prestreamed_before_the_pvp_spawn() {
        for build in all() {
            let plan = super::super::match_world::test_plan(build, 1, 0, 0, 2);
            let mut game = Gameplay::for_match(plan, HashMap::new());
            let mut table = ids();
            table.add(&super::super::match_info::match_ids(plan.mode, plan.map));
            let ready = messages(&game.on_player_ready(build, &table, 0).unwrap());
            if let Some(opcode) = build.events.prestream_spawn {
                let prestream = ready.iter().find(|m| m.opcode == opcode).expect("the spawn area loads while the player chooses a kit");
                let mut r = Reader::new(&prestream.body);
                r.uint().unwrap();
                assert_eq!(r.finite_vec3().unwrap(), plan.spawn.position);
            }
            game.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap();
            game.selection_open = false;
            game.match_started = true;
            let placement = messages(&game.on_input(build, &late_faction_input(build), &mut table, 100).unwrap().unwrap());
            let transition = placement.iter().find(|m| m.opcode == build.events.spawn_transition).unwrap();
            assert_eq!(transition.body[2], events::SpawnReason::Placement as u8,
                "a spawn straight to reason 3 leaves the late joiner's streaming focus empty");
            if let Some(opcode) = build.events.prestream_spawn {
                let prestream = placement.iter().find(|m| m.opcode == opcode).expect("a late joiner is prestreamed too");
                let mut r = Reader::new(&prestream.body);
                assert_eq!(r.uint().unwrap(), 0);
                assert_eq!(r.finite_vec3().unwrap(), plan.spawn.position);
                r.finish().unwrap();
            }
            complete_late_spawn(build, &mut game, &mut table, 200);
            let respawn = messages(&game.respawn(build, plan.spawn, &mut table, 300).unwrap());
            assert!(!respawn.iter().any(|m| m.opcode == build.events.spawn_transition));
            assert!(respawn.iter().any(|m| m.opcode == build.events.exit_afterlife));
        }
    }

    #[test]
    fn prematch_placement_prestreams_and_ingame_completes_pvp_spawn_so_respawns_use_exit_afterlife() {
        for build in all() {
            let plan = super::super::match_world::test_plan(build, 1, 0, 0, 2);
            let mut game = Gameplay::for_match(plan, HashMap::new());
            let mut table = ids();
            table.add(&super::super::match_info::match_ids(plan.mode, plan.map));
            game.on_player_ready(build, &table, 0).unwrap();
            game.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap();
            let placement = messages(&game.on_input(build, &late_faction_input(build), &mut table, 100).unwrap().unwrap());
            let transition = placement.iter().find(|m| m.opcode == build.events.spawn_transition).unwrap();
            assert_eq!(transition.body[2], events::SpawnReason::Placement as u8);
            if let Some(opcode) = build.events.prestream_spawn {
                let prestream = placement.iter().find(|m| m.opcode == opcode)
                    .expect("S3 pre-match placement sends prestream_spawn (452)");
                let mut r = Reader::new(&prestream.body);
                assert_eq!(r.uint().unwrap(), 0);
                assert_eq!(r.finite_vec3().unwrap(), plan.spawn.position);
                r.finish().unwrap();
            }
            assert_eq!(game.initial_spawn, InitialSpawn::Placing);
            game.on_teleport_finished();
            assert_eq!(game.initial_spawn, InitialSpawn::Placed);

            // At InGame, reason 3 completes InitialSpawnState = 2 without re-triggering the streaming wait.
            game.selection_open = false;
            game.match_started = true;
            let body = empty_input_after(build, game.player.input.unwrap());
            let start = messages(&game.on_input(build, &body, &mut table, 200).unwrap().unwrap());
            let pvp = start.iter().find(|m| m.opcode == build.events.spawn_transition).unwrap();
            assert_eq!(pvp.body[2], events::SpawnReason::PvP as u8);
            assert_eq!(game.initial_spawn, InitialSpawn::Requested);
            let finished = messages(&game.on_spawn_completed(build, &table));
            assert_eq!(game.initial_spawn, InitialSpawn::Completed);
            let expected: Vec<_> = build.events.release_control.into_iter().collect();
            assert_eq!(finished.iter().map(|m| m.opcode).collect::<Vec<_>>(), expected,
                "a prestreamed PvP spawn leaves the client in loading mode, where its mesh streamer is off");
            if let [release] = &finished[..] {
                let mut r = Reader::new(&release.body);
                assert_eq!(r.uint().unwrap(), table.index(LOCAL_PLAYER).unwrap());
                r.finish().unwrap();
            }
            assert!(game.on_spawn_completed(build, &table).is_empty(), "a repeated report restarts nothing");

            // Every respawn uses only ExitAfterlife (no spawn_transition) and clears death's loading mode.
            let respawn = messages(&game.respawn(build, plan.spawn, &mut table, 300).unwrap());
            assert!(!respawn.iter().any(|m| m.opcode == build.events.spawn_transition));
            assert!(respawn.iter().any(|m| m.opcode == build.events.exit_afterlife));
            if let Some(opcode) = build.events.release_control {
                let release = respawn.iter().find(|m| m.opcode == opcode)
                    .expect("respawn clears the loading mode left by OnKillerChanged");
                let mut r = Reader::new(&release.body);
                assert_eq!(r.uint().unwrap(), table.index(LOCAL_PLAYER).unwrap());
                r.finish().unwrap();
            }
        }
    }

    #[test]
    fn map_loading_follows_a_player_who_leaves_the_spawn_before_ingame() {
        let build = season3();
        let plan = super::super::match_world::test_plan(build, 1, 0, 0, 2);
        let mut game = Gameplay::for_match(plan, HashMap::new());
        let mut table = ids();
        table.add(&super::super::match_info::match_ids(plan.mode, plan.map));
        game.on_player_ready(build, &table, 0).unwrap();
        game.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap();
        game.on_input(build, &late_faction_input(build), &mut table, 100).unwrap();
        game.on_teleport_finished();
        let at = |metres: f32| [plan.spawn.position[0] + metres, plan.spawn.position[1], plan.spawn.position[2]];
        let mut walk = |game: &mut Gameplay, metres: f32| {
            game.player.position.position = at(metres);
            messages(&game.advance_initial_spawn(build, &mut table))
        };
        assert!(walk(&mut game, 20.0).is_empty(), "the loaded cells still reach far enough");
        for metres in [26.0, 52.0] {
            let frames = walk(&mut game, metres);
            assert_eq!(frames.iter().map(|m| Some(m.opcode)).collect::<Vec<_>>(), [build.events.prestream_spawn]);
            let mut r = Reader::new(&frames[0].body);
            r.uint().unwrap();
            assert_eq!(r.finite_vec3().unwrap(), at(metres));
            assert!(walk(&mut game, metres + 1.0).is_empty());
        }
        // The running match completes the spawn where the player stands, which ends the pinned loading.
        game.match_started = true;
        let pvp = walk(&mut game, 90.0);
        assert_eq!(pvp.iter().map(|m| m.opcode).collect::<Vec<_>>(), [build.events.spawn_transition]);
        assert!(walk(&mut game, 180.0).is_empty());
    }

    #[test]
    fn spawn_completed_from_placed_still_ends_loading_mode() {
        for build in all() {
            let plan = super::super::match_world::test_plan(build, 1, 0, 0, 2);
            let mut game = Gameplay::for_match(plan, HashMap::new());
            let mut table = ids();
            table.add(&super::super::match_info::match_ids(plan.mode, plan.map));
            game.on_player_ready(build, &table, 0).unwrap();
            game.on_loadout(build, LoadoutId::Custom(0), &mut table).unwrap();
            game.on_input(build, &late_faction_input(build), &mut table, 100).unwrap();
            game.on_teleport_finished();
            assert_eq!(game.initial_spawn, InitialSpawn::Placed);
            let finished = messages(&game.on_spawn_completed(build, &table));
            assert_eq!(game.initial_spawn, InitialSpawn::Completed);
            let expected: Vec<_> = build.events.release_control.into_iter().collect();
            assert_eq!(finished.iter().map(|m| m.opcode).collect::<Vec<_>>(), expected);
        }
    }
}
