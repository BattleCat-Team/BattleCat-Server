//! Starts and stops native passive-talent scripts when the faction changes.

use crate::build::Build;
use crate::content::{AreaHeal, Faction, Flash, Lockout};
use crate::wire::{Id, IdTable};

use super::events;
use super::inventory::Inventory;
use super::skills;
use super::world::LOCAL_PLAYER;

/// Hard Headed (Trait008): its script sets PreventHeadshotMultiplierRefCount.
pub const HARD_HEADED: Id = Id { low: 0x93D3_0865_621F_80F4, high: 0x0002_FD4E_3DF9_3C1D };
/// Proximity Heal (factionAttribute_AOEpassiveHeal).
pub const PROXIMITY_HEAL: Id = Id { low: 0x2716_47AA_607E_2581, high: 0x0003_2876_0F6B_D705 };

/// Proximity Heal in both builds: talentrule_ProximityHeal_AOE applies the ProximityHeal status to
/// friendly players, the healer included, in a cylinder of `ProximityHeal_Radius_Final`; its talent
/// rule heals 1 every 0.33 s for `ProximityHeal_Duration_Final`, and statuseffect_proximityheal ends
/// it at full health, on either player's death or beyond the radius from the healer.
pub const PROXIMITY_RADIUS: f32 = 6.;
pub const PROXIMITY_HEIGHT: f32 = 4.;
pub const PROXIMITY_HEAL_PER_TICK: f32 = 1.;
pub const PROXIMITY_TICK_MS: u64 = 330;
pub const PROXIMITY_DURATION_MS: u64 = 100_000;

/// The ProximityHeal status on a player: one healer at a time, as the status blacklists itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProximityHealing {
    /// The healer's connection.
    pub source: usize,
    pub started: u64,
    /// The server clock up to which healing has been applied.
    pub healed_until: u64,
}

/// An ability's healing status on a player.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AreaHealing {
    pub heal: AreaHeal,
    /// The player (connection) who heals: the area's owner, or whoever took the device over.
    pub healer: usize,
    /// The talent-rule instance that shows the status on this player.
    pub instance: Id,
    /// The status graph, started after the client has processed the rule.
    pub graph: Option<Id>,
    pub until: u64,
    /// The server clock up to which healing has been applied.
    pub healed_until: u64,
    /// Damage cancels the status even if another heal has already restored the lost health.
    pub damage_sequence: u64,
}

/// The HUD-disruption status a hostile Lockout leaves on a player. Its talent rule runs after the
/// player's death, so only the clock ends it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Disruption {
    pub lockout: Lockout,
    /// The talent-rule instance that shows the status on this player.
    pub instance: Id,
    /// The status graph, started after the client has processed the rule.
    pub graph: Option<Id>,
    pub until: u64,
    pub shock: Option<Shock>,
}

/// A riding Spiderbot's shock: it damages in ticks and ends with the bot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shock {
    /// The bot: its owner's connection and deployment instance.
    pub bot: (usize, Id),
    /// The player it works for, and the Spiderbot item for the kill feed.
    pub source: usize,
    pub weapon: Id,
    pub tick_damage: f32,
    pub tick_ms: u64,
    pub next_tick: u64,
}

/// A flashbang look-at script started on this player, waiting for the camera report that decides the blind.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlashLook {
    pub instance: Id,
    pub flash: Flash,
    pub position: [f32; 3],
    /// Only hostile victims get the status (its talent rule targets no friendly agents).
    pub blinds: bool,
    /// The script finishes 5 s after it starts.
    pub until: u64,
}

/// A flashbang's `Blind` status on this player.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blind {
    pub flash: Flash,
    pub instance: Id,
    /// The status graph, started after the client has processed the rule.
    pub graph: Option<Id>,
    pub until: u64,
}

impl Blind {
    /// Starts the status graph one tick after the rule, and ends both when the status runs out.
    pub fn tick(blind: &mut Option<Blind>, build: &Build, inventory: &mut Inventory, ids: &mut IdTable, now: u64) -> Vec<u8> {
        let Some(status) = blind.as_mut() else { return Vec::new() };
        let mut frames = Vec::new();
        if now >= status.until {
            frames.extend(events::talent_rule(build, LOCAL_PLAYER, status.instance, status.flash.status_action, events::TalentRuleState::End, ids));
            if let Some(graph) = status.graph { frames.extend(skills::stop(build, LOCAL_PLAYER, graph, ids)); }
            *blind = None;
        } else if status.graph.is_none() {
            let graph = inventory.instance();
            frames.extend(events::announce(build, ids, &[status.flash.status_script, graph]));
            frames.extend(skills::start_for_rule(build, LOCAL_PLAYER, status.flash.status_script, graph, status.instance, ids));
            status.graph = Some(graph);
        }
        frames
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Talents {
    running: Vec<Id>,
}

impl Talents {
    pub fn apply(&mut self, build: &Build, faction: &Faction, inventory: &mut Inventory, ids: &mut IdTable) -> Vec<u8> {
        let mut frames = Vec::new();
        for instance in self.running.drain(..) {
            frames.extend(skills::stop(build, LOCAL_PLAYER, instance, ids));
        }
        for script in faction.talents.iter().filter_map(|talent| talent.script) {
            let instance = inventory.instance();
            frames.extend(events::announce(build, ids, &[script, instance]));
            frames.extend(skills::start(build, LOCAL_PLAYER, script, instance, ids));
            self.running.push(instance);
        }
        frames
    }
}
