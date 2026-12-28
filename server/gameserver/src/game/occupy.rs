//! Occupy (`scr_pvp_hdp` / `GameMode_101`): a single active capture zone rotates through the map's authored hills.
//!
//! At InGame the opening hill activates locked for `lock_ms` (10 s), then unlocks for `rotation_ms` (60 s).
//! `lock_ms` before the active hill expires, the next hill activates locked so players can rotate; when the active
//! hill expires it turns inactive and the next hill unlocks immediately. Holding an unlocked hill uncontested pauses
//! the match timer and scores +1 per `score_ms` (1 s); leaving decays it to neutral (`myDecayWhenUnoccupied` with
//! `myDecayPercent` 2.0) and contesting pauses scoring while resuming the match timer.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::build::{Build, Occupy as Data, OccupyHill, OccupyRules};
use crate::wire::{Id, IdTable, Writer};
use super::{score_feedback::{Kind, ObjectiveBonus}, team::{self, Team}, world::LOCAL_PLAYER};
use super::zone_control::{CAPTURE_POINTS, CONTESTED, ZONE_BELOW, inside_box, inside_volume, polygon_centre, volume_anchor};

/// `CapturePointLabel::GameMode_101` (`pvpcapturepoints.fruit`): selects the Occupy tower icon in `bc_cp_info`.
const OCCUPY_LABEL: i32 = 5;

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct HillState {
    owner: Option<Team>,
    holder: Option<Team>,
    progress: f32,
    contested: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Idle,
    /// Opening hill is active and locked before it can be captured (`lockTime`).
    OpeningLock { elapsed: Duration },
    /// Current hill is active and unlocked (`rotationTime`); `previewing` marks the final `lockTime` window where the
    /// next hill is also active and locked.
    Active { elapsed: Duration, previewing: bool },
}

#[derive(Debug, Default, PartialEq)]
pub struct Update {
    /// Current hill changed owner: `(hill_index, new_owner)`.
    pub captured: Option<(usize, Team)>,
    pub rotated: Option<usize>,
    /// Score events for players (connections), with the hill element they concern.
    pub events: Vec<(usize, Kind, Id)>,
    /// Whole seconds each player spent contesting the active hill this tick.
    pub contesting_seconds: Vec<usize>,
    /// Team score earned on the hill's score timer.
    pub score: [i32; 2],
    /// Whether the match timer should be paused (true while the unlocked hill is held uncontested).
    pub pause_match_timer: bool,
    pub points_changed: bool,
    pub timer_changed: bool,
}

pub struct Occupy {
    data: &'static Data,
    rules: OccupyRules,
    current: usize,
    stage: Stage,
    state: HillState,
    /// Connections currently credited for contesting the active hill (Contesting scores once per contest).
    contesting: HashSet<usize>,
    /// Per-connection contesting time accumulator toward the next whole second.
    contest_time: HashMap<usize, Duration>,
    /// Points were sent: at player preparation, when the clients' volume listeners exist.
    published: bool,
    last_tick: Option<Instant>,
    score_timer: Duration,
    dirty: bool,
}

impl Occupy {
    pub fn new(data: &'static Data, rules: OccupyRules) -> Self {
        Self { data, rules, current: 0, stage: Stage::Idle, state: HillState::default(), contesting: HashSet::new(),
            contest_time: HashMap::new(), published: false, last_tick: None, score_timer: Duration::ZERO, dirty: true }
    }

    pub fn publish(&mut self) {
        self.published = true;
    }

    pub fn published(&self) -> bool {
        self.published
    }

    pub fn active(&self) -> bool {
        !matches!(self.stage, Stage::Idle)
    }

    /// Starts the opening lock countdown on hill 0 (`InGame`).
    pub fn activate(&mut self, now: Instant) {
        self.published = true;
        self.current = 0;
        self.stage = Stage::OpeningLock { elapsed: Duration::ZERO };
        self.state = HillState::default();
        self.contesting.clear();
        self.contest_time.clear();
        self.last_tick = Some(now);
        self.score_timer = Duration::ZERO;
        self.dirty = true;
    }

    #[cfg(test)]
    pub fn current_hill(&self) -> usize {
        self.current
    }

    /// Respawn sector indices eligible while the current hill is active.
    pub fn respawn_sectors(&self) -> &[usize] {
        &self.data.hills[self.current].respawn_sectors
    }

    /// The hills on the map and whether each is open: the current one, and the next once it is shown.
    pub fn shown_hills(&self) -> Vec<([f32; 3], bool)> {
        let spot = |index: usize| {
            let hill = &self.data.hills[index];
            let spot = volume_anchor(&hill.polygon, hill.floor, hill.height);
            [spot[0], hill.floor, spot[1]]
        };
        let mut hills = vec![(spot(self.current), matches!(self.stage, Stage::Active { .. }))];
        if matches!(self.stage, Stage::Active { previewing: true, .. }) { hills.push((spot((self.current + 1) % self.data.hills.len()), false)); }
        hills
    }

    /// Where bots attack and defend: the active hill (or the opening locked hill before it unlocks).
    pub fn objectives(&self) -> Vec<super::bots::Objective> {
        let hill = &self.data.hills[self.current];
        let spot = volume_anchor(&hill.polygon, hill.floor, hill.height);
        let held_by = matches!(self.stage, Stage::Active { .. })
            .then(|| self.state.owner.filter(|_| !self.state.contested && self.state.progress >= 1.))
            .flatten();
        vec![super::bots::Objective {
            spot: [spot[0], hill.floor, spot[1]],
            held_by,
            captor: None,
            contested: self.state.contested,
        }]
    }

    /// One or two bots per team hold inside the hill while the rest defend its approaches and hunt opponents.
    pub fn post(&self) -> super::bots::Post {
        let hill = &self.data.hills[self.current];
        let mut bots = [2usize; 2];
        if matches!(self.stage, Stage::Active { .. }) && !self.state.contested && self.state.progress >= 1.
            && let Some(owner) = self.state.owner
        {
            bots[owner as usize] = 1;
        }
        super::bots::Post { bots, area: Some(crate::build::SpawnZone { floor: hill.floor, height: hill.height.max(3.), polygon: hill.polygon.clone() }) }
    }

    /// Objective kill bonus: Defensive if the killer's team owns the active unlocked hill, Offensive otherwise.
    pub fn kill_bonus(&self, killer: Team, killer_feet: [f32; 3], victim_feet: [f32; 3]) -> Option<ObjectiveBonus> {
        if !matches!(self.stage, Stage::Active { .. }) { return None; }
        let hill = &self.data.hills[self.current];
        if !inside(hill, victim_feet) && !inside(hill, killer_feet) { return None; }
        Some(if self.state.owner == Some(killer) { ObjectiveBonus::Defensive } else { ObjectiveBonus::Offensive })
    }

    /// Advances the rotation timer, hill lock/preview state, capture/contest state and scoring.
    pub fn tick(&mut self, now: Instant, soldiers: &[(usize, Team, [f32; 3])]) -> Update {
        let mut update = Update::default();
        let elapsed = self.last_tick.replace(now).map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        let lock = Duration::from_millis(self.rules.lock_ms);
        let rotation = Duration::from_millis(self.rules.rotation_ms);
        let preview_at = rotation.saturating_sub(lock);

        match self.stage {
            Stage::Idle => return update,
            Stage::OpeningLock { elapsed: mut locked } => {
                locked += elapsed;
                if locked >= lock {
                    let over = locked - lock;
                    self.stage = Stage::Active { elapsed: over, previewing: over >= preview_at };
                    self.dirty = true;
                    update.timer_changed = true;
                } else {
                    self.stage = Stage::OpeningLock { elapsed: locked };
                    update.points_changed = std::mem::take(&mut self.dirty);
                    return update;
                }
            }
            Stage::Active { elapsed: mut active, mut previewing } => {
                active += elapsed;
                if active >= rotation {
                    while active >= rotation {
                        active -= rotation;
                        self.current = (self.current + 1) % self.data.hills.len();
                    }
                    self.state = HillState::default();
                    self.contesting.clear();
                    self.score_timer = Duration::ZERO;
                    self.stage = Stage::Active { elapsed: active, previewing: active >= preview_at };
                    self.dirty = true;
                    update.rotated = Some(self.current);
                    update.timer_changed = true;
                } else {
                    if !previewing && active >= preview_at {
                        previewing = true;
                        self.dirty = true;
                    }
                    self.stage = Stage::Active { elapsed: active, previewing };
                }
            }
        }

        // Current hill is active and unlocked: evaluate occupancy.
        let hill = &self.data.hills[self.current];
        let on_point: Vec<(usize, Team)> = soldiers.iter()
            .filter(|(_, _, feet)| inside(hill, *feet))
            .map(|&(conn, team, _)| (conn, team))
            .collect();
        self.contesting.retain(|conn| on_point.iter().any(|(on, _)| on == conn));
        self.contest_time.retain(|conn, _| on_point.iter().any(|(on, _)| on == conn));

        let count = |team| on_point.iter().filter(|(_, t)| *t == team).count();
        let (alpha, bravo) = (count(Team::Alpha), count(Team::Bravo));
        let before = self.state;
        match (alpha, bravo) {
            (0, 0) => {
                // `myDecayWhenUnoccupied` with `myDecayPercent` 2.0 decays immediately to neutral.
                self.state = HillState::default();
                self.contesting.clear();
                self.contest_time.clear();
                self.score_timer = Duration::ZERO;
            }
            (a, b) if a > 0 && b > 0 => {
                self.state.contested = true;
                for &(conn, _) in &on_point {
                    if self.contesting.insert(conn) {
                        update.events.push((conn, Kind::Contesting, element(self.current)));
                    }
                    let timer = self.contest_time.entry(conn).or_default();
                    *timer += elapsed;
                    while *timer >= Duration::from_secs(1) {
                        *timer -= Duration::from_secs(1);
                        update.contesting_seconds.push(conn);
                    }
                }
            }
            _ => {
                let team = if alpha > 0 { Team::Alpha } else { Team::Bravo };
                self.state.contested = false;
                self.contesting.clear();
                self.contest_time.clear();
                if self.state.owner != Some(team) {
                    // `myPerAgentCapturePercent` 2.0 captures immediately.
                    self.state.owner = Some(team);
                    self.state.holder = Some(team);
                    self.state.progress = 1.;
                    self.score_timer = Duration::ZERO;
                    update.captured = Some((self.current, team));
                    for &(conn, on_team) in &on_point {
                        if on_team == team { update.events.push((conn, Kind::Captured, element(self.current))); }
                    }
                }
                let interval = Duration::from_millis(self.rules.score_ms);
                self.score_timer += elapsed;
                while self.score_timer >= interval {
                    self.score_timer -= interval;
                    update.score[team as usize] += 1;
                    for &(conn, on_team) in &on_point {
                        if on_team == team { update.events.push((conn, Kind::Capturing, element(self.current))); }
                    }
                }
            }
        }
        if self.state != before { self.dirty = true; }
        // `scr_pvp_hdp` pauses the match timer while the unlocked hill is owned and uncontested.
        update.pause_match_timer = self.state.owner.is_some() && !self.state.contested;
        update.points_changed = std::mem::take(&mut self.dirty);
        update
    }

    pub fn ids(&self) -> Vec<Id> {
        let mut ids = vec![Id::NULL];
        for (index, hill) in self.data.hills.iter().enumerate() {
            ids.extend([element(index), hill.volume]);
        }
        ids
    }

    pub fn points(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        self.write_points(&mut w);
        w.into_message(build.events.object_state)
    }

    /// Secondary countdown timer (S3 487, `OrganizedPvP:GetPvPSecondaryTimerInfo`): lock countdown at match start, then
    /// each hill's remaining rotation time.
    pub fn secondary_timer(&self, build: &Build) -> Vec<u8> {
        let Some(opcode) = build.events.game_mode_secondary_timer else { return Vec::new() };
        let Some((duration, remaining)) = self.timer_state() else { return Vec::new() };
        let mut w = Writer::default();
        write_secondary_timer(&mut w, duration, remaining, false);
        w.into_message(opcode)
    }

    fn timer_state(&self) -> Option<(Duration, Duration)> {
        match self.stage {
            Stage::Idle => None,
            Stage::OpeningLock { elapsed } => {
                let total = Duration::from_millis(self.rules.lock_ms);
                Some((total, total.saturating_sub(elapsed)))
            }
            Stage::Active { elapsed, .. } => {
                let total = Duration::from_millis(self.rules.rotation_ms);
                Some((total, total.saturating_sub(elapsed)))
            }
        }
    }

    fn write_points(&self, w: &mut Writer<'_>) {
        let next = (self.current + 1) % self.data.hills.len();
        w.int(0);
        w.uint(CAPTURE_POINTS);
        w.uint(u32::try_from(self.data.hills.len()).expect("hill count"));
        for (index, hill) in self.data.hills.iter().enumerate() {
            let (active, locked, state) = match self.stage {
                Stage::Idle => (false, false, HillState::default()),
                Stage::OpeningLock { .. } if index == self.current => (true, true, HillState::default()),
                Stage::Active { .. } if index == self.current => (true, false, self.state),
                Stage::Active { previewing: true, .. } if index == next => (true, true, HillState::default()),
                _ => (false, false, HillState::default()),
            };
            let centre = polygon_centre(&hill.polygon);
            w.id(element(index));
            w.id(hill.volume);
            for value in [centre[0], hill.floor, centre[1]] { w.float(value); }
            w.boolean(active);
            w.int(team::native(state.owner));
            w.int(team::native(None));
            // Both teams may capture.
            w.uint(12);
            w.raw(&[0b11, 0]);
            w.boolean(locked);
            w.boolean(state.contested);
            w.float(state.progress);
            w.int(OCCUPY_LABEL);
            w.int(0);
            w.int(team::native(None));
            w.int(team::native(state.holder));
            w.int(if state.contested { CONTESTED } else { 0 });
            w.int(1);
        }
        w.boolean(false);
    }
}

/// Event 487 (`sub_7FF72D6BB760`): Timer(duration_ms, remaining_ms, paused) followed by initial_duration_ms.
fn write_secondary_timer(w: &mut Writer<'_>, duration: Duration, remaining: Duration, paused: bool) {
    let total_ms = i64::try_from(duration.as_millis()).expect("secondary timer duration");
    let remaining_ms = i64::try_from(remaining.as_millis()).expect("secondary timer remaining");
    w.i64(total_ms);
    w.i64(remaining_ms);
    w.boolean(paused);
    w.i64(total_ms);
}

fn inside(hill: &OccupyHill, feet: [f32; 3]) -> bool {
    match &hill.box_bounds {
        Some(rows) => [feet, [feet[0], feet[1] + ZONE_BELOW, feet[2]]].into_iter().any(|p| inside_box(rows, p)),
        None => inside_volume(&hill.polygon, hill.floor, hill.height, feet),
    }
}

/// Session-scoped capture element IDs; the volume UID stays the client's lookup key.
fn element(index: usize) -> Id {
    Id { low: 0x7_1000_0000 | index as u64, ..LOCAL_PLAYER }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;

    fn air_space() -> (&'static Data, OccupyRules) {
        let mode = season3().matchmaking.modes.iter().find(|mode| mode.key == "occupy").unwrap();
        let rules = mode.rules.as_ref().unwrap().occupy.unwrap();
        let map = season3().matchmaking.maps.iter().find(|map| map.key == "air-space").unwrap();
        (map.loading.as_ref().unwrap().occupy.as_ref().unwrap(), rules)
    }

    fn feet(hill: &OccupyHill) -> [f32; 3] {
        let spot = volume_anchor(&hill.polygon, hill.floor, hill.height);
        [spot[0], hill.floor, spot[1]]
    }

    fn run(occ: &mut Occupy, now: &mut Instant, ms: u64, soldiers: &[(Team, [f32; 3])]) -> Update {
        let soldiers: Vec<_> = soldiers.iter().enumerate()
            .map(|(index, &(team, feet))| (team as usize * 100 + index, team, feet))
            .collect();
        let mut total = Update::default();
        for _ in 0..ms / 50 {
            *now += Duration::from_millis(50);
            let update = occ.tick(*now, &soldiers);
            if update.captured.is_some() { total.captured = update.captured; }
            if update.rotated.is_some() { total.rotated = update.rotated; }
            total.events.extend(update.events);
            for team in 0..2 { total.score[team] += update.score[team]; }
            total.pause_match_timer = update.pause_match_timer;
            total.points_changed |= update.points_changed;
            total.timer_changed |= update.timer_changed;
        }
        total
    }

    #[test]
    fn opening_hill_locks_for_ten_seconds_then_captures_scores_and_pauses_match_timer() {
        let (data, rules) = air_space();
        let mut occ = Occupy::new(data, rules);
        let mut now = crate::game::time::now();
        let h0 = feet(&data.hills[0]);
        occ.activate(now);

        // During the 10 s opening lock, standing on hill 0 does not capture or score, and the match timer runs.
        let locked = run(&mut occ, &mut now, 9_950, &[(Team::Alpha, h0)]);
        assert_eq!(locked.captured, None);
        assert_eq!(locked.score, [0, 0]);
        assert!(!locked.pause_match_timer);

        // Crossing 10 s unlocks hill 0, resets the secondary timer, captures for Alpha and pauses the match timer.
        let unlocked = run(&mut occ, &mut now, 100, &[(Team::Alpha, h0)]);
        assert!(unlocked.timer_changed);
        assert_eq!(unlocked.captured, Some((0, Team::Alpha)));
        assert!(unlocked.pause_match_timer);

        // Holding with two teammates still scores +1/s, not +2/s.
        let held = run(&mut occ, &mut now, 5_000, &[(Team::Alpha, h0), (Team::Alpha, h0)]);
        assert_eq!(held.score, [5, 0]);
        assert!(held.pause_match_timer);

        // Contesting stops scoring and resumes the match timer; Contesting fires once per soldier per contest.
        let contested = run(&mut occ, &mut now, 3_000, &[(Team::Alpha, h0), (Team::Bravo, h0)]);
        assert_eq!(contested.score, [0, 0]);
        assert!(!contested.pause_match_timer);
        assert_eq!(contested.events.iter().filter(|(_, k, _)| *k == Kind::Contesting).count(), 2);

        // Leaving the hill decays it immediately to neutral and resumes the match timer.
        let empty = run(&mut occ, &mut now, 2_000, &[]);
        assert_eq!(empty.score, [0, 0]);
        assert!(!empty.pause_match_timer);
        assert_eq!(occ.state.owner, None);
    }

    #[test]
    fn next_hill_previews_ten_seconds_before_rotation_then_unlocks_immediately() {
        let (data, rules) = air_space();
        let mut occ = Occupy::new(data, rules);
        let mut now = crate::game::time::now();
        let h0 = feet(&data.hills[0]);
        let h1 = feet(&data.hills[1]);
        occ.activate(now);
        // Pass 10 s opening lock.
        run(&mut occ, &mut now, 10_000, &[]);
        assert_eq!(occ.current_hill(), 0);

        // 49.9 s into active hill: not previewing yet.
        run(&mut occ, &mut now, 49_900, &[(Team::Alpha, h0)]);
        assert!(matches!(occ.stage, Stage::Active { previewing: false, .. }));

        // At 50 s (10 s remaining): hill 1 begins previewing locked while hill 0 still scores.
        let preview = run(&mut occ, &mut now, 150, &[(Team::Alpha, h0)]);
        assert!(preview.points_changed);
        assert!(matches!(occ.stage, Stage::Active { previewing: true, .. }));
        assert_eq!(occ.current_hill(), 0);

        // At 60 s: rotates to hill 1 unlocked immediately, clears old hill, and Bravo can capture hill 1 right away.
        let rotated = run(&mut occ, &mut now, 10_000, &[(Team::Bravo, h1)]);
        assert_eq!(rotated.rotated, Some(1));
        assert!(rotated.timer_changed);
        assert_eq!(occ.current_hill(), 1);
        assert_eq!(rotated.captured, Some((1, Team::Bravo)));
        assert!(rotated.pause_match_timer);
    }

    #[test]
    fn rotation_wraps_back_to_hill_zero_and_updates_respawn_sectors() {
        let (data, rules) = air_space();
        let mut occ = Occupy::new(data, rules);
        let mut now = crate::game::time::now();
        occ.activate(now);
        run(&mut occ, &mut now, 10_000, &[]);
        let s0 = occ.respawn_sectors().to_vec();
        run(&mut occ, &mut now, 60_000, &[]);
        assert_eq!(occ.current_hill(), 1);
        assert_ne!(occ.respawn_sectors(), s0.as_slice());
        // Four more rotations return to hill 0 (5 hills total).
        run(&mut occ, &mut now, 4 * 60_000, &[]);
        assert_eq!(occ.current_hill(), 0);
        assert_eq!(occ.respawn_sectors(), s0.as_slice());
    }
}
