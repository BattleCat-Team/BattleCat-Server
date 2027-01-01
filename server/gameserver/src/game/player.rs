//! A player in a world: their agent's loadout, faction, inventory and abilities, and the newest
//! records of their input.

use std::collections::HashMap;

use anyhow::Context;

use crate::build::{Build, Codec};
use crate::content;
use crate::wire::{Id, IdTable};

use super::abilities::{Abilities, Refill};
use super::actions::{FactionRequest, FactionUpdate};
use super::clock::Clock;
use super::events::{self, ExitAfterlife};
use super::input::Checkpoint;
use super::inventory::Inventory;
use super::loadout::{CustomLoadout, LoadoutId};
use super::skills::{self, StartRequest};
use super::talents::Talents;
use super::world::LOCAL_PLAYER;

pub const INITIAL_HEALTH: i32 = 100;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    AwaitingPlayer,
    /// The faction/loadout menu is open.
    SelectingLoadout,
    Playing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Player {
    pub(super) phase: Phase,
    pub(super) input: Option<Checkpoint>,
    pub(super) input_history: super::input::History,
    pub(super) position: content::Spawn,
    /// Vertical look in π/32767 steps upwards.
    pub(super) pitch: i16,
    /// Crouched or sliding, as the newest input reported it.
    pub(super) crouched: bool,
    /// Sprinting (not sliding), as the newest input reported it.
    pub(super) sprinting: bool,
    pub(super) sliding: bool,
    /// Where the player was during the lag window, for hit checks.
    pub(super) trail: super::plausibility::Trail,
    /// Kills in this life, for the Kill Streak bonus.
    pub(super) streak: i32,
    pub(super) revved_kills: u32,
    pub(super) ads_destroyed_gadgets: i32,
    next_melee: u64,
    /// The running "you were detected" warning graph.
    pub(super) warning_graph: Option<Id>,
    /// The running "ability hacked by DedSec" alert graph and its server-clock expiry.
    pub(super) hijack_alert: Option<(Id, u64)>,
    /// Groups of the pulses that reveal this player to its own HUD.
    pub(super) revealed_by: Vec<(Id, usize)>,
    /// Members who damaged this life, for assists.
    pub(super) attackers: Vec<Attacker>,
    /// When the player's inputs arrived, for the jitter allowance of its hits.
    pub(super) arrivals: super::plausibility::Arrivals,
    /// S3 input positions are offsets from the newest acknowledged position correction.
    pub(super) origin: [f32; 3],
    /// Server-owned health; the client neither predicts nor reports it.
    pub(super) health: f32,
    pub(super) godmode: bool,
    /// Reserve ammunition refills with every confirmed ammo change, as in Practice.
    pub(super) infinite_ammo: bool,
    pub(super) aiming: bool,
    pub(super) damage_sequence: u64,
    /// What an active status adds to the faction's maximum health.
    health_bonus: i32,
    /// What Lum Hunt's power-ups add: health to the maximum, damage and fire rate to every weapon.
    power_up_health: i32,
    pub(super) power_up_weapon: crate::build::CombatBonus,
    /// The server clock of the latest damage, and up to which regeneration has been applied.
    damaged_at: u64,
    regenerated_until: u64,
    pub(super) incarnation: u64,
    /// Rebase client movement at the next fresh input checkpoint after a respawn.
    pub(super) position_correction: Option<content::Spawn>,
    pub(super) clock: Clock,
    /// Sequences of the newest echoed basic, navigation and weapon actions.
    pub(super) action: Option<u32>,
    pub(super) navigation: Option<u32>,
    pub(super) weapon: Option<u32>,
    pub(super) equip: Option<u32>,
    pub(super) loadout: Option<LoadoutId>,
    pub(super) loadout_contents: Option<content::Loadout>,
    /// A loadout changed during play, granted at the next respawn.
    pub(super) respawn_loadout: Option<LoadoutId>,
    custom_loadouts: HashMap<usize, CustomLoadout>,
    /// What the running round allows, and the player's own loadout while the round replaces it.
    pub(super) round_rules: Option<&'static crate::build::RoundRules>,
    own_loadout: Option<LoadoutId>,
    /// The factions the player's side may play, and their own one while it is not among them.
    round_factions: &'static [i32],
    own_faction: Option<(i32, Id)>,
    admin_loadout: Option<content::Loadout>,
    /// A bot's own loadout while rounds replace it.
    bot_loadout: Option<content::Loadout>,
    /// Each faction's character choice and its newest request sequence.
    characters: HashMap<i32, (Id, u32)>,
    /// Newest faction and ability choice and the sequence of its request.
    pub(super) faction: Option<(i32, Id, u32)>,
    /// The faction, ability and character this client last received.
    pub(super) applied: Option<Applied>,
    /// The server clock until which the player's newest unsuppressed shot is heard.
    pub(super) audible_until: u64,
    /// A choice made during play that the client was told applies at the next respawn.
    confirmed: Option<Applied>,
    pub(super) inventory: Inventory,
    pub(super) abilities: Abilities,
    talents: Talents,
    /// Character -> the player's preferred outfit, worn instead of the character's default.
    outfits: HashMap<Id, Id>,
}

/// How other players see this player's soldier.
#[derive(Debug, Clone, PartialEq)]
pub struct Appearance {
    pub faction: i32,
    pub ability: Id,
    pub character: Option<Id>,
    pub outfit: Option<Id>,
    pub loadout: content::Loadout,
    pub health: i32,
}

/// A member's damage to a player during one life and when it last hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attacker {
    pub conn: usize,
    pub damage: i32,
    pub at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    pub faction: i32,
    pub ability: Id,
    pub character: Option<Id>,
}

impl Player {
    /// Accepts one melee per native swing.
    pub fn take_melee(&mut self, now: u64, interval_ms: u64) -> bool {
        if now < self.next_melee { return false; }
        self.next_melee = now + interval_ms;
        true
    }

    pub fn new(refill: Option<Refill>, outfits: HashMap<Id, Id>) -> Self {
        let spawn = content::get().practice_zone.spawn;
        Self { phase: Phase::default(), input: None, input_history: super::input::History::default(), position: spawn, pitch: 0, crouched: false,
            health_bonus: 0, power_up_health: 0, power_up_weapon: Default::default(), godmode: false, infinite_ammo: false, aiming: false, damage_sequence: 0, trail: super::plausibility::Trail::default(), sprinting: false, sliding: false, streak: 0, revved_kills: 0, ads_destroyed_gadgets: 0, next_melee: 0, audible_until: 0, warning_graph: None, hijack_alert: None, revealed_by: Vec::new(), attackers: Vec::new(), arrivals: super::plausibility::Arrivals::default(), origin: spawn.position, health: INITIAL_HEALTH as f32, damaged_at: 0, regenerated_until: 0, incarnation: 0,
            position_correction: None, clock: Clock::default(), action: None,
            navigation: None, weapon: None, equip: None, loadout: None, loadout_contents: None,
            respawn_loadout: None, custom_loadouts: HashMap::new(), round_rules: None, own_loadout: None, round_factions: &[], own_faction: None, admin_loadout: None, bot_loadout: None, characters: HashMap::new(), faction: None, applied: None, confirmed: None,
            inventory: Inventory::default(), abilities: Abilities::new(refill), talents: Talents::default(), outfits }
    }

    pub fn set_custom_loadouts(&mut self, loadouts: HashMap<usize, CustomLoadout>) {
        self.custom_loadouts = loadouts;
    }

    pub fn save_loadout(&mut self, index: usize, loadout: CustomLoadout) {
        self.custom_loadouts.insert(index, loadout);
    }

    /// The outfit the character wears from its next selection on.
    pub fn prefer_outfit(&mut self, character: Id, outfit: Id) {
        self.outfits.insert(character, outfit);
    }

    pub fn clock_origin(&self) -> Option<(u64, u64)> {
        self.clock.origin()
    }

    pub fn character(&self) -> Option<Id> {
        self.faction.and_then(|(faction, _, _)| self.characters.get(&faction).map(|&(character, _)| character))
    }

    /// None until the player plays with an applied faction and a loadout.
    pub fn appearance(&self, build: &Build) -> Option<Appearance> {
        if self.phase != Phase::Playing {
            return None;
        }
        let applied = self.applied?;
        let outfit = applied.character.and_then(|character| self.outfits.get(&character).copied()
            .or_else(|| content::get().character(character).and_then(|known| known.default_outfit)));
        Some(Appearance { faction: applied.faction, ability: applied.ability, character: applied.character, outfit,
            loadout: self.loadout_contents.clone()?, health: max_health(build, Some(applied.faction)) })
    }

    pub fn has_talent(&self, talent: Id) -> bool {
        self.applied.and_then(|applied| content::get().faction(applied.faction))
            .is_some_and(|faction| faction.talents.iter().any(|known| known.id == talent))
    }

    /// The applied faction's held-melee damage, if it can perform one.
    pub fn melee_special_damage(&self) -> Option<f32> {
        self.applied.and_then(|applied| content::get().faction(applied.faction)?.melee_special_damage).map(f32::from)
    }

    pub fn ignores_headshot_multiplier(&self) -> bool {
        self.has_talent(super::talents::HARD_HEADED)
    }

    pub fn can_be_tech_targeted(&self, build: &Build) -> bool {
        !build.tech_targeting_immunity.iter().any(|&talent| self.has_talent(talent))
    }

    /// Whether turrets and hunting devices can pick this soldier: active camo hides them from those unless an intel
    /// ability has revealed them. `now` is this player's own server clock.
    pub fn ai_can_target(&self, build: &Build, now: u64) -> bool {
        self.can_be_tech_targeted(build) && !(self.abilities.is_cloaked(now) && self.revealed_by.is_empty())
    }



    pub fn at_full_health(&self, build: &Build) -> bool {
        self.health >= self.maximum_health(build)
    }

    pub(super) fn maximum_health(&self, build: &Build) -> f32 {
        (max_health(build, self.applied.map(|applied| applied.faction)) + self.health_bonus + self.power_up_health) as f32
    }

    /// Applies or, with an amount of 0, removes a status's bonus: a raised maximum fills at once,
    /// a removed one takes the health above it along.
    pub fn set_health_bonus(&mut self, build: &Build, bonus: content::HealthBonus, amount: i32, ids: &IdTable, server_clock: u64) -> Vec<u8> {
        self.health_bonus = amount;
        self.fill_health(build, bonus, amount, ids, server_clock)
    }

    /// `set_health_bonus` for the health power-up, whose bonus is another attribute.
    pub fn set_power_up_health(&mut self, build: &Build, bonus: content::HealthBonus, amount: i32, ids: &IdTable, server_clock: u64) -> Vec<u8> {
        self.power_up_health = amount;
        self.fill_health(build, bonus, amount, ids, server_clock)
    }

    fn fill_health(&mut self, build: &Build, bonus: content::HealthBonus, amount: i32, ids: &IdTable, server_clock: u64) -> Vec<u8> {
        let max = self.maximum_health(build);
        self.health = if amount > 0 { max } else { self.health.min(max) };
        events::health_bonus_snapshot(build, LOCAL_PLAYER, self.snapshot_clock(build, server_clock), self.shown_health(), bonus.attribute, amount as f32, ids)
    }

    /// Heals up to the faction's maximum; true when the shown health changed.
    pub fn heal(&mut self, build: &Build, amount: f32) -> bool {
        let before = self.shown_health();
        let max = self.maximum_health(build);
        self.health = (self.health + amount).min(max).max(self.health);
        self.shown_health() != before
    }

    /// The current position and the trail's, with their age at `now`.
    pub fn positions(&self, now: u64) -> impl Iterator<Item = (u64, [f32; 3])> + '_ {
        std::iter::once((0, self.position.position)).chain(self.trail.aged(now))
    }

    /// The player's current pose snapshot at `now`, for lag-compensated interpolation.
    pub fn current_pose(&self, now: u64) -> super::plausibility::PoseSample {
        super::plausibility::PoseSample {
            at: now,
            position: self.position.position,
            heading: self.position.angle,
            crouched: self.crouched,
            shield: self.abilities.shield_part(),
        }
    }

    pub fn alive(&self) -> bool {
        self.phase == Phase::Playing && self.health > 0.
    }

    /// When a round of this dead player would have arrived without a delay spike, in milliseconds after
    /// the death; None when it came too late to count, or carries no clock.
    pub(super) fn late_round(&self, action: &super::actions::WeaponAction, server_clock: u64) -> Option<i64> {
        if self.phase != Phase::Playing || server_clock.saturating_sub(self.damaged_at) > super::plausibility::LATE_ROUND_LIMIT_MS { return None; }
        // The round's clock is the client's input clock, still zigzag-encoded.
        let clock = action.rays.first()?.shot?.0;
        let input = (clock >> 1) as i64 ^ -((clock & 1) as i64);
        Some(self.arrivals.undelayed(input)? - self.damaged_at as i64)
    }

    pub(super) fn damaged_at(&self) -> u64 {
        self.damaged_at
    }

    pub(super) fn last_action_sequence(&self) -> u32 {
        self.action.unwrap_or(0)
    }

    /// The health clients see: the HUD and other players' soldiers.
    pub fn shown_health(&self) -> i32 {
        self.health.ceil() as i32
    }

    /// Removes up to the remaining health; returns the damage applied and the shown health lost.
    pub fn take_damage(&mut self, build: &Build, amount: f32, server_clock: u64) -> (f32, i32) {
        if self.godmode { return (0., 0); }
        let before = self.shown_health();
        let minimum = self.abilities.minimum_health(self.maximum_health(build), server_clock);
        let applied = amount.min((self.health - minimum).max(0.));
        self.health -= applied;
        if self.health == 0. {
            self.streak = 0;
            self.revved_kills = 0;
        }
        if applied > 0. { self.damage_sequence += 1; }
        (self.damaged_at, self.regenerated_until) = (server_clock, server_clock);
        (applied, before - self.shown_health())
    }

    /// Regenerates a living player's health once the regeneration delay after the latest damage
    /// has passed; true when the shown health changed.
    pub fn regenerate(&mut self, build: &Build, server_clock: u64) -> bool {
        let regen = &build.combat.health_regen;
        let Some(applied) = self.applied.filter(|_| self.alive()) else { return false };
        let max = self.maximum_health(build);
        if self.health >= max { return false; }
        let delay = regen.faction_delays_ms.get(&applied.faction).copied().unwrap_or(regen.delay_ms);
        let from = self.regenerated_until.max(self.damaged_at + delay);
        if server_clock < from + regen.tick_ms { return false; }
        let ticks = (server_clock - from) / regen.tick_ms;
        self.regenerated_until = from + ticks * regen.tick_ms;
        let before = self.shown_health();
        self.health = (self.health + ticks as f32 * regen.per_tick).min(max);
        self.shown_health() != before
    }

    pub fn health_snapshot(&self, build: &Build, ids: &IdTable, server_clock: u64) -> Vec<u8> {
        events::health_snapshot(build, LOCAL_PLAYER, self.snapshot_clock(build, server_clock), self.shown_health(), ids)
    }

    pub fn playing(&self) -> anyhow::Result<()> {
        anyhow::ensure!(self.phase == Phase::Playing, "the player has not spawned yet");
        Ok(())
    }

    /// Agent snapshots carry the input clock in S2 and the server clock in S3.
    pub fn snapshot_clock(&self, build: &Build, server_clock: u64) -> i64 {
        (if build.codec == Codec::Season2 { self.clock.now(server_clock) } else { server_clock }) as i64
    }

    pub fn on_skill_start(&mut self, build: &Build, request: &StartRequest, ids: &mut IdTable, now: u64) -> Option<Vec<u8>> {
        if self.phase != Phase::Playing {
            return None;
        }
        self.abilities.rev_rpm = self.revved_rpm(build, true);
        self.abilities.on_skill_start(build, &mut self.inventory, request, ids, now, self.position.position)
    }

    pub fn on_skill_object(&mut self, build: &Build, request: &skills::ObjectRequest, ids: &mut IdTable) -> anyhow::Result<Option<Vec<u8>>> {
        self.playing()?;
        self.abilities.on_object(build, request, ids)
    }

    /// Records character and faction choices; a delayed request cannot replace a newer selection.
    pub fn on_faction_requests(&mut self, build: &Build, requests: &[FactionRequest]) {
        for request in requests {
            if let Some(character) = request.selected_character()
                && self.characters.get(&request.faction).is_none_or(|&(_, sequence)| request.sequence > sequence)
            {
                self.characters.insert(request.faction, (character, request.sequence));
            }
            if matches!(request.kind, FactionUpdate::FACTION | FactionUpdate::FACTION_ON_RESPAWN)
                && self.faction.is_none_or(|(_, _, sequence)| request.sequence > sequence) {
                self.faction = Some((request.faction, request.ability, request.sequence));
            }
        }
        self.permit_faction(build);
    }

    fn allows(&self, loadout: LoadoutId) -> bool {
        let offered = self.round_rules.map_or(&[][..], |rules| &rules.loadouts[..]);
        match loadout {
            LoadoutId::Admin => true,
            LoadoutId::Preset(id) if offered.is_empty() => content::get().loadouts.iter().any(|loadout| loadout.id == id),
            LoadoutId::Preset(id) => offered.contains(&id),
            LoadoutId::Custom(_) => offered.is_empty(),
        }
    }

    /// The loadout the round lets the player have for the one they ask for; their own waits for a round that allows it.
    pub fn permitted(&mut self, loadout: LoadoutId) -> LoadoutId {
        if self.allows(loadout) { return loadout; }
        let own = match loadout {
            LoadoutId::Preset(id) => content::get().loadouts.iter().any(|loadout| loadout.id == id),
            _ => true,
        };
        if own { self.own_loadout = Some(loadout); }
        let current = self.respawn_loadout.or(self.loadout).filter(|&current| self.allows(current));
        let offered = self.round_rules.and_then(|rules| rules.loadouts.first()).map_or(content::get().loadouts[0].id, |&id| id);
        current.unwrap_or(LoadoutId::Preset(offered))
    }

    /// A round with these rules starts: queues a loadout it offers in place of the current one, or the player's own again.
    pub fn enter_round(&mut self, build: &Build, rules: &'static crate::build::RoundRules, attacks: bool, ids: &mut IdTable) -> Vec<u8> {
        self.round_rules = Some(rules);
        self.round_factions = rules.factions_of(attacks);
        if let (Some((faction, ability)), Some((_, _, sequence))) = (self.own_faction, self.faction)
            && (self.round_factions.is_empty() || self.round_factions.contains(&faction)) {
            self.own_faction = None;
            self.faction = Some((faction, ability, sequence));
        }
        self.permit_faction(build);
        if let Some(current) = self.respawn_loadout.or(self.loadout).filter(|&current| current != LoadoutId::Admin) {
            let own = self.own_loadout.filter(|&own| self.allows(own));
            if own.is_some() { self.own_loadout = None; }
            let next = own.unwrap_or_else(|| self.permitted(current));
            self.respawn_loadout = (self.loadout != Some(next)).then_some(next);
        }
        self.abilities.allow_ability(build, &mut self.inventory, !rules.no_abilities, ids)
    }

    /// The loadout a player who just entered the round has or gets, for their client. Before their first selection that
    /// is what the round offers in place of `last`, the loadout they had in their last match.
    pub fn round_loadout(&mut self, last: Option<LoadoutId>) -> Option<LoadoutId> {
        let offered = self.round_rules.and_then(|rules| rules.loadouts.first()).map(|&id| LoadoutId::Preset(id));
        self.respawn_loadout.or(self.loadout).or_else(|| last.map(|last| self.permitted(last))).or(offered)
    }

    /// Replaces a faction the player's side may not play by one it may.
    fn permit_faction(&mut self, build: &Build) {
        let Some((faction, ability, sequence)) = self.faction else { return };
        if self.round_factions.is_empty() || self.round_factions.contains(&faction) { return; }
        let other = self.round_factions[faction as usize % self.round_factions.len()];
        self.own_faction = Some((faction, ability));
        let abilities = content::get().faction(other).map_or(&[][..], |data| &data.abilities[..]);
        let Some(&ability) = abilities.iter().find(|ability| build.ability_mechanics.contains(ability)) else { return };
        self.faction = Some((other, ability, sequence));
        self.default_character(other);
    }

    /// Chooses a faction for a player who has none yet, where their side may not play all. The client's selection starts
    /// on the Cleaners: with those locked it refuses to confirm, and keeps the player out of the match.
    pub fn preselect_faction(&mut self, build: &Build, ids: &mut IdTable, server_clock: u64) -> Vec<u8> {
        let (None, Some(&faction)) = (self.faction, self.round_factions.first()) else { return Vec::new() };
        let Some(&ability) = content::get().faction(faction)
            .and_then(|data| data.abilities.iter().find(|ability| build.ability_mechanics.contains(ability))) else { return Vec::new() };
        self.faction = Some((faction, ability, 0));
        self.default_character(faction);
        self.apply_faction(build, ids, server_clock)
    }

    pub fn in_rounds(&self) -> bool { self.round_rules.is_some() }

    /// The ability the player chose, and whether they already have it.
    pub fn chosen_ability(&self) -> Option<(Id, bool)> {
        self.wanted().map(|wanted| (wanted.ability, self.applied.is_some_and(|applied| applied.ability == wanted.ability)))
    }

    /// Replaces an ability a teammate has: by their faction's other one, or else by another faction's.
    pub fn yield_ability(&mut self, build: &Build, taken: &[Id]) {
        let Some((faction, _, sequence)) = self.faction else { return };
        let content = content::get();
        let mut others: Vec<i32> = content.factions.keys().copied()
            .filter(|other| self.round_factions.is_empty() || self.round_factions.contains(other)).collect();
        others.sort_by_key(|&other| (other != faction, other));
        let free = |other: &i32| content.factions[other].abilities.iter().copied()
            .find(|ability| build.ability_mechanics.contains(ability) && !taken.contains(ability));
        let Some((other, ability)) = others.iter().find_map(|other| free(other).map(|ability| (*other, ability))) else { return };
        self.faction = Some((other, ability, sequence));
        self.default_character(other);
    }

    fn default_character(&mut self, faction: i32) {
        let std::collections::hash_map::Entry::Vacant(slot) = self.characters.entry(faction) else { return };
        let character = content::get().characters.iter().filter(|(_, character)| character.faction == faction)
            .map(|(&id, _)| id).min_by_key(|id| (id.high, id.low));
        if let Some(character) = character { slot.insert((character, 0)); }
    }

    /// Grants a selected loadout; None when it is the loadout the player already has.
    pub fn select(&mut self, build: &Build, loadout: LoadoutId, ids: &mut IdTable) -> anyhow::Result<Option<Vec<u8>>> {
        let contents = self.resolve(build, loadout).context("loadout has unsupported weapons or gadget")?;
        if self.loadout == Some(loadout) && self.loadout_contents.as_ref() == Some(&contents) { return Ok(None); }
        let preset = matches!(loadout, LoadoutId::Preset(_) | LoadoutId::Admin);
        let granted = self.grant(build, &contents, preset, ids)?;
        self.loadout = Some(loadout);
        self.respawn_loadout = None;
        Ok(Some(granted))
    }

    /// Keeps a loadout changed during play for the next respawn, unless it is the current one.
    pub fn select_on_respawn(&mut self, build: &Build, loadout: LoadoutId) -> anyhow::Result<()> {
        let contents = self.resolve(build, loadout).context("loadout has unsupported weapons or gadget")?;
        self.respawn_loadout = (self.loadout != Some(loadout) || self.loadout_contents.as_ref() != Some(&contents)).then_some(loadout);
        Ok(())
    }

    /// Grants a loadout and applies a faction choice made during play; the caller sends the
    /// spawn afterwards.
    pub fn on_respawn(&mut self, build: &Build, ids: &mut IdTable, server_clock: u64) -> anyhow::Result<Vec<u8>> {
        let mut frames = match self.respawn_loadout {
            Some(loadout) => {
                let contents = self.resolve(build, loadout).context("loadout has unsupported weapons or gadget")?;
                let preset = matches!(loadout, LoadoutId::Preset(_) | LoadoutId::Admin);
                let frames = self.grant(build, &contents, preset, ids)?;
                self.loadout = Some(loadout);
                self.respawn_loadout = None;
                frames
            }
            None => Vec::new(),
        };
        frames.extend(self.abilities.stop_ultimate(build, &mut self.inventory, ids));
        self.aiming = false;
        self.abilities.clear_lock();
        frames.extend(self.abilities.end_ability_field(build, &mut self.inventory, ids, server_clock));
        if let Some((alert, _)) = self.hijack_alert.take() {
            frames.extend(super::skills::stop(build, LOCAL_PLAYER, alert, ids));
        }
        frames.extend(self.abilities.end_status(build, ids, server_clock));
        frames.extend(self.apply_faction(build, ids, server_clock));
        Ok(frames)
    }

    /// An actual spawn restores vitals and supplies; immediate loadout changes do not.
    pub fn respawn(&mut self, build: &Build, spawn: content::Spawn, ids: &mut IdTable, server_clock: u64)
        -> anyhow::Result<Vec<u8>> {
        self.playing()?;
        let queued = self.respawn_loadout;
        self.respawn_loadout = Some(queued.or(self.loadout).context("the player has no selected loadout")?);
        let mut frames = match self.on_respawn(build, ids, server_clock) {
            Ok(frames) => frames,
            Err(_) if queued.is_some() && self.loadout.is_some() && queued != self.loadout => {
                // Never trap a dead player in afterlife if a newly queued loadout fails to fit.
                self.respawn_loadout = self.loadout;
                self.on_respawn(build, ids, server_clock)?
            }
            Err(error) => return Err(error),
        };
        frames.extend(self.admin_heal(build, ids, server_clock)?);
        frames.extend(events::stamina_snapshot(build, LOCAL_PLAYER, build.practice.initial_stamina, ids));
        frames.extend(ExitAfterlife::spawn(LOCAL_PLAYER, spawn).message(build, ids));
        // The respawn refilled it.
        frames.extend(self.abilities.withhold_ability(build, &self.inventory, ids));
        frames.extend(self.abilities.sync_ability_on_respawn(build, &mut self.inventory, ids, server_clock));
        self.position_correction = Some(spawn);
        self.position = spawn;
        self.trail.clear();
        self.streak = 0;
        self.revved_kills = 0;
        self.revealed_by.clear();
        self.attackers.clear();
        self.incarnation += 1;
        Ok(frames)
    }

    /// The faction, ability and character the player's requests ask for.
    fn wanted(&self) -> Option<Applied> {
        let (faction, requested, _) = self.faction?;
        let ability = content::get().faction(faction)?.ability(requested)?;
        Some(Applied { faction, ability, character: self.character() })
    }

    /// Confirms a choice made during play for the next respawn, where `apply_faction` performs it. The
    /// client announces the equipment change when the confirmation arrives.
    pub fn confirm_on_respawn(&mut self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let Some(wanted) = self.wanted() else { return Vec::new() };
        let told = self.confirmed.or(self.applied);
        if told == Some(wanted) {
            return Vec::new();
        }
        let mut frames = events::announce(build, ids, &[wanted.ability]);
        frames.extend(self.selection_updates(build, wanted, told, ids));
        self.confirmed = (self.applied != Some(wanted)).then_some(wanted);
        frames
    }

    /// The preferred character and the on-respawn faction and character that `wanted` changes from `previous`.
    fn selection_updates(&mut self, build: &Build, wanted: Applied, previous: Option<Applied>, ids: &mut IdTable) -> Vec<u8> {
        let Applied { faction, ability, character } = wanted;
        let faction_changed = previous.is_none_or(|previous| (previous.faction, previous.ability) != (faction, ability));
        let character_changed = character.filter(|&character| previous.is_none_or(|previous| previous.character != Some(character)));
        let mut frames = Vec::new();
        if let Some(character) = character_changed {
            frames.extend(events::announce(build, ids, &[character]));
            let update = FactionUpdate { character, ..FactionUpdate::new(FactionUpdate::PREFERRED_CHARACTER, faction) };
            frames.extend(update.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
        }
        if faction_changed {
            let pending = FactionUpdate { ability, ..FactionUpdate::new(FactionUpdate::FACTION_ON_RESPAWN, faction) };
            frames.extend(pending.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
        }
        if let Some(character) = character_changed {
            let pending = FactionUpdate { character, ..FactionUpdate::new(FactionUpdate::CHARACTER_ON_RESPAWN, faction) };
            frames.extend(pending.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
        }
        frames
    }

    /// Kills with a weapon raise the Rev Meter of a faction that has one.
    pub(super) fn count_revved_kills(&mut self, build: &Build, kills: u32) {
        if self.applied.is_some_and(|applied| build.revved.contains_key(&applied.faction)) {
            self.revved_kills = self.revved_kills.saturating_add(kills);
        }
    }

    /// The Rev Meter's rate-of-fire bonus for the held weapon, for the server's cadence check. The client's
    /// talent script applies this bonus and the reload bonus itself from the kills it is told about: bonuses
    /// replicated on top of that add up, and doubled both.
    pub(super) fn revved_rpm(&self, build: &Build, signature: bool) -> f32 {
        self.applied.and_then(|applied| build.revved.get(&applied.faction)).map_or(0., |revved| revved.rpm(self.revved_kills, signature))
    }

    /// What the player adds to every weapon in their hands: a power-up, and the Cleaners' shorter range.
    pub(super) fn weapon_bonus(&self, build: &Build) -> crate::build::CombatBonus {
        let mut bonus = self.power_up_weapon;
        if let Some(incendiary) = self.applied.and_then(|applied| build.incendiary_rounds.get(&applied.faction)) {
            bonus.add(crate::build::CombatBonus { ranges: incendiary.ranges, ..Default::default() });
        }
        bonus
    }

    /// The announcer a client that just started hears until its player has a faction. Without one, the lines for a
    /// late join and for the time before the match are lost: the client looks each line up once, by announcer.
    pub fn first_announcer(&mut self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        /// The Cleaners, which the client's selection starts with.
        const FIRST_FACTION: i32 = 0;
        if self.applied.is_some() { return Vec::new(); }
        self.faction_announcer(build, FIRST_FACTION, ids)
    }

    fn faction_announcer(&mut self, build: &Build, faction: i32, ids: &mut IdTable) -> Vec<u8> {
        let Some(&announcer) = build.faction_announcers.get(&faction) else { return Vec::new() };
        let mut frames = events::announce(build, ids, &[announcer]);
        let update = FactionUpdate { announcer, ..FactionUpdate::new(FactionUpdate::ANNOUNCER, faction) };
        frames.extend(update.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
        frames
    }

    /// Grant skills before confirming faction, character and outfit with immediate actions.
    /// Only changed selections are sent.
    pub fn apply_faction(&mut self, build: &Build, ids: &mut IdTable, server_clock: u64) -> Vec<u8> {
        let Some(wanted) = self.wanted() else { return Vec::new() };
        let Applied { faction, ability, .. } = wanted;
        let Some(data) = content::get().faction(faction) else { return Vec::new() };
        let previous = self.applied;
        if previous == Some(wanted) {
            return Vec::new();
        }
        let mut frames = Vec::new();
        let faction_changed = previous.is_none_or(|applied| applied.faction != faction);
        if faction_changed { self.revved_kills = 0; }
        let skills_changed = previous.is_none_or(|applied| (applied.faction, applied.ability) != (faction, ability));
        let character_changed = wanted.character.filter(|&character| previous.is_none_or(|applied| applied.character != Some(character)));
        if skills_changed {
            frames.extend(self.abilities.end_skill_uses(build, &mut self.inventory, ids));
            frames.extend(self.inventory.grant_skills(build, LOCAL_PLAYER, ability, data.ultimate, ids));
        }
        // A choice confirmed during play is not announced a second time.
        if self.confirmed.take() != Some(wanted) {
            frames.extend(self.selection_updates(build, wanted, previous, ids));
        }
        if skills_changed {
            let skills = self.inventory.skill_items().expect("granted skills");
            let update = FactionUpdate { ability, skills, skill_modules: self.inventory.skill_modules(),
                ..FactionUpdate::new(FactionUpdate::FACTION, faction) };
            frames.extend(update.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
        }
        // Ability and character changes within a faction keep its passive talents running.
        if faction_changed {
            frames.extend(self.faction_announcer(build, faction, ids));
            frames.extend(self.talents.apply(build, data, &mut self.inventory, ids));
            self.abilities.set_fabricator(data.talents.iter().any(|talent| talent.id == super::talents::FABRICATOR));
            // As at a spawn, the player starts the new faction at its full health.
            self.health = max_health(build, Some(faction)) as f32;
            frames.extend(self.health_snapshot(build, ids, server_clock));
        }
        if skills_changed {
            frames.extend(self.abilities.select_ultimate(build, data.ultimate, faction_changed, ids));
            frames.extend(self.abilities.withhold_ability(build, &self.inventory, ids));
        }
        if let Some(character) = character_changed {
            let outfit = self.outfits.get(&character).copied()
                .or_else(|| content::get().character(character).and_then(|character| character.default_outfit));
            frames.extend(events::announce(build, ids, &[Some(character), outfit].into_iter().flatten().collect::<Vec<_>>()));
            let update = FactionUpdate { character, ..FactionUpdate::new(FactionUpdate::CHARACTER, faction) };
            frames.extend(update.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
            if let Some(outfit) = outfit {
                for kind in [FactionUpdate::PREFERRED_OUTFIT, FactionUpdate::OUTFIT_ON_RESPAWN] {
                    let update = FactionUpdate { character, outfit, ..FactionUpdate::new(kind, faction) };
                    frames.extend(update.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
                }
                let update = FactionUpdate { outfit, ..FactionUpdate::new(FactionUpdate::OUTFIT, faction) };
                frames.extend(update.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
                frames.extend(self.inventory.grant_outfit(build, LOCAL_PLAYER, outfit, ids));
            }
            frames.extend(events::appearance_snapshot(build, LOCAL_PLAYER, ids));
            frames.extend(self.inventory.draw_weapons(build, LOCAL_PLAYER, ids));
        }
        self.applied = Some(wanted);
        frames
    }

    fn resolve(&self, build: &Build, loadout: LoadoutId) -> Option<content::Loadout> {
        Some(match loadout {
            LoadoutId::Preset(id) => content::get().loadout(id)?.clone(),
            LoadoutId::Admin => self.admin_loadout.clone()?,
            LoadoutId::Custom(index) => {
                if index >= build.custom_loadouts.count { return None; }
                self.custom_loadouts.get(&index).cloned()
                    .unwrap_or_else(|| CustomLoadout::new(&build.custom_loadouts.default)).inventory()?
            }
        })
    }

    fn grant(&mut self, build: &Build, loadout: &content::Loadout, preset: bool, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
        let granted = self.inventory.grant_with_flags(build, LOCAL_PLAYER, loadout, super::inventory::ItemFlags { preset, borrowed: false }, ids)?;
        self.loadout_contents = Some(loadout.clone());
        let mut frames = self.abilities.stop_ultimate(build, &mut self.inventory, ids);
        frames.extend(self.abilities.discard_placed(build, ids));
        frames.extend(granted);
        self.abilities.end_gadget_refill();
        Ok(frames)
    }

    pub fn admin_health(&mut self, build: &Build, health: i32, ids: &IdTable, server_clock: u64) -> anyhow::Result<Vec<u8>> {
        self.playing()?;
        // Lowered health regenerates after the delay, as after damage.
        if (health as f32) < self.health {
            self.damage_sequence += 1;
            (self.damaged_at, self.regenerated_until) = (server_clock, server_clock);
        }
        self.health = health as f32;
        Ok(self.health_snapshot(build, ids, server_clock))
    }

    pub fn admin_heal(&mut self, build: &Build, ids: &IdTable, server_clock: u64) -> anyhow::Result<Vec<u8>> {
        self.admin_health(build, max_health(build, self.applied.map(|applied| applied.faction)), ids, server_clock)
    }

    /// Chooses a faction, ability and optionally a loadout without the menu; the caller respawns the
    /// player, which grants them. The newest sequence keeps later client requests from replacing it.
    pub fn admin_kit(&mut self, faction: i32, ability: Id, loadout: Option<content::Loadout>) -> anyhow::Result<()> {
        self.playing()?;
        let data = content::get().faction(faction).with_context(|| format!("unknown faction {faction}"))?;
        anyhow::ensure!(data.abilities.contains(&ability), "faction {faction} does not offer ability {}", ability.to_guid());
        if let Some(loadout) = loadout {
            self.admin_loadout = Some(loadout);
            self.respawn_loadout = Some(LoadoutId::Admin);
        }
        let sequence = self.faction.map_or(0, |(_, _, sequence)| sequence);
        self.faction = Some((faction, ability, sequence));
        self.default_character(faction);
        Ok(())
    }

    /// A bot's faction, ability and character, chosen without a client request.
    pub fn choose_kit(&mut self, faction: i32, ability: Id, character: Id) {
        self.faction = Some((faction, ability, 0));
        self.characters.insert(faction, (character, 0));
    }

    /// Sets a bot's custom-built loadout before selecting `LoadoutId::Admin`.
    pub fn set_bot_loadout(&mut self, loadout: content::Loadout) {
        self.admin_loadout = Some(loadout);
    }

    /// Gives a bot one of the round's loadouts, or its own again; `seed` spreads them over the bots.
    pub fn offer_bot_loadout(&mut self, build: &Build, rules: &crate::build::RoundRules, seed: usize, ids: &mut IdTable) {
        let Some(current) = self.admin_loadout.clone() else { return };
        let own = self.bot_loadout.get_or_insert(current).clone();
        let offered = (!rules.loadouts.is_empty()).then(|| rules.loadouts[(seed + self.incarnation as usize) % rules.loadouts.len()]);
        self.admin_loadout = Some(offered.and_then(|id| content::get().loadout(id)).cloned().unwrap_or(own));
        // A bot's client is the server: nothing to send.
        let _ = self.select(build, LoadoutId::Admin, ids);
    }

    /// Turning it on fills the reserves at once; a spawned player's client learns the counts.
    pub fn set_infinite_ammo(&mut self, build: &Build, enabled: bool, ids: &IdTable) -> Vec<u8> {
        self.infinite_ammo = enabled;
        if !enabled { return Vec::new(); }
        self.inventory.replenish_reserves();
        if self.playing().is_ok() { self.inventory.snapshot(build, LOCAL_PLAYER, ids) } else { Vec::new() }
    }

    pub fn admin_refill(&mut self, build: &Build, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
        self.playing()?;
        self.inventory.refill_magazines();
        self.inventory.replenish_reserves();
        let mut frames = self.inventory.snapshot(build, LOCAL_PLAYER, ids);
        frames.extend(self.inventory.replenish_gadget(build, LOCAL_PLAYER, ids));
        frames.extend(self.abilities.reset_cooldowns(build, &mut self.inventory, ids));
        Ok(frames)
    }
}

fn max_health(build: &Build, faction: Option<i32>) -> i32 {
    faction.and_then(|faction| build.faction_max_health.get(&faction).copied()).unwrap_or(INITIAL_HEALTH)
}

#[cfg(test)]
mod debug_tests {
    use super::*;
    #[test]
    fn godmode_blocks_damage_and_can_be_disabled() {
        let mut player = Player::new(None, HashMap::new());
        player.godmode = true;
        let health = player.shown_health();
        assert_eq!(player.take_damage(crate::build::season3(), 1000., 100), (0., 0));
        assert_eq!(player.shown_health(), health);
        player.godmode = false;
        assert!(player.take_damage(crate::build::season3(), 10., 200).0 > 0.);
    }

    #[test]
    fn hard_hat_ignores_headshot_multiplier_for_gsk_only() {
        let mut gsk = Player::new(None, HashMap::new());
        assert!(!gsk.ignores_headshot_multiplier());
        gsk.applied = Some(super::Applied {
            faction: 11,
            ability: Id::NULL,
            character: None,
        });
        assert!(gsk.has_talent(super::super::talents::HARD_HEADED));
        assert!(gsk.ignores_headshot_multiplier());

        let mut other = Player::new(None, HashMap::new());
        other.applied = Some(super::Applied {
            faction: 0,
            ability: Id::NULL,
            character: None,
        });
        assert!(!other.has_talent(super::super::talents::HARD_HEADED));
        assert!(!other.ignores_headshot_multiplier());
    }

    #[test]
    fn debug_kit_preserves_the_client_selection_sequence() {
        let mut player = Player::new(None, HashMap::new());
        player.phase = Phase::Playing;
        let wolves = content::get().faction(2).unwrap();
        let phantoms = content::get().faction(8).unwrap();
        player.faction = Some((8, phantoms.abilities[0], 40));
        player.admin_kit(2, wolves.abilities[0], None).unwrap();
        assert_eq!(player.faction, Some((2, wolves.abilities[0], 40)));
        let character = content::get().characters.iter().find(|(_, character)| character.faction == 8).map(|(&id, _)| id).unwrap();
        let frame = crate::wire::Message::parse(&fixture!("season3-match-initial-faction-input")).unwrap();
        let captured = super::super::input::decode(crate::build::season3(), &frame.body, super::super::world::LOCAL_PLAYER, None).unwrap().faction_requests.remove(0);
        let request = FactionRequest { sequence: 41, kind: FactionUpdate::FACTION_ON_RESPAWN,
            faction: 8, ability: phantoms.abilities[1], character: Id::NULL, outfit: Id::NULL,
            echo: captured.echo };
        player.on_faction_requests(crate::build::season3(), std::slice::from_ref(&request));
        assert_eq!(player.faction, Some((8, phantoms.abilities[1], 41)));
        let stale = FactionRequest { sequence: 40, faction: 2, ability: wolves.abilities[0], ..request.clone() };
        player.on_faction_requests(crate::build::season3(), &[stale]);
        assert_eq!(player.faction.unwrap().0, 8, "older selections remain rejected");
        player.admin_kit(8, phantoms.abilities[0], None).unwrap();
        player.on_faction_requests(crate::build::season3(), &[FactionRequest { sequence: 42, kind: FactionUpdate::PREFERRED_CHARACTER, character, ..request }]);
        assert_eq!(player.characters[&8], (character, 42));
    }

    #[test]
    fn wolves_are_not_tech_targets_and_switching_faction_restores_targeting() {
        let mut player = Player::new(None, HashMap::new());
        let build = crate::build::season3();
        assert!(player.can_be_tech_targeted(build));
        player.applied = Some(Applied { faction: 2, ability: Id::NULL, character: None });
        assert!(!player.can_be_tech_targeted(build));
        player.applied.as_mut().unwrap().faction = 9;
        assert!(player.can_be_tech_targeted(build));
    }
}
