//! A bot's decisions, after the original player bot behaviour (`bhv_bot`): roam the map's
//! waypoints, fight the enemy it sees with the difficulty profile's spring-damped aim, aim
//! error and shoot thresholds, reload and respawn.

use std::f32::consts::{PI, TAU};

use crate::build::{HipFire, WeaponCombat};
use crate::content::{BotDifficulty, Spawn, TargetPart};
use crate::wire::Id;

use super::super::collision::{Collision, Query};
use super::super::skills::Deployment;
use super::super::team::Team;
use super::super::navigation::{Ledge, Ledges, Leg, Navigation};
use super::record::{self, Action, Ammo, Contact, Mantle, Record, SoldierHit, WeaponUse};

/// Clients send an input record about every 16 ms.
const RECORD_MS: u64 = 16;
/// A tick that fell behind writes at most this many records; the rest of the gap is skipped.
const MAX_RECORDS: usize = 8;
/// The locomotion action a dying client sends.
const DYING: i32 = super::super::actions::DYING;
/// Logged client locomotion actions for jumping and sliding.
const JUMP_START: i32 = 7;
const JUMP_AIR: i32 = 8;
const LAND_START: i32 = 9;
const LAND_END: i32 = 10;
const SLIDE_START: i32 = 18;
const SLIDE_END: i32 = 20;

/// Live-measured speeds in metres per second (`pegasus/.../playermovement.juice`).
const RUN_SPEED: f32 = 4.9;
const STRAFE_SPEED: f32 = 3.9;
const SPRINT_SPEED: f32 = 7.2;
const SLIDE_SPEED: f32 = 8.2;
const SLIDE_MIN_SPEED: f32 = 5.0; // `myCrouchSlideMinVelocity`
const SLIDE_DECEL: f32 = 4.5; // `myCrouchSlideSlopeAccelerationCurve` at 0° slope
/// Max slide distance from `playermovement.juice` (`mySlideSprintForwardDistance = 3.0`), and live slide-cancel length.
const MAX_SLIDE_DISTANCE: f32 = 3.0;
const SLIDE_CANCEL_DISTANCE: f32 = 1.9;
/// Horizontal acceleration and deceleration (m/s², `myRunSpeed` in `playermovement.juice`).
const ACCEL: f32 = 30.;
const DECEL: f32 = 30.;
/// Bots run rather than sprint for moves shorter than this, and until they face within this angle of their way.
const SPRINT_MIN_DISTANCE: f32 = 4.;
const SPRINT_TURN: f32 = 0.5;
/// Slide-cancel and jump profiles (`myJumpHeight = 0.525` in `playermovement.juice`, 16 ms records).
const SLIDE_RECORDS: u8 = 26;
const JUMP_RECORDS: u8 = 28;
const JUMP_HEIGHT: f32 = 0.525;
const CORNER_ANGLE: f32 = 35. * PI / 180.;
/// Movement-state byte: standing, running, sprinting, sliding (running | crouched).
const STANDING: u8 = 0;
const RUNNING: u8 = 2;
const SPRINTING: u8 = 3;
const SLIDING: u8 = 6;
/// Stick magnitudes clients report running forward and strafing.
const STICK_FORWARD: f32 = 3157.;
const STICK_SIDE: f32 = 2556.;

/// Logged mantles take 33 input records (0.53 s), those up to 1.35 m about 22.
const MANTLE_RECORDS: usize = 33;
const LOW_MANTLE_RECORDS: usize = 22;
const LOW_MANTLE: f32 = 1.35;
/// The first part of a mantle closes in on the wall; the rest rises along it until the feet clear the top, and the
/// last records step onto it at running pace (at least this many). Rising and moving over at once would cut through
/// the wall's lip.
const MANTLE_APPROACH: f32 = 0.25;
const MANTLE_STEP_OVER: usize = 4;
/// Clients stand this far from the wall when they mantle, beyond the navigation's foot edge.
const MANTLE_STAND: f32 = 0.4;
const GRAVITY: f32 = 9.81;

const EYE_HEIGHT: f32 = 1.55;
const SOLDIER_HEIGHT: f32 = 1.8;
const SOLDIER_RADIUS: f32 = 0.35;
/// Phantom Aegis dome radius (metres) around the bearer's torso.
const AEGIS_RADIUS: f32 = 3.0;
const HEAD_HEIGHT: f32 = 1.62;
const CHEST_HEIGHT: f32 = 1.15;
/// A crouched or sliding soldier's body heights as a share of a standing one's: logged shot origins lie
/// 1.1 m above the floor crouching, 1.55 m standing.
pub const CROUCHED_SCALE: f32 = 1.1 / 1.55;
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
/// How often a bot that chose kill-chasing in an objective mode heads directly toward a living enemy.
const KILL_CHASE_CHANCE: f32 = 0.70;
/// A goal another bot heads for costs this much more, falling off to nothing this far from it, so bots spread out.
const CROWD_COST: f32 = 15.;
const CROWD_RADIUS: f32 = 25.;
/// Each bot closes in on a target from up to this far either side of the direct line, and strafes away from
/// a teammate this close.
const FLANK_ANGLE: f32 = 12. * PI / 180.;
const ELBOW_ROOM: f32 = 6.;
/// Bots spread slightly inside an objective's capture zone and hold within this radius until captured.
const OBJECTIVE_SPREAD: f32 = 1.0;
const OBJECTIVE_HOLD_RADIUS: f32 = 2.5;
const ROUTE_REFRESH_MS: u64 = 1000;
const STUCK_MS: u64 = 2500;

/// What the bot knows of its own soldier from the server.
pub struct Me<'a> {
    /// The bot's connection number.
    pub conn: usize,
    pub team: Option<Team>,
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
    pub heading: f32,
    pub alive: bool,
    /// Crouched or sliding, so its body is lower.
    pub crouched: bool,
    /// Held ballistic shield body part (Blitz Shield / Flash Shield), if raised.
    pub shield_part: Option<Id>,
    /// Active Phantom Aegis dome around this soldier.
    pub aegis: bool,
    /// Map collision and smoke leave a line of sight from the bot's eyes.
    pub in_sight: bool,
}

/// How much of a standing soldier's height a soldier's body has.
pub fn body_scale(crouched: bool) -> f32 {
    if crouched { CROUCHED_SCALE } else { 1. }
}

pub struct World<'a> {
    pub enemies: &'a [Soldier],
    /// Where the living teammates stand.
    pub allies: &'a [[f32; 3]],
    /// Active hostile blocking deployments (e.g. Mag Barrier).
    pub barriers: &'a [Deployment],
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
    /// Objective areas (a mode's capture zones) that bots without a target head for.
    objectives: Vec<Objective>,
}

/// A mode's capture area as a spot inside it, the team holding it unchallenged, and any active capture/contest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Objective {
    pub spot: [f32; 3],
    pub held_by: Option<Team>,
    pub captor: Option<Team>,
    pub contested: bool,
}

impl Roam {
    pub fn new(points: Vec<[f32; 3]>, ledges: Ledges) -> Self {
        let floor = points.iter().map(|point| point[1]).fold(f32::INFINITY, f32::min);
        let bias = points.iter().map(|point| if point[1] >= floor + HIGH_GROUND { -HIGH_GROUND_BONUS } else { 0. }).collect();
        Self { costs: vec![0.; points.len()], bias, points, at: 0, ledges, claims: Default::default(), objectives: Vec::new() }
    }

    /// Sets the areas that bots contest or defend; none sends them roaming.
    pub fn set_objectives(&mut self, objectives: Vec<Objective>) {
        self.objectives = objectives;
    }

    /// Claims the goal nearest to `point` that no other bot heads for nearby.
    fn claim_near(&mut self, conn: usize, point: [f32; 3]) -> [f32; 3] {
        let cost = |goal: [f32; 3]| distance(goal, point) + self.crowd(goal, conn);
        let goal = self.points.iter().copied().min_by(|&a, &b| cost(a).total_cmp(&cost(b))).unwrap_or(point);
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
    crouched: bool,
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
    tier: super::Difficulty,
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
    /// Smoothed horizontal movement speed (m/s) and unit direction `[dx, dz]` for natural deceleration.
    speed: f32,
    move_dir: [f32; 2],
    /// Active slide (remaining 16 ms records), distance slid so far, clamp limit, and jump-cancel flag.
    slide_left: u8,
    slide_distance: f32,
    slide_limit: f32,
    slide_cancel: bool,
    /// Active jump (`1..=JUMP_RECORDS` while airborne) and vertical height currently added above the floor.
    jump_step: u8,
    jump_offset: f32,
    land_pending: bool,
    next_slide_at: u64,
    next_jump_at: u64,
    path: Vec<Leg>,
    /// The positions of a mantle or drop in progress, one per record, with the action each record carries.
    traverse: std::collections::VecDeque<([f32; 3], Option<Action>)>,
    navigation_sequence: u32,
    /// The heading held while a mantle lasts.
    facing: Option<f32>,
    routed_at: u64,
    decided_at: u64,
    progress: ([f32; 3], u64),
    sprinting: bool,
    /// Running after the target rather than strafing in front of it.
    chasing: bool,
    /// The bot's own angle off the line to its target when it closes in.
    flank: f32,
    target: Option<Target>,
    next_round: u64,
    /// How far firing has widened the weapon's spread from its least (0) to its most (1), and the last round's clock.
    spread_blend: f32,
    last_round: u64,
    /// The last record the bot sprinted in.
    sprinted_at: u64,
    /// A reload that started: the clip and reserve before it, for the report that animates it for observers.
    reload_started: Option<(i32, i32)>,
    reload_until: Option<u64>,
    strafe: f32,
    strafe_until: u64,
    paused_until: u64,
    actions: Vec<Action>,
}

impl Brain {
    pub fn new(tier: super::Difficulty, seed: u64) -> Self {
        let mixed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(27) ^ 0x517C_C1B7_2722_0A95;
        Self { tier, difficulty: tier.values(), random: Random(mixed | 1), sequence: 1, clock: None, locomotion: 0, weapon_sequence: 0, ammo_counter: 0,
            pellet_counter: 0, contact_tail: 0, incarnation: None, dying_sent: false, position: [0.; 3], heading: 0., pitch: 0.,
            turn: [0.; 2], speed: 0., move_dir: [0.; 2], slide_left: 0, slide_distance: 0., slide_limit: 0., slide_cancel: false, jump_step: 0, jump_offset: 0., land_pending: false,
            next_slide_at: 0, next_jump_at: 0, path: Vec::new(), traverse: Default::default(), navigation_sequence: 0, facing: None, routed_at: 0, decided_at: 0,
            progress: ([0.; 3], 0), sprinting: false, chasing: false, flank: 0., target: None, next_round: 0, spread_blend: 0., last_round: 0,
            sprinted_at: 0, reload_started: None, reload_until: None, strafe: 1., strafe_until: 0, paused_until: 0, actions: Vec::new() }
    }

    fn push_locomotion(&mut self, kind: i32) {
        self.locomotion += 1;
        self.actions.push(Action::Locomotion { sequence: self.locomotion, kind });
    }

    /// A random index below `count`, for the bot's choices of kit.
    pub fn pick(&mut self, count: usize) -> usize { self.random.below(count) }

    /// The clip and reserve of a reload started since the last call.
    pub fn take_reload_started(&mut self) -> Option<(i32, i32)> { self.reload_started.take() }

    /// The records since the previous call. A dead bot sends its dying action once and then nothing.
    pub fn think(&mut self, me: &Me, world: &World, roam: &mut Roam) -> Vec<Record> {
        if self.incarnation != Some(me.incarnation) {
            self.incarnation = Some(me.incarnation);
            self.position = me.spawn.position;
            self.heading = me.spawn.angle;
            self.pitch = 0.;
            self.turn = [0.; 2];
            self.speed = 0.;
            self.move_dir = [0.; 2];
            self.slide_left = 0;
            self.slide_distance = 0.;
            self.slide_limit = 0.;
            self.slide_cancel = false;
            self.jump_step = 0;
            self.jump_offset = 0.;
            self.land_pending = false;
            self.next_slide_at = me.now + 1500;
            self.next_jump_at = me.now + 1000;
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
            let before = self.position;
            let shoot_sprint_delay = weapon.as_ref().map_or(0, |weapon| hip_fire(weapon).shoot_sprint_delay_ms);
            let (stick, state) = self.walk(dt, clock, shoot_sprint_delay, world);
            if state == SPRINTING { self.sprinted_at = clock; }
            let speed = flat_length(sub(self.position, before)) / dt;
            if let Some(weapon) = &mut weapon {
                self.handle_weapon(weapon, clock, dt, speed, world);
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
        self.decided_at = now;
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
                    target.crouched = soldier.crouched;
                    target.seen_at = now;
                }
                Some(soldier) if soldier.alive && now < target.seen_at + TARGET_MEMORY_MS => { target.shooting = false; }
                _ => self.target = None,
            }
        }
        let current_visible = self.target.is_some_and(|target| target.seen_at == now);
        if current_visible { self.sprinting = false; }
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
            self.reload_started = Some((weapon.clip, weapon.reserve));
        }
        self.plan_route(me, world, roam);
    }

    fn engage(&mut self, soldier: Soldier, now: u64) {
        self.sprinting = false;
        let difficulty = self.difficulty;
        let range = distance(self.position, soldier.position);
        let head_chance = match self.tier {
            super::Difficulty::Weak => difficulty.head_aim.min(0.04),
            super::Difficulty::Medium => difficulty.head_aim.min(0.10),
            super::Difficulty::Strong => difficulty.head_aim.min(0.18),
        };
        let head = range >= difficulty.min_range_for_headshot && self.random.chance(head_chance);
        let delay = difficulty.shoot_reaction + difficulty.shoot_hesitation * self.random.unit();
        self.flank = (self.random.unit() * 2. - 1.) * FLANK_ANGLE;
        self.target = Some(Target { conn: soldier.conn, since: now, seen_at: now, position: soldier.position,
            crouched: soldier.crouched, velocity: [0.; 3],
            error: [0.; 2], error_until: now, head, shooting: false, ready_at: now + (delay * 1000.) as u64 });
        self.path.clear();
        self.routed_at = 0;
    }

    /// Where the bot's aim should rest: the target's head or chest, led by its movement.
    fn aim_point(&self, target: &Target) -> [f32; 3] {
        let lead = self.difficulty.anticipation.max(0.);
        let height = (if target.head { HEAD_HEIGHT } else { CHEST_HEIGHT }) * body_scale(target.crouched);
        std::array::from_fn(|axis| target.position[axis] + target.velocity[axis] * lead + if axis == 1 { height } else { 0. })
    }

    /// Turns the view with the profile's spring and damper towards the target plus its aim error,
    /// or towards where the bot walks.
    fn aim(&mut self, dt: f32, now: u64) {
        let difficulty = self.difficulty;
        let desired = match self.target {
            // A mantling soldier faces the wall it climbs.
            _ if self.facing.is_some() => [self.facing.unwrap(), 0.],
            // A sprinting bot looks where it runs.
            Some(mut target) if !self.sprinting => {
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
            _ => {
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

    /// Starts a jump if grounded and not mid-traversal.
    fn start_jump(&mut self, clock: u64) {
        if self.jump_step != 0 || !self.traverse.is_empty() { return; }
        if self.slide_left > 0 {
            self.slide_left = 0;
            self.slide_distance = 0.;
            self.slide_limit = 0.;
            self.slide_cancel = false;
            self.push_locomotion(SLIDE_END);
        }
        self.jump_step = 1;
        self.land_pending = false;
        self.next_jump_at = clock + 1200 + self.random.below(1000) as u64;
        self.push_locomotion(JUMP_START);
    }

    /// Starts a slide (with optional jump-cancel at its end) if grounded and not mid-traversal.
    fn start_slide(&mut self, clock: u64, cancel: bool) {
        if self.slide_left > 0 || self.jump_step != 0 || !self.traverse.is_empty() { return; }
        self.slide_left = SLIDE_RECORDS;
        self.slide_distance = 0.;
        self.slide_limit = if cancel { SLIDE_CANCEL_DISTANCE } else { MAX_SLIDE_DISTANCE };
        self.slide_cancel = cancel;
        self.speed = self.speed.max(SLIDE_SPEED);
        self.next_slide_at = clock + if self.tier == super::Difficulty::Strong { 2200 + self.random.below(1800) as u64 } else { 5000 + self.random.below(4000) as u64 };
        self.push_locomotion(SLIDE_START);
    }

    /// Whether the next few metres of `self.path` have no mantle or drop.
    fn clear_of_ledges(&self, floor_pos: [f32; 3], distance_m: f32) -> bool {
        let mut at = floor_pos;
        let mut seen = 0.;
        for leg in &self.path {
            match *leg {
                Leg::Walk(next) => {
                    seen += distance(at, next);
                    at = next;
                    if seen >= distance_m { return true; }
                }
                Leg::Climb(_) | Leg::Drop(_) => return false,
            }
        }
        true
    }

    /// Whether the bot is about to round a sharp corner (`> CORNER_ANGLE`) on foot.
    fn approaching_corner(&self, floor_pos: [f32; 3]) -> bool {
        if let [Leg::Walk(p0), Leg::Walk(p1), ..] = self.path.as_slice() {
            let d0 = sub(*p0, floor_pos);
            let len0 = flat_length(d0);
            let d1 = sub(*p1, *p0);
            if (0.4..=1.6).contains(&len0) && flat_length(d1) > 0.8 {
                return angle_between(d0[0].atan2(d0[2]), d1[0].atan2(d1[2])).abs() >= CORNER_ANGLE;
            }
        }
        false
    }

    /// Follows the planned path with smooth acceleration/deceleration, slide-cancelling and corner jumps on
    /// harder difficulties; returns the stick (strafe, forward) and the movement state.
    fn walk(&mut self, dt: f32, clock: u64, shoot_sprint_delay: u64, world: &World) -> ([f32; 2], u8) {
        if self.land_pending {
            self.land_pending = false;
            self.push_locomotion(LAND_END);
        }
        if let Some((at, action)) = self.traverse.pop_front() {
            if self.traverse.is_empty() { self.facing = None; }
            let start = self.position;
            self.position = at;
            self.jump_step = 0;
            self.jump_offset = 0.;
            self.slide_left = 0;
            self.slide_distance = 0.;
            self.slide_limit = 0.;
            self.slide_cancel = false;
            self.speed = RUN_SPEED;
            self.actions.extend(action);
            let moved = sub(at, start);
            let direction = if flat_length(moved) < 1e-4 { 0. } else { moved[0].atan2(moved[2]) - self.heading };
            return ([direction.sin(), direction.cos()], RUNNING);
        }
        // Strip active jump offset so path following operates on the navmesh floor.
        self.position[1] -= self.jump_offset;
        let floor_start = self.position;

        let ahead: f32 = self.path.iter().scan(floor_start, |at, leg| {
            let end = leg.end();
            let length = distance(*at, end);
            *at = end;
            Some(length)
        }).sum();
        let facing_way = self.path.first().map(|leg| sub(leg.end(), floor_start))
            .is_some_and(|to| flat_length(to) < 1e-3 || angle_between(self.heading, to[0].atan2(to[2])).abs() < SPRINT_TURN);
        // Soldiers cannot fire while they sprint: a bot that sees its target, or fired just now, does not sprint.
        let fighting = self.target.is_some_and(|target| target.seen_at + 100 >= clock) || clock < self.last_round + shoot_sprint_delay;
        let sprint = self.sprinting && !fighting && ahead >= SPRINT_MIN_DISTANCE && facing_way;

        // Trigger slide-cancels and corner jumps on Medium (occasionally) and Strong (frequently, including in combat) when clear of ledges.
        if self.tier != super::Difficulty::Weak && self.slide_left == 0 && self.jump_step == 0 && !self.path.is_empty() && self.clear_of_ledges(floor_start, 4.5) {
            let corner_chance = if self.tier == super::Difficulty::Strong { 1.0 } else { 0.35 };
            let slide_chance = if self.tier == super::Difficulty::Strong { 0.09 } else { 0.025 };
            if clock >= self.next_jump_at && self.speed >= RUN_SPEED * 0.8 && self.approaching_corner(floor_start) && self.random.chance(corner_chance) {
                if sprint && self.speed >= 6.0 && clock >= self.next_slide_at && self.random.chance(0.5) {
                    self.start_slide(clock, true);
                } else {
                    self.start_jump(clock);
                }
            } else if sprint && self.speed >= 6.0 && ahead >= 5.5 && clock >= self.next_slide_at && self.random.chance(slide_chance) {
                self.start_slide(clock, true);
            } else if self.tier == super::Difficulty::Strong && fighting && ahead >= 2.2 && self.speed >= STRAFE_SPEED * 0.8
                && clock >= self.next_slide_at && self.random.chance(0.05) {
                self.start_slide(clock, true);
            }
        }

        // Advance active slide timer and clamp to `playermovement.juice` max slide distance and min velocity.
        // Always exit a slide via slide-cancel jump (`SLIDE_END` + `JUMP_START`) so remote observers never stay stuck sliding.
        let sliding = if self.slide_left > 0 {
            self.slide_left -= 1;
            let done = self.slide_left == 0 || self.slide_distance >= self.slide_limit || self.speed <= SLIDE_MIN_SPEED || self.path.is_empty();
            if done {
                self.slide_left = 0;
                self.slide_cancel = false;
                self.push_locomotion(SLIDE_END);
                self.start_jump(clock);
                false
            } else {
                true
            }
        } else {
            false
        };

        let strafe_speed = match self.tier {
            super::Difficulty::Weak => STRAFE_SPEED * 0.65,
            super::Difficulty::Medium => STRAFE_SPEED * 0.9,
            super::Difficulty::Strong => STRAFE_SPEED,
        };
        if sliding {
            self.speed = (self.speed - SLIDE_DECEL * dt).max(SLIDE_MIN_SPEED);
        } else {
            let target_speed = if self.path.is_empty() {
                0.
            } else if self.target.is_some() && !self.chasing {
                strafe_speed
            } else if sprint {
                SPRINT_SPEED
            } else if ahead < 1.2 {
                RUN_SPEED * (ahead / 1.2).max(0.2)
            } else {
                RUN_SPEED
            };
            if target_speed > self.speed {
                self.speed = (self.speed + ACCEL * dt).min(target_speed);
            } else {
                self.speed = (self.speed - DECEL * dt).max(target_speed);
            }
        }

        if self.path.is_empty() {
            // Decelerate smoothly along the previous movement direction when stopping from speed (e.g. combat pause).
            if self.speed > 0.8 && self.move_dir[0].hypot(self.move_dir[1]) > 0.5 {
                let step = self.speed * dt;
                let candidate = [self.position[0] + self.move_dir[0] * step, self.position[1], self.position[2] + self.move_dir[1] * step];
                let blocked = world.collision.is_some_and(|c| c.obstacle(above(self.position, 0.9), above(candidate, 0.9)).is_some());
                let landed = if blocked { None } else { world.navigation.map_or(Some(candidate), |nav| nav.snap(candidate).filter(|next| (next[1] - self.position[1]).abs() < 0.4)) };
                if let Some(next) = landed && flat_length(sub(next, self.position)) > 1e-4 {
                    self.position = next;
                } else {
                    self.speed = 0.;
                }
            } else {
                self.speed = 0.;
            }
        } else {
            let mut budget = self.speed * dt;
            if sliding {
                budget = budget.min((self.slide_limit - self.slide_distance).max(0.));
            }
            while budget > 0. && let Some(&leg) = self.path.first() {
                let next = match leg {
                    Leg::Walk(next) => next,
                    // A ledge reached during this record starts its mantle or drop with the next.
                    Leg::Climb(_) | Leg::Drop(_) if self.position != floor_start => break,
                    Leg::Climb(ledge) | Leg::Drop(ledge) => {
                        if self.slide_left > 0 {
                            self.slide_left = 0;
                            self.slide_cancel = false;
                            self.push_locomotion(SLIDE_END);
                        }
                        if self.jump_step > 0 {
                            self.jump_step = 0;
                            self.jump_offset = 0.;
                            self.push_locomotion(LAND_START);
                            self.land_pending = true;
                        }
                        self.path.remove(0);
                        if matches!(leg, Leg::Climb(_)) { self.mantle(ledge) } else { self.drop_down(ledge) }
                        return self.walk(dt, clock, shoot_sprint_delay, world);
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
        }

        // Advance active jump arc and re-apply vertical offset above floor.
        if self.jump_step > 0 {
            if self.jump_step == 2 {
                self.push_locomotion(JUMP_AIR);
            }
            let t = self.jump_step as f32 / JUMP_RECORDS as f32;
            if self.jump_step >= JUMP_RECORDS {
                self.jump_step = 0;
                self.jump_offset = 0.;
                self.push_locomotion(LAND_START);
                self.land_pending = true;
            } else {
                self.jump_offset = 4. * JUMP_HEIGHT * t * (1. - t);
                self.jump_step += 1;
            }
        } else {
            self.jump_offset = 0.;
        }
        self.position[1] += self.jump_offset;

        let moved = sub([self.position[0], floor_start[1], self.position[2]], floor_start);
        let moved_len = flat_length(moved);
        if sliding {
            self.slide_distance += moved_len;
        }
        if moved_len < 1e-4 {
            return ([0.; 2], STANDING);
        }
        self.move_dir = [moved[0] / moved_len, moved[2] / moved_len];
        let direction = moved[0].atan2(moved[2]) - self.heading;
        let state = if sliding { SLIDING } else if sprint && self.speed > RUN_SPEED + 0.5 { SPRINTING } else { RUNNING };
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
        let (rising, over_wall) = ([wall[0], start[1] + ledge.rise() * 0.15, wall[2]], [wall[0], top[1], wall[2]]);
        let step_over = ((flat_length(sub(top, over_wall)) / (RUN_SPEED * RECORD_MS as f32 / 1000.)).ceil() as usize)
            .clamp(MANTLE_STEP_OVER, records - approach - 1);
        let risen = records - step_over;
        for step in 1..=records {
            let at = if step <= approach {
                let t = step as f32 / approach as f32;
                let mut at = lerp(start, wall, t);
                at[1] = start[1] + ledge.rise() * 0.15 * t;
                at
            } else if step <= risen {
                lerp(rising, over_wall, (step - approach) as f32 / (risen - approach) as f32)
            } else {
                lerp(over_wall, top, (step - risen) as f32 / step_over as f32)
            };
            self.traverse.push_back((at, None));
        }
        self.navigation_sequence += 1;
        self.traverse.back_mut().expect("a mantle has records").1 = Some(Action::Navigation { sequence: self.navigation_sequence, mantle: None });
    }

    /// Plans a drop from the top of `ledge` to its foot: running off the edge at running pace, then falling beside
    /// the wall. The top edge lies inside the lip, so a soldier falling from where it stands would sink through it.
    fn drop_down(&mut self, ledge: Ledge) {
        let (start, foot) = (self.position, ledge.foot_centre());
        let edge = [foot[0], start[1], foot[2]];
        let run = ((flat_length(sub(edge, start)) / (RUN_SPEED * RECORD_MS as f32 / 1000.)).ceil() as usize).max(1);
        for step in 1..=run {
            self.traverse.push_back((lerp(start, edge, step as f32 / run as f32), None));
        }
        let seconds = (2. * (start[1] - foot[1]).max(0.) / GRAVITY).sqrt();
        let records = ((seconds * 1000. / RECORD_MS as f32).ceil() as usize).max(1);
        for step in 1..=records {
            let fall = 0.5 * GRAVITY * (seconds * step as f32 / records as f32).powi(2);
            self.traverse.push_back(([foot[0], (start[1] - fall).max(foot[1]), foot[2]], None));
        }
    }

    fn plan_route(&mut self, me: &Me, world: &World, roam: &mut Roam) {
        let now = me.now;
        let Some(navigation) = world.navigation else { return };
        // Mid-mantle or mid-drop the soldier is not where the route would start.
        if !self.traverse.is_empty() { return; }
        let floor_pos = [self.position[0], self.position[1] - self.jump_offset, self.position[2]];
        if distance(self.progress.0, floor_pos) > 1. {
            self.progress = (floor_pos, now);
        } else if !self.path.is_empty() && now >= self.progress.1 + STUCK_MS {
            // Stuck against something the navigation does not know: go elsewhere.
            self.path.clear();
            self.target = None;
            self.progress = (floor_pos, now);
        }
        match self.target {
            Some(target) => {
                let preferred = preferred_range(me.weapon.as_ref().map(|weapon| weapon.combat));
                let range = distance(floor_pos, target.position);
                if now < self.routed_at + ROUTE_REFRESH_MS && !(self.path.is_empty() && now >= self.strafe_until) { return; }
                self.routed_at = now;
                let visible = target.seen_at == now;
                self.chasing = !visible || range > preferred;
                // Sprint when closing a lost target, or when closing a far visible target between bursts.
                self.sprinting = !visible || (range > preferred + 6. && now >= self.last_round + 400);
                if self.chasing {
                    // Close the distance directly toward a spotted target without ducking behind cover.
                    let goal = if visible {
                        let back = sub(floor_pos, target.position);
                        let keep = (preferred * 0.75).min(flat_length(back));
                        let bearing = back[0].atan2(back[2]) + self.flank;
                        let flanked = [target.position[0] + bearing.sin() * keep, target.position[1], target.position[2] + bearing.cos() * keep];
                        let keeps_sight = world.collision.is_none_or(|c| c.obstacle(above(flanked, EYE_HEIGHT), above(target.position, EYE_HEIGHT)).is_none());
                        if keeps_sight { flanked } else { target.position }
                    } else {
                        roam.claim_near(me.conn, target.position)
                    };
                    self.path = navigation.route_over(&roam.ledges, floor_pos, goal);
                } else if now >= self.strafe_until {
                    let difficulty = self.difficulty;
                    let (strafe_dist, strafe_min_ms, strafe_span_ms, pause_scale) = match self.tier {
                        super::Difficulty::Weak => (1.6, 1400u64, 1000usize, 1.0),
                        super::Difficulty::Medium => (2.6, 700, 600, 1.0),
                        super::Difficulty::Strong => (3.0, 350, 400, 0.25),
                    };
                    if self.random.chance(difficulty.combat_pause_likelihood * pause_scale) && now >= self.paused_until + 3000 {
                        self.paused_until = now + (difficulty.combat_pause * 1000.) as u64;
                    }
                    let to = sub(target.position, floor_pos);
                    let length = flat_length(to).max(1e-3);
                    let right = [to[2] / length, 0., -to[0] / length];
                    let crowding = world.allies.iter().copied().filter(|&ally| flat_length(sub(ally, floor_pos)) < ELBOW_ROOM)
                        .min_by(|&a, &b| distance(a, floor_pos).total_cmp(&distance(b, floor_pos)));
                    self.strafe = match crowding {
                        Some(ally) => if dot(sub(ally, floor_pos), right) > 0. { -1. } else { 1. },
                        None if self.tier == super::Difficulty::Strong => -self.strafe,
                        None if self.random.chance(0.5) => 1.,
                        None => -1.,
                    };
                    self.strafe_until = now + strafe_min_ms + self.random.below(strafe_span_ms) as u64;
                    if now < self.paused_until { self.path.clear(); return; }
                    // Avoid strafing behind cover and oscillating in and out of sight.
                    let strafe_goal = |dir: f32, dist: f32| -> [f32; 3] {
                        std::array::from_fn(|axis| floor_pos[axis] + right[axis] * dir * dist)
                    };
                    let keeps_sight = |goal: [f32; 3]| {
                        world.collision.is_none_or(|c| c.obstacle(above(goal, EYE_HEIGHT), above(target.position, EYE_HEIGHT)).is_none())
                    };
                    let mut goal = if keeps_sight(strafe_goal(self.strafe, strafe_dist)) {
                        strafe_goal(self.strafe, strafe_dist)
                    } else if keeps_sight(strafe_goal(-self.strafe, strafe_dist)) {
                        self.strafe = -self.strafe;
                        strafe_goal(self.strafe, strafe_dist)
                    } else {
                        strafe_goal(self.strafe, strafe_dist * 0.4)
                    };
                    // If standing on an unheld objective, keep gunfight strafing inside the capture zone.
                    if let Some(spot) = self.active_objective(me, roam, floor_pos) {
                        let offset = sub(goal, spot);
                        let dist = flat_length(offset);
                        let limit = OBJECTIVE_HOLD_RADIUS * 0.8;
                        if dist > limit {
                            goal = [spot[0] + offset[0] / dist * limit, spot[1], spot[2] + offset[2] / dist * limit];
                        }
                    }
                    self.path = navigation.route(floor_pos, goal).into_iter().map(Leg::Walk).collect();
                    if self.tier == super::Difficulty::Strong && !self.path.is_empty() && self.clear_of_ledges(floor_pos, 3.0) {
                        let path_len: f32 = self.path.iter().scan(floor_pos, |at, leg| {
                            let end = leg.end();
                            let len = distance(*at, end);
                            *at = end;
                            Some(len)
                        }).sum();
                        if now >= self.next_slide_at && path_len >= 1.8 && self.random.chance(0.40) {
                            self.start_slide(now, true);
                        } else if now >= self.next_jump_at && self.random.chance(0.40) {
                            self.start_jump(now);
                        }
                    }
                }
            }
            None => {
                // Stay on an unheld objective until it is fully captured by our team.
                if self.active_objective(me, roam, floor_pos).is_some() {
                    if self.path.is_empty() { self.sprinting = false; }
                    return;
                }
                // Higher-tier bots respond when an enemy is actively capturing, clearing or contesting an objective.
                if !self.path.is_empty() && now >= self.routed_at + 1500 {
                    let respond_chance = match self.tier {
                        super::Difficulty::Weak => 0.,
                        super::Difficulty::Medium => 0.50,
                        super::Difficulty::Strong => 0.85,
                    };
                    let threatened = roam.objectives.iter().find(|obj|
                        obj.contested || obj.captor.is_some_and(|captor| Some(captor) != me.team));
                    if let Some(obj) = threatened
                        && self.path.last().is_none_or(|end| distance(end.end(), obj.spot) > OBJECTIVE_HOLD_RADIUS + 2.)
                        && respond_chance > 0. && self.random.chance(respond_chance) {
                        let goal = world.navigation.and_then(|nav| nav.snap(obj.spot)).unwrap_or(obj.spot);
                        roam.claims.insert(me.conn, obj.spot);
                        self.path = navigation.route_over(&roam.ledges, floor_pos, goal);
                        self.sprinting = true;
                        self.routed_at = now;
                        return;
                    }
                }
                if !self.path.is_empty() || roam.points.is_empty() { return; }
                let objective_chance = match self.tier {
                    super::Difficulty::Weak => 0.40,
                    super::Difficulty::Medium => 0.65,
                    super::Difficulty::Strong => 0.85,
                };
                let goal = if !roam.objectives.is_empty() && self.random.chance(objective_chance) {
                    self.choose_objective(me, world, roam)
                } else {
                    None
                }.unwrap_or_else(|| {
                    let chase = if roam.objectives.is_empty() { INVESTIGATE_CHANCE } else { KILL_CHASE_CHANCE };
                    self.choose_waypoint(me.conn, world, roam, chase)
                });
                self.path = navigation.route_over(&roam.ledges, floor_pos, goal);
                self.sprinting = true;
                self.routed_at = now;
            }
        }
    }

    /// An unheld or contested objective the bot is already standing inside, so it holds until fully captured.
    fn active_objective(&self, me: &Me, roam: &Roam, floor_pos: [f32; 3]) -> Option<[f32; 3]> {
        roam.objectives.iter()
            .filter(|objective| objective.held_by.is_none() || objective.held_by != me.team)
            .map(|objective| objective.spot)
            .find(|&spot| flat_length(sub(floor_pos, spot)) <= OBJECTIVE_HOLD_RADIUS && (floor_pos[1] - spot[1]).abs() <= 2.0)
    }

    /// A spot inside the nearest, least crowded objective area that the bot's team does not hold unchallenged: where it
    /// captures, clears or defends. Actively contested or enemy-captured points take priority.
    fn choose_objective(&mut self, me: &Me, world: &World, roam: &mut Roam) -> Option<[f32; 3]> {
        let conn = me.conn;
        let cost = |obj: &Objective| {
            let threat_bonus = if obj.contested || obj.captor.is_some_and(|c| Some(c) != me.team) { -25. } else { 0. };
            distance(obj.spot, self.position) + roam.crowd(obj.spot, conn) + threat_bonus
        };
        let objective = roam.objectives.iter().filter(|objective| objective.held_by.is_none() || objective.held_by != me.team)
            .min_by(|a, b| cost(a).total_cmp(&cost(b)))?.spot;
        let angle = self.random.unit() * 2. * PI;
        let radius = self.random.unit() * OBJECTIVE_SPREAD;
        let candidate = [objective[0] + angle.sin() * radius, objective[1], objective[2] + angle.cos() * radius];
        let goal = world.navigation.and_then(|nav| nav.snap(candidate)).unwrap_or(objective);
        roam.claims.insert(conn, objective);
        Some(goal)
    }

    /// The cheapest goal, or one near a living enemy when the bot goes looking for one; both away from
    /// the other bots' goals.
    fn choose_waypoint(&mut self, conn: usize, world: &World, roam: &mut Roam, investigate_chance: f32) -> [f32; 3] {
        let points = &roam.points;
        let crowd: Vec<f32> = points.iter().map(|&point| roam.crowd(point, conn)).collect();
        let enemies: Vec<_> = world.enemies.iter().filter(|soldier| soldier.alive).collect();
        if !enemies.is_empty() && self.random.chance(investigate_chance) {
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

    /// Fires when the aim rests close enough on a visible target and reloads an empty clip. Rounds leave the
    /// muzzle inside the weapon's hip-fire spread at the bot's speed (`speed` metres per second).
    fn handle_weapon(&mut self, weapon: &mut Held, clock: u64, dt: f32, speed: f32, world: &World) {
        let spread = hip_fire(weapon);
        let firing = clock < self.last_round + spread.increase_ms;
        let blend_ms = (if firing { spread.grow_ms } else { spread.recover_ms }) as f32;
        let step = dt * 1000. / blend_ms;
        self.spread_blend = (self.spread_blend + if firing { step } else { -step }).clamp(0., 1.);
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
        let eye = above(self.position, EYE_HEIGHT);
        let aim_at = self.aim_point(&target);
        // Require live visibility from this tick and clear sight from the bot's current sub-step eye position.
        let visible = target.seen_at == self.decided_at
            && world.collision.is_none_or(|c| !c.blocked(eye, aim_at, Query::Sight) && !c.blocked(eye, aim_at, Query::Shot));
        // The gate measures from where the bot means to aim, error included: an imprecise bot fires and misses
        // rather than holding fire until its error happens to be small.
        let [heading, pitch] = angles(eye, aim_at);
        let [heading, pitch] = [heading + target.error[0], pitch + target.error[1]];
        let off = [angle_between(self.heading, heading).abs().to_degrees(), (pitch - self.pitch).abs().to_degrees()];
        let difficulty = self.difficulty;
        if !visible || off[0] > difficulty.angles_to_stop_shoot[0] || off[1] > difficulty.angles_to_stop_shoot[1] {
            target.shooting = false;
        } else if clock >= target.ready_at && off[0] <= difficulty.angles_to_shoot[0] && off[1] <= difficulty.angles_to_shoot[1] {
            target.shooting = true;
        }
        self.target = Some(target);
        if !target.shooting || clock < self.next_round || clock < self.sprinted_at + spread.sprint_shoot_delay_ms { return; }
        if weapon.clip <= 0 {
            if weapon.reserve > 0 {
                self.reload_until = Some(clock + RELOAD_MS);
                self.reload_started = Some((weapon.clip, weapon.reserve));
            }
            return;
        }
        let rpm = weapon.combat.rpm.max(weapon.combat.burst_rpm).max(1.);
        self.next_round = clock + (60_000. / rpm).ceil() as u64;
        self.last_round = clock;
        // Bots ADS when grounded and engaging beyond close hipfire range (except shotguns), so their
        // difficulty aim profile governs accuracy instead of massive hipfire cones. Strong bots also
        // stay ADS through jump-shots (with a modest air spread penalty).
        let range = distance(eye, target.position);
        let air_ads = self.tier == super::Difficulty::Strong && self.jump_step > 0 && self.slide_left == 0;
        let ads = (self.jump_step == 0 || air_ads) && self.slide_left == 0 && weapon.combat.bullets_per_round == 1 && range > 6.5;
        let cone = if ads {
            let (base, grow) = match self.tier {
                super::Difficulty::Weak => (1.2, 1.0),
                super::Difficulty::Medium => (0.7, 0.7),
                super::Difficulty::Strong => (0.35 + if air_ads { 0.45 } else { 0. }, 0.45),
            };
            (base + grow * self.spread_blend).to_radians()
        } else {
            spread_angle(&spread, self.spread_blend, speed)
        };
        let pellets = (0..weapon.combat.bullets_per_round.max(1)).map(|_| {
            // Each pellet leaves at a random direction inside the cone, towards its centre unless the spread is uniform.
            let along = (if spread.uniform { self.random.unit().sqrt() } else { self.random.unit() }) * cone;
            let around = self.random.unit() * TAU;
            let heading = self.heading + along * around.cos();
            let pitch = self.pitch + along * around.sin();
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

/// Distance along unit ray `(origin, direction)` to the surface of a sphere `(center, radius)` when `origin` is outside it.
fn sphere_hit(origin: [f32; 3], direction: [f32; 3], center: [f32; 3], radius: f32) -> Option<f32> {
    let oc = sub(origin, center);
    let c = dot(oc, oc) - radius * radius;
    if c <= 0. { return None; } // Inside the dome: shots are not blocked by its outer wall.
    let b = dot(oc, direction);
    let disc = b * b - c;
    if disc < 0. { return None; }
    let t = -b - disc.sqrt();
    (t > 0.).then_some(t)
}

/// Where a round leaving `eye` along heading and pitch ends: on a wall, hostile Mag Barrier, Phantom Aegis
/// dome, held shield or the target's body.
fn shoot(eye: [f32; 3], heading: f32, pitch: f32, target: &Target, world: &World) -> ([f32; 3], Option<SoldierHit>) {
    let direction = [heading.sin() * pitch.cos(), pitch.sin(), heading.cos() * pitch.cos()];
    let far = std::array::from_fn(|axis| eye[axis] + direction[axis] * SHOT_RANGE);
    let wall = world.collision.and_then(|collision| collision.obstacle(eye, far));
    let mut stop_distance = wall.map_or(SHOT_RANGE, |at| distance(eye, at));
    let mut stop_point = wall.unwrap_or(far);
    // Hostile Mag Barriers stop rounds before any soldier behind them.
    for barrier in world.barriers {
        if let Some((_, dist)) = barrier.hit_segment(eye, far) && dist < stop_distance {
            stop_distance = dist;
            stop_point = std::array::from_fn(|axis| eye[axis] + direction[axis] * dist);
        }
    }
    // Active hostile Phantom Aegis domes stop rounds fired from outside the dome.
    for enemy in world.enemies.iter().filter(|e| e.alive && e.aegis) {
        let center = above(enemy.position, 1.0);
        if let Some(dist) = sphere_hit(eye, direction, center, AEGIS_RADIUS) && dist < stop_distance {
            stop_distance = dist;
            stop_point = std::array::from_fn(|axis| eye[axis] + direction[axis] * dist);
        }
    }
    let soldier = world.enemies.iter().find(|soldier| soldier.conn == target.conn && soldier.alive);
    if let Some(soldier) = soldier && let Some(entity) = soldier.entity
        && let Some(along) = cylinder_hit(eye, direction, soldier.position, SOLDIER_HEIGHT * body_scale(soldier.crouched))
        && along < stop_distance {
        let impact = std::array::from_fn(|axis| eye[axis] + direction[axis] * along);
        // Double-check both Sight and Shot collision to the exact impact point so rounds never clip through thin cover.
        if world.collision.is_some_and(|c| c.blocked(eye, impact, Query::Sight) || c.blocked(eye, impact, Query::Shot)) {
            return (stop_point, None);
        }
        let local: [f32; 3] = sub(impact, soldier.position);
        // A raised Blitz Shield or Flash Shield absorbs frontal hits.
        let part = if let Some(shield) = soldier.shield_part {
            let to_shooter = sub(eye, soldier.position);
            let len = flat_length(to_shooter).max(1e-4);
            let facing_dot = (soldier.heading.sin() * to_shooter[0] + soldier.heading.cos() * to_shooter[2]) / len;
            if facing_dot > 0.15 { shield } else { super::super::damage_feedback::body_part(part_at(local[1] / body_scale(soldier.crouched))) }
        } else {
            super::super::damage_feedback::body_part(part_at(local[1] / body_scale(soldier.crouched)))
        };
        return (impact, Some(SoldierHit { entity, part, local }));
    }
    (stop_point, None)
}

/// The distance along a unit ray at which it enters a soldier's cylinder of this height.
fn cylinder_hit(from: [f32; 3], direction: [f32; 3], feet: [f32; 3], body: f32) -> Option<f32> {
    let (dx, dz) = (from[0] - feet[0], from[2] - feet[2]);
    let a = direction[0] * direction[0] + direction[2] * direction[2];
    let b = 2. * (dx * direction[0] + dz * direction[2]);
    let c = dx * dx + dz * dz - SOLDIER_RADIUS * SOLDIER_RADIUS;
    let height = |t: f32| from[1] + direction[1] * t - feet[1];
    let inside = |t: f32| (0. ..=body).contains(&height(t));
    if a < 1e-6 { return None; }
    let root = b * b - 4. * a * c;
    if root < 0. { return None; }
    let (near, far) = ((-b - root.sqrt()) / (2. * a), (-b + root.sqrt()) / (2. * a));
    if near > 0. && inside(near) { return Some(near); }
    // A steep ray enters through the top of the head.
    if direction[1].abs() > 1e-6 {
        let top = (feet[1] + body - from[1]) / direction[1];
        if top > 0. && top >= near && top <= far { return Some(top); }
    }
    None
}

/// The body part a hit at this height above a standing soldier's feet strikes.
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

/// The spread cone's half angle in radians: the hip-fire spread widened by `blend` of sustained fire, plus the movement
/// spread of `speed` metres per second (the client's weapon spread, `sub_7FF72D897970`).
fn spread_angle(spread: &HipFire, blend: f32, speed: f32) -> f32 {
    let moving = ((speed - spread.movement_threshold) / spread.movement_speed_cap).clamp(0., 1.) * spread.movement;
    (spread.min + (spread.max - spread.min) * blend + moving).to_radians()
}

fn hip_fire(weapon: &Held) -> HipFire {
    weapon.combat.hip_fire.expect("player bot builds carry weapon hip fire")
}

/// The range a bot keeps from its target with this weapon.
fn preferred_range(weapon: Option<&WeaponCombat>) -> f32 {
    match weapon {
        Some(weapon) if weapon.bullets_per_round > 1 => 7.,
        Some(weapon) if weapon.rpm < 120. => 35.,
        _ => 13.,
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
        Me { conn: 1, team: None, now, alive: true, active: true, incarnation: 1, spawn: Spawn { position: [0.; 3], angle: 0. }, origin: [0.; 3],
            weapon: None, attackers: Vec::new() }
    }

    #[test]
    fn a_roaming_bot_runs_to_a_waypoint_at_a_players_speed_and_faces_its_way() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[30., 0., 0.]], Ledges::default());
        let world = World { enemies: &[], allies: &[], barriers: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 7);
        let mut previous: Option<Record> = None;
        for tick in 0..200u64 {
            for record in brain.think(&me(1000 + tick * 33), &world, &mut roam) {
                if let Some(previous) = &previous {
                    let seconds = (record.clock - previous.clock) as f32 / 1000.;
                    let step = sub(record.offset, previous.offset);
                    assert!(flat_length(step) <= SLIDE_SPEED * seconds + 1e-3, "{step:?} in {seconds} s");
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
        let world = World { enemies: &[], allies: &[], barriers: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 5);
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
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 20.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true }];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 9);
        let armed = |now| Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type, clip: 30, reserve: 90, capacity: 30, combat }), ..me(now) };
        let first = (0..60u64).find(|tick| brain.think(&armed(1000 + tick * 33), &world, &mut roam).iter()
            .any(|record| record.actions.iter().any(|action| matches!(action, Action::Weapon(shot) if shot.ammo.kind == record::FIRE))));
        // Reaction 0.1 s plus the aim's spring; an aim error of several degrees does not hold fire.
        assert!(first.is_some_and(|tick| tick * 33 <= 500), "first round after {first:?} ticks");
    }

    /// `player_weapon_bc_assaultrifle_m4a1_02`.
    const M4A1: Id = Id { low: 0x6ACD23B05EDFC6A5, high: 0x00033109DC46488C };

    #[test]
    fn hip_fire_spread_widens_with_sustained_fire_and_movement() {
        let m4a1 = crate::build::season3().combat.weapons[&M4A1].hip_fire.unwrap();
        assert!((spread_angle(&m4a1, 0., 0.).to_degrees() - 4.1).abs() < 1e-3, "settled");
        assert!((spread_angle(&m4a1, 1., 0.).to_degrees() - 6.8).abs() < 1e-3, "after sustained fire");
        assert!((spread_angle(&m4a1, 0., RUN_SPEED).to_degrees() - (4.1 + (RUN_SPEED - 0.85) / 10. * 8.)).abs() < 1e-3, "running");
    }

    #[test]
    fn a_settled_bot_at_twenty_metres_misses_some_rounds() {
        let (item_type, combat) = (M4A1, &crate::build::season3().combat.weapons[&M4A1]);
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 20.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true }];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], collision: None, navigation: None };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 9);
        let armed = |now| Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type, clip: 1000, reserve: 0, capacity: 1000, combat }), ..me(now) };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let (mut hits, mut rounds) = (0, 0);
        for tick in 0..600u64 {
            for record in brain.think(&armed(1000 + tick * 33), &world, &mut roam) {
                for action in &record.actions {
                    let Action::Weapon(shot) = action else { continue };
                    rounds += shot.pellets.len();
                    hits += shot.pellets.iter().filter(|pellet| pellet.hit.is_some()).count();
                }
            }
        }
        let share = hits as f32 / rounds as f32;
        assert!(rounds > 100 && (0.5..1.0).contains(&share), "{hits} of {rounds} rounds hit");
    }

    #[test]
    fn a_dead_bot_sends_its_dying_action_once() {
        let world = World { enemies: &[], allies: &[], barriers: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let mut brain = Brain::new(super::super::Difficulty::Weak, 3);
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
        let along = cylinder_hit([0., 1.55, -10.], [0., 0., 1.], [0., 0., 0.], SOLDIER_HEIGHT).unwrap();
        assert!((along - (10. - SOLDIER_RADIUS)).abs() < 1e-4);
        assert!(cylinder_hit([1., 1.55, -10.], [0., 0., 1.], [0., 0., 0.], SOLDIER_HEIGHT).is_none());
        assert!(cylinder_hit([0., 2.5, -10.], [0., 0., 1.], [0., 0., 0.], SOLDIER_HEIGHT).is_none());
        assert_eq!(part_at(1.6), TargetPart::Head);
        assert_eq!(part_at(1.2), TargetPart::UpperBody);
    }

    #[test]
    fn a_crouched_soldier_behind_cover_is_aimed_at_low_and_not_hit_over_it() {
        // A car roof 1.4 m high between the bot and a soldier crouching behind it.
        const SOLID: super::super::super::collision::Blocks = super::super::super::collision::Blocks { sight: true, shots: true };
        let roof = [([[5., 0., -3.], [5., 1.4, -3.], [5., 0., 3.]], SOLID), ([[5., 1.4, -3.], [5., 1.4, 3.], [5., 0., 3.]], SOLID)];
        let collision = Collision::new(roof);
        let crouched = Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [6., 0., 0.], heading: 0., alive: true, crouched: true, shield_part: None, aegis: false, in_sight: true };
        let world = World { enemies: &[crouched], allies: &[], barriers: &[], collision: Some(&collision), navigation: None };
        let eye = [0., EYE_HEIGHT, 0.];
        let target = Target { conn: 2, since: 0, seen_at: 0, position: crouched.position, crouched: true, velocity: [0.; 3], error: [0.; 2],
            error_until: 0, head: true, shooting: true, ready_at: 0 };
        let brain = Brain::new(super::super::Difficulty::Medium, 1);
        assert!(brain.aim_point(&target)[1] < 1.4, "the crouched head lies below the roof");
        // A round at the standing head height passes over the roof and the crouched soldier.
        let [heading, pitch] = angles(eye, [6., 1.62, 0.]);
        assert!(shoot(eye, heading, pitch, &target, &world).1.is_none());
        let [heading, pitch] = angles(eye, brain.aim_point(&target));
        assert!(shoot(eye, heading, pitch, &target, &world).1.is_none(), "the roof stops the round");
        let standing = Soldier { crouched: false, ..crouched };
        let world = World { enemies: &[standing], ..world };
        let [heading, pitch] = angles(eye, [6., 1.62, 0.]);
        assert_eq!(shoot(eye, heading, pitch, &Target { crouched: false, ..target }, &world).1.map(|hit| hit.part),
            Some(super::super::super::damage_feedback::body_part(TargetPart::Head)), "a standing head shows over the roof");
    }

    #[test]
    fn a_sprinting_bot_decelerates_smoothly_when_stopping() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 40.]], Ledges::default());
        let world = World { enemies: &[], allies: &[], barriers: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Weak, 7);
        // Sprint up to full speed.
        for tick in 0..40u64 {
            brain.think(&me(1000 + tick * 33), &world, &mut roam);
        }
        assert!(brain.speed > 6.5, "reached sprint speed: {}", brain.speed);
        // Clear the path and roam goals (simulating an abrupt combat pause) and verify it coasts down over several records.
        brain.path.clear();
        let mut empty = Roam::new(Vec::new(), Ledges::default());
        let mut speeds = Vec::new();
        for tick in 40..55u64 {
            let before = brain.position;
            let recs = brain.think(&me(1000 + tick * 33), &world, &mut empty);
            if !recs.is_empty() {
                speeds.push(flat_length(sub(brain.position, before)) / (recs.len() as f32 * RECORD_MS as f32 / 1000.));
            }
        }
        assert!(speeds[0] > 4.0 && *speeds.last().unwrap() < 1.0, "expected smooth deceleration, got {speeds:?}");
    }

    #[test]
    fn a_bot_closes_distance_to_a_spotted_enemy_without_ducking_behind_cover() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 30.]], Ledges::default());
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 35.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true }];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 13);
        let initial_dist = distance([0., 0., 0.], enemy[0].position);
        for tick in 0..150u64 {
            brain.think(&me(1000 + tick * 33), &world, &mut roam);
        }
        let final_dist = distance(brain.position, enemy[0].position);
        assert!(final_dist < initial_dist - 15., "bot should close distance: {initial_dist} -> {final_dist}");
    }

    #[test]
    fn a_strong_bot_slide_cancels_while_sprinting() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 45.], [0., 0., -45.]], Ledges::default());
        let world = World { enemies: &[], allies: &[], barriers: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 42);
        let (mut slides, mut jumps, mut max_y, mut slide_start, mut max_slide_dist) = (0, 0, 0f32, None::<[f32; 3]>, 0f32);
        for tick in 0..400u64 {
            for record in brain.think(&me(1000 + tick * 33), &world, &mut roam) {
                max_y = max_y.max(record.offset[1]);
                for action in &record.actions {
                    if let Action::Locomotion { kind: SLIDE_START, .. } = action {
                        slides += 1;
                        slide_start = Some(record.offset);
                    }
                    if let Action::Locomotion { kind: SLIDE_END, .. } = action && let Some(start) = slide_start.take() {
                        max_slide_dist = max_slide_dist.max(flat_length(sub(record.offset, start)));
                    }
                    if let Action::Locomotion { kind: JUMP_START, .. } = action { jumps += 1; }
                }
            }
        }
        assert!(slides > 0 && jumps > 0 && max_y > 0.4, "strong bot should slide-cancel: slides={slides} jumps={jumps} max_y={max_y}");
        assert!(max_slide_dist <= MAX_SLIDE_DISTANCE + 0.15, "slide exceeded game-data max ({MAX_SLIDE_DISTANCE} m): {max_slide_dist}");
    }

    #[test]
    fn a_strong_bot_slide_cancels_and_jumps_while_shooting() {
        let build = crate::build::season3();
        let (&item_type, combat) = build.combat.weapons.iter().find(|(_, w)| w.bullets_per_round == 1 && w.rpm > 400.).unwrap();
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 25.], [0., 0., -25.]], Ledges::default());
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 11.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true }];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 77);
        let (mut slides, mut jumps, mut shots) = (0, 0, 0);
        for tick in 0..300u64 {
            let mut actor = me(1000 + tick * 33);
            actor.weapon = Some(Held { item: Id { low: 1, high: 1 }, item_type, clip: 30, reserve: 120, capacity: 30, combat });
            for record in brain.think(&actor, &world, &mut roam) {
                for action in &record.actions {
                    match action {
                        Action::Locomotion { kind: SLIDE_START, .. } => slides += 1,
                        Action::Locomotion { kind: JUMP_START, .. } => jumps += 1,
                        Action::Weapon(use_) if !use_.pellets.is_empty() => shots += 1,
                        _ => {}
                    }
                }
            }
        }
        assert!(slides > 0 && jumps > 0 && shots > 0, "strong bot should slide-cancel and jump while shooting: slides={slides} jumps={jumps} shots={shots}");
    }

    #[test]
    fn a_bot_stays_on_an_unheld_objective_until_captured() {
        let navigation = floor();
        let obj_spot = [10., 0., 0.];
        let mut roam = Roam::new(vec![[-30., 0., 0.], [30., 0., 0.], [0., 0., 30.]], Ledges::default());
        roam.set_objectives(vec![Objective { spot: obj_spot, held_by: None, captor: None, contested: false }]);
        let world = World { enemies: &[], allies: &[], barriers: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 19);
        let alpha = |now| Me { team: Some(Team::Alpha), spawn: Spawn { position: [9.5, 0., 0.], angle: 0. }, origin: [0.; 3], ..me(now) };
        // Standing on the unheld objective for 10 seconds: must stay inside the capture zone.
        for tick in 0..300u64 {
            brain.think(&alpha(1000 + tick * 33), &world, &mut roam);
            assert!(flat_length(sub(brain.position, obj_spot)) <= OBJECTIVE_HOLD_RADIUS,
                "bot stepped off unheld objective to {:?}", brain.position);
        }
        // Once captured by Alpha, the bot leaves to roam.
        roam.set_objectives(vec![Objective { spot: obj_spot, held_by: Some(Team::Alpha), captor: None, contested: false }]);
        for tick in 300..420u64 {
            brain.think(&alpha(1000 + tick * 33), &world, &mut roam);
        }
        assert!(flat_length(sub(brain.position, obj_spot)) > OBJECTIVE_HOLD_RADIUS, "bot should leave once captured");
    }

    #[test]
    fn harder_bots_prioritize_objectives_more_often_than_weak_bots() {
        let navigation = floor();
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [-40., 0., -40.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: false }];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], collision: None, navigation: Some(&navigation) };
        let obj_spot = [40., 0., 40.];
        let count_obj = |tier| {
            let mut hits = 0usize;
            for seed in 1..=100u64 {
                let mut roam = Roam::new(vec![obj_spot, [-40., 0., -40.], [-40., 0., 40.], [40., 0., -40.]], Ledges::default());
                roam.set_objectives(vec![Objective { spot: obj_spot, held_by: None, captor: None, contested: false }]);
                let mut brain = Brain::new(tier, seed * 97);
                brain.think(&me(1000), &world, &mut roam);
                if let Some(goal) = brain.path.last().map(Leg::end) && distance(goal, obj_spot) < 10. {
                    hits += 1;
                }
            }
            hits
        };
        let weak = count_obj(super::super::Difficulty::Weak);
        let strong = count_obj(super::super::Difficulty::Strong);
        assert!(weak > 15 && weak < 70 && strong > weak + 15, "weak={weak}% strong={strong}%");
    }

    #[test]
    fn bot_shots_are_blocked_by_aegis_dome_and_absorbed_by_held_shields() {
        let shield_id = Id { low: 0x1234, high: 0x5678 };
        let eye = [0., EYE_HEIGHT, 0.];
        let target = Target { conn: 2, since: 0, seen_at: 0, position: [0., 0., 10.], crouched: false, velocity: [0.; 3],
            error: [0.; 2], error_until: 0, head: false, shooting: true, ready_at: 0 };
        let [heading, pitch] = angles(eye, [0., CHEST_HEIGHT, 10.]);
        // Aegis dome blocks shots fired from outside the 3 m radius.
        let aegis_enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 10.], heading: PI,
            alive: true, crouched: false, shield_part: None, aegis: true, in_sight: true }];
        let world = World { enemies: &aegis_enemy, allies: &[], barriers: &[], collision: None, navigation: None };
        let (end, hit) = shoot(eye, heading, pitch, &target, &world);
        assert!(hit.is_none(), "Aegis dome should block shots from outside");
        assert!(end[2] < 8.0, "shot should stop on dome surface, got {end:?}");
        // Held shield facing the shooter (heading = PI faces -Z toward [0,0,0]) absorbs frontal hits.
        let shielded = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 10.], heading: PI,
            alive: true, crouched: false, shield_part: Some(shield_id), aegis: false, in_sight: true }];
        let world = World { enemies: &shielded, allies: &[], barriers: &[], collision: None, navigation: None };
        let (_, hit) = shoot(eye, heading, pitch, &target, &world);
        assert_eq!(hit.unwrap().part, shield_id, "frontal hit should strike the held shield");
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
        let world = World { enemies: &[], allies: &[], barriers: &[], collision: None, navigation: Some(navigation) };
        let (mut mantles, mut highest) = (0, 0f32);
        for (team, spawns) in loading.spawns["tdm"].iter().enumerate() {
            for (slot, &spawn) in spawns.iter().enumerate() {
                let mut brain = Brain::new(super::super::Difficulty::Medium, 11 + slot as u64);
                let me = |now| Me { conn: team * 100 + slot, team: None, now, alive: true, active: true, incarnation: 1, spawn, origin: spawn.position, weapon: None,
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
            .map(move |(slot, &spawn)| (team, team * 100 + slot, spawn, Brain::new(super::super::Difficulty::Medium, 11 + slot as u64),
                // Spawns lie a little above the ground the bots walk on.
                navigation.snap(spawn.position).unwrap(), false)))
            .collect();
        let (mut spacing, mut samples) = (0., 0);
        for tick in 1..1800u64 {
            let soldiers: Vec<_> = bots.iter().map(|&(team, conn, _, _, at, _)| (team, Soldier { conn, entity: Some(Id { low: conn as u64, high: 1 }),
                position: at, heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true })).collect();
            for (team, conn, spawn, brain, at, traversing) in &mut bots {
                let enemies: Vec<Soldier> = soldiers.iter().filter(|(other, _)| fight && other != team)
                    .map(|&(_, soldier)| Soldier { in_sight: collision.obstacle(above(*at, EYE_HEIGHT), above(soldier.position, EYE_HEIGHT)).is_none(), ..soldier })
                    .collect();
                let allies: Vec<[f32; 3]> = soldiers.iter().filter(|(other, soldier)| other == team && soldier.conn != *conn)
                    .map(|(_, soldier)| soldier.position).collect();
                let world = World { enemies: &enemies, allies: &allies, barriers: &[], collision: None, navigation: Some(navigation) };
                let me = Me { conn: *conn, team: None, now: tick * 33, alive: true, active: true, incarnation: 1, spawn: *spawn, origin: spawn.position,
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

    /// Maps with many ledges, where routes often end on a portal or a ledge edge.
    #[test]
    #[ignore = "requires the installed data packs"]
    fn bots_mantle_and_drop_only_at_their_ledges() {
        arena();
        let build = crate::build::season3();
        for key in ["arena", "el-barrio", "mayday", "brooklyn", "echelon-hq", "killstar-temple"] {
            let map = build.matchmaking.maps.iter().find(|map| map.key == key).unwrap();
            let (navigation, collision) = (navigation::for_map(build, map).unwrap(), collision::for_map(build, map).unwrap());
            let spawns = &map.loading.as_ref().unwrap().spawns["tdm"];
            let seeds: Vec<[f32; 3]> = spawns.iter().flatten().map(|spawn| spawn.position).collect();
            let ledges = navigation.ledges(|from, to| collision.obstacle(from, to).is_none());
            let mut roam = Roam::new(navigation.spread(&seeds, ROAM_SPACING, &ledges), ledges);
            let world = World { enemies: &[], allies: &[], barriers: &[], collision: None, navigation: Some(navigation) };
            let mut mantles = 0;
            for (team, spawns) in spawns.iter().enumerate() {
                for (slot, &spawn) in spawns.iter().enumerate() {
                    let mut brain = Brain::new(super::super::Difficulty::Medium, 11 + slot as u64);
                    let me = |now| Me { conn: team * 100 + slot, team: None, now, alive: true, active: true, incarnation: 1, spawn, origin: spawn.position,
                        weapon: None, attackers: Vec::new() };
                    let mut last = spawn.position;
                    for tick in 0..1800u64 {
                        for record in brain.think(&me(tick * 33), &world, &mut roam) {
                            let at = std::array::from_fn(|axis| spawn.position[axis] + record.offset[axis]);
                            // Sprinting and a mantle's rise move well under these per record; a 4 m fall and a curb come closest.
                            assert!(flat_length(sub(at, last)) < 0.2 && (at[1] - last[1]).abs() < 0.5, "{key}: bot jumped from {last:?} to {at:?}");
                            for action in &record.actions {
                                if let Action::Navigation { mantle: Some(mantle), .. } = action {
                                    mantles += 1;
                                    let foot = lerp(mantle.foot[0], mantle.foot[1], 0.5);
                                    assert!(distance(mantle.position, foot) < 1., "{key}: mantle from {:?}, {foot:?} at its foot", mantle.position);
                                }
                            }
                            last = at;
                        }
                    }
                }
            }
            assert!(mantles > 0, "{key}: bots climb");
        }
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
