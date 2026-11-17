//! Zone Control (`scr_pvp_ctrl2`): Alpha attacks, Bravo defends. The attackers capture every zone of the
//! current phase to open the next; capturing the last phase wins, the defenders win when time runs out.
//! Each captured zone scores one point for the attackers (`UseCaptureCountInsteadofScore`).

use std::time::{Duration, Instant};

use crate::build::{Build, CaptureZone, ZoneControl as Data};
use crate::wire::{Id, IdTable, Writer};
use super::{team::Team, world::LOCAL_PLAYER};

/// `PvPGameModeTeam`'s None; the twelve teams before it are Alpha, Bravo, Charlie...
const NO_TEAM: i32 = 12;
/// `PvPGameModeTeamRole`.
const ATTACKER: i32 = 1;
const DEFENDER: i32 = 2;
/// Object-state collections (`21774c0`): interactions (section 3) and capture points (section 21).
const INTERACTIONS: u32 = 1 << 1;
const CAPTURE_POINTS: u32 = 1 << 26;
/// `BCShared:PvPCapturePointContestedStates`; the Zone Control HUD shows any non-zero state as contested.
const CONTESTED: i32 = 6;
/// Players count inside a zone from below its floor (feet on slopes) up to this far above its authored height.
const ZONE_BELOW: f32 = 1.5;
const ZONE_ABOVE: f32 = 3.;
/// Progress updates reach clients at most this often.
const SEND_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct ZoneState {
    progress: f32,
    captured: bool,
    attackers: u32,
    defenders: u32,
}

/// What changed in one update.
#[derive(Debug, Default, PartialEq)]
pub struct Update {
    /// Zones captured in this update.
    pub captured: u32,
    /// The attackers' score changed: the summed capture progress of every zone, in percentage points.
    pub score: Option<i32>,
    /// The phase whose doors just opened.
    pub opened_phase: Option<usize>,
    /// Point states changed and should be sent.
    pub points_changed: bool,
}

pub struct ZoneControl {
    data: &'static Data,
    phase: usize,
    zones: Vec<Vec<ZoneState>>,
    next_update: Option<Instant>,
    sent: Option<Instant>,
    dirty: bool,
    /// Door states every client has: defenders' first doors open at PlayerPreparation, every other phase's at InGame
    /// or when the phase starts.
    defenders_out: bool,
    attackers_out: bool,
    reported_score: i32,
}

impl ZoneControl {
    pub fn new(data: &'static Data) -> Self {
        Self { zones: data.phases.iter().map(|phase| vec![ZoneState::default(); phase.zones.len()]).collect(), data, phase: 0,
            next_update: None, sent: None, dirty: true, defenders_out: false, attackers_out: false,
            reported_score: 0 }
    }

    /// The current phase, for its spawn sectors.
    pub fn phase(&self) -> usize {
        self.phase.min(self.data.phases.len() - 1)
    }

    /// The respawn sector of `team` in the current phase: attacker and defender waves alternate (sectors 3, 4, 5...).
    pub fn respawn_sector(&self, team: Team) -> usize {
        2 * self.phase() + team as usize
    }

    pub fn open_defenders(&mut self) {
        self.defenders_out = true;
    }

    pub fn open_attackers(&mut self) {
        self.attackers_out = true;
        self.dirty = true;
    }

    /// Advances capture progress at the zones' update rate from the living soldiers' feet.
    pub fn tick(&mut self, now: Instant, soldiers: &[(Team, [f32; 3])]) -> Update {
        let mut update = Update::default();
        if self.phase >= self.data.phases.len() || !self.attackers_out { return update; }
        let zones = &self.data.phases[self.phase].zones;
        let interval = Duration::from_millis(zones[0].update_ms);
        let next = *self.next_update.get_or_insert(now + interval);
        if now >= next {
            self.next_update = Some(next + interval);
            for (zone, state) in zones.iter().zip(&mut self.zones[self.phase]) {
                if state.captured { continue; }
                let count = |team| soldiers.iter().filter(|(t, feet)| *t == team && inside(zone, *feet)).count() as u32;
                let (attackers, defenders) = (count(Team::Alpha), count(Team::Bravo));
                if (attackers, defenders) != (state.attackers, state.defenders) { self.dirty = true; }
                (state.attackers, state.defenders) = (attackers, defenders);
                // Defenders stop the capture without reversing it (`myPerAgentRecapturePercent` 0, no decay).
                if attackers == 0 || defenders > 0 { continue; }
                state.progress = (state.progress + zone.per_agent_progress * attackers.min(zone.max_agents) as f32).min(1.);
                self.dirty = true;
                if state.progress >= 1. {
                    state.captured = true;
                    update.captured += 1;
                }
            }
            if self.zones[self.phase].iter().all(|state| state.captured) {
                self.phase += 1;
                self.next_update = None;
                if self.phase < self.data.phases.len() { update.opened_phase = Some(self.phase); }
            }
        }
        let score = self.score();
        if score != self.reported_score {
            self.reported_score = score;
            update.score = Some(score);
        }
        if self.dirty && self.sent.is_none_or(|sent| now.duration_since(sent) >= SEND_INTERVAL || update.captured > 0) {
            self.dirty = false;
            self.sent = Some(now);
            update.points_changed = true;
        }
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
            ids.extend(phase.attacker_doors.iter().chain(&phase.defender_doors));
        }
        ids
    }

    /// Alpha attacks and Bravo defends; other native teams have no role.
    pub fn roles(build: &Build) -> Vec<u8> {
        let Some(opcode) = build.events.team_roles else { return Vec::new() };
        let mut w = Writer::default();
        write_roles(&mut w);
        w.into_message(opcode)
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

    /// The capture points of the phases reached so far (`2176310` records); the current phase's are active.
    pub fn points(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        self.write_points(&mut w);
        w.into_message(build.events.object_state)
    }

    fn write_points(&self, w: &mut Writer<'_>) {
        w.int(0);
        w.uint(CAPTURE_POINTS);
        let count = self.all_zones().count();
        w.uint(u32::try_from(count).expect("zone count"));
        for (index, (phase, zone, state)) in self.all_zones().enumerate() {
            // Every point stays active until captured; points of later phases (and all before play) are locked.
            let active = !state.captured;
            let locked = state.captured || phase > self.phase || !self.attackers_out;
            let capturing = !locked && state.attackers > 0;
            let contested = capturing && state.defenders > 0;
            let centre = centre(zone);
            w.id(element(index));
            w.id(zone.volume);
            for value in [centre[0], zone.floor, centre[1]] { w.float(value); }
            w.boolean(active);
            // The defenders own every point; the HUD shows a captured point by its end of activity.
            w.int(Team::Bravo as i32);
            w.int(if capturing { Team::Alpha as i32 } else { NO_TEAM });
            // The teams that may capture: a 12-bit set holding Alpha.
            w.uint(12);
            w.raw(&[1, 0]);
            w.boolean(contested);
            w.boolean(locked);
            // The HUD marks an inactive point without progress as captured.
            let progress = if state.captured { 0. } else { state.progress };
            w.float(progress);
            w.int(zone.label);
            w.int(((progress * zone.segments as f32) as i32).min(zone.segments));
            w.int(NO_TEAM);
            w.int(NO_TEAM);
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

fn write_roles(w: &mut Writer<'_>) {
    for team in 0..12 {
        w.int(match team { 0 => ATTACKER, 1 => DEFENDER, _ => 0 });
    }
    w.boolean(false);
}

fn write_doors(w: &mut Writer<'_>, open: &[Id]) {
    w.int(0); // Persistent state group.
    w.uint(INTERACTIONS);
    w.uint(u32::try_from(open.len()).expect("door count"));
    for &prop in open {
        // Interaction (`2176940`): prop, player owner, component byte; then state, three flags, deadline, participants.
        w.id(prop);
        w.id(Id::NULL);
        w.byte(0);
        w.int(1);
        w.boolean(false);
        w.boolean(false);
        w.boolean(false);
        w.uint(0);
        w.empty();
    }
    w.boolean(false); // No resource preprocessing.
}

/// Session-scoped capture element IDs; the volume UID stays the client's lookup key.
fn element(index: usize) -> Id {
    Id { low: 0x7_0000_0000 | index as u64, ..LOCAL_PLAYER }
}

fn centre(zone: &CaptureZone) -> [f32; 2] {
    let n = zone.polygon.len() as f32;
    [zone.polygon.iter().map(|p| p[0]).sum::<f32>() / n, zone.polygon.iter().map(|p| p[1]).sum::<f32>() / n]
}

fn inside(zone: &CaptureZone, feet: [f32; 3]) -> bool {
    if feet[1] < zone.floor - ZONE_BELOW || feet[1] > zone.floor + zone.height + ZONE_ABOVE { return false; }
    // Even-odd ray cast in X/Z.
    let (x, z) = (feet[0], feet[2]);
    let mut hit = false;
    let mut previous = zone.polygon[zone.polygon.len() - 1];
    for &corner in &zone.polygon {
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
        let start = Instant::now();
        assert_eq!(zc.tick(start + Duration::from_secs(5), &[(Team::Alpha, feet(&data.phases[0].zones[0]))]), Update::default(),
            "nothing is captured before the attackers leave their spawn");
        zc.open_attackers();
        let mut now = start;
        let mut step = |zc: &mut ZoneControl, soldiers: &[(Team, [f32; 3])]| { now += Duration::from_millis(100); zc.tick(now, soldiers) };
        let a = feet(&data.phases[0].zones[0]);
        // One attacker adds 0.00167 per update: about 60 s.
        let mut captured = 0;
        let mut updates = 0;
        while captured == 0 { captured = step(&mut zc, &[(Team::Alpha, a)]).captured; updates += 1; }
        assert!((590..=610).contains(&updates), "{updates} updates");
        // A defender in the zone holds its progress.
        let b = feet(&data.phases[0].zones[1]);
        for _ in 0..50 { step(&mut zc, &[(Team::Alpha, b), (Team::Bravo, b)]); }
        assert_eq!(zc.zones[0][1].progress, 0.);
        let mut opened = None;
        while opened.is_none() { opened = step(&mut zc, &[(Team::Alpha, b), (Team::Alpha, b), (Team::Alpha, b), (Team::Alpha, b)]).opened_phase; }
        assert_eq!((opened, zc.phase(), zc.respawn_sector(Team::Bravo)), (Some(1), 1, 3));
    }

    /// Raw-ID bodies after the first capture, for the original decoders (`build/check-zone-control-codec.py`).
    fn raw_bodies() -> [Vec<u8>; 3] {
        let data = esperanza();
        let mut zc = ZoneControl::new(data);
        zc.open_defenders();
        zc.open_attackers();
        let a = feet(&data.phases[0].zones[0]);
        let mut now = Instant::now();
        while zc.zones[0][0].progress < 0.3 { now += Duration::from_millis(100); zc.tick(now, &[(Team::Alpha, a), (Team::Alpha, a)]); }
        zc.zones[0][1].attackers = 1;
        zc.zones[0][1].defenders = 1;
        let (mut roles, mut doors, mut points) = (Writer::default(), Writer::default(), Writer::default());
        write_roles(&mut roles);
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
    #[ignore = "writes the raw fixtures"]
    fn write_raw_fixtures() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("test/fixtures");
        for (name, bytes) in ["season3-team-roles-raw", "season3-zone-control-doors-raw", "season3-zone-control-points-raw"].iter().zip(raw_bodies()) {
            std::fs::write(dir.join(format!("{name}.hex")), crate::wire::hex::encode(&bytes)).unwrap();
        }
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
        assert_eq!(ZoneControl::roles(build).len() > 0, build.events.team_roles.is_some());
    }
}
