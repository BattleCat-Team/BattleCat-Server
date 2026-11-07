//! WIP: the unreleased Practice Zone easter egg. Shooting all nine Rabbid props (`scr_trainingfield_findrabbitsminigame`)
//! unlocks the horde, which `scr_trainingfield_hordemodemanager` drives with shot props: a Start/Stop button and
//! +1/+5/+10 and RESET buttons for the starting wave. Their texts and the wave panel keep what the map shows: the client
//! takes prop inputs only while the props load.
//! `scr_trainingfield_rabbidzombieattack` spawns the waves of zombie NPCs that hunt the player at the map's portal
//! groups. Numbers below are the scripts' own values unless noted.

use crate::{build::{Build, CombatBonus, HordePortal, PracticeHorde}, content::{RangeHitbox, Spawn, TargetPart}, wire::{Id, IdTable}};
use super::{actions::WeaponAction, damage_feedback, events, navigation::Navigation, npc::{MotionPlan, Npc, PortalSpawn},
    practice_targets, score_feedback, world::LOCAL_PLAYER};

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
/// The manager's `PropHitFilter` delays: the Start/Stop button takes its default, the wave buttons 0.3 s.
const START_BUTTON_DELAY_MS: u64 = 500;
const WAVE_BUTTON_DELAY_MS: u64 = 300;
/// The wave buttons' additions to the starting wave.
const WAVE_STEPS: [u32; 3] = [1, 5, 10];
/// Each new wave restores this share of the player's maximum health (`AgentHealthModifier`, 30 %); passive
/// regeneration is blocked while the horde runs.
pub const NEW_WAVE_HEAL: f32 = 0.3;
/// "Zombie Default" runs its default pattern, "Zombie - Sprint" (5.2 m/s): motion group 1. Group 0 (Jog) left the
/// client's zombies in their idle pose while they moved.
const SPRINT: (f32, i32) = (5.2, 1);
/// A zombie from a wall portal plays `seq_ZombieCrawl` (10 s, interruptible) and is steered once it has crawled out
/// (server policy, at the sequence's key at 6.1 s).
const CRAWL_MS: u64 = 6100;
/// `npc_melee`'s animation state for ordinary NPCs. Not in the data: the reach, the bite's damage, its wind-up before
/// the hit lands, the animation's length and the pause between bites.
const MELEE_ANIMATION: &str = "Short Melee";
const MELEE_RANGE: f32 = 1.5;
/// The player can step this much further away during the wind-up and still be hit.
const MELEE_SLACK: f32 = 0.5;
pub const MELEE_DAMAGE: f32 = 10.;
const MELEE_WINDUP_MS: u64 = 400;
const MELEE_ANIMATION_MS: u64 = 1000;
const MELEE_INTERVAL_MS: u64 = 1200;
const REPLAN_MS: u64 = 1000;
/// A path is replanned once the player has moved this far from its goal, and at the latest after the limit.
const REPLAN_SHIFT: f32 = 2.;
const REPLAN_LIMIT_MS: u64 = 3000;
/// Not in the data: how long a zombie keeps its portal after appearing (its crawl-out sequence), so zero-delay
/// priority portals do not take every spawn.
const PORTAL_EXIT_MS: u64 = 2000;
/// A zombie is not steered until its creation reached the client.
const SETTLE_MS: u64 = 100;
const FIRST_HANDLE: u64 = 0xC000_0000;
/// The scripts' audio events, played on the player: a Rabbid hit, a finished Practice challenge (the hunt), the horde's
/// start and a wave cleared.
const RABBID_SOUND: Id = Id { low: 0x4DD3_A189_8BC7_72D8, high: 0x0895_1BF3_35A9_67A5 };
const UNLOCK_SOUND: Id = Id { low: 0x4C6A_A6B1_45CA_6DF1, high: 0x11CA_25E1_241D_90AE };
const START_SOUND: Id = Id { low: 0x4C75_E544_EBC0_1B41, high: 0xB8A7_4063_A5D6_29B8 };
const CLEARED_SOUND: Id = Id { low: 0x4C4A_420C_DFD9_40FA, high: 0xB948_1344_8A44_E5A3 };

/// A stand-in for the hunched zombie, feet at the origin: its skeleton's collision is not reconstructed. Logged
/// head shots stop 1.4 to 1.5 m above its feet.
const HITBOXES: [RangeHitbox; 4] = [
    RangeHitbox { part: TargetPart::Head, center: [0., 1.47, 0.], size: [0.32, 0.32, 0.32], rotation: [0.; 3] },
    RangeHitbox { part: TargetPart::UpperBody, center: [0., 1.1, 0.], size: [0.5, 0.42, 0.36], rotation: [0.; 3] },
    RangeHitbox { part: TargetPart::MiddleBody, center: [0., 0.77, 0.], size: [0.42, 0.24, 0.32], rotation: [0.; 3] },
    RangeHitbox { part: TargetPart::Legs, center: [0., 0.33, 0.], size: [0.4, 0.66, 0.32], rotation: [0.; 3] },
];
/// The client reports where a round stopped on a zombie's surface; the test continues this far through its body.
const SHOT_DEPTH: f32 = 0.6;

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
    /// When it leaves its portal; the client creates it then.
    appears_at: u64,
    created: bool,
    created_at: u64,
    moved_at: u64,
    planned_at: u64,
    plan_id: u64,
    /// The waypoints still ahead on the client's current plan, and their goal and speed.
    path: Vec<[f32; 3]>,
    goal: [f32; 3],
    speed: f32,
    /// When the attack animation ends and when the zombie can bite again.
    attacking_until: u64,
    next_bite_at: u64,
    /// When the bite that is winding up lands.
    bite_at: Option<u64>,
    /// The wall portal it crawls out of.
    portal: PortalSpawn,
    health_pending: bool,
    died_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// Stopped: the wave buttons set the starting wave.
    Idle,
    Fighting,
    /// Between waves, and right after the start.
    Pause,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Horde {
    props: &'static PracticeHorde,
    /// `zombieEasterEggSkipButtons`: the buttons show without the Rabbid hunt.
    skip_buttons: bool,
    /// The Rabbids shot so far, by their index in `props.rabbids`.
    rabbids_hit: [bool; 9],
    phase: Phase,
    due: u64,
    wave: u32,
    /// The manager's "Starting Wave Number": where the next start opens.
    start_wave: u32,
    spawned: u32,
    killed: u32,
    serial: u32,
    zombies: Vec<Zombie>,
    /// When each portal, counted across the groups, holds no zombie that has yet to appear.
    busy_until: Vec<u64>,
    /// When the Start/Stop, +1, +5, +10 and RESET buttons take their next hit.
    ready_at: [u64; 5],
    /// The newest prop a shot reported, for checking button UIDs live.
    last_prop: Option<Id>,
}

/// A zombie's bite on the player: the zombie and where it stands.
pub struct Bite {
    pub zombie: Id,
    pub from: [f32; 3],
}

#[derive(Default)]
pub struct Tick {
    pub frames: Vec<u8>,
    pub bites: Vec<Bite>,
    pub new_wave: bool,
}

impl Horde {
    pub fn new(props: &'static PracticeHorde, skip_buttons: bool) -> Self {
        Self { props, skip_buttons, rabbids_hit: [false; 9], phase: Phase::Idle, due: 0, wave: 0, start_wave: 1, spawned: 0, killed: 0, serial: 0, zombies: Vec::new(),
            busy_until: vec![0; props.portal_groups.iter().map(Vec::len).sum()], ready_at: [0; 5], last_prop: None }
    }

    pub fn state(&self) -> serde_json::Value {
        serde_json::json!({
            "rabbidsHit": self.rabbids_hit.iter().filter(|&&hit| hit).count(), "unlocked": self.unlocked(),
            "phase": format!("{:?}", self.phase), "wave": self.wave, "startWave": self.start_wave, "waveSize": wave_size(self.wave),
            "spawned": self.spawned, "killed": self.killed, "alive": self.alive(), "lastProp": self.last_prop.map(Id::to_guid),
        })
    }

    pub fn running(&self) -> bool { self.phase != Phase::Idle }

    /// The manager shows the buttons once the Rabbid hunt is done, or at once with the skip switch.
    fn unlocked(&self) -> bool { self.skip_buttons || self.rabbids_hit.iter().all(|&hit| hit) }

    fn alive(&self) -> u32 { self.zombies.iter().filter(|zombie| zombie.died_at.is_none()).count() as u32 }

    /// A fresh hunt and horde.
    pub fn reset(&mut self) {
        *self = Self::new(self.props, self.skip_buttons);
    }

    pub fn tick(&mut self, build: &Build, ids: &mut IdTable, navigation: Option<&Navigation>, now: u64, clock: i64, player: [f32; 3],
        player_alive: bool) -> Tick {
        let mut tick = Tick::default();
        if self.phase == Phase::Pause && now >= self.due {
            self.wave += 1;
            (self.spawned, self.killed, self.phase) = (0, 0, Phase::Fighting);
            tick.new_wave = true;
        }
        if self.phase == Phase::Fighting {
            let size = wave_size(self.wave);
            let (alive, team) = (self.alive(), fireteam_size(self.wave).min(size));
            if self.spawned < size && alive as f32 <= team as f32 * REINFORCE_THRESHOLD {
                for _ in 0..(team - alive).min(size - self.spawned) { self.spawn(now); }
            }
            if self.spawned == size && self.alive() == 0 {
                (self.phase, self.due) = (Phase::Pause, now + WAVE_PAUSE_MS);
                tick.frames.extend(self.sound(build, ids, CLEARED_SOUND));
            }
        }
        let props = self.props;
        for zombie in &mut self.zombies {
            if !zombie.created && now >= zombie.appears_at { tick.frames.extend(zombie.create(build, ids, props, navigation, player, now)); }
            if zombie.created && zombie.died_at.is_none() && now >= zombie.created_at + SETTLE_MS
                && zombie.steer(build, ids, navigation, now, clock, player, player_alive, &mut tick.frames) {
                tick.bites.push(Bite { zombie: zombie.entity, from: zombie.position });
            }
        }
        self.zombies.retain(|zombie| {
            let gone = zombie.died_at.is_some_and(|at| now >= at + DESPAWN_MS);
            if gone { tick.frames.extend(events::remove_entity(build, zombie.entity, ids)); }
            !gone
        });
        tick
    }

    fn start(&mut self, now: u64) {
        (self.phase, self.due, self.wave) = (Phase::Pause, now, self.start_wave - 1);
    }

    /// Ends the horde: by its button, or when the zombies would kill the player. The next start opens at the
    /// wave reached.
    pub fn stop(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let frames: Vec<u8> = self.zombies.drain(..).filter(|zombie| zombie.created)
            .flat_map(|zombie| events::remove_entity(build, zombie.entity, ids)).collect();
        (self.phase, self.start_wave) = (Phase::Idle, self.wave.max(1));
        frames
    }

    fn sound(&self, build: &Build, ids: &mut IdTable, sound: Id) -> Vec<u8> {
        let mut frames = events::announce(build, ids, &[sound]);
        frames.extend(events::agent_audio(build, LOCAL_PLAYER, sound, ids));
        frames
    }

    /// A shot at a Rabbid: the last one unlocks the buttons.
    fn hunt(&mut self, build: &Build, ids: &mut IdTable, prop: Id) -> Vec<u8> {
        let Some(rabbid) = self.props.rabbids.iter().position(|&known| known == prop) else { return Vec::new() };
        if self.rabbids_hit[rabbid] || self.unlocked() { return Vec::new(); }
        self.rabbids_hit[rabbid] = true;
        let mut frames = self.sound(build, ids, RABBID_SOUND);
        if self.unlocked() { frames.extend(self.sound(build, ids, UNLOCK_SOUND)); }
        frames
    }

    /// A shot at a button: each takes one hit per delay.
    fn press(&mut self, build: &Build, ids: &mut IdTable, prop: Id, now: u64) -> Vec<u8> {
        if !self.unlocked() { return Vec::new(); }
        let props = self.props;
        let buttons = [props.start_button, props.skip_buttons[0], props.skip_buttons[1], props.skip_buttons[2], props.reset_button];
        let Some(button) = buttons.iter().position(|&known| known == prop) else { return Vec::new() };
        if now < self.ready_at[button] { return Vec::new(); }
        self.ready_at[button] = now + if button == 0 { START_BUTTON_DELAY_MS } else { WAVE_BUTTON_DELAY_MS };
        match button {
            0 if self.running() => self.stop(build, ids),
            0 => {
                self.start(now);
                self.sound(build, ids, START_SOUND)
            }
            // The manager hides the wave buttons while the horde runs.
            _ if self.running() => Vec::new(),
            4 => {
                self.start_wave = 1;
                Vec::new()
            }
            _ => {
                self.start_wave += WAVE_STEPS[button - 1];
                Vec::new()
            }
        }
    }

    /// Queues a zombie at the active portal that frees up first: priority portals before the others, which take
    /// turns (server policy; the map sets the groups, ramp and delays). A portal holds one zombie until it has left.
    fn spawn(&mut self, now: u64) {
        let props = self.props;
        let groups = (curve(&props.portal_group_ramp, self.wave as f32).floor() as usize).clamp(1, props.portal_groups.len());
        let portals: Vec<(usize, &HordePortal)> = props.portal_groups[..groups].iter().flatten().enumerate().collect();
        let turn = self.serial as usize % portals.len();
        let &(index, portal) = portals.iter()
            .min_by_key(|&&(index, portal)| (self.busy_until[index].max(now), !portal.priority, (index + portals.len() - turn) % portals.len()))
            .expect("the map's portal groups have portals");
        let [shortest, longest] = portal.delay_ms;
        let delay = shortest + ((longest - shortest) as f32 * (self.serial as f32 * 0.618_034).fract()) as u64;
        let appears_at = self.busy_until[index].max(now) + delay;
        self.busy_until[index] = appears_at + PORTAL_EXIT_MS;
        let entity = Id { low: FIRST_HANDLE + u64::from(self.serial), ..LOCAL_PLAYER };
        self.serial += 1;
        self.spawned += 1;
        let (sin, cos) = portal.yaw.sin_cos();
        let [x, y, z] = portal.position;
        let portal_spawn = PortalSpawn { portal: portal.uid, transform: [[cos, 0., sin, x], [0., 1., 0., y], [-sin, 0., cos, z], [0., 0., 0., 1.]] };
        self.zombies.push(Zombie { entity, position: portal.position, health: ZOMBIE_HEALTH, appears_at, created: false, created_at: 0,
            moved_at: 0, planned_at: 0, plan_id: 0, path: Vec::new(), goal: portal.position, speed: 0., attacking_until: 0, next_bite_at: 0, bite_at: None,
            portal: portal_spawn, health_pending: true, died_at: None });
    }

    /// Presses the buttons a shot reports hitting and applies its rays to the living zombies the client named as
    /// candidates.
    pub fn on_shot(&mut self, build: &Build, action: &WeaponAction, rounds: i32, bonus: CombatBonus,
        popup: &mut score_feedback::Popup, ids: &mut IdTable, now: u64, clock: i64) -> Vec<u8> {
        let Some(weapon) = build.combat.weapons.get(&action.item_type) else { return Vec::new() };
        if action.rays.len() > rounds as usize * weapon.bullets_per_round as usize { return Vec::new(); }
        let mut frames = Vec::new();
        let mut props: Vec<Id> = Vec::new();
        for hit in &action.hits {
            if !props.contains(&hit.entity) { props.push(hit.entity); }
        }
        for prop in props {
            self.last_prop = Some(prop);
            frames.extend(self.hunt(build, ids, prop));
            frames.extend(self.press(build, ids, prop, now));
        }
        for ray in &action.rays {
            let (Some(_), Some(origin)) = (ray.shot, ray.origin) else { continue };
            let length = (0..3).map(|axis| (ray.end[axis] - origin[axis]).powi(2)).sum::<f32>().sqrt();
            if length == 0. { continue; }
            let finish: [f32; 3] = std::array::from_fn(|axis| ray.end[axis] + (ray.end[axis] - origin[axis]) / length * SHOT_DEPTH);
            let Some((index, fraction, distance, part)) = self.zombies.iter().enumerate()
                .filter(|(_, zombie)| zombie.created && zombie.died_at.is_none() && ray.agents.contains(&zombie.entity))
                .filter_map(|(index, zombie)| practice_targets::intersect_segment(origin, finish,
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
                position: std::array::from_fn(|axis| origin[axis] + fraction * (finish[axis] - origin[axis])), part, damage: applied,
                health_lost: previous - zombie.health.ceil() as i32, killed }.message(build, ids));
            if killed {
                zombie.died_at = Some(now);
                let source = if part == TargetPart::Head { build.event_sources.headshot_kill } else { 0 };
                frames.extend(popup.add(build, score_feedback::Record { streak: 0, kill_assist: false, savior: false, target: zombie.entity, source, clock }, now, ids));
                self.killed += 1;
            }
        }
        frames
    }
}

impl Zombie {
    /// Creates the zombie through its wall portal, so the client can play the portal's crawl, facing the player. Like the
    /// original (`isSpawnOnNavMesh`), the server places it on the nearest navigation.
    fn create(&mut self, build: &Build, ids: &mut IdTable, props: &PracticeHorde, navigation: Option<&Navigation>, player: [f32; 3],
        now: u64) -> Vec<u8> {
        (self.created, self.created_at, self.moved_at) = (true, now, now);
        if let Some(at) = navigation.and_then(|mesh| mesh.snap(self.position)) { self.position = at; }
        let mut frames = events::announce(build, ids, &[self.entity, props.zombie, props.zombie_faction, self.portal.portal]);
        let heading = (player[0] - self.position[0]).atan2(player[2] - self.position[2]);
        frames.extend(Npc { entity: self.entity, template: props.zombie, spawn: Spawn { position: self.position, angle: heading },
            owner: Id::NULL, instance: Id::NULL }.create_from_portal(build, ids, &self.portal));
        frames.extend(events::faction_snapshot(build, self.entity, props.zombie_faction, ids));
        frames
    }

    /// Runs to the player over the navigation and bites in melee range: the attack animation plays and the bite lands
    /// after its wind-up if the player is still in reach. Returns whether a bite lands now.
    #[allow(clippy::too_many_arguments)]
    fn steer(&mut self, build: &Build, ids: &IdTable, navigation: Option<&Navigation>, now: u64, clock: i64, player: [f32; 3],
        player_alive: bool, frames: &mut Vec<u8>) -> bool {
        if self.health_pending {
            frames.extend(events::health_snapshot(build, self.entity, clock, ZOMBIE_HEALTH as i32, ids));
            self.health_pending = false;
        }
        if now < self.created_at + CRAWL_MS {
            self.moved_at = now;
            return false;
        }
        let dt = now.saturating_sub(self.moved_at) as f32 / 1000.;
        self.moved_at = now;
        let flat = |a: [f32; 3], b: [f32; 3]| (a[0] - b[0]).hypot(a[2] - b[2]);
        let heading = (player[0] - self.position[0]).atan2(player[2] - self.position[2]);
        if let Some(at) = self.bite_at {
            if now < at { return false; }
            self.bite_at = None;
            return player_alive && flat(self.position, player) <= MELEE_RANGE + MELEE_SLACK;
        }
        if now < self.attacking_until { return false; }
        advance(&mut self.position, &mut self.path, self.speed * dt);
        if flat(self.position, player) <= MELEE_RANGE {
            // The attack's stationary plan, or a stop, also ends what remains of the client's path.
            if player_alive && now >= self.next_bite_at {
                (self.attacking_until, self.next_bite_at) = (now + MELEE_ANIMATION_MS, now + MELEE_INTERVAL_MS);
                (self.bite_at, self.plan_id) = (Some(now + MELEE_WINDUP_MS), self.plan_id + 1);
                frames.extend(MotionPlan::animation(self.entity, self.plan_id, self.position, heading, MELEE_ANIMATION, MELEE_ANIMATION_MS)
                    .encode(build, ids, MotionPlan::MIN_ELAPSED_MS));
            } else if !self.path.is_empty() {
                self.plan_id += 1;
                frames.extend(MotionPlan::stop(self.entity, self.plan_id, self.position, heading).encode(build, ids, MotionPlan::MIN_ELAPSED_MS));
            }
            self.path.clear();
            return false;
        }
        let stale = self.path.is_empty() || now >= self.planned_at + REPLAN_MS && flat(self.goal, player) > REPLAN_SHIFT;
        if !stale && now < self.planned_at + REPLAN_LIMIT_MS { return false; }
        let (speed, group) = SPRINT;
        // Off the navigation or with the player out of its reach, the zombie heads straight for them.
        let mut path = navigation.map(|mesh| mesh.route(self.position, player)).filter(|path| !path.is_empty()).unwrap_or_else(|| vec![player]);
        stop_short(self.position, &mut path, MELEE_RANGE * 0.8);
        (self.path, self.goal, self.speed, self.planned_at, self.plan_id) = (path, player, speed, now, self.plan_id + 1);
        let mut plan = MotionPlan::through(self.entity, self.plan_id, self.position, &self.path, speed, heading, None);
        plan.motion_group = group;
        frames.extend(plan.encode(build, ids, MotionPlan::MIN_ELAPSED_MS));
        false
    }
}

/// Moves `position` `step` metres along `path`, dropping the waypoints it reaches.
fn advance(position: &mut [f32; 3], path: &mut Vec<[f32; 3]>, mut step: f32) {
    while let Some(&next) = path.first() {
        let leg = (0..3).map(|axis| (next[axis] - position[axis]).powi(2)).sum::<f32>().sqrt();
        if leg > step {
            *position = std::array::from_fn(|axis| position[axis] + (next[axis] - position[axis]) / leg * step);
            return;
        }
        (*position, step) = (next, step - leg);
        path.remove(0);
    }
}

/// Ends the path `gap` metres before its goal, on its last leg.
fn stop_short(from: [f32; 3], path: &mut Vec<[f32; 3]>, gap: f32) {
    let goal = *path.last().expect("a path has a goal");
    let start = if path.len() > 1 { path[path.len() - 2] } else { from };
    let leg = (goal[0] - start[0]).hypot(goal[2] - start[2]);
    if leg <= gap {
        if path.len() > 1 { path.pop(); }
        return;
    }
    let keep = (leg - gap) / leg;
    *path.last_mut().expect("a path has a goal") = std::array::from_fn(|axis| start[axis] + (goal[axis] - start[axis]) * keep);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn horde() -> (Horde, IdTable) {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut horde = Horde::new(crate::build::season3().practice.horde.as_ref().unwrap(), true);
        horde.reset();
        (horde, ids)
    }

    #[test]
    fn wave_curves_follow_the_script_keys() {
        assert_eq!((wave_size(1), wave_size(2), wave_size(15), wave_size(50)), (6, 8, 150, 1200));
        assert_eq!(wave_size(20), 275, "linear between keys 15 and 25");
        assert_eq!((fireteam_size(1), fireteam_size(5), fireteam_size(20)), (6, 14, 30));
    }

    #[test]
    fn buttons_set_the_starting_wave_and_start_and_stop_the_horde() {
        let build = crate::build::season3();
        let (mut horde, mut ids) = horde();
        let props = horde.props;
        assert!(horde.tick(build, &mut ids, None, 0, 0, [0.; 3], true).frames.is_empty(), "nothing before the start button");
        horde.press(build, &mut ids, props.skip_buttons[1], 0);
        horde.press(build, &mut ids, props.skip_buttons[1], WAVE_BUTTON_DELAY_MS - 1);
        assert_eq!(horde.start_wave, 6, "one press per delay");
        horde.press(build, &mut ids, props.skip_buttons[2], 0);
        assert_eq!(horde.start_wave, 16);
        horde.press(build, &mut ids, props.reset_button, 0);
        horde.press(build, &mut ids, props.skip_buttons[0], 1000);
        assert_eq!(horde.start_wave, 2);
        horde.press(build, &mut ids, props.start_button, 1000);
        let tick = horde.tick(build, &mut ids, None, 1000, 0, [0.; 3], true);
        assert!(tick.new_wave);
        assert_eq!((horde.wave, horde.spawned), (2, 8), "wave 2 opens at once");
        horde.press(build, &mut ids, props.skip_buttons[2], 2000);
        assert_eq!(horde.start_wave, 2, "the wave buttons are hidden while the horde runs");
        assert!(!horde.press(build, &mut ids, props.start_button, 2000).is_empty());
        assert!(!horde.running() && horde.zombies.is_empty());
        assert_eq!(horde.start_wave, 2, "the next start opens at the wave reached");
    }

    #[test]
    fn a_wave_spawns_in_fireteams_and_waits_for_every_kill() {
        let build = crate::build::season3();
        let (mut horde, mut ids) = horde();
        horde.press(build, &mut ids, horde.props.start_button, 0);
        assert!(!horde.tick(build, &mut ids, None, 0, 0, [0.; 3], true).frames.is_empty());
        assert_eq!((horde.wave, horde.spawned, horde.alive()), (1, 6, 6));
        let created = horde.zombies.iter().filter(|zombie| zombie.created).count();
        assert_eq!(created, 2, "wave 1 opens group 1, whose two priority portals spawn at once");
        let group: Vec<[f32; 3]> = horde.props.portal_groups[0].iter().map(|portal| portal.position).collect();
        assert!(horde.zombies.iter().all(|zombie| group.contains(&zombie.position)));
        let distinct = horde.zombies.iter().map(|zombie| zombie.position).fold(Vec::new(), |mut seen, at| { if !seen.contains(&at) { seen.push(at); } seen });
        assert_eq!(distinct.len(), 6, "each portal holds one zombie at a time");
        // Killing zombies below the reinforcement threshold spawns nothing: the wave is fully out.
        for zombie in &mut horde.zombies { zombie.died_at = Some(0); }
        horde.tick(build, &mut ids, None, 100, 0, [0.; 3], true);
        assert_eq!(horde.phase, Phase::Pause);
        horde.tick(build, &mut ids, None, 100 + WAVE_PAUSE_MS, 0, [0.; 3], true);
        assert_eq!((horde.wave, horde.spawned), (2, 8), "wave 2 has 8 zombies");
    }

    #[test]
    fn zombies_close_in_and_bite_with_a_cooldown() {
        let build = crate::build::season3();
        let (mut horde, mut ids) = horde();
        horde.press(build, &mut ids, horde.props.start_button, 0);
        let player = crate::content::get().practice_zone.spawn.position;
        let (mut now, mut bitten) = (0, 0.);
        while now < 30_000 {
            now += 33;
            bitten += horde.tick(build, &mut ids, None, now, 0, player, true).bites.len() as f32 * MELEE_DAMAGE;
        }
        assert!(bitten >= MELEE_DAMAGE, "{bitten}");
        assert!(bitten <= 6. * MELEE_DAMAGE * (30_000 / MELEE_INTERVAL_MS) as f32);
    }

    #[test]
    fn all_nine_rabbids_unlock_the_buttons() {
        let build = crate::build::season3();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let props = build.practice.horde.as_ref().unwrap();
        let mut horde = Horde::new(props, false);
        horde.reset();
        assert!(horde.press(build, &mut ids, props.start_button, 0).is_empty(), "locked buttons do nothing");
        for &rabbid in &props.rabbids[..8] {
            assert!(!horde.hunt(build, &mut ids, rabbid).is_empty(), "a hit plays its sound");
            assert!(horde.hunt(build, &mut ids, rabbid).is_empty(), "a second hit counts once");
        }
        assert!(!horde.unlocked());
        assert!(!horde.hunt(build, &mut ids, props.rabbids[8]).is_empty(), "the ninth plays the unlock");
        assert!(horde.unlocked());
        assert!(!horde.press(build, &mut ids, props.start_button, 0).is_empty());
        assert!(horde.running());
    }

    #[test]
    fn a_logged_head_shot_that_stops_on_the_zombie_counts_as_a_head_hit() {
        // From a live session: the round stopped 3.3 m out, 1.42 m above the floor, on a zombie standing about
        // 0.3 m behind that point.
        let (origin, end): ([f32; 3], [f32; 3]) = ([-747.7209, 26.555647, 286.62033], [-749.8942, 26.215448, 284.14325]);
        let feet = [-750.1, 24.79, 283.9];
        let length = (0..3).map(|axis| (end[axis] - origin[axis]).powi(2)).sum::<f32>().sqrt();
        let finish: [f32; 3] = std::array::from_fn(|axis| end[axis] + (end[axis] - origin[axis]) / length * SHOT_DEPTH);
        assert!(practice_targets::intersect_segment(origin, end, Spawn { position: feet, angle: 0. }, &HITBOXES).is_none(),
            "the reported segment stops short of the body");
        let (_, _, part) = practice_targets::intersect_segment(origin, finish, Spawn { position: feet, angle: 0. }, &HITBOXES).unwrap();
        assert_eq!(part, TargetPart::Head);
    }

    #[test]
    fn zombies_run_around_obstacles_and_bite_after_a_wind_up() {
        // A 30 m square of walkable ground with a 10 m hole between the zombie and the player.
        let vertices: Vec<[f32; 3]> = (0..4).flat_map(|z| (0..4).map(move |x| [x as f32 * 10., 0., z as f32 * 10.])).collect();
        let mut triangles = Vec::new();
        for z in 0..3 {
            for x in 0..3 {
                if (x, z) == (1, 1) { continue; }
                let a = z * 4 + x;
                triangles.extend([[a, a + 1, a + 5], [a, a + 5, a + 4]]);
            }
        }
        let mesh = Navigation::new(vertices, triangles).unwrap();
        let build = crate::build::season3();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let entity = Id { low: FIRST_HANDLE, ..LOCAL_PLAYER };
        ids.add(&[entity]);
        let mut zombie = Zombie { entity, position: [5., 0., 15.], health: ZOMBIE_HEALTH, appears_at: 0, created: true, created_at: 0,
            moved_at: 0, planned_at: 0, plan_id: 0, path: Vec::new(), goal: [5., 0., 15.], speed: 0., attacking_until: 0, next_bite_at: 0, bite_at: None,
            portal: PortalSpawn { portal: Id::NULL, transform: [[1., 0., 0., 5.], [0., 1., 0., 0.], [0., 0., 1., 15.], [0., 0., 0., 1.]] },
            health_pending: false, died_at: None };
        let player = [25., 0., 15.];
        let mut frames = Vec::new();
        assert!(!zombie.steer(build, &ids, Some(&mesh), CRAWL_MS - 1, 0, player, true, &mut frames) && frames.is_empty(),
            "nothing moves while it crawls out");
        zombie.steer(build, &ids, Some(&mesh), CRAWL_MS, 0, player, true, &mut frames);
        assert!(!frames.is_empty() && zombie.speed == SPRINT.0, "a plan goes out at sprint pace");
        let mut at = zombie.position;
        for &next in &zombie.path {
            for step in 0..=20 {
                let p: [f32; 3] = std::array::from_fn(|axis| at[axis] + (next[axis] - at[axis]) * step as f32 / 20.);
                assert!(!(p[0] > 10.01 && p[0] < 19.99 && p[2] > 10.01 && p[2] < 19.99), "through the hole at {p:?}");
            }
            at = next;
        }
        let (mut now, mut bites, mut wound_up) = (CRAWL_MS, 0, None);
        while now < CRAWL_MS + 15_000 && bites == 0 {
            now += 33;
            if zombie.steer(build, &ids, Some(&mesh), now, 0, player, true, &mut frames) { bites += 1; }
            if wound_up.is_none() && zombie.bite_at.is_some() { wound_up = Some(now); }
        }
        let wound_up = wound_up.expect("the zombie reaches the player");
        assert_eq!(bites, 1);
        assert!(now >= wound_up + MELEE_WINDUP_MS, "the bite lands after its wind-up");
        assert!((zombie.position[0] - player[0]).hypot(zombie.position[2] - player[2]) <= MELEE_RANGE);
    }
}
