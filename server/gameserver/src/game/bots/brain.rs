//! A bot's decisions, after the original player bot behaviour (`bhv_bot`): roam the map's
//! waypoints, fight the enemy it sees with the difficulty profile's spring-damped aim, aim
//! error and shoot thresholds, reload and respawn.

use std::f32::consts::{PI, TAU};

use crate::build::WeaponCombat;
use crate::content::{BotDifficulty, Spawn, TargetPart};
use crate::wire::Id;

use super::super::collision::Collision;
use super::super::navigation::{Ledge, Ledges, Leg, Navigation};
use super::record::{self, Action, Ammo, Contact, Mantle, Record, SoldierHit, WeaponUse};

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

/// Logged mantles take 33 input records (0.53 s), those up to 1.35 m about 22.
const MANTLE_RECORDS: usize = 33;
const LOW_MANTLE_RECORDS: usize = 22;
const LOW_MANTLE: f32 = 1.35;
/// The first part of a mantle closes in on the wall; the rest rises over it.
const MANTLE_APPROACH: f32 = 0.25;
/// Clients stand this far from the wall when they mantle, beyond the navigation's foot edge.
const MANTLE_STAND: f32 = 0.4;
const GRAVITY: f32 = 9.81;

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
/// Goals this far above the map's lowest goal count as high ground, which bots prefer by this much cost.
const HIGH_GROUND: f32 = 1.;
const HIGH_GROUND_BONUS: f32 = 6.;
/// How often a bot without a target heads for an enemy's area instead of the cheapest waypoint.
const INVESTIGATE_CHANCE: f32 = 0.35;
/// A goal another bot heads for costs this much more, falling off to nothing this far from it, so bots spread out.
const CROWD_COST: f32 = 15.;
const CROWD_RADIUS: f32 = 25.;
/// Each bot closes in on a target from up to this far either side of the direct line, and strafes away from
/// a teammate this close.
const FLANK_ANGLE: f32 = 50. * PI / 180.;
const ELBOW_ROOM: f32 = 6.;
/// Bots wander this far around an objective's spot.
const OBJECTIVE_SPREAD: f32 = 5.;
const ROUTE_REFRESH_MS: u64 = 1000;
const STUCK_MS: u64 = 2500;

/// What the bot knows of its own soldier from the server.
pub struct Me<'a> {
    /// The bot's connection number.
    pub conn: usize,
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
    /// Where the living teammates stand.
    pub allies: &'a [[f32; 3]],
    pub collision: Option<&'a Collision>,
    pub navigation: Option<&'a Navigation>,
}

/// The match's roam goals and their use costs, which all its bots share so that they spread out.
pub struct Roam {
    points: Vec<[f32; 3]>,
    costs: Vec<f32>,
    /// A fixed cost per goal: negative on high ground.
    bias: Vec<f32>,
    at: u64,
    /// The walls bots mantle up and drop down.
    ledges: Ledges,
    /// The goal each bot heads for, by connection.
    claims: std::collections::HashMap<usize, [f32; 3]>,
    /// Objective areas (a mode's capture zones) that bots without a target head for, as a spot inside each.
    objectives: Vec<[f32; 3]>,
}

impl Roam {
    pub fn new(points: Vec<[f32; 3]>, ledges: Ledges) -> Self {
        let floor = points.iter().map(|point| point[1]).fold(f32::INFINITY, f32::min);
        let bias = points.iter().map(|point| if point[1] >= floor + HIGH_GROUND { -HIGH_GROUND_BONUS } else { 0. }).collect();
        Self { costs: vec![0.; points.len()], bias, points, at: 0, ledges, claims: Default::default(), objectives: Vec::new() }
    }

    /// Sets the areas that bots contest or defend; none sends them roaming.
    pub fn set_objectives(&mut self, objectives: Vec<[f32; 3]>) {
        self.objectives = objectives;
    }

    /// Claims the goal nearest to `point` that no other bot heads for nearby.
    fn claim_near(&mut self, conn: usize, point: [f32; 3]) -> [f32; 3] {
        let cost = |goal: [f32; 3]| distance(goal, point) + self.crowd(goal, conn);
        let goal = self.points.iter().copied().min_by(|&a, &b| cost(a).total_cmp(&cost(b))).expect("goals exist");
        self.claims.insert(conn, goal);
        goal
    }

    /// What the other bots' goals add to `point`.
    fn crowd(&self, point: [f32; 3], conn: usize) -> f32 {
        self.claims.iter().filter(|&(&claimant, _)| claimant != conn)
            .map(|(_, &goal)| CROWD_COST * (1. - distance(point, goal) / CROWD_RADIUS).max(0.)).sum()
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
    path: Vec<Leg>,
    /// The positions of a mantle or drop in progress, one per record, with the action each record carries.
    traverse: std::collections::VecDeque<([f32; 3], Option<Action>)>,
    navigation_sequence: u32,
    /// The heading held while a mantle lasts.
    facing: Option<f32>,
    routed_at: u64,
    progress: ([f32; 3], u64),
    sprinting: bool,
    /// Running after the target rather than strafing in front of it.
    chasing: bool,
    /// The bot's own angle off the line to its target when it closes in.
    flank: f32,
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
            turn: [0.; 2], path: Vec::new(), traverse: Default::default(), navigation_sequence: 0, facing: None, routed_at: 0, progress: ([0.; 3], 0), sprinting: false, chasing: false, flank: 0., target: None, next_round: 0,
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
            self.traverse.clear();
            self.facing = None;
            self.target = None;
            self.dying_sent = false;
            self.reload_until = None;
            self.progress = (self.position, me.now);
        }
        if !me.alive {
            roam.claims.remove(&me.conn);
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
        self.flank = (self.random.unit() * 2. - 1.) * FLANK_ANGLE;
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
            // A mantling soldier faces the wall it climbs.
            _ if self.facing.is_some() => [self.facing.unwrap(), 0.],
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
                let next = self.traverse.back().map(|&(at, _)| at).or_else(|| self.path.first().map(Leg::end));
                let heading = next.map(|next| sub(next, self.position))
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
        let start = self.position;
        if let Some((at, action)) = self.traverse.pop_front() {
            if self.traverse.is_empty() { self.facing = None; }
            self.position = at;
            self.actions.extend(action);
            let moved = sub(at, start);
            let direction = if flat_length(moved) < 1e-4 { 0. } else { moved[0].atan2(moved[2]) - self.heading };
            return ([direction.sin(), direction.cos()], RUNNING);
        }
        let mut budget = speed * dt;
        while budget > 0. && let Some(&leg) = self.path.first() {
            let next = match leg {
                Leg::Walk(next) => next,
                Leg::Climb(ledge) | Leg::Drop(ledge) => {
                    self.path.remove(0);
                    if matches!(leg, Leg::Climb(_)) { self.mantle(ledge) } else { self.drop_down(ledge) }
                    return self.walk(dt);
                }
            };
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

    /// Plans a mantle from the foot of `ledge`: closing in on the wall, then rising onto its top, with the
    /// navigation actions a client sends at its start and end.
    fn mantle(&mut self, ledge: Ledge) {
        let inward = ledge.inward();
        let away = |p: [f32; 3], distance: f32| [p[0] - inward[0] * distance, p[1], p[2] - inward[2] * distance];
        let records = if ledge.rise() <= LOW_MANTLE { LOW_MANTLE_RECORDS } else { MANTLE_RECORDS };
        let (start, top) = (self.position, ledge.top_centre());
        let wall = away(ledge.foot_centre(), -0.15);
        let approach = ((records as f32 * MANTLE_APPROACH) as usize).max(1);
        // Clients start a mantle facing the wall; the bot turns to it at once and holds it.
        self.heading = inward[0].atan2(inward[2]);
        self.turn = [0.; 2];
        self.facing = Some(self.heading);
        self.navigation_sequence += 1;
        let mantle = Mantle { foot: ledge.foot.map(|p| away(p, MANTLE_STAND)), top: ledge.foot.map(|p| {
                let p = away(p, MANTLE_STAND - record::GRIP_DISTANCE);
                [p[0], top[1], p[2]]
            }), inward, position: start, facing: inward };
        self.traverse.push_back((start, Some(Action::Navigation { sequence: self.navigation_sequence, mantle: Some(mantle) })));
        for step in 1..=records {
            let at = if step <= approach {
                let t = step as f32 / approach as f32;
                let mut at = lerp(start, wall, t);
                at[1] = start[1] + ledge.rise() * 0.15 * t;
                at
            } else {
                let t = (step - approach) as f32 / (records - approach) as f32;
                let from = [wall[0], start[1] + ledge.rise() * 0.15, wall[2]];
                lerp(from, top, t)
            };
            self.traverse.push_back((at, None));
        }
        self.navigation_sequence += 1;
        self.traverse.back_mut().expect("a mantle has records").1 = Some(Action::Navigation { sequence: self.navigation_sequence, mantle: None });
    }

    /// Plans a drop from the top of `ledge` to its foot: running off the edge and falling.
    fn drop_down(&mut self, ledge: Ledge) {
        let (start, foot) = (self.position, ledge.foot_centre());
        let seconds = (2. * (start[1] - foot[1]).max(0.) / GRAVITY).sqrt();
        let records = ((seconds * 1000. / RECORD_MS as f32).ceil() as usize).max(1);
        for step in 1..=records {
            let t = step as f32 / records as f32;
            let fall = 0.5 * GRAVITY * (seconds * t).powi(2);
            let mut at = lerp(start, foot, t);
            at[1] = (start[1] - fall).max(foot[1]);
            self.traverse.push_back((at, None));
        }
    }

    fn plan_route(&mut self, me: &Me, world: &World, roam: &mut Roam) {
        let now = me.now;
        let Some(navigation) = world.navigation else { return };
        // Mid-mantle or mid-drop the soldier is not where the route would start.
        if !self.traverse.is_empty() { return; }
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
                    // A visible target is approached from the bot's own side up to its range, a lost one searched for
                    // near where it was last seen; teammates thus close in from several directions.
                    let goal = if visible {
                        let back = sub(self.position, target.position);
                        let keep = (preferred * 0.8).min(flat_length(back));
                        let bearing = back[0].atan2(back[2]) + self.flank;
                        [target.position[0] + bearing.sin() * keep, target.position[1], target.position[2] + bearing.cos() * keep]
                    } else {
                        roam.claim_near(me.conn, target.position)
                    };
                    self.path = navigation.route_over(&roam.ledges, self.position, goal);
                } else if now >= self.strafe_until {
                    let difficulty = self.difficulty;
                    if self.random.chance(difficulty.combat_pause_likelihood) && now >= self.paused_until + 3000 {
                        self.paused_until = now + (difficulty.combat_pause * 1000.) as u64;
                    }
                    let to = sub(target.position, self.position);
                    let length = flat_length(to).max(1e-3);
                    let right = [to[2] / length, 0., -to[0] / length];
                    let crowding = world.allies.iter().copied().filter(|&ally| flat_length(sub(ally, self.position)) < ELBOW_ROOM)
                        .min_by(|&a, &b| distance(a, self.position).total_cmp(&distance(b, self.position)));
                    self.strafe = match crowding {
                        Some(ally) => if dot(sub(ally, self.position), right) > 0. { -1. } else { 1. },
                        None if self.random.chance(0.5) => 1.,
                        None => -1.,
                    };
                    self.strafe_until = now + 800 + self.random.below(1200) as u64;
                    if now < self.paused_until { self.path.clear(); return; }
                    let side = right.map(|v| v * self.strafe);
                    let goal = std::array::from_fn(|axis| self.position[axis] + side[axis] * 3.);
                    self.path = navigation.route(self.position, goal).into_iter().map(Leg::Walk).collect();
                }
            }
            None => {
                if !self.path.is_empty() || roam.points.is_empty() { return; }
                let goal = self.choose_objective(me.conn, roam).unwrap_or_else(|| self.choose_waypoint(me.conn, world, roam));
                self.path = navigation.route_over(&roam.ledges, self.position, goal);
                self.sprinting = true;
                self.routed_at = now;
            }
        }
    }

    /// A spot in the least crowded objective area, where attackers capture and defenders hold.
    fn choose_objective(&mut self, conn: usize, roam: &mut Roam) -> Option<[f32; 3]> {
        let objective = roam.objectives.iter().copied()
            .min_by(|&a, &b| (distance(a, self.position) + roam.crowd(a, conn)).total_cmp(&(distance(b, self.position) + roam.crowd(b, conn))))?;
        let angle = self.random.unit() * 2. * PI;
        let radius = self.random.unit() * OBJECTIVE_SPREAD;
        Some(roam.claim_near(conn, [objective[0] + angle.sin() * radius, objective[1], objective[2] + angle.cos() * radius]))
    }

    /// The cheapest goal, or one near a living enemy when the bot goes looking for one; both away from
    /// the other bots' goals.
    fn choose_waypoint(&mut self, conn: usize, world: &World, roam: &mut Roam) -> [f32; 3] {
        let points = &roam.points;
        let crowd: Vec<f32> = points.iter().map(|&point| roam.crowd(point, conn)).collect();
        let enemies: Vec<_> = world.enemies.iter().filter(|soldier| soldier.alive).collect();
        if !enemies.is_empty() && self.random.chance(INVESTIGATE_CHANCE) {
            let enemy = enemies[self.random.below(enemies.len())].position;
            return roam.claim_near(conn, enemy);
        }
        let index = {
            // Ties and near-ties go to a random one of the cheapest, away from where the bot stands.
            let mut order: Vec<usize> = (0..points.len()).filter(|&index| distance(points[index], self.position) > 10.).collect();
            if order.is_empty() { order = (0..points.len()).collect(); }
            let cost = |index: usize| roam.costs[index] + roam.bias[index] + crowd[index];
            order.sort_by(|&a, &b| cost(a).total_cmp(&cost(b)));
            order[self.random.below(order.len().min(4))]
        };
        roam.costs[index] += WAYPOINT_USE_COST;
        roam.claims.insert(conn, points[index]);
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
        // The gate measures from where the bot means to aim, error included: an imprecise bot fires and misses
        // rather than holding fire until its error happens to be small.
        let [heading, pitch] = angles(eye, self.aim_point(&target));
        let [heading, pitch] = [heading + target.error[0], pitch + target.error[1]];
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
/// through it before a wall, otherwise at the wall or its range. Shot collision lets rounds through soft
/// cover, which only some weapons penetrate and with less damage, so a bot's round also stops where sight does.
fn shoot(eye: [f32; 3], heading: f32, pitch: f32, target: &Target, world: &World) -> ([f32; 3], Option<SoldierHit>) {
    let direction = [heading.sin() * pitch.cos(), pitch.sin(), heading.cos() * pitch.cos()];
    let far = std::array::from_fn(|axis| eye[axis] + direction[axis] * SHOT_RANGE);
    let wall = world.collision.and_then(|collision| collision.obstacle(eye, far));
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
fn lerp(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] { std::array::from_fn(|axis| a[axis] + (b[axis] - a[axis]) * t) }
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] }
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
        Me { conn: 1, now, alive: true, active: true, incarnation: 1, spawn: Spawn { position: [0.; 3], angle: 0. }, origin: [0.; 3],
            weapon: None, attackers: Vec::new() }
    }

    #[test]
    fn a_roaming_bot_runs_to_a_waypoint_at_a_players_speed_and_faces_its_way() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[30., 0., 0.]], Ledges::default());
        let world = World { enemies: &[], allies: &[], collision: None, navigation: Some(&navigation) };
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
    fn a_bot_mantles_onto_a_platform_as_a_client_does() {
        // A floor and, 0.4 m across a wall, a platform 1.8 m higher.
        let vertices = vec![[-6., 0., -6.], [0., 0., -6.], [0., 0., 6.], [-6., 0., 6.],
            [0.4, 1.8, -6.], [6., 1.8, -6.], [6., 1.8, 6.], [0.4, 1.8, 6.]];
        let navigation = Navigation::new(vertices, vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]]).unwrap();
        let ledges = navigation.ledges(|_, _| true);
        assert!(!ledges.list.is_empty());
        let mut roam = Roam::new(vec![[3., 1.8, 0.]], ledges);
        let world = World { enemies: &[], allies: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(crate::content::get().bots.difficulties.medium, 5);
        let at = |now| Me { spawn: Spawn { position: [-3., 0., 0.], angle: PI / 2. }, origin: [-3., 0., 0.], ..me(now) };
        let mut records = Vec::new();
        for tick in 0..120u64 {
            records.extend(brain.think(&at(1000 + tick * 33), &world, &mut roam));
        }
        let mantle = |record: &Record, started: bool| record.actions.iter().any(|action|
            matches!(action, Action::Navigation { mantle, .. } if mantle.is_some() == started));
        let begin = records.iter().position(|record| mantle(record, true)).expect("it starts a mantle");
        let end = records.iter().position(|record| mantle(record, false)).expect("it ends the mantle");
        assert_eq!(end - begin, MANTLE_RECORDS, "a 1.8 m mantle takes as long as a player's");
        for pair in records[begin..=end].windows(2) {
            assert!(pair[1].offset[1] >= pair[0].offset[1] && pair[1].offset[1] - pair[0].offset[1] < 0.1);
        }
        assert!((records[end].offset[1] - 1.8).abs() < 1e-3, "it stands on the platform");
        assert!((records.last().unwrap().offset[0] - 6.).abs() < 0.5, "and walks on to its goal");
    }

    #[test]
    fn a_bot_fires_at_a_seen_enemy_while_its_aim_still_settles() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[30., 0., 0.]], Ledges::default());
        let (&item_type, combat) = crate::build::season3().combat.weapons.iter().find(|(_, weapon)| weapon.bullets_per_round == 1).unwrap();
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 20.], alive: true, in_sight: true }];
        let world = World { enemies: &enemy, allies: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(crate::content::get().bots.difficulties.medium, 9);
        let armed = |now| Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type, clip: 30, reserve: 90, capacity: 30, combat }), ..me(now) };
        let first = (0..60u64).find(|tick| brain.think(&armed(1000 + tick * 33), &world, &mut roam).iter()
            .any(|record| record.actions.iter().any(|action| matches!(action, Action::Weapon(shot) if shot.ammo.kind == record::FIRE))));
        // Reaction 0.1 s plus the aim's spring; an aim error of several degrees does not hold fire.
        assert!(first.is_some_and(|tick| tick * 33 <= 500), "first round after {first:?} ticks");
    }

    #[test]
    fn a_dead_bot_sends_its_dying_action_once() {
        let world = World { enemies: &[], allies: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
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
    use super::super::super::{collision, navigation};

    /// Arena's navigation and collision from the installed data packs.
    fn arena() -> (&'static crate::build::MatchMap, &'static Navigation, &'static Collision) {
        static LOADED: std::sync::Once = std::sync::Once::new();
        LOADED.call_once(|| {
            let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
            navigation::load(&data).unwrap();
            collision::load(&data).unwrap();
        });
        let build = crate::build::season3();
        let map = build.matchmaking.maps.iter().find(|map| map.key == "arena").unwrap();
        (map, navigation::for_map(build, map).unwrap(), collision::for_map(build, map).unwrap())
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn bots_roam_arena_from_every_spawn() {
        let (map, navigation, collision) = arena();
        let loading = map.loading.as_ref().unwrap();
        let seeds: Vec<[f32; 3]> = loading.respawns["tdm"].iter().flatten().map(|spawn| spawn.position).collect();
        let ledges = navigation.ledges(|from, to| collision.obstacle(from, to).is_none());
        let mut roam = Roam::new(navigation.spread(&seeds, ROAM_SPACING, &ledges), ledges);
        println!("{} roam goals", roam.points.len());
        let world = World { enemies: &[], allies: &[], collision: None, navigation: Some(navigation) };
        let (mut mantles, mut highest) = (0, 0f32);
        for (team, spawns) in loading.spawns["tdm"].iter().enumerate() {
            for (slot, &spawn) in spawns.iter().enumerate() {
                let mut brain = Brain::new(crate::content::get().bots.difficulties.medium, 11 + slot as u64);
                let me = |now| Me { conn: team * 100 + slot, now, alive: true, active: true, incarnation: 1, spawn, origin: spawn.position, weapon: None,
                    attackers: Vec::new() };
                let mut travelled = 0.;
                let mut last = spawn.position;
                for tick in 0..1800u64 {
                    for record in brain.think(&me(tick * 33), &world, &mut roam) {
                        let at = std::array::from_fn(|axis| spawn.position[axis] + record.offset[axis]);
                        travelled += distance(at, last);
                        assert!(flat_length(sub(at, last)) <= SPRINT_SPEED * RECORD_MS as f32 / 1000. + 0.05, "{last:?} -> {at:?}");
                        last = at;
                        mantles += record.actions.iter().filter(|action| matches!(action, Action::Navigation { mantle: Some(_), .. })).count();
                        highest = highest.max(at[1] - spawn.position[1]);
                    }
                }
                assert!(travelled > 150., "team {team} slot {slot} moved only {travelled} m in a minute");
            }
        }
        println!("{mantles} mantles, highest {highest} m above a spawn");
        assert!(mantles > 0, "bots climb onto high ground");
    }


    /// Both teams' bots for a minute at once, each seeing the other team's bots that map collision leaves in
    /// sight when `fight`; returns how far apart teammates stand on average.
    fn simulate_arena(fight: bool) -> f32 {
        let (map, navigation, collision) = arena();
        let loading = map.loading.as_ref().unwrap();
        let seeds: Vec<[f32; 3]> = loading.respawns["tdm"].iter().flatten().map(|spawn| spawn.position).collect();
        let ledges = navigation.ledges(|from, to| collision.obstacle(from, to).is_none());
        let mut roam = Roam::new(navigation.spread(&seeds, ROAM_SPACING, &ledges), ledges);
        let mut bots: Vec<_> = loading.spawns["tdm"].iter().enumerate().flat_map(|(team, spawns)| spawns.iter().enumerate()
            .map(move |(slot, &spawn)| (team, team * 100 + slot, spawn, Brain::new(crate::content::get().bots.difficulties.medium, 11 + slot as u64),
                // Spawns lie a little above the ground the bots walk on.
                navigation.snap(spawn.position).unwrap(), false)))
            .collect();
        let (mut spacing, mut samples) = (0., 0);
        for tick in 1..1800u64 {
            let soldiers: Vec<_> = bots.iter().map(|&(team, conn, _, _, at, _)| (team, Soldier { conn, entity: Some(Id { low: conn as u64, high: 1 }),
                position: at, alive: true, in_sight: true })).collect();
            for (team, conn, spawn, brain, at, traversing) in &mut bots {
                let enemies: Vec<Soldier> = soldiers.iter().filter(|(other, _)| fight && other != team)
                    .map(|&(_, soldier)| Soldier { in_sight: collision.obstacle(above(*at, EYE_HEIGHT), above(soldier.position, EYE_HEIGHT)).is_none(), ..soldier })
                    .collect();
                let allies: Vec<[f32; 3]> = soldiers.iter().filter(|(other, soldier)| other == team && soldier.conn != *conn)
                    .map(|(_, soldier)| soldier.position).collect();
                let world = World { enemies: &enemies, allies: &allies, collision: None, navigation: Some(navigation) };
                let me = Me { conn: *conn, now: tick * 33, alive: true, active: true, incarnation: 1, spawn: *spawn, origin: spawn.position,
                    weapon: None, attackers: Vec::new() };
                for record in brain.think(&me, &world, &mut roam) {
                    let next: [f32; 3] = std::array::from_fn(|axis| spawn.position[axis] + record.offset[axis]);
                    for action in &record.actions {
                        if let Action::Navigation { mantle, .. } = action { *traversing = mantle.is_some(); }
                    }
                    // Only a mantle or a drop changes height faster than a staircase; a new route may start a small step away.
                    assert!(*traversing || !brain.traverse.is_empty() || (next[1] - at[1]).abs() <= flat_length(sub(next, *at)) + 0.2,
                        "bot {conn} jumped from {at:?} to {next:?}");
                    *at = next;
                }
            }
            if tick >= 300 && tick % 30 == 0 {
                for &(team, conn, _, _, at, _) in &bots {
                    spacing += bots.iter().filter(|other| other.0 == team && other.1 != conn).map(|other| distance(other.4, at)).fold(f32::INFINITY, f32::min);
                    samples += 1;
                }
            }
        }
        spacing / samples as f32
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn roaming_bots_spread_over_arena_and_fighting_bots_stay_on_the_ground() {
        let roaming = simulate_arena(false);
        // Immortal bots fight on in the middle of the map; this run checks their movement.
        let fighting = simulate_arena(true);
        println!("teammates {roaming} m apart roaming, {fighting} m fighting");
        assert!(roaming > 14., "roaming teammates move in groups: {roaming} m apart");
    }

    /// Mantles players made in Arena: the foot and top edge centres their clients sent.
    const LOGGED_MANTLES: [([f32; 3], [f32; 3]); 6] = [
        ([-1806.31, -6.39, 765.92], [-1805.09, -4.46, 765.95]),
        ([-1803.73, -4.43, 766.63], [-1802.93, -2.34, 766.63]),
        ([-1785.22, -6.39, 766.85], [-1786.44, -4.5, 766.83]),
        ([-1793.73, -2.34, 768.85], [-1793.73, -1.08, 768.05]),
        ([-1804.09, -6.39, 760.4], [-1804.28, -5.13, 759.2]),
        ([-1770.22, -6.43, 772.71], [-1770.22, -5.13, 773.51])];

    #[test]
    #[ignore = "requires the installed data packs"]
    fn every_logged_arena_mantle_has_a_ledge_and_bots_climb_to_the_high_walkway() {
        let (map, navigation, collision) = arena();
        let ledges = navigation.ledges(|from, to| collision.obstacle(from, to).is_none());
        let off = |p: [f32; 3], [a, b]: [[f32; 3]; 2]| {
            let ab = sub(b, a);
            let t = (sub(p, a).iter().zip(ab).map(|(x, y)| x * y).sum::<f32>() / ab.iter().map(|v| v * v).sum::<f32>().max(1e-9)).clamp(0., 1.);
            distance(p, lerp(a, b, t))
        };
        // Clients stand and grip about 0.4 m beyond the navigation's edges.
        for (foot, top) in LOGGED_MANTLES {
            let nearest = ledges.list.iter().map(|ledge| off(foot, ledge.foot) + off(top, ledge.top)).fold(f32::INFINITY, f32::min);
            assert!(nearest < 1.2, "no ledge for the mantle at {foot:?}: {nearest}");
        }
        let spawn = map.loading.as_ref().unwrap().respawns["tdm"][0][0].position;
        let legs = navigation.route_over(&ledges, spawn, [-1793.64, -1.08, 767.8]);
        assert!(legs.iter().filter(|leg| matches!(leg, Leg::Climb(_))).count() >= 2);
        assert!(distance(legs.last().unwrap().end(), [-1793.64, -1.08, 767.8]) < 0.1);
    }
}
