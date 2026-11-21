//! Server-owned flights of paid skill-weapon rounds.

use super::{Argument, StartRequest};
use crate::{build::Build, content::ProjectileWeapon, game::events, wire::{Id, IdTable}};

const GRAVITY: f32 = 9.81;

pub fn throw_position(origin: [f32; 3], direction: [f32; 3], speed: f32, mass: f32, elapsed_ms: u64) -> [f32; 3] {
    let seconds = elapsed_ms as f32 / 1000.;
    std::array::from_fn(|i| origin[i] + direction[i] * speed * seconds
        - if i == 1 { 0.5 * GRAVITY * mass * seconds * seconds } else { 0. })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Flight {
    pub weapon: Id,
    pub config: ProjectileWeapon,
    pub origin: [f32; 3],
    pub position: [f32; 3],
    direction: [f32; 3],
    velocity: [f32; 3],
    pub started: u64,
    pub stepped: u64,
    pub bounces: u32,
    /// A pass-through blade damages each life once, even across several world ticks.
    pub hit: Vec<(usize, u64)>,
}

impl Flight {
    pub fn new(weapon: Id, config: ProjectileWeapon, origin: [f32; 3], end: [f32; 3], now: u64) -> Option<Self> {
        let delta: [f32; 3] = std::array::from_fn(|i| end[i] - origin[i]);
        let length = delta.iter().map(|v| v * v).sum::<f32>().sqrt();
        if length < 0.001 { return None; }
        let direction = delta.map(|v| v / length);
        Some(Self { weapon, config, origin, position: origin, direction, velocity: direction.map(|v| v * config.speed),
            started: now, stepped: now, bounces: 0, hit: Vec::new() })
    }

    pub fn expired(&self, now: u64) -> bool { now.saturating_sub(self.started) >= self.config.lifetime_ms }
    pub fn armed(&self) -> bool { distance(self.origin, self.position) > self.config.arming_distance }
    pub fn damage(&self) -> f32 { (self.config.damage + self.bounces as f32 * self.config.damage_per_bounce).max(self.config.min_damage) }

    /// Small fixed steps keep collision independent of the world's tick interval.
    pub fn advance(&mut self, now: u64) -> [f32; 3] {
        let until = now.min(self.stepped + 25).min(self.started + self.config.lifetime_ms);
        let seconds = (until - self.stepped) as f32 / 1000.;
        let accelerating = until.min(self.started + self.config.acceleration_ms)
            .saturating_sub(self.stepped) as f32 / 1000.;
        let to = std::array::from_fn(|i| self.position[i] + self.velocity[i] * seconds
            + self.direction[i] * 0.5 * self.config.acceleration * accelerating * accelerating
            - if i == 1 { 0.5 * GRAVITY * self.config.mass * seconds * seconds } else { 0. });
        for i in 0..3 { self.velocity[i] += self.direction[i] * self.config.acceleration * accelerating; }
        self.velocity[1] -= GRAVITY * self.config.mass * seconds;
        self.stepped = until;
        to
    }

    pub fn bounce(&mut self, point: [f32; 3], normal: [f32; 3]) -> bool {
        if self.bounces >= self.config.max_bounces { return false; }
        let dot: f32 = self.velocity.iter().zip(normal).map(|(a, b)| a * b).sum();
        for (velocity, normal) in self.velocity.iter_mut().zip(normal) { *velocity -= 2. * dot * normal; }
        let speed = self.velocity.iter().map(|v| v * v).sum::<f32>().sqrt();
        self.direction = self.velocity.map(|v| v / speed);
        self.position = std::array::from_fn(|i| point[i] + self.direction[i] * 0.01);
        self.bounces += 1;
        true
    }
}

impl Flight {
    /// Starts the round's impact graph where the server's flight exploded; the client runs its
    /// explosion effects from the thrown-style `DeployInfo`.
    pub fn impact_start(&self, build: &Build, ids: &mut IdTable, actor: Id, instance: Id) -> Vec<u8> {
        let script = self.config.round_scripts[1];
        let mut frames = events::announce(build, ids, &[script, instance]);
        frames.extend(StartRequest { actor, scripts: [script, Id::NULL, Id::NULL], instance,
            arguments: vec![deploy_info(self.weapon, self.position, self.direction)],
            flags: 0, reused_instance: false }.message(ids, build));
        frames
    }
}

pub fn deploy_info(weapon: Id, [x, y, z]: [f32; 3], [dx, dy, dz]: [f32; 3]) -> Argument {
        let text = format!(
            "{{ BodyPartUID = #00000000000000000000000000000000, HitEntity = #00000000000000000000000000000000, \
            HitEntityTransform = {{ 1 0 0 0, 0 1 0 0, 0 0 1 0, 0 0 0 1, }}, HitSurfaceNormal = 0 1 0, ThrowId = 0, \
            TimeLeftMS = 0, TrajectoryDirectionOnEnd = {dx} {dy} {dz}, \
            Transform = {{ 1 0 0 {x}, 0 1 0 {y}, 0 0 1 {z}, 0 0 0 1, }}, Type = \"Ballistic\", \
            WeaponItemTypeUID = #{}, myDeploymentTimestamp = l0, myFireEventIndex = 0, \
            myInitialOrientation = 0 0 0, myOvercooked = false, myTimedOut = false, }}", weapon.to_guid());
    Argument { type_name: "SkillScriptDeployInfoDataType".to_owned(), text }
}

/// The muzzle position and launch direction of a round's `DeployInfo` (its transform and
/// `TrajectoryDirectionOnEnd`).
pub fn launch(text: &str) -> Option<([f32; 3], [f32; 3])> {
    let vector = |rest: &str| -> Option<[f32; 3]> {
        let mut parts = rest.split_whitespace().map(|part| part.trim_end_matches(',').parse::<f32>());
        Some([parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?])
    };
    let (_, matrix) = text.split_once(" Transform = { ")?;
    let mut origin = [0.; 3];
    for (row, line) in matrix.split(", ").take(3).enumerate() {
        origin[row] = line.split_whitespace().nth(3)?.parse().ok()?;
    }
    let (_, direction) = text.split_once("TrajectoryDirectionOnEnd = ")?;
    Some((origin, vector(direction)?))
}

/// The horizontal facing of a `DeployInfo` transform: its third column (rows 0 and 2), normalized.
pub fn facing(text: &str) -> Option<[f32; 3]> {
    let (_, matrix) = text.split_once(" Transform = { ")?;
    let rows: Vec<&str> = matrix.split(", ").take(3).collect();
    let cell = |row: usize| -> Option<f32> { rows.get(row)?.split_whitespace().nth(2)?.parse().ok() };
    let (x, z) = (cell(0)?, cell(2)?);
    let length = (x * x + z * z).sqrt();
    (length > 1e-3).then(|| [x / length, 0., z / length])
}

pub fn distance(a: [f32; 3], b: [f32; 3]) -> f32 { a.iter().zip(b).map(|(a, b)| (a - b).powi(2)).sum::<f32>().sqrt() }

/// Entry into a standing soldier's expanded bounds. A swept test cannot skip a target between ticks.
pub fn soldier(from: [f32; 3], to: [f32; 3], feet: [f32; 3], radius: f32) -> Option<f32> {
    let min = [feet[0] - 0.4 - radius, feet[1] - radius, feet[2] - 0.4 - radius];
    let max = [feet[0] + 0.4 + radius, feet[1] + 1.8 + radius, feet[2] + 0.4 + radius];
    let (mut near, mut far) = (0f32, 1f32);
    for i in 0..3 {
        let d = to[i] - from[i];
        if d.abs() < 1e-6 {
            if from[i] < min[i] || from[i] > max[i] { return None; }
        } else {
            let (a, b) = ((min[i] - from[i]) / d, (max[i] - from[i]) / d);
            near = near.max(a.min(b));
            far = far.min(a.max(b));
            if near > far { return None; }
        }
    }
    Some(near)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuriken_flight_matches_the_captured_impact() {
        use crate::{build::season3, game::{input, world::LOCAL_PLAYER}, wire::Message};
        let frame = Message::parse(&fixture!("season3-shuriken-throw-input")).unwrap();
        let request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let frame = Message::parse(&fixture!("season3-shuriken-impact-input")).unwrap();
        let impact = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().impacts.remove(0);
        let item = Id::from_guid("E514ACF964F528D800063CA415DE0130").unwrap();
        let Some(crate::content::Mechanic::ThrownScript(thrown)) = crate::content::get().ability(item).unwrap().mechanic else { panic!("Shuriken") };
        let direct = thrown.direct_damage.unwrap();
        let expected = throw_position(request.origin, request.direction, direct.speed, direct.mass, (impact.impact_at - impact.started_at) as u64);
        assert!(distance(expected, impact.position) < 0.01, "captured flight: {expected:?} vs {:?}", impact.position);
    }

    fn config(item: &str) -> ProjectileWeapon {
        crate::build::season3().projectile_weapons[&Id::from_guid(item).unwrap()]
    }

    #[test]
    fn grenade_drop_and_strict_four_metre_arming_are_authoritative() {
        let config = config("D67852696024474E0002D00AF381C1B0");
        let mut flight = Flight::new(Id::NULL, config, [0.; 3], [100., 0., 0.], 0).unwrap();
        assert!(!flight.armed());
        while flight.stepped < 1000 { flight.position = flight.advance(1000); }
        assert!((flight.position[0] - 35.).abs() < 0.001);
        assert!((flight.position[1] + 9.81 * 1.4 / 2.).abs() < 0.001);
        flight.position = [4., 0., 0.]; assert!(!flight.armed());
        flight.position = [4.001, 0., 0.]; assert!(flight.armed());
        assert_eq!(flight.damage(), 120.);
        assert!(!flight.bounce([4.; 3], [1., 0., 0.]));
    }

    #[test]
    fn blade_decelerates_reflects_loses_damage_and_expires_without_input() {
        let config = config("D68B02A460181F030002CF215D01EDB2");
        let mut blade = Flight::new(Id::NULL, config, [0.; 3], [100., 0., 0.], 50).unwrap();
        while blade.stepped < 1050 { blade.position = blade.advance(1050); }
        assert!((blade.position[0] - 28.125).abs() < 0.001);
        assert_eq!(blade.position[1], 0.);
        assert_eq!(blade.damage(), 140.);
        assert!(blade.bounce(blade.position, [1., 0., 0.]));
        assert_eq!(blade.damage(), 125.);
        let previous = blade.position;
        blade.position = blade.advance(1075);
        assert!(blade.position[0] < previous[0]);
        while blade.bounces < 25 { assert!(blade.bounce(blade.position, [1., 0., 0.])); }
        assert_eq!(blade.damage(), 50.);
        assert!(!blade.bounce(blade.position, [1., 0., 0.]));
        assert!(!blade.expired(10049)); assert!(blade.expired(10050));
    }

    #[test]
    fn a_round_launch_is_read_from_its_deploy_info() {
        let text = "{ HitEntityTransform = { 1 0 0 0, 0 1 0 0, 0 0 1 0, 0 0 0 1, }, TrajectoryDirectionOnEnd = 0.5 -0.25 0.75,             Transform = { 1 0 0 -1790.5, 0 1 -0 -4.5, 0 0 1 775.25, 0 0 0 1, }, Type = \"Ballistic\", }";
        assert_eq!(launch(text), Some(([-1790.5, -4.5, 775.25], [0.5, -0.25, 0.75])));
        assert_eq!(launch("{ Transform = { 1 0 0 x, }"), None);
        let drone_swarm = "{ Transform = { 0.58978826 -0 0.807558 -1836.4, 0 1 0 -6.4928188, -0.807558 -0 0.58978826 746.79999, 0 0 0 1, }, }";
        let [x, _, z] = facing(drone_swarm).unwrap();
        assert!((x - 0.94f32.sin()).abs() < 1e-3 && (z - 0.94f32.cos()).abs() < 1e-3, "heading 0.94");
    }

    #[test]
    fn swept_projectile_cannot_skip_a_player_and_rejects_parallel_misses() {
        assert!(soldier([-10., 1., 0.], [10., 1., 0.], [0.; 3], 0.2).is_some());
        assert!(soldier([-10., 1., 2.], [10., 1., 2.], [0.; 3], 0.2).is_none());
        assert!(soldier([-10., 4., 0.], [10., 4., 0.], [0.; 3], 0.2).is_none());
    }
}
