//! Lum Hunt's power-ups (`scr_pvp_gm_012_inworldspawning`): health and weapon pickups at fixed places. Each first
//! appears `respawn_ms` into play and returns that long after it was collected.

use std::time::{Duration, Instant};

use crate::build::{Build, PowerUpKind, PowerUpPlace, PowerUpRules};
use crate::wire::{Id, IdTable};
use super::team::Team;
use super::world::LOCAL_PLAYER;

/// A soldier's height: some power-ups float above jump pads, so any part of the body may reach them.
const HEIGHT: f32 = 1.8;
/// Session-scoped power-up props.
const FIRST_POWER_UP: u64 = 0xB_8000_0000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PowerUp {
    pub prop: Id,
    pub kind: PowerUpKind,
    pub position: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Place {
    Empty { until: Option<Instant> },
    Filled(PowerUp),
}

/// What one tick changed: the power-ups that appeared and those collected, with their collectors.
#[derive(Debug, Default, PartialEq)]
pub struct Update {
    pub appeared: Vec<PowerUp>,
    pub collected: Vec<(PowerUp, usize)>,
}

pub struct PowerUps {
    rules: &'static PowerUpRules,
    places: Vec<(&'static PowerUpPlace, Place)>,
    next: u64,
}

impl PowerUps {
    pub fn new(rules: &'static PowerUpRules, places: &'static [PowerUpPlace]) -> Self {
        Self { rules, places: places.iter().map(|place| (place, Place::Empty { until: None })).collect(), next: 0 }
    }

    pub fn rules(&self) -> &'static PowerUpRules { self.rules }

    pub fn lying(&self) -> Vec<PowerUp> {
        self.places.iter().filter_map(|(_, place)| match place { Place::Filled(power_up) => Some(*power_up), Place::Empty { .. } => None }).collect()
    }

    pub fn tick(&mut self, now: Instant, soldiers: &[(usize, Team, [f32; 3])]) -> Update {
        let mut update = Update::default();
        let respawn = Duration::from_millis(self.rules.respawn_ms);
        for (data, place) in &mut self.places {
            match *place {
                Place::Empty { until: None } => *place = Place::Empty { until: Some(now + respawn) },
                Place::Empty { until: Some(until) } if now >= until => {
                    let power_up = PowerUp { prop: Id { low: FIRST_POWER_UP | self.next, ..LOCAL_PLAYER }, kind: data.kind, position: data.position };
                    self.next += 1;
                    *place = Place::Filled(power_up);
                    update.appeared.push(power_up);
                }
                Place::Empty { .. } => {}
                Place::Filled(power_up) => {
                    let [x, y, z] = power_up.position;
                    let off = |feet: [f32; 3]| (feet[0] - x).hypot(feet[2] - z).hypot(y - y.clamp(feet[1], feet[1] + HEIGHT));
                    let collector = soldiers.iter().filter(|(_, _, feet)| off(*feet) <= self.rules.radius).min_by(|a, b| off(a.2).total_cmp(&off(b.2)));
                    if let Some(&(conn, _, _)) = collector {
                        *place = Place::Empty { until: Some(now + respawn) };
                        update.collected.push((power_up, conn));
                    }
                }
            }
        }
        update
    }

    pub fn show(&self, build: &Build, power_ups: &[PowerUp], ids: &mut IdTable) -> Vec<u8> {
        if power_ups.is_empty() { return Vec::new(); }
        let props: Vec<Id> = power_ups.iter().map(|power_up| power_up.prop).collect();
        let mut frames = super::events::announce(build, ids, &props);
        for power_up in power_ups {
            frames.extend(super::trophy::spawn_props(build, self.rules.prop(power_up.kind), &[(power_up.prop, power_up.position)], ids));
        }
        frames.extend(super::trophy::dynamic_props(build, &props, true, 0, ids));
        frames
    }

    pub fn hide(build: &Build, power_ups: impl Iterator<Item = PowerUp>, ids: &IdTable) -> Vec<u8> {
        let props: Vec<Id> = power_ups.map(|power_up| power_up.prop).filter(|&prop| ids.index(prop).is_some()).collect();
        if props.is_empty() { return Vec::new(); }
        let mut frames = super::trophy::remove_props(build, &props, ids);
        frames.extend(super::trophy::dynamic_props(build, &props, false, 0, ids));
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;

    #[test]
    fn power_ups_appear_late_and_return_after_a_pickup() {
        let build = season3();
        let rules = build.matchmaking.modes.iter().find(|mode| mode.key == "lum-hunt").unwrap().rules.as_ref().unwrap()
            .hot_shot.as_ref().unwrap().lums.as_ref().unwrap().power_ups.as_ref().unwrap();
        let places = &build.matchmaking.maps.iter().find(|map| map.key == "enchanted-forest").unwrap().loading.as_ref().unwrap().power_ups;
        assert_eq!(places.iter().map(|place| place.kind).collect::<Vec<_>>(), [PowerUpKind::Weapon, PowerUpKind::Health]);
        let mut power_ups = PowerUps::new(rules, places);
        let (start, respawn) = (Instant::now(), Duration::from_millis(rules.respawn_ms));
        let soldiers = [(3, Team::Bravo, places[1].position), (4, Team::Alpha, [places[1].position[0] + 1., places[1].position[1], places[1].position[2]])];
        assert_eq!(power_ups.tick(start, &soldiers), Update::default());
        assert_eq!(power_ups.tick(start + respawn, &soldiers).appeared.len(), 2);
        let update = power_ups.tick(start + respawn, &soldiers);
        assert_eq!(update.collected.iter().map(|&(power_up, conn)| (power_up.kind, conn)).collect::<Vec<_>>(), [(PowerUpKind::Health, 3)]);
        assert_eq!(power_ups.lying().len(), 1);
        assert_eq!(power_ups.tick(start + respawn * 2, &[]).appeared.len(), 1, "it returns to its place");
    }
}
