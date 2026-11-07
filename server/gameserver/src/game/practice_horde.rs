//! WIP: the unreleased Practice Zone horde (`scr_trainingfield_rabbidzombieattack`): waves of zombie
//! NPCs that hunt the player. The original server script spawned NPC fireteams at map portal
//! groups; those portals are not extracted, so zombies appear on a ring around the player.
//! Numbers below are the script's own defaults unless noted.

use crate::{build::{Build, CombatBonus}, content::{RangeHitbox, Spawn, TargetPart}, wire::{Id, IdTable}};
use super::{actions::WeaponAction, damage_feedback, events, npc::{MotionPlan, Npc}, practice_targets, score_feedback, world::LOCAL_PLAYER};

/// `NPC_Hostile_Default_Zombie` and its faction.
const ZOMBIE_NPC: &str = "3E68BC3A66E873FC000979E4FFF7BBE5";
const ZOMBIE_FACTION: &str = "3E68BC3A66EDD7D700036C9D5C851D84";
/// `npc_zombie_progression` base health.
const ZOMBIE_HEALTH: f32 = 160.;
/// The original despawns a dead zombie after `myDespawnTimeOverride`.
const DESPAWN_MS: u64 = 2500;

/// Wave size by wave number (script input 141) and living zombies at a time (input 142).
const WAVE_SIZE: [(f32, f32); 17] = [(1., 6.), (2., 8.), (3., 12.), (4., 18.), (5., 24.), (6., 30.), (7., 36.), (8., 45.), (9., 55.),
    (10., 70.), (11., 85.), (12., 100.), (13., 115.), (14., 130.), (15., 150.), (25., 400.), (50., 1200.)];
const FIRETEAM_SIZE: [(f32, f32); 3] = [(1., 6.), (9., 22.), (13., 30.)];
/// The script's absolute cap on living NPCs (input 140).
const MAX_ALIVE: f32 = 30.;
/// More zombies spawn while the living ones are at most this share of the wave's fireteam size.
const REINFORCE_THRESHOLD: f32 = 0.8;
const WAVE_PAUSE_MS: u64 = 8000;
/// Not in the script: the wait after joining before wave 1, and the zombies' own pace and bite.
const START_DELAY_MS: u64 = 10_000;
const WALK_SPEED: f32 = 3.;
const SPRINT_SPEED: f32 = 5.;
const SPRINT_DISTANCE: f32 = 15.;
const MELEE_RANGE: f32 = 1.5;
const MELEE_DAMAGE: f32 = 10.;
const MELEE_INTERVAL_MS: u64 = 1200;
const REPLAN_MS: u64 = 1000;
const SPAWN_RADIUS: f32 = 16.;
/// A zombie is not steered until its creation reached the client.
const SETTLE_MS: u64 = 100;
const FIRST_HANDLE: u64 = 0xC000_0000;

/// A stand-in humanoid, feet at the origin: the zombie skeleton's collision is not reconstructed.
const HITBOXES: [RangeHitbox; 4] = [
    RangeHitbox { part: TargetPart::Head, center: [0., 1.68, 0.], size: [0.3, 0.3, 0.3], rotation: [0.; 3] },
    RangeHitbox { part: TargetPart::UpperBody, center: [0., 1.3, 0.], size: [0.55, 0.5, 0.35], rotation: [0.; 3] },
    RangeHitbox { part: TargetPart::MiddleBody, center: [0., 0.95, 0.], size: [0.45, 0.25, 0.3], rotation: [0.; 3] },
    RangeHitbox { part: TargetPart::Legs, center: [0., 0.45, 0.], size: [0.4, 0.9, 0.3], rotation: [0.; 3] },
];

fn curve(keys: &[(f32, f32)], x: f32) -> f32 {
    let Some(next) = keys.iter().position(|&(key, _)| key >= x) else { return keys[keys.len() - 1].1 };
    if next == 0 { return keys[0].1; }
    let ((x0, y0), (x1, y1)) = (keys[next - 1], keys[next]);
    y0 + (y1 - y0) * (x - x0) / (x1 - x0)
}

fn wave_size(wave: u32) -> u32 { curve(&WAVE_SIZE, wave as f32).round() as u32 }

fn fireteam_size(wave: u32) -> u32 { curve(&FIRETEAM_SIZE, wave as f32).min(MAX_ALIVE).round() as u32 }

#[derive(Debug, Clone, PartialEq)]
struct Zombie {
    entity: Id,
    position: [f32; 3],
    health: f32,
    created_at: u64,
    moved_at: u64,
    planned_at: u64,
    plan_id: u64,
    /// The client is walking a plan that has not been replaced by a stop.
    moving: bool,
    attacked_at: u64,
    health_pending: bool,
    died_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Phase {
    /// Before the first wave.
    #[default]
    Waiting,
    Fighting,
    /// Between waves.
    Pause,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Horde {
    phase: Phase,
    due: Option<u64>,
    wave: u32,
    spawned: u32,
    killed: u32,
    serial: u32,
    zombies: Vec<Zombie>,
}

#[derive(Default)]
pub struct Tick {
    pub frames: Vec<u8>,
    pub melee_damage: f32,
}

impl Horde {
    pub fn state(&self) -> serde_json::Value {
        serde_json::json!({
            "phase": format!("{:?}", self.phase), "wave": self.wave, "waveSize": wave_size(self.wave),
            "spawned": self.spawned, "killed": self.killed, "alive": self.alive(),
        })
    }

    fn alive(&self) -> u32 { self.zombies.iter().filter(|zombie| zombie.died_at.is_none()).count() as u32 }

    pub fn tick(&mut self, build: &Build, ids: &mut IdTable, now: u64, clock: i64, player: [f32; 3], player_alive: bool) -> Tick {
        let mut tick = Tick::default();
        let due = *self.due.get_or_insert(now + START_DELAY_MS);
        if self.phase != Phase::Fighting && now >= due {
            self.wave += 1;
            (self.spawned, self.killed, self.phase) = (0, 0, Phase::Fighting);
        }
        match self.phase {
            Phase::Fighting => {
                let size = wave_size(self.wave);
                let (alive, team) = (self.alive(), fireteam_size(self.wave).min(size));
                if self.spawned < size && alive as f32 <= team as f32 * REINFORCE_THRESHOLD {
                    for _ in 0..(team - alive).min(size - self.spawned) {
                        tick.frames.extend(self.spawn(build, ids, now, player));
                    }
                }
                if self.spawned == size && self.alive() == 0 {
                    (self.phase, self.due) = (Phase::Pause, Some(now + WAVE_PAUSE_MS));
                }
            }
            _ => {}
        }
        for zombie in &mut self.zombies {
            if zombie.died_at.is_none() && now >= zombie.created_at + SETTLE_MS {
                tick.melee_damage += zombie.steer(build, ids, now, clock, player, player_alive, &mut tick.frames);
            }
        }
        self.zombies.retain(|zombie| {
            let gone = zombie.died_at.is_some_and(|at| now >= at + DESPAWN_MS);
            if gone { tick.frames.extend(events::remove_entity(build, zombie.entity, ids)); }
            !gone
        });
        tick
    }

    fn spawn(&mut self, build: &Build, ids: &mut IdTable, now: u64, player: [f32; 3]) -> Vec<u8> {
        let angle = self.serial as f32 * 2.399_963;
        let radius = SPAWN_RADIUS + (self.serial % 5) as f32 * 2.;
        let position = [player[0] + radius * angle.sin(), player[1], player[2] + radius * angle.cos()];
        let entity = Id { low: FIRST_HANDLE + u64::from(self.serial), ..LOCAL_PLAYER };
        self.serial += 1;
        self.spawned += 1;
        let (template, faction) = (Id::from_guid(ZOMBIE_NPC).expect("zombie template"), Id::from_guid(ZOMBIE_FACTION).expect("zombie faction"));
        let mut frames = events::announce(build, ids, &[entity, template, faction]);
        let heading = (player[0] - position[0]).atan2(player[2] - position[2]);
        frames.extend(Npc { entity, template, spawn: Spawn { position, angle: heading }, owner: Id::NULL, instance: Id::NULL }.create(build, ids));
        frames.extend(events::faction_snapshot(build, entity, faction, ids));
        self.zombies.push(Zombie { entity, position, health: ZOMBIE_HEALTH, created_at: now, moved_at: now, planned_at: 0, plan_id: 0,
            moving: false, attacked_at: 0, health_pending: true, died_at: None });
        frames
    }

    /// Applies a shot's rays to the living zombies the client named as candidates.
    pub fn on_shot(&mut self, build: &Build, action: &WeaponAction, rounds: i32, bonus: CombatBonus,
        popup: &mut score_feedback::Popup, ids: &mut IdTable, now: u64, clock: i64) -> Vec<u8> {
        let Some(weapon) = build.combat.weapons.get(&action.item_type) else { return Vec::new() };
        if action.rays.len() > rounds as usize * weapon.bullets_per_round as usize { return Vec::new(); }
        let mut frames = Vec::new();
        for ray in &action.rays {
            let (Some(_), Some(origin)) = (ray.shot, ray.origin) else { continue };
            let Some((index, fraction, distance, part)) = self.zombies.iter().enumerate()
                .filter(|(_, zombie)| zombie.died_at.is_none() && ray.agents.contains(&zombie.entity))
                .filter_map(|(index, zombie)| practice_targets::intersect_segment(origin, ray.end,
                    Spawn { position: zombie.position, angle: 0. }, &HITBOXES).map(|(t, distance, part)| (index, t, distance, part)))
                .min_by(|a, b| a.1.total_cmp(&b.1)) else { continue };
            let damage = practice_targets::damage(weapon, bonus, distance, part);
            if damage <= 0. { continue; }
            let zombie = &mut self.zombies[index];
            let previous = zombie.health.ceil() as i32;
            let applied = damage.min(zombie.health);
            zombie.health = (zombie.health - damage).max(0.);
            let killed = zombie.health == 0.;
            frames.extend(events::health_snapshot(build, zombie.entity, clock, zombie.health.ceil() as i32, ids));
            frames.extend(damage_feedback::Hit { source: LOCAL_PLAYER, target: zombie.entity, weapon: action.item_type, origin,
                position: std::array::from_fn(|axis| origin[axis] + fraction * (ray.end[axis] - origin[axis])), part, damage: applied,
                health_lost: previous - zombie.health.ceil() as i32, killed }.message(build, ids));
            if killed {
                zombie.died_at = Some(now);
                let source = if part == TargetPart::Head { build.event_sources.headshot_kill } else { 0 };
                frames.extend(popup.add(build, score_feedback::Record { streak: 0, kill_assist: false, target: zombie.entity, source, clock }, now, ids));
                self.killed += 1;
            }
        }
        frames
    }
}

impl Zombie {
    /// Walks toward the player, replans the client's path every second and bites in melee range.
    /// Returns the damage dealt to the player.
    fn steer(&mut self, build: &Build, ids: &IdTable, now: u64, clock: i64, player: [f32; 3], player_alive: bool, frames: &mut Vec<u8>) -> f32 {
        if self.health_pending {
            frames.extend(events::health_snapshot(build, self.entity, clock, ZOMBIE_HEALTH as i32, ids));
            self.health_pending = false;
        }
        let flat = [player[0] - self.position[0], player[2] - self.position[2]];
        let distance = flat[0].hypot(flat[1]);
        let heading = flat[0].atan2(flat[1]);
        let speed = if distance > SPRINT_DISTANCE { SPRINT_SPEED } else { WALK_SPEED };
        let dt = now.saturating_sub(self.moved_at) as f32 / 1000.;
        self.moved_at = now;
        let step = (speed * dt).min((distance - MELEE_RANGE * 0.8).max(0.));
        if distance > 1e-3 {
            self.position = [self.position[0] + flat[0] / distance * step, player[1], self.position[2] + flat[1] / distance * step];
        }
        let near = distance <= MELEE_RANGE;
        if near && self.moving {
            self.plan_id += 1;
            self.moving = false;
            frames.extend(MotionPlan::stop(self.entity, self.plan_id, self.position, heading).encode(build, ids, MotionPlan::MIN_ELAPSED_MS));
        } else if !near && (self.plan_id == 0 || now >= self.planned_at + REPLAN_MS) {
            self.plan_id += 1;
            (self.planned_at, self.moving) = (now, true);
            let stop = (distance - MELEE_RANGE * 0.8).max(0.) / distance;
            let goal = [self.position[0] + flat[0] * stop, player[1], self.position[2] + flat[1] * stop];
            frames.extend(MotionPlan::segment(self.entity, self.plan_id, self.position, goal, speed, heading)
                .encode(build, ids, MotionPlan::MIN_ELAPSED_MS));
        }
        if near && player_alive && now >= self.attacked_at + MELEE_INTERVAL_MS {
            self.attacked_at = now;
            return MELEE_DAMAGE;
        }
        0.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_curves_follow_the_script_keys() {
        assert_eq!((wave_size(1), wave_size(2), wave_size(15), wave_size(50)), (6, 8, 150, 1200));
        assert_eq!(wave_size(20), 275, "linear between keys 15 and 25");
        assert_eq!((fireteam_size(1), fireteam_size(5), fireteam_size(20)), (6, 14, 30));
    }

    #[test]
    fn a_wave_spawns_in_fireteams_and_waits_for_every_kill() {
        let build = crate::build::season3();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut horde = Horde::default();
        let player = [0., 0., 0.];
        assert!(horde.tick(build, &mut ids, 0, 0, player, true).frames.is_empty(), "nothing before the start delay");
        let tick = horde.tick(build, &mut ids, START_DELAY_MS, 0, player, true);
        assert!(!tick.frames.is_empty());
        assert_eq!((horde.wave, horde.spawned, horde.alive()), (1, 6, 6));
        // Killing zombies below the reinforcement threshold spawns nothing: the wave is fully out.
        for zombie in &mut horde.zombies { zombie.died_at = Some(START_DELAY_MS); }
        horde.tick(build, &mut ids, START_DELAY_MS + 100, 0, player, true);
        assert_eq!(horde.phase, Phase::Pause);
        horde.tick(build, &mut ids, START_DELAY_MS + 100 + WAVE_PAUSE_MS, 0, player, true);
        assert_eq!((horde.wave, horde.spawned), (2, 8), "wave 2 has 8 zombies and opens at once");
    }

    #[test]
    fn zombies_close_in_and_bite_with_a_cooldown() {
        let build = crate::build::season3();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut horde = Horde::default();
        let start = START_DELAY_MS;
        horde.tick(build, &mut ids, 0, 0, [0.; 3], true);
        horde.tick(build, &mut ids, start, 0, [0.; 3], true);
        let (mut now, mut bitten) = (start, 0.);
        while now < start + 20_000 {
            now += 33;
            bitten += horde.tick(build, &mut ids, now, 0, [0.; 3], true).melee_damage;
        }
        assert!(bitten >= MELEE_DAMAGE, "{bitten}");
        assert!(bitten <= 6. * MELEE_DAMAGE * (20_000 / MELEE_INTERVAL_MS) as f32);
    }
}
