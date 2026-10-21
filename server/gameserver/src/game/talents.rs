//! Passive faction talents in any game mode. Each talent's script runs in the client and
//! applies its bonuses and drawbacks with the values of that build; the server starts the
//! scripts with the faction and stops them when the faction changes.

use crate::build::Build;
use crate::content::Faction;
use crate::wire::{Id, IdTable};

use super::events;
use super::inventory::Inventory;
use super::skills;
use super::world::LOCAL_PLAYER;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Talents {
    /// Server instances of the running talent scripts.
    running: Vec<Id>,
}

impl Talents {
    /// Replaces the running talent scripts with the faction's.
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
