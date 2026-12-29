//! How a player fires and moves over a match, for the session log. It shows sustained behaviour that stays
//! below the limits in `plausibility`. What stands out becomes a flag for the host, which blocks nobody. Only what no
//! honest soldier can do locks a player's damage for a while (`Conduct::locked`), if the host lets it.

use std::collections::HashMap;

use serde_json::json;

use crate::build::{CombatBonus, WeaponCombat};
use crate::wire::Id;

/// Shorter strings of fire say little about the cadence, as inputs carry whole frames.
const STRING_ROUNDS: i32 = 10;
/// A gap of this many cadence intervals ends a string of fire.
const STRING_GAP: f32 = 2.;
/// Speed is averaged over this time, so that dashes and slides do not stand out.
const STRETCH_MS: i64 = 2000;
/// Speeds are counted in steps of 0.5 m/s; the last one holds everything faster.
const SPEEDS_PER_METRE: f32 = 2.;
const SPEED_STEPS: usize = 24;
pub const FOOTING_INTERVAL_MS: u64 = 250;
/// Longer than any jump; falls and map objects missing from the collision can still take longer.
const LONG_AIRBORNE_MS: u64 = 3000;
/// Jump pads carry a player about 7 m above the footing's reach; nothing else lifts one straight up.
const CLIMB_METRES: f32 = 9.;
/// Twice the highest climb in the recorded matches of 726 players, jump pads included.
const LOCK_CLIMB_METRES: f32 = 12.;
/// A soldier's body keeps its middle about 0.35 m away from walls, so a step this short never cuts a corner.
pub const STEP_METRES: f32 = 0.6;
/// Walls crossed at this many places within `CROSSING_MS` lock the damage. One place alone may be a wall that
/// only the server's collision has.
const CROSSINGS: usize = 3;
const CROSSING_MS: u64 = 10_000;
const CROSSINGS_APART: f32 = 3.;
const LOCK_MS: u64 = 5000;
/// Ladders, vines, mantling, teleports and placements move a player in their own ways for this long.
const EXCUSED_MS: u64 = 5000;
/// A client that sends nothing for this long hangs where it was last seen.
const SILENT_MS: u64 = 500;
/// A turn is measured over this time; four full turns within it are no aiming.
const TURN_MS: i64 = 1000;
const SPINNING_DEGREES: f32 = 1440.;
/// A round this far beside the view did not come from aiming; spread and a turn since the last input stay below.
const BESIDE_VIEW_DEGREES: f32 = 45.;
/// The client's clock is compared with the server's over at least this time, so that delays hardly matter.
const CLOCK_SPAN_MS: u64 = 30_000;

/// Something in a player's match that a host should look at, with the numbers behind it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Flag {
    pub kind: &'static str,
    pub text: String,
}

/// The least share of `count` in `total` that chance leaves likely (Wilson, 95 %): few samples prove little.
fn certain_share(count: u32, total: u32) -> f32 {
    if total == 0 { return 0.; }
    let (z, n) = (1.96, total as f32);
    let p = count as f32 / n;
    (p + z * z / (2. * n) - z * (p * (1. - p) / n + z * z / (4. * n * n)).sqrt()) / (1. + z * z / n)
}

/// A client's input clock against the server's.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct ClockRate {
    /// Client and server time at the start and the end of the current stretch without a pause.
    from: (i64, u64),
    to: (i64, u64),
    client_ms: i64,
    server_ms: u64,
}

impl ClockRate {
    fn heard(&mut self, client: i64, server: u64) {
        if client < self.to.0 || server > self.to.1 + SILENT_MS || client > self.to.0 + SILENT_MS as i64 {
            (self.client_ms, self.server_ms) = self.total();
            self.from = (client, server);
        }
        self.to = (client, server);
    }

    fn total(&self) -> (i64, u64) {
        let server = self.to.1 - self.from.1;
        if server < CLOCK_SPAN_MS { return (self.client_ms, self.server_ms); }
        (self.client_ms + self.to.0 - self.from.0, self.server_ms + server)
    }

    /// 1 for an honest client.
    fn rate(&self) -> Option<f32> {
        let (client, server) = self.total();
        (server >= 4 * CLOCK_SPAN_MS).then(|| client as f32 / server as f32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct FireString {
    weapon: Id,
    /// Input clock of the first and the newest round.
    from: i64,
    last: i64,
    /// Rounds after the first.
    rounds: i32,
    interval: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Cadence {
    rounds: i32,
    /// Rounds the weapon's cadence allows in the same time.
    expected: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Conduct {
    string: Option<FireString>,
    cadence: HashMap<Id, Cadence>,
    /// Rounds fired without ammunition on the server.
    unloaded_shots: u32,
    /// Input clock at the start of the current stretch and the metres covered since.
    stretch: Option<(i64, f32)>,
    speeds: [u32; SPEED_STEPS],
    heard_at: u64,
    footing_at: u64,
    airborne_since: Option<u64>,
    long_airborne_ms: u64,
    /// The longest time without ground and where the player was at its end.
    longest_airborne: (u64, [f32; 3]),
    /// Where the player last had ground or fell, and the newest position.
    rising: Option<([f32; 3], [f32; 3])>,
    /// The most metres risen without ground, steeper than any stairs, and where that ended.
    highest_climb: (f32, [f32; 3]),
    /// Where the player was at the last look at their footing, and the moves between such looks.
    stood: Option<[f32; 3]>,
    strides: u32,
    strides_through_walls: u32,
    /// Where the player was at the last tick, and the walls crossed lately: when and where.
    stepped: Option<[f32; 3]>,
    crossings: Vec<(u64, [f32; 3])>,
    excused_until: u64,
    locked_until: u64,
    clock: ClockRate,
    /// The newest view direction in radians, when it was, and the turn measured now: its start and its degrees.
    view: Option<(f32, i64)>,
    turn: (i64, f32),
    spins: u32,
    fastest_turn: f32,
    rays: u32,
    rays_beside_view: u32,
    /// Hits on soldiers with automatic weapons and pistols, and those on the head.
    hits: u32,
    head_hits: u32,
    /// The newest round: its weapon and input clock.
    last_round: Option<(Id, i64)>,
    /// A weapon that was reloaded after its newest round, when that round was, and how long the reload takes.
    reloaded: Option<(Id, i64, u64)>,
    reloads: u32,
    fast_reloads: u32,
}

impl Conduct {
    pub fn heard(&mut self, client_clock: i64, server_clock: u64) {
        self.heard_at = server_clock;
        self.clock.heard(client_clock, server_clock);
    }

    /// The player looks towards `heading` (radians) at its input clock `at`.
    pub fn looked(&mut self, heading: f32, at: i64) {
        let Some((before, since)) = self.view.replace((heading, at)) else { return };
        let turned = turn_degrees(before, heading);
        if at < since || at - since > SILENT_MS as i64 || at - self.turn.0 > TURN_MS + SILENT_MS as i64 {
            self.turn = (at, 0.);
            return;
        }
        self.turn.1 += turned;
        if at - self.turn.0 < TURN_MS { return; }
        let per_second = self.turn.1 * 1000. / (at - self.turn.0) as f32;
        self.fastest_turn = self.fastest_turn.max(per_second);
        self.spins += u32::from(per_second >= SPINNING_DEGREES);
        self.turn = (at, 0.);
    }

    /// A round flew from `origin` to `end` while the player looked towards `heading`.
    pub fn aimed(&mut self, heading: f32, origin: [f32; 3], end: [f32; 3]) {
        let (x, z) = (end[0] - origin[0], end[2] - origin[2]);
        if x.hypot(z) < 2. { return; }
        self.rays += 1;
        self.rays_beside_view += u32::from(turn_degrees(heading, x.atan2(z)) > BESIDE_VIEW_DEGREES);
    }

    /// The player hit a soldier with an automatic weapon or a pistol.
    pub fn hit(&mut self, head: bool) {
        self.hits += 1;
        self.head_hits += u32::from(head);
    }

    /// The client reports a finished reload that takes `takes` milliseconds.
    pub fn reloaded(&mut self, item_type: Id, takes: u64) {
        self.reloaded = self.last_round.filter(|&(weapon, _)| weapon == item_type).map(|(weapon, at)| (weapon, at, takes));
    }

    pub fn unloaded_shot(&mut self) { self.unloaded_shots += 1; }

    /// Rounds the client fired at its input clock `at`, whether or not the server accepts them.
    pub fn fired(&mut self, item_type: Id, weapon: &WeaponCombat, bonus: CombatBonus, rounds: i32, at: i64) {
        if let Some((_, since, takes)) = self.reloaded.take().filter(|&(weapon, since, _)| weapon == item_type && at >= since) {
            self.reloads += 1;
            // Cancelling the end of a reload saves less than half of it.
            self.fast_reloads += u32::from(((at - since) as u64) < takes / 2);
        }
        self.last_round = Some((item_type, at));
        let interval = 60_000. / (weapon.rpm.max(weapon.burst_rpm) * (1. + bonus.rpm.max(0.)));
        if let Some(string) = &mut self.string
            && string.weapon == item_type && string.interval == interval
            && at >= string.last && (at - string.last) as f32 <= interval * STRING_GAP {
            string.last = at;
            string.rounds += rounds;
            return;
        }
        self.end_string();
        self.string = Some(FireString { weapon: item_type, from: at, last: at, rounds: rounds - 1, interval });
    }

    fn end_string(&mut self) {
        let Some(string) = self.string.take().filter(|string| string.rounds >= STRING_ROUNDS) else { return };
        let cadence = self.cadence.entry(string.weapon).or_default();
        cadence.rounds += string.rounds;
        cadence.expected += (string.last - string.from) as f32 / string.interval;
    }

    /// The player covered `metres` horizontally up to its input clock `at`.
    pub fn moved(&mut self, metres: f32, at: i64) {
        let Some((from, covered)) = &mut self.stretch else {
            self.stretch = Some((at, 0.));
            return;
        };
        *covered += metres;
        let elapsed = at - *from;
        if (0..STRETCH_MS).contains(&elapsed) { return; }
        if elapsed > 0 {
            let speed = *covered / (elapsed as f32 / 1000.);
            self.speeds[((speed * SPEEDS_PER_METRE) as usize).min(SPEED_STEPS - 1)] += 1;
        }
        self.stretch = Some((at, 0.));
    }

    /// The player's position jumped: a placement, a teleport or an implausible move.
    pub fn displaced(&mut self) {
        self.stretch = None;
        self.airborne_since = None;
        self.stood = None;
        self.stepped = None;
    }

    /// The server moved the player or let them climb or teleport.
    pub fn excused(&mut self) {
        self.displaced();
        self.rising = None;
        self.crossings.clear();
        self.excused_until = self.footing_at + EXCUSED_MS;
    }

    /// Where the player's step to `at` since the last tick began, if it is short enough to show a crossed wall.
    pub fn step_from(&mut self, at: [f32; 3]) -> Option<[f32; 3]> {
        self.stepped.replace(at).filter(|&from| from != at && distance(from, at) <= STEP_METRES)
    }

    /// The player's body went through a wall at `at`.
    pub fn crossed(&mut self, at: [f32; 3], server_clock: u64) {
        if server_clock < self.excused_until { return; }
        self.crossings.retain(|&(when, _)| server_clock < when + CROSSING_MS);
        if self.crossings.iter().any(|&(_, place)| distance(place, at) < CROSSINGS_APART) { return; }
        self.crossings.push((server_clock, at));
        if self.crossings.len() >= CROSSINGS { self.locked_until = server_clock + LOCK_MS; }
    }

    /// Whether the player lately did what only a noclip can.
    pub fn locked(&self, server_clock: u64) -> bool { server_clock < self.locked_until }

    pub fn lock_evidence(&self) -> serde_json::Value {
        json!({"rose": self.rising.map(|(from, last)| last[1] - from[1]), "crossings": self.crossings})
    }

    pub fn footing_due(&self, server_clock: u64) -> bool { server_clock >= self.footing_at + FOOTING_INTERVAL_MS }

    /// Where the player's move to `at` since the last footing began.
    pub fn stride_from(&self, at: [f32; 3]) -> Option<[f32; 3]> { self.stood.filter(|&from| from != at) }

    pub fn strode(&mut self, through_wall: bool) {
        self.strides += 1;
        self.strides_through_walls += u32::from(through_wall);
    }

    /// Whether the player has ground below; `None` while that says nothing, as when dead.
    pub fn footing(&mut self, grounded: Option<bool>, at: [f32; 3], server_clock: u64) {
        let elapsed = server_clock - self.footing_at;
        self.footing_at = server_clock;
        self.stood = grounded.map(|_| at);
        if grounded != Some(false) || server_clock > self.heard_at + SILENT_MS {
            self.airborne_since = None;
            self.rising = grounded.map(|_| (at, at));
            return;
        }
        let airborne = server_clock - *self.airborne_since.get_or_insert(server_clock);
        if airborne > LONG_AIRBORNE_MS { self.long_airborne_ms += elapsed; }
        if airborne > self.longest_airborne.0 { self.longest_airborne = (airborne, at); }
        self.unsupported(at);
    }

    /// The player is at `at` without ground. A jump there counts as risen too: some noclips leap up in one move.
    pub fn unsupported(&mut self, at: [f32; 3]) {
        if self.footing_at < self.excused_until { self.rising = None; }
        let from = self.rising.filter(|(_, last)| at[1] >= last[1]).map_or(at, |(from, _)| from);
        self.rising = Some((from, at));
        let climb = at[1] - from[1];
        if climb <= (at[0] - from[0]).hypot(at[2] - from[2]) { return; }
        if climb > self.highest_climb.0 { self.highest_climb = (climb, at); }
        if climb >= LOCK_CLIMB_METRES { self.locked_until = self.footing_at + LOCK_MS; }
    }

    /// What stands out so far. The limits lie beyond what honest players reach, so that a flag is worth a look.
    pub fn flags(&self) -> Vec<Flag> {
        let mut flags = Vec::new();
        let mut flag = |kind, text| flags.push(Flag { kind, text });
        // 3363 matches of 739 players: 12 % is usual and 32 % rare. This flags 6 of them, and four of the five in which a
        // tester used an aimbot; a banned one had 42 % of 69 hits.
        if self.hits >= 20 && certain_share(self.head_hits, self.hits) > 0.3 {
            flag("headshots", format!("{} of {} hits with automatic weapons and pistols were on the head ({:.0} %, usual is 12 %)", self.head_hits, self.hits,
                100. * self.head_hits as f32 / self.hits as f32));
        }
        if self.spins >= 5 { flag("spinning", format!("spun at up to {:.0} turns a second, for {} seconds in total", self.fastest_turn / 360., self.spins)); }
        if self.rays >= 40 && certain_share(self.rays_beside_view, self.rays) > 0.3 {
            flag("silent-aim", format!("{} of {} rounds flew more than {BESIDE_VIEW_DEGREES:.0} degrees beside the view", self.rays_beside_view, self.rays));
        }
        let (rounds, expected) = self.cadence.values().fold((0, 0.), |(rounds, expected), weapon| (rounds + weapon.rounds, expected + weapon.expected));
        if rounds >= 150 && rounds as f32 > expected * 1.08 {
            flag("rapid-fire", format!("fired {:.0} % faster than the weapons allow over {rounds} rounds", 100. * (rounds as f32 / expected - 1.)));
        }
        if let Some(rate) = self.clock.rate().filter(|rate| (rate - 1.).abs() > 0.05) {
            flag("clock", format!("the game ran at {:.0} % of its normal speed", rate * 100.));
        }
        if self.unloaded_shots >= 90 { flag("no-reload", format!("fired {} rounds from an empty magazine", self.unloaded_shots)); }
        if self.fast_reloads >= 4 && self.fast_reloads * 2 > self.reloads {
            flag("fast-reload", format!("{} of {} reloads took less than half their time", self.fast_reloads, self.reloads));
        }
        let fast: u32 = self.speeds[(9. * SPEEDS_PER_METRE) as usize..].iter().sum();
        if fast >= 10 { flag("speed", format!("moved faster than 9 m/s for {} seconds", i64::from(fast) * STRETCH_MS / 1000)); }
        // A recorded noclip went through walls in 16 % of its moves, honest players in 0.1 %.
        if self.strides_through_walls >= 10 && certain_share(self.strides_through_walls, self.strides) > 0.04 {
            flag("noclip", format!("went through walls in {} of {} moves", self.strides_through_walls, self.strides));
        }
        if self.highest_climb.0 >= CLIMB_METRES {
            let [x, y, z] = self.highest_climb.1;
            flag("climbing", format!("rose {:.0} m straight up without ground, to {x:.0} {y:.0} {z:.0}", self.highest_climb.0));
        }
        flags
    }

    pub fn summary(&mut self) -> serde_json::Value {
        self.end_string();
        let cadence: serde_json::Map<_, _> = self.cadence.iter().map(|(weapon, cadence)|
            (weapon.to_guid(), json!({"rounds": cadence.rounds, "expected": cadence.expected}))).collect();
        let speeds: serde_json::Map<_, _> = self.speeds.iter().enumerate().filter(|&(_, &count)| count > 0)
            .map(|(step, &count)| (format!("{:.1}", step as f32 / SPEEDS_PER_METRE), count.into())).collect();
        json!({"cadence": cadence, "speeds": speeds, "unloadedShots": self.unloaded_shots,
            "longAirborneMs": self.long_airborne_ms, "longestAirborneMs": self.longest_airborne.0,
            "longestAirborneAt": self.longest_airborne.1, "highestClimb": self.highest_climb.0, "strides": self.strides, "stridesThroughWalls": self.strides_through_walls, "clockRate": self.clock.rate(), "spins": self.spins, "fastestTurn": self.fastest_turn,
            "rays": self.rays, "raysBesideView": self.rays_beside_view, "hits": self.hits, "headHits": self.head_hits,
            "reloads": self.reloads, "fastReloads": self.fast_reloads})
    }
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 { (a[0] - b[0]).hypot(a[1] - b[1]).hypot(a[2] - b[2]) }

fn turn_degrees(from: f32, to: f32) -> f32 {
    let turn = (to - from).rem_euclid(std::f32::consts::TAU);
    turn.min(std::f32::consts::TAU - turn).to_degrees()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(conduct: &Conduct) -> Vec<&'static str> { conduct.flags().iter().map(|flag| flag.kind).collect() }

    #[test]
    fn many_headshots_are_flagged_only_with_enough_hits() {
        // Hits and head hits of a usual, a very good and a banned player's match, and of a short one.
        for (hits, heads, flagged) in [(90, 11, false), (130, 40, false), (69, 29, true), (24, 15, true), (12, 8, false)] {
            let mut conduct = Conduct::default();
            for hit in 0..hits { conduct.hit(hit < heads); }
            assert_eq!(!conduct.flags().is_empty(), flagged, "{heads} of {hits}");
        }
    }

    #[test]
    fn spinning_and_shots_beside_the_view_are_flagged() {
        let look = |degrees_per_second: f32| {
            let mut conduct = Conduct::default();
            for frame in 0..600 { conduct.looked((degrees_per_second * frame as f32 / 30.).to_radians(), frame * 1000 / 30); }
            kinds(&conduct)
        };
        assert_eq!(look(600.), Vec::<&str>::new(), "a player who turns round and round");
        assert_eq!(look(2500.), ["spinning"]);
        let mut flick = Conduct::default();
        for frame in 0..600 { flick.looked(if frame / 15 % 2 == 0 { 0. } else { 3. }, frame * 1000 / 30); }
        assert_eq!(kinds(&flick), Vec::<&str>::new(), "looks back twice a second");
        let mut conduct = Conduct::default();
        for round in 0..60 { conduct.aimed(0., [0.; 3], if round % 2 == 0 { [10., 0., 0.] } else { [0.5, 0., 10.] }); }
        assert_eq!(kinds(&conduct), ["silent-aim"]);
    }

    #[test]
    fn only_a_changed_game_speed_is_flagged() {
        for (rate, flagged) in [(1., false), (0.88, true), (1.2, true)] {
            let mut conduct = Conduct::default();
            for input in 0..9000u64 {
                // Every tenth second the connection holds inputs back for 200 ms.
                let late = if input / 30 % 10 == 0 { 200 } else { 0 };
                conduct.heard((input as f64 * 33. * rate) as i64, input * 33 + late);
            }
            assert_eq!(kinds(&conduct) == ["clock"], flagged, "{rate}: {:?}", conduct.clock.rate());
        }
    }

    #[test]
    fn reloads_need_their_time() {
        for (pause, flagged) in [(2000, false), (1500, false), (100, true)] {
            let mut conduct = Conduct::default();
            let rifle = rifle();
            let mut at = 0;
            for _ in 0..8 {
                for _ in 0..5 { at += 100; conduct.fired(WEAPON, &rifle, CombatBonus::default(), 1, at); }
                conduct.reloaded(WEAPON, 2400);
                at += pause;
            }
            assert_eq!(kinds(&conduct) == ["fast-reload"], flagged, "{pause}");
        }
    }

    fn rifle() -> WeaponCombat {
        WeaponCombat { damage: [10.; 3], ranges: [10., 20., 30.], multipliers: [1.; 13], bullets_per_round: 1, rpm: 600.,
            burst_rpm: 0., rounds_per_burst: 0, reload_ms: None, empty_reload_ms: None, hip_fire: None, flinch: None, max_range: None,
            penetrates_soldiers: false }
    }

    const WEAPON: Id = Id { high: 1, low: 2 };

    /// Rounds per round the cadence allows, after strings of 20 rounds `interval` ms apart with a 600 rpm weapon.
    fn cadence(interval: f32, bonus: CombatBonus) -> f32 {
        let rifle = rifle();
        let mut conduct = Conduct::default();
        for string in 0..10 {
            for round in 0..20 { conduct.fired(WEAPON, &rifle, bonus, 1, string * 5000 + (round as f32 * interval) as i64); }
        }
        let summary = conduct.summary();
        let fired = &summary["cadence"][WEAPON.to_guid()];
        assert_eq!(fired["rounds"], 190);
        (190. / fired["expected"].as_f64().unwrap()) as f32
    }

    #[test]
    fn a_cadence_within_the_tolerance_still_shows() {
        assert!((cadence(100., CombatBonus::default()) - 1.).abs() < 0.01);
        assert!((cadence(88., CombatBonus::default()) - 1.136).abs() < 0.01);
        let attachment = CombatBonus { rpm: 0.25, ..CombatBonus::default() };
        assert!((cadence(80., attachment) - 1.).abs() < 0.01, "an attachment's cadence is the weapon's own");
    }

    #[test]
    fn sustained_speeds_are_counted_without_teleports() {
        let mut conduct = Conduct::default();
        for (from, speed) in [(0, 6.2), (100_000, 9.4)] {
            for step in 0..=300 { conduct.moved(speed / 30., from + step * 1000 / 30); }
            conduct.displaced();
        }
        assert_eq!(conduct.summary()["speeds"], json!({"6.0": 5, "9.0": 5}));
    }

    #[test]
    fn only_hovering_players_stay_without_ground_for_long() {
        let mut conduct = Conduct::default();
        let mut watch = |from: u64, grounded: Option<bool>, heard: bool| for step in 0..40 {
            let now = from + step * FOOTING_INTERVAL_MS;
            if heard { conduct.heard(now as i64, now); }
            conduct.footing(grounded.or((step % 8 == 0).then_some(true)).or(Some(false)), [1., step as f32, 2.], now);
        };
        watch(10_000, Some(true), true);
        watch(20_000, None, true);
        watch(40_000, Some(false), false);
        assert_eq!(conduct.summary()["longAirborneMs"], 0, "jumps and silent clients");
        for step in 0..40 {
            conduct.heard((60_000 + step * FOOTING_INTERVAL_MS) as i64, 60_000 + step * FOOTING_INTERVAL_MS);
            conduct.footing(Some(false), [1., step as f32, 2.], 60_000 + step * FOOTING_INTERVAL_MS);
        }
        let summary = conduct.summary();
        assert_eq!((&summary["longestAirborneMs"], &summary["longestAirborneAt"]), (&json!(9750), &json!([1., 39., 2.])));
        assert_eq!(summary["longAirborneMs"], 6750);
        // Staying above a collision gap without climbing must not raise a false-positive flag.
        let mut gap = Conduct::default();
        for step in 0..60 {
            let now = 10_000 + step * FOOTING_INTERVAL_MS;
            gap.heard(now as i64, now);
            gap.footing(Some(false), [1., 2., 3.], now);
        }
        assert!(kinds(&gap).is_empty(), "time without ground alone is not flagged");
    }

    #[test]
    fn only_many_moves_through_walls_are_flagged() {
        // A recorded noclip, its first seconds, and honest players whose corners were cut between two looks.
        for (strides, walls, flagged) in [(526, 83, true), (60, 10, true), (149, 1, false), (2000, 12, false), (20, 3, false)] {
            let mut conduct = Conduct::default();
            for stride in 0..strides { conduct.strode(stride < walls); }
            assert_eq!(kinds(&conduct) == ["noclip"], flagged, "{walls} of {strides}");
        }
        let mut conduct = Conduct::default();
        conduct.footing(Some(true), [1., 0., 0.], 10_000);
        assert_eq!((conduct.stride_from([1., 0., 0.]), conduct.stride_from([2., 0., 0.])), (None, Some([1., 0., 0.])));
        conduct.displaced();
        assert_eq!(conduct.stride_from([2., 0., 0.]), None, "a teleport is no move");
    }

    #[test]
    fn only_flying_players_rise_far_without_ground() {
        let rise = |speeds: &[f32], sideways: f32| {
            let mut conduct = Conduct::default();
            let (mut at, mut now) = ([0.; 3], 10_000);
            conduct.heard(now as i64, now);
            conduct.footing(Some(true), at, now);
            for speed in speeds {
                now += FOOTING_INTERVAL_MS;
                at = [at[0] + sideways / 4., at[1] + speed / 4., at[2]];
                conduct.heard(now as i64, now);
                conduct.footing(Some(at[1] <= 2.), at, now);
            }
            kinds(&conduct)
        };
        assert_eq!(rise(&[7.; 8], 0.), ["climbing"], "a recorded noclip rose 14 m at 7 m/s");
        assert_eq!(rise(&[88.], 0.), ["climbing"], "a recorded noclip leapt up 22 m at once");
        assert_eq!(rise(&[20., 0., 0., 0., 20., 0., 0., 0.], 0.), ["climbing"], "steps of 5 m with pauses between them");
        assert!(rise(&[12., 9., 7., 4., 2., -1., -4.], 3.).is_empty(), "a jump pad");
        assert!(rise(&[4.; 20], 6.).is_empty(), "stairs missing from the collision");
        assert!(rise(&[7., 7., 7., -2., 7., 7., 7., -2., 7., 7.], 0.).is_empty(), "several jumps");
    }

    /// Whether the damage is locked after rising at 7 m/s by `metres` from the ground, on the way excused at `excused`.
    fn locked_after_rising(metres: f32, excused: Option<f32>) -> bool {
        let (mut conduct, mut at, mut now) = (Conduct::default(), [0.; 3], 20_000);
        conduct.heard(now as i64, now);
        conduct.footing(Some(true), at, now);
        while at[1] < metres {
            if excused.is_some_and(|height| (at[1]..at[1] + 1.75).contains(&height)) { conduct.excused(); }
            now += FOOTING_INTERVAL_MS;
            at[1] += 1.75;
            conduct.heard(now as i64, now);
            conduct.footing(Some(false), at, now);
        }
        assert!(!conduct.locked(now + LOCK_MS), "a lock ends");
        conduct.locked(now)
    }

    #[test]
    fn only_a_climb_beyond_any_honest_one_locks_the_damage() {
        assert!(!locked_after_rising(9., None), "a jump pad from the footing's reach");
        assert!(locked_after_rising(14., None), "a recorded noclip");
        assert!(!locked_after_rising(14., Some(5.)), "a long ladder or vine");
    }

    #[test]
    fn only_walls_crossed_at_several_places_lock_the_damage() {
        // Metres between the crossed walls and milliseconds between the crossings.
        let locked = |metres: f32, pause: u64, excused: bool| {
            let mut conduct = Conduct::default();
            conduct.footing(Some(true), [0.; 3], 20_000);
            if excused { conduct.excused(); }
            for wall in 0..3 { conduct.crossed([wall as f32 * metres, 0., 0.], 20_000 + wall * pause); }
            conduct.locked(20_000 + 2 * pause)
        };
        assert!(locked(4., 1000, false));
        assert!(!locked(1., 1000, false), "the same wall again and again");
        assert!(!locked(4., 6000, false), "far apart in time");
        assert!(!locked(4., 1000, true), "right after a teleport");
    }

    #[test]
    fn a_step_that_could_cut_a_corner_shows_no_wall() {
        let mut conduct = Conduct::default();
        assert_eq!(conduct.step_from([0.; 3]), None);
        assert_eq!(conduct.step_from([0.3, 0., 0.]), Some([0.; 3]));
        assert_eq!(conduct.step_from([1.2, 0., 0.]), None, "a stalled connection's move");
        conduct.displaced();
        assert_eq!(conduct.step_from([1.3, 0., 0.]), None, "a teleport");
    }
}
