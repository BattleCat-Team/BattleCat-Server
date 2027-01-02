//! A signed match destination and its build-specific, authored loading data.
use anyhow::{Context, ensure};
use serde::Deserialize;
use std::time::{Duration, Instant};

use crate::{build::{Build, MapLoading, MatchMap, MatchMode}, content::Spawn, wire::Id};
use super::{match_info::{self, GameModeState}, playlists::{Definition, DefinitionItem, TeamLayout}, team::Team};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Placement {
    pub id: String,
    pub map: String,
    pub mode: String,
    #[serde(default)]
    pub playlist: Option<String>,
    pub capacity: usize,
    pub roster_size: usize,
    pub roster_team_sizes: Option<[usize; 2]>,
    pub team: usize,
    pub slot: usize,
    /// The player queued in a party of two or more.
    #[serde(default)]
    pub party: bool,
    /// The player's own client searched for this match and can search for the next one.
    #[serde(default = "searched")]
    pub searched: bool,
    /// The skill rating the matchmaker balanced the teams by.
    #[serde(default)]
    pub rating: Option<u32>,
}

fn searched() -> bool { true }

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    pub id: Id,
    pub map: &'static MatchMap,
    pub mode: &'static MatchMode,
    pub playlist: Id,
    pub loading: &'static MapLoading,
    pub capacity: usize,
    pub roster_size: usize,
    pub roster_team_sizes: Option<[usize; 2]>,
    pub rules: &'static crate::build::MatchRules,
    pub team: Team,
    pub party: bool,
    pub searched: bool,
    pub rating: Option<u32>,
    /// The player's place within its team's initial spawns.
    pub slot: usize,
    pub spawn: Spawn,
    pub respawns: &'static [Vec<Spawn>],
}

/// Who attacks in the first round. Alpha defends first where the sides change once (`scr_pvp_gm_020`).
pub fn first_attacker(rules: &crate::build::MatchRules) -> Team {
    if rules.swap_after.is_some() { Team::Bravo } else { Team::Alpha }
}

impl Plan {
    /// The match's ID as the proxy writes it.
    pub fn instance(&self) -> String {
        let guid = self.id.to_guid();
        format!("{}-{}-{}-{}-{}", &guid[..8], &guid[8..12], &guid[12..16], &guid[16..20], &guid[20..]).to_lowercase()
    }

    pub fn admit(build: &'static Build, signed_id: Id, placement: Placement) -> anyhow::Result<Self> {
        ensure!(crate::tickets::profile_id(&placement.id) && placement.id.len() == 36, "invalid match ID");
        let id = Id::from_guid(&placement.id.replace('-', ""))?;
        ensure!(id == signed_id && id != Id::NULL, "the assignment does not match the signed destination");
        ensure!((2..=12).contains(&placement.capacity) && placement.capacity.is_multiple_of(2)
            && placement.team < 2 && placement.slot < placement.capacity / 2
            && (1..=placement.capacity).contains(&placement.roster_size), "invalid match team placement");
        if let Some(sizes) = placement.roster_team_sizes {
            ensure!(sizes.iter().all(|&size| size <= placement.capacity / 2)
                && sizes.iter().sum::<usize>() == placement.roster_size
                && placement.slot < sizes[placement.team], "invalid match roster team sizes");
        }
        let map = build.matchmaking.maps.iter().find(|m| m.key == placement.map).context("unknown match map")?;
        let mode = build.matchmaking.modes.iter().find(|m| m.key == placement.mode).context("unknown match mode")?;
        ensure!(map.modes.contains(&mode.key), "incompatible match map and mode");
        let loading = map.loading.as_ref().context("the map's loading data is not reconstructed")?;
        let rules = mode.rules.as_ref().context("the match clock is not reconstructed")?;
        let attack_objective = if rules.escort.is_some() { loading.escort.is_some() } else { loading.zone_control.is_some() };
        ensure!((!rules.attack_defend || attack_objective) && (!rules.capture_points || loading.domination.is_some())
            && (rules.occupy.is_none() || loading.occupy.is_some())
            && (rules.trophy.is_none() || loading.team_elimination.is_some())
            && (rules.bomb.is_none() || loading.bomb.is_some()), "the map's objectives are not reconstructed");
        let team = if placement.team == 0 { Team::Alpha } else { Team::Bravo };
        let spawn = loading.spawns.get(mode.base()).context("the mode's initial spawns are not reconstructed")?
            [usize::from(team != first_attacker(rules))][placement.slot];
        // With one life per round players respawn only at their initial spawns.
        let respawns = if rules.one_life() { &[][..] } else {
            loading.respawns.get(mode.base()).filter(|sectors| !sectors.is_empty() && sectors.iter().all(|points| !points.is_empty()))
                .context("the mode's respawn sectors are not reconstructed")?
        };
        let playlist = match placement.playlist.as_deref() {
            Some(guid) if !guid.is_empty() => Id::from_guid(&guid.replace('-', "")).unwrap_or(mode.playlist),
            _ => mode.playlist,
        };
        Ok(Self { id, map, mode, playlist, loading, rules, capacity: placement.capacity, roster_size: placement.roster_size,
            roster_team_sizes: placement.roster_team_sizes, party: placement.party, searched: placement.searched, rating: placement.rating,
            team, slot: placement.slot, spawn, respawns })
    }

    /// The initial spawn in a team's assigned sector for the round.
    pub fn round_spawn(&self, first_sector: bool, slot: usize) -> Spawn {
        self.loading.spawns[self.mode.base()][usize::from(!first_sector)][slot]
    }

    /// The playlist MatchInfo names. The client looks it up in its catalog for the team layout and, in S3's
    /// post-game handler (`1cd2c20`), dereferences the result without a null check, so a match whose playlist
    /// the menu did not offer must supply it.
    pub fn playlist(&self) -> Definition {
        Definition { key: self.mode.key.clone(), id: self.playlist, name: self.mode.name.clone(), label: self.mode.label,
            label_version: self.mode.label_version, screen: 3, minimum_players: 2, maximum_players: self.capacity as u32,
            items: vec![DefinitionItem { name: self.map.name.clone(), map: self.map.id, mode: self.mode.id,
                variant: self.mode.variant_type }] }
    }

    pub fn info(&self, build: &Build, ids: &crate::wire::IdTable) -> Vec<u8> {
        match_info::match_definition(build, ids, self.mode, Some(self.map), &self.teams(), self.rules.score_limit, self.playlist)
    }

    pub(super) fn results(&self, build: &Build, ids: &crate::wire::IdTable, scores: [i32; 2], winners: &[Team], local: Option<Team>,
        xp: (i32, i32, i32, i32), rows: &[match_info::ResultRow<'_>]) -> Vec<u8> {
        let (xp_before, xp_after, level_before, level_after) = xp;
        match_info::match_results(build, ids, &match_info::Results { match_id: self.id, mode: self.mode, map: self.map, teams: &self.teams(),
            score_limit: self.rules.score_limit, scores, winners, local, xp_before, xp_after, level_before, level_after, rows })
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
    Plan::admit(build, id, Placement { party: false, searched: true, rating: None, id: text, map: "arena".into(), mode: "tdm".into(), playlist: None, capacity,
        roster_size: capacity, roster_team_sizes: None, team, slot }).unwrap()
}

pub(super) struct Flow {
    rules: &'static crate::build::MatchRules,
    expected: usize,
    state: GameModeState,
    since: Instant,
    /// The current state changed without a phase change and must be sent. There is no periodic resend: each
    /// message restarts the client's countdown from its arrival, and a later arrival raises the time left, which
    /// the HUD announces as "Time Extended".
    resend: bool,
    /// Alpha and Bravo.
    scores: [i32; 2],
    /// The InGame phase's length; the host can change the time left.
    game_duration: Duration,
    /// The InGame length of each round; a host's time-left change lasts for the round it was made in.
    round_duration: Duration,
    fast: bool,
    /// Zero-based round of a multi-round attack/defend match; Alpha attacks in even rounds.
    round: i32,
    /// How long the first side took to clear every zone, if it did.
    first_clear_time: Option<Duration>,
    second_clear_time: Option<Duration>,
    completed_rounds: Vec<RoundResult>,
    /// Team Elimination: drawn rounds, and how the running round ended by knockout (a winner, or none when both
    /// teams fell together).
    draws: i32,
    knockout: Option<Option<Team>>,
    /// Bomb!: the team that wins a one-life round when its time runs out; without one it is a draw.
    expiry_winner: Option<Team>,
    trophy: Option<Trophy>,
    last_capture_activity: Option<Instant>,
    overtime: Option<Overtime>,
    /// When the InGame match timer was paused (Occupy pauses while the active hill is held uncontested).
    paused_at: Option<Instant>,
    /// Hot Shot's streak overtime: whether an expired match may stay open, and whether it has.
    hold_expiry: bool,
    streak_overtime: bool,
    /// Last late-join eligibility reported to the proxy.
    late_join_reported: Option<bool>,
}

/// Team Elimination's trophy in the running round.
struct Trophy {
    rules: &'static crate::build::TrophyRules,
    position: [f32; 3],
    stage: TrophyStage,
    /// The running (or just ended) round was won by touching the trophy.
    won: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrophyStage {
    Hidden,
    Warned,
    /// The trophy stands on every client.
    Out,
    /// Taken, or removed when its round ended.
    Gone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TrophyStep {
    Warning,
    Spawn,
}

pub(super) struct RoundResult {
    pub duration: Duration,
    pub elapsed: Duration,
    /// None for a draw.
    pub winner: Option<Team>,
    pub scores: [i32; 2],
}

struct Overtime {
    updated: Instant,
    remaining: Duration,
    paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct OvertimeSnapshot {
    pub progress: f32,
    pub depletion_rate: f32,
    pub paused: bool,
}

pub(super) struct Snapshot {
    pub state: GameModeState,
    pub duration: Duration,
    pub elapsed: Duration,
    pub paused: bool,
    pub overtime: Option<OvertimeSnapshot>,
}

impl Flow {
    pub fn new(plan: Plan, now: Instant) -> Self {
        Self { rules: plan.rules, expected: plan.roster_size, state: GameModeState::WaitingForPlayers, since: now, resend: true,
            scores: [0; 2], fast: false, round: 0, first_clear_time: None, second_clear_time: None,
            completed_rounds: Vec::new(), draws: 0, knockout: None, expiry_winner: None,
            trophy: plan.rules.trophy.as_ref().map(|rules| Trophy { rules, stage: TrophyStage::Hidden, won: false,
                position: plan.loading.team_elimination.as_ref().expect("admitted with a trophy position").trophy }),
            last_capture_activity: None, overtime: None, paused_at: None, hold_expiry: false, streak_overtime: false,
            late_join_reported: None,
            game_duration: Duration::from_millis(plan.rules.state_durations_ms[GameModeState::InGame as usize]),
            round_duration: Duration::from_millis(plan.rules.state_durations_ms[GameModeState::InGame as usize]) }
    }

    pub fn fast_start(&mut self) {
        self.fast = true;
        self.game_duration = Duration::from_secs(3600);
        self.round_duration = self.game_duration;
        self.resend = true;
    }

    /// Gives the running match `left` from now on.
    pub fn set_time_left(&mut self, now: Instant, left: Duration) -> anyhow::Result<Snapshot> {
        anyhow::ensure!(self.state == GameModeState::InGame, "the match has not started");
        self.game_duration = self.in_game_elapsed(now) + left;
        self.overtime = None;
        self.streak_overtime = false;
        Ok(self.current(now))
    }

    /// Pauses or resumes the InGame match timer (Occupy pauses while a team holds the active hill uncontested).
    pub fn set_paused(&mut self, now: Instant, paused: bool) {
        if self.state != GameModeState::InGame { return; }
        match (self.paused_at, paused) {
            (None, true) => {
                self.paused_at = Some(now);
                self.resend = true;
            }
            (Some(at), false) => {
                self.since += now.saturating_duration_since(at);
                self.paused_at = None;
                self.resend = true;
            }
            _ => {}
        }
    }

    fn in_game_elapsed(&self, now: Instant) -> Duration {
        self.paused_at.unwrap_or(now).saturating_duration_since(self.since)
    }

    pub fn capture_bonus_ms(&self) -> u64 {
        self.rules.capture_bonus_ms
    }

    /// Adds `by` to the running round, as a capture bonus does.
    pub fn extend(&mut self, now: Instant, by: Duration) -> Snapshot {
        let duration = self.game_duration.max(now.duration_since(self.since)) + by;
        self.game_duration = self.time_to_beat().map_or(duration, |limit| duration.min(limit));
        if now.duration_since(self.since) < self.game_duration { self.overtime = None; }
        self.current(now)
    }

    /// The first attack's clear time, which the second attack must beat.
    pub fn time_to_beat(&self) -> Option<Duration> {
        if self.round > 0 { self.first_clear_time } else { None }
    }

    /// Hot Shot (`scr_pvp_gm_012`): at expiry the match goes on while this holds (a Hot Shot whose team does not lead),
    /// and ends once it no longer does.
    pub fn hold_expiry(&mut self, hold: bool) {
        self.hold_expiry = hold;
    }

    /// The match runs on after its time in Hot Shot's streak overtime.
    pub fn streak_overtime(&self) -> bool {
        self.streak_overtime
    }

    pub fn observe_objective(&mut self, now: Instant, active: bool) {
        if active { self.last_capture_activity = Some(now); }
    }

    fn overtime_keeps_round_open(&mut self, now: Instant, elapsed: Duration) -> bool {
        if self.rules.overtime_depletion_ms == 0 || self.time_to_beat().is_some_and(|limit| elapsed >= limit) {
            return false;
        }
        let Some(activity) = self.last_capture_activity else { return false; };
        let force_depletion = self.since + self.game_duration + Duration::from_millis(self.rules.overtime_max_active_ms);
        let paused = activity == now && now < force_depletion;
        if self.overtime.is_none() {
            // scr_pvp_ctrl2 accepts capture, contest or deadlock within three seconds of expiry.
            if now.duration_since(activity) >= Duration::from_secs(3) { return false; }
            self.overtime = Some(Overtime {
                updated: self.since + self.game_duration,
                remaining: Duration::from_millis(self.rules.overtime_depletion_ms),
                paused,
            });
            self.resend = true;
        }
        let overtime = self.overtime.as_mut().expect("overtime started");
        let drain_from = if overtime.paused { overtime.updated.max(force_depletion) } else { overtime.updated };
        overtime.remaining = overtime.remaining.saturating_sub(now.saturating_duration_since(drain_from));
        overtime.updated = now;
        if overtime.paused != paused {
            overtime.paused = paused;
            self.resend = true;
        }
        !overtime.remaining.is_zero()
    }

    pub fn attacker(&self) -> Team {
        let swapped = self.rules.swap_after.map_or(self.round % 2 != 0, |rounds| self.round >= rounds);
        let first = first_attacker(self.rules);
        if swapped { first.opponent() } else { first }
    }

    pub fn attack_won(&self) -> bool {
        let score = self.scores[self.attacker() as usize];
        score >= self.rules.score_limit || (self.round > 0 && score > self.scores[Team::Alpha as usize])
    }

    pub fn round(&self) -> i32 {
        self.round
    }

    /// What the current round allows.
    pub fn round_rules(&self) -> Option<&'static crate::build::RoundRules> {
        self.rules.round_rules.get(self.round as usize).or(self.rules.round_rules.last())
    }

    /// This round's attackers defended until now, or the other way round (`swap_after`).
    pub fn half_time(&self) -> bool {
        self.rules.swap_after == Some(self.round)
    }

    /// One life per round: a knockout wins the round and expiry draws it, unless the mode names its winner.
    pub fn elimination(&self) -> bool {
        self.rules.one_life()
    }

    /// Who wins the running round if its time runs out.
    pub fn set_expiry_winner(&mut self, team: Team) {
        self.expiry_winner = Some(team);
    }

    /// The detonator is planted: the round's time left becomes the fuse.
    pub fn start_fuse(&mut self, now: Instant, fuse: Duration) -> Snapshot {
        self.game_duration = self.in_game_elapsed(now) + fuse;
        self.current(now)
    }

    /// Ends the running round by knockout: `winner` is the team left standing, none when both fell together.
    pub fn knock_out(&mut self, winner: Option<Team>) {
        if self.state == GameModeState::InGame && self.knockout.is_none() { self.knockout = Some(winner); }
    }

    /// Advances the running round's trophy timer: the warning, then the trophy itself.
    pub fn trophy_step(&mut self, now: Instant) -> Option<TrophyStep> {
        let open = self.round_open();
        let elapsed = now.duration_since(self.since);
        let trophy = self.trophy.as_mut().filter(|_| open)?;
        let spawn = Duration::from_millis(trophy.rules.spawn_ms);
        let warning = spawn.saturating_sub(Duration::from_millis(trophy.rules.warning_ms));
        let (stage, step) = match trophy.stage {
            TrophyStage::Hidden | TrophyStage::Warned if elapsed >= spawn => (TrophyStage::Out, TrophyStep::Spawn),
            TrophyStage::Hidden if elapsed >= warning => (TrophyStage::Warned, TrophyStep::Warning),
            _ => return None,
        };
        trophy.stage = stage;
        Some(step)
    }

    /// The standing trophy's position and pickup radius.
    pub fn trophy_out(&self) -> Option<([f32; 3], f32)> {
        self.trophy.as_ref().filter(|trophy| trophy.stage == TrophyStage::Out).map(|trophy| (trophy.position, trophy.rules.radius))
    }

    /// `team` touched the standing trophy and wins the round.
    pub fn take_trophy(&mut self, team: Team) {
        if !self.round_open() { return; }
        let Some(trophy) = self.trophy.as_mut().filter(|trophy| trophy.stage == TrophyStage::Out) else { return };
        trophy.stage = TrophyStage::Gone;
        trophy.won = true;
        self.knockout = Some(Some(team));
    }

    /// Removes a standing trophy whose round ended another way; true if it stood.
    pub fn clear_trophy(&mut self) -> bool {
        let Some(trophy) = self.trophy.as_mut().filter(|trophy| trophy.stage == TrophyStage::Out) else { return false };
        trophy.stage = TrophyStage::Gone;
        true
    }

    /// The round that just ended was won by the trophy.
    pub fn won_by_trophy(&self) -> bool {
        self.trophy.as_ref().is_some_and(|trophy| trophy.won)
    }

    /// The rounds so far. Zone Control and Escort count a round from InGame: during faction selection their announcer
    /// lines take 0 for the first attack and more for a switch of sides.
    pub fn round_info(&self, build: &Build) -> Vec<u8> {
        if self.rules.rounds < 2 { return Vec::new(); }
        let started = self.completed_rounds.len() == self.round as usize && (self.elimination() || self.in_game());
        let current = started.then_some(self.game_duration);
        match_info::round_info(build, &self.completed_rounds, current)
    }

    /// The running draw count when the round that just ended was a Team Elimination draw.
    pub fn elimination_draw_count(&self) -> Option<i32> {
        let round = self.completed_rounds.last()?;
        (self.elimination() && round.winner.is_none()).then_some(self.draws)
    }

    /// The round being played is the match's last. A Team Elimination round decides this once it ends.
    pub fn final_round(&self) -> bool {
        if self.elimination() {
            return self.scores.iter().any(|&wins| wins >= self.rules.rounds_to_win) || self.elimination_draw_limit_reached()
                || self.round + 1 >= self.rules.rounds;
        }
        !self.rules.attack_defend || self.round + 1 >= self.rules.rounds
    }

    /// Equal partial scores draw. When both attacks reach the limit, compare their clear times.
    pub fn winners(&self) -> Vec<Team> {
        if self.elimination_draw_limit_reached() { return Vec::new(); }
        if self.rules.attack_defend && self.rules.rounds == 1 {
            return vec![if self.scores[0] >= self.rules.score_limit { Team::Alpha } else { Team::Bravo }];
        }
        if let Some(limit) = self.time_to_beat().filter(|_| self.scores == [self.rules.score_limit; 2]) {
            return if self.second_clear_time.is_some_and(|took| took < limit) { vec![Team::Bravo] }
                else if self.second_clear_time == Some(limit) { Vec::new() }
                else { vec![Team::Alpha] };
        }
        match self.scores[0].cmp(&self.scores[1]) {
            std::cmp::Ordering::Greater => vec![Team::Alpha],
            std::cmp::Ordering::Less => vec![Team::Bravo],
            std::cmp::Ordering::Equal => Vec::new(),
        }
    }

    pub fn elimination_draw_limit_reached(&self) -> bool {
        self.rules.elimination_draws.is_some_and(|limit| self.draws >= limit)
    }

    pub fn score_limit(&self) -> i32 {
        self.rules.score_limit
    }

    pub fn scores(&self) -> [i32; 2] {
        self.scores
    }

    pub fn in_game(&self) -> bool {
        self.state == GameModeState::InGame
    }

    /// InGame, and no knockout or trophy has decided the round yet.
    pub fn round_open(&self) -> bool {
        self.in_game() && self.knockout.is_none()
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

    /// Whole seconds left in the current state, which game-mode props live for.
    pub fn seconds_left(&self, now: Instant) -> u32 {
        let snapshot = self.current(now);
        snapshot.duration.saturating_sub(snapshot.elapsed).as_secs() as u32
    }

    /// Whether a newly queuing player may late-join this match. Refuses post-game, overtime,
    /// match-point rounds, and the final quarter (or final minute) of the deciding round.
    pub fn allows_late_join(&self, now: Instant) -> bool {
        use GameModeState::*;
        if matches!(self.state, PostGamePreVictory | PostGameVictory | PostGamePlayerPresentation | PostGameResults | PostGameCleanUp) {
            return false;
        }
        if self.final_round() && matches!(self.state, PostRoundLogic | RoundEnd) {
            return false;
        }
        if self.overtime.is_some() || self.streak_overtime {
            return false;
        }
        if self.elimination() {
            if self.scores.iter().any(|&wins| wins + 1 >= self.rules.rounds_to_win)
                || self.round + 1 >= self.rules.rounds
                || self.rules.elimination_draws.is_some_and(|limit| self.draws + 1 >= limit)
            {
                return false;
            }
            return true;
        }
        if self.state == InGame && self.final_round() {
            let elapsed = self.in_game_elapsed(now);
            let effective_duration = self.time_to_beat().map_or(self.game_duration, |limit| self.game_duration.min(limit));
            let remaining = effective_duration.saturating_sub(elapsed);
            let cutoff = (effective_duration / 4).max(Duration::from_secs(60)).min(effective_duration / 2);
            if remaining < cutoff {
                return false;
            }
            if self.rules.attack_defend {
                let target = if self.round > 0 {
                    self.scores[Team::Alpha as usize].min(self.rules.score_limit)
                } else {
                    self.rules.score_limit
                };
                if target > 0 && self.scores[self.attacker() as usize] * 4 >= target * 3 {
                    return false;
                }
            } else if self.scores.iter().any(|&score| score * 4 >= self.rules.score_limit * 3) {
                return false;
            }
        }
        true
    }

    pub fn current(&self, now: Instant) -> Snapshot {
        let overtime = self.overtime.as_ref().map(|overtime| {
            let full = Duration::from_millis(self.rules.overtime_depletion_ms).as_secs_f32();
            OvertimeSnapshot { progress: overtime.remaining.as_secs_f32() / full, depletion_rate: 1. / full, paused: overtime.paused }
        });
        let paused = self.state == GameModeState::InGame && self.paused_at.is_some();
        let elapsed = if self.state == GameModeState::InGame { self.in_game_elapsed(now) } else { now.duration_since(self.since) };
        Snapshot { state: self.state, duration: self.duration(self.state), elapsed, paused, overtime }
    }

    fn duration(&self, state: GameModeState) -> Duration {
        match state {
            GameModeState::InGame => self.game_duration,
            GameModeState::RoundEnd if !self.final_round() => Duration::from_millis(self.rules.between_rounds_ms),
            // The PC clients show this phase as a "[Dev] Map Selection" screen; it is passed
            // through, because leaving it restores physics disabled by WaitingForPlayers.
            GameModeState::LoadoutSelection => Duration::ZERO,
            GameModeState::FactionAndLoadoutSelection if self.fast => Duration::from_secs(3),
            GameModeState::FactionAndLoadoutSelection if self.round > 0 && let Some(later) = self.rules.later_selection_ms =>
                Duration::from_millis(later),
            GameModeState::MapIntro | GameModeState::PreGamePlayerPresentation | GameModeState::RoundStart | GameModeState::PlayerPreparation
                if self.fast => Duration::from_millis(250),
            _ => Duration::from_millis(self.rules.state_durations_ms[state as usize]),
        }
    }

    /// Returns Some(joinable) whenever late-join eligibility changes and needs to be reported to the proxy.
    pub fn poll_late_join_change(&mut self, now: Instant) -> Option<bool> {
        let open = self.allows_late_join(now);
        if self.late_join_reported == Some(open) { return None; }
        self.late_join_reported = Some(open);
        Some(open)
    }

    pub fn in_post_game(&self) -> bool {
        use GameModeState::*;
        matches!(self.state, PostGamePreVictory | PostGameVictory | PostGamePlayerPresentation | PostGameResults | PostGameCleanUp)
    }

    pub fn tick(&mut self, now: Instant, loaded: usize) -> Vec<Snapshot> {
        let mut snapshots = Vec::new();
        // The match ends when its time runs out or a team reaches the score limit.
        if self.state == GameModeState::InGame {
            let elapsed = self.in_game_elapsed(now);
            let score_reached = if self.elimination() {
                self.knockout.is_some()
            } else if self.rules.attack_defend {
                self.attack_won()
            } else {
                self.scores.iter().any(|&score| score >= self.rules.score_limit)
            };
            let time_expired = self.paused_at.is_none()
                && (elapsed >= self.game_duration || self.time_to_beat().is_some_and(|limit| elapsed >= limit));
            if time_expired && self.hold_expiry && !score_reached { self.streak_overtime = true; }
            let held = self.streak_overtime && self.hold_expiry;
            if score_reached || (time_expired && !held && !self.overtime_keeps_round_open(now, elapsed)) {
                self.state = GameModeState::PostRoundLogic;
                if self.rules.attack_defend && self.scores[self.attacker() as usize] >= self.rules.score_limit {
                    if self.round == 0 { self.first_clear_time = Some(elapsed); }
                    else { self.second_clear_time = Some(elapsed); }
                }
                let took = if score_reached || self.overtime.is_some() || self.streak_overtime { elapsed } else { elapsed.min(self.game_duration) };
                if self.elimination() {
                    // Expiry with both teams standing is a draw where the mode names no winner; team scores count round wins.
                    let winner = self.knockout.unwrap_or(self.expiry_winner);
                    match winner {
                        Some(team) => self.scores[team as usize] += 1,
                        None => self.draws += 1,
                    }
                    self.completed_rounds.push(RoundResult { duration: self.game_duration, elapsed: took, winner, scores: self.scores });
                } else if self.rules.attack_defend {
                    let winner = if score_reached { self.attacker() } else { self.attacker().opponent() };
                    self.completed_rounds.push(RoundResult { duration: self.game_duration, elapsed: took, winner: Some(winner), scores: self.scores });
                }
                self.since = if self.paused_at.take().is_some() { now } else { self.since + took };
                self.overtime = None;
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
                GameModeState::RoundEnd if !self.final_round() => {
                    self.round += 1;
                    if self.rules.attack_defend { self.scores[self.attacker() as usize] = 0; }
                    self.knockout = None;
                    if let Some(trophy) = &mut self.trophy {
                        trophy.stage = TrophyStage::Hidden;
                        trophy.won = false;
                    }
                    self.game_duration = self.time_to_beat().map_or(self.round_duration, |limit| self.round_duration.min(limit));
                    self.last_capture_activity = None;
                    self.overtime = None;
                    GameModeState::FactionAndLoadoutSelection
                }
                GameModeState::RoundEnd => GameModeState::PostGamePreVictory,
                GameModeState::PostGamePreVictory => GameModeState::PostGameVictory,
                GameModeState::PostGameVictory => GameModeState::PostGamePlayerPresentation,
                GameModeState::PostGamePlayerPresentation => GameModeState::PostGameResults,
                GameModeState::PostGameResults => GameModeState::PostGameCleanUp,
                _ => unreachable!("only pregame and postgame states advance here"),
            };
            snapshots.push(self.current(now));
        }
        if snapshots.is_empty() && self.resend {
            snapshots.push(self.current(now));
        }
        self.resend = false;
        snapshots
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};

    #[test]
    fn match_results_preserve_the_match_playlist_for_requeueing() {
        for build in [season2(), season3()] {
            let plan = test_plan(build, 1, 0, 0, 2);
            let mut ids = crate::wire::IdTable::default();
            ids.add(&[Id::NULL, plan.id]);
            ids.add(&match_info::match_ids(plan.mode, plan.map));
            let frames = plan.results(build, &ids, [0, 0], &[], Some(Team::Alpha), (0, 0, 0, 0), &[]);
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&frames);
            let first = reader.next_frame().unwrap().map(|frame| crate::wire::Message::parse(&frame).unwrap());
            let info = first.filter(|message| message.opcode == build.events.match_info);
            assert!(info.is_none(), "results must not clear the match playlist with a null MatchInfo");
        }
    }

    #[test]
    fn the_match_catalog_contains_the_playlist_matchinfo_names() {
        for build in [season2(), season3()] {
            let plan = test_plan(build, 1, 0, 0, 12);
            let world = crate::game::world::World { kind: crate::game::world::WorldKind::Match, map: plan.map.world };
            let identity = crate::tickets::Player { profile: "12345678-1234-5678-9012-345678901234".into(), name: "P".into() };
            let (ids, frames) = world.bootstrap_match(build, &crate::tickets::MatchmakingToken::fixed("t"),
                &Default::default(), plan, plan.spawn, false, Some(plan.team), &identity).unwrap();
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&frames);
            let catalog = std::iter::from_fn(|| reader.next_frame().unwrap())
                .map(|frame| crate::wire::Message::parse(&frame).unwrap())
                .find(|message| message.opcode == build.events.playlists).expect("a match catalog");
            // Practice Zone first, then the match playlist's UID.
            let mut r = crate::wire::Reader::new(&catalog.body);
            assert_eq!(r.varint().unwrap(), 2);
            let offered = plan.playlist();
            let lists = crate::game::playlists::offered(std::slice::from_ref(&offered));
            assert_eq!(lists[1].uid, plan.mode.playlist);
            assert!(ids.index(plan.mode.playlist).is_some());
            assert_eq!(lists[1].teams.iter().map(|team| team.capacity).sum::<i32>(), 12);
        }
    }

    #[test]
    fn only_a_player_who_searched_searches_again_after_the_match() {
        let build = season3();
        let catalog = |searched| {
            let plan = Plan { searched, ..test_plan(build, 1, 0, 0, 12) };
            let world = crate::game::world::World { kind: crate::game::world::WorldKind::Match, map: plan.map.world };
            let identity = crate::tickets::Player { profile: "12345678-1234-5678-9012-345678901234".into(), name: "P".into() };
            let (_, frames) = world.bootstrap_match(build, &crate::tickets::MatchmakingToken::fixed("t"),
                &Default::default(), plan, plan.spawn, false, Some(plan.team), &identity).unwrap();
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&frames);
            std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| crate::wire::Message::parse(&frame).unwrap())
                .find(|message| message.opcode == build.events.playlists).unwrap().body
        };
        let (searched, followed) = (catalog(true), catalog(false));
        assert_eq!(searched.len(), followed.len());
        let changed: u32 = searched.iter().zip(&followed).map(|(a, b)| (a ^ b).count_ones()).sum();
        assert_eq!(changed, 1, "only myRejoinMatchmaking differs");
    }

    #[test]
    fn debug_fast_start_preserves_phase_order_and_sets_one_hour() {
        let now = crate::game::time::now();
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

    fn zone_plan() -> Plan {
        let placement = Placement { party: false, searched: true, rating: None, id: "00000000-0000-0000-0000-000000000007".into(), map: "esperanza".into(), mode: "zone-control".into(),
            playlist: None, capacity: 2, roster_size: 2, roster_team_sizes: None, team: 0, slot: 0 };
        Plan::admit(season3(), Id { low: 0, high: 7 }, placement).unwrap()
    }

    #[test]
    fn defuse_restricts_its_rounds_and_swaps_sides_once() {
        let now = crate::game::time::now();
        let placement = Placement { party: false, searched: true, rating: None, id: "00000000-0000-0000-0000-000000000007".into(),
            map: "animus-glitch-109".into(), mode: "defuse".into(),
            playlist: None, capacity: 2, roster_size: 2, roster_team_sizes: None, team: 0, slot: 0 };
        let mut flow = Flow::new(Plan::admit(season3(), Id { low: 0, high: 7 }, placement).unwrap(), now);
        let rounds: Vec<_> = (0..9).map(|round| {
            flow.round = round;
            let rules = flow.round_rules().unwrap();
            (flow.attacker(), flow.half_time(), rules.loadouts.len(), rules.no_abilities)
        }).collect();
        use Team::{Alpha, Bravo};
        assert_eq!(rounds, [(Bravo, false, 4, true), (Bravo, false, 5, true), (Bravo, false, 5, false), (Bravo, false, 0, false),
            (Alpha, true, 4, true), (Alpha, false, 5, true), (Alpha, false, 5, false), (Alpha, false, 0, false), (Alpha, false, 0, false)]);
        for rules in &flow.rules.round_rules {
            assert!(rules.loadouts.iter().all(|&id| crate::content::get().loadout(id).is_some()));
        }
    }

    #[test]
    fn zone_control_swaps_attackers_in_round_two_and_the_better_attack_wins() {
        let now = crate::game::time::now();
        let mut flow = Flow::new(zone_plan(), now);
        flow.fast_start();
        flow.game_duration = Duration::from_secs(100);
        let mut at = now;
        let mut run_until = |flow: &mut Flow, target: GameModeState| {
            while flow.state != target { at += Duration::from_millis(50); flow.tick(at, 2); }
        };
        run_until(&mut flow, GameModeState::InGame);
        assert_eq!((flow.attacker(), flow.round(), flow.final_round()), (Team::Alpha, 0, false));
        flow.set_scores([150, 0]);
        run_until(&mut flow, GameModeState::PostRoundLogic);
        run_until(&mut flow, GameModeState::RoundEnd);
        assert_eq!(flow.duration(GameModeState::RoundEnd), Duration::from_secs(8));
        run_until(&mut flow, GameModeState::RoundStart);
        assert_eq!((flow.attacker(), flow.round(), flow.scores(), flow.final_round()), (Team::Bravo, 1, [150, 0], true));
        run_until(&mut flow, GameModeState::InGame);
        flow.set_scores([150, 150]);
        assert!(!flow.attack_won());
        assert!(flow.winners().is_empty());
        flow.set_scores([150, 151]);
        assert!(flow.attack_won());
        run_until(&mut flow, GameModeState::PostRoundLogic);
        assert_eq!((flow.winners(), flow.scores()), (vec![Team::Bravo], [150, 151]));
        assert_eq!(flow.completed_rounds[1].winner, Some(Team::Bravo));
    }

    #[test]
    fn zone_control_caps_the_second_round_at_the_first_clear_time() {
        let now = crate::game::time::now();
        let mut flow = Flow::new(zone_plan(), now);
        flow.state = GameModeState::InGame;
        flow.set_scores([500, 0]);
        flow.tick(now + Duration::from_secs(100), 2);
        let second_start = now + Duration::from_millis(158_510);
        assert_eq!(flow.tick(second_start, 2).last().unwrap().state, GameModeState::InGame);
        assert_eq!(flow.current(second_start).duration, Duration::from_secs(100));
        let deadline = second_start + Duration::from_secs(100);
        assert_eq!(flow.extend(deadline - Duration::from_secs(5), Duration::from_secs(90)).duration, Duration::from_secs(100));
        flow.set_scores([500, 480]);
        flow.observe_objective(deadline, true);
        assert_eq!(flow.tick(deadline, 2)[0].state, GameModeState::PostRoundLogic);
        assert_eq!(flow.winners(), vec![Team::Alpha]);
    }

    fn elimination_flow() -> (Flow, Instant) {
        let placement = Placement { party: false, searched: true, rating: None, id: "00000000-0000-0000-0000-000000000009".into(), map: "air-space".into(),
            mode: "team-elimination".into(), playlist: None, capacity: 2, roster_size: 2, roster_team_sizes: None, team: 0, slot: 0 };
        let now = crate::game::time::now();
        let mut flow = Flow::new(Plan::admit(season3(), Id { low: 0, high: 9 }, placement).unwrap(), now);
        flow.fast_start();
        flow.game_duration = Duration::from_secs(90);
        flow.round_duration = flow.game_duration;
        (flow, now)
    }

    fn play_until(flow: &mut Flow, at: &mut Instant, target: GameModeState) {
        while flow.state != target { *at += Duration::from_millis(50); flow.tick(*at, 2); }
    }

    #[test]
    fn team_elimination_rounds_end_by_knockout_or_draw_and_four_wins_end_the_match() {
        let (mut flow, mut at) = elimination_flow();
        play_until(&mut flow, &mut at, GameModeState::InGame);
        flow.knock_out(Some(Team::Bravo));
        play_until(&mut flow, &mut at, GameModeState::PostRoundLogic);
        assert_eq!((flow.scores(), flow.final_round()), ([0, 1], false));
        // Expiry with both teams standing draws the round.
        play_until(&mut flow, &mut at, GameModeState::InGame);
        assert_eq!(flow.round(), 1);
        play_until(&mut flow, &mut at, GameModeState::PostRoundLogic);
        assert_eq!((flow.scores(), flow.draws, flow.completed_rounds[1].winner), ([0, 1], 1, None));
        for _ in 0..3 {
            play_until(&mut flow, &mut at, GameModeState::InGame);
            flow.knock_out(Some(Team::Alpha));
            play_until(&mut flow, &mut at, GameModeState::PostRoundLogic);
        }
        assert_eq!((flow.scores(), flow.final_round()), ([3, 1], false));
        play_until(&mut flow, &mut at, GameModeState::InGame);
        flow.knock_out(Some(Team::Alpha));
        play_until(&mut flow, &mut at, GameModeState::PostRoundLogic);
        assert!(flow.final_round());
        play_until(&mut flow, &mut at, GameModeState::PostGamePreVictory);
        assert_eq!(flow.winners(), vec![Team::Alpha]);
    }

    #[test]
    fn the_trophy_warns_appears_and_wins_the_round_for_its_taker() {
        let (mut flow, mut at) = elimination_flow();
        play_until(&mut flow, &mut at, GameModeState::InGame);
        let start = flow.since;
        assert_eq!(flow.trophy_step(start + Duration::from_secs(54)), None);
        assert_eq!(flow.trophy_step(start + Duration::from_secs(55)), Some(TrophyStep::Warning));
        assert_eq!(flow.trophy_step(start + Duration::from_secs(60)), None);
        assert_eq!(flow.trophy_out(), None);
        assert_eq!(flow.trophy_step(start + Duration::from_secs(65)), Some(TrophyStep::Spawn));
        let air_space = season3().matchmaking.maps.iter().find(|map| map.key == "air-space").unwrap();
        let trophy = air_space.loading.as_ref().unwrap().team_elimination.as_ref().unwrap().trophy;
        assert_eq!(flow.trophy_out(), Some((trophy, 2.)));
        flow.take_trophy(Team::Bravo);
        assert!(!flow.round_open() && flow.trophy_out().is_none() && flow.won_by_trophy());
        at = start + Duration::from_secs(65);
        play_until(&mut flow, &mut at, GameModeState::PostRoundLogic);
        assert_eq!((flow.scores(), flow.completed_rounds[0].winner), ([0, 1], Some(Team::Bravo)));
        // The next round starts without a trophy, and a knockout leaves a standing one to be cleared.
        play_until(&mut flow, &mut at, GameModeState::InGame);
        assert!(!flow.won_by_trophy() && flow.trophy_out().is_none());
        let start = flow.since;
        // A round already past the spawn time skips the warning.
        assert_eq!(flow.trophy_step(start + Duration::from_secs(65)), Some(TrophyStep::Spawn));
        flow.knock_out(Some(Team::Alpha));
        assert_eq!(flow.trophy_step(start + Duration::from_secs(66)), None);
        flow.take_trophy(Team::Bravo);
        assert!(!flow.won_by_trophy() && flow.clear_trophy() && !flow.clear_trophy());
    }

    #[test]
    fn three_drawn_rounds_draw_team_elimination_even_with_a_round_leader() {
        let (mut flow, mut at) = elimination_flow();
        play_until(&mut flow, &mut at, GameModeState::InGame);
        flow.knock_out(Some(Team::Bravo));
        play_until(&mut flow, &mut at, GameModeState::PostRoundLogic);
        for draws in 1..=3 {
            play_until(&mut flow, &mut at, GameModeState::InGame);
            play_until(&mut flow, &mut at, GameModeState::PostRoundLogic);
            assert_eq!(flow.final_round(), draws == 3);
        }
        assert_eq!(flow.scores(), [0, 1]);
        assert!(flow.winners().is_empty());
        assert_eq!(flow.duration(GameModeState::RoundEnd), Duration::from_secs(5));
    }

    #[test]
    fn a_capture_bonus_extends_the_running_round() {
        let now = crate::game::time::now();
        let mut flow = Flow::new(zone_plan(), now);
        assert_eq!(flow.capture_bonus_ms(), 90_000);
        let before = flow.game_duration;
        flow.extend(now, Duration::from_millis(flow.capture_bonus_ms()));
        assert_eq!(flow.game_duration, before + Duration::from_secs(90));
    }

    #[test]
    fn a_zone_control_round_counts_from_in_game() {
        let build = crate::build::season3();
        let now = crate::game::time::now();
        let mut flow = Flow::new(zone_plan(), now);
        assert_eq!(flow.round_info(build), match_info::round_info(build, &[], None));
        flow.tick(now, 2);
        flow.tick(now + Duration::from_millis(60_020), 2);
        assert!(flow.in_game());
        assert_eq!(flow.round_info(build), match_info::round_info(build, &[], Some(flow.game_duration)));
    }

    #[test]
    fn zone_control_overtime_depletes_only_while_no_attacker_is_on_an_objective() {
        let now = crate::game::time::now();
        let mut flow = Flow::new(zone_plan(), now);
        flow.tick(now, 2);
        let start = now + Duration::from_millis(60_020);
        flow.tick(start, 2);
        assert!(flow.in_game());
        let deadline = flow.since + Duration::from_secs(180);
        let mut step = |time, active| {
            flow.observe_objective(time, active);
            flow.tick(time, 2).into_iter().next()
        };
        step(deadline - Duration::from_secs(2), true);
        let start = step(deadline, false).unwrap();
        assert_eq!(start.overtime, Some(OvertimeSnapshot { progress: 1., depletion_rate: 0.2, paused: false }));
        assert!(step(deadline + Duration::from_secs(2), false).is_none());
        let held = step(deadline + Duration::from_secs(2), true).unwrap();
        assert_eq!(held.overtime, Some(OvertimeSnapshot { progress: 0.6, depletion_rate: 0.2, paused: true }));
        let resumed = step(deadline + Duration::from_secs(10), false).unwrap();
        assert_eq!(resumed.overtime, Some(OvertimeSnapshot { progress: 0.6, depletion_rate: 0.2, paused: false }));
        assert!(step(deadline + Duration::from_secs(12), false).is_none());
        let end = step(deadline + Duration::from_secs(13), false).unwrap();
        assert_eq!(end.state, GameModeState::PostRoundLogic);
        assert_eq!(end.overtime, None);
    }

    #[test]
    fn hot_shot_streak_overtime_keeps_an_expired_match_open_only_while_it_holds() {
        let placement = Placement { party: false, searched: true, rating: None, id: "00000000-0000-0000-0000-000000000008".into(), map: "mayday".into(), mode: "hot-shot".into(),
            playlist: None, capacity: 2, roster_size: 2, roster_team_sizes: None, team: 0, slot: 0 };
        let plan = Plan::admit(season3(), Id { low: 0, high: 8 }, placement).unwrap();
        let now = crate::game::time::now();
        let mut flow = Flow::new(plan, now);
        flow.state = GameModeState::InGame;
        flow.hold_expiry(true);
        let expired = now + Duration::from_secs(601);
        flow.tick(expired, 2);
        assert!(flow.in_game() && flow.streak_overtime());
        flow.hold_expiry(false);
        assert_eq!(flow.tick(expired + Duration::from_secs(20), 2)[0].state, GameModeState::PostRoundLogic);

        let mut flow = Flow::new(plan, now);
        flow.state = GameModeState::InGame;
        flow.tick(expired, 2);
        assert!(!flow.in_game() && !flow.streak_overtime(), "without a Hot Shot to hold it the match ends on time");
    }

    #[test]
    fn a_capture_in_overtime_restores_the_round_clock_and_clears_the_meter() {
        let now = crate::game::time::now();
        let mut flow = Flow::new(zone_plan(), now);
        flow.state = GameModeState::InGame;
        let expired = now + Duration::from_secs(180);
        flow.observe_objective(expired, true);
        assert!(flow.tick(expired, 2)[0].overtime.unwrap().paused);
        let capture = expired + Duration::from_secs(12);
        let snapshot = flow.extend(capture, Duration::from_secs(90));
        assert_eq!(snapshot.duration - snapshot.elapsed, Duration::from_secs(90));
        assert_eq!(snapshot.overtime, None);
    }

    #[test]
    fn the_frozen_roster_runs_every_native_pregame_phase_with_its_authored_clock() {
        for build in [season2(), season3()] {
            let mut plan = test_plan(build, 1, 0, 0, 12);
            plan.roster_size = 2;
            let now = crate::game::time::now();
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
            assert!(flow.tick(start + Duration::from_millis(50010), 2).is_empty(), "an unchanged clock is not resent");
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
            let now = crate::game::time::now();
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
            assert!(flow.tick(end + Duration::from_secs(120), 1).is_empty());
            assert_eq!(flow.current(end + Duration::from_secs(120)).state, GameModeState::PostGameCleanUp,
                "the match stays cleaned up while the clients leave");
        }
    }

    #[test]
    fn departures_and_a_load_timeout_release_waiting_without_skipping_short_phases() {
        let now = crate::game::time::now();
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
            let with_teams = |sizes| raw.replace("\"team\":0", &format!("\"rosterTeamSizes\":{sizes},\"team\":0"));
            assert!(Plan::admit(build, signed, serde_json::from_str(&with_teams("[2,0]")).unwrap()).is_ok());
            for sizes in ["[1,0]", "[0,2]", "[7,0]"] {
                assert!(Plan::admit(build, signed, serde_json::from_str(&with_teams(sizes)).unwrap()).is_err());
            }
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

    #[test]
    fn late_join_blocks_near_end_of_match_by_time_score_or_match_point() {
        let now = crate::game::time::now();
        let mut flow = Flow::new(test_plan(season3(), 1, 0, 0, 12), now);
        assert!(flow.allows_late_join(now));
        flow.state = GameModeState::InGame;
        flow.since = now;
        // 10-min TDM (600s, score limit 100): open early, closed in last 25% (150s) or at 75+ points.
        assert!(flow.allows_late_join(now + Duration::from_secs(400)));
        assert!(!flow.allows_late_join(now + Duration::from_secs(451)));
        flow.set_scores([74, 20]);
        assert!(flow.allows_late_join(now + Duration::from_secs(60)));
        flow.set_scores([75, 20]);
        assert!(!flow.allows_late_join(now + Duration::from_secs(60)));
        assert_eq!(flow.poll_late_join_change(now + Duration::from_secs(60)), Some(false));
        assert_eq!(flow.poll_late_join_change(now + Duration::from_secs(61)), None);

        // Team Elimination: open early, closed at match point (3 of 4 wins).
        let (mut elim, mut at) = elimination_flow();
        play_until(&mut elim, &mut at, GameModeState::InGame);
        assert!(elim.allows_late_join(at));
        elim.set_scores([3, 1]);
        assert!(!elim.allows_late_join(at));
    }
}
