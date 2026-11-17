//! A signed match destination and its build-specific, authored loading data.
use anyhow::{Context, ensure};
use serde::Deserialize;
use std::time::{Duration, Instant};

use crate::{build::{Build, Codec, MapLoading, MatchMap, MatchMode}, content::Spawn, wire::Id};
use super::{match_info::{self, GameModeState}, playlists::TeamLayout, team::Team};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Placement {
    pub id: String,
    pub map: String,
    pub mode: String,
    pub capacity: usize,
    pub roster_size: usize,
    pub team: usize,
    pub slot: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    pub id: Id,
    pub map: &'static MatchMap,
    pub mode: &'static MatchMode,
    pub loading: &'static MapLoading,
    pub capacity: usize,
    pub roster_size: usize,
    pub rules: &'static crate::build::MatchRules,
    pub team: Team,
    pub spawn: Spawn,
    pub respawns: &'static [Vec<Spawn>],
}

impl Plan {
    pub fn admit(build: &'static Build, signed_id: Id, placement: Placement) -> anyhow::Result<Self> {
        ensure!(crate::tickets::profile_id(&placement.id) && placement.id.len() == 36, "invalid match ID");
        let id = Id::from_guid(&placement.id.replace('-', ""))?;
        ensure!(id == signed_id && id != Id::NULL, "the assignment does not match the signed destination");
        ensure!((2..=12).contains(&placement.capacity) && placement.capacity.is_multiple_of(2)
            && placement.team < 2 && placement.slot < placement.capacity / 2
            && (1..=placement.capacity).contains(&placement.roster_size), "invalid match team placement");
        let map = build.matchmaking.maps.iter().find(|m| m.key == placement.map).context("unknown match map")?;
        let mode = build.matchmaking.modes.iter().find(|m| m.key == placement.mode).context("unknown match mode")?;
        ensure!(map.modes.contains(&mode.key), "incompatible match map and mode");
        let loading = map.loading.as_ref().context("the map's loading data is not reconstructed")?;
        let rules = mode.rules.as_ref().context("the match clock is not reconstructed")?;
        ensure!(!rules.attack_defend || loading.zone_control.is_some(), "the map's objectives are not reconstructed");
        let spawn = loading.spawns.get(&mode.key).context("the mode's initial spawns are not reconstructed")?
            [placement.team][placement.slot];
        let respawns = loading.respawns.get(&mode.key).filter(|sectors| !sectors.is_empty() && sectors.iter().all(|points| !points.is_empty()))
            .context("the mode's respawn sectors are not reconstructed")?;
        Ok(Self { id, map, mode, loading, rules, capacity: placement.capacity, roster_size: placement.roster_size,
            team: if placement.team == 0 { Team::Alpha } else { Team::Bravo }, spawn, respawns })
    }

    pub fn info(&self, build: &Build, ids: &crate::wire::IdTable) -> Vec<u8> {
        match_info::match_definition(build, ids, self.mode, Some(self.map), &self.teams(), self.rules.score_limit, self.mode.playlist)
    }

    /// S2 playlists have no `myRejoinMatchmaking`: its post-game handler (`2f7abd0`) queues again for any match playlist
    /// it finds in the catalog. Naming no playlist there releases it as S3's cleared flag does.
    pub(super) fn results(&self, build: &Build, ids: &crate::wire::IdTable, scores: [i32; 2], winners: &[Team], local: Option<Team>,
        rows: &[match_info::ResultRow<'_>]) -> Vec<u8> {
        let mut frames = if build.codec == Codec::Season2 {
            match_info::match_definition(build, ids, self.mode, Some(self.map), &self.teams(), self.rules.score_limit, Id::NULL)
        } else { Vec::new() };
        frames.extend(match_info::match_results(build, ids, &match_info::Results { mode: self.mode, map: self.map, teams: &self.teams(),
            score_limit: self.rules.score_limit, scores, winners, local, rows }));
        frames
    }

    fn teams(&self) -> [TeamLayout<'static>; 2] {
        let capacity = (self.capacity / 2) as i32;
        [TeamLayout { name: "Alpha", capacity, bots: &[] }, TeamLayout { name: "Bravo", capacity, bots: &[] }]
    }
}

#[cfg(test)]
pub(crate) fn test_plan(build: &'static Build, instance: u64, team: usize, slot: usize, capacity: usize) -> Plan {
    let id = Id { low: 0, high: instance };
    let text = format!("00000000-0000-0000-0000-{instance:012x}");
    Plan::admit(build, id, Placement { id: text, map: "arena".into(), mode: "tdm".into(), capacity, roster_size: capacity, team, slot }).unwrap()
}

pub(super) struct Flow {
    rules: &'static crate::build::MatchRules,
    expected: usize,
    state: GameModeState,
    since: Instant,
    sent: Option<Instant>,
    /// Alpha and Bravo.
    scores: [i32; 2],
    /// The InGame phase's length; the host can change the time left.
    game_duration: Duration,
    fast: bool,
}

pub(super) struct Snapshot {
    pub state: GameModeState,
    pub duration: Duration,
    pub elapsed: Duration,
}

impl Flow {
    pub fn new(plan: Plan, now: Instant) -> Self {
        Self { rules: plan.rules, expected: plan.roster_size, state: GameModeState::WaitingForPlayers, since: now, sent: None,
            scores: [0; 2], fast: false, game_duration: Duration::from_millis(plan.rules.state_durations_ms[GameModeState::InGame as usize]) }
    }

    pub fn fast_start(&mut self) {
        self.fast = true;
        self.game_duration = Duration::from_secs(3600);
        self.sent = None;
    }

    /// Gives the running match `left` from now on.
    pub fn set_time_left(&mut self, now: Instant, left: Duration) -> anyhow::Result<Snapshot> {
        anyhow::ensure!(self.state == GameModeState::InGame, "the match has not started");
        self.game_duration = now.duration_since(self.since) + left;
        self.sent = Some(now);
        Ok(self.current(now))
    }

    /// The team with the higher score; none on a draw. In attack/defend modes Alpha wins only at the score limit.
    pub fn winners(&self) -> Vec<Team> {
        if self.rules.attack_defend {
            return vec![if self.scores[0] >= self.rules.score_limit { Team::Alpha } else { Team::Bravo }];
        }
        match self.scores[0].cmp(&self.scores[1]) {
            std::cmp::Ordering::Greater => vec![Team::Alpha],
            std::cmp::Ordering::Less => vec![Team::Bravo],
            std::cmp::Ordering::Equal => Vec::new(),
        }
    }

    pub fn scores(&self) -> [i32; 2] {
        self.scores
    }

    pub fn in_game(&self) -> bool {
        self.state == GameModeState::InGame
    }

    pub fn set_scores(&mut self, scores: [i32; 2]) {
        self.scores = scores;
    }

    /// The original TDM script scores another team's kill only while the match runs; None when nothing changed.
    pub fn score_kill(&mut self, team: Team) -> Option<[i32; 2]> {
        if self.state != GameModeState::InGame || self.rules.kill_score == 0 { return None; }
        self.scores[team as usize] = self.scores[team as usize].saturating_add(self.rules.kill_score);
        Some(self.scores)
    }

    pub fn depart(&mut self) { self.expected = self.expected.saturating_sub(1); }

    pub fn current(&self, now: Instant) -> Snapshot {
        Snapshot { state: self.state, duration: self.duration(self.state), elapsed: now.duration_since(self.since) }
    }

    fn duration(&self, state: GameModeState) -> Duration {
        match state {
            GameModeState::InGame => self.game_duration,
            // The PC clients show this phase as a "[Dev] Map Selection" screen; it is passed
            // through, because leaving it restores physics disabled by WaitingForPlayers.
            GameModeState::LoadoutSelection => Duration::ZERO,
            GameModeState::FactionAndLoadoutSelection if self.fast => Duration::from_secs(3),
            GameModeState::MapIntro | GameModeState::PreGamePlayerPresentation | GameModeState::RoundStart | GameModeState::PlayerPreparation
                if self.fast => Duration::from_millis(250),
            _ => Duration::from_millis(self.rules.state_durations_ms[state as usize]),
        }
    }

    pub fn tick(&mut self, now: Instant, loaded: usize) -> Vec<Snapshot> {
        let mut snapshots = Vec::new();
        // The match ends when its time runs out or a team reaches the score limit.
        if self.state == GameModeState::InGame {
            let elapsed = now.duration_since(self.since);
            if elapsed >= self.game_duration || self.scores.iter().any(|&score| score >= self.rules.score_limit) {
                self.state = GameModeState::PostRoundLogic;
                self.since += elapsed.min(self.game_duration);
                snapshots.push(self.current(now));
            }
        }
        if self.state == GameModeState::WaitingForPlayers && loaded > 0 &&
            (loaded >= self.expected || now.duration_since(self.since) >= Duration::from_millis(self.rules.state_durations_ms[4])) {
            self.state = GameModeState::LoadoutSelection;
            self.since = now;
            snapshots.push(self.current(now));
        }
        // With the game-server lobby switches, PostGameCleanUp makes each client leave (event 230, Finished).
        while !matches!(self.state, GameModeState::WaitingForPlayers | GameModeState::InGame | GameModeState::PostGameCleanUp) {
            let duration = self.duration(self.state);
            if now.duration_since(self.since) < duration { break; }
            self.since += duration;
            self.state = match self.state {
                GameModeState::LoadoutSelection => GameModeState::MapIntro,
                GameModeState::MapIntro => GameModeState::PreGamePlayerPresentation,
                GameModeState::PreGamePlayerPresentation => GameModeState::FactionAndLoadoutSelection,
                GameModeState::FactionAndLoadoutSelection => GameModeState::RoundStart,
                GameModeState::RoundStart => GameModeState::PlayerPreparation,
                GameModeState::PlayerPreparation => GameModeState::InGame,
                GameModeState::PostRoundLogic => GameModeState::RoundEnd,
                GameModeState::RoundEnd => GameModeState::PostGamePreVictory,
                GameModeState::PostGamePreVictory => GameModeState::PostGameVictory,
                GameModeState::PostGameVictory => GameModeState::PostGamePlayerPresentation,
                GameModeState::PostGamePlayerPresentation => GameModeState::PostGameResults,
                GameModeState::PostGameResults => GameModeState::PostGameCleanUp,
                _ => unreachable!("only pregame and postgame states advance here"),
            };
            snapshots.push(self.current(now));
        }
        if snapshots.is_empty() {
            if self.sent.is_some_and(|sent| now.duration_since(sent) < Duration::from_secs(5)) { return snapshots; }
            snapshots.push(self.current(now));
        }
        self.sent = Some(now);
        snapshots
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};

    #[test]
    fn season2_results_release_the_match_playlist() {
        for build in [season2(), season3()] {
            let plan = test_plan(build, 1, 0, 0, 2);
            let mut ids = crate::wire::IdTable::default();
            ids.add(&[Id::NULL]);
            ids.add(&match_info::match_ids(plan.mode, plan.map));
            let frames = plan.results(build, &ids, [0, 0], &[], Some(Team::Alpha), &[]);
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&frames);
            let first = reader.next_frame().unwrap().map(|frame| crate::wire::Message::parse(&frame).unwrap());
            let info = first.filter(|message| message.opcode == build.events.match_info);
            assert_eq!(info.is_some(), build.codec == Codec::Season2, "only S2 needs the release");
            if let Some(info) = info {
                let null = ids.index(Id::NULL).unwrap() as u8;
                assert_eq!(info.body.last(), Some(&null), "the trailing playlist is none");
            }
        }
    }

    #[test]
    fn debug_fast_start_preserves_phase_order_and_sets_one_hour() {
        let now = Instant::now();
        for build in [season2(), season3()] {
            let mut flow = Flow::new(test_plan(build, 1, 0, 0, 2), now);
            flow.fast_start();
            let initial = flow.tick(now, 2);
            assert_eq!(initial[0].state, GameModeState::LoadoutSelection);
            let phases = flow.tick(now + Duration::from_secs(4), 2);
            assert_eq!(phases.iter().map(|s| s.state).collect::<Vec<_>>(), [
                GameModeState::PreGamePlayerPresentation, GameModeState::FactionAndLoadoutSelection,
                GameModeState::RoundStart, GameModeState::PlayerPreparation, GameModeState::InGame]);
            assert_eq!(phases.last().unwrap().duration, Duration::from_secs(3600));
        }
    }

    #[test]
    fn the_frozen_roster_runs_every_native_pregame_phase_with_its_authored_clock() {
        for build in [season2(), season3()] {
            let mut plan = test_plan(build, 1, 0, 0, 12);
            plan.roster_size = 2;
            let now = Instant::now();
            let mut flow = Flow::new(plan, now);
            assert_eq!(flow.tick(now, 1)[0].state, GameModeState::WaitingForPlayers);
            assert!(flow.tick(now + Duration::from_secs(1), 1).is_empty());
            let start = now + Duration::from_secs(2);
            let entered = flow.tick(start, 2);
            assert_eq!(entered.iter().map(|s| (s.state, s.duration)).collect::<Vec<_>>(),
                [(GameModeState::LoadoutSelection, Duration::ZERO), (GameModeState::MapIntro, Duration::from_secs(10))],
                "LoadoutSelection is passed through, but still entered");
            for (offset, state, duration, elapsed) in [
                (10000, GameModeState::PreGamePlayerPresentation, 10, 0),
                (10033, GameModeState::FactionAndLoadoutSelection, 30000, 23),
                (40010, GameModeState::RoundStart, 5000, 0),
            ] {
                let phases = flow.tick(start + Duration::from_millis(offset), 2);
                assert_eq!(phases.len(), 1);
                assert_eq!((phases[0].state, phases[0].duration, phases[0].elapsed),
                    (state, Duration::from_millis(duration), Duration::from_millis(elapsed)));
            }
            assert!(flow.tick(start + Duration::from_secs(44), 2).is_empty());
            let phases = flow.tick(start + Duration::from_millis(45010), 2);
            assert_eq!(phases.iter().map(|s| s.state).collect::<Vec<_>>(),
                [GameModeState::PlayerPreparation, GameModeState::InGame], "zero-duration phases still have native side effects");
            assert_eq!(phases[0].duration, Duration::ZERO);
            assert_eq!((phases[1].duration, phases[1].elapsed), (Duration::from_secs(600), Duration::ZERO));
            let synced = flow.tick(start + Duration::from_millis(50010), 2);
            assert_eq!(synced[0].elapsed, Duration::from_secs(5), "periodic synchronization does not restart the clock");
            assert_eq!(plan.rules.score_limit, 100);
            let changed = flow.set_time_left(start + Duration::from_millis(50010), Duration::from_secs(1200)).unwrap();
            assert_eq!((changed.duration, changed.elapsed), (Duration::from_secs(1205), Duration::from_secs(5)), "the host extends the running match");
            assert_eq!(flow.current(start + Duration::from_millis(51010)).duration, Duration::from_secs(1205));
            assert_eq!(flow.score_kill(Team::Bravo), Some([0, 1]));
            flow.set_scores([40, 2]);
            assert_eq!(flow.score_kill(Team::Alpha), Some([41, 2]), "kills count on from the host's scores");
        }
    }

    #[test]
    fn the_match_ends_at_the_score_limit_or_time_and_runs_every_postgame_phase() {
        for end_by_score in [true, false] {
            let now = Instant::now();
            let mut flow = Flow::new(test_plan(season3(), 1, 0, 0, 2), now);
            flow.depart();
            flow.tick(now, 1);
            // The pregame phases take 45.01 s.
            let start = now + Duration::from_millis(45_010);
            assert_eq!(flow.tick(start, 1).last().unwrap().state, GameModeState::InGame);
            let end = if end_by_score {
                flow.set_scores([99, 0]);
                assert_eq!(flow.score_kill(Team::Alpha), Some([100, 0]));
                start + Duration::from_secs(60)
            } else {
                start + Duration::from_secs(600)
            };
            if !end_by_score {
                assert!(flow.tick(end - Duration::from_millis(1), 1).iter().all(|s| s.state == GameModeState::InGame));
            }
            let ended = flow.tick(end, 1);
            assert_eq!(ended.first().unwrap().state, GameModeState::PostRoundLogic);
            assert!(!flow.in_game());
            assert!(flow.score_kill(Team::Bravo).is_none(), "kills after the end do not score");
            assert_eq!(flow.winners(), if end_by_score { vec![Team::Alpha] } else { Vec::new() }, "a tie is a draw");
            let rest = flow.tick(end + Duration::from_millis(500 + 50 + 7000 + 9000 + 20000), 1);
            assert_eq!(ended.iter().chain(&rest).map(|s| s.state).collect::<Vec<_>>(), [GameModeState::PostRoundLogic,
                GameModeState::RoundEnd, GameModeState::PostGamePreVictory, GameModeState::PostGameVictory,
                GameModeState::PostGamePlayerPresentation, GameModeState::PostGameResults, GameModeState::PostGameCleanUp]);
            assert_eq!(flow.tick(end + Duration::from_secs(120), 1).last().unwrap().state, GameModeState::PostGameCleanUp,
                "the match stays cleaned up while the clients leave");
        }
    }

    #[test]
    fn departures_and_a_load_timeout_release_waiting_without_skipping_short_phases() {
        let now = Instant::now();
        let plan = test_plan(season3(), 1, 0, 0, 2);
        let mut flow = Flow::new(plan, now);
        assert!(flow.set_time_left(now, Duration::from_secs(60)).is_err(), "only a running match has time left");
        flow.depart();
        assert_eq!(flow.tick(now, 1)[0].state, GameModeState::LoadoutSelection);
        let delayed = flow.tick(now + Duration::from_millis(48010), 1);
        assert_eq!(delayed.iter().map(|s| s.state).collect::<Vec<_>>(), [GameModeState::PreGamePlayerPresentation, GameModeState::FactionAndLoadoutSelection,
            GameModeState::RoundStart, GameModeState::PlayerPreparation, GameModeState::InGame]);
        assert_eq!(delayed.last().unwrap().elapsed, Duration::from_secs(3));
        assert_eq!(flow.current(now + Duration::from_millis(49010)).state, GameModeState::InGame,
            "a late arrival receives the active state without re-entering WaitingForPlayers");
        let mut flow = Flow::new(plan, now);
        assert_eq!(flow.tick(now + Duration::from_secs(119), 1)[0].state, GameModeState::WaitingForPlayers);
        assert_eq!(flow.tick(now + Duration::from_secs(120), 1)[0].state, GameModeState::LoadoutSelection);
        let mut flow = Flow::new(plan, now);
        assert_eq!(flow.tick(now + Duration::from_secs(120), 0)[0].state, GameModeState::WaitingForPlayers);
    }

    #[test]
    fn build_specific_layers_navigation_and_authored_team_spawns_remain_distinct() {
        for (build, layers, navigation) in [(season2(), [56, 57, 72], 14), (season3(), [48, 49, 66], 11)] {
            let alpha = test_plan(build, 1, 0, 0, 12);
            let bravo = test_plan(build, 1, 1, 0, 12);
            assert_eq!(alpha.loading.stream_tags, layers);
            assert_eq!(alpha.loading.navmesh_states[0].stage, navigation);
            assert_ne!(alpha.spawn.position, bravo.spawn.position);
            assert_eq!((alpha.team, bravo.team), (Team::Alpha, Team::Bravo));
            let places = (0..2).flat_map(|team| (0..6).map(move |slot| test_plan(build, 1, team, slot, 12).spawn.position))
                .collect::<Vec<_>>();
            for (index, position) in places.iter().enumerate() { assert!(!places[..index].contains(position)); }
        }
    }

    #[test]
    fn admission_rejects_other_instances_invalid_slots_and_unreconstructed_maps() {
        for build in [season2(), season3()] {
            let raw = r#"{"id":"00000000-0000-0000-0000-000000000001","map":"arena","mode":"tdm","capacity":12,"rosterSize":2,"team":0,"slot":0}"#;
            let signed = Id { low: 0, high: 1 };
            assert!(Plan::admit(build, Id { high: 2, ..signed }, serde_json::from_str(raw).unwrap()).is_err());
            // Season 2 has no Daytona loading data; Season 3's Daytona has no authored Tilt team sectors.
            let unreconstructed = if build.codec == crate::build::Codec::Season2 { "\"map\":\"daytona\",\"mode\":\"escort\"" }
                else { "\"map\":\"daytona\",\"mode\":\"tilt\"" };
            for (before, after) in [("\"team\":0", "\"team\":2"), ("\"slot\":0", "\"slot\":6"),
                ("\"capacity\":12", "\"capacity\":3"), ("\"rosterSize\":2", "\"rosterSize\":0"),
                ("\"rosterSize\":2", "\"rosterSize\":13"), ("\"map\":\"arena\",\"mode\":\"tdm\"", unreconstructed), ("tdm", "occupy")] {
                assert!(Plan::admit(build, signed, serde_json::from_str(&raw.replace(before, after)).unwrap()).is_err());
            }
        }
    }
}
