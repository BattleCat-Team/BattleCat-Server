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
    /// S3 input positions are offsets from the newest acknowledged position correction.
    pub(super) origin: [f32; 3],
    /// Server-owned health; the client neither predicts nor reports it.
    pub(super) health: f32,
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
    pub(super) weapon_state: Option<u32>,
    pub(super) equip: Option<u32>,
    pub(super) loadout: Option<LoadoutId>,
    pub(super) loadout_contents: Option<content::Loadout>,
    /// A loadout changed during play, granted at the next respawn.
    pub(super) respawn_loadout: Option<LoadoutId>,
    custom_loadouts: HashMap<usize, CustomLoadout>,
    /// Each faction's character choice and its newest request sequence.
    characters: HashMap<i32, (Id, u32)>,
    /// Newest faction and ability choice and the sequence of its request.
    pub(super) faction: Option<(i32, Id, u32)>,
    /// The faction, ability and character this client last received.
    pub(super) applied: Option<Applied>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    pub faction: i32,
    pub ability: Id,
    pub character: Option<Id>,
}

impl Player {
    pub fn new(refill: Option<Refill>, outfits: HashMap<Id, Id>) -> Self {
        let spawn = content::get().practice_zone.spawn;
        Self { phase: Phase::default(), input: None, input_history: super::input::History::default(), position: spawn,
            origin: spawn.position, health: INITIAL_HEALTH as f32, damaged_at: 0, regenerated_until: 0, incarnation: 0,
            position_correction: None, clock: Clock::default(), action: None,
            navigation: None, weapon: None, weapon_state: None, equip: None, loadout: None, loadout_contents: None,
            respawn_loadout: None, custom_loadouts: HashMap::new(), characters: HashMap::new(), faction: None, applied: None,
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

    /// Whether the applied faction has this passive talent.
    pub fn has_talent(&self, talent: Id) -> bool {
        self.applied.and_then(|applied| content::get().faction(applied.faction))
            .is_some_and(|faction| faction.talents.iter().any(|known| known.id == talent))
    }

    /// Headshots on a Hard Headed player deal no head multiplier.
    pub fn ignores_headshot_multiplier(&self) -> bool {
        self.has_talent(super::talents::HARD_HEADED)
    }

    pub fn at_full_health(&self, build: &Build) -> bool {
        self.health >= max_health(build, self.applied.map(|applied| applied.faction)) as f32
    }

    /// Heals up to the faction's maximum; true when the shown health changed.
    pub fn heal(&mut self, build: &Build, amount: f32) -> bool {
        let before = self.shown_health();
        let max = max_health(build, self.applied.map(|applied| applied.faction)) as f32;
        self.health = (self.health + amount).min(max).max(self.health);
        self.shown_health() != before
    }

    pub fn alive(&self) -> bool {
        self.phase == Phase::Playing && self.health > 0.
    }

    /// The health clients see: the HUD and other players' soldiers.
    pub fn shown_health(&self) -> i32 {
        self.health.ceil() as i32
    }

    /// Removes up to the remaining health; returns the damage applied and the shown health lost.
    pub fn take_damage(&mut self, amount: f32, server_clock: u64) -> (f32, i32) {
        let before = self.shown_health();
        let applied = amount.min(self.health);
        self.health -= applied;
        (self.damaged_at, self.regenerated_until) = (server_clock, server_clock);
        (applied, before - self.shown_health())
    }

    /// Regenerates a living player's health once the regeneration delay after the latest damage
    /// has passed; true when the shown health changed.
    pub fn regenerate(&mut self, build: &Build, server_clock: u64) -> bool {
        let regen = &build.combat.health_regen;
        let Some(applied) = self.applied.filter(|_| self.alive()) else { return false };
        let max = max_health(build, Some(applied.faction)) as f32;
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
        self.abilities.on_skill_start(build, &mut self.inventory, request, ids, now)
    }

    pub fn on_skill_object(&mut self, build: &Build, request: &skills::ObjectRequest, ids: &mut IdTable) -> anyhow::Result<Option<Vec<u8>>> {
        self.playing()?;
        self.abilities.on_object(build, request, ids)
    }

    /// Records character and faction choices; a delayed request cannot replace a newer selection.
    pub fn on_faction_requests(&mut self, requests: &[FactionRequest]) {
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
    }

    /// Grants a selected loadout; None when it is the loadout the player already has.
    pub fn select(&mut self, build: &Build, loadout: LoadoutId, ids: &mut IdTable) -> anyhow::Result<Option<Vec<u8>>> {
        let contents = self.resolve(build, loadout).context("loadout has unsupported weapons or gadget")?;
        if self.loadout == Some(loadout) && self.loadout_contents.as_ref() == Some(&contents) { return Ok(None); }
        let granted = self.grant(build, &contents, ids)?;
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
                let frames = self.grant(build, &contents, ids)?;
                self.loadout = Some(loadout);
                self.respawn_loadout = None;
                frames
            }
            None => Vec::new(),
        };
        frames.extend(self.abilities.stop_ultimate(build, ids));
        frames.extend(self.apply_faction(build, ids, server_clock));
        Ok(frames)
    }

    /// An actual spawn restores vitals and supplies; immediate loadout changes do not.
    pub fn respawn(&mut self, build: &Build, spawn: content::Spawn, ids: &mut IdTable, server_clock: u64)
        -> anyhow::Result<Vec<u8>> {
        self.playing()?;
        self.respawn_loadout = Some(self.respawn_loadout.or(self.loadout).context("the player has no selected loadout")?);
        let mut frames = self.on_respawn(build, ids, server_clock)?;
        frames.extend(self.admin_heal(build, ids, server_clock)?);
        frames.extend(events::stamina_snapshot(build, LOCAL_PLAYER, build.practice.initial_stamina, ids));
        frames.extend(ExitAfterlife::spawn(LOCAL_PLAYER, spawn).message(build, ids));
        self.position_correction = Some(spawn);
        self.position = spawn;
        self.incarnation += 1;
        Ok(frames)
    }

    /// Grant skills before confirming faction, character and outfit with immediate actions.
    /// Only changed selections are sent.
    pub fn apply_faction(&mut self, build: &Build, ids: &mut IdTable, server_clock: u64) -> Vec<u8> {
        let Some((faction, requested, _)) = self.faction else { return Vec::new() };
        let Some(data) = content::get().faction(faction) else { return Vec::new() };
        let Some(ability) = data.ability(requested) else { return Vec::new() };
        let wanted = Applied { faction, ability, character: self.character() };
        let previous = self.applied;
        if previous == Some(wanted) {
            return Vec::new();
        }
        let mut frames = Vec::new();
        let faction_changed = previous.is_none_or(|applied| (applied.faction, applied.ability) != (faction, ability));
        let character_changed = wanted.character.filter(|&character| previous.is_none_or(|applied| applied.character != Some(character)));
        if faction_changed {
            frames.extend(self.abilities.end_skill_uses(build, ids));
            frames.extend(self.inventory.grant_skills(build, LOCAL_PLAYER, ability, data.ultimate, ids));
        }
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
        if faction_changed {
            let skills = self.inventory.skill_items().expect("granted skills");
            let update = FactionUpdate { ability, skills, skill_modules: self.inventory.skill_modules(),
                ..FactionUpdate::new(FactionUpdate::FACTION, faction) };
            frames.extend(update.message(build, LOCAL_PLAYER, self.inventory.sequence(), ids));
        }
        // Ability and character changes within a faction keep its passive talents running.
        if previous.is_none_or(|applied| applied.faction != faction) {
            frames.extend(self.talents.apply(build, data, &mut self.inventory, ids));
            // As at a spawn, the player starts the new faction at its full health.
            self.health = max_health(build, Some(faction)) as f32;
            frames.extend(self.health_snapshot(build, ids, server_clock));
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
            LoadoutId::Custom(index) => {
                if index >= build.custom_loadouts.count { return None; }
                self.custom_loadouts.get(&index).cloned()
                    .unwrap_or_else(|| CustomLoadout::new(&build.custom_loadouts.default)).inventory()?
            }
        })
    }

    fn grant(&mut self, build: &Build, loadout: &content::Loadout, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
        let granted = self.inventory.grant(build, LOCAL_PLAYER, loadout, ids)?;
        self.loadout_contents = Some(loadout.clone());
        let mut frames = self.abilities.stop_ultimate(build, ids);
        frames.extend(granted);
        self.abilities.end_gadget_refill();
        Ok(frames)
    }

    pub fn admin_health(&mut self, build: &Build, health: i32, ids: &IdTable, server_clock: u64) -> anyhow::Result<Vec<u8>> {
        self.playing()?;
        // Lowered health regenerates after the delay, as after damage.
        if (health as f32) < self.health { (self.damaged_at, self.regenerated_until) = (server_clock, server_clock); }
        self.health = health as f32;
        Ok(self.health_snapshot(build, ids, server_clock))
    }

    pub fn admin_heal(&mut self, build: &Build, ids: &IdTable, server_clock: u64) -> anyhow::Result<Vec<u8>> {
        self.admin_health(build, max_health(build, self.applied.map(|applied| applied.faction)), ids, server_clock)
    }

    pub fn admin_refill(&mut self, build: &Build, ids: &IdTable) -> anyhow::Result<Vec<u8>> {
        self.playing()?;
        self.inventory.refill_magazines();
        self.inventory.replenish_reserves();
        let mut frames = self.inventory.snapshot(build, LOCAL_PLAYER, ids);
        frames.extend(self.inventory.replenish_gadget(build, LOCAL_PLAYER, ids));
        Ok(frames)
    }
}

fn max_health(build: &Build, faction: Option<i32>) -> i32 {
    faction.and_then(|faction| build.faction_max_health.get(&faction).copied()).unwrap_or(INITIAL_HEALTH)
}
