//! Domination (`scr_pvp_dom`): both teams capture points A, B and C; each owned point scores 1 for its team on every
//! tick of the shared score timer.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::build::{Build, Domination as Data, DominationPoint};
use crate::wire::{Id, IdTable, Writer};
use super::{score_feedback::{Kind, ObjectiveBonus}, team::{self, Team}, world::LOCAL_PLAYER};
use super::zone_control::{CAPTURE_POINTS, CONTESTED, ZONE_BELOW, inside_box, inside_volume, volume_anchor};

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

/// Server policy: each second a soldier's presence moves its team's progress on a point earns one Capturing, Clearing
/// or Re-Capturing event; the game data gives these events no interval.
const PROGRESS_EVENT: Duration = Duration::from_secs(1);
/// `myMinPercentageForAgentContribution` of Domination v2.0 (20 %): the part of a capture that earns a soldier credit
/// when it is not on the point at the capture.
const MIN_CONTRIBUTION: f32 = 0.2;

/// A soldier's part in a point's capture.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Share {
    team: Team,
    /// The progress the soldier's presence added toward the current capture.
    progress: f32,
    /// Time on the point toward its next progress event.
    time: Duration,
    /// Time on the point while contested toward the next contesting-time second.
    contest_time: Duration,
    /// On the point while it is contested; Contesting scores once per contest.
    contesting: bool,
}

impl Share {
    fn new(team: Team) -> Self {
        Self { team, progress: 0., time: Duration::ZERO, contest_time: Duration::ZERO, contesting: false }
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Update {
    /// Points that changed owner, with their new owner.
    pub captured: Vec<(i32, Team)>,
    /// Score events for players (connections), with the point they concern.
    pub events: Vec<(usize, Kind, Id)>,
    /// Whole seconds each player spent contesting a point this tick.
    pub contesting_seconds: Vec<usize>,
    /// Score the owned points earned on the shared score timer.
    pub score: [i32; 2],
    pub points_changed: bool,
}

pub struct Domination {
    data: &'static Data,
    points: Vec<PointState>,
    /// Each point's soldiers by connection.
    shares: Vec<HashMap<usize, Share>>,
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
        Self { data, points: vec![PointState::default(); data.points.len()], shares: vec![HashMap::new(); data.points.len()],
            published: false, active: false, last_tick: None, score_timer: Duration::ZERO, dirty: true }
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

    /// Where bots attack and defend: a spot inside each point, and the team holding it unchallenged.
    pub fn objectives(&self) -> Vec<super::bots::Objective> {
        self.data.points.iter().zip(&self.points).map(|(point, state)| {
            let spot = volume_anchor(&point.polygon, point.floor, point.height);
            let held_by = state.owner.filter(|&owner| !state.contested && state.holder == Some(owner) && state.captor.is_none() && state.progress >= 1.);
            super::bots::Objective { spot: [spot[0], point.floor, spot[1]], held_by, captor: state.captor, contested: state.contested }
        }).collect()
    }

    /// Each capture point's world position and current owner, for weighted spawn scoring (`pvpspawnsettings.juice`).
    pub fn capture_points(&self) -> Vec<([f32; 3], Option<Team>)> {
        self.data.points.iter().zip(&self.points).map(|(point, state)| {
            let spot = volume_anchor(&point.polygon, point.floor, point.height);
            ([spot[0], point.floor, spot[1]], state.owner)
        }).collect()
    }

    /// The objective bonus of a kill by a soldier of `killer` standing at `killer_feet`, of an enemy at `victim_feet`:
    /// the first point either stands in decides it.
    pub fn kill_bonus(&self, killer: Team, killer_feet: [f32; 3], victim_feet: [f32; 3]) -> Option<ObjectiveBonus> {
        if !self.active { return None; }
        let (_, state) = self.data.points.iter().zip(&self.points)
            .find(|(point, _)| inside(point, victim_feet) || inside(point, killer_feet))?;
        Some(if state.owner == Some(killer) { ObjectiveBonus::Defensive } else { ObjectiveBonus::Offensive })
    }

    /// Advances capture from the living soldiers (connection, team and feet).
    pub fn tick(&mut self, now: Instant, soldiers: &[(usize, Team, [f32; 3])]) -> Update {
        let mut update = Update::default();
        let elapsed = self.last_tick.replace(now).map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        if !self.active { return update; }
        for (index, (point, state)) in self.data.points.iter().zip(&mut self.points).enumerate() {
            let on_point: Vec<(usize, Team)> = soldiers.iter().filter(|(_, _, feet)| inside(point, *feet))
                .map(|&(conn, team, _)| (conn, team)).collect();
            let shares = &mut self.shares[index];
            for (conn, share) in shares.iter_mut() {
                if !on_point.iter().any(|(on, _)| on == conn) { (share.time, share.contesting) = (Duration::ZERO, false); }
            }
            let count = |team| on_point.iter().filter(|(_, t)| *t == team).count() as u32;
            let (alpha, bravo) = (count(Team::Alpha), count(Team::Bravo));
            let before = *state;
            let present = match (alpha, bravo) {
                (0, 0) => None,
                (n, 0) => Some((Team::Alpha, n)),
                (0, n) => Some((Team::Bravo, n)),
                _ => {
                    state.contested = true;
                    state.captor = None;
                    for &(conn, team) in &on_point {
                        let share = shares.entry(conn).or_insert(Share::new(team));
                        share.time = Duration::ZERO;
                        if !share.contesting { update.events.push((conn, Kind::Contesting, element(index))); }
                        share.contesting = true;
                        share.contest_time += elapsed;
                        while share.contest_time >= PROGRESS_EVENT {
                            share.contest_time -= PROGRESS_EVENT;
                            update.contesting_seconds.push(conn);
                        }
                    }
                    if *state != before { self.dirty = true; }
                    continue;
                }
            };
            state.contested = false;
            for share in shares.values_mut() {
                share.contesting = false;
                share.contest_time = Duration::ZERO;
            }
            let updates = elapsed.as_secs_f32() * 1000. / point.update_ms as f32;
            match present {
                Some((team, agents)) => {
                    let step = rate(point, state.captured_once, agents) * updates;
                    // What the team's presence does: clear the other team's hold first, take the point, or restore
                    // its own hold.
                    let event = if state.holder.is_some_and(|holder| holder != team) { Some(Kind::Clearing) }
                        else if state.owner != Some(team) { Some(Kind::Capturing) }
                        else if state.progress < 1. { Some(Kind::ReCapturing) }
                        else { None };
                    for &(conn, _) in &on_point {
                        let share = shares.entry(conn).or_insert(Share::new(team));
                        let Some(event) = event else { share.time = Duration::ZERO; continue };
                        if event != Kind::ReCapturing { share.progress += step / agents as f32; }
                        share.time += elapsed;
                        while share.time >= PROGRESS_EVENT {
                            share.time -= PROGRESS_EVENT;
                            update.events.push((conn, event, element(index)));
                        }
                    }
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
                            credit(&mut update.events, shares, team, &on_point, index, Kind::Captured, Kind::CaptureAssist);
                        }
                    } else {
                        // Clear the other team's hold or partial capture first.
                        state.captor = Some(team);
                        state.progress -= step;
                        if state.progress <= 0. {
                            // The point turns neutral and stops scoring; the clearing team then captures it from nothing.
                            // A neutral point's partial capture is gone too, and with it its soldiers' part in it.
                            state.holder = None;
                            state.progress = 0.;
                            if state.owner.take().is_some() {
                                self.dirty = true;
                                credit(&mut update.events, shares, team, &on_point, index, Kind::Cleared, Kind::ClearAssist);
                            }
                            for share in shares.values_mut() { share.progress = 0.; }
                        }
                    }
                }
                None => {
                    // An unoccupied point keeps its progress (`myDecayWhenUnoccupied` false) rather than decaying or auto-recharging.
                    state.captor = None;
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

/// A finished capture or clearing: `done` for `team`'s soldiers on the point, `assist` for those whose presence added
/// `MIN_CONTRIBUTION` of it before they left the point. It ends everyone's part.
fn credit(events: &mut Vec<(usize, Kind, Id)>, shares: &mut HashMap<usize, Share>, team: Team, on_point: &[(usize, Team)],
    index: usize, done: Kind, assist: Kind) {
    for &(conn, on_team) in on_point {
        if on_team == team { events.push((conn, done, element(index))); }
    }
    for (&conn, share) in shares.iter_mut() {
        if share.team == team && !on_point.iter().any(|&(on, _)| on == conn) && share.progress >= MIN_CONTRIBUTION {
            events.push((conn, assist, element(index)));
        }
        share.progress = 0.;
    }
}

fn inside(point: &DominationPoint, feet: [f32; 3]) -> bool {
    match &point.box_bounds {
        // The authored box, whose local cube is [-1, 1] on every axis. As with polygons, feet that sink up to
        // `ZONE_BELOW` under its bottom still count.
        Some(rows) => [feet, [feet[0], feet[1] + ZONE_BELOW, feet[2]]].into_iter().any(|p| inside_box(rows, p)),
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

    /// Ticks every 50 ms; soldiers are numbered by team and place: Alpha from 0, Bravo from 100.
    fn run(dom: &mut Domination, now: &mut Instant, ms: u64, soldiers: &[(Team, [f32; 3])]) -> Update {
        let soldiers: Vec<_> = soldiers.iter().enumerate().map(|(index, &(team, feet))| (team as usize * 100 + index, team, feet)).collect();
        let mut total = Update::default();
        for _ in 0..ms / 50 {
            *now += Duration::from_millis(50);
            let update = dom.tick(*now, &soldiers);
            total.captured.extend(update.captured);
            total.events.extend(update.events);
            for team in 0..2 { total.score[team] += update.score[team]; }
            total.points_changed |= update.points_changed;
        }
        total
    }

    fn count(update: &Update, conn: usize, kind: Kind) -> usize {
        update.events.iter().filter(|&&(to, event, _)| to == conn && event == kind).count()
    }

    #[test]
    fn capturing_scores_every_second_and_the_capture_credits_the_soldiers_on_the_point_and_those_who_helped() {
        let data = broadcast_center();
        let mut dom = Domination::new(data);
        dom.activate();
        let mut now = crate::game::time::now();
        let (a, away) = (feet(&data.points[0]), feet(&data.points[2]));
        // Two Alpha soldiers capture together at 1.25 times one's rate; the second leaves after 4 s, having added 25 %.
        let together = run(&mut dom, &mut now, 4_050, &[(Team::Alpha, a), (Team::Alpha, a)]);
        assert_eq!((count(&together, 0, Kind::Capturing), count(&together, 1, Kind::Capturing)), (4, 4));
        let update = run(&mut dom, &mut now, 6_000, &[(Team::Alpha, a), (Team::Alpha, away)]);
        assert_eq!(update.captured, vec![(1, Team::Alpha)]);
        assert_eq!(count(&update, 0, Kind::Captured), 1);
        assert_eq!(count(&update, 1, Kind::CaptureAssist), 1);
        assert_eq!(count(&update, 1, Kind::Captured), 0);
        // A held point earns nothing more; Bravo clears it and contests score once per contest.
        let held = run(&mut dom, &mut now, 3_000, &[(Team::Alpha, a)]);
        assert!(held.events.is_empty(), "{:?}", held.events);
        let clearing = run(&mut dom, &mut now, 2_000, &[(Team::Bravo, a)]);
        assert_eq!(count(&clearing, 100, Kind::Clearing), 2);
        let contest = run(&mut dom, &mut now, 3_000, &[(Team::Alpha, a), (Team::Bravo, a)]);
        assert_eq!((count(&contest, 0, Kind::Contesting), count(&contest, 101, Kind::Contesting)), (1, 1));
        assert_eq!(contest.events.len(), 2, "no progress events while contested");
        let restoring = run(&mut dom, &mut now, 1_000, &[(Team::Alpha, a)]);
        assert_eq!(count(&restoring, 0, Kind::ReCapturing), 1);
    }

    #[test]
    fn kills_in_a_point_defend_it_for_its_owner_and_attack_it_otherwise() {
        let data = broadcast_center();
        let mut dom = Domination::new(data);
        let mut now = crate::game::time::now();
        let (a, b) = (feet(&data.points[0]), feet(&data.points[1]));
        let open = [a[0] + 500., a[1], a[2]];
        dom.activate();
        run(&mut dom, &mut now, 10_200, &[(Team::Alpha, a)]);
        assert_eq!(dom.kill_bonus(Team::Alpha, open, a), Some(ObjectiveBonus::Defensive));
        assert_eq!(dom.kill_bonus(Team::Bravo, a, open), Some(ObjectiveBonus::Offensive));
        assert_eq!(dom.kill_bonus(Team::Alpha, open, b), Some(ObjectiveBonus::Offensive), "a neutral point");
        assert_eq!(dom.kill_bonus(Team::Alpha, open, open), None);
    }

    #[test]
    fn a_neutral_point_takes_ten_seconds_alone_and_scores_every_second() {
        let data = broadcast_center();
        let mut dom = Domination::new(data);
        let mut now = crate::game::time::now();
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
    fn the_other_team_clears_an_owned_point_to_neutral_then_captures_it_and_contests_stop_progress() {
        let data = broadcast_center();
        let mut dom = Domination::new(data);
        dom.activate();
        let mut now = crate::game::time::now();
        let b = feet(&data.points[1]);
        run(&mut dom, &mut now, 10_200, &[(Team::Alpha, b)]);
        assert_eq!(dom.points[1].owner, Some(Team::Alpha));
        // Clearing at 0.02 per 100 ms: two Bravo agents drain the hold in 1 / (0.02 * 1.25) updates = 4 s.
        run(&mut dom, &mut now, 2_000, &[(Team::Bravo, b), (Team::Bravo, b)]);
        assert!((dom.points[1].progress - 0.5).abs() < 0.01, "{}", dom.points[1].progress);
        assert_eq!(dom.points[1].captor, Some(Team::Bravo));
        run(&mut dom, &mut now, 3_000, &[(Team::Alpha, b), (Team::Bravo, b)]);
        assert!(dom.points[1].contested && (dom.points[1].progress - 0.5).abs() < 0.01);
        let cleared = run(&mut dom, &mut now, 2_050, &[(Team::Bravo, b), (Team::Bravo, b)]);
        assert!(cleared.captured.is_empty());
        assert_eq!(dom.points[1].owner, None, "a cleared point turns neutral");
        assert_eq!(count(&cleared, 100, Kind::Cleared) + count(&cleared, 101, Kind::Cleared), 2);
        assert_eq!(run(&mut dom, &mut now, 3_000, &[]).score, [0, 0], "and scores for nobody");
        let update = run(&mut dom, &mut now, 4_050, &[(Team::Bravo, b), (Team::Bravo, b)]);
        assert_eq!(update.captured, vec![(2, Team::Bravo)]);
        assert_eq!((dom.points[1].owner, dom.points[1].progress), (Some(Team::Bravo), 1.));
    }

    #[test]
    fn an_abandoned_partial_clear_keeps_its_progress() {
        let data = broadcast_center();
        let mut dom = Domination::new(data);
        dom.activate();
        let mut now = crate::game::time::now();
        let c = feet(&data.points[2]);
        run(&mut dom, &mut now, 10_200, &[(Team::Bravo, c)]);
        run(&mut dom, &mut now, 2_500, &[(Team::Alpha, c)]);
        let after_clear = dom.points[2].progress;
        assert!(after_clear < 0.6);
        run(&mut dom, &mut now, 3_000, &[]);
        assert_eq!((dom.points[2].owner, dom.points[2].progress), (Some(Team::Bravo), after_clear));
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
        let mut now = crate::game::time::now();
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
