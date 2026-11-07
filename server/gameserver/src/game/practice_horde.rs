//! WIP: the unreleased Practice Zone easter egg. Shooting all nine Rabbid props (`scr_trainingfield_findrabbitsminigame`)
//! unlocks the horde, which `scr_trainingfield_hordemodemanager` drives with shot props: a Start/Stop button,
//! +1/+5/+10 and RESET buttons for the starting wave, and an in-world panel that shows the wave.
//! `scr_trainingfield_rabbidzombieattack` spawns the waves of zombie NPCs that hunt the player at the map's portal
//! groups. Numbers below are the scripts' own values unless noted.

use crate::{build::{Build, CombatBonus, HordePortal, PracticeHorde}, content::{RangeHitbox, Spawn, TargetPart}, wire::{Id, IdTable}};
use super::{actions::WeaponAction, damage_feedback, events, npc::{MotionPlan, Npc}, object_state::{self, Input},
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
/// `ui_inWorld_panel` / `ld_blockout_box` graph inputs: the text and whether the prop shows.
const TEXT_PIN: i32 = 107;
const VISIBLE_PIN: i32 = 109;
/// "Zombie Default" motion patterns: Jog and Sprint ideal speeds. Not in the data: the distance where they sprint,
/// and the bite.
const JOG_SPEED: f32 = 2.8;
const SPRINT_SPEED: f32 = 5.2;
const SPRINT_DISTANCE: f32 = 15.;
const MELEE_RANGE: f32 = 1.5;
pub const MELEE_DAMAGE: f32 = 10.;
const MELEE_INTERVAL_MS: u64 = 1200;
const REPLAN_MS: u64 = 1000;
/// Not in the data: how long a zombie keeps its portal after appearing (its crawl-out sequence), so zero-delay
/// priority portals do not take every spawn.
const PORTAL_EXIT_MS: u64 = 2000;
/// A zombie is not steered until its creation reached the client.
const SETTLE_MS: u64 = 100;
const FIRST_HANDLE: u64 = 0xC000_0000;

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

/// Shows `text` on a button or panel prop, or hides the prop. Visibility and text go in separate records: the client
/// has not been seen to take a string input, and a record it rejects would take the visibility along.
fn panel(build: &Build, ids: &IdTable, prop: Id, text: Option<&str>) -> Vec<u8> {
    let mut frames = object_state::prop_inputs(build, &[prop], &[(VISIBLE_PIN, Input::Bool(text.is_some()))], ids);
    frames.extend(object_state::prop_inputs(build, &[prop], &[(TEXT_PIN, Input::Text(text.unwrap_or("")))], ids));
    frames
}

fn wave_text(wave: u32) -> String { format!("   WAVE {wave}   ") }

/// Hides the horde's props for players without the easter egg, as the manager does while its feature is off.
pub fn hide(props: &PracticeHorde, build: &Build, ids: &mut IdTable) -> Vec<u8> {
    let all = [props.start_button, props.skip_buttons[0], props.skip_buttons[1], props.skip_buttons[2], props.reset_button, props.wave_counter];
    let mut frames = events::announce(build, ids, &all);
    for prop in all { frames.extend(panel(build, ids, prop, None)); }
    frames
}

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
    /// The client is walking a plan that has not been replaced by a stop.
    moving: bool,
    attacked_at: u64,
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

    /// A fresh hunt and horde: the buttons and panel hide until the hunt unlocks them.
    pub fn reset(&mut self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        *self = Self::new(self.props, self.skip_buttons);
        if self.unlocked() { self.show(build, ids) } else { hide(self.props, build, ids) }
    }

    /// The buttons and the panel in their stopped state.
    fn show(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let props = self.props;
        let mut frames = events::announce(build, ids, &[props.start_button, props.skip_buttons[0], props.skip_buttons[1],
            props.skip_buttons[2], props.reset_button, props.wave_counter]);
        frames.extend(self.buttons(build, ids));
        frames.extend(panel(build, ids, props.wave_counter, Some(&wave_text(self.start_wave))));
        frames
    }

    /// The Start/Stop button's text, and the wave buttons, which show only while the horde is stopped.
    fn buttons(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let props = self.props;
        let mut frames = panel(build, ids, props.start_button, Some(if self.running() { "Stop Horde Mode" } else { "Start Horde Mode" }));
        let idle = !self.running();
        for (prop, text) in props.skip_buttons.into_iter().zip([" +1 ", " +5 ", "+10"]).chain([(props.reset_button, "RESET")]) {
            frames.extend(panel(build, ids, prop, idle.then_some(text)));
        }
        frames
    }

    pub fn tick(&mut self, build: &Build, ids: &mut IdTable, now: u64, clock: i64, player: [f32; 3], player_alive: bool) -> Tick {
        let mut tick = Tick::default();
        if self.phase == Phase::Pause && now >= self.due {
            self.wave += 1;
            (self.spawned, self.killed, self.phase) = (0, 0, Phase::Fighting);
            tick.new_wave = true;
            tick.frames.extend(panel(build, ids, self.props.wave_counter, Some(&wave_text(self.wave))));
        }
        if self.phase == Phase::Fighting {
            let size = wave_size(self.wave);
            let (alive, team) = (self.alive(), fireteam_size(self.wave).min(size));
            if self.spawned < size && alive as f32 <= team as f32 * REINFORCE_THRESHOLD {
                for _ in 0..(team - alive).min(size - self.spawned) { self.spawn(now); }
            }
            if self.spawned == size && self.alive() == 0 {
                (self.phase, self.due) = (Phase::Pause, now + WAVE_PAUSE_MS);
            }
        }
        let props = self.props;
        for zombie in &mut self.zombies {
            if !zombie.created && now >= zombie.appears_at { tick.frames.extend(zombie.create(build, ids, props, player, now)); }
            if zombie.created && zombie.died_at.is_none() && now >= zombie.created_at + SETTLE_MS
                && zombie.steer(build, ids, now, clock, player, player_alive, &mut tick.frames) {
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

    fn start(&mut self, build: &Build, ids: &IdTable, now: u64) -> Vec<u8> {
        (self.phase, self.due, self.wave) = (Phase::Pause, now, self.start_wave - 1);
        self.buttons(build, ids)
    }

    /// Ends the horde: by its button, or when the zombies would kill the player. The next start opens at the
    /// wave reached.
    pub fn stop(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut frames: Vec<u8> = self.zombies.drain(..).filter(|zombie| zombie.created)
            .flat_map(|zombie| events::remove_entity(build, zombie.entity, ids)).collect();
        (self.phase, self.start_wave) = (Phase::Idle, self.wave.max(1));
        frames.extend(self.buttons(build, ids));
        frames.extend(panel(build, ids, self.props.wave_counter, Some(&wave_text(self.start_wave))));
        frames
    }

    /// A shot at a Rabbid: the last one unlocks the buttons.
    fn hunt(&mut self, build: &Build, ids: &mut IdTable, prop: Id) -> Vec<u8> {
        let Some(rabbid) = self.props.rabbids.iter().position(|&known| known == prop) else { return Vec::new() };
        if self.rabbids_hit[rabbid] || self.unlocked() { return Vec::new(); }
        self.rabbids_hit[rabbid] = true;
        if self.unlocked() { self.show(build, ids) } else { Vec::new() }
    }

    /// A shot at a button: each takes one hit per delay.
    fn press(&mut self, build: &Build, ids: &IdTable, prop: Id, now: u64) -> Vec<u8> {
        if !self.unlocked() { return Vec::new(); }
        let props = self.props;
        let buttons = [props.start_button, props.skip_buttons[0], props.skip_buttons[1], props.skip_buttons[2], props.reset_button];
        let Some(button) = buttons.iter().position(|&known| known == prop) else { return Vec::new() };
        if now < self.ready_at[button] { return Vec::new(); }
        self.ready_at[button] = now + if button == 0 { START_BUTTON_DELAY_MS } else { WAVE_BUTTON_DELAY_MS };
        match button {
            0 if self.running() => self.stop(build, ids),
            0 => self.start(build, ids, now),
            // The wave buttons are hidden while the horde runs.
            _ if self.running() => Vec::new(),
            4 => {
                self.start_wave = 1;
                panel(build, ids, props.wave_counter, Some(&wave_text(self.start_wave)))
            }
            _ => {
                self.start_wave += WAVE_STEPS[button - 1];
                panel(build, ids, props.wave_counter, Some(&wave_text(self.start_wave)))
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
        self.zombies.push(Zombie { entity, position: portal.position, health: ZOMBIE_HEALTH, appears_at, created: false, created_at: 0,
            moved_at: 0, planned_at: 0, plan_id: 0, moving: false, attacked_at: 0, health_pending: true, died_at: None });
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
    /// Creates the zombie at its portal, facing the player.
    fn create(&mut self, build: &Build, ids: &mut IdTable, props: &PracticeHorde, player: [f32; 3], now: u64) -> Vec<u8> {
        (self.created, self.created_at, self.moved_at) = (true, now, now);
        let mut frames = events::announce(build, ids, &[self.entity, props.zombie, props.zombie_faction]);
        let heading = (player[0] - self.position[0]).atan2(player[2] - self.position[2]);
        frames.extend(Npc { entity: self.entity, template: props.zombie, spawn: Spawn { position: self.position, angle: heading },
            owner: Id::NULL, instance: Id::NULL }.create(build, ids));
        frames.extend(events::faction_snapshot(build, self.entity, props.zombie_faction, ids));
        frames
    }

    /// Walks toward the player, replans the client's path every second and bites in melee range. Returns whether
    /// it bites now.
    fn steer(&mut self, build: &Build, ids: &IdTable, now: u64, clock: i64, player: [f32; 3], player_alive: bool, frames: &mut Vec<u8>) -> bool {
        if self.health_pending {
            frames.extend(events::health_snapshot(build, self.entity, clock, ZOMBIE_HEALTH as i32, ids));
            self.health_pending = false;
        }
        let flat = [player[0] - self.position[0], player[2] - self.position[2]];
        let distance = flat[0].hypot(flat[1]);
        let heading = flat[0].atan2(flat[1]);
        let speed = if distance > SPRINT_DISTANCE { SPRINT_SPEED } else { JOG_SPEED };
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
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn horde() -> (Horde, IdTable) {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut horde = Horde::new(crate::build::season3().practice.horde.as_ref().unwrap(), true);
        assert!(!horde.reset(crate::build::season3(), &mut ids).is_empty());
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
        assert!(horde.tick(build, &mut ids, 0, 0, [0.; 3], true).frames.is_empty(), "nothing before the start button");
        assert!(!horde.press(build, &ids, props.skip_buttons[1], 0).is_empty());
        assert!(horde.press(build, &ids, props.skip_buttons[1], WAVE_BUTTON_DELAY_MS - 1).is_empty(), "one press per delay");
        horde.press(build, &ids, props.skip_buttons[2], 0);
        assert_eq!(horde.start_wave, 16);
        horde.press(build, &ids, props.reset_button, 0);
        horde.press(build, &ids, props.skip_buttons[0], 1000);
        assert_eq!(horde.start_wave, 2);
        horde.press(build, &ids, props.start_button, 1000);
        let tick = horde.tick(build, &mut ids, 1000, 0, [0.; 3], true);
        assert!(tick.new_wave);
        assert_eq!((horde.wave, horde.spawned), (2, 8), "wave 2 opens at once");
        horde.press(build, &ids, props.skip_buttons[2], 2000);
        assert_eq!(horde.start_wave, 2, "the wave buttons are hidden while the horde runs");
        assert!(!horde.press(build, &ids, props.start_button, 2000).is_empty());
        assert!(!horde.running() && horde.zombies.is_empty());
        assert_eq!(horde.start_wave, 2, "the next start opens at the wave reached");
    }

    #[test]
    fn a_wave_spawns_in_fireteams_and_waits_for_every_kill() {
        let build = crate::build::season3();
        let (mut horde, mut ids) = horde();
        horde.press(build, &ids, horde.props.start_button, 0);
        assert!(!horde.tick(build, &mut ids, 0, 0, [0.; 3], true).frames.is_empty());
        assert_eq!((horde.wave, horde.spawned, horde.alive()), (1, 6, 6));
        let created = horde.zombies.iter().filter(|zombie| zombie.created).count();
        assert_eq!(created, 2, "wave 1 opens group 1, whose two priority portals spawn at once");
        let group: Vec<[f32; 3]> = horde.props.portal_groups[0].iter().map(|portal| portal.position).collect();
        assert!(horde.zombies.iter().all(|zombie| group.contains(&zombie.position)));
        let distinct = horde.zombies.iter().map(|zombie| zombie.position).fold(Vec::new(), |mut seen, at| { if !seen.contains(&at) { seen.push(at); } seen });
        assert_eq!(distinct.len(), 6, "each portal holds one zombie at a time");
        // Killing zombies below the reinforcement threshold spawns nothing: the wave is fully out.
        for zombie in &mut horde.zombies { zombie.died_at = Some(0); }
        horde.tick(build, &mut ids, 100, 0, [0.; 3], true);
        assert_eq!(horde.phase, Phase::Pause);
        horde.tick(build, &mut ids, 100 + WAVE_PAUSE_MS, 0, [0.; 3], true);
        assert_eq!((horde.wave, horde.spawned), (2, 8), "wave 2 has 8 zombies");
    }

    #[test]
    fn zombies_close_in_and_bite_with_a_cooldown() {
        let build = crate::build::season3();
        let (mut horde, mut ids) = horde();
        horde.press(build, &ids, horde.props.start_button, 0);
        let player = crate::content::get().practice_zone.spawn.position;
        let (mut now, mut bitten) = (0, 0.);
        while now < 20_000 {
            now += 33;
            bitten += horde.tick(build, &mut ids, now, 0, player, true).bites.len() as f32 * MELEE_DAMAGE;
        }
        assert!(bitten >= MELEE_DAMAGE, "{bitten}");
        assert!(bitten <= 6. * MELEE_DAMAGE * (20_000 / MELEE_INTERVAL_MS) as f32);
    }

    #[test]
    fn all_nine_rabbids_unlock_the_buttons() {
        let build = crate::build::season3();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let props = build.practice.horde.as_ref().unwrap();
        let mut horde = Horde::new(props, false);
        assert!(!horde.reset(build, &mut ids).is_empty(), "the buttons hide");
        assert!(horde.press(build, &ids, props.start_button, 0).is_empty(), "locked buttons do nothing");
        for &rabbid in &props.rabbids[..8] {
            assert!(horde.hunt(build, &mut ids, rabbid).is_empty());
            assert!(horde.hunt(build, &mut ids, rabbid).is_empty(), "a second hit counts once");
        }
        assert!(!horde.unlocked());
        assert!(!horde.hunt(build, &mut ids, props.rabbids[8]).is_empty(), "the ninth shows the buttons");
        assert!(horde.unlocked());
        assert!(!horde.press(build, &ids, props.start_button, 0).is_empty());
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
    fn button_text_is_a_json_string_input() {
        let build = crate::build::season3();
        let (horde, ids) = horde();
        let frames = panel(build, &ids, horde.props.wave_counter, Some("   WAVE 3   "));
        let text = b"\"   WAVE 3   \"";
        assert!(frames.windows(text.len()).any(|window| window == text));
        let mut reader = crate::wire::FrameReader::default();
        reader.push(&frames);
        let visible = crate::wire::Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
        assert!(!visible.body.windows(6).any(|window| window == b"string"), "the visibility record carries no text");
    }
}
