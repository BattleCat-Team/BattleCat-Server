//! Starts and stops native passive-talent scripts when the faction changes.

use crate::build::Build;
use crate::content::Faction;
use crate::wire::{Id, IdTable};

use super::events;
use super::inventory::Inventory;
use super::skills;
use super::world::LOCAL_PLAYER;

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
