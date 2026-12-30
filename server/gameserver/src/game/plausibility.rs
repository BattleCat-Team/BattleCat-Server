//! Server limits on what a client reports about its own shots and movement.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::build::{CombatBonus, WeaponCombat};
use crate::wire::Id;

/// The weapon cadence a client may exceed, for timing and rounding.
const RATE_TOLERANCE: f32 = 1.15;
/// Rounds that may arrive together after batching or network jitter.
const BURST_ROUNDS: f32 = 3.;
/// The longest pause in a player's inputs after which the rounds fired during it may arrive together
/// (production stalls of about 1.1 s; older rounds hit nothing past the rewind limit anyway).
pub const MAX_INPUT_PAUSE_MS: u64 = 2000;
/// Horizontal speed no movement exceeds for long (server policy, above sprinting and sliding).
const MAX_SPEED: f32 = 10.;
/// Horizontal distance that may arrive together; a longer jump is a teleport.
const MAX_STRIDE: f32 = 10.;
/// How long reports from before a placement may keep arriving. A client that is still elsewhere by then stays there.
const STALE_LIMIT_MS: u64 = 5000;
/// Action fields per second that other players receive from one player, and how many may arrive together. The fastest
/// shotgun stays far below it, also when a stall holds back two seconds of its fire.
const RELAY_FIELDS: f32 = 30_000.;
/// After implausible movement, the player's shots count again after this time.
pub const SUSPECT_MS: u64 = 2000;
/// How far a trail reaches back: past the rewind limit, to tell hits refused for it.
const TRAIL_MS: u64 = 1000;
/// Bounds a trail even when a client reports positions faster than its tick.
const TRAIL_CAPACITY: usize = 128;
/// How far a shooter's view of the other players lags behind the server beyond the round trip: the
/// server tick, the client's interpolation and its frame. An estimate; `player-damaged` logs the rewind
/// each hit matched.
const VIEW_DELAY_MS: u64 = 150;
/// Least allowance for network jitter on top of the measured round trip.
const JITTER_FLOOR_MS: u64 = 50;
/// Input arrivals are compared over this time; their spread is the connection's jitter.
const ARRIVAL_WINDOW_MS: u64 = 1000;
/// No hit is rewound further when lag compensation is off; a hit that matches only older positions is refused as "rewind-limit".
pub const REWIND_LIMIT_MS: u64 = 300;
/// Maximum rewind for server-side lag compensation (covers higher-latency / tunnelled players).
pub const LAG_COMP_LIMIT_MS: u64 = 500;
/// Estimated client interpolation + server tick delay used as the target rewind baseline.
pub const LAG_COMP_VIEW_DELAY_MS: u64 = 100;
/// A shot arrives together with the shooter's newest positions; this covers batching and reordering.
pub const SHOOTER_WINDOW_MS: u64 = 150;

/// How long after its shooter's death a round may still have been fired to hit a bot. The shooter sees the
/// death only after the way to its client, and rounds it fires until then look like hits. Real players are
/// hit only by rounds fired before the death, so nobody who won a fight dies to a slow connection.
const LATE_ROUND_BOT_MS: i64 = 200;
/// Rounds that arrive later than this after their shooter's death hit nothing.
pub const LATE_ROUND_LIMIT_MS: u64 = 500;

/// Whether a round fired `fired_ms` after its shooter's death (negative: before it) still hits.
pub fn late_round_hits(fired_ms: i64, victim_is_bot: bool) -> bool {
    fired_ms <= if victim_is_bot { LATE_ROUND_BOT_MS } else { 0 }
}

/// What the server does with a player hit its checks refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitChecks {
    /// The hit deals no damage.
    Block,
    /// The hit counts; the log and the panel record the refusal, to tune the checks.
    Log,
}

/// How long ago a shooter may have seen the positions its hits are checked against, from its round trip
/// and jitter in milliseconds.
pub fn rewind(rtt: u64, jitter: u64) -> u64 {
    rtt + VIEW_DELAY_MS + jitter.max(JITTER_FLOOR_MS)
}

/// Estimated target rewind and upper rewind bound (in ms) for lag-compensated combat checks.
pub fn lag_comp_window(rtt: u64, jitter: u64) -> (u64, u64) {
    let target = (rtt + LAG_COMP_VIEW_DELAY_MS).min(LAG_COMP_LIMIT_MS);
    let max = (rtt + VIEW_DELAY_MS + jitter.max(JITTER_FLOOR_MS)).min(LAG_COMP_LIMIT_MS).max(target);
    (target, max)
}

/// A connection's smoothed round trip in milliseconds, shared between the session that samples the
/// transport and the world that rewinds the player's hits.
#[derive(Debug, Default)]
pub struct Latency {
    rtt: AtomicU64,
}

impl Latency {
    /// At least 1 ms: a zero stands for no sample yet, and on the scoreboard for a bot.
    pub fn sample(&self, rtt: Duration) {
        self.rtt.store((rtt.as_millis() as u64).max(1), Ordering::Relaxed);
    }

    pub fn rtt(&self) -> u64 {
        self.rtt.load(Ordering::Relaxed)
    }
}

/// When a player's inputs arrive against the client's input clock (milliseconds). The transport's
/// round trip is smoothed; the spread of these arrivals shows every delay spike on the way in.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Arrivals {
    /// Session time of each arrival and how much later than its input time it came, in one clock epoch.
    samples: std::collections::VecDeque<(u64, i64)>,
    input: i64,
}

impl Arrivals {
    pub fn record(&mut self, at: u64, input: i64) {
        // A rebased input clock starts a new epoch.
        if input < self.input { self.samples.clear(); }
        self.input = input;
        if self.samples.len() == TRAIL_CAPACITY { self.samples.pop_front(); }
        self.samples.push_back((at, at as i64 - input));
        while self.samples.front().is_some_and(|&(time, _)| at.saturating_sub(time) > ARRIVAL_WINDOW_MS) {
            self.samples.pop_front();
        }
    }

    /// An input that newer ones overtook because it was held up for `held` milliseconds: a delay spike like any other.
    pub fn record_held(&mut self, at: u64, held: u64) {
        if self.samples.len() == TRAIL_CAPACITY { self.samples.pop_front(); }
        self.samples.push_back((at, at as i64 - self.input + held as i64));
    }

    /// When an input of the client's clock `input` would have arrived without a delay spike: the session
    /// time of the fastest arrival in the last second, moved to that input.
    pub fn undelayed(&self, input: i64) -> Option<i64> {
        self.samples.iter().map(|&(_, late)| late).min().map(|late| input + late)
    }

    /// The spread of the arrivals in the last second.
    pub fn jitter(&self) -> u64 {
        let lateness = self.samples.iter().map(|&(_, late)| late);
        lateness.clone().max().zip(lateness.min()).map_or(0, |(latest, earliest)| latest.abs_diff(earliest))
    }
}

/// A timestamped player pose snapshot used for lag-compensated hit, passthrough and melee checks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PoseSample {
    pub at: u64,
    pub position: [f32; 3],
    pub heading: f32,
    pub crouched: bool,
    pub shield: Option<Id>,
}

fn lerp_vec3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn lerp_angle(a: f32, b: f32, t: f32) -> f32 {
    let mut diff = (b - a + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    if diff < -std::f32::consts::PI { diff += std::f32::consts::TAU; }
    a + diff * t
}

fn interpolate_pose(a: PoseSample, b: PoseSample, t: f32) -> PoseSample {
    let t = t.clamp(0., 1.);
    let at = a.at + ((b.at.saturating_sub(a.at) as f32) * t).round() as u64;
    PoseSample {
        at,
        position: lerp_vec3(a.position, b.position, t),
        heading: lerp_angle(a.heading, b.heading, t),
        crouched: if t < 0.5 { a.crouched } else { b.crouched },
        shield: if t < 0.5 { a.shield } else { b.shield },
    }
}

/// A player's recent poses in the server's session time, for lag-compensated combat checks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Trail {
    samples: std::collections::VecDeque<PoseSample>,
}

impl Trail {
    #[cfg(test)]
    pub fn record(&mut self, at: u64, position: [f32; 3]) {
        self.record_pose(PoseSample { at, position, heading: 0., crouched: false, shield: None });
    }

    pub fn record_pose(&mut self, sample: PoseSample) {
        if self.samples.len() == TRAIL_CAPACITY { self.samples.pop_front(); }
        self.samples.push_back(sample);
        while self.samples.front().is_some_and(|oldest| sample.at.saturating_sub(oldest.at) > TRAIL_MS) {
            self.samples.pop_front();
        }
    }

    /// A placement: the player was nowhere else since.
    pub fn clear(&mut self) {
        self.samples.clear();
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn span_ms(&self, _now: u64) -> u64 {
        self.samples.back().zip(self.samples.front()).map_or(0, |(newest, oldest)| newest.at.saturating_sub(oldest.at))
    }

    /// The recorded positions with their age at `now`.
    pub fn aged(&self, now: u64) -> impl Iterator<Item = (u64, [f32; 3])> + '_ {
        self.samples.iter().map(move |sample| (now.saturating_sub(sample.at), sample.position))
    }

    /// Linearly interpolates the player's pose `rewind_ms` before `now`, falling back to `current`.
    pub fn sample_at(&self, now: u64, rewind_ms: u64, current: PoseSample) -> PoseSample {
        let target = now.saturating_sub(rewind_ms);
        if self.samples.is_empty() {
            return PoseSample { at: target, ..current };
        }
        let newest = *self.samples.back().expect("non-empty");
        if target >= newest.at {
            if now <= newest.at { return newest; }
            let t = (target.saturating_sub(newest.at)) as f32 / (now.saturating_sub(newest.at)).max(1) as f32;
            return interpolate_pose(newest, PoseSample { at: now, ..current }, t);
        }
        let oldest = *self.samples.front().expect("non-empty");
        if target <= oldest.at {
            return oldest;
        }
        for index in 1..self.samples.len() {
            let a = self.samples[index - 1];
            let b = self.samples[index];
            if target >= a.at && target <= b.at {
                let span = b.at.saturating_sub(a.at);
                if span == 0 { return b; }
                let t = (target.saturating_sub(a.at)) as f32 / span as f32;
                return interpolate_pose(a, b, t);
            }
        }
        newest
    }

    /// Finds the interpolated pose within `0..=limit_ms` of `now` whose position is closest to `point`.
    /// Evaluates every continuous linear segment between consecutive snapshots (and the newest -> `current` segment).
    pub fn closest_interpolated(&self, now: u64, current: PoseSample, point: [f32; 3], limit_ms: u64) -> (u64, PoseSample, f32) {
        let dist = |a: [f32; 3], b: [f32; 3]| -> f32 {
            ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
        };
        let mut best = (0u64, PoseSample { at: now, ..current }, dist(current.position, point));
        let mut consider = |a: PoseSample, b: PoseSample| {
            let age_a = now.saturating_sub(a.at);
            let age_b = now.saturating_sub(b.at);
            if age_b > limit_ms && age_a > limit_ms { return; }
            // Clamp the segment to `[now - limit_ms, now]`.
            let cutoff = now.saturating_sub(limit_ms);
            let a = if a.at < cutoff && b.at > a.at {
                let t = (cutoff.saturating_sub(a.at)) as f32 / (b.at.saturating_sub(a.at)) as f32;
                interpolate_pose(a, b, t)
            } else { a };
            if now.saturating_sub(a.at) > limit_ms { return; }
            let ab = [b.position[0] - a.position[0], b.position[1] - a.position[1], b.position[2] - a.position[2]];
            let len_sq = ab[0] * ab[0] + ab[1] * ab[1] + ab[2] * ab[2];
            let t = if len_sq > 1e-6 {
                (((point[0] - a.position[0]) * ab[0] + (point[1] - a.position[1]) * ab[1] + (point[2] - a.position[2]) * ab[2]) / len_sq).clamp(0., 1.)
            } else { 1. };
            let pose = interpolate_pose(a, b, t);
            let d = dist(pose.position, point);
            if d < best.2 {
                best = (now.saturating_sub(pose.at), pose, d);
            }
        };
        for index in 1..self.samples.len() {
            consider(self.samples[index - 1], self.samples[index]);
        }
        if let Some(&last) = self.samples.back() {
            consider(last, PoseSample { at: now, ..current });
        }
        best
    }
}

/// Per-player netcode diagnostics collected over each 1-second window when `NetcodeDebug=true`.
#[derive(Debug, Default, Clone)]
pub struct NetcodeStats {
    pub input_batches: u32,
    pub relayed_batches: u32,
    pub last_input_at: Option<u64>,
    pub max_gap_ms: u64,
    pub last_seq: Option<i32>,
    pub max_seq_gap: i32,
}

impl NetcodeStats {
    /// Records an input batch arrival; returns `(gap_ms, seq_gap)` when a spike exceeds thresholds.
    pub fn observe_input(&mut self, at: u64, seq: Option<i32>) -> Option<(u64, i32)> {
        self.input_batches += 1;
        let gap = self.last_input_at.map_or(0, |prev| at.saturating_sub(prev));
        self.last_input_at = Some(at);
        if gap > self.max_gap_ms { self.max_gap_ms = gap; }
        let seq_gap = match (self.last_seq, seq) {
            (Some(prev), Some(curr)) if curr > prev => curr - prev,
            _ => 0,
        };
        if let Some(curr) = seq { self.last_seq = Some(curr); }
        if seq_gap > self.max_seq_gap { self.max_seq_gap = seq_gap; }
        (gap > 160 || seq_gap > 3).then_some((gap, seq_gap))
    }

    pub fn observe_relay(&mut self) {
        self.relayed_batches += 1;
    }

    pub fn take_window(&mut self) -> (u32, u32, u64, i32) {
        let out = (self.input_batches, self.relayed_batches, self.max_gap_ms, self.max_seq_gap);
        self.input_batches = 0;
        self.relayed_batches = 0;
        self.max_gap_ms = 0;
        self.max_seq_gap = 0;
        out
    }
}

/// Rounds a player can fire: the budget refills at the weapon's cadence (its burst cadence for burst
/// weapons) and holds a few rounds. When the player's inputs stall, the client keeps firing and sends the
/// held-up rounds together once the connection recovers, so after a pause in its inputs the budget holds
/// the rounds of that pause for as long again. Refilling still follows server time.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ShotBudget {
    rounds: f32,
    at: u64,
    /// When the player's latest input arrived, and until when the rounds of a pause may still arrive.
    arrived: u64,
    held_until: u64,
}

impl ShotBudget {
    /// An input batch with a new record arrived at `now`.
    pub fn arrive(&mut self, now: u64) {
        if self.arrived > 0 { self.hold(now, now.saturating_sub(self.arrived)); }
        self.arrived = now;
    }

    /// Rounds that arrive from `now` on were held up for `pause` milliseconds.
    pub fn hold(&mut self, now: u64, pause: u64) {
        self.held_until = self.held_until.max(now + pause.min(MAX_INPUT_PAUSE_MS));
    }

    /// Takes `rounds` that arrived at `now`; false when the weapon cannot fire that fast.
    pub fn take(&mut self, weapon: &WeaponCombat, bonus: CombatBonus, rounds: i32, now: u64) -> bool {
        let per_minute = weapon.rpm.max(weapon.burst_rpm) * (1. + bonus.rpm.max(0.)) * RATE_TOLERANCE;
        let elapsed = now.saturating_sub(self.at) as f32 / 60_000.;
        let held = self.held_until.saturating_sub(now) as f32 / 60_000.;
        self.rounds = (self.rounds + elapsed * per_minute).min(BURST_ROUNDS + held * per_minute);
        self.at = now;
        let rounds = rounds as f32;
        if rounds > self.rounds { return false; }
        self.rounds -= rounds;
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Movement {
    Plausible,
    /// Reported before the client applied the server's placement; neither applied nor counted.
    Stale,
    Implausible,
}

/// Horizontal distance a player can cover: refills at `MAX_SPEED` and holds `MAX_STRIDE`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovementBudget {
    metres: f32,
    at: u64,
    placed: bool,
    /// When the first stale report since the placement arrived.
    stale_since: Option<u64>,
    /// Distance a server-approved teleport lets the next reports cover.
    granted: f32,
}

impl Default for MovementBudget {
    fn default() -> Self {
        Self { metres: MAX_STRIDE, at: 0, placed: false, stale_since: None, granted: 0. }
    }
}

impl MovementBudget {
    /// The server placed the player. Records already in flight still carry the old position, so
    /// positions farther than a stride from the placement are stale until one arrives near it or their time is up.
    pub fn place(&mut self) {
        self.placed = true;
        self.stale_since = None;
    }

    /// A teleport the server approved: the next reports may cover `metres` more.
    pub fn grant(&mut self, metres: f32) { self.granted += metres; }

    /// Spends the horizontal distance between two reported positions at `now`.
    pub fn spend(&mut self, from: [f32; 3], to: [f32; 3], now: u64) -> Movement {
        let distance = (to[0] - from[0]).hypot(to[2] - from[2]);
        if self.placed {
            if distance > MAX_STRIDE && now.saturating_sub(*self.stale_since.get_or_insert(now)) < STALE_LIMIT_MS { return Movement::Stale; }
            self.placed = false;
        }
        let elapsed = now.saturating_sub(self.at) as f32 / 1000.;
        self.metres = (self.metres + elapsed * MAX_SPEED).min(MAX_STRIDE) + std::mem::take(&mut self.granted);
        self.at = now;
        if distance > self.metres {
            self.metres = 0.;
            return Movement::Implausible;
        }
        self.metres -= distance;
        Movement::Plausible
    }
}

/// What a player's actions may cost the others: refills at `RELAY_FIELDS` and holds one second of it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RelayBudget {
    fields: f32,
    at: u64,
}

impl Default for RelayBudget {
    fn default() -> Self { Self { fields: RELAY_FIELDS, at: 0 } }
}

impl RelayBudget {
    /// Takes an action of `fields` at `now`; false when it is too large to pass on.
    pub fn take(&mut self, fields: usize, now: u64) -> bool {
        self.fields = (self.fields + now.saturating_sub(self.at) as f32 / 1000. * RELAY_FIELDS).min(RELAY_FIELDS);
        self.at = now;
        let fields = fields as f32;
        if fields > self.fields { return false; }
        self.fields -= fields;
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn late_rounds_hit_bots_generously_and_players_only_when_fired_before_the_death() {
        use super::late_round_hits;
        for (fired, bot, player) in [(-50, true, true), (0, true, true), (1, true, false), (117, true, false), (200, true, false), (201, false, false)] {
            assert_eq!((late_round_hits(fired, true), late_round_hits(fired, false)), (bot, player), "{fired} ms");
        }
        // Inputs arrive 80 ms late, then a lost packet holds two of them back.
        let mut arrivals = super::Arrivals::default();
        assert_eq!(arrivals.undelayed(0), None);
        for (at, input) in [(1080, 0), (1113, 33), (1300, 66), (1300, 99)] { arrivals.record(at, input); }
        assert_eq!(arrivals.undelayed(66), Some(1146));
    }

    use super::*;

    fn weapon(rpm: f32, burst_rpm: f32) -> WeaponCombat {
        WeaponCombat { damage: [10.; 3], ranges: [10., 20., 30.], multipliers: [1.; 13], bullets_per_round: 1, rpm, burst_rpm, rounds_per_burst: 0, reload_ms: None, empty_reload_ms: None, hip_fire: None, flinch: None, max_range: None, penetrates_soldiers: false }
    }

    #[test]
    fn trails_keep_a_second_of_positions_until_a_placement() {
        let mut trail = Trail::default();
        for at in (0..=2000).step_by(100) { trail.record(at, [at as f32, 0., 0.]); }
        let aged: Vec<_> = trail.aged(2050).map(|(age, at)| (age, at[0] as u64)).collect();
        assert_eq!(aged.first(), Some(&(1050, 1000)));
        assert_eq!(aged.last(), Some(&(50, 2000)));
        trail.clear();
        assert_eq!(trail.aged(2000).count(), 0, "a respawn forgets where the player was before");
    }

    #[test]
    fn hits_are_rewound_by_the_round_trip_the_view_delay_and_the_jitter() {
        assert_eq!(rewind(0, 0), VIEW_DELAY_MS + JITTER_FLOOR_MS, "a local player still sees the others late");
        assert_eq!(rewind(100, 10), 100 + VIEW_DELAY_MS + JITTER_FLOOR_MS);
        assert_eq!(rewind(100, 80), 100 + VIEW_DELAY_MS + 80);
    }

    #[test]
    fn input_arrivals_give_the_jitter_of_the_last_second() {
        let mut arrivals = Arrivals::default();
        let steady = |arrivals: &mut Arrivals, from: i64, count: i64| {
            for input in (0..count).map(|frame| from + frame * 33) { arrivals.record(input as u64 + 5000, input); }
        };
        steady(&mut arrivals, 100, 30);
        assert_eq!(arrivals.jitter(), 0);
        arrivals.record(100 + 30 * 33 + 5080, 100 + 30 * 33);
        assert_eq!(arrivals.jitter(), 80, "one late input counts at once");
        steady(&mut arrivals, 100 + 31 * 33, 40);
        assert_eq!(arrivals.jitter(), 0, "a second later it is forgotten");
        arrivals.record(9000, 20);
        assert_eq!(arrivals.jitter(), 0, "a rebased input clock starts over");
    }

    #[test]
    fn rounds_follow_the_weapon_cadence_with_a_small_burst() {
        let rifle = weapon(600., 0.);
        let mut budget = ShotBudget::default();
        // A full budget takes three rounds at once, then one round per cadence interval (100 ms).
        assert!((0..3).all(|_| budget.take(&rifle, CombatBonus::default(), 1, 10_000)));
        assert!(!budget.take(&rifle, CombatBonus::default(), 1, 10_000));
        assert!(budget.take(&rifle, CombatBonus::default(), 1, 10_100));
        assert!(!budget.take(&rifle, CombatBonus::default(), 1, 10_150));
        // Sustained fire at twice the cadence fails.
        let mut budget = ShotBudget::default();
        let fired = (0..100).filter(|shot| budget.take(&rifle, CombatBonus::default(), 1, 20_000 + shot * 50)).count();
        assert!((55..=62).contains(&fired), "{fired}");
        // A burst weapon fires at its burst cadence; attachment bonuses raise the cadence.
        let burst = weapon(275., 1000.);
        let mut budget = ShotBudget::default();
        assert!((0..30).all(|shot| budget.take(&burst, CombatBonus::default(), 1, 30_000 + shot * 60)));
        let fast = CombatBonus { rpm: 0.5, ..CombatBonus::default() };
        let mut budget = ShotBudget::default();
        assert!((0..30).all(|shot| budget.take(&rifle, fast, 1, 40_000 + shot * 70)));
    }

    #[test]
    fn rounds_held_up_by_an_input_stall_arrive_together() {
        // 725 rpm (as the M4A1) with inputs every 33 ms, then a 1.1 s stall: the client sends the 13 rounds it
        // fired meanwhile at once.
        let rifle = weapon(725., 0.);
        let mut budget = ShotBudget::default();
        let mut now = 10_000;
        for shot in 0..60 {
            now = 10_000 + shot * 83;
            budget.arrive(now);
            assert!(budget.take(&rifle, CombatBonus::default(), 1, now));
        }
        now += 1100;
        budget.arrive(now);
        assert!((0..13).all(|_| budget.take(&rifle, CombatBonus::default(), 1, now)));
        // The pause holds its rounds at the tolerated cadence on top of the small burst: 3 + 1.1 s × 834 rpm.
        assert!(!budget.take(&rifle, CombatBonus::default(), 6, now), "but no more than the pause held");
        // Without a pause in the inputs, rounds may not bunch up beyond the small burst.
        let mut budget = ShotBudget::default();
        for step in 0..=60 { budget.arrive(20_000 + step * 33); }
        let now = 20_000 + 60 * 33;
        assert_eq!((0..10).filter(|_| budget.take(&rifle, CombatBonus::default(), 1, now)).count(), 3);
        // The allowance of a pause runs out as long again after it.
        let mut budget = ShotBudget::default();
        budget.arrive(30_000);
        budget.arrive(31_000);
        for step in 1..=40 { budget.arrive(31_000 + step * 33); }
        let now = 31_000 + 40 * 33;
        assert_eq!((0..10).filter(|_| budget.take(&rifle, CombatBonus::default(), 1, now)).count(), 3);
    }

    #[test]
    fn movement_beyond_running_speed_or_a_teleport_is_implausible() {
        let mut budget = MovementBudget::default();
        let mut at = [0.; 3];
        // Sprinting at 8 m/s for ten seconds, reported every 50 ms.
        for step in 1..=200 {
            let next = [at[0] + 0.4, at[1], at[2]];
            assert_eq!(budget.spend(at, next, step * 50), Movement::Plausible, "step {step}");
            at = next;
        }
        // Falling does not count; a 30 m jump does.
        assert_eq!(budget.spend(at, [at[0], at[1] - 40., at[2]], 10_100), Movement::Plausible);
        assert_eq!(budget.spend(at, [at[0] + 30., at[1], at[2]], 10_150), Movement::Implausible);
        // Moving at 15 m/s exhausts the budget within seconds.
        let mut budget = MovementBudget::default();
        let flagged = (1..=60).any(|step| budget.spend([0.; 3], [0.75, 0., 0.], step * 50) == Movement::Implausible);
        assert!(flagged);
    }

    #[test]
    fn positions_reported_before_a_far_server_placement_are_stale() {
        let mut budget = MovementBudget::default();
        let spawn = [100., 0., 0.];
        budget.place();
        // Records in flight still name the death position; the first one at the spawn settles it.
        assert_eq!(budget.spend(spawn, [0.; 3], 1000), Movement::Stale);
        assert_eq!(budget.spend(spawn, [0.5, 0., 0.], 1010), Movement::Stale);
        assert_eq!(budget.spend(spawn, [100.2, 0., 0.], 1020), Movement::Plausible);
        assert_eq!(budget.spend([100.2, 0., 0.], [130., 0., 0.], 1070), Movement::Implausible);
    }

    #[test]
    fn a_client_that_ignores_its_placement_is_followed_again_after_a_while() {
        let mut budget = MovementBudget::default();
        let (spawn, elsewhere) = ([100., 0., 0.], [160., 0., 0.]);
        for round in [0, 60_000] {
            budget.place();
            assert_eq!(budget.spend(spawn, elsewhere, round + 1000), Movement::Stale);
            assert_eq!(budget.spend(spawn, elsewhere, round + 999 + STALE_LIMIT_MS), Movement::Stale);
            assert_eq!(budget.spend(spawn, elsewhere, round + 1000 + STALE_LIMIT_MS), Movement::Implausible);
            assert_eq!(budget.spend(elsewhere, [160.2, 0., 0.], round + 1033 + STALE_LIMIT_MS), Movement::Plausible);
        }
        // A silent connection does not use up the time: only reports from elsewhere do.
        budget.place();
        assert_eq!(budget.spend(spawn, elsewhere, 200_000), Movement::Stale);
    }

    #[test]
    fn trail_interpolates_poses_and_projects_onto_segments_for_lag_compensation() {
        let mut trail = Trail::default();
        trail.record_pose(PoseSample { at: 1000, position: [0., 0., 0.], heading: 0., crouched: false, shield: None });
        trail.record_pose(PoseSample { at: 1100, position: [10., 0., 0.], heading: 1.0, crouched: true, shield: None });
        let current = PoseSample { at: 1200, position: [20., 0., 0.], heading: 2.0, crouched: true, shield: None };
        let mid = trail.sample_at(1200, 150, current);
        assert!((mid.position[0] - 5.0).abs() < 1e-3, "interpolated midpoint x={}", mid.position[0]);
        assert!((mid.heading - 0.5).abs() < 1e-3);
        let (age, pose, dist) = trail.closest_interpolated(1200, current, [7.5, 0., 0.], 300);
        assert!(dist < 1e-3, "projected directly onto moving segment: dist={dist}");
        assert!((age as i64 - 125).abs() <= 1, "age={age}");
        assert!((pose.position[0] - 7.5).abs() < 1e-2);
        // A point older than the rewind cap is clamped at the cap.
        let (_, _, far) = trail.closest_interpolated(1200, current, [0., 0., 0.], 100);
        assert!((far - 10.0).abs() < 1e-2, "clamped at 100ms rewind (x=10): far={far}");
    }

    #[test]
    fn netcode_stats_track_window_and_flag_spikes() {
        let mut stats = NetcodeStats::default();
        assert_eq!(stats.observe_input(1000, Some(1)), None);
        assert_eq!(stats.observe_input(1033, Some(2)), None);
        assert_eq!(stats.observe_input(1140, Some(3)), None);
        assert_eq!(stats.observe_input(1310, Some(4)), Some((170, 1)));
        assert_eq!(stats.observe_input(1340, Some(11)), Some((30, 7)));
        stats.observe_relay();
        assert_eq!(stats.take_window(), (5, 1, 170, 7));
        assert_eq!(stats.take_window(), (0, 0, 0, 0));
    }
}
