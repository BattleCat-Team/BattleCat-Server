//! Zone Control (`scr_pvp_ctrl2`): teams alternate attacks and capture every zone in a phase to open the next.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::build::{Build, CaptureZone, ZoneControl as Data};
use crate::wire::{Id, IdTable, Writer};
use super::{team::Team, world::LOCAL_PLAYER};

/// `PvPGameModeTeam`'s None; the twelve teams before it are Alpha, Bravo, Charlie...
pub(super) const NO_TEAM: i32 = 12;
/// `PvPGameModeTeamRole`.
const ATTACKER: i32 = 1;
const DEFENDER: i32 = 2;
/// Object-state collections (`21774c0`): interactions (section 3) and capture points (section 21).
const INTERACTIONS: u32 = 1 << 1;
pub(super) const CAPTURE_POINTS: u32 = 1 << 26;
/// `BCShared:PvPCapturePointContestedStates`.
pub(super) const CONTESTED: i32 = 6;
/// Players count inside a zone from this far below its floor (feet sink slightly into its ground) up to its authored
/// height. The stock banner counts with the client's own volume membership, so a looser bound contests the point on
/// the server while the client still shows a clean capture.
pub(super) const ZONE_BELOW: f32 = 0.5;

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct ZoneState {
    progress: f32,
    captured: bool,
    has_attackers: bool,
    contested: bool,
}

/// What changed in one update.
#[derive(Debug, Default, PartialEq)]
pub struct Update {
    /// Attackers are on an uncaptured zone, including a contested one.
    pub objective_active: bool,
    pub captured: u32,
    /// Attackers standing on a zone that completed capture this tick.
    pub captors: Vec<usize>,
    /// Whole seconds attackers spent capturing an uncontested zone this tick.
    pub capturing_seconds: Vec<usize>,
    /// Whole seconds players spent contesting a zone this tick.
    pub contesting_seconds: Vec<usize>,
    /// The attackers' score changed: the summed capture progress of every zone, in percentage points.
    pub score: Option<i32>,
    /// The phase whose doors just opened.
    pub opened_phase: Option<usize>,
    pub points_changed: bool,
}

pub struct ZoneControl {
    data: &'static Data,
    phase: usize,
    zones: Vec<Vec<ZoneState>>,
    /// Per-connection accumulators toward the next whole second of capturing and contesting.
    capture_time: HashMap<usize, Duration>,
    contest_time: HashMap<usize, Duration>,
    last_tick: Option<Instant>,
    /// Point states changed since they were last sent.
    dirty: bool,
    /// Door states every client has: defenders' first doors open at PlayerPreparation, every other phase's at InGame
    /// or when the phase starts.
    defenders_out: bool,
    attackers_out: bool,
    reported_score: i32,
    /// The attacking team: Alpha in the first round, Bravo in the second.
    attacker: Team,
}

impl ZoneControl {
    pub fn new(data: &'static Data) -> Self {
        Self { zones: data.phases.iter().map(|phase| vec![ZoneState::default(); phase.zones.len()]).collect(), data, phase: 0,
            capture_time: HashMap::new(), contest_time: HashMap::new(),
            last_tick: None, dirty: true, defenders_out: false, attackers_out: false,
            reported_score: 0, attacker: Team::Alpha }
    }

    pub fn attacker(&self) -> Team {
        self.attacker
    }

    fn defender(&self) -> Team {
        self.attacker.opponent()
    }

    /// Resets capture progress and the server's spawn-door schedule for the next attacking team.
    pub fn start_round(&mut self, attacker: Team) {
        *self = Self { attacker, ..Self::new(self.data) };
    }

    /// The current phase, for its spawn sectors.
    pub fn phase(&self) -> usize {
        self.phase.min(self.data.phases.len() - 1)
    }

    /// The respawn sector of `team` in the current phase: attacker and defender waves alternate (sectors 3, 4, 5...).
    pub fn respawn_sector(&self, team: Team) -> usize {
        2 * self.phase() + usize::from(team != self.attacker)
    }

    /// What the announcer hears of a capture that does not end the round.
    pub fn capture_notice(&self, opened_phase: bool) -> super::match_info::ZoneNotice {
        use super::match_info::ZoneNotice::*;
        let phase = self.phase() as i32;
        let last_zone = self.zones.iter().flatten().filter(|state| !state.captured).count() == 1;
        if opened_phase || last_zone { PhaseOpened(phase) } else { ZoneTaken(phase) }
    }

    /// A spot inside each zone of the current phase that is not yet captured: where bots attack and defend.
    pub fn objectives(&self) -> Vec<super::bots::Objective> {
        if !self.defenders_out { return Vec::new(); }
        let Some(phase) = self.data.phases.get(self.phase) else { return Vec::new() };
        phase.zones.iter().zip(&self.zones[self.phase]).filter(|(_, state)| !state.captured)
            .map(|(zone, state)| {
                let spot = anchor(zone);
                super::bots::Objective {
                    spot: [spot[0], zone.floor, spot[1]],
                    held_by: (!self.attackers_out).then_some(self.attacker),
                    captor: (state.has_attackers && !state.contested).then_some(self.attacker),
                    contested: state.contested,
                }
            })
            .collect()
    }

    pub fn open_defenders(&mut self) {
        self.defenders_out = true;
    }

    pub fn preparation_started(&self) -> bool {
        self.defenders_out
    }

    pub fn open_attackers(&mut self) {
        self.attackers_out = true;
        self.dirty = true;
    }

    /// Advances capture progress at the zones' authored rate from the living soldiers' feet.
    ///
    /// Progress accrues on every server tick in proportion to the elapsed time. The stock Control2 marker
    /// animates a point only for 0.1 s after each progress change, so updates at the authored 100 ms rate,
    /// quantised to server ticks, leave gaps in which the icon flashes back.
    pub fn tick(&mut self, now: Instant, soldiers: &[(usize, Team, [f32; 3])]) -> Update {
        let mut update = Update::default();
        if self.phase >= self.data.phases.len() || !self.attackers_out { return update; }
        let zones = &self.data.phases[self.phase].zones;
        let (attacker, defender) = (self.attacker, self.defender());
        let elapsed = self.last_tick.replace(now).map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        for (zone, state) in zones.iter().zip(&mut self.zones[self.phase]) {
            if state.captured { continue; }
            let on_zone: Vec<(usize, Team)> = soldiers.iter()
                .filter(|(_, _, feet)| inside(zone, *feet))
                .map(|&(conn, t, _)| (conn, t))
                .collect();
            let count = |team| on_zone.iter().filter(|(_, t)| *t == team).count() as u32;
            let (attackers, defenders) = (count(attacker), count(defender));
            let has_attackers = attackers > 0;
            let contested = has_attackers && defenders > 0;
            if has_attackers != state.has_attackers || contested != state.contested { self.dirty = true; }
            state.has_attackers = has_attackers;
            state.contested = contested;
            update.objective_active |= has_attackers;
            if elapsed.is_zero() { continue; }
            if contested {
                for &(conn, _) in &on_zone {
                    let timer = self.contest_time.entry(conn).or_default();
                    *timer += elapsed;
                    while *timer >= Duration::from_secs(1) {
                        *timer -= Duration::from_secs(1);
                        update.contesting_seconds.push(conn);
                    }
                }
                continue;
            }
            // Defenders stop the capture without reversing it (`myPerAgentRecapturePercent` 0, no decay).
            if attackers == 0 || defenders > 0 { continue; }
            for &(conn, team) in &on_zone {
                if team == attacker {
                    let timer = self.capture_time.entry(conn).or_default();
                    *timer += elapsed;
                    while *timer >= Duration::from_secs(1) {
                        *timer -= Duration::from_secs(1);
                        update.capturing_seconds.push(conn);
                    }
                }
            }
            let updates = elapsed.as_secs_f32() * 1000. / zone.update_ms as f32;
            state.progress = (state.progress + zone.per_agent_progress * attackers.min(zone.max_agents) as f32 * updates).min(1.);
            self.dirty = true;
            if state.progress >= 1. {
                state.captured = true;
                update.captured += 1;
                for &(conn, team) in &on_zone {
                    if team == attacker { update.captors.push(conn); }
                }
            }
        }
        if self.zones[self.phase].iter().all(|state| state.captured) {
            self.phase += 1;
            if self.phase < self.data.phases.len() { update.opened_phase = Some(self.phase); }
        }
        let score = self.score();
        if score != self.reported_score {
            self.reported_score = score;
            update.score = Some(score);
        }
        update.points_changed = std::mem::take(&mut self.dirty);
        update
    }

    /// The HUD shows a team's score as its share of the score limit: 100 per zone (`TotalPercentageCaptured`).
    pub fn score(&self) -> i32 {
        (self.zones.iter().flatten().map(|state| state.progress).sum::<f32>() * 100.).floor() as i32
    }

    /// Every native ID the messages name, for the recipient's ID table.
    pub fn ids(&self) -> Vec<Id> {
        let mut ids = vec![Id::NULL];
        for (index, zone) in self.all_zones().enumerate() {
            ids.extend([element(index), zone.1.volume]);
        }
        for phase in &self.data.phases {
            ids.extend(phase.attacker_doors.iter().chain(&phase.defender_doors)
                .chain(&phase.attacker_barriers).chain(&phase.defender_barriers));
        }
        ids
    }

    /// Configures every spawn area's `vfx_gamemode_spawn_barrier_plane_1m` props with their role and visibility.
    pub fn barriers(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut records: Vec<(Id, &str)> = Vec::new();
        for phase in &self.data.phases {
            records.extend(phase.attacker_barriers.iter().map(|&id| (id, "Attacker")));
            records.extend(phase.defender_barriers.iter().map(|&id| (id, "Defender")));
        }
        records.sort_unstable_by_key(|(id, _)| (id.high, id.low));
        records.dedup_by_key(|(id, _)| *id);
        super::object_state::spawn_barriers(build, &records, true, ids)
    }

    /// Resets all mechanical doors to closed (`state = 0`) when a new round begins.
    pub fn reset_doors(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut closed: Vec<(Id, i32)> = Vec::new();
        for phase in &self.data.phases {
            closed.extend(phase.attacker_doors.iter().chain(&phase.defender_doors).map(|&id| (id, 0)));
        }
        closed.sort_unstable_by_key(|(id, _)| (id.high, id.low));
        closed.dedup_by_key(|(id, _)| *id);
        if closed.is_empty() { return Vec::new(); }
        let mut w = Writer::with_ids(ids);
        write_interactions(&mut w, &closed);
        w.into_message(build.events.object_state)
    }

    /// Active spawn room volumes belonging to `team`'s opponent, which bots of `team` must not enter.
    pub fn enemy_spawn_zones(&self, team: Team) -> Vec<crate::build::SpawnZone> {
        let attacker = team == self.attacker;
        let mut zones = Vec::new();
        for phase in self.data.phases.iter().take(self.phase + 1) {
            let src = if attacker { &phase.defender_spawn_zones } else { &phase.attacker_spawn_zones };
            zones.extend(src.iter().cloned());
        }
        zones
    }

    /// The spawn rooms of the phases to come: their doors stay shut to both teams.
    pub fn future_spawn_zones(&self) -> Vec<crate::build::SpawnZone> {
        self.data.phases.iter().skip(self.phase + 1)
            .flat_map(|phase| phase.attacker_spawn_zones.iter().chain(&phase.defender_spawn_zones)).cloned().collect()
    }

    /// Alpha attacks and Bravo defends; other native teams have no role.
    pub fn roles(&self, build: &Build) -> Vec<u8> {
        roles(build, self.attacker)
    }

    /// Opens the doors of every spawn area in use: a positive state pulses the prop's authored door graph.
    pub fn doors(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let open = self.open_doors();
        if open.is_empty() { return Vec::new(); }
        let mut w = Writer::with_ids(ids);
        write_doors(&mut w, &open);
        w.into_message(build.events.object_state)
    }

    fn open_doors(&self) -> Vec<Id> {
        let mut open: Vec<Id> = Vec::new();
        for (index, phase) in self.data.phases.iter().enumerate() {
            let current = index <= self.phase;
            if current && (self.defenders_out || index > 0) { open.extend(&phase.defender_doors); }
            if current && self.attackers_out { open.extend(&phase.attacker_doors); }
        }
        open.sort_unstable_by_key(|id| (id.high, id.low));
        open.dedup();
        open
    }

    /// The capture points of all phases (`2176310` records); the current phase's uncaptured points are active.
    pub fn points(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        self.write_points(&mut w);
        w.into_message(build.events.object_state)
    }

    fn write_points(&self, w: &mut Writer<'_>) {
        w.int(0);
        w.uint(CAPTURE_POINTS);
        // Every zone is always listed: the objective strip draws a later phase's inactive zones with their padlocks.
        w.uint(u32::try_from(self.all_zones().count()).expect("zone count"));
        for (index, (phase, zone, state)) in self.all_zones().enumerate() {
            let future = phase > self.phase;
            // A point of the current phase stays active until captured; all are locked before play.
            let active = !future && !state.captured;
            let locked = future || state.captured || !self.attackers_out;
            let capturing = !locked && state.has_attackers;
            let contested = capturing && state.contested;
            let centre = centre(zone);
            w.id(element(index));
            w.id(zone.volume);
            for value in [centre[0], zone.floor, centre[1]] { w.float(value); }
            w.boolean(active);
            // The objective strip takes an active point owned by the attackers for captured. The announcer counts the
            // points the defenders still own.
            w.int(if state.captured { self.attacker } else { self.defender() } as i32);
            w.int(if capturing && !contested { self.attacker as i32 } else { NO_TEAM });
            // The teams that may capture: a 12-bit set holding the attacker.
            w.uint(12);
            w.raw(&[1 << self.attacker as u8, 0]);
            w.boolean(contested);
            w.boolean(locked);
            // The replicated progress is what the defenders still hold: it drains from 1 as the attackers capture.
            // The HUD shows an inactive point at 0 as captured and one above 0 with its padlock.
            w.float(1. - state.progress);
            w.int(zone.label);
            w.int(((state.progress * zone.segments as f32) as i32).min(zone.segments));
            w.int(NO_TEAM);
            w.int(NO_TEAM);
            // The native Zone Control marker tests this field for nonzero; the captor already names the attack.
            w.int(if contested { CONTESTED } else { 0 });
            w.int(zone.segments);
        }
        w.boolean(false);
    }

    fn all_zones(&self) -> impl Iterator<Item = (usize, &'static CaptureZone, ZoneState)> + '_ {
        self.data.phases.iter().enumerate().flat_map(move |(phase, data)|
            data.zones.iter().zip(&self.zones[phase]).map(move |(zone, state)| (phase, zone, *state)))
    }
}

/// The attack/defend roles (S3 488) with `attacker` attacking.
/// Sends both `initial = true` (populates the client's `+1680` array read before round-end)
/// and `initial = false` (populates the live `+1488` array read after side swap).
pub(super) fn roles(build: &Build, attacker: Team) -> Vec<u8> {
    let Some(opcode) = build.events.team_roles else { return Vec::new() };
    let mut frames = Vec::new();
    for initial in [true, false] {
        let mut w = Writer::default();
        write_roles(&mut w, attacker, initial);
        frames.extend(w.into_message(opcode));
    }
    frames
}

fn write_roles(w: &mut Writer<'_>, attacker: Team, initial: bool) {
    for team in 0..12 {
        w.int(match team { 0 | 1 => if team == attacker as i32 { ATTACKER } else { DEFENDER }, _ => 0 });
    }
    w.boolean(initial);
}

pub(super) fn write_doors(w: &mut Writer<'_>, open: &[Id]) {
    let records: Vec<_> = open.iter().map(|&prop| (prop, 1)).collect();
    write_interactions(w, &records);
}

/// Interactions with their states: a positive state pulses the prop's authored door graph.
pub(super) fn write_interactions(w: &mut Writer<'_>, records: &[(Id, i32)]) {
    let timed: Vec<(Id, i32, u32)> = records.iter().map(|&(prop, state)| (prop, state, 0)).collect();
    write_timed_interactions(w, &timed);
}

/// Like [`write_interactions`], with each record's cooldown deadline ([`cooldown_deadline`]; 0 for none).
/// The client's interaction component sets `InteractionOnCooldown` while the deadline is later than its clock
/// (PC `7FF72CD33840` → `7FF72D84E4E0`).
pub(super) fn write_timed_interactions(w: &mut Writer<'_>, records: &[(Id, i32, u32)]) {
    let records: Vec<_> = records.iter().map(|&(prop, state, deadline)| (prop, 0, state, false, deadline)).collect();
    write_interaction_records(w, &records);
}

/// The interaction components of props as (prop, component index, enabled): one that is not enabled is blocked
/// for reason 2 and gets no prompt (PC `7FF72C90E3B0`, `7FF72D4BB870`; read in a live client).
pub(super) fn write_components(w: &mut Writer<'_>, components: &[(Id, u8, bool)]) {
    let records: Vec<_> = components.iter().map(|&(prop, component, enabled)| (prop, component, 0, enabled, 0)).collect();
    write_interaction_records(w, &records);
}

fn write_interaction_records(w: &mut Writer<'_>, records: &[(Id, u8, i32, bool, u32)]) {
    w.int(0); // Persistent state group.
    w.uint(INTERACTIONS);
    w.uint(u32::try_from(records.len()).expect("door count"));
    for &(prop, component, state, enabled, deadline) in records {
        // Interaction (`2176940`): prop, player owner, component byte; then state, three flags, deadline, participants.
        w.id(prop);
        w.id(Id::NULL);
        w.byte(component);
        w.int(state);
        w.boolean(false);
        w.boolean(enabled); // The second on the wire (`D86FFF0`: +154, +152, +153); the client reads it at +152.
        w.boolean(false);
        w.uint(deadline);
        w.empty();
    }
    w.boolean(false); // No resource preprocessing.
}

/// An interaction cooldown deadline `seconds` from now, in the client's packed UTC clock (PC `7FF72DEA57C0`):
/// seconds since 2000 counting every month as 31 days, so only comparisons between such values are meaningful.
pub(super) fn cooldown_deadline(seconds: u32) -> u32 {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
    packed_utc(unix).saturating_add(seconds)
}

/// A date in the client's packed UTC clock.
pub(super) fn packed_utc(unix: u64) -> u32 {
    let days = (unix / 86_400) as i64;
    let rem = unix % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let months = (year - 2000).max(0) * 12 + month - 1;
    let hours = (months * 31 + day - 1) * 24 + (rem / 3600) as i64;
    u32::try_from((hours * 60 + (rem % 3600 / 60) as i64) * 60 + (rem % 60) as i64).unwrap_or(u32::MAX)
}

/// Session-scoped capture element IDs; the volume UID stays the client's lookup key.
fn element(index: usize) -> Id {
    Id { low: 0x7_0000_0000 | index as u64, ..LOCAL_PLAYER }
}

fn centre(zone: &CaptureZone) -> [f32; 2] {
    polygon_centre(&zone.polygon)
}

fn anchor(zone: &CaptureZone) -> [f32; 2] {
    volume_anchor(&zone.polygon, zone.floor, zone.height)
}

fn inside(zone: &CaptureZone, feet: [f32; 3]) -> bool {
    inside_volume(&zone.polygon, zone.floor, zone.height, feet)
}

pub(super) fn polygon_centre(polygon: &[[f32; 2]]) -> [f32; 2] {
    let n = polygon.len() as f32;
    [polygon.iter().map(|p| p[0]).sum::<f32>() / n, polygon.iter().map(|p| p[1]).sum::<f32>() / n]
}

/// A point inside the volume, nearest its centre: the authored polygons are not convex.
pub(super) fn volume_anchor(polygon: &[[f32; 2]], floor: f32, height: f32) -> [f32; 2] {
    let c = polygon_centre(polygon);
    let inside_at = |p: [f32; 2]| inside_volume(polygon, floor, height, [p[0], floor, p[1]]);
    if inside_at(c) { return c; }
    polygon.iter().flat_map(|corner| (1..=20).map(move |step| {
        let t = step as f32 / 20.;
        [c[0] + (corner[0] - c[0]) * t, c[1] + (corner[1] - c[1]) * t]
    })).filter(|&p| inside_at(p)).min_by(|a, b| {
        let d = |p: &[f32; 2]| (p[0] - c[0]).hypot(p[1] - c[1]);
        d(a).total_cmp(&d(b))
    }).unwrap_or(c)
}

/// A point inside a `GenericBoxEntity`, given as world-to-local rows whose local cube is [-1, 1].
pub(super) fn inside_box(rows: &[[f32; 4]; 3], point: [f32; 3]) -> bool {
    rows.iter().all(|row| (row[0] * point[0] + row[1] * point[1] + row[2] * point[2] + row[3]).abs() <= 1.)
}

/// Feet inside the authored polygon, from `ZONE_BELOW` under its floor up to its height.
pub(super) fn inside_volume(polygon: &[[f32; 2]], floor: f32, height: f32, feet: [f32; 3]) -> bool {
    if feet[1] < floor - ZONE_BELOW || feet[1] > floor + height { return false; }
    // Even-odd ray cast in X/Z.
    let (x, z) = (feet[0], feet[2]);
    let mut hit = false;
    let mut previous = polygon[polygon.len() - 1];
    for &corner in polygon {
        if (corner[1] > z) != (previous[1] > z) && x < (previous[0] - corner[0]) * (z - corner[1]) / (previous[1] - corner[1]) + corner[0] {
            hit = !hit;
        }
        previous = corner;
    }
    hit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;

    #[test]
    fn cooldown_deadlines_use_the_clients_packed_utc_clock() {
        assert_eq!(packed_utc(1795350896), 864304496); // 2026-11-22 12:34:56 UTC
        assert_eq!(packed_utc(1709251199), 776563199); // 2024-02-29 23:59:59 UTC
        assert_eq!(packed_utc(946_684_800), 0); // 2000-01-01
    }

    fn esperanza() -> &'static Data {
        let map = season3().matchmaking.maps.iter().find(|map| map.key == "esperanza").unwrap();
        map.loading.as_ref().unwrap().zone_control.as_ref().unwrap()
    }

    fn feet(zone: &CaptureZone) -> [f32; 3] {
        let c = centre(zone);
        // The authored polygons are not convex; step from the centre towards the first corner until inside.
        (0..=20).map(|step| {
            let t = step as f32 / 20.;
            [c[0] + (zone.polygon[0][0] - c[0]) * t, zone.floor, c[1] + (zone.polygon[0][1] - c[1]) * t]
        }).find(|&p| inside(zone, p)).expect("a point inside the zone")
    }

    #[test]
    fn attackers_capture_each_phase_and_defenders_stop_them() {
        let data = esperanza();
        let mut zc = ZoneControl::new(data);
        let start = crate::game::time::now();
        assert_eq!(zc.tick(start + Duration::from_secs(5), &[(1, Team::Alpha, feet(&data.phases[0].zones[0]))]), Update::default(),
            "nothing is captured before the attackers leave their spawn");
        zc.open_attackers();
        let mut now = start;
        let mut step = |zc: &mut ZoneControl, soldiers: &[(usize, Team, [f32; 3])]| { now += Duration::from_millis(100); zc.tick(now, soldiers) };
        let a = feet(&data.phases[0].zones[0]);
        // One attacker adds 0.00167 per update: about 60 s.
        let mut captured = 0;
        let mut updates = 0;
        let mut cap_secs = 0;
        while captured == 0 {
            let u = step(&mut zc, &[(1, Team::Alpha, a)]);
            captured = u.captured;
            cap_secs += u.capturing_seconds.len();
            updates += 1;
        }
        assert!((590..=610).contains(&updates), "{updates} updates");
        assert!((58..=61).contains(&cap_secs), "expected ~60 capturing seconds, got {cap_secs}");
        // A defender in the zone holds its progress.
        let b = feet(&data.phases[0].zones[1]);
        let mut contest_secs = 0;
        for _ in 0..50 { contest_secs += step(&mut zc, &[(1, Team::Alpha, b), (2, Team::Bravo, b)]).contesting_seconds.len(); }
        assert_eq!(zc.zones[0][1].progress, 0.);
        assert!((8..=12).contains(&contest_secs), "expected ~5 s * 2 contesting players, got {contest_secs}");
        let mut opened = None;
        while opened.is_none() { opened = step(&mut zc, &[(1, Team::Alpha, b), (3, Team::Alpha, b), (4, Team::Alpha, b), (5, Team::Alpha, b)]).opened_phase; }
        assert_eq!((opened, zc.phase(), zc.respawn_sector(Team::Bravo)), (Some(1), 1, 3));
    }

    #[test]
    fn a_capture_is_announced_by_what_it_opens() {
        use crate::game::match_info::ZoneNotice::*;
        let mut zc = ZoneControl::new(esperanza());
        zc.zones[0][0].captured = true;
        assert_eq!(zc.capture_notice(false), ZoneTaken(0));
        zc.zones[0][1].captured = true;
        zc.phase = 1;
        assert_eq!(zc.capture_notice(true), PhaseOpened(1));
        // Four of the five zones are taken: the last one is announced even when its phase was already open.
        zc.zones[1][0].captured = true;
        zc.phase = 2;
        zc.zones[2][0].captured = true;
        assert_eq!(zc.capture_notice(false), PhaseOpened(2));
    }

    #[test]
    fn contest_transitions_are_sent_without_waiting_for_a_progress_update() {
        let data = esperanza();
        let mut zc = ZoneControl::new(data);
        zc.open_attackers();
        let a = feet(&data.phases[0].zones[0]);
        let start = crate::game::time::now();
        let contest = [(1, Team::Alpha, a), (2, Team::Bravo, a)];
        let attack = [(1, Team::Alpha, a)];
        assert!(zc.tick(start, &attack).points_changed);
        assert!(zc.tick(start + Duration::from_millis(20), &contest).points_changed);
        assert!(zc.zones[0][0].contested);
        assert_eq!(zc.zones[0][0].progress, 0.);
        assert!(zc.tick(start + Duration::from_millis(40), &attack).points_changed);
        assert!(!zc.zones[0][0].contested);
        // Progress accrues for the 60 ms the attacker held the zone alone after the contest.
        assert!(zc.tick(start + Duration::from_millis(100), &attack).points_changed);
        let expected = data.phases[0].zones[0].per_agent_progress * 0.8;
        assert!((zc.zones[0][0].progress - expected).abs() < 1e-6, "{}", zc.zones[0][0].progress);
    }

    /// Raw-ID bodies after the first capture, for the original decoders (`build/check-zone-control-codec.py`).
    fn raw_bodies() -> [Vec<u8>; 3] {
        let data = esperanza();
        let mut zc = ZoneControl::new(data);
        zc.open_defenders();
        zc.open_attackers();
        let a = feet(&data.phases[0].zones[0]);
        let mut now = crate::game::time::now();
        while zc.zones[0][0].progress < 0.3 { now += Duration::from_millis(100); zc.tick(now, &[(1, Team::Alpha, a), (2, Team::Alpha, a)]); }
        zc.zones[0][1].has_attackers = true;
        zc.zones[0][1].contested = true;
        let (mut roles, mut doors, mut points) = (Writer::default(), Writer::default(), Writer::default());
        write_roles(&mut roles, Team::Alpha, false);
        write_doors(&mut doors, &zc.open_doors());
        zc.write_points(&mut points);
        [roles.into_bytes(), doors.into_bytes(), points.into_bytes()]
    }

    #[test]
    fn raw_messages_match_the_natively_decoded_fixtures() {
        let [roles, doors, points] = raw_bodies();
        assert_eq!(roles, fixture!("season3-team-roles-raw"));
        assert_eq!(doors, fixture!("season3-zone-control-doors-raw"));
        assert_eq!(points, fixture!("season3-zone-control-points-raw"));
    }

    #[test]
    fn messages_name_only_announced_ids() {
        let build = season3();
        let mut zc = ZoneControl::new(esperanza());
        let mut ids = IdTable::default();
        ids.add(&zc.ids());
        zc.open_defenders();
        zc.open_attackers();
        assert!(!zc.points(build, &ids).is_empty());
        assert!(!zc.doors(build, &ids).is_empty());
        assert_eq!(!zc.roles(build).is_empty(), build.events.team_roles.is_some());
    }

    /// A kill box spans the entity matrix's [-0.5, 0.5] cube: at twice that size, the large boxes over 28 maps' skies
    /// would hold their spawns.
    #[test]
    fn kill_volumes_spare_every_spawn_and_cover_killstar_temples_water() {
        for build in [crate::build::season2(), season3()] {
            for map in &build.matchmaking.maps {
                let Some(loading) = &map.loading else { continue };
                let spawns = loading.spawns.values().flatten().flatten().chain(loading.respawns.values().flatten().flatten());
                for spawn in spawns {
                    assert!(!loading.kill_volumes.iter().any(|rows| inside_box(rows, spawn.position)), "{} {:?}", map.key, spawn.position);
                }
            }
        }
        let killstar = season3().matchmaking.maps.iter().find(|map| map.key == "killstar-temple").unwrap().loading.as_ref().unwrap();
        assert!(killstar.kill_volumes.iter().any(|rows| inside_box(rows, [770., 3., -770.])));
        assert!(!killstar.kill_volumes.iter().any(|rows| inside_box(rows, [770., 9., -770.])));
    }
}
