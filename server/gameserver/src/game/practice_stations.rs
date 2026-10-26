//! Original Practice station props and owner-scoped HUD state on area transitions.
//! Range targets are owned by the station; timed challenges remain separate.

use crate::{build::Build, content};
use crate::wire::IdTable;

use super::{data_storage::{self, Item, Value}, events, practice_targets::Targets};

#[derive(Debug, Clone, PartialEq)]
pub struct Stations {
    inside: Vec<bool>,
    pub targets: Targets,
}

impl Default for Stations {
    fn default() -> Self {
        let zone = &content::get().practice_zone;
        Self { inside: zone.stations.iter().map(|station| station.volume.contains(zone.spawn.position)).collect(),
            targets: Targets::default() }
    }
}

impl Stations {
    pub fn initialize(&mut self, build: &Build, ids: &mut IdTable, position: [f32; 3]) -> Vec<u8> {
        let mut frames = self.targets.initialize(build, ids);
        self.inside.clear();
        frames.extend(self.position(build, ids, position));
        frames
    }

    pub fn inside_classic(&self) -> bool {
        content::get().practice_zone.stations.iter().zip(&self.inside)
            .any(|(station, &inside)| station.kind == 2 && inside)
    }

    pub fn position(&mut self, build: &Build, ids: &mut IdTable, position: [f32; 3]) -> Vec<u8> {
        let stations = &content::get().practice_zone.stations;
        let initial = self.inside.is_empty();
        if initial { self.inside.resize(stations.len(), false); }
        let mut frames = Vec::new();
        for (station, previous) in stations.iter().zip(&mut self.inside) {
            let inside = station.volume.contains(position);
            if !initial && inside == *previous { continue; }
            *previous = inside;
            if station.kind == 3 && inside {
                frames.extend(self.targets.activate_challenge_range(build, ids));
            }
            frames.extend(events::announce(build, ids, &[station.owner]));
            let mut fields = vec![("myIsPlayerInsideZone", Value::Bool(inside))];
            if station.kind == 3 {
                fields.push(("myButtonAction", Value::Text("UIScoreboardInGame")));
            }
            frames.extend(data_storage::update(build, station.owner,
                &[Item { kind: station.kind, fields: &fields }], ids));
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};

    #[test]
    fn station_entry_and_exit_are_sent_once_and_survive_reinitialization() {
        let zone = &content::get().practice_zone;
        let position = [-779.6752, 26., 276.08133];
        for build in [season2(), season3()] {
            let mut stations = Stations::default();
            let mut ids = IdTable::default();
            ids.add(&[crate::wire::Id::NULL]);
            assert!(!stations.initialize(build, &mut ids, zone.spawn.position).is_empty());
            assert!(stations.position(build, &mut ids, zone.spawn.position).is_empty());
            assert!(!stations.position(build, &mut ids, position).is_empty());
            assert_eq!(stations.inside, [true, true, false, false]);
            assert!(stations.position(build, &mut ids, position).is_empty());
            assert!(!stations.position(build, &mut ids, zone.spawn.position).is_empty());
            assert_eq!(stations.inside, [false; 4]);
            assert!(!stations.initialize(build, &mut ids, zone.spawn.position).is_empty());
        }
    }
}
