//! A bot's decisions, after the original player bot behaviour (`bhv_bot`): roam the map's
//! waypoints, fight the enemy it sees with the difficulty profile's spring-damped aim, aim
//! error and shoot thresholds, reload and respawn.

use std::f32::consts::{PI, TAU};

use crate::build::WeaponCombat;
use crate::content::{BotDifficulty, Spawn, TargetPart};
use crate::wire::Id;

use super::super::collision::{Collision, Query};
use super::super::navigation::Navigation;
use super::record::{self, Action, Ammo, Contact, Record, SoldierHit, WeaponUse};

/// Clients send an input record about every 16 ms.
const RECORD_MS: u64 = 16;
/// A tick that fell behind writes at most this many records; the rest of the gap is skipped.
const MAX_RECORDS: usize = 8;
/// The locomotion action a dying client sends.
const DYING: i32 = super::super::actions::DYING;

/// Live-measured speeds in metres per second.
const RUN_SPEED: f32 = 4.9;
const STRAFE_SPEED: f32 = 3.9;
const SPRINT_SPEED: f32 = 7.2;
/// Movement-state byte: standing, running, sprinting.
const STANDING: u8 = 0;
const RUNNING: u8 = 2;
const SPRINTING: u8 = 3;
/// Stick magnitudes clients report running forward and strafing.
const STICK_FORWARD: f32 = 3157.;
const STICK_SIDE: f32 = 2556.;

const EYE_HEIGHT: f32 = 1.55;
const SOLDIER_HEIGHT: f32 = 1.8;
const SOLDIER_RADIUS: f32 = 0.35;
const HEAD_HEIGHT: f32 = 1.62;
const CHEST_HEIGHT: f32 = 1.25;
/// How far a shot that hits nothing reports its end.
const SHOT_RANGE: f32 = 150.;
/// Bots notice enemies in front of them up to this range, and any enemy this close.
const SIGHT_RANGE: f32 = 80.;
const HALF_VISION_CONE: f32 = 70. * PI / 180.;
const HEARING_RANGE: f32 = 6.;
/// The original `CombatTargetDuration`: a lost target is chased this long.
const TARGET_MEMORY_MS: u64 = 5000;
/// Reload length; the server only checks that a reload conserves rounds.
const RELOAD_MS: u64 = 2500;
/// `waypointnavigationconfig`: each use makes a waypoint costlier, and the cost decays.
const WAYPOINT_USE_COST: f32 = 5.;
const WAYPOINT_COST_DECAY: f32 = 0.5;
/// Grid spacing of the roam goals spread over a map's walkable area.
pub const ROAM_SPACING: f32 = 8.;
/// How often a bot without a target heads for an enemy's area instead of the cheapest waypoint.
const INVESTIGATE_CHANCE: f32 = 0.35;
const ROUTE_REFRESH_MS: u64 = 1000;
const STUCK_MS: u64 = 2500;

/// What the bot knows of its own soldier from the server.
pub struct Me<'a> {
    pub now: u64,
    pub alive: bool,
    /// The first spawn completed and the match runs.
    pub active: bool,
    pub incarnation: u64,
    pub spawn: Spawn,
    /// Records measure positions from here.
    pub origin: [f32; 3],
    pub weapon: Option<Held<'a>>,
    /// Enemies that hit this bot, newest first.
    pub attackers: Vec<usize>,
}

#[derive(Clone)]
pub struct Held<'a> {
    pub item: Id,
    pub item_type: Id,
    pub clip: i32,
    pub reserve: i32,
    pub capacity: i32,
    pub combat: &'a WeaponCombat,
}

/// Another soldier as the bot perceives it.
#[derive(Debug, Clone, Copy)]
pub struct Soldier {
    pub conn: usize,
    /// Its entity in the bot's world, once shown there.
    pub entity: Option<Id>,
    pub position: [f32; 3],
    pub alive: bool,
    /// Map collision leaves a line of sight from the bot's eyes.
    pub in_sight: bool,
}

pub struct World<'a> {
    pub enemies: &'a [Soldier],
    pub collision: Option<&'a Collision>,
    pub navigation: Option<&'a Navigation>,
}

/// The match's roam goals and their use costs, which all its bots share so that they spread out.
pub struct Roam {
    points: Vec<[f32; 3]>,
    costs: Vec<f32>,
    at: u64,
}

impl Roam {
    pub fn new(points: Vec<[f32; 3]>) -> Self {
        Self { costs: vec![0.; points.len()], points, at: 0 }
    }

    fn decay(&mut self, now: u64) {
        let elapsed = now.saturating_sub(self.at) as f32 / 1000.;
        self.at = now;
        for cost in &mut self.costs { *cost = (*cost - WAYPOINT_COST_DECAY * elapsed).max(0.); }
    }
}

#[derive(Debug, Clone, Copy)]
struct Target {
    conn: usize,
    since: u64,
    seen_at: u64,
    position: [f32; 3],
    velocity: [f32; 3],
    /// The aim error in radians as heading and pitch, and when the bot picks another.
    error: [f32; 2],
    error_until: u64,
    head: bool,
    shooting: bool,
    /// The reaction and hesitation before the first round.
    ready_at: u64,
}

pub struct Brain {
    difficulty: BotDifficulty,
    random: Random,
    sequence: i32,
    clock: Option<u64>,
    locomotion: u32,
    weapon_sequence: u32,
    ammo_counter: u8,
    pellet_counter: u8,
    contact_tail: i32,
    incarnation: Option<u64>,
    dying_sent: bool,
    position: [f32; 3],
    /// Facing (`atan2(dx, dz)`) and vertical look, radians, and their angular velocities.
    heading: f32,
    pitch: f32,
    turn: [f32; 2],
    path: Vec<[f32; 3]>,
    routed_at: u64,
    progress: ([f32; 3], u64),
    sprinting: bool,
    /// Running after the target rather than strafing in front of it.
    chasing: bool,
    target: Option<Target>,
    next_round: u64,
    reload_until: Option<u64>,
    strafe: f32,
    strafe_until: u64,
    paused_until: u64,
    actions: Vec<Action>,
}

impl Brain {
    pub fn new(difficulty: BotDifficulty, seed: u64) -> Self {
        Self { difficulty, random: Random(seed | 1), sequence: 1, clock: None, locomotion: 0, weapon_sequence: 0, ammo_counter: 0,
            pellet_counter: 0, contact_tail: 0, incarnation: None, dying_sent: false, position: [0.; 3], heading: 0., pitch: 0.,
            turn: [0.; 2], path: Vec::new(), routed_at: 0, progress: ([0.; 3], 0), sprinting: false, chasing: false, target: None, next_round: 0,
            reload_until: None, strafe: 1., strafe_until: 0, paused_until: 0, actions: Vec::new() }
    }

    /// A random index below `count`, for the bot's choices of kit.
    pub fn pick(&mut self, count: usize) -> usize { self.random.below(count) }

    /// The records since the previous call. A dead bot sends its dying action once and then nothing.
    pub fn think(&mut self, me: &Me, world: &World, roam: &mut Roam) -> Vec<Record> {
        if self.incarnation != Some(me.incarnation) {
            self.incarnation = Some(me.incarnation);
            self.position = me.spawn.position;
            self.heading = me.spawn.angle;
            self.pitch = 0.;
            self.turn = [0.; 2];
            self.path.clear();
            self.target = None;
            self.dying_sent = false;
            self.reload_until = None;
            self.progress = (self.position, me.now);
        }
        if !me.alive {
            if self.dying_sent || !me.active { return Vec::new(); }
            self.dying_sent = true;
            self.target = None;
            self.locomotion += 1;
            self.actions.push(Action::Locomotion { sequence: self.locomotion, kind: DYING });
            let clock = self.clock.map_or(me.now, |clock| me.now.max(clock + 1));
            return vec![self.record(clock, me.origin, [0.; 2], STANDING)];
        }
        let start = self.clock.unwrap_or(me.now.saturating_sub(RECORD_MS));
        let steps = ((me.now.saturating_sub(start)) / RECORD_MS).clamp(1, MAX_RECORDS as u64);
        if !me.active {
            // Until the match starts the soldier stands at its spawn; its records carry the spawn transitions.
            let clock = me.now.max(start + 1);
            return vec![self.record(clock, me.origin, [0.; 2], STANDING)];
        }
        self.decide(me, world, roam);
        // Rounds and reloads of this call change the clip before the server applies them.
        let mut weapon = me.weapon.clone();
        let mut records = Vec::new();
        let first = me.now.saturating_sub((steps - 1) * RECORD_MS).max(start + 1);
        for step in 0..steps {
            let clock = first + step * RECORD_MS;
            let dt = RECORD_MS as f32 / 1000.;
            self.aim(dt, clock);
            let (stick, state) = self.walk(dt);
            if let Some(weapon) = &mut weapon {
                self.handle_weapon(weapon, clock, world);
            }
            records.push(self.record(clock, me.origin, stick, state));
        }
        records
    }

    fn record(&mut self, clock: u64, origin: [f32; 3], stick: [f32; 2], state: u8) -> Record {
        self.clock = Some(clock);
        let sequence = self.sequence;
        self.sequence += 1;
        let [side, forward] = stick;
        let scale = |direction: f32, magnitude: f32| (direction * magnitude).round() as i16;
        let length = side.hypot(forward);
        let magnitude = if length < 1e-3 { 0. } else {
            // Clients report a smaller magnitude strafing than running forward.
            STICK_SIDE + (STICK_FORWARD - STICK_SIDE) * (forward / length).abs()
        };
        let (side, forward) = if length < 1e-3 { (0., 0.) } else { (side / length, forward / length) };
        let offset = std::array::from_fn(|axis| self.position[axis] - origin[axis]);
        Record { sequence, clock, stick: [scale(side, magnitude), scale(forward, magnitude), scale(side, 32767.), scale(forward, 32767.)],
            heading: self.heading, pitch: (self.pitch / PI * 32767.).round().clamp(-32767., 32767.) as i16, offset, state,
            actions: std::mem::take(&mut self.actions) }
    }

    /// Picks or keeps a target, reloads when idle and plans where to go.
    fn decide(&mut self, me: &Me, world: &World, roam: &mut Roam) {
        let now = me.now;
        let (position, heading) = (self.position, self.heading);
        let eye = above(position, EYE_HEIGHT);
        let noticed = |soldier: &Soldier| {
            let to = sub(soldier.position, position);
            let distance = flat_length(to);
            soldier.alive && soldier.in_sight && soldier.entity.is_some() && distance <= SIGHT_RANGE
                && (distance <= HEARING_RANGE || angle_between(heading, to[0].atan2(to[2])).abs() <= HALF_VISION_CONE)
        };
        let attacker = me.attackers.iter().find_map(|&conn| world.enemies.iter()
            .find(|soldier| soldier.conn == conn && soldier.alive && soldier.in_sight && soldier.entity.is_some()));
        if let Some(target) = &mut self.target {
            match world.enemies.iter().find(|soldier| soldier.conn == target.conn) {
                Some(soldier) if soldier.alive && soldier.in_sight && soldier.entity.is_some() => {
                    let elapsed = now.saturating_sub(target.seen_at).max(1) as f32 / 1000.;
                    let velocity = std::array::from_fn(|axis| (soldier.position[axis] - target.position[axis]) / elapsed);
                    target.velocity = velocity;
                    target.position = soldier.position;
                    target.seen_at = now;
                }
                Some(soldier) if soldier.alive && now < target.seen_at + TARGET_MEMORY_MS => { target.shooting = false; }
                _ => self.target = None,
            }
        }
        let current_visible = self.target.is_some_and(|target| target.seen_at == now);
        if !current_visible {
            let nearest = world.enemies.iter().filter(|soldier| noticed(soldier)).copied()
                .min_by(|a, b| distance(eye, a.position).total_cmp(&distance(eye, b.position)));
            if let Some(soldier) = attacker.copied().or(nearest) {
                self.engage(soldier, now);
            }
        }
        roam.decay(now);
        if self.target.is_none() && self.reload_until.is_none() && let Some(weapon) = &me.weapon
            && weapon.clip < weapon.capacity / 2 && weapon.reserve > 0 {
            self.reload_until = Some(now + RELOAD_MS);
        }
        self.plan_route(me, world, roam);
    }

    fn engage(&mut self, soldier: Soldier, now: u64) {
        let difficulty = self.difficulty;
        let range = distance(self.position, soldier.position);
        let head = range >= difficulty.min_range_for_headshot && self.random.chance(difficulty.head_aim);
        let delay = difficulty.shoot_reaction + difficulty.shoot_hesitation * self.random.unit();
        self.target = Some(Target { conn: soldier.conn, since: now, seen_at: now, position: soldier.position, velocity: [0.; 3],
            error: [0.; 2], error_until: now, head, shooting: false, ready_at: now + (delay * 1000.) as u64 });
        self.path.clear();
        self.routed_at = 0;
    }

    /// Where the bot's aim should rest: the target's head or chest, led by its movement.
    fn aim_point(&self, target: &Target) -> [f32; 3] {
        let lead = self.difficulty.anticipation.max(0.);
        let height = if target.head { HEAD_HEIGHT } else { CHEST_HEIGHT };
        std::array::from_fn(|axis| target.position[axis] + target.velocity[axis] * lead + if axis == 1 { height } else { 0. })
    }

    /// Turns the view with the profile's spring and damper towards the target plus its aim error,
    /// or towards where the bot walks.
    fn aim(&mut self, dt: f32, now: u64) {
        let difficulty = self.difficulty;
        let desired = match self.target {
            Some(mut target) => {
                if now >= target.error_until {
                    let progress = (now.saturating_sub(target.since) as f32 / 1000. / difficulty.max_aim_time.max(0.01)).min(1.);
                    for axis in 0..2 {
                        let bound = (difficulty.worst_aim[axis] + (difficulty.best_aim[axis] - difficulty.worst_aim[axis]) * progress).to_radians();
                        target.error[axis] = (self.random.unit() * 2. - 1.) * bound;
                    }
                    target.error_until = now + (difficulty.imperfect_target_duration * 1000.) as u64;
                    self.target = Some(target);
                }
                let [heading, pitch] = angles(above(self.position, EYE_HEIGHT), self.aim_point(&target));
                [heading + target.error[0], pitch + target.error[1]]
            }
            None => {
                let heading = self.path.first().map(|&next| sub(next, self.position))
                    .filter(|to| flat_length(*to) > 0.2).map_or(self.heading, |to| to[0].atan2(to[2]));
                [heading, 0.]
            }
        };
        let limit = difficulty.max_aim_angular_velocity.to_radians();
        let errors = [angle_between(self.heading, desired[0]), desired[1] - self.pitch];
        for (axis, error) in errors.into_iter().enumerate() {
            let acceleration = difficulty.aim_spring[axis] * error - difficulty.aim_damper[axis] * self.turn[axis];
            self.turn[axis] = (self.turn[axis] + acceleration * dt).clamp(-limit, limit);
        }
        self.heading = (self.heading + self.turn[0] * dt + PI).rem_euclid(TAU) - PI;
        self.pitch = (self.pitch + self.turn[1] * dt).clamp(-1.4, 1.4);
    }

    /// Follows the planned path; returns the stick (strafe, forward) and the movement state.
    fn walk(&mut self, dt: f32) -> ([f32; 2], u8) {
        let speed = match (self.target.is_some(), self.chasing, self.sprinting) {
            (true, false, _) => STRAFE_SPEED,
            (false, _, true) => SPRINT_SPEED,
            _ => RUN_SPEED,
        };
        let mut budget = speed * dt;
        let start = self.position;
        while budget > 0. && let Some(&next) = self.path.first() {
            let to = sub(next, self.position);
            let length = flat_length(to);
            if length <= budget {
                self.position = next;
                budget -= length;
                self.path.remove(0);
            } else {
                let t = budget / length;
                self.position = std::array::from_fn(|axis| self.position[axis] + to[axis] * t);
                budget = 0.;
            }
        }
        let moved = sub(self.position, start);
        if flat_length(moved) < 1e-4 {
            return ([0.; 2], STANDING);
        }
        let direction = moved[0].atan2(moved[2]) - self.heading;
        let state = if self.target.is_none() && self.sprinting && angle_between(0., direction).abs() < 0.5 { SPRINTING } else { RUNNING };
        ([direction.sin(), direction.cos()], state)
    }

    fn plan_route(&mut self, me: &Me, world: &World, roam: &mut Roam) {
        let now = me.now;
        let Some(navigation) = world.navigation else { return };
        if distance(self.progress.0, self.position) > 1. {
            self.progress = (self.position, now);
        } else if !self.path.is_empty() && now >= self.progress.1 + STUCK_MS {
            // Stuck against something the navigation does not know: go elsewhere.
            self.path.clear();
            self.target = None;
            self.progress = (self.position, now);
        }
        match self.target {
            Some(target) => {
                let preferred = preferred_range(me.weapon.as_ref().map(|weapon| weapon.combat));
                let range = distance(self.position, target.position);
                if now < self.routed_at + ROUTE_REFRESH_MS && !(self.path.is_empty() && now >= self.strafe_until) { return; }
                self.routed_at = now;
                self.sprinting = false;
                let visible = target.seen_at == now;
                self.chasing = !visible || range > preferred;
                if self.chasing {
                    self.path = navigation.route(self.position, target.position);
                } else if now >= self.strafe_until {
                    let difficulty = self.difficulty;
                    if self.random.chance(difficulty.combat_pause_likelihood) && now >= self.paused_until + 3000 {
                        self.paused_until = now + (difficulty.combat_pause * 1000.) as u64;
                    }
                    self.strafe = if self.random.chance(0.5) { 1. } else { -1. };
                    self.strafe_until = now + 800 + self.random.below(1200) as u64;
                    if now < self.paused_until { self.path.clear(); return; }
                    let to = sub(target.position, self.position);
                    let length = flat_length(to).max(1e-3);
                    let side = [to[2] / length * self.strafe, 0., -to[0] / length * self.strafe];
                    let goal = std::array::from_fn(|axis| self.position[axis] + side[axis] * 3.);
                    self.path = navigation.route(self.position, goal);
                }
            }
            None => {
                if !self.path.is_empty() || roam.points.is_empty() { return; }
                let goal = self.choose_waypoint(world, roam);
                self.path = navigation.route(self.position, goal);
                self.sprinting = true;
                self.routed_at = now;
            }
        }
    }

    /// The cheapest goal, or one near a living enemy when the bot goes looking for one.
    fn choose_waypoint(&mut self, world: &World, roam: &mut Roam) -> [f32; 3] {
        let points = &roam.points;
        let enemies: Vec<_> = world.enemies.iter().filter(|soldier| soldier.alive).collect();
        let index = if !enemies.is_empty() && self.random.chance(INVESTIGATE_CHANCE) {
            let enemy = enemies[self.random.below(enemies.len())].position;
            (0..points.len()).min_by(|&a, &b| distance(points[a], enemy).total_cmp(&distance(points[b], enemy))).expect("goals exist")
        } else {
            // Ties and near-ties go to a random one of the cheapest, away from where the bot stands.
            let mut order: Vec<usize> = (0..points.len()).filter(|&index| distance(points[index], self.position) > 10.).collect();
            if order.is_empty() { order = (0..points.len()).collect(); }
            order.sort_by(|&a, &b| roam.costs[a].total_cmp(&roam.costs[b]));
            order[self.random.below(order.len().min(4))]
        };
        roam.costs[index] += WAYPOINT_USE_COST;
        points[index]
    }

    /// Fires when the aim rests close enough on a visible target and reloads an empty clip.
    fn handle_weapon(&mut self, weapon: &mut Held, clock: u64, world: &World) {
        if let Some(until) = self.reload_until {
            if clock < until { return; }
            self.reload_until = None;
            let loaded = (weapon.capacity - weapon.clip).min(weapon.reserve);
            weapon.clip += loaded;
            weapon.reserve -= loaded;
            self.weapon_action(weapon, Ammo { kind: record::RELOAD, counter: 0, clip: weapon.clip, reserve: weapon.reserve }, Vec::new());
            return;
        }
        let Some(mut target) = self.target else { return };
        let visible = target.seen_at + 100 >= clock;
        let eye = above(self.position, EYE_HEIGHT);
        let [heading, pitch] = angles(eye, self.aim_point(&target));
        let off = [angle_between(self.heading, heading).abs().to_degrees(), (pitch - self.pitch).abs().to_degrees()];
        let difficulty = self.difficulty;
        if !visible || off[0] > difficulty.angles_to_stop_shoot[0] || off[1] > difficulty.angles_to_stop_shoot[1] {
            target.shooting = false;
        } else if clock >= target.ready_at && off[0] <= difficulty.angles_to_shoot[0] && off[1] <= difficulty.angles_to_shoot[1] {
            target.shooting = true;
        }
        self.target = Some(target);
        if !target.shooting || clock < self.next_round { return; }
        if weapon.clip <= 0 {
            if weapon.reserve > 0 { self.reload_until = Some(clock + RELOAD_MS); }
            return;
        }
        let rpm = weapon.combat.rpm.max(weapon.combat.burst_rpm).max(1.);
        self.next_round = clock + (60_000. / rpm).ceil() as u64;
        let pellets = (0..weapon.combat.bullets_per_round.max(1)).map(|_| {
            // Pellets spread around the aim; a rifle round leaves along it.
            let spread = if weapon.combat.bullets_per_round > 1 { 3f32.to_radians() } else { 0. };
            let heading = self.heading + (self.random.unit() * 2. - 1.) * spread;
            let pitch = self.pitch + (self.random.unit() * 2. - 1.) * spread;
            self.pellet_counter = self.pellet_counter.wrapping_add(1);
            self.contact_tail += 1;
            let (end, hit) = shoot(eye, heading, pitch, &target, world);
            Contact { origin: eye, clock: clock * 2, end, counter: self.pellet_counter, tail: self.contact_tail, hit }
        }).collect();
        weapon.clip -= 1;
        self.weapon_action(weapon, Ammo { kind: record::FIRE, counter: 0, clip: weapon.clip, reserve: weapon.reserve }, pellets);
    }

    fn weapon_action(&mut self, weapon: &Held, mut ammo: Ammo, pellets: Vec<Contact>) {
        self.weapon_sequence += 1;
        self.ammo_counter = self.ammo_counter.wrapping_add(1);
        ammo.counter = self.ammo_counter;
        self.actions.push(Action::Weapon(WeaponUse { sequence: self.weapon_sequence, item: weapon.item, item_type: weapon.item_type,
            ammo, pellets }));
    }
}

/// Where a round leaving `eye` along heading and pitch ends: on the target's body when it passes
/// through it before a wall, otherwise at the wall or its range.
fn shoot(eye: [f32; 3], heading: f32, pitch: f32, target: &Target, world: &World) -> ([f32; 3], Option<SoldierHit>) {
    let direction = [heading.sin() * pitch.cos(), pitch.sin(), heading.cos() * pitch.cos()];
    let far = std::array::from_fn(|axis| eye[axis] + direction[axis] * SHOT_RANGE);
    let wall = world.collision.and_then(|collision| collision.impact(eye, far, Query::Shot));
    let wall_distance = wall.map_or(SHOT_RANGE, |at| distance(eye, at));
    let soldier = world.enemies.iter().find(|soldier| soldier.conn == target.conn && soldier.alive);
    if let Some(soldier) = soldier && let Some(entity) = soldier.entity
        && let Some(along) = cylinder_hit(eye, direction, soldier.position) && along < wall_distance {
        let impact = std::array::from_fn(|axis| eye[axis] + direction[axis] * along);
        let local: [f32; 3] = sub(impact, soldier.position);
        let part = super::super::damage_feedback::body_part(part_at(local[1]));
        return (impact, Some(SoldierHit { entity, part, local }));
    }
    (wall.unwrap_or(far), None)
}

/// The distance along a unit ray at which it enters a standing soldier's cylinder.
fn cylinder_hit(from: [f32; 3], direction: [f32; 3], feet: [f32; 3]) -> Option<f32> {
    let (dx, dz) = (from[0] - feet[0], from[2] - feet[2]);
    let a = direction[0] * direction[0] + direction[2] * direction[2];
    let b = 2. * (dx * direction[0] + dz * direction[2]);
    let c = dx * dx + dz * dz - SOLDIER_RADIUS * SOLDIER_RADIUS;
    let height = |t: f32| from[1] + direction[1] * t - feet[1];
    let inside = |t: f32| (0. ..=SOLDIER_HEIGHT).contains(&height(t));
    if a < 1e-6 { return None; }
    let root = b * b - 4. * a * c;
    if root < 0. { return None; }
    let (near, far) = ((-b - root.sqrt()) / (2. * a), (-b + root.sqrt()) / (2. * a));
    if near > 0. && inside(near) { return Some(near); }
    // A steep ray enters through the top of the head.
    if direction[1].abs() > 1e-6 {
        let top = (feet[1] + SOLDIER_HEIGHT - from[1]) / direction[1];
        if top > 0. && top >= near && top <= far { return Some(top); }
    }
    None
}

/// The body part a hit at this height above the feet strikes.
fn part_at(height: f32) -> TargetPart {
    match height {
        h if h >= 1.5 => TargetPart::Head,
        h if h >= 1.15 => TargetPart::UpperBody,
        h if h >= 0.9 => TargetPart::MiddleBody,
        h if h >= 0.7 => TargetPart::LowerBody,
        h if h >= 0.4 => TargetPart::UpperLegs,
        _ => TargetPart::LowerLegs,
    }
}

/// The range a bot keeps from its target with this weapon.
fn preferred_range(weapon: Option<&WeaponCombat>) -> f32 {
    match weapon {
        Some(weapon) if weapon.bullets_per_round > 1 => 7.,
        Some(weapon) if weapon.rpm < 120. => 35.,
        _ => 18.,
    }
}

fn angles(from: [f32; 3], to: [f32; 3]) -> [f32; 2] {
    let delta = sub(to, from);
    [delta[0].atan2(delta[2]), delta[1].atan2(flat_length(delta))]
}

/// The signed shortest turn from `from` to `to`.
fn angle_between(from: f32, to: f32) -> f32 {
    (to - from + PI).rem_euclid(TAU) - PI
}

fn above(feet: [f32; 3], height: f32) -> [f32; 3] { [feet[0], feet[1] + height, feet[2]] }
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] { std::array::from_fn(|axis| a[axis] - b[axis]) }
fn flat_length(v: [f32; 3]) -> f32 { v[0].hypot(v[2]) }
fn distance(a: [f32; 3], b: [f32; 3]) -> f32 { let d = sub(a, b); (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() }

/// A small xorshift generator; bots need no cryptographic randomness.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    /// Uniform in [0, 1).
    fn unit(&mut self) -> f32 { (self.next() >> 40) as f32 / (1u64 << 24) as f32 }
    fn chance(&mut self, likelihood: f32) -> bool { self.unit() < likelihood }
    fn below(&mut self, count: usize) -> usize { (self.next() % count as u64) as usize }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floor() -> Navigation {
        let vertices = vec![[-50., 0., -50.], [50., 0., -50.], [50., 0., 50.], [-50., 0., 50.]];
        Navigation::new(vertices, vec![[0, 1, 2], [0, 2, 3]]).unwrap()
    }

    fn me(now: u64) -> Me<'static> {
        Me { now, alive: true, active: true, incarnation: 1, spawn: Spawn { position: [0.; 3], angle: 0. }, origin: [0.; 3],
            weapon: None, attackers: Vec::new() }
    }

    #[test]
    fn a_roaming_bot_runs_to_a_waypoint_at_a_players_speed_and_faces_its_way() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[30., 0., 0.]]);
        let world = World { enemies: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(crate::content::get().bots.difficulties.medium, 7);
        let mut previous: Option<Record> = None;
        for tick in 0..200u64 {
            for record in brain.think(&me(1000 + tick * 33), &world, &mut roam) {
                if let Some(previous) = &previous {
                    let seconds = (record.clock - previous.clock) as f32 / 1000.;
                    let step = sub(record.offset, previous.offset);
                    assert!(flat_length(step) <= SPRINT_SPEED * seconds + 1e-3, "{step:?} in {seconds} s");
                    assert!(record.sequence == previous.sequence + 1 && record.clock > previous.clock);
                }
                previous = Some(record);
            }
        }
        let last = previous.unwrap();
        assert!((last.offset[0] - 30.).abs() < 0.5 && last.offset[2].abs() < 0.5, "{:?}", last.offset);
        assert_eq!(last.state, STANDING, "it arrived");
        assert!((brain.heading - PI / 2.).abs() < 0.1, "it turned towards +x: {}", brain.heading);
    }

    #[test]
    fn a_dead_bot_sends_its_dying_action_once() {
        let world = World { enemies: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new());
        let mut brain = Brain::new(crate::content::get().bots.difficulties.weak, 3);
        assert_eq!(brain.think(&me(1000), &world, &mut roam).len(), 1);
        let dead = Me { alive: false, ..me(1033) };
        let records = brain.think(&dead, &world, &mut roam);
        assert!(matches!(records[0].actions[..], [Action::Locomotion { kind: DYING, .. }]));
        assert!(brain.think(&Me { alive: false, ..me(1066) }, &world, &mut roam).is_empty());
        // The next life starts at its spawn.
        let reborn = Me { incarnation: 2, spawn: Spawn { position: [5., 0., 5.], angle: 1. }, origin: [5., 0., 5.], ..me(1100) };
        assert_eq!(brain.think(&reborn, &world, &mut roam)[0].offset, [0.; 3]);
    }

    #[test]
    fn rays_hit_the_soldier_cylinder_at_the_part_of_their_height() {
        let along = cylinder_hit([0., 1.55, -10.], [0., 0., 1.], [0., 0., 0.]).unwrap();
        assert!((along - (10. - SOLDIER_RADIUS)).abs() < 1e-4);
        assert!(cylinder_hit([1., 1.55, -10.], [0., 0., 1.], [0., 0., 0.]).is_none());
        assert!(cylinder_hit([0., 2.5, -10.], [0., 0., 1.], [0., 0., 0.]).is_none());
        assert_eq!(part_at(1.6), TargetPart::Head);
        assert_eq!(part_at(1.2), TargetPart::UpperBody);
    }
}

#[cfg(test)]
mod arena_tests {
    use super::*;

    #[test]
    #[ignore = "requires the installed data packs"]
    fn bots_roam_arena_from_every_spawn() {
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        super::super::super::navigation::load(&data).unwrap();
        let build = crate::build::season3();
        let map = build.matchmaking.maps.iter().find(|map| map.key == "arena").unwrap();
        let navigation = super::super::super::navigation::for_map(build, map).unwrap();
        let loading = map.loading.as_ref().unwrap();
        let seeds: Vec<[f32; 3]> = loading.respawns["tdm"].iter().flatten().map(|spawn| spawn.position).collect();
        let mut roam = Roam::new(navigation.spread(&seeds, ROAM_SPACING));
        println!("{} roam goals", roam.points.len());
        let world = World { enemies: &[], collision: None, navigation: Some(navigation) };
        for (team, spawns) in loading.spawns["tdm"].iter().enumerate() {
            for (slot, &spawn) in spawns.iter().enumerate() {
                let mut brain = Brain::new(crate::content::get().bots.difficulties.medium, 11 + slot as u64);
                let me = |now| Me { now, alive: true, active: true, incarnation: 1, spawn, origin: spawn.position, weapon: None,
                    attackers: Vec::new() };
                let mut travelled = 0.;
                let mut last = spawn.position;
                for tick in 0..1800u64 {
                    for record in brain.think(&me(tick * 33), &world, &mut roam) {
                        let at = std::array::from_fn(|axis| spawn.position[axis] + record.offset[axis]);
                        travelled += distance(at, last);
                        last = at;
                    }
                }
                assert!(travelled > 150., "team {team} slot {slot} moved only {travelled} m in a minute");
            }
        }
    }
}
