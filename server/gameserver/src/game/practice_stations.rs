//! Original Practice station props and owner-scoped HUD state on area transitions.
//! Range targets are owned by the station; timed challenges remain separate.

use crate::{build::Build, content};
use crate::wire::IdTable;

use super::{data_storage::{self, Item, Value}, events, practice_horde::{self, Horde}, practice_targets::Targets};

/// The original movement-course script (`scr_trainingfield_movementzone`) writes all of its
/// zone values with every update. Free mode, no run: its initial best time is 1800 s and its
/// target list holds 18 props.
const MOVEMENT_IDLE: [(&str, Value<'static>); 10] = [
    ("myIsStartingCountdownRun", Value::Bool(false)),
    ("myIsChallengeRun", Value::Bool(false)),
    ("myTutorialCrouch", Value::Bool(true)),
    ("myCountdownTime", Value::Float(0.)),
    ("myIsFailingChallengeMZ", Value::Bool(false)),
    ("myTimer", Value::Float(0.)),
    ("myBestTimer", Value::Float(1800.)),
    ("myTargetsKilled", Value::Int(0)),
    ("myTargetsCount", Value::Int(18)),
    ("myPenaltyTime", Value::Int(0)),
];

#[derive(Debug, Clone, PartialEq)]
pub struct Stations {
    inside: Vec<bool>,
    pub targets: Targets,
    /// The unreleased zombie horde, present when the backend enables the easter egg.
    pub horde: Option<Horde>,
}

impl Default for Stations {
    fn default() -> Self {
        let zone = &content::get().practice_zone;
        Self { inside: zone.stations.iter().map(|station| station.volume.contains(zone.spawn.position)).collect(),
            targets: Targets::default(), horde: None }
    }
}

impl Stations {
    pub fn initialize(&mut self, build: &Build, ids: &mut IdTable, position: [f32; 3]) -> Vec<u8> {
        let mut frames = self.targets.initialize(build, ids);
        match (&mut self.horde, &build.practice.horde) {
            (Some(horde), _) => frames.extend(horde.reset(build, ids)),
            (None, Some(props)) => frames.extend(practice_horde::hide(props, build, ids)),
            (None, None) => {}
        }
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
            frames.extend(events::announce(build, ids, &[station.owner]));
            let mut fields = vec![("myIsPlayerInsideZone", Value::Bool(inside))];
            if station.kind == 3 {
                fields.push(("myButtonAction", Value::Text("UIScoreboardInGame")));
            }
            if station.kind == 0 {
                fields.extend(MOVEMENT_IDLE);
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
