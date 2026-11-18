//! Domination (`scr_pvp_dom`): both teams capture points A, B and C; each owned point scores 1 for its team on every
//! tick of the shared score timer.

use std::time::{Duration, Instant};

use crate::build::{Build, Domination as Data, DominationPoint};
use crate::wire::{Id, IdTable, Writer};
use super::{team::{self, Team}, world::LOCAL_PLAYER};
use super::zone_control::{CAPTURE_POINTS, CONTESTED, ZONE_BELOW, inside_volume, volume_anchor};

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct PointState {
    owner: Option<Team>,
    /// The team whose capture `progress` measures: the owner's hold on an owned point (1 when secure, drained by the
    /// other team), or the partial capture of a neutral point.
    holder: Option<Team>,
    progress: f32,
    /// A point uses `myInitialPerAgentCapturePercent` until its first capture.
    captured_once: bool,
    /// The team changing the point's progress, if uncontested.
    captor: Option<Team>,
    contested: bool,
}

#[derive(Debug, Default, PartialEq)]
pub struct Update {
    /// Points that changed owner, with their new owner.
    pub captured: Vec<(i32, Team)>,
    /// Score the owned points earned on the shared score timer.
    pub score: [i32; 2],
    pub points_changed: bool,
}

pub struct Domination {
    data: &'static Data,
    points: Vec<PointState>,
    /// The points were sent: at player preparation, when the clients' volume listeners exist.
    published: bool,
    /// Capture and scoring start at InGame (`myBecomeActiveOnInGame`).
    active: bool,
    last_tick: Option<Instant>,
    /// Time since the shared score timer last fired.
    score_timer: Duration,
    dirty: bool,
}

impl Domination {
    pub fn new(data: &'static Data) -> Self {
        Self { data, points: vec![PointState::default(); data.points.len()], published: false, active: false, last_tick: None,
            score_timer: Duration::ZERO, dirty: true }
    }

    pub fn publish(&mut self) {
        self.published = true;
    }

    pub fn published(&self) -> bool {
        self.published
    }

    pub fn activate(&mut self) {
        self.published = true;
        self.active = true;
        self.dirty = true;
    }

    /// Where bots attack and defend: a spot inside each point.
    pub fn objectives(&self) -> Vec<[f32; 3]> {
        self.data.points.iter().map(|point| {
            let spot = volume_anchor(&point.polygon, point.floor, point.height);
            [spot[0], point.floor, spot[1]]
        }).collect()
    }

    pub fn tick(&mut self, now: Instant, soldiers: &[(Team, [f32; 3])]) -> Update {
        let mut update = Update::default();
        let elapsed = self.last_tick.replace(now).map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        if !self.active { return update; }
        for (point, state) in self.data.points.iter().zip(&mut self.points) {
            let count = |team| soldiers.iter().filter(|(t, feet)| *t == team && inside(point, *feet)).count() as u32;
            let (alpha, bravo) = (count(Team::Alpha), count(Team::Bravo));
            let before = *state;
            let present = match (alpha, bravo) {
                (0, 0) => None,
                (n, 0) => Some((Team::Alpha, n)),
                (0, n) => Some((Team::Bravo, n)),
                _ => { state.contested = true; state.captor = None; if *state != before { self.dirty = true; } continue; }
            };
            state.contested = false;
            let updates = elapsed.as_secs_f32() * 1000. / point.update_ms as f32;
            match present {
                Some((team, agents)) => {
                    let step = rate(point, state.captured_once, agents) * updates;
                    if state.holder == Some(team) || state.holder.is_none() {
                        // Build the team's own hold or capture.
                        state.holder = Some(team);
                        state.captor = (state.progress < 1.).then_some(team);
                        state.progress = (state.progress + step).min(1.);
                        if state.progress >= 1. && state.owner != Some(team) {
                            state.owner = Some(team);
                            state.captured_once = true;
                            state.captor = None;
                            update.captured.push((point.label, team));
                        }
                    } else {
                        // Clear the other team's hold or partial capture first.
                        state.captor = Some(team);
                        state.progress -= step;
                        if state.progress <= 0. {
                            if state.owner.is_some() {
                                // Casual rules: the point changes hands without a neutral state.
                                state.owner = Some(team);
                                state.holder = Some(team);
                                state.progress = 1.;
                                state.captured_once = true;
                                state.captor = None;
                                update.captured.push((point.label, team));
                            } else {
                                state.holder = None;
                                state.progress = 0.;
                            }
                        }
                    }
                }
                None => {
                    state.captor = None;
                    // An unoccupied owned point regenerates (`myDecayWhenUnoccupied` false); a neutral one keeps its progress.
                    if let Some(owner) = state.owner {
                        state.holder = Some(owner);
                        state.progress = (state.progress + rate(point, true, 1) * updates).min(1.);
                    }
                }
            }
            if *state != before { self.dirty = true; }
        }
        // `myUseSharedScoreTimer`: one timer for every point.
        let interval = Duration::from_millis(self.data.points[0].score_ms);
        self.score_timer += elapsed;
        while self.score_timer >= interval {
            self.score_timer -= interval;
            for state in &self.points {
                if let Some(owner) = state.owner { update.score[owner as usize] += 1; }
            }
        }
        update.points_changed = std::mem::take(&mut self.dirty);
        update
    }

    pub fn ids(&self) -> Vec<Id> {
        let mut ids = vec![Id::NULL];
        for (index, point) in self.data.points.iter().enumerate() {
            ids.extend([element(index), point.volume]);
        }
        ids
    }

    pub fn points(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        self.write_points(&mut w);
        w.into_message(build.events.object_state)
    }

    fn write_points(&self, w: &mut Writer<'_>) {
        w.int(0);
        w.uint(CAPTURE_POINTS);
        w.uint(u32::try_from(self.points.len()).expect("point count"));
        for (index, (point, state)) in self.data.points.iter().zip(&self.points).enumerate() {
            let centre = super::zone_control::polygon_centre(&point.polygon);
            w.id(element(index));
            w.id(point.volume);
            for value in [centre[0], point.floor, centre[1]] { w.float(value); }
            w.boolean(self.active);
            w.int(team::native(state.owner));
            w.int(team::native(state.captor));
            // Both teams may capture.
            w.uint(12);
            w.raw(&[0b11, 0]);
            w.boolean(state.contested);
            w.boolean(false);
            w.float(state.progress);
            w.int(point.label);
            w.int(0);
            // Without an owner, the capture ring takes the second team field's color.
            w.int(team::native(None));
            w.int(team::native(state.holder));
            w.int(if state.contested { CONTESTED } else { 0 });
            w.int(1);
        }
        w.boolean(false);
    }
}

fn inside(point: &DominationPoint, feet: [f32; 3]) -> bool {
    match &point.box_bounds {
        // The authored box, whose local cube is [-1, 1] on every axis. As with polygons, feet that sink up to
        // `ZONE_BELOW` under its bottom still count.
        Some(rows) => [feet, [feet[0], feet[1] + ZONE_BELOW, feet[2]]].iter().any(|p|
            rows.iter().all(|row| (row[0] * p[0] + row[1] * p[1] + row[2] * p[2] + row[3]).abs() <= 1.)),
        None => inside_volume(&point.polygon, point.floor, point.height, feet),
    }
}

/// Progress per update for `agents` on the point: one agent's rate, plus `myCaptureRateAgentMultiplier` of it for
/// each further agent up to `myAgentsForMaxCaptureBonus`.
fn rate(point: &DominationPoint, captured_once: bool, agents: u32) -> f32 {
    let base = if captured_once { point.per_agent_progress } else { point.initial_per_agent_progress };
    base * (1. + point.agent_multiplier * (agents.min(point.max_agents) - 1) as f32)
}

/// Session-scoped capture element IDs; the volume UID stays the client's lookup key.
fn element(index: usize) -> Id {
    Id { low: 0x7_0000_0000 | index as u64, ..LOCAL_PLAYER }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;

    fn broadcast_center() -> &'static Data {
        let map = season3().matchmaking.maps.iter().find(|map| map.key == "broadcast-center").unwrap();
        map.loading.as_ref().unwrap().domination.as_ref().unwrap()
    }

    fn feet(point: &DominationPoint) -> [f32; 3] {
        let spot = volume_anchor(&point.polygon, point.floor, point.height);
        [spot[0], point.floor, spot[1]]
    }

    fn run(dom: &mut Domination, now: &mut Instant, ms: u64, soldiers: &[(Team, [f32; 3])]) -> Update {
        let mut total = Update::default();
        for _ in 0..ms / 50 {
            *now += Duration::from_millis(50);
            let update = dom.tick(*now, soldiers);
            total.captured.extend(update.captured);
            for team in 0..2 { total.score[team] += update.score[team]; }
            total.points_changed |= update.points_changed;
        }
        total
    }

    #[test]
    fn a_neutral_point_takes_ten_seconds_alone_and_scores_every_second() {
        let data = broadcast_center();
        let mut dom = Domination::new(data);
        let mut now = Instant::now();
        let a = feet(&data.points[0]);
        assert_eq!(run(&mut dom, &mut now, 20_000, &[(Team::Alpha, a)]), Update::default(),
            "nothing happens before InGame");
        dom.activate();
        assert!(run(&mut dom, &mut now, 9_900, &[(Team::Alpha, a)]).captured.is_empty());
        let update = run(&mut dom, &mut now, 200, &[(Team::Alpha, a)]);
        assert_eq!(update.captured, vec![(1, Team::Alpha)]);
        assert_eq!(run(&mut dom, &mut now, 5_000, &[]).score, [5, 0]);
    }

    #[test]
    fn the_other_team_clears_an_owned_point_before_it_changes_hands_and_contests_stop_progress() {
        let data = broadcast_center();
        let mut dom = Domination::new(data);
        dom.activate();
        let mut now = Instant::now();
        let b = feet(&data.points[1]);
        run(&mut dom, &mut now, 10_200, &[(Team::Alpha, b)]);
        assert_eq!(dom.points[1].owner, Some(Team::Alpha));
        // Recapture at 0.02 per 100 ms: two Bravo agents take 1 / (0.02 * 1.25) updates = 4 s.
        run(&mut dom, &mut now, 2_000, &[(Team::Bravo, b), (Team::Bravo, b)]);
        assert!((dom.points[1].progress - 0.5).abs() < 0.01, "{}", dom.points[1].progress);
        assert_eq!(dom.points[1].captor, Some(Team::Bravo));
        run(&mut dom, &mut now, 3_000, &[(Team::Alpha, b), (Team::Bravo, b)]);
        assert!(dom.points[1].contested && (dom.points[1].progress - 0.5).abs() < 0.01);
        let update = run(&mut dom, &mut now, 2_050, &[(Team::Bravo, b), (Team::Bravo, b)]);
        assert_eq!(update.captured, vec![(2, Team::Bravo)]);
        assert_eq!((dom.points[1].owner, dom.points[1].progress), (Some(Team::Bravo), 1.));
    }

    #[test]
    fn an_abandoned_hold_regenerates() {
        let data = broadcast_center();
        let mut dom = Domination::new(data);
        dom.activate();
        let mut now = Instant::now();
        let c = feet(&data.points[2]);
        run(&mut dom, &mut now, 10_200, &[(Team::Bravo, c)]);
        run(&mut dom, &mut now, 2_500, &[(Team::Alpha, c)]);
        assert!(dom.points[2].progress < 0.6);
        run(&mut dom, &mut now, 3_000, &[]);
        assert_eq!((dom.points[2].owner, dom.points[2].progress), (Some(Team::Bravo), 1.));
    }

    #[test]
    fn a_tilted_box_point_counts_feet_inside_its_own_axes() {
        let map = season3().matchmaking.maps.iter().find(|map| map.key == "mayday").unwrap();
        let b = &map.loading.as_ref().unwrap().domination.as_ref().unwrap().points[1];
        assert!(b.box_bounds.is_some());
        // The authored centre and 0.4 of the long half-axis are inside; 0.8 is outside, as the client measured.
        assert!(inside(b, [443.29, 7.1, 406.13]));
        assert!(inside(b, [446.68, 7.1, 405.34]));
        assert!(!inside(b, [450.07, 7.1, 404.55]));
        assert!(!inside(b, [443.29, 2.0, 406.13]), "far below the box");
    }

    fn raw_points() -> Vec<u8> {
        let data = broadcast_center();
        let mut dom = Domination::new(data);
        dom.activate();
        let mut now = Instant::now();
        run(&mut dom, &mut now, 10_200, &[(Team::Alpha, feet(&data.points[0]))]);
        run(&mut dom, &mut now, 3_000, &[(Team::Bravo, feet(&data.points[1]))]);
        run(&mut dom, &mut now, 100, &[(Team::Alpha, feet(&data.points[2])), (Team::Bravo, feet(&data.points[2]))]);
        let mut w = Writer::default();
        dom.write_points(&mut w);
        w.into_bytes()
    }

    #[test]
    fn raw_points_match_the_natively_decoded_fixture() {
        assert_eq!(raw_points(), fixture!("season3-domination-points-raw"));
    }

    #[test]
    #[ignore = "writes the raw fixture"]
    fn write_raw_fixture() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("test/fixtures");
        std::fs::write(dir.join("season3-domination-points-raw.hex"), crate::wire::hex::encode(&raw_points())).unwrap();
    }
}
