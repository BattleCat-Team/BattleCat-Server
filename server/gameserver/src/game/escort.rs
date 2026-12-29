//! Escort (`scr_pvp_esc`): the attackers push the payload NPC along the map's path. Defenders at the payload stop it;
//! left alone long enough it rolls back, but never behind a checkpoint it reached. Checkpoints hold the payload,
//! add round time and move both teams' spawns forward; the path's end delivers it.
//!
//! The client moves the payload along the map's native spline. The HUD reads separate progress updates,
//! the attackers at the payload from the tracked entity, and the checkpoints from their volume data.

use std::time::{Duration, Instant};

use crate::build::{Build, Escort as Data, EscortRules};
use crate::content::Spawn;
use crate::wire::{Id, IdTable, Writer};
use super::{npc::Npc, score_feedback::Kind, team::Team, world::LOCAL_PLAYER};

/// The payload agent, session-scoped below the dynamic NPC handles.
pub const PAYLOAD: Id = Id { low: 0x7F00_0000, ..LOCAL_PLAYER };
/// The HUD scales the attackers' score by this: a team score is its current payload progress in thousandths, as
/// `scr_pvp_esc`'s "Update Attacker Score" sets it every half second, so it falls while the payload rolls back.
const SCORE_SCALE: f32 = 1000.;
/// While the payload moves, refresh the HUD path marker and team score this often.
const RESYNC: Duration = Duration::from_millis(500);
/// Keep an occupant through small crossings of the moving cylinder's horizontal boundary.
const OCCUPANT_EXIT_MARGIN: f32 = 0.2;

/// How many bots of each team play the payload itself.
const PUSHING_BOTS: usize = 1;
const STOPPING_BOTS: usize = 2;
/// Defenders keep to the payload this long after the last attacker left it.
const DEFENDED_AFTER_PUSH: Duration = Duration::from_secs(10);

/// What changed in one update.
#[derive(Debug, Default, PartialEq)]
pub struct Update {
    /// Attackers are at the payload, including while defenders contest it.
    pub objective_active: bool,
    /// The checkpoint the payload just reached, by index.
    pub reached: Option<usize>,
    /// The payload arrived at the end of its path.
    pub delivered: bool,
    /// The attackers' score changed.
    pub score: Option<i32>,
    /// The HUD needs the payload's current path position.
    pub motion: bool,
    /// The payload's new speed, when it changed.
    pub speed: Option<f32>,
    /// The soldiers at the payload changed.
    pub occupants: bool,
    /// Score events for players (connections). Each `EscortingPayload` is a second of escorting.
    pub events: Vec<(usize, Kind)>,
}

/// `bc_checkpoint_door.minteractionsetup` `myAfterInteractionSettings.myCoolDown`.
const CHECKPOINT_DOOR_COOLDOWN_S: u32 = 5;

pub struct Escort {
    data: &'static Data,
    rules: &'static EscortRules,
    /// Path length and each sampled point's distance along it.
    length: f32,
    stations: Vec<f32>,
    attacker: Team,
    /// Metres along the path.
    distance: f32,
    /// Checkpoints the payload has reached.
    reached: usize,
    /// Each reached checkpoint's door cooldown deadline (`zone_control::cooldown_deadline`), by checkpoint.
    opened: Vec<u32>,
    /// The payload waits at a reached checkpoint until then.
    hold_until: Option<Instant>,
    /// When an attacker last stood at the payload; play start counts as one.
    last_escort: Option<Instant>,
    /// Power and retreat state, following `bhv_payload.mbehavior`.
    power: Power,
    /// Signed metres per second; negative rolls back.
    speed: f32,
    last_tick: Option<Instant>,
    last_sync: Option<Instant>,
    /// Connections of the attackers and defenders at the payload.
    attackers: Vec<usize>,
    defenders: Vec<usize>,
    defenders_out: bool,
    attackers_out: bool,
    reported_score: i32,
    /// The payload exists in each client's world; later rounds move it back to the start.
    created: bool,
    /// Seconds toward the next Escorting Payload event of each attacker, and Defending Payload of each defender.
    escorting: Vec<(usize, f32)>,
    defending: Vec<(usize, f32)>,
    /// Attackers who escorted since the last checkpoint: those away from the payload when it arrives earn the assist.
    assisting: Vec<usize>,
    /// The end-of-round animation the payload plays.
    finish: Option<Finish>,
}

/// `bhv_payload.mbehavior`'s power and retreat state machine (`CanMove` / `MovingBack`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Power {
    /// Powered down (`CanMove == false`): waits `move_back_delay_ms` before retreating when past the last checkpoint.
    Off { since: Option<Instant> },
    /// An attacker arrived while powered down (`Turning On`): waits `start_delay_ms` before moving forward.
    Starting { until: Instant },
    /// Powered on (`CanMove == true`): moves forward when uncontested; powers down after `turn_off_delay_ms` idle.
    On { idle_since: Option<Instant> },
    /// Rolling back toward the last checkpoint at `-move_back_speed`.
    Retreating,
}

/// `scr_pvp_ESC_BigDogFinish`'s `Animation` argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Finish {
    /// The payload stopped short of the destination in the first or the second round.
    FirstRoundStopped = 0,
    SecondRoundStopped = 1,
    Delivered = 2,
    /// The second attackers got further than the first.
    BeatFirstRound = 3,
}

impl Escort {
    pub fn new(data: &'static Data, rules: &'static EscortRules) -> Self {
        let mut stations = vec![0.];
        for leg in data.path.windows(2) { stations.push(stations.last().expect("first station") + distance(leg[0], leg[1])); }
        Self { data, rules, length: *stations.last().expect("a path"), stations, attacker: Team::Alpha, distance: 0.,
            reached: 0, opened: Vec::new(), hold_until: None, last_escort: None, power: Power::Off { since: None }, speed: 0.,
            last_tick: None, last_sync: None, attackers: Vec::new(),
            defenders: Vec::new(), defenders_out: false, attackers_out: false, reported_score: 0, created: false,
            escorting: Vec::new(), defending: Vec::new(), assisting: Vec::new(), finish: None }
    }

    pub fn attacker(&self) -> Team {
        self.attacker
    }

    fn defender(&self) -> Team {
        self.attacker.opponent()
    }

    /// Puts the payload back at the start for the next attacking team.
    pub fn start_round(&mut self, attacker: Team) {
        *self = Self { attacker, created: self.created, ..Self::new(self.data, self.rules) };
    }

    /// Player preparation: the defenders' doors open. True when the payload must be created, the first time.
    pub fn open_defenders(&mut self) -> bool {
        self.defenders_out = true;
        !std::mem::replace(&mut self.created, true)
    }

    pub fn preparation_started(&self) -> bool {
        self.defenders_out
    }

    /// Play starts: the attackers' doors open.
    pub fn open_attackers(&mut self, now: Instant) {
        self.attackers_out = true;
        self.last_escort = Some(now);
        self.power = Power::Off { since: Some(now) };
    }

    /// Spawn phase: the checkpoints reached before the destination.
    pub fn phase(&self) -> usize {
        self.data.checkpoints[..self.reached].iter().filter(|checkpoint| !checkpoint.last).count()
    }

    /// The respawn sector of `team`: attacker and defender waves alternate per phase (sectors 3, 4, 5...).
    pub fn respawn_sector(&self, team: Team) -> usize {
        2 * self.phase() + usize::from(team != self.attacker)
    }

    pub fn position(&self) -> [f32; 3] {
        self.point_at(self.distance)
    }

    fn point_at(&self, at: f32) -> [f32; 3] {
        let i = self.stations.partition_point(|&station| station <= at).clamp(1, self.stations.len() - 1);
        let (a, b) = (self.data.path[i - 1], self.data.path[i]);
        let leg = self.stations[i] - self.stations[i - 1];
        let t = if leg > 0. { ((at - self.stations[i - 1]) / leg).clamp(0., 1.) } else { 0. };
        std::array::from_fn(|axis| a[axis] + (b[axis] - a[axis]) * t)
    }

    fn heading(&self) -> f32 {
        let (a, b) = (self.point_at(self.distance - 0.5), self.point_at(self.distance + 0.5));
        (b[0] - a[0]).atan2(b[2] - a[2])
    }

    fn progress(&self) -> f32 {
        self.distance / self.length
    }

    /// Metres along the path.
    pub fn distance(&self) -> f32 {
        self.distance
    }

    pub fn occupancy(&self) -> [usize; 2] {
        [self.attackers.len(), self.defenders.len()]
    }

    pub fn stop(&mut self) {
        self.speed = 0.;
    }

    /// Picks the end-of-round animation as `scr_pvp_esc`'s "Set Custom Info" does.
    pub fn finish(&mut self, round: i32, scores: [i32; 2]) {
        self.finish = Some(if round > 0 && scores[self.attacker as usize] > scores[self.defender() as usize] { Finish::BeatFirstRound }
            else if self.delivered() { Finish::Delivered }
            else if round > 0 { Finish::SecondRoundStopped }
            else { Finish::FirstRoundStopped });
    }

    fn finish_graph(&self) -> Id { Id { low: PAYLOAD.low + 1 + self.attacker as u64, ..PAYLOAD } }

    /// Plays the end-of-round animation, a loop, on the payload.
    pub fn play_finish(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let Some(finish) = self.finish else { return Vec::new() };
        super::skills::StartRequest { actor: PAYLOAD, scripts: [self.rules.finish_script, Id::NULL, Id::NULL], instance: self.finish_graph(),
            arguments: vec![super::skills::Argument { type_name: "integer".to_owned(), text: (finish as i32).to_string() }],
            flags: 0, reused_instance: false }.message(ids, build)
    }

    pub fn stop_finish(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        if self.finish.is_none() { return Vec::new(); }
        super::skills::stop(build, PAYLOAD, self.finish_graph(), ids)
    }

    /// The map's cutscene of the payload's arrival, while the payload is there.
    fn arrival(&self) -> Option<&crate::build::ArrivalCutscene> {
        self.data.arrival.as_ref().filter(|_| self.delivered())
    }

    pub fn play_arrival(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let Some(arrival) = self.arrival() else { return Vec::new() };
        let agents: &[Id] = if arrival.payload { &[PAYLOAD] } else { &[] };
        super::cutscene::play(build, arrival.cutscene, &arrival.props, agents, ids)
    }

    pub fn stop_arrival(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        self.arrival().map_or_else(Vec::new, |arrival| super::cutscene::stop(build, arrival.cutscene, ids))
    }

    /// The solid body of the payload, independent of its larger scoring cylinder.
    pub fn payload_cover(&self) -> Option<crate::build::SpawnZone> {
        if !self.preparation_started() { return None; }
        let [x, y, z] = self.position();
        let (sin, cos) = self.heading().sin_cos();
        let polygon = [(-0.95, -1.6), (0.95, -1.6), (0.95, 1.6), (-0.95, 1.6)]
            .map(|(side, along)| [x + cos * side + sin * along, z - sin * side + cos * along]).to_vec();
        Some(crate::build::SpawnZone { floor: y, height: 1.8, polygon })
    }

    pub fn delivered(&self) -> bool {
        self.distance >= self.length
    }

    /// Objectives for bots:
    /// - During preparation (`defenders_out && !attackers_out`): fan defenders out ahead and to both sides of the
    ///   payload along the spline so they hold crossfire angles when the doors open.
    /// - During play: both teams contest/push the payload, defenders also fan out across left/right flanks and deep
    ///   overwatch ahead of the payload, and the attackers who do not push clear the way 10 to 15 m ahead.
    pub fn objectives(&self) -> Vec<super::bots::Objective> {
        if self.delivered() { return Vec::new(); }
        // The way past the next checkpoint is shut until the payload arrives there.
        let end = self.data.checkpoints.get(self.reached).map_or(self.length, |next| (self.checkpoint_at(next) - 2.).max(self.distance));
        if !self.attackers_out {
            if !self.defenders_out { return Vec::new(); }
            return [(12., -7.), (12., 7.), (17., -6.), (17., 6.), (21., 0.)].into_iter().map(|(ahead, lateral)| {
                super::bots::Objective {
                    spot: self.offset_at((self.distance + ahead).min(end), lateral),
                    held_by: Some(self.attacker),
                    captor: None,
                    contested: false,
                }
            }).collect();
        }
        let mut objectives = vec![super::bots::Objective {
            spot: self.position(),
            held_by: None,
            captor: (!self.attackers.is_empty()).then_some(self.attacker),
            contested: !self.attackers.is_empty() && !self.defenders.is_empty(),
        }];
        for (ahead, lateral) in [(9., -7.), (9., 7.), (14., -6.), (14., 6.), (19., 0.)] {
            let dist = (self.distance + ahead).min(end);
            if dist > self.distance + 2. || lateral != 0. {
                objectives.push(super::bots::Objective {
                    spot: self.offset_at(dist, lateral),
                    held_by: Some(self.attacker),
                    captor: None,
                    contested: false,
                });
            }
        }
        // The attackers who do not push clear the way and create crossfires on both flanks.
        for (ahead, lateral) in [(10., 8.), (15., -9.), (20., 7.), (22., -8.)] {
            objectives.push(super::bots::Objective {
                spot: self.offset_at((self.distance + ahead).min(end), lateral),
                held_by: Some(self.defender()),
                captor: None,
                contested: false,
            });
        }
        objectives
    }

    /// The bots that push or stop the payload itself. The defenders leave it to their holds ahead of it once no
    /// attacker has been there for a while.
    pub fn post(&self, now: Instant) -> Option<super::bots::Post> {
        if self.delivered() || !self.attackers_out { return None; }
        let pushed = self.last_escort.is_some_and(|last| now.saturating_duration_since(last) < DEFENDED_AFTER_PUSH);
        let mut bots = [0; 2];
        bots[self.attacker as usize] = PUSHING_BOTS;
        if pushed { bots[self.defender() as usize] = STOPPING_BOTS; }
        Some(super::bots::Post { bots, area: None })
    }

    fn offset_at(&self, dist: f32, lateral: f32) -> [f32; 3] {
        let p = self.point_at(dist);
        if lateral == 0. { return p; }
        let a = self.point_at((dist - 1.).max(0.));
        let b = self.point_at((dist + 1.).min(self.length));
        let dx = b[0] - a[0];
        let dz = b[2] - a[2];
        let len = dx.hypot(dz);
        if len < 1e-4 { return p; }
        [p[0] + dz / len * lateral, p[1], p[2] - dx / len * lateral]
    }

    fn at_payload(&self, feet: [f32; 3], was_inside: bool) -> bool {
        let at = self.position();
        let radius = self.rules.radius + if was_inside { OCCUPANT_EXIT_MARGIN } else { 0. };
        // Centred on the payload, so the storeys above and below do not count; Signal's spline runs up to 1.6 m above
        // its floor.
        (feet[0] - at[0]).hypot(feet[2] - at[2]) <= radius && (feet[1] - at[1]).abs() <= self.rules.height / 2.
    }

    fn escort_speed(&self, attackers: usize) -> f32 {
        self.rules.speed * match attackers { 0 | 1 => 1., 2 => self.rules.speed_multipliers[0], _ => self.rules.speed_multipliers[1] }
    }

    /// Moves the payload with the speed of the interval that just passed, then sets the next interval's speed from
    /// the living soldiers' feet.
    pub fn tick(&mut self, now: Instant, soldiers: &[(usize, Team, [f32; 3])]) -> Update {
        let mut update = Update::default();
        if !self.attackers_out || self.delivered() { return update; }
        let elapsed = self.last_tick.replace(now).map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        let was_holding = self.hold_until.is_some_and(|until| now < until);
        self.advance(now, elapsed.as_secs_f32() * self.speed, &mut update);
        self.score_interval(elapsed.as_secs_f32(), was_holding, &mut update);

        let (attacker, defender) = (self.attacker, self.defender());
        let at = |team, previous: &[usize]| soldiers.iter()
            .filter(|(conn, t, feet)| *t == team && self.at_payload(*feet, previous.contains(conn)))
            .map(|(conn, ..)| *conn).collect::<Vec<_>>();
        let (attackers, defenders) = (at(attacker, &self.attackers), at(defender, &self.defenders));
        if attackers != self.attackers || defenders != self.defenders { update.occupants = true; }
        (self.attackers, self.defenders) = (attackers, defenders);
        if !self.attackers.is_empty() { self.last_escort = Some(now); }
        update.objective_active = !self.attackers.is_empty();

        let floor = self.floor();
        let holding = self.hold_until.is_some_and(|until| now < until);
        let speed = if update.delivered || holding {
            0.
        } else {
            self.step_power(now, floor);
            match self.power {
                Power::On { .. } if !self.attackers.is_empty() && self.defenders.is_empty() => self.escort_speed(self.attackers.len()),
                Power::Retreating => -self.rules.move_back_speed,
                _ => 0.,
            }
        };
        if speed < 0. && self.speed >= 0. {
            let defenders = soldiers.iter().filter(|(_, team, _)| *team == defender).map(|&(conn, ..)| conn);
            update.events.extend(defenders.map(|conn| (conn, Kind::PayloadRetreatInitiated)));
        } else if self.speed < 0. && speed >= 0. {
            update.events.extend(self.attackers.iter().map(|&conn| (conn, Kind::PayloadRetreatStopped)));
        }
        if speed != self.speed || self.speed != 0. && self.last_sync.is_none_or(|last| now >= last + RESYNC) {
            if speed != self.speed { update.speed = Some(speed); }
            self.speed = speed;
            self.last_sync = Some(now);
            update.motion = true;
        }

        let score = if self.delivered() { SCORE_SCALE as i32 } else { (self.distance / self.length * SCORE_SCALE) as i32 };
        // A thousandth of the path takes the payload a few ticks; the score follows the motion resync instead.
        if score != self.reported_score && (update.motion || update.reached.is_some()) {
            self.reported_score = score;
            update.score = Some(score);
        }
        update
    }

    /// Score events of the interval that just passed, from the soldiers who were at the payload during it: a second
    /// of pushing it forward earns Escorting Payload (50), a second of stopping it while attackers push Defending
    /// Payload (50). Reaching a checkpoint rewards the attackers at the payload (500) and those who escorted since the
    /// last one but left (assist, 100), as `scr_pvp_esc` does; delivery counts as a checkpoint where the path ends
    /// without one. The per-second rule is server policy.
    fn score_interval(&mut self, seconds: f32, was_holding: bool, update: &mut Update) {
        if self.speed > 0. {
            for &conn in &self.attackers {
                for _ in 0..accrue(&mut self.escorting, conn, seconds) { update.events.push((conn, Kind::EscortingPayload)); }
                if !self.assisting.contains(&conn) { self.assisting.push(conn); }
            }
        } else if self.speed == 0. && !was_holding && !self.attackers.is_empty() {
            for &conn in &self.defenders {
                for _ in 0..accrue(&mut self.defending, conn, seconds) { update.events.push((conn, Kind::DefendingPayload)); }
            }
        }
        if update.reached.is_some() || update.delivered {
            update.events.extend(self.attackers.iter().map(|&conn| (conn, Kind::PayloadReachedCheckpoint)));
            let assists = self.assisting.iter().filter(|conn| !self.attackers.contains(conn));
            update.events.extend(assists.map(|&conn| (conn, Kind::PayloadCheckpointAssist)));
            self.assisting.clear();
        }
    }

    /// The distance below which the payload cannot roll back: the last checkpoint it reached.
    fn floor(&self) -> f32 {
        self.reached.checked_sub(1).map_or(0., |last| self.checkpoint_at(&self.data.checkpoints[last]))
    }

    /// A checkpoint's distance; the destination's volume can sit a little past the sampled path's end.
    fn checkpoint_at(&self, checkpoint: &crate::build::EscortCheckpoint) -> f32 {
        checkpoint.distance.min(self.length)
    }

    /// Advances `bhv_payload.mbehavior`'s power and retreat state machine for this tick.
    fn step_power(&mut self, now: Instant, floor: f32) {
        let has_attacker = !self.attackers.is_empty();
        let start_delay = Duration::from_millis(self.rules.start_delay_ms);
        let turn_off_delay = Duration::from_millis(self.rules.turn_off_delay_ms);
        let move_back_delay = Duration::from_millis(self.rules.move_back_delay_ms);
        self.power = match self.power {
            Power::Off { since } => {
                if has_attacker {
                    if start_delay.is_zero() { Power::On { idle_since: None } } else { Power::Starting { until: now + start_delay } }
                } else if self.distance > floor {
                    let since = since.unwrap_or(now);
                    if now.saturating_duration_since(since) >= move_back_delay { Power::Retreating } else { Power::Off { since: Some(since) } }
                } else {
                    Power::Off { since: Some(now) }
                }
            }
            Power::Starting { until } => {
                if !has_attacker { Power::Off { since: Some(now) } }
                else if now >= until { Power::On { idle_since: None } }
                else { Power::Starting { until } }
            }
            Power::On { idle_since } => {
                if has_attacker {
                    Power::On { idle_since: None }
                } else {
                    let since = idle_since.unwrap_or(now);
                    if now.saturating_duration_since(since) >= turn_off_delay { Power::Off { since: Some(now) } }
                    else { Power::On { idle_since: Some(since) } }
                }
            }
            Power::Retreating => {
                if has_attacker {
                    if start_delay.is_zero() { Power::On { idle_since: None } } else { Power::Starting { until: now + start_delay } }
                } else if self.distance <= floor {
                    Power::Off { since: Some(now) }
                } else {
                    Power::Retreating
                }
            }
        };
    }

    fn advance(&mut self, now: Instant, by: f32, update: &mut Update) {
        if by == 0. { return; }
        let mut to = (self.distance + by).clamp(self.floor(), self.length);
        if let Some(checkpoint) = self.data.checkpoints.get(self.reached).filter(|checkpoint| to >= self.checkpoint_at(checkpoint)) {
            to = self.checkpoint_at(checkpoint);
            self.hold_until = Some(now + Duration::from_millis(checkpoint.waiting_ms));
            self.power = Power::Off { since: Some(now) };
            update.reached = Some(self.reached);
            self.reached += 1;
            self.opened.push(super::zone_control::cooldown_deadline(CHECKPOINT_DOOR_COOLDOWN_S));
            if checkpoint.last { to = self.length; }
        }
        self.distance = to;
        if self.delivered() { update.delivered = true; }
    }

    /// Round time a reached checkpoint adds.
    pub fn bonus(&self, checkpoint: usize) -> Duration {
        Duration::from_millis(self.data.checkpoints[checkpoint].bonus_ms)
    }

    /// Every native ID the messages name, for the recipient's ID table.
    pub fn ids(&self) -> Vec<Id> {
        let mut ids = vec![Id::NULL, PAYLOAD, self.data.spline, self.data.template, self.rules.finish_script, self.finish_graph()];
        if let Some(arrival) = &self.data.arrival {
            ids.push(arrival.cutscene);
            ids.extend(&arrival.props);
        }
        ids.extend(self.data.attacker_doors.iter().chain(&self.data.defender_doors)
            .chain(&self.data.attacker_barriers).chain(&self.data.defender_barriers));
        for checkpoint in &self.data.checkpoints {
            ids.push(checkpoint.volume);
            ids.extend(checkpoint.props.iter().chain(&checkpoint.attacker_doors).chain(&checkpoint.defender_doors)
                .chain(&checkpoint.attacker_barriers).chain(&checkpoint.defender_barriers));
        }
        ids
    }

    /// Configures every spawn area's `vfx_gamemode_spawn_barrier_plane_1m` props with their role and visibility,
    /// matching `scr_bc_spawnarea`'s `ScriptPropModifierDynamic` (required for maps like Midway whose defender
    /// barriers omit `pin 102` in baked data, and Jorvik whose barriers omit `pin 101`).
    pub fn barriers(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut records: Vec<(Id, &str)> = Vec::new();
        records.extend(self.data.attacker_barriers.iter().map(|&id| (id, "Attacker")));
        records.extend(self.data.defender_barriers.iter().map(|&id| (id, "Defender")));
        for checkpoint in &self.data.checkpoints {
            records.extend(checkpoint.attacker_barriers.iter().map(|&id| (id, "Attacker")));
            records.extend(checkpoint.defender_barriers.iter().map(|&id| (id, "Defender")));
        }
        records.sort_unstable_by_key(|(id, _)| (id.high, id.low));
        records.dedup_by_key(|(id, _)| *id);
        super::object_state::spawn_barriers(build, &records, true, ids)
    }

    /// Resets all mechanical spawn doors (`state = 0`) and checkpoint props (`state = 1`) to closed when a new round begins.
    /// `bc_checkpoint_door` defaults to open (`Opening % = 1.0`) when `InteractPulse == 0`, so unreached checkpoint
    /// props must be held at `state = 1` (`InteractPulse == 1`), matching `scr_pvp_esc_checkpoint`'s initial close.
    pub fn reset_doors(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        const CHECKPOINT_CLOSED: i32 = 1;
        let mut closed: Vec<(Id, i32)> = Vec::new();
        closed.extend(self.data.attacker_doors.iter().chain(&self.data.defender_doors).map(|&id| (id, 0)));
        for checkpoint in &self.data.checkpoints {
            closed.extend(checkpoint.props.iter().map(|&id| (id, CHECKPOINT_CLOSED)));
            closed.extend(checkpoint.attacker_doors.iter().chain(&checkpoint.defender_doors).map(|&id| (id, 0)));
        }
        closed.sort_unstable_by_key(|&(id, state)| (id.high, id.low, std::cmp::Reverse(state)));
        closed.dedup_by_key(|(id, _)| *id);
        if closed.is_empty() { return Vec::new(); }
        let mut w = Writer::with_ids(ids);
        super::zone_control::write_interactions(&mut w, &closed);
        w.into_message(build.events.object_state)
    }

    /// Active spawn room volumes belonging to `team`'s opponent, which bots of `team` must not enter.
    pub fn enemy_spawn_zones(&self, team: Team) -> Vec<crate::build::SpawnZone> {
        let attacker = team == self.attacker;
        let mut zones: Vec<crate::build::SpawnZone> = if attacker {
            self.data.defender_spawn_zones.clone()
        } else {
            self.data.attacker_spawn_zones.clone()
        };
        for checkpoint in &self.data.checkpoints[..self.reached] {
            let src = if attacker { &checkpoint.defender_spawn_zones } else { &checkpoint.attacker_spawn_zones };
            zones.extend(src.iter().cloned());
        }
        zones
    }

    /// The checkpoints whose doors stand open: those reached, except the one the payload waits at while the
    /// clients play its door's opening.
    pub fn opened(&self, now: Instant) -> usize {
        let opening = self.hold_until.is_some_and(|until| now < until);
        self.reached - usize::from(opening)
    }

    /// The doorways of the checkpoints not yet opened and those that never open, plus unopened future spawn rooms whose doors stay shut
    /// until their checkpoint is reached, as zones no bot route crosses.
    pub fn closed_door_zones(&self, now: Instant) -> Vec<crate::build::SpawnZone> {
        let gates = self.data.checkpoints[self.opened(now)..].iter()
            .flat_map(|checkpoint| &checkpoint.doors).chain(&self.data.closed_doorways).map(door_zone);
        let future_spawns = self.data.checkpoints[self.reached..].iter()
            .flat_map(|checkpoint| checkpoint.attacker_spawn_zones.iter().chain(&checkpoint.defender_spawn_zones))
            .cloned();
        gates.chain(future_spawns).collect()
    }

    /// Publishes the current door and checkpoint-prop interaction states:
    /// - Open spawn doors of every spawn area in use (`state = 1`).
    /// - Reached checkpoint props (`state = 2` with a cooldown deadline). `bc_checkpoint_door` plays its pre-open and
    ///   open timers on a rising `InteractionOnCooldown`; without the deadline the cooldown never rises and
    ///   `Opening %` snaps to 1 as soon as `InteractPulse` leaves 1. Late joiners get the same deadline, already past.
    /// - Unreached checkpoint props (`state = 1`, `InteractPulse == 1` holds `bc_checkpoint_door` closed;
    ///   without this, `InteractPulse == 0` leaves `bc_checkpoint_door` at `Opening % = 1.0`, wide open).
    pub fn doors(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        const CHECKPOINT_CLOSED: i32 = 1;
        const CHECKPOINT_OPEN: i32 = 2;
        let mut states: Vec<(Id, i32, u32)> = Vec::new();
        let doors = |ids: &'static [Id]| ids.iter().map(|&door| (door, 1, 0));
        if self.defenders_out { states.extend(doors(&self.data.defender_doors)); }
        if self.attackers_out { states.extend(doors(&self.data.attacker_doors)); }
        for (checkpoint, &deadline) in self.data.checkpoints[..self.reached].iter().zip(&self.opened) {
            states.extend(checkpoint.props.iter().map(|&prop| (prop, CHECKPOINT_OPEN, deadline)));
            states.extend(doors(&checkpoint.attacker_doors).chain(doors(&checkpoint.defender_doors)));
        }
        for checkpoint in &self.data.checkpoints[self.reached..] {
            states.extend(checkpoint.props.iter().map(|&prop| (prop, CHECKPOINT_CLOSED, 0)));
        }
        states.sort_unstable_by_key(|&(id, state, _)| (id.high, id.low, std::cmp::Reverse(state)));
        states.dedup_by_key(|(id, _, _)| *id);
        if states.is_empty() { return Vec::new(); }
        let mut w = Writer::with_ids(ids);
        super::zone_control::write_timed_interactions(&mut w, &states);
        w.into_message(build.events.object_state)
    }

    /// The victory scene can move the payload independently of the completed round.
    pub fn victory_doors(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut states: Vec<_> = self.data.checkpoints.iter().flat_map(|checkpoint| &checkpoint.props)
            .map(|&prop| (prop, 2, 0)).collect();
        states.sort_unstable_by_key(|&(id, _, _)| (id.high, id.low));
        states.dedup();
        let mut w = Writer::with_ids(ids);
        super::zone_control::write_timed_interactions(&mut w, &states);
        w.into_message(build.events.object_state)
    }

    /// Creates the payload where it stands and publishes the checkpoints and the HUD path.
    pub fn show(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let spawn = Spawn { position: self.position(), angle: self.heading() };
        let mut frames = Npc { entity: PAYLOAD, template: self.data.template, spawn, owner: Id::NULL, instance: Id::NULL }.create(build, ids);
        frames.extend(self.checkpoints(build, ids));
        frames.extend(self.path(build, ids, true));
        frames
    }

    /// Restarts the payload on its spline at its position (`RShared_NPCSplineNetworkEvent`, S3 398).
    pub fn spline(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let Some(opcode) = build.events.npc_spline else { return Vec::new() };
        let mut w = Writer::with_ids(ids);
        w.id(PAYLOAD);
        w.id(self.data.spline);
        w.float(self.speed);
        for value in self.position() { w.float(value); }
        w.float(self.progress());
        w.boolean(false);
        let mut frames = w.into_message(opcode);
        frames.extend(self.progress_message(build, ids));
        frames
    }

    /// Updates signed spline speed and corrects position at movement transitions (S3 399).
    pub fn spline_speed(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let Some(opcode) = build.events.npc_spline_speed else { return Vec::new() };
        let mut w = Writer::with_ids(ids);
        w.id(PAYLOAD);
        w.float(self.speed);
        for value in self.position() { w.float(value); }
        w.float(self.progress());
        w.into_message(opcode)
    }

    pub fn track_position(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        self.path(build, ids, false)
    }

    pub fn progress_message(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let Some(opcode) = build.events.npc_spline_progress else { return Vec::new() };
        let mut w = Writer::with_ids(ids);
        w.id(PAYLOAD);
        w.float(self.progress());
        w.boolean(false);
        w.into_message(opcode)
    }

    /// The tracked payload (S3 489): its team, cylinder and the attackers and defenders at it, as `agent` names them
    /// in the recipient's world.
    pub fn tracked(&self, build: &Build, ids: &IdTable, agent: impl Fn(usize) -> Option<Id>) -> Vec<u8> {
        let Some(opcode) = build.events.tracked_entities else { return Vec::new() };
        let mut w = Writer::with_ids(ids);
        write_tracked(&mut w, self.attacker, self.rules, &self.attackers.iter().filter_map(|&c| agent(c)).collect::<Vec<_>>(),
            &self.defenders.iter().filter_map(|&c| agent(c)).collect::<Vec<_>>());
        w.into_message(opcode)
    }

    /// Checkpoint volume data (S3 468): each volume's progress along the path, waiting time in seconds, index and
    /// whether it is the destination.
    fn checkpoints(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let Some(opcode) = build.events.game_mode_checkpoints else { return Vec::new() };
        let mut w = Writer::with_ids(ids);
        w.uint(u32::try_from(self.data.checkpoints.len()).expect("checkpoint count"));
        for (index, checkpoint) in self.data.checkpoints.iter().enumerate() {
            w.id(checkpoint.volume);
            w.float(self.checkpoint_at(checkpoint) / self.length);
            w.float(checkpoint.waiting_ms as f32 / 1000.);
            w.int(index as i32 + 1);
            w.boolean(checkpoint.last);
        }
        w.into_message(opcode)
    }

    /// The tracked path (S3 490, `BCShared_PvPTrackedPathInfo`): whether the points and the current point follow,
    /// the current point, then the points.
    fn path(&self, build: &Build, ids: &IdTable, points: bool) -> Vec<u8> {
        let Some(opcode) = build.events.tracked_path else { return Vec::new() };
        let mut w = Writer::with_ids(ids);
        w.boolean(points);
        w.boolean(true);
        for value in self.position() { w.float(value); }
        if points {
            w.uint(u32::try_from(self.data.path.len()).expect("path length"));
            for point in &self.data.path { for value in *point { w.float(value); } }
        }
        w.into_message(opcode)
    }
}

/// The time to beat after a delivered first attack (S3 472): a `BestTime` countdown (`GameModeReplicatedTimerType` 2)
/// that `scr_pvp_esc` starts with the first round's time in milliseconds and the HUD shows for the first team.
pub fn best_time(build: &Build, ids: &IdTable, total: Duration, remaining: Duration) -> Vec<u8> {
    let Some(opcode) = build.events.game_mode_timers else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    write_best_time(&mut w, total, remaining);
    w.into_message(opcode)
}

fn write_best_time(w: &mut Writer<'_>, total: Duration, remaining: Duration) {
    const BEST_TIME: i32 = 2;
    // Timer records (`D296D90`): total and remaining milliseconds, paused, owner entity, type; then removals.
    w.uint(1);
    w.i64(total.as_millis() as i64);
    w.i64(remaining.as_millis() as i64);
    w.boolean(false);
    w.id(Id::NULL);
    w.int(BEST_TIME);
    w.uint(0);
}

fn write_tracked(w: &mut Writer<'_>, attacker: Team, rules: &EscortRules, attackers: &[Id], defenders: &[Id]) {
    w.uint(1);
    w.id(PAYLOAD);
    w.int(attacker as i32);
    w.float(rules.radius);
    w.float(rules.height);
    for agents in [attackers, defenders] {
        w.uint(u32::try_from(agents.len()).expect("agent count"));
        for &agent in agents { w.id(agent); }
    }
    w.uint(0);
}

/// Adds `seconds` to `conn`'s running time and takes the whole seconds it completes.
fn accrue(times: &mut Vec<(usize, f32)>, conn: usize, seconds: f32) -> u32 {
    let index = times.iter().position(|&(known, _)| known == conn).unwrap_or_else(|| { times.push((conn, 0.)); times.len() - 1 });
    let time = &mut times[index].1;
    *time += seconds;
    let whole = time.floor();
    *time -= whole;
    whole as u32
}

/// A door's wall thickened to a rectangle `DOOR_DEPTH` deep, its ends extended by as much.
fn door_zone(door: &crate::build::CheckpointDoor) -> crate::build::SpawnZone {
    const DOOR_DEPTH: f32 = 0.4;
    let (dx, dz) = (door.b[0] - door.a[0], door.b[1] - door.a[1]);
    let length = dx.hypot(dz).max(1e-3);
    let (ux, uz) = (dx / length * DOOR_DEPTH, dz / length * DOOR_DEPTH);
    let (nx, nz) = (-uz, ux);
    let (a, b) = ([door.a[0] - ux, door.a[1] - uz], [door.b[0] + ux, door.b[1] + uz]);
    crate::build::SpawnZone { floor: door.floor - 0.7, height: door.height + 1.2, polygon: vec![
        [a[0] + nx, a[1] + nz], [b[0] + nx, b[1] + nz], [b[0] - nx, b[1] - nz], [a[0] - nx, a[1] - nz]] }
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|axis| (a[axis] - b[axis]).powi(2)).sum::<f32>().sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;

    fn esperanza() -> Escort { on_map("esperanza") }

    fn on_map(key: &str) -> Escort {
        let build = season3();
        let map = build.matchmaking.maps.iter().find(|map| map.key == key).unwrap();
        let rules = build.matchmaking.modes.iter().find(|mode| mode.key == "escort").unwrap().rules.as_ref().unwrap();
        Escort::new(map.loading.as_ref().unwrap().escort.as_ref().unwrap(), rules.escort.as_ref().unwrap())
    }

    #[test]
    fn unreached_checkpoint_doors_block_bots_until_the_payload_arrives() {
        let build = season3();
        let map = build.matchmaking.maps.iter().find(|map| map.key == "national-zoo").unwrap();
        let rules = build.matchmaking.modes.iter().find(|mode| mode.key == "escort").unwrap().rules.as_ref().unwrap();
        let mut escort = Escort::new(map.loading.as_ref().unwrap().escort.as_ref().unwrap(), rules.escort.as_ref().unwrap());
        let doors: Vec<usize> = escort.data.checkpoints.iter().map(|checkpoint| checkpoint.doors.len()).collect();
        let spawns: Vec<usize> = escort.data.checkpoints.iter()
            .map(|checkpoint| checkpoint.attacker_spawn_zones.len() + checkpoint.defender_spawn_zones.len()).collect();
        assert!(doors.iter().all(|&count| count > 0), "every Zoo checkpoint has a measured door: {doors:?}");
        let mut now = crate::game::time::now();
        assert_eq!(escort.closed_door_zones(now).len(), doors.iter().sum::<usize>() + spawns.iter().sum::<usize>());
        // Zoo's first gate stands across the path at x = -1340.66: a bot walking along the path is stopped there.
        let zones = escort.closed_door_zones(now);
        let door = &escort.data.checkpoints[0].doors[0];
        let middle = [(door.a[0] + door.b[0]) / 2., door.floor + 0.5, (door.a[1] + door.b[1]) / 2.];
        assert!(zones.iter().any(|zone| crate::game::bots::zone_holds(zone, middle)));
        escort.open_attackers(now);
        while escort.reached == 0 { run(&mut escort, &mut now, 0.1, &[(1, Team::Alpha, [0.; 3])]); }
        assert_eq!(escort.closed_door_zones(now).len(), doors.iter().sum::<usize>() + spawns[1..].iter().sum::<usize>(),
            "the gate stays shut while it opens, while checkpoint 0's spawn doors open");
        let waiting = escort.data.checkpoints[0].waiting_ms as f32 / 1000.;
        run(&mut escort, &mut now, waiting, &[]);
        assert_eq!(escort.closed_door_zones(now).len(), doors[1..].iter().sum::<usize>() + spawns[1..].iter().sum::<usize>(),
            "the opened gate no longer blocks");
    }

    fn run(escort: &mut Escort, now: &mut Instant, seconds: f32, soldiers: &[(usize, Team, [f32; 3])]) -> Vec<Update> {
        let mut updates = Vec::new();
        for _ in 0..(seconds * 10.).round() as usize {
            *now += Duration::from_millis(100);
            let feet: Vec<_> = soldiers.iter().map(|&(conn, team, _)| (conn, team, escort.position())).collect();
            let soldiers = if soldiers.iter().any(|s| s.2 != [0.; 3]) { soldiers.to_vec() } else { feet };
            updates.push(escort.tick(*now, &soldiers));
        }
        updates
    }

    #[test]
    fn one_attacker_pushes_the_payload_at_two_metres_per_second_and_a_defender_stops_it() {
        let mut escort = esperanza();
        let mut now = crate::game::time::now();
        assert_eq!(escort.tick(now, &[(1, Team::Alpha, escort.position())]), Update::default(), "nothing moves before play");
        escort.open_attackers(now);
        // Power on (`Escort_StartDelay` 1.1 s), then push for 10 s at 2 m/s.
        run(&mut escort, &mut now, 1.2, &[(1, Team::Alpha, [0.; 3])]);
        let started = escort.distance;
        run(&mut escort, &mut now, 10., &[(1, Team::Alpha, [0.; 3])]);
        assert!((escort.distance - started - 20.).abs() < 0.3, "{}", escort.distance - started);
        let at = escort.distance;
        run(&mut escort, &mut now, 5., &[(1, Team::Alpha, [0.; 3]), (2, Team::Bravo, [0.; 3])]);
        assert!((escort.distance - at).abs() < 0.25, "a contest stops it");
        run(&mut escort, &mut now, 5., &[(1, Team::Alpha, [0.; 3]), (3, Team::Alpha, [0.; 3]), (4, Team::Alpha, [0.; 3])]);
        assert!((escort.distance - at - 13.).abs() < 0.4, "three attackers push it 1.3 times faster: {}", escort.distance - at);
    }

    #[test]
    fn payload_cover_blocks_across_the_body_and_leaves_clear_shots_above() {
        let mut escort = esperanza();
        assert!(escort.payload_cover().is_none());
        escort.open_defenders();
        let cover = escort.payload_cover().unwrap();
        let [x, y, z] = escort.position();
        let (sin, cos) = escort.heading().sin_cos();
        let crossing = |height| super::super::bots::cover_crossing(std::slice::from_ref(&cover),
            [x - 3. * cos, y + height, z + 3. * sin], [x + 3. * cos, y + height, z - 3. * sin]);
        assert!(crossing(1.3).is_some());
        assert!(crossing(2.2).is_none());
    }

    #[test]
    fn the_payload_hides_nobody_who_stands_in_it() {
        let mut escort = esperanza();
        escort.open_defenders();
        let cover = escort.payload_cover().unwrap();
        let inside = escort.position();
        let outside = [inside[0] + 8., inside[1] + 1.6, inside[2]];
        let inside = [inside[0], inside[1] + 1.1, inside[2]];
        assert_eq!(super::super::bots::cover_crossing(std::slice::from_ref(&cover), outside, inside), None);
        assert_eq!(super::super::bots::cover_crossing(std::slice::from_ref(&cover), inside, outside), None);
    }

    #[test]
    fn as_many_bots_stop_the_payload_as_push_it_until_it_is_left_alone() {
        let mut escort = esperanza();
        let mut now = crate::game::time::now();
        assert!(escort.post(now).is_none(), "nobody plays it before its round starts");
        escort.open_attackers(now);
        let bots = |escort: &Escort, now| escort.post(now).unwrap().bots;
        assert_eq!(bots(&escort, now), [PUSHING_BOTS, STOPPING_BOTS]);
        run(&mut escort, &mut now, 10., &[(1, Team::Alpha, [0.; 3])]);
        assert_eq!(bots(&escort, now), [PUSHING_BOTS, STOPPING_BOTS]);
        run(&mut escort, &mut now, 11., &[(1, Team::Alpha, [9000.; 3])]);
        assert_eq!(bots(&escort, now), [PUSHING_BOTS, 0], "the defenders hold ahead of a payload nobody pushes");
    }

    #[test]
    fn small_crossings_of_the_moving_escort_boundary_do_not_toggle_the_speed() {
        let mut escort = esperanza();
        let mut now = crate::game::time::now();
        escort.open_attackers(now);
        // Power the payload on, then step away briefly (still within `turn_off_delay_ms`) so the next step in starts immediately.
        run(&mut escort, &mut now, 1.2, &[(1, Team::Alpha, [0.; 3])]);
        run(&mut escort, &mut now, 0.1, &[]);
        let interval = Duration::from_millis(33);
        for (offset, speed_change, occupied) in [
            (-0.05, Some(2.), true),
            (0.10, None, true),
            (0.30, Some(0.), false),
            (0.10, None, false),
            (-0.05, Some(2.), true),
        ] {
            let [x, y, z] = escort.point_at(escort.distance + escort.speed * interval.as_secs_f32());
            let feet = [x + escort.rules.radius + offset, y, z];
            now += interval;
            let update = escort.tick(now, &[(1, Team::Alpha, feet)]);
            assert_eq!((update.speed, update.objective_active), (speed_change, occupied));
        }
    }

    #[test]
    fn checkpoints_hold_add_time_move_spawns_and_stop_the_roll_back() {
        let mut escort = esperanza();
        let mut now = crate::game::time::now();
        escort.open_attackers(now);
        let first = escort.data.checkpoints[0].distance;
        let updates = run(&mut escort, &mut now, first / 2. + 3., &[(1, Team::Alpha, [0.; 3])]);
        assert_eq!(updates.iter().filter_map(|u| u.reached).collect::<Vec<_>>(), [0]);
        assert_eq!((escort.distance, escort.phase(), escort.respawn_sector(Team::Alpha), escort.respawn_sector(Team::Bravo)), (first, 1, 2, 3));
        assert_eq!(escort.bonus(0), Duration::from_secs(120));
        // It waits at the checkpoint, then powers on and moves past it; once left alone for 30 s (10 s turn-off + 20 s
        // move-back delay), it rolls back at 0.5 m/s and stops at the checkpoint.
        run(&mut escort, &mut now, 4., &[(1, Team::Alpha, [0.; 3])]);
        assert_eq!(escort.distance, first);
        run(&mut escort, &mut now, 4., &[(1, Team::Alpha, [0.; 3])]);
        assert!(escort.distance > first);
        let away = [(1, Team::Alpha, [0., -100., 0.])];
        run(&mut escort, &mut now, 29., &away);
        let pushed = escort.distance;
        assert!(pushed > first);
        let pushed_score = escort.reported_score;
        let updates = run(&mut escort, &mut now, 20., &away);
        assert_eq!(escort.distance, first, "rolled back to the checkpoint");
        // The HUD percentage follows the payload back down.
        let first_score = (first / escort.length * SCORE_SCALE) as i32;
        assert!(pushed_score > first_score);
        assert_eq!(escort.reported_score, first_score);
        assert_eq!(updates.iter().filter_map(|u| u.score).next_back(), Some(first_score));
    }

    #[test]
    fn the_score_is_the_current_progress_in_thousandths_and_delivery_scores_the_limit() {
        let mut escort = esperanza();
        let mut now = crate::game::time::now();
        escort.open_attackers(now);
        let mut delivered = false;
        for _ in 0..400 {
            delivered |= run(&mut escort, &mut now, 1., &[(1, Team::Alpha, [0.; 3])]).iter().any(|u| u.delivered);
        }
        assert!(delivered && escort.delivered());
        assert_eq!(escort.reported_score, 1000);
        assert_eq!(escort.reached, escort.data.checkpoints.len());
    }

    fn count(updates: &[Update], conn: usize, kind: Kind) -> usize {
        updates.iter().flat_map(|u| &u.events).filter(|&&(c, k)| c == conn && k == kind).count()
    }

    #[test]
    fn escorting_defending_checkpoints_and_the_roll_back_score_their_players() {
        let mut escort = esperanza();
        let mut now = crate::game::time::now();
        escort.open_attackers(now);
        run(&mut escort, &mut now, 1.2, &[(1, Team::Alpha, [0.; 3])]);
        let mut updates = run(&mut escort, &mut now, 10., &[(1, Team::Alpha, [0.; 3])]);
        assert!((9..=10).contains(&count(&updates, 1, Kind::EscortingPayload)), "a second at the moving payload is one event");
        updates = run(&mut escort, &mut now, 5., &[(1, Team::Alpha, [0.; 3]), (2, Team::Bravo, [0.; 3])]);
        assert!((4..=5).contains(&count(&updates, 2, Kind::DefendingPayload)));
        assert!(count(&updates, 1, Kind::EscortingPayload) <= 1, "only the push before the contest completes a second");
        // Player 3 escorts for a while and leaves; player 1 brings the payload to the first checkpoint.
        run(&mut escort, &mut now, 3., &[(1, Team::Alpha, [0.; 3]), (3, Team::Alpha, [0.; 3])]);
        let first = escort.data.checkpoints[0].distance;
        let mut updates = Vec::new();
        while escort.reached == 0 { updates.extend(run(&mut escort, &mut now, 0.1, &[(1, Team::Alpha, [0.; 3])])); }
        assert_eq!((count(&updates, 1, Kind::PayloadReachedCheckpoint), count(&updates, 3, Kind::PayloadCheckpointAssist)), (1, 1));
        assert_eq!(count(&updates, 1, Kind::PayloadCheckpointAssist), 0);
        assert_eq!(escort.distance, first);
        // Pushed past it and left alone for 30 s (10 s turn-off + 20 s move-back), the payload rolls back: the defenders earn the retreat, an attacker stops it.
        run(&mut escort, &mut now, 8., &[(1, Team::Alpha, [0.; 3])]);
        let away = [(1, Team::Alpha, [0., -100., 0.]), (2, Team::Bravo, [0., -100., 0.])];
        let updates = run(&mut escort, &mut now, 31., &away);
        assert_eq!(count(&updates, 2, Kind::PayloadRetreatInitiated), 1);
        let updates = run(&mut escort, &mut now, 0.3, &[(1, Team::Alpha, [0.; 3])]);
        assert_eq!(count(&updates, 1, Kind::PayloadRetreatStopped), 1);
    }

    #[test]
    fn messages_match_their_native_layouts() {
        use crate::wire::{FrameReader, Message, Reader};

        let build = season3();
        let escort = esperanza();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&escort.ids());
        let mut w = Writer::default();
        write_tracked(&mut w, Team::Bravo, escort.rules, &[LOCAL_PLAYER], &[]);
        let bytes = w.into_bytes();
        let mut r = Reader::new(&bytes);
        assert_eq!(r.uint().unwrap(), 1);
        r.raw_id().unwrap();
        assert_eq!(r.int().unwrap(), Team::Bravo as i32);
        assert!(!escort.show(build, &ids).is_empty());
        let mut frames = FrameReader::default();
        frames.push(&escort.spline(build, &ids));
        let attach = Message::parse(&frames.next_frame().unwrap().unwrap()).unwrap();
        assert_eq!(attach.opcode, build.events.npc_spline.unwrap());
        let mut r = Reader::new(&attach.body);
        assert_eq!(r.uint().unwrap(), ids.index(PAYLOAD).unwrap());
        assert_eq!(r.uint().unwrap(), ids.index(escort.data.spline).unwrap());
        assert_eq!(r.f32().unwrap(), 0.);
        assert_eq!(r.finite_vec3().unwrap(), escort.position());
        assert_eq!(r.f32().unwrap(), 0.);
        assert!(!r.boolean().unwrap());
        assert_eq!(r.position(), attach.body.len());
        let progress = Message::parse(&frames.next_frame().unwrap().unwrap()).unwrap();
        assert_eq!(progress.opcode, build.events.npc_spline_progress.unwrap());
        assert!(frames.next_frame().unwrap().is_none());
    }

    #[test]
    fn only_soldiers_on_the_payloads_storey_are_at_it() {
        let escort = esperanza();
        let [x, y, z] = escort.position();
        for (height, at) in [(0., true), (-1.6, true), (2.5, true), (3., false), (5., false), (-3., false)] {
            assert_eq!(escort.at_payload([x + 5., y + height, z], false), at, "{height} m above the payload");
        }
        assert!(!escort.at_payload([x + 6.1, y, z], false));
    }

    #[test]
    fn a_delivered_payload_plays_the_maps_arrival_cutscene() {
        let build = season3();
        for (map, props, agents) in [("signal", 2, 1), ("midway", 2, 0), ("daytona", 0, 0), ("esperanza", 0, 0)] {
            let mut escort = on_map(map);
            let mut ids = IdTable::default();
            ids.add(&escort.ids());
            assert!(escort.play_arrival(build, &ids).is_empty(), "{map}: not there yet");
            escort.distance = escort.length;
            let Some(arrival) = &escort.data.arrival else {
                assert!(map == "esperanza" && escort.play_arrival(build, &ids).is_empty());
                continue;
            };
            let mut frames = crate::wire::FrameReader::default();
            frames.push(&escort.play_arrival(build, &ids));
            frames.next_frame().unwrap().expect("the cutscene becomes available");
            let play = crate::wire::Message::parse(&frames.next_frame().unwrap().unwrap()).unwrap();
            assert_eq!(play.opcode, build.events.cutscene_change.unwrap());
            let mut r = crate::wire::Reader::new(&play.body);
            assert_eq!((r.uint().unwrap(), r.byte().unwrap(), r.boolean().unwrap()), (ids.index(arrival.cutscene).unwrap(), 4, true));
            assert_eq!(r.uint().unwrap(), props, "{map}");
            for prop in &arrival.props { assert_eq!(r.uint().unwrap(), ids.index(*prop).unwrap()); }
            assert_eq!(r.uint().unwrap(), agents, "{map}");
            if agents == 1 { assert_eq!(r.uint().unwrap(), ids.index(PAYLOAD).unwrap()); }
            r.finish().unwrap();
            assert!(!escort.stop_arrival(build, &ids).is_empty());
        }
    }

    #[test]
    fn the_payload_plays_the_rounds_outcome_until_the_next_round() {
        let build = season3();
        let mut escort = esperanza();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&escort.ids());
        assert!(escort.play_finish(build, &ids).is_empty() && escort.stop_finish(build, &ids).is_empty());
        let mut outcome = |round, scores, distance| {
            escort.start_round(if round == 0 { Team::Alpha } else { Team::Bravo });
            escort.distance = distance;
            escort.finish(round, scores);
            escort.finish.unwrap()
        };
        let length = esperanza().length;
        assert_eq!(outcome(0, [400, 0], 40.), Finish::FirstRoundStopped);
        assert_eq!(outcome(0, [1000, 0], length), Finish::Delivered);
        assert_eq!(outcome(1, [400, 300], 30.), Finish::SecondRoundStopped);
        assert_eq!(outcome(1, [400, 410], 41.), Finish::BeatFirstRound);
        assert_eq!(outcome(1, [1000, 1000], length), Finish::Delivered);
        ids.add(&escort.ids());
        let start = crate::wire::Message::parse(&escort.play_finish(build, &ids)).unwrap();
        assert_eq!(start.opcode, build.events.skill_start);
        assert!(!escort.stop_finish(build, &ids).is_empty());
        escort.start_round(Team::Alpha);
        assert!(escort.stop_finish(build, &ids).is_empty());
    }

    #[test]
    fn spline_speed_changes_on_push_rollback_and_stop() {
        use crate::wire::{FrameReader, Message, Reader};

        let mut escort = esperanza();
        let mut now = crate::game::time::now();
        escort.open_attackers(now);
        let attackers = [(1, Team::Alpha, [0.; 3])];
        // `Escort_StartDelay` (1.1 s) holds the powered-down payload before moving forward.
        let warmup = run(&mut escort, &mut now, 1., &attackers);
        assert!(warmup.iter().all(|update| update.speed.is_none()), "still turning on");
        let push = run(&mut escort, &mut now, 0.3, &attackers);
        assert!(push.iter().any(|update| update.speed == Some(2.)));
        let steady = run(&mut escort, &mut now, 1., &attackers);
        assert!(steady.iter().any(|update| update.motion));
        assert!(steady.iter().all(|update| update.speed.is_none()));

        // Leaving for 9 s keeps it powered on (`turn_off_delay_ms` = 10 s), so returning resumes immediately without `start_delay_ms`.
        run(&mut escort, &mut now, 9., &[]);
        let instant_resume = run(&mut escort, &mut now, 0.2, &attackers);
        assert!(instant_resume.iter().any(|update| update.speed == Some(2.)));

        // Leaving for 10 s (turn-off) + 20 s (move-back delay) = 30 s starts retreat at `-0.5` m/s.
        let before_retreat = run(&mut escort, &mut now, 29.5, &[]);
        assert!(before_retreat.iter().all(|update| update.speed != Some(-0.5)));
        let rollback = run(&mut escort, &mut now, 1., &[]);
        assert!(rollback.iter().any(|update| update.speed == Some(-0.5)));
        let build = season3();
        let mut ids = IdTable::default();
        ids.add(&escort.ids());
        let mut frames = FrameReader::default();
        frames.push(&escort.spline_speed(build, &ids));
        let speed = Message::parse(&frames.next_frame().unwrap().unwrap()).unwrap();
        assert_eq!(speed.opcode, build.events.npc_spline_speed.unwrap());
        let mut r = Reader::new(&speed.body);
        assert_eq!(r.uint().unwrap(), ids.index(PAYLOAD).unwrap());
        assert_eq!(r.f32().unwrap(), -0.5);
        assert_eq!(r.finite_vec3().unwrap(), escort.position());
        assert_eq!(r.f32().unwrap(), escort.progress());
        assert_eq!(r.position(), speed.body.len());
        assert!(frames.next_frame().unwrap().is_none());
        let stop = run(&mut escort, &mut now, 10., &[]);
        assert!(stop.iter().any(|update| update.speed == Some(0.)));
        assert_eq!(escort.distance(), 0.);
        escort.start_round(Team::Bravo);
        assert_eq!(escort.speed, 0.);
        assert_eq!(escort.position(), escort.point_at(0.));
    }

    #[test]
    fn aborting_power_on_restarts_only_the_move_back_delay() {
        let mut escort = esperanza();
        let mut now = crate::game::time::now();
        escort.open_attackers(now);
        let attackers = [(1, Team::Alpha, [0.; 3])];
        run(&mut escort, &mut now, 4., &attackers);
        // Power down and start retreating after 30 s.
        run(&mut escort, &mut now, 31., &[]);
        assert_eq!(escort.speed, -0.5);
        // An attacker touches the payload for 0.5 s (< 1.1 s start delay) and leaves: retreat stops immediately,
        // `CanMove` stays false, and retreat resumes after 20 s (`move_back_delay_ms`) rather than 30 s.
        run(&mut escort, &mut now, 0.5, &attackers);
        assert_eq!(escort.speed, 0.);
        let waiting = run(&mut escort, &mut now, 19.5, &[]);
        assert!(waiting.iter().all(|update| update.speed != Some(-0.5)));
        let resumed = run(&mut escort, &mut now, 1., &[]);
        assert!(resumed.iter().any(|update| update.speed == Some(-0.5)));
    }

    #[test]
    fn checkpoint_doors_start_closed_with_state_one_and_open_with_state_two() {
        use crate::wire::{Message, Reader};

        let build = season3();
        let map = build.matchmaking.maps.iter().find(|map| map.key == "midway").unwrap();
        let rules = build.matchmaking.modes.iter().find(|mode| mode.key == "escort").unwrap().rules.as_ref().unwrap();
        let mut escort = Escort::new(map.loading.as_ref().unwrap().escort.as_ref().unwrap(), rules.escort.as_ref().unwrap());
        let mut ids = IdTable::default();
        ids.add(&escort.ids());

        let parse_timed = |bytes: &[u8]| -> Vec<(u32, i32, u32)> {
            let msg = Message::parse(bytes).unwrap();
            assert_eq!(msg.opcode, build.events.object_state);
            let mut r = Reader::new(&msg.body);
            assert_eq!(r.int().unwrap(), 0);
            assert_eq!(r.uint().unwrap(), 1 << 1);
            let count = r.uint().unwrap();
            let mut out = Vec::new();
            for _ in 0..count {
                let prop = r.uint().unwrap();
                let _owner = r.uint().unwrap();
                let _comp = r.byte().unwrap();
                let state = r.int().unwrap();
                for _ in 0..3 { let _ = r.boolean().unwrap(); }
                let deadline = r.uint().unwrap();
                assert_eq!(r.uint().unwrap(), 0);
                out.push((prop, state, deadline));
            }
            out
        };
        let parse_states = |bytes: &[u8]| -> Vec<(u32, i32)> {
            parse_timed(bytes).into_iter().map(|(prop, state, _)| (prop, state)).collect()
        };

        let cp0_props = &escort.data.checkpoints[0].props;
        let cp1_props = &escort.data.checkpoints[1].props;
        assert!(!cp0_props.is_empty() && !cp1_props.is_empty());
        let idx = |id: Id| ids.index(id).unwrap();

        // Before play: all checkpoint props must be held at state 1 (bc_checkpoint_door closed).
        let initial = parse_states(&escort.doors(build, &ids));
        for &prop in cp0_props.iter().chain(cp1_props) {
            assert!(initial.contains(&(idx(prop), 1)), "unreached checkpoint prop {prop:?} should start at state 1");
        }

        // After reaching checkpoint 0: CP0 props open (state 2), CP1 props remain closed (state 1).
        let mut now = crate::game::time::now();
        escort.open_attackers(now);
        while escort.reached == 0 {
            run(&mut escort, &mut now, 1., &[(1, Team::Alpha, [0.; 3])]);
        }
        // The opening checkpoint's props carry a cooldown deadline in the future: its rising
        // `InteractionOnCooldown` plays `bc_checkpoint_door`'s opening animation instead of snapping.
        let soon = crate::game::zone_control::cooldown_deadline(0);
        let after_cp0 = parse_timed(&escort.doors(build, &ids));
        for &prop in cp0_props {
            let deadline = after_cp0.iter().find(|r| r.0 == idx(prop) && r.1 == 2).map(|r| r.2);
            let deadline = deadline.unwrap_or_else(|| panic!("reached checkpoint 0 prop {prop:?} should open with state 2"));
            assert!(deadline > soon && deadline <= soon + CHECKPOINT_DOOR_COOLDOWN_S, "deadline {deadline} vs now {soon}");
        }
        for &prop in cp1_props {
            assert!(after_cp0.contains(&(idx(prop), 1, 0)), "unreached checkpoint 1 prop {prop:?} should stay closed at state 1");
        }

        // Round reset: spawn doors reset to 0, checkpoint props reset to 1 (closed).
        let reset = parse_states(&escort.reset_doors(build, &ids));
        for &door in &escort.data.attacker_doors {
            assert!(reset.contains(&(idx(door), 0)), "spawn door {door:?} should reset to 0");
        }
        for &prop in cp0_props.iter().chain(cp1_props) {
            assert!(reset.contains(&(idx(prop), 1)), "checkpoint prop {prop:?} should reset to 1");
        }
    }
}
