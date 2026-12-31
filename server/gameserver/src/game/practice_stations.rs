//! Original Practice station props and owner-scoped HUD state on area transitions.
//! Range targets are owned by the station; the timed runs keep their own state.

use crate::{build::Build, content};
use crate::wire::{Id, IdTable};

use super::{data_storage::{self, Item, Value}, events, practice_courses::{AssaultCourse, CHALLENGE_SWITCH, RangeChallenge}, practice_horde::Horde, practice_targets::Targets};

/// The HUD data types of the two timed runs' stations.
const COURSE: i32 = 0;
const CHALLENGE: i32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct Stations {
    inside: Vec<bool>,
    pub targets: Targets,
    pub course: Option<AssaultCourse>,
    pub challenge: Option<RangeChallenge>,
    /// The unreleased zombie horde, present when the backend enables the easter egg.
    pub horde: Option<Horde>,
    /// This player gets bots in the "Abilities & Ultras" area.
    pub ability_bots: bool,
}

impl Default for Stations {
    fn default() -> Self {
        let zone = &content::get().practice_zone;
        let station = |kind| zone.stations.iter().find(|station| station.kind == kind).map(|station| (station.owner, station.volume.clone()));
        Self { inside: zone.stations.iter().map(|station| station.volume.contains(zone.spawn.position)).collect(),
            targets: Targets::default(), course: station(COURSE).map(|(owner, volume)| AssaultCourse::new(owner, volume)),
            challenge: station(CHALLENGE).map(|(owner, volume)| RangeChallenge::new(owner, volume)), horde: None, ability_bots: false }
    }
}

impl Stations {
    pub fn initialize(&mut self, build: &Build, ids: &mut IdTable, position: [f32; 3]) -> Vec<u8> {
        let mut frames = self.targets.initialize(build, ids);
        if let Some(horde) = &mut self.horde { horde.reset(); }
        if let Some(course) = &mut self.course { frames.extend(course.initialize(build, ids)); }
        if let Some(challenge) = &mut self.challenge { frames.extend(challenge.initialize(build, ids)); }
        self.inside.clear();
        frames.extend(self.position(build, ids, position));
        frames
    }

    /// Advances the targets and the timed runs of a player at `position`.
    pub fn tick(&mut self, build: &Build, ids: &mut IdTable, now: u64, clock: i64, position: [f32; 3]) -> Vec<u8> {
        let mut frames = self.targets.tick(build, ids, now, clock);
        if let Some(course) = &mut self.course { frames.extend(course.tick(build, ids, now, position)); }
        if let Some(challenge) = &mut self.challenge { frames.extend(challenge.tick(build, ids, &mut self.targets, now, clock, position)); }
        frames
    }

    /// The player's use of a prop.
    pub fn interact(&mut self, build: &Build, ids: &mut IdTable, prop: Id, now: u64, clock: i64) -> Vec<u8> {
        let mut frames = self.hit(build, ids, prop, now);
        if prop == CHALLENGE_SWITCH && let Some(challenge) = &mut self.challenge {
            frames.extend(challenge.press(build, ids, &mut self.targets, now, clock));
        }
        frames
    }

    /// The player's hit on a prop.
    pub fn hit(&mut self, build: &Build, ids: &IdTable, prop: Id, now: u64) -> Vec<u8> {
        self.course.as_mut().map_or_else(Vec::new, |course| course.hit(build, ids, prop, now))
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
            // The timed runs show their own state.
            if matches!(station.kind, COURSE | CHALLENGE) { continue; }
            frames.extend(events::announce(build, ids, &[station.owner]));
            let fields = [("myIsPlayerInsideZone", Value::Bool(inside))];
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
