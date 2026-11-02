//! A signed match destination and its build-specific, authored loading data.
use anyhow::{Context, ensure};
use serde::Deserialize;
use std::time::{Duration, Instant};

use crate::{build::{Build, MapLoading, MatchMap, MatchMode}, content::Spawn, wire::Id};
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
        let spawn = loading.spawns.get(&mode.key).context("the mode's initial spawns are not reconstructed")?
            [placement.team][placement.slot];
        Ok(Self { id, map, mode, loading, rules, capacity: placement.capacity, roster_size: placement.roster_size,
            team: if placement.team == 0 { Team::Alpha } else { Team::Bravo }, spawn })
    }

    pub fn info(&self, build: &Build, ids: &crate::wire::IdTable) -> Vec<u8> {
        let teams = [TeamLayout { name: "Alpha", capacity: (self.capacity / 2) as i32 },
            TeamLayout { name: "Bravo", capacity: (self.capacity / 2) as i32 }];
        match_info::match_definition(build, ids, self.mode, Some(self.map), &teams, self.rules.score_limit)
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
}

pub(super) struct Snapshot {
    pub state: GameModeState,
    pub duration: Duration,
    pub elapsed: Duration,
}

impl Flow {
    pub fn new(plan: Plan, now: Instant) -> Self {
        Self { rules: plan.rules, expected: plan.roster_size, state: GameModeState::WaitingForPlayers, since: now, sent: None }
    }

    pub fn depart(&mut self) { self.expected = self.expected.saturating_sub(1); }

    pub fn current(&self, now: Instant) -> Snapshot {
        Snapshot { state: self.state, duration: Duration::from_millis(self.rules.state_durations_ms[self.state as usize]),
            elapsed: now.duration_since(self.since) }
    }

    pub fn tick(&mut self, now: Instant, loaded: usize) -> Vec<Snapshot> {
        let mut snapshots = Vec::new();
        if self.state == GameModeState::WaitingForPlayers && loaded > 0 &&
            (loaded >= self.expected || now.duration_since(self.since) >= Duration::from_millis(self.rules.state_durations_ms[4])) {
            self.state = GameModeState::LoadoutSelection;
            self.since = now;
            snapshots.push(self.current(now));
        }
        while self.state != GameModeState::WaitingForPlayers && self.state != GameModeState::InGame {
            let duration = Duration::from_millis(self.rules.state_durations_ms[self.state as usize]);
            if now.duration_since(self.since) < duration { break; }
            self.since += duration;
            self.state = match self.state {
                // Leaving LoadoutSelection restores physics disabled by WaitingForPlayers.
                GameModeState::LoadoutSelection => GameModeState::MapIntro,
                GameModeState::MapIntro => GameModeState::PreGamePlayerPresentation,
                GameModeState::PreGamePlayerPresentation => GameModeState::FactionAndLoadoutSelection,
                GameModeState::FactionAndLoadoutSelection => GameModeState::RoundStart,
                GameModeState::RoundStart => GameModeState::PlayerPreparation,
                GameModeState::PlayerPreparation => GameModeState::InGame,
                _ => unreachable!("only pregame states advance here"),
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
    fn the_frozen_roster_runs_every_native_pregame_phase_with_its_authored_clock() {
        for build in [season2(), season3()] {
            let mut plan = test_plan(build, 1, 0, 0, 12);
            plan.roster_size = 2;
            let now = Instant::now();
            let mut flow = Flow::new(plan, now);
            assert_eq!(flow.tick(now, 1)[0].state, GameModeState::WaitingForPlayers);
            assert!(flow.tick(now + Duration::from_secs(1), 1).is_empty());
            let start = now + Duration::from_secs(2);
            for (offset, state, duration, elapsed) in [
                (0, GameModeState::LoadoutSelection, 10000, 0),
                (10000, GameModeState::MapIntro, 10000, 0),
                (20000, GameModeState::PreGamePlayerPresentation, 10, 0),
                (20033, GameModeState::FactionAndLoadoutSelection, 30000, 23),
                (50010, GameModeState::RoundStart, 5000, 0),
            ] {
                let phases = flow.tick(start + Duration::from_millis(offset), 2);
                assert_eq!(phases.len(), 1);
                assert_eq!((phases[0].state, phases[0].duration, phases[0].elapsed),
                    (state, Duration::from_millis(duration), Duration::from_millis(elapsed)));
            }
            assert!(flow.tick(start + Duration::from_secs(54), 2).is_empty());
            let phases = flow.tick(start + Duration::from_millis(55010), 2);
            assert_eq!(phases.iter().map(|s| s.state).collect::<Vec<_>>(),
                [GameModeState::PlayerPreparation, GameModeState::InGame], "zero-duration phases still have native side effects");
            assert_eq!(phases[0].duration, Duration::ZERO);
            assert_eq!((phases[1].duration, phases[1].elapsed), (Duration::from_secs(600), Duration::ZERO));
            let synced = flow.tick(start + Duration::from_millis(60010), 2);
            assert_eq!(synced[0].elapsed, Duration::from_secs(5), "periodic synchronization does not restart the clock");
            assert_eq!(plan.rules.score_limit, 100);
        }
    }

    #[test]
    fn departures_and_a_load_timeout_release_waiting_without_skipping_short_phases() {
        let now = Instant::now();
        let plan = test_plan(season3(), 1, 0, 0, 2);
        let mut flow = Flow::new(plan, now);
        flow.depart();
        assert_eq!(flow.tick(now, 1)[0].state, GameModeState::LoadoutSelection);
        let delayed = flow.tick(now + Duration::from_millis(58010), 1);
        assert_eq!(delayed.iter().map(|s| s.state).collect::<Vec<_>>(), [GameModeState::MapIntro,
            GameModeState::PreGamePlayerPresentation, GameModeState::FactionAndLoadoutSelection,
            GameModeState::RoundStart, GameModeState::PlayerPreparation, GameModeState::InGame]);
        assert_eq!(delayed.last().unwrap().elapsed, Duration::from_secs(3));
        assert_eq!(flow.current(now + Duration::from_millis(59010)).state, GameModeState::InGame,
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
            for (before, after) in [("\"team\":0", "\"team\":2"), ("\"slot\":0", "\"slot\":6"),
                ("\"capacity\":12", "\"capacity\":3"), ("\"rosterSize\":2", "\"rosterSize\":0"),
                ("\"rosterSize\":2", "\"rosterSize\":13"), ("arena", "echelon-hq"), ("tdm", "occupy")] {
                assert!(Plan::admit(build, signed, serde_json::from_str(&raw.replace(before, after)).unwrap()).is_err());
            }
        }
    }
}
